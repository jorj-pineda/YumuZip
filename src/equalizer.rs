//! A ten-band graphic equalizer applied on the audio output callback.
//!
//! The app writes the chosen gains into an [`EqControl`]; each playing
//! [`Equalized`] source reads it once per frame and recomputes its filters
//! only when the control changed. Off or flat, it passes samples through
//! untouched.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering, fence};
use std::time::Duration;

use rodio::Source;
use serde::{Deserialize, Serialize};

/// Centre frequencies in Hz, one octave apart.
pub const BANDS: [f32; 10] = [
    32.0, 64.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];
/// Slider labels for [`BANDS`].
pub const BAND_LABELS: [&str; 10] = [
    "32", "64", "125", "250", "500", "1k", "2k", "4k", "8k", "16k",
];
/// The furthest a band boosts or cuts, in dB.
pub const MAX_GAIN_DB: f32 = 12.0;

/// The saved equalizer: whether it is on and each band's gain in dB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EqSettings {
    pub enabled: bool,
    pub gains: [f32; 10],
}

impl EqSettings {
    /// Gains limited to the sliders' range, with anything not a number
    /// read as flat.
    pub fn clamped(mut self) -> Self {
        for gain in &mut self.gains {
            *gain = if gain.is_finite() {
                gain.clamp(-MAX_GAIN_DB, MAX_GAIN_DB)
            } else {
                0.0
            };
        }
        self
    }

