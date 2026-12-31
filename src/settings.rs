//! User preferences, stored as one readable JSON file and written atomically.
//
// Follows Spotifast (MIT), src/settings.rs: plain JSON with `#[serde(default)]`
// so missing or unknown fields stay backward compatible.

use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::backend::write_file_atomic;
use crate::equalizer::EqSettings;
use crate::output::OutputDevice;
use crate::theme::ThemeMode;

fn default_volume() -> f32 {
    1.0
}

fn default_autoplay() -> bool {
    true
}

fn default_zoom() -> f32 {
    1.0
}

/// The interface zoom Settings and Cmd+Plus/Minus may choose, from half to
/// double size.
pub const ZOOM_MIN: f32 = 0.5;
pub const ZOOM_MAX: f32 = 2.0;

/// `zoom` kept within [`ZOOM_MIN`]..=[`ZOOM_MAX`] in steps of 10%, or 100%
/// when it is not a number.
pub fn clamp_zoom(zoom: f32) -> f32 {
    if !zoom.is_finite() {
        return default_zoom();
    }
    ((zoom * 10.0).round() / 10.0).clamp(ZOOM_MIN, ZOOM_MAX)
}

/// How YumuZip picks follow-up songs for Autoplay and Start radio.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RadioMode {
    /// Blend the seed artist's tracks with tracks from "Fans might also like"
    /// similar artists (and matching YouTube radio hits) so brand-new releases
    /// stay on-vibe instead of drifting into unrelated filler.
    #[default]
    SimilarArtists,
    /// Use YouTube Music's default song radio mix directly.
    YouTubeRadio,
}

impl RadioMode {
    pub const ALL: [Self; 2] = [Self::SimilarArtists, Self::YouTubeRadio];

    pub fn label(self) -> &'static str {
        match self {
            Self::SimilarArtists => "Similar artists",
            Self::YouTubeRadio => "YouTube radio",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::SimilarArtists => {
                "Blend the artist and similar artists so new releases stay on-vibe."
            }
            Self::YouTubeRadio => "Use YouTube Music's default song radio mix.",
        }
    }
}

/// What happens when the playing song ends: carry on (`Off`), go round the
/// queue again (`All`) or play the same song again (`One`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepeatMode {
    #[default]
    Off,
    All,
    One,
}

impl RepeatMode {
    /// The mode the Repeat button moves to next: Off, All, One, Off.
    pub fn cycled(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }
}

/// Which GitHub release channel YumuZip checks for updates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    /// Tested, versioned releases (recommended).
    #[default]
    Stable,
    /// Daily prerelease builds from `main` with the latest changes.
    Nightly,
}

impl UpdateChannel {
    pub const ALL: [Self; 2] = [Self::Stable, Self::Nightly];

    pub fn label(self) -> &'static str {
        match self {
            Self::Stable => "Stable",
            Self::Nightly => "Nightly",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Stable => "Tested versioned releases (recommended).",
            Self::Nightly => "Builds between stable releases, with the latest fixes and features.",
        }
    }
}

/// Saved user preferences for the app window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeMode,
    /// The accent color picked instead of the theme's own, as "#rrggbb".
    #[serde(default, with = "hex_color")]
    pub accent: Option<[u8; 3]>,
    /// Remembered listening volume from `0.0` to `1.0`.
    #[serde(default = "default_volume")]
    pub volume: f32,
    /// Whether audio output is muted (preserving `volume` for unmute).
    #[serde(default)]
    pub muted: bool,
    /// Whether a radio of the last song carries on when the queue ends.
    #[serde(default = "default_autoplay")]
    pub autoplay: bool,
    /// Whether new queues and up-next tracks play in shuffled order.
    #[serde(default)]
    pub shuffle: bool,
    /// Whether the queue or the playing song repeats.
    #[serde(default)]
    pub repeat: RepeatMode,
    /// How Autoplay and Start radio pick follow-up songs.
    #[serde(default)]
    pub radio_mode: RadioMode,
    /// Which release channel to check for updates (Stable or Nightly).
    #[serde(default)]
    pub update_channel: UpdateChannel,
    /// How large the interface is drawn, 1.0 being 100%.
    #[serde(default = "default_zoom")]
    pub zoom: f32,
    /// Whether pages and the player bar take their color from the playing
    /// song's cover.
    #[serde(default)]
    pub color_from_art: bool,
    /// Whether loud songs are turned down to a common level.
    #[serde(default = "default_normalize_volume")]
    pub normalize_volume: bool,
    /// Whether the equalizer is on and its band gains.
    #[serde(default, deserialize_with = "equalizer_or_default")]
    pub equalizer: EqSettings,
    /// The speakers or headphones to play through, or the system's default.
    pub output: Option<OutputDevice>,
}

fn default_normalize_volume() -> bool {
    true
}

fn equalizer_or_default<'de, D: serde::Deserializer<'de>>(
    value: D,
) -> Result<EqSettings, D::Error> {
    let value = serde_json::Value::deserialize(value)?;
    Ok(serde_json::from_value::<EqSettings>(value)
        .unwrap_or_default()
        .clamped())
}

