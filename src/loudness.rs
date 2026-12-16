//! Loudness normalization: songs louder than YouTube Music's target level
//! are turned down to it, as YouTube Music does. Quieter songs are left
//! alone, so nothing is ever boosted into distortion.
//!
//! The app hands each song's loudness to a [`LoudnessControl`]; the player
//! thread turns it into a gain for the song that is playing, and
//! [`Leveled`] applies it on the audio output, gliding to a new gain rather
//! than jumping.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rodio::Source;

/// How many songs' loudness is kept; old ones go first.
const REMEMBERED: usize = 512;

/// The gain for a song `loudness_db` above (positive) or below the target.
pub fn gain_for(loudness_db: f32) -> f32 {
    if loudness_db.is_finite() && loudness_db > 0.0 {
        10f32.powf(-loudness_db / 20.0)
    } else {
        1.0
    }
}

/// Whether normalization is on, and the songs' loudness the app has learned.
#[derive(Debug, Default)]
pub struct LoudnessControl {
    enabled: AtomicBool,
    known: Mutex<Known>,
    /// Bumped on every change, so the player thread knows to look again.
    version: AtomicU64,
}

#[derive(Debug, Default)]
struct Known {
    /// `None` for a song YouTube Music gave no loudness for.
    by_song: HashMap<String, Option<f32>>,
    order: Vec<String>,
}

impl LoudnessControl {
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
        self.version.fetch_add(1, Ordering::Release);
    }

    /// Remember `video_id`'s loudness in dB relative to the target, or that
    /// it has none.
    pub fn learn(&self, video_id: &str, loudness_db: Option<f32>) {
        let mut known = self.known.lock().unwrap();
        if known
            .by_song
            .insert(video_id.to_owned(), loudness_db)
            .is_none()
        {
            known.order.push(video_id.to_owned());
            if known.order.len() > REMEMBERED {
                let oldest = known.order.remove(0);
                known.by_song.remove(&oldest);
            }
        }
        drop(known);
        self.version.fetch_add(1, Ordering::Release);
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    /// Whether `video_id`'s loudness was learned and is still remembered.
    pub fn knows(&self, video_id: &str) -> bool {
        self.known.lock().unwrap().by_song.contains_key(video_id)
    }

    /// The gain `video_id` plays at: 1.0 when normalization is off or its
    /// loudness is not known yet.
    pub fn gain(&self, video_id: &str) -> f32 {
        if !self.enabled.load(Ordering::Relaxed) {
            return 1.0;
        }
        self.known
            .lock()
            .unwrap()
            .by_song
            .get(video_id)
            .copied()
            .flatten()
            .map_or(1.0, gain_for)
    }
}

/// The gain one playing song should have, shared between the player thread
/// and its audio output.
#[derive(Debug)]
pub struct Level(AtomicU32);

impl Level {
    fn new(gain: f32) -> Arc<Self> {
        Arc::new(Self(AtomicU32::new(gain.to_bits())))
    }

    fn set(&self, gain: f32) {
        self.0.store(gain.to_bits(), Ordering::Relaxed);
    }

    fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
}

/// The gain one song plays at, read again from the control whenever its
/// output opens, so a loudness learned while the song was loading or paused
/// is there from the first sample.
#[derive(Debug)]
pub struct SongGain {
    control: Arc<LoudnessControl>,
    video_id: String,
    level: Arc<Level>,
}

impl SongGain {
    pub fn new(control: Arc<LoudnessControl>, video_id: String) -> Self {
        let level = Level::new(control.gain(&video_id));
        Self {
            control,
            video_id,
            level,
        }
    }

    /// Unity gain, for playback outside the app.
    pub fn unity() -> Self {
        Self::new(Arc::default(), String::new())
    }

    /// Look the gain up again; a playing output glides to it.
    pub fn refresh(&self) {
        self.level.set(self.control.gain(&self.video_id));
    }

    /// `source` played at this song's current gain.
    pub fn leveled<S: Source>(&self, source: S) -> Leveled<S> {
        self.refresh();
        Leveled::new(source, self.level.clone())
    }
}

/// How long a new gain takes to come most of the way in.
const GLIDE: Duration = Duration::from_millis(100);

/// A source played at its [`Level`], moving smoothly to a new one.
pub struct Leveled<S> {
    inner: S,
    level: Arc<Level>,
    gain: f32,
    /// How far towards the target each frame moves.
    step: f32,
    channels: usize,
    channel: usize,
    /// Whether a frame has played. Until one has, the gain is taken as it
    /// is, not glided to: an armed next song whose loudness arrives while
    /// it waits starts at it.
    started: bool,
}

impl<S: Source> Leveled<S> {
    /// Starts at the level's gain, with nothing to glide from.
    fn new(inner: S, level: Arc<Level>) -> Self {
        let channels = usize::from(inner.channels().get());
        let frames = GLIDE.as_secs_f32() * inner.sample_rate().get() as f32;
        Self {
            gain: level.get(),
            step: 1.0 - (-1.0 / frames.max(1.0)).exp(),
            inner,
            level,
            channels,
            channel: 0,
            started: false,
        }
    }
}