    /// Whether the equalizer changes the sound at all.
    fn shapes_sound(&self) -> bool {
        self.enabled && self.gains.iter().any(|&g| g != 0.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Flat,
    BassBoost,
    Vocal,
    Treble,
    Loudness,
}

impl Preset {
    pub const ALL: [Preset; 5] = [
        Preset::Flat,
        Preset::BassBoost,
        Preset::Vocal,
        Preset::Treble,
        Preset::Loudness,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Preset::Flat => "Flat",
            Preset::BassBoost => "Bass boost",
            Preset::Vocal => "Vocal",
            Preset::Treble => "Treble",
            Preset::Loudness => "Loudness",
        }
    }

    pub fn gains(self) -> [f32; 10] {
        match self {
            Preset::Flat => [0.0; 10],
            Preset::BassBoost => [6.0, 5.0, 4.0, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            Preset::Vocal => [-2.0, -2.0, -1.0, 0.0, 2.0, 4.0, 4.0, 2.0, 0.0, -1.0],
            Preset::Treble => [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 2.0, 4.0, 5.0, 6.0],
            Preset::Loudness => [5.0, 4.0, 2.0, 0.0, -1.0, 0.0, 0.0, 2.0, 4.0, 5.0],
        }
    }

    /// The preset these gains are, if any; otherwise they are custom.
    pub fn matching(gains: &[f32; 10]) -> Option<Preset> {
        Preset::ALL.into_iter().find(|p| p.gains() == *gains)
    }
}

/// The equalizer setting shared between the app and the audio output.
///
/// A sequence lock: `version` is odd while the app is writing, so the audio
/// callback never waits and never uses half of one preset and half of the
/// next; it keeps its filters and tries again on the next frame.
#[derive(Debug, Default)]
pub struct EqControl {
    enabled: AtomicBool,
    gains: [AtomicU32; 10],
    version: AtomicU64,
}

impl EqControl {
    /// Publish new settings. The app is the only writer.
    pub fn set(&self, settings: &EqSettings) {
        let settings = settings.clamped();
        self.version.fetch_add(1, Ordering::Relaxed);
        fence(Ordering::Release);
        self.enabled.store(settings.enabled, Ordering::Relaxed);
        for (slot, gain) in self.gains.iter().zip(settings.gains) {
            slot.store(gain.to_bits(), Ordering::Relaxed);
        }
        self.version.fetch_add(1, Ordering::Release);
    }

    /// The settings and their version, or `None` while a write is under way.
    fn snapshot(&self) -> Option<(EqSettings, u64)> {
        let before = self.version.load(Ordering::Acquire);
        if before % 2 == 1 {
            return None;
        }
        let settings = EqSettings {
            enabled: self.enabled.load(Ordering::Relaxed),
            gains: std::array::from_fn(|i| f32::from_bits(self.gains[i].load(Ordering::Relaxed))),
        };
        fence(Ordering::Acquire);
        (self.version.load(Ordering::Relaxed) == before).then_some((settings, before))
    }
}

/// Normalized biquad coefficients (a0 = 1).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Coeffs {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

impl Coeffs {
    /// One band from the Audio EQ Cookbook: a low shelf for the lowest band,
    /// a high shelf for the highest and octave-wide peaks between.
    fn band(index: usize, gain_db: f32, sample_rate: f32) -> Self {
        let a = 10f32.powf(gain_db / 40.0);
        let w0 = std::f32::consts::TAU * BANDS[index] / sample_rate;
        let (sin, cos) = w0.sin_cos();
        let (b0, b1, b2, a0, a1, a2) = if index == 0 || index == BANDS.len() - 1 {
            // Shelf slope 1.
            let two_sqrt_a_alpha = 2.0 * a.sqrt() * sin / std::f32::consts::SQRT_2;
            let (ap, am) = (a + 1.0, a - 1.0);
            if index == 0 {
                (
                    a * (ap - am * cos + two_sqrt_a_alpha),
                    2.0 * a * (am - ap * cos),
                    a * (ap - am * cos - two_sqrt_a_alpha),
                    ap + am * cos + two_sqrt_a_alpha,
                    -2.0 * (am + ap * cos),
                    ap + am * cos - two_sqrt_a_alpha,
                )
            } else {
                (
                    a * (ap + am * cos + two_sqrt_a_alpha),
                    -2.0 * a * (am + ap * cos),
                    a * (ap + am * cos - two_sqrt_a_alpha),
                    ap - am * cos + two_sqrt_a_alpha,
                    2.0 * (am - ap * cos),
                    ap - am * cos - two_sqrt_a_alpha,
                )
            }
        } else {
            let alpha = sin / (2.0 * std::f32::consts::SQRT_2);
            (
                1.0 + alpha * a,
                -2.0 * cos,
                1.0 - alpha * a,
                1.0 + alpha / a,
                -2.0 * cos,
                1.0 - alpha / a,
            )
        };
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }
}

impl Coeffs {
    /// This filter's gain at `w` radians per sample.
    fn magnitude(&self, w: f32) -> f32 {
        // |b0 + b1 z^-1 + b2 z^-2| / |1 + a1 z^-1 + a2 z^-2| at z = e^(iw).
        let (s1, c1) = w.sin_cos();
        let (s2, c2) = (2.0 * w).sin_cos();
        let num = (self.b0 + self.b1 * c1 + self.b2 * c2).hypot(self.b1 * s1 + self.b2 * s2);
        let den = (1.0 + self.a1 * c1 + self.a2 * c2).hypot(self.a1 * s1 + self.a2 * s2);
        num / den
    }
}

/// One band's memory for one channel (direct form I, which stays stable
/// when the coefficients change under it).
#[derive(Clone, Copy, Debug, Default)]
struct History {
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

/// The most channels the equalizer shapes; a source with more plays as is.
const MAX_CHANNELS: usize = 8;
/// How long a change crossfades from the old curve to the new, in frames
/// (about 20 ms at 48 kHz).
const FADE_FRAMES: u32 = 1024;

/// One curve: each band's filter (`None` where it is flat), the gain that
/// keeps the curve's loudest point under full scale, and the filters' memory.
#[derive(Clone, Copy)]
struct Curve {
    stages: [Option<Coeffs>; 10],
    active: bool,
    preamp: f32,
    /// `[channel][band]`.
    history: [[History; 10]; MAX_CHANNELS],
}

impl Curve {
    const FLAT: Curve = Curve {
        stages: [None; 10],
        active: false,
        preamp: 1.0,
        history: [[History {
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }; 10]; MAX_CHANNELS],
    };

    fn process(&mut self, channel: usize, sample: f32) -> f32 {
        if !self.active {
            return sample;
        }
        let mut x = sample;
        for (c, h) in self.stages.iter().zip(self.history[channel].iter_mut()) {
            let Some(c) = c else { continue };
            let y = c.b0 * x + c.b1 * h.x1 + c.b2 * h.x2 - c.a1 * h.y1 - c.a2 * h.y2;
            h.x2 = h.x1;
            h.x1 = x;
            h.y2 = h.y1;
            h.y1 = y;
            x = y;
        }
        // Scaled after the filters, so their memory stays in the input's
        // own scale when the preamp changes.
        x * self.preamp
    }

    /// The highest point of the whole curve, sampled every twelfth of an
    /// octave from 20 Hz, and at DC and Nyquist, where the shelves peak.
    fn peak_gain(&self, sample_rate: f32) -> f32 {
        let gain_at = |w: f32| -> f32 {
            self.stages
                .iter()
                .flatten()
                .map(|c| c.magnitude(w))
                .product()
        };
        let nyquist = sample_rate / 2.0;
        let mut peak = gain_at(0.0).max(gain_at(std::f32::consts::PI));
        let mut freq = 20.0f32;
        while freq < nyquist {
            peak = peak.max(gain_at(std::f32::consts::TAU * freq / sample_rate));
            freq *= 2f32.powf(1.0 / 12.0);
        }
        peak
    }
}

/// A source with the equalizer applied. Everything it needs lives inline,
/// so the audio callback never allocates or frees memory for it.
pub struct Equalized<S> {
    inner: S,
    control: Arc<EqControl>,
    seen: u64,
    channels: usize,
    sample_rate: f32,
    curve: Curve,
    /// The curve before the last change, faded out over `fade_left` frames.
    old: Curve,
    fade_left: u32,
    channel: usize,
}

impl<S: Source> Equalized<S> {
    pub fn new(inner: S, control: Arc<EqControl>) -> Self {
        let channels = usize::from(inner.channels().get());
        let sample_rate = inner.sample_rate().get() as f32;
        let mut eq = Self {
            inner,
            control,
            seen: u64::MAX,
            channels,
            sample_rate,
            curve: Curve::FLAT,
            old: Curve::FLAT,
            fade_left: 0,
            channel: 0,
        };
        eq.reload();
        // The first curve applies from the first sample, with nothing to
        // fade from.
        eq.fade_left = 0;
        eq
    }

    /// Take up new settings, unless the app is writing them right now.
    fn reload(&mut self) {
        let Some((settings, version)) = self.control.snapshot() else {
            return;
        };
        self.seen = version;
        let shapes = settings.shapes_sound() && self.channels <= MAX_CHANNELS;
        let nyquist_margin = self.sample_rate * 0.45;
        let mut next = self.curve;
        for (band, &gain) in settings.gains.iter().enumerate() {
            let stage = (shapes && gain != 0.0 && BANDS[band] < nyquist_margin)
                .then(|| Coeffs::band(band, gain, self.sample_rate));
            if stage.is_some() && stage != next.stages[band] {
                // A changed or re-enabled band starts from silence: memory
                // built under other coefficients would swing far past the
                // new curve, while a fresh filter just settles into it.
                for channel in &mut next.history {
                    channel[band] = History::default();
                }
            }
            next.stages[band] = stage;
        }
        next.active = next.stages.iter().any(Option::is_some);
        next.preamp = 1.0 / next.peak_gain(self.sample_rate).max(1.0);
        if !self.curve.active && !next.active {
            return;
        }
        // Fade across while the changed bands settle; this also fades the
        // switch on and off.
        self.old = self.curve;
        self.curve = next;
        self.fade_left = FADE_FRAMES;
    }
}

impl<S: Source> Iterator for Equalized<S> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        let sample = self.inner.next()?;
        let channel = self.channel;
        self.channel = (channel + 1) % self.channels;
        // A change waits for the last one's fade to finish, so each fade
        // starts from a whole curve rather than a half-blended one.
        if channel == 0
            && self.fade_left == 0
            && self.control.version.load(Ordering::Relaxed) != self.seen
        {
            self.reload();
        }
        if self.channels > MAX_CHANNELS {
            return Some(sample);
        }
        let new = self.curve.process(channel, sample);
        let out = if self.fade_left > 0 {
            let old = self.old.process(channel, sample);
            let t = self.fade_left as f32 / FADE_FRAMES as f32;
            if self.channel == 0 {
                self.fade_left -= 1;
            }
            new + (old - new) * t
        } else if self.curve.active {
            new
        } else {
            return Some(sample);
        };
        // The preamp keeps steady tones in range; a sharp edge can still
        // ring a little past full scale, so cap it rather than let it wrap.
        Some(out.clamp(-1.0, 1.0))
    }
}

impl<S: Source> Source for Equalized<S> {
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