/// A color as "#rrggbb", or null. Anything else reads as none.
mod hex_color {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(color: &Option<[u8; 3]>, out: S) -> Result<S::Ok, S::Error> {
        color
            .map(|[r, g, b]| format!("#{r:02x}{g:02x}{b:02x}"))
            .serialize(out)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(value: D) -> Result<Option<[u8; 3]>, D::Error> {
        let value = serde_json::Value::deserialize(value)?;
        Ok(value.as_str().and_then(|text| {
            let digits = text
                .strip_prefix('#')
                .filter(|d| d.len() == 6 && !d.starts_with('+'))?;
            let [_, r, g, b] = u32::from_str_radix(digits, 16).ok()?.to_be_bytes();
            Some([r, g, b])
        }))
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::default(),
            accent: None,
            volume: default_volume(),
            muted: false,
            autoplay: default_autoplay(),
            shuffle: false,
            repeat: RepeatMode::default(),
            radio_mode: RadioMode::default(),
            update_channel: UpdateChannel::default(),
            zoom: default_zoom(),
            color_from_art: false,
            normalize_volume: default_normalize_volume(),
            equalizer: EqSettings::default(),
            output: None,
        }
    }
}

impl Settings {
    /// Active output volume (`0.0` when muted, otherwise `volume`).
    pub fn effective_volume(&self) -> f32 {
        if self.muted { 0.0 } else { self.volume }
    }

