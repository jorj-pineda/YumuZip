//! Plays the Opus stream in a WebM container, for tracks that have no AAC
//! stream. rodio's decoder only knows the codecs it was built with, so this
//! opens the stream with symphonia and decodes it with libopus.
//
// Adapted from rodio (MIT OR Apache-2.0), src/decoder/symphonia.rs: decoding
// packets into an interleaved buffer and refining a seek to the exact sample.

use std::{
    io::{self, Read, Seek, SeekFrom},
    time::Duration,
};

use rodio::{ChannelCount, SampleRate, Source, source::SeekError};
use symphonia::core::{
    audio::{AudioBufferRef, SampleBuffer, SignalSpec},
    codecs::{CODEC_TYPE_OPUS, Decoder, DecoderOptions},
    errors::Error,
    formats::{FormatOptions, FormatReader, SeekMode, SeekTo},
    io::{MediaSource, MediaSourceStream},
    meta::MetadataOptions,
    probe::Hint,
    units,
};
use symphonia_adapter_libopus::OpusDecoder;

/// How far before a seek target decoding starts, so the decoder has settled.
const PREROLL: Duration = Duration::from_millis(80);

/// The first four bytes of a WebM (Matroska) file.
const WEBM_MAGIC: [u8; 4] = [0x1a, 0x45, 0xdf, 0xa3];

/// Whether `reader` starts with a WebM header. Leaves it at the start.
pub fn is_webm<R: Read + Seek>(reader: &mut R) -> io::Result<bool> {
    let mut magic = [0; 4];
    let webm = match reader.read_exact(&mut magic) {
        Ok(()) => magic == WEBM_MAGIC,
        // Too short to tell; the m4a decoder reports why.
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => false,
        Err(e) => return Err(e),
    };
    reader.seek(SeekFrom::Start(0))?;
    Ok(webm)
}

/// A reader symphonia may seek only once its length is known, as rodio does
/// with `with_byte_len`: before that the download is still arriving.
struct Media<R> {
    inner: R,
    len: Option<u64>,
}

impl<R: Read> Read for Media<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl<R: Seek> Seek for Media<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.inner.seek(to)
    }
}

impl<R: Read + Seek + Send + Sync> MediaSource for Media<R> {
    fn is_seekable(&self) -> bool {
        self.len.is_some()
    }

    fn byte_len(&self) -> Option<u64> {
        self.len
    }
}

/// Decoded Opus samples, interleaved, as a rodio source.
pub struct OpusSource {
    format: Box<dyn FormatReader>,
    decoder: OpusDecoder,
    track_id: u32,
    buffer: SampleBuffer<f32>,
    offset: usize,
    spec: SignalSpec,
    total_duration: Option<Duration>,
    seekable: bool,
    /// Set by a seek to the end, so nothing more plays.
    ended: bool,
}

impl OpusSource {
    /// Open a WebM stream with an Opus track. `len` is the stream's length
    /// once the whole of it has arrived, which seeking needs.
    pub fn open<R>(reader: R, len: Option<u64>) -> Result<Self, String>
    where
        R: Read + Seek + Send + Sync + 'static,
    {
        let seekable = len.is_some();
        let media =
            MediaSourceStream::new(Box::new(Media { inner: reader, len }), Default::default());
        let mut hint = Hint::new();
        hint.with_extension("webm").mime_type("audio/webm");
        let probed = symphonia::default::get_probe()
            .format(
                &hint,
                media,
                &FormatOptions::default(),
                &MetadataOptions::default(),
            )
            .map_err(|e| e.to_string())?;
        let mut format = probed.format;
        let track = format
            .tracks()
            .iter()
            .find(|track| track.codec_params.codec == CODEC_TYPE_OPUS)
            .ok_or("the stream has no Opus track")?;
        let track_id = track.id;
        let total_duration = track
            .codec_params
            .time_base
            .zip(track.codec_params.n_frames)
            .map(|(base, frames)| Duration::from(base.calc_time(frames)))
            .filter(|d| !d.is_zero());
        let mut decoder = OpusDecoder::try_new(&track.codec_params, &DecoderOptions::default())
            .map_err(|e| e.to_string())?;
        let decoded = next_decoded(&mut *format, &mut decoder, track_id)
            .ok_or("the Opus stream has no audio")?;
        let spec = *decoded.spec();
        let buffer = interleave(decoded, &spec);
        Ok(Self {
            format,
            decoder,
            track_id,
            buffer,
            offset: 0,
            spec,
            total_duration,
            seekable,
            ended: false,
        })
    }
}