    const RATE: u32 = 48_000;

    fn sine(freq: f32, channels: u16) -> Vec<f32> {
        (0..RATE as usize)
            .flat_map(|i| {
                let s = (std::f32::consts::TAU * freq * i as f32 / RATE as f32).sin() * 0.5;
                std::iter::repeat_n(s, usize::from(channels))
            })
            .collect()
    }

    fn equalize(input: &[f32], channels: u16, control: &Arc<EqControl>) -> Vec<f32> {
        let source = SamplesBuffer::new(
            NonZero::new(channels).unwrap(),
            NonZero::new(RATE).unwrap(),
            input.to_vec(),
        );
        Equalized::new(source, control.clone()).collect()
    }

    /// Level change in dB, ignoring the first 100 ms while the filters settle.
    fn gain_db(input: &[f32], output: &[f32]) -> f32 {
        let skip = input.len() / 10;
        let rms = |s: &[f32]| (s[skip..].iter().map(|x| x * x).sum::<f32>()).sqrt();
        20.0 * (rms(output) / rms(input)).log10()
    }

    fn control(enabled: bool, gains: [f32; 10]) -> Arc<EqControl> {
        let control = Arc::new(EqControl::default());
        control.set(&EqSettings { enabled, gains });
        control
    }

    #[test]
    fn off_or_flat_leaves_the_audio_untouched() {
        let input = sine(1000.0, 2);
        let boosted = Preset::BassBoost.gains();
        for control in [control(false, boosted), control(true, [0.0; 10])] {
            assert_eq!(equalize(&input, 2, &control), input);
        }
    }