    /// Load settings from `path`, falling back to defaults if the file is
    /// missing, unreadable, or malformed. A value this version cannot read (a
    /// theme saved by a newer one, say) falls back alone, keeping the others.
    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let mut fields: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&raw).unwrap_or_default();
        fields.retain(|name, value| {
            let alone = serde_json::Map::from_iter([(name.clone(), value.clone())]);
            serde_json::from_value::<Self>(alone.into()).is_ok()
        });
        let mut parsed: Self = serde_json::from_value(fields.into()).unwrap_or_default();
        if !parsed.volume.is_finite() {
            parsed.volume = default_volume();
        } else {
            parsed.volume = parsed.volume.clamp(0.0, 1.0);
        }
        parsed.zoom = clamp_zoom(parsed.zoom);
        parsed
    }

    /// Write settings atomically to `path` as pretty-printed JSON.
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        let mut json = serde_json::to_string_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        json.push('\n');
        write_file_atomic(path, &json, false)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "yumu-settings-test-{label}-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn missing_file_returns_defaults() {
        let dir = TestDir::new("missing");
        let loaded = Settings::load_from(&dir.path("settings.json"));
        assert_eq!(loaded, Settings::default());
        assert_eq!(loaded.theme, ThemeMode::Dark);
    }

    #[test]
    fn every_theme_round_trips_and_an_unknown_one_keeps_the_rest() {
        let dir = TestDir::new("themes");
        let path = dir.path("settings.json");
        for theme in ThemeMode::ALL {
            let saved = Settings {
                theme,
                ..Settings::default()
            };
            saved.save_to(&path).unwrap();
            assert_eq!(Settings::load_from(&path), saved);
        }
        fs::write(&path, r#"{"theme": "sepia", "volume": 0.4, "muted": true}"#).unwrap();
        let loaded = Settings::load_from(&path);
        assert_eq!(loaded.theme, ThemeMode::Dark);
        assert_eq!(loaded.volume, 0.4);
        assert!(loaded.muted);
    }

    #[test]
    fn save_and_load_round_trip_light_and_dark() {
        let dir = TestDir::new("roundtrip");
        let path = dir.path("nested/settings.json");

        let light = Settings {
            theme: ThemeMode::Light,
            accent: Some([0x0a, 0x8a, 0xff]),
            volume: 0.75,
            muted: false,
            autoplay: true,
            shuffle: true,
            repeat: RepeatMode::One,
            radio_mode: RadioMode::YouTubeRadio,
            update_channel: UpdateChannel::Nightly,
            zoom: 1.0,
            color_from_art: false,
            normalize_volume: false,
            equalizer: EqSettings {
                enabled: true,
                gains: [6.0, 5.0, 4.0, 2.0, 0.0, 0.0, 0.0, -1.5, 0.0, 0.0],
            },
            output: Some(OutputDevice {
                id: "coreaudio:headphones".into(),
                name: "Headphones".into(),
            }),
        };
        light.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path), light);

        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("\"theme\": \"light\""));
        assert!(raw.contains("\"accent\": \"#0a8aff\""));
        assert!(raw.ends_with('\n'));

        let dark_muted = Settings {
            theme: ThemeMode::Dark,
            accent: None,
            volume: 0.2,
            muted: true,
            autoplay: false,
            shuffle: false,
            repeat: RepeatMode::Off,
            radio_mode: RadioMode::SimilarArtists,
            update_channel: UpdateChannel::Stable,
            zoom: 1.0,
            color_from_art: false,
            normalize_volume: false,
            equalizer: EqSettings::default(),
            output: None,
        };
        dark_muted.save_to(&path).unwrap();
        let loaded = Settings::load_from(&path);
        assert_eq!(loaded, dark_muted);
        assert_eq!(loaded.effective_volume(), 0.0);
    }

    #[test]
    fn corrupt_and_unknown_values_fall_back_to_defaults() {
        let dir = TestDir::new("corrupt");
        let path = dir.path("settings.json");

        fs::write(&path, "{ not valid json").unwrap();
        assert_eq!(Settings::load_from(&path), Settings::default());

        fs::write(&path, r#"{"theme": "neon-future"}"#).unwrap();
        assert_eq!(Settings::load_from(&path), Settings::default());

        fs::write(&path, r#"{"theme": "dark", "volume": 5.0}"#).unwrap();
        assert_eq!(Settings::load_from(&path).volume, 1.0);

        fs::write(&path, r#"{"theme": "dark", "volume": -2.0}"#).unwrap();
        assert_eq!(Settings::load_from(&path).volume, 0.0);

        fs::write(&path, r#"{"theme": "dark", "repeat": "forever"}"#).unwrap();
        assert_eq!(Settings::load_from(&path).repeat, RepeatMode::Off);
        for accent in [
            r##""#12345""##,
            r##""#gggggg""##,
            r##""#+12345""##,
            r#""red""#,
            "7",
        ] {
            let json = format!(r#"{{"theme": "light", "accent": {accent}}}"#);
            fs::write(&path, json).unwrap();
            let loaded = Settings::load_from(&path);
            assert_eq!((loaded.theme, loaded.accent), (ThemeMode::Light, None));
        }
        fs::write(&path, r#"{"theme": "dark", "zoom": 9.0}"#).unwrap();
        assert_eq!(Settings::load_from(&path).zoom, ZOOM_MAX);
        fs::write(&path, r#"{"theme": "dark", "zoom": 1.26}"#).unwrap();
        assert_eq!(Settings::load_from(&path).zoom, 1.3, "kept to 10% steps");

        fs::write(
            &path,
            r#"{"theme": "dark", "equalizer": {"enabled": true, "gains": [1, 2]}}"#,
        )
        .unwrap();
        assert_eq!(Settings::load_from(&path).equalizer, EqSettings::default());
        fs::write(
            &path,
            r#"{"equalizer": {"enabled": true, "gains": [30, 0, 0, 0, 0, 0, 0, 0, 0, -30]}}"#,
        )
        .unwrap();
        let equalizer = Settings::load_from(&path).equalizer;
        fs::write(&path, r#"{"volume": 0.5, "output": 3}"#).unwrap();
        let loaded = Settings::load_from(&path);
        assert_eq!((loaded.volume, loaded.output), (0.5, None));
        assert!(equalizer.enabled);
        assert_eq!((equalizer.gains[0], equalizer.gains[9]), (12.0, -12.0));
    }

    #[test]
    fn one_unreadable_value_keeps_every_other_setting() {
        let dir = TestDir::new("one-bad");
        let path = dir.path("settings.json");
        let saved = Settings {
            theme: ThemeMode::Light,
            accent: Some([0x0a, 0x8a, 0xff]),
            volume: 0.4,
            muted: true,
            autoplay: false,
            shuffle: true,
            repeat: RepeatMode::All,
            radio_mode: RadioMode::YouTubeRadio,
            update_channel: UpdateChannel::Nightly,
            zoom: 1.2,
            color_from_art: true,
            normalize_volume: false,
            equalizer: EqSettings {
                enabled: true,
                gains: [3.0; 10],
            },
            output: Some(OutputDevice {
                id: "coreaudio:headphones".into(),
                name: "Headphones".into(),
            }),
        };
        let good = serde_json::to_value(&saved).unwrap();
        let defaults = serde_json::to_value(Settings::default()).unwrap();
        for key in good.as_object().unwrap().keys() {
            for bad in [serde_json::Value::Null, serde_json::json!(["?"])] {
                let mut file = good.clone();
                file[key] = bad.clone();
                fs::write(&path, file.to_string()).unwrap();

                let mut expected = good.clone();
                expected[key] = defaults[key].clone();
                let loaded = serde_json::to_value(Settings::load_from(&path)).unwrap();
                assert_eq!(loaded, expected, "{key}: {bad}");
            }
        }
    }

    #[test]
    fn unknown_and_missing_fields_are_tolerated() {
        let dir = TestDir::new("compat");
        let path = dir.path("settings.json");

        fs::write(&path, r#"{"theme": "light", "future_flag": true}"#).unwrap();
        assert_eq!(
            Settings::load_from(&path),
            Settings {
                theme: ThemeMode::Light,
                accent: None,
                volume: 1.0,
                muted: false,
                autoplay: true,
                shuffle: false,
                repeat: RepeatMode::Off,
                radio_mode: RadioMode::SimilarArtists,
                update_channel: UpdateChannel::Stable,
                zoom: 1.0,
                color_from_art: false,
                normalize_volume: true,
                equalizer: EqSettings::default(),
                output: None,
            }
        );

        fs::write(&path, r#"{"future_flag": true}"#).unwrap();
        assert_eq!(Settings::load_from(&path), Settings::default());
    }
}
