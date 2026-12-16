//! A ten-band graphic equalizer applied on the audio output callback.
//!
//! The app writes the chosen gains into an [`EqControl`]; each playing
//! [`Equalized`] source reads it once per frame and recomputes its filters
//! only when the control changed. Off or flat, it passes samples through
//! untouched.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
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
#[derive(Debug, Default)]
pub struct EqControl {
    enabled: AtomicBool,
    gains: [AtomicU32; 10],
    version: AtomicU64,
}

impl EqControl {
    pub fn set(&self, settings: &EqSettings) {
        let settings = settings.clamped();
        self.enabled.store(settings.enabled, Ordering::Relaxed);
        for (slot, gain) in self.gains.iter().zip(settings.gains) {
            slot.store(gain.to_bits(), Ordering::Relaxed);
        }
        self.version.fetch_add(1, Ordering::Release);
    }

    fn get(&self) -> EqSettings {
        EqSettings {
            enabled: self.enabled.load(Ordering::Relaxed),
            gains: std::array::from_fn(|i| f32::from_bits(self.gains[i].load(Ordering::Relaxed))),
        }
    }
}

/// Normalized biquad coefficients (a0 = 1).
#[derive(Clone, Copy, Debug)]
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

/// One band's memory for one channel (direct form I, which stays stable
/// when the coefficients change under it).
#[derive(Clone, Copy, Debug, Default)]
struct History {
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

/// A source with the equalizer applied.
pub struct Equalized<S> {
    inner: S,
    control: Arc<EqControl>,
    seen: u64,
    channels: usize,
    sample_rate: f32,
    /// Bands that change the sound, with their coefficients. Empty when the
    /// equalizer is off or flat.
    stages: Vec<(usize, Coeffs)>,
    /// Scales the input down by the largest boost so it does not clip.
    preamp: f32,
    /// `[channel][band]`.
    history: Vec<[History; 10]>,
    channel: usize,
}

impl<S: Source> Equalized<S> {
    /// Allocates everything up front: the audio callback never does.
    pub fn new(inner: S, control: Arc<EqControl>) -> Self {
        let channels = usize::from(inner.channels().get());
        let sample_rate = inner.sample_rate().get() as f32;
        let mut eq = Self {
            inner,
            control,
            seen: 0,
            channels,
            sample_rate,
            stages: Vec::with_capacity(BANDS.len()),
            preamp: 1.0,
            history: vec![[History::default(); 10]; channels],
            channel: 0,
        };
        eq.reload();
        eq
    }

    fn reload(&mut self) {
        self.seen = self.control.version.load(Ordering::Acquire);
        let settings = self.control.get();
        let was_active = !self.stages.is_empty();
        self.stages.clear();
        self.preamp = 1.0;
        if !settings.shapes_sound() {
            return;
        }
        let nyquist_margin = self.sample_rate * 0.45;
        for (index, &gain) in settings.gains.iter().enumerate() {
            if gain != 0.0 && BANDS[index] < nyquist_margin {
                self.stages
                    .push((index, Coeffs::band(index, gain, self.sample_rate)));
            }
        }
        let boost = settings.gains.iter().copied().fold(0.0f32, f32::max);
        self.preamp = 10f32.powf(-boost / 20.0);
        if !was_active {
            // Old memory from before the equalizer was off would pop.
            for channel in &mut self.history {
                *channel = [History::default(); 10];
            }
        }
    }
}

impl<S: Source> Iterator for Equalized<S> {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        let sample = self.inner.next()?;
        let channel = self.channel;
        self.channel = (channel + 1) % self.channels;
        if channel == 0 && self.control.version.load(Ordering::Acquire) != self.seen {
            self.reload();
        }
        if self.stages.is_empty() {
            return Some(sample);
        }
        let history = &mut self.history[channel];
        let mut x = sample * self.preamp;
        for &(band, c) in &self.stages {
            let h = &mut history[band];
            let y = c.b0 * x + c.b1 * h.x1 + c.b2 * h.x2 - c.a1 * h.y1 - c.a2 * h.y2;
            h.x2 = h.x1;
            h.x1 = x;
            h.y2 = h.y1;
            h.y1 = y;
            x = y;
        }
        Some(x)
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