    #[test]
    fn a_band_lifts_its_own_frequency_against_the_rest() {
        let mut gains = [0.0; 10];
        gains[5] = 6.0;
        let control = control(true, gains);
        // The 6 dB boost is taken back off the whole signal so it can't clip,
        // so 1 kHz comes out level and the rest 6 dB quieter.
        let at_1k = sine(1000.0, 1);
        let at_125 = sine(125.0, 1);
        let mid = gain_db(&at_1k, &equalize(&at_1k, 1, &control));
        let low = gain_db(&at_125, &equalize(&at_125, 1, &control));
        assert!(mid.abs() < 0.5, "1 kHz moved {mid} dB");
        assert!((low + 6.0).abs() < 0.5, "125 Hz moved {low} dB");
    }

    #[test]
    fn the_shelves_reach_the_ends_of_the_range() {
        let mut gains = [0.0; 10];
        gains[0] = -12.0;
        gains[9] = -12.0;
        let control = control(true, gains);
        for freq in [20.0, 20_000.0] {
            let input = sine(freq, 1);
            let db = gain_db(&input, &equalize(&input, 1, &control));
            assert!(db < -9.0, "{freq} Hz moved only {db} dB");
        }
        let input = sine(1000.0, 1);
        let db = gain_db(&input, &equalize(&input, 1, &control));
        assert!(db.abs() < 0.5, "1 kHz moved {db} dB");
    }

    #[test]
    fn a_change_reaches_audio_already_playing() {
        let control = control(false, [0.0; 10]);
        let input = sine(125.0, 2);
        let source = SamplesBuffer::new(
            NonZero::new(2).unwrap(),
            NonZero::new(RATE).unwrap(),
            input.clone(),
        );
        let mut eq = Equalized::new(source, control.clone());
        let half = input.len() / 2;
        let first: Vec<f32> = eq.by_ref().take(half).collect();
        assert_eq!(first, input[..half]);
        let mut cut = [0.0; 10];
        cut[2] = -12.0;
        control.set(&EqSettings {
            enabled: true,
            gains: cut,
        });
        let rest: Vec<f32> = eq.collect();
        let db = gain_db(&input[half..], &rest);
        assert!(db < -9.0, "125 Hz moved only {db} dB after the change");
    }