impl<S: Source> Iterator for Leveled<S> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        let sample = self.inner.next()?;
        if self.channel == 0 {
            let target = self.level.get();
            if !self.started {
                self.started = true;
                self.gain = target;
            } else if self.gain != target {
                self.gain += (target - self.gain) * self.step;
                // Close enough to hear no difference (~0.004 dB), and before
                // the steps shrink below what an f32 can add.
                if (target - self.gain).abs() < 5e-4 {
                    self.gain = target;
                }
            }
        }
        self.channel = (self.channel + 1) % self.channels;
        Some(sample * self.gain)
    }
}

impl<S: Source> Source for Leveled<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }

    fn channels(&self) -> rodio::ChannelCount {
        self.inner.channels()
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        self.inner.sample_rate()
    }

    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rodio::buffer::SamplesBuffer;
    use std::num::NonZero;

    #[test]
    fn only_loud_songs_are_turned_down() {
        assert!((gain_for(6.0) - 0.501).abs() < 0.001);
        assert_eq!(gain_for(-2.0), 1.0, "a quiet song is not boosted");
        assert_eq!(gain_for(0.0), 1.0);
        assert_eq!(gain_for(f32::NAN), 1.0);
    }

    #[test]
    fn a_song_plays_at_its_gain_only_while_normalization_is_on() {
        let control = LoudnessControl::default();
        control.learn("loud", Some(6.0));
        assert_eq!(control.gain("loud"), 1.0, "off");
        control.set_enabled(true);
        assert!((control.gain("loud") - 0.501).abs() < 0.001);
        assert_eq!(control.gain("unknown"), 1.0);
        let before = control.version();
        control.learn("other", Some(1.0));
        assert!(control.version() > before, "the player can tell it changed");
    }

    #[test]
    fn old_songs_are_forgotten_first() {
        let control = LoudnessControl::default();
        control.set_enabled(true);
        for i in 0..=REMEMBERED {
            control.learn(&format!("song{i}"), Some(6.0));
        }
        assert_eq!(control.gain("song0"), 1.0, "the first was dropped");
        assert!(!control.knows("song0"), "so the app asks again");
        assert!(control.gain(&format!("song{REMEMBERED}")) < 1.0);
        assert_eq!(control.known.lock().unwrap().by_song.len(), REMEMBERED);
    }

    #[test]
    fn a_gain_that_arrives_late_glides_in() {
        let level = Level::new(1.0);
        let rate = 48_000;
        let source = SamplesBuffer::new(
            NonZero::new(2).unwrap(),
            NonZero::new(rate).unwrap(),
            vec![0.8; rate as usize * 2],
        );
        let mut leveled = Leveled::new(source, level.clone());
        assert_eq!(leveled.next(), Some(0.8), "starts as it was");
        leveled.next();
        level.set(0.5);
        let after: Vec<f32> = leveled.collect();
        // No step between frames larger than a sliver of the change.
        let biggest = after
            .chunks(2)
            .collect::<Vec<_>>()
            .windows(2)
            .fold(0.0f32, |m, w| m.max((w[1][0] - w[0][0]).abs()));
        assert!(biggest < 0.01, "jumped {biggest}");
        assert!(
            (after[after.len() - 1] - 0.4).abs() < 1e-4,
            "reaches the gain"
        );
        // Both channels of a frame get the same gain.
        assert!(after.chunks(2).all(|f| f[0] == f[1]));
    }

    #[test]
    fn a_song_without_loudness_is_known_and_left_alone() {
        let control = LoudnessControl::default();
        control.set_enabled(true);
        assert!(!control.knows("plain"));
        control.learn("plain", None);
        assert!(control.knows("plain"), "not asked again");
        assert_eq!(control.gain("plain"), 1.0);
    }

    #[test]
    fn loudness_learned_while_loading_applies_from_the_first_sample() {
        let control = Arc::new(LoudnessControl::default());
        control.set_enabled(true);
        let gain = SongGain::new(control.clone(), "loud".into());
        // Learned after the song was asked to play, before its output opens.
        control.learn("loud", Some(6.0));
        let source = SamplesBuffer::new(
            NonZero::new(1).unwrap(),
            NonZero::new(48_000).unwrap(),
            vec![1.0; 4],
        );
        let first = gain.leveled(source).next().unwrap();
        assert!((first - 0.501).abs() < 0.001, "first sample at {first}");
    }

    #[test]
    fn a_gain_learned_before_the_first_frame_is_there_from_it() {
        let control = Arc::new(LoudnessControl::default());
        control.set_enabled(true);
        let gain = SongGain::new(control.clone(), "next".into());
        let source = SamplesBuffer::new(
            NonZero::new(2).unwrap(),
            NonZero::new(48_000).unwrap(),
            vec![1.0; 8],
        );
        // Armed behind the playing song, then its loudness arrives.
        let mut armed = gain.leveled(source);
        control.learn("next", Some(6.0));
        gain.refresh();
        let first = [armed.next().unwrap(), armed.next().unwrap()];
        assert!(
            first.iter().all(|s| (s - 0.501).abs() < 0.001),
            "first frame at {first:?}"
        );
    }
}