/// The next packet of `track_id` that decodes to audio, skipping packets
/// that fail to decode; `None` at the end of the stream.
fn next_decoded<'a>(
    format: &mut dyn FormatReader,
    decoder: &'a mut OpusDecoder,
    track_id: u32,
) -> Option<AudioBufferRef<'a>> {
    loop {
        let packet = format.next_packet().ok()?;
        if packet.track_id() != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(decoded) if decoded.frames() > 0 => break,
            Ok(_) | Err(Error::DecodeError(_)) => continue,
            Err(_) => return None,
        }
    }
    // Decode borrows the decoder; take the last result again to return it.
    Some(decoder.last_decoded())
}

fn interleave(decoded: AudioBufferRef, spec: &SignalSpec) -> SampleBuffer<f32> {
    let mut buffer = SampleBuffer::new(decoded.capacity() as units::Duration, *spec);
    buffer.copy_interleaved_ref(decoded);
    buffer
}

impl Iterator for OpusSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.ended {
            return None;
        }
        if self.offset >= self.buffer.len() {
            let decoded = next_decoded(&mut *self.format, &mut self.decoder, self.track_id)?;
            self.spec = *decoded.spec();
            self.buffer = interleave(decoded, &self.spec);
            self.offset = 0;
        }
        let sample = *self.buffer.samples().get(self.offset)?;
        self.offset += 1;
        Some(sample)
    }
}

impl Source for OpusSource {
    fn current_span_len(&self) -> Option<usize> {
        Some(self.buffer.len() - self.offset.min(self.buffer.len()))
    }

    fn channels(&self) -> ChannelCount {
        let count = u16::try_from(self.spec.channels.count()).unwrap_or(u16::MAX);
        ChannelCount::new(count).unwrap_or(ChannelCount::MIN)
    }

    fn sample_rate(&self) -> SampleRate {
        SampleRate::new(self.spec.rate).unwrap_or(SampleRate::MIN)
    }

    fn total_duration(&self) -> Option<Duration> {
        self.total_duration
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        if !self.seekable {
            return Err(SeekError::NotSupported {
                underlying_source: "an Opus stream still downloading",
            });
        }
        // At or past the end is the end. The WebM demuxer cannot always find
        // the last block's end, and would fail and leave playback where it was.
        if self.total_duration.is_some_and(|total| pos >= total) {
            self.ended = true;
            self.offset = usize::MAX;
            return Ok(());
        }
        // Start decoding a little early: Opus needs about 80 ms to settle
        // after a reset, and the demuxer may land on either side of the time.
        let seeked = self
            .format
            .seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time: pos.saturating_sub(PREROLL).into(),
                    track_id: Some(self.track_id),
                },
            )
            .map_err(|e| SeekError::Other(std::sync::Arc::new(e)))?;
        self.decoder.reset();
        self.ended = false;
        self.offset = usize::MAX;
        // Decode and drop samples from where the demuxer landed to `pos`.
        if let Some(base) = self.decoder.codec_params().time_base {
            let landed = Duration::from(base.calc_time(seeked.actual_ts));
            let ahead = pos.saturating_sub(landed);
            let frames = (ahead.as_secs_f64() * f64::from(self.spec.rate)).round() as usize;
            let channels = usize::from(self.channels().get());
            for _ in 0..frames * channels {
                if self.next().is_none() {
                    break;
                }
            }
        }
        Ok(())
    }
}