    #[test]
    fn boosted_tones_stay_under_full_scale() {
        let mut middle = [0.0; 10];
        middle[4..7].copy_from_slice(&[12.0; 3]);
        let mut top = [0.0; 10];
        top[9] = 12.0;
        let mut bottom = [0.0; 10];
        bottom[0] = 12.0;
        let cases = [
            (bottom, vec![10.0, 16.0, 32.0]),
            (middle, vec![400.0, 700.0, 1000.0, 1400.0, 2500.0]),
            (top, vec![16_000.0, 20_000.0, 22_000.0, 23_500.0]),
        ];
        for (gains, freqs) in cases {
            let control = control(true, gains);
            for freq in freqs {
                // Just under full scale, and the result must stay strictly
                // under it: the preamp alone does this, not the final cap.
                let loud: Vec<f32> = sine(freq, 1).iter().map(|s| s * 1.96).collect();
                let out = equalize(&loud, 1, &control);
                let peak = out[out.len() / 10..]
                    .iter()
                    .fold(0.0f32, |m, s| m.max(s.abs()));
                assert!(peak < 1.0, "{freq} Hz peaks at {peak}");
            }
        }
    }

    #[test]
    fn the_worst_input_never_leaves_the_output_range() {
        let mut gains = [-12.0; 10];
        gains[8] = 12.0;
        gains[9] = 12.0;
        let control = control(true, gains);
        // The equalizer's own impulse response, preamp included.
        let mut impulse = vec![0.0f32; 256];
        impulse[0] = 1.0;
        let response = equalize(&impulse, 1, &control);
        // Played backwards as signs, it lines every tap up at the last
        // sample: the most any full-scale input can reach.
        let reach: f32 = response.iter().map(|h| h.abs()).sum();
        assert!(
            reach > 1.0,
            "this curve can't overshoot ({reach}), pick another"
        );
        let worst: Vec<f32> = response.iter().rev().map(|h| h.signum()).collect();
        let out = equalize(&worst, 1, &control);
        assert!(out.iter().all(|s| (-1.0..=1.0).contains(s)));
    }

    #[test]
    fn a_band_brought_back_starts_from_silence() {
        let mut both = [0.0; 10];
        both[2] = 6.0;
        both[5] = 12.0;
        let mut one = both;
        one[5] = 0.0;
        let control = control(true, both);
        // A tone, then silence for a second while 1 kHz is bypassed, then
        // 1 kHz back on: only the silence may come out.
        let mut input: Vec<f32> = sine(1000.0, 1)[..RATE as usize / 2].to_vec();
        input.resize(input.len() + RATE as usize + 4800, 0.0);
        let source =
            SamplesBuffer::new(NonZero::new(1).unwrap(), NonZero::new(RATE).unwrap(), input);
        let mut eq = Equalized::new(source, control.clone());
        eq.by_ref().take(RATE as usize / 2).for_each(drop);
        control.set(&EqSettings {
            enabled: true,
            gains: one,
        });
        eq.by_ref().take(RATE as usize).for_each(drop);
        control.set(&EqSettings {
            enabled: true,
            gains: both,
        });
        let loudest = eq.fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(loudest < 1e-4, "an old tone came back at {loudest}");
    }

    #[test]
    fn the_audio_side_never_sees_half_a_change() {
        let control = Arc::new(EqControl::default());
        let a = EqSettings {
            enabled: true,
            gains: Preset::BassBoost.gains(),
        };
        let b = EqSettings {
            enabled: false,
            gains: Preset::Treble.gains(),
        };
        control.set(&a);
        let writer = {
            let control = control.clone();
            std::thread::spawn(move || {
                for i in 0..200_000 {
                    control.set(if i % 2 == 0 { &b } else { &a });
                }
            })
        };
        let mut seen = 0;
        while !writer.is_finished() {
            if let Some((settings, _)) = control.snapshot() {
                assert!(settings == a || settings == b, "torn read {settings:?}");
                seen += 1;
            }
        }
        writer.join().unwrap();
        assert!(seen > 0);
    }

    #[test]
    fn changing_the_curve_mid_song_does_not_jump() {
        let mut up = [0.0; 10];
        up[0] = 12.0;
        let mut down = [0.0; 10];
        down[0] = -12.0;
        let control = control(true, up);
        // A steady level settles at 0.9 under the boost and at about 0.23
        // under the cut; the change must glide between them.
        let source = SamplesBuffer::new(
            NonZero::new(1).unwrap(),
            NonZero::new(RATE).unwrap(),
            vec![0.9; RATE as usize * 2],
        );
        let mut eq = Equalized::new(source, control.clone());
        let before: Vec<f32> = eq.by_ref().take(RATE as usize).collect();
        control.set(&EqSettings {
            enabled: true,
            gains: down,
        });
        let after: Vec<f32> = eq.collect();
        let settled = before[before.len() - 1];
        let loudest = after.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            loudest <= settled + 0.01,
            "jumped to {loudest} from {settled}"
        );
        let end = after[after.len() - 1];
        assert!((end - 0.9 / 4.0).abs() < 0.01, "settled at {end}");
    }

    #[test]
    fn switching_on_mid_song_does_not_click() {
        // A boost elsewhere turns this 1 kHz tone down to a quarter to make
        // room; that has to glide, not drop in one sample.
        let mut bass = [0.0; 10];
        bass[2] = 12.0;
        let control = control(false, bass);
        let source = SamplesBuffer::new(
            NonZero::new(1).unwrap(),
            NonZero::new(RATE).unwrap(),
            sine(1000.0, 1),
        );
        let mut eq = Equalized::new(source, control.clone());
        // Switched on a quarter period past a zero crossing, at the tone's
        // peak, where a sudden change jumps the furthest.
        let before: Vec<f32> = eq.by_ref().take(RATE as usize / 2 + 12).collect();
        control.set(&EqSettings {
            enabled: true,
            gains: bass,
        });
        let after: Vec<f32> = eq.collect();
        let steepest = |s: &[f32]| s.windows(2).fold(0.0f32, |m, w| m.max((w[1] - w[0]).abs()));
        let normal = steepest(&before);
        let mut joined = before[before.len() - 1..].to_vec();
        joined.extend_from_slice(&after);
        let worst = steepest(&joined);
        assert!(worst <= normal * 1.05, "a step of {worst} against {normal}");
    }

    #[test]
    fn a_second_change_during_a_fade_does_not_click() {
        // Like a slider dragged a step every frame: each change lands while
        // the one before is still fading in.
        let mut bass = [0.0; 10];
        bass[2] = 12.0;
        let mut more = bass;
        more[3] = 12.0;
        let control = control(false, bass);
        let source = SamplesBuffer::new(
            NonZero::new(1).unwrap(),
            NonZero::new(RATE).unwrap(),
            sine(1000.0, 1),
        );
        let mut eq = Equalized::new(source, control.clone());
        let mut out: Vec<f32> = eq.by_ref().take(RATE as usize / 2 + 12).collect();
        let normal = out
            .windows(2)
            .fold(0.0f32, |m, w| m.max((w[1] - w[0]).abs()));
        for (step, gains) in [bass, more, bass, more].into_iter().enumerate() {
            control.set(&EqSettings {
                enabled: step % 2 == 0,
                gains,
            });
            out.extend(eq.by_ref().take(FADE_FRAMES as usize / 3));
        }
        out.extend(eq);
        let worst = out
            .windows(2)
            .fold(0.0f32, |m, w| m.max((w[1] - w[0]).abs()));
        assert!(worst <= normal * 1.05, "a step of {worst} against {normal}");
    }

    #[test]
    fn saved_gains_are_kept_in_range() {
        let mut gains = [0.0; 10];
        gains[0] = 40.0;
        gains[1] = -40.0;
        gains[2] = f32::NAN;
        let clamped = EqSettings {
            enabled: true,
            gains,
        }
        .clamped();
        assert_eq!(clamped.gains[..3], [12.0, -12.0, 0.0]);
    }

    #[test]
    fn every_preset_is_recognised_and_in_range() {
        for preset in Preset::ALL {
            assert_eq!(Preset::matching(&preset.gains()), Some(preset));
            assert!(preset.gains().iter().all(|g| g.abs() <= MAX_GAIN_DB));
        }
        let mut custom = Preset::Vocal.gains();
        custom[0] += 0.5;
        assert_eq!(Preset::matching(&custom), None);
    }
}
