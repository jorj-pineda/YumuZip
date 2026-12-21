//! Colours and spacing for the app window: Spotifast's dark and light looks
//! with a red accent where Spotifast uses green.
//
// Adapted from Spotifast (MIT), src/theme.rs: the dark and light palette
// fields and how they map onto egui's visuals.

use eframe::egui::{self, Color32, CornerRadius, Stroke, Vec2};
use serde::{Deserialize, Serialize};

use crate::art_color::{contrast, from_hsl, hsl};

/// Which appearance the user picked, saved by name in settings.json.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Dark,
    /// Dark grey rather than near black.
    Graphite,
    /// Deep violet, with a purple accent.
    Purple,
    Light,
    /// Light with a lilac-grey tint and a purple accent.
    Lilac,
    /// Dark or Light, following the operating system as it changes.
    System,
}

impl ThemeMode {
    /// Every theme, in the order the Settings menu lists them.
    pub const ALL: [ThemeMode; 6] = [
        ThemeMode::Dark,
        ThemeMode::Graphite,
        ThemeMode::Purple,
        ThemeMode::Light,
        ThemeMode::Lilac,
        ThemeMode::System,
    ];

    /// What the Settings menu calls it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark theme",
            Self::Graphite => "Graphite theme",
            Self::Purple => "Purple theme",
            Self::Light => "Light theme",
            Self::Lilac => "Lilac theme",
            Self::System => "Match system",
        }
    }

    /// The colours to draw with. System is Dark here; [`Self::palette_for`]
    /// resolves it once the operating system's appearance is known.
    pub fn palette(self) -> Palette {
        match self {
            Self::Dark | Self::System => Palette::dark(),
            Self::Graphite => Palette::graphite(),
            Self::Purple => Palette::purple(),
            Self::Light => Palette::light(),
            Self::Lilac => Palette::lilac(),
        }
    }

    /// The colours to draw with when egui resolved the appearance to `theme`
    /// (the operating system's, for System).
    pub fn palette_for(self, theme: egui::Theme) -> Palette {
        match (self, theme) {
            (Self::System, egui::Theme::Light) => Palette::light(),
            _ => self.palette(),
        }
    }
}

/// Every colour the interface uses, so views never pick their own.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub dark: bool,
    /// Behind the main view.
    pub window: Color32,
    /// Behind the sidebar and the player bar, a step distinct from the window.
    pub panel: Color32,
    /// Buttons and fields at rest, then hovered, then pressed or selected.
    pub surface: Color32,
    pub surface_hover: Color32,
    pub surface_active: Color32,
    pub outline: Color32,
    /// The empty part of the seek bar and the volume slider, visible on the
    /// player bar so the slider reads as a slider even at zero.
    pub track: Color32,
    pub text: Color32,
    /// Less important text: artists under a title, hints.
    pub secondary: Color32,
    /// The red: the play button, the current page, progress.
    pub accent: Color32,
    /// Text and icons drawn on top of the accent.
    pub on_accent: Color32,
    /// The red as text or an icon on any background (the playing playlist),
    /// lighter or darker than the accent so it stays readable.
    pub accent_text: Color32,
    /// Errors. Amber rather than red so they never read as the accent.
    pub danger: Color32,
    pub shadow: Color32,
}

impl Palette {
    pub fn dark() -> Self {
        Self {
            dark: true,
            window: Color32::from_rgb(0x0f, 0x10, 0x12),
            panel: Color32::from_rgb(0x16, 0x17, 0x1a),
            surface: Color32::from_rgb(0x1f, 0x20, 0x24),
            surface_hover: Color32::from_rgb(0x29, 0x2a, 0x2f),
            surface_active: Color32::from_rgb(0x33, 0x34, 0x3a),
            outline: Color32::from_rgb(0x2b, 0x2c, 0x31),
            track: Color32::from_rgb(0x3a, 0x3b, 0x42),
            text: Color32::from_rgb(0xf4, 0xf4, 0xf5),
            secondary: Color32::from_rgb(0xa8, 0xaa, 0xb1),
            accent: Color32::from_rgb(0xd4, 0x2a, 0x40),
            on_accent: Color32::WHITE,
            accent_text: Color32::from_rgb(0xff, 0x7a, 0x8a),
            danger: Color32::from_rgb(0xf2, 0xb8, 0x5c),
            shadow: Color32::from_black_alpha(140),
        }
    }

    pub fn light() -> Self {
        Self {
            dark: false,
            window: Color32::from_rgb(0xf8, 0xf9, 0xfb),
            panel: Color32::from_rgb(0xff, 0xff, 0xff),
            surface: Color32::from_rgb(0xee, 0xf0, 0xf3),
            surface_hover: Color32::from_rgb(0xe3, 0xe6, 0xeb),
            surface_active: Color32::from_rgb(0xd7, 0xdb, 0xe1),
            outline: Color32::from_rgb(0xd5, 0xda, 0xe1),
            track: Color32::from_rgb(0xc3, 0xc8, 0xd0),
            text: Color32::from_rgb(0x14, 0x17, 0x1a),
            secondary: Color32::from_rgb(0x4a, 0x51, 0x5c),
            accent: Color32::from_rgb(0xc8, 0x1e, 0x37),
            on_accent: Color32::WHITE,
            accent_text: Color32::from_rgb(0xb0, 0x12, 0x2c),
            danger: Color32::from_rgb(0x8a, 0x50, 0x00),
            shadow: Color32::from_black_alpha(50),
        }
    }

    /// Dark grey: the dark theme's layout a few steps lighter, red accent.
    pub fn graphite() -> Self {
        Self {
            dark: true,
            window: Color32::from_rgb(0x1e, 0x1e, 0x21),
            panel: Color32::from_rgb(0x26, 0x26, 0x29),
            surface: Color32::from_rgb(0x30, 0x30, 0x34),
            surface_hover: Color32::from_rgb(0x3a, 0x3a, 0x3e),
            surface_active: Color32::from_rgb(0x44, 0x44, 0x49),
            outline: Color32::from_rgb(0x3c, 0x3c, 0x41),
            track: Color32::from_rgb(0x4e, 0x4e, 0x54),
            text: Color32::from_rgb(0xf4, 0xf4, 0xf5),
            secondary: Color32::from_rgb(0xc0, 0xc0, 0xc6),
            accent: Color32::from_rgb(0xd4, 0x2a, 0x40),
            on_accent: Color32::WHITE,
            accent_text: Color32::from_rgb(0xff, 0x9a, 0xa6),
            danger: Color32::from_rgb(0xf2, 0xb8, 0x5c),
            shadow: Color32::from_black_alpha(140),
        }
    }

    /// Deep violet backgrounds with a purple accent.
    pub fn purple() -> Self {
        Self {
            dark: true,
            window: Color32::from_rgb(0x13, 0x0e, 0x1c),
            panel: Color32::from_rgb(0x1b, 0x14, 0x27),
            surface: Color32::from_rgb(0x25, 0x1b, 0x34),
            surface_hover: Color32::from_rgb(0x30, 0x24, 0x42),
            surface_active: Color32::from_rgb(0x3a, 0x2c, 0x4f),
            outline: Color32::from_rgb(0x34, 0x28, 0x47),
            track: Color32::from_rgb(0x45, 0x37, 0x5e),
            text: Color32::from_rgb(0xf6, 0xf2, 0xfb),
            secondary: Color32::from_rgb(0xbf, 0xb3, 0xd3),
            accent: Color32::from_rgb(0x8b, 0x4c, 0xe0),
            on_accent: Color32::WHITE,
            accent_text: Color32::from_rgb(0xcd, 0xa8, 0xff),
            danger: Color32::from_rgb(0xf2, 0xb8, 0x5c),
            shadow: Color32::from_black_alpha(150),
        }
    }

    /// Light with a lilac-grey tint and a purple accent.
    pub fn lilac() -> Self {
        Self {
            dark: false,
            window: Color32::from_rgb(0xf3, 0xf1, 0xf7),
            panel: Color32::from_rgb(0xfb, 0xfa, 0xfd),
            surface: Color32::from_rgb(0xe9, 0xe5, 0xf0),
            surface_hover: Color32::from_rgb(0xdf, 0xda, 0xe9),
            surface_active: Color32::from_rgb(0xd3, 0xcd, 0xe0),
            outline: Color32::from_rgb(0xd0, 0xc9, 0xde),
            track: Color32::from_rgb(0xc9, 0xc1, 0xd9),
            text: Color32::from_rgb(0x1a, 0x16, 0x22),
            secondary: Color32::from_rgb(0x4b, 0x44, 0x58),
            accent: Color32::from_rgb(0x74, 0x38, 0xc4),
            on_accent: Color32::WHITE,
            accent_text: Color32::from_rgb(0x62, 0x2a, 0xae),
            danger: Color32::from_rgb(0x75, 0x44, 0x00),
            shadow: Color32::from_black_alpha(50),
        }
    }

    /// This palette with the accent the user picked, or unchanged without
    /// one. The pick keeps its hue, and is made lighter (on dark themes) or
    /// darker only as far as it takes to stay readable.
    pub fn with_accent(self, picked: Option<[u8; 3]>) -> Self {
        let Some(picked) = picked else {
            return self;
        };
        let readable = |backgrounds: &[Color32], ratio: f32| {
            let readable = |c: &Color32| backgrounds.iter().all(|&b| contrast(*c, b) >= ratio);
            let [r, g, b] = picked;
            let (hue, saturation, lightness) = hsl(picked.map(f32::from));
            let end = if self.dark { 1.0 } else { 0.0 };
            std::iter::once(Color32::from_rgb(r, g, b))
                .chain((1..=100).map(|step| {
                    let toward = lightness + (end - lightness) * step as f32 / 100.0;
                    from_hsl(hue, saturation, toward)
                }))
                .find(readable)
                .unwrap_or(self.text)
        };
        // Readable as text too: the playing song's title is drawn in it.
        let accent = readable(&[self.window, self.panel], 4.5);
        Self {
            accent,
            on_accent: if contrast(Color32::WHITE, accent) >= 4.5 {
                Color32::WHITE
            } else {
                Color32::BLACK
            },
            accent_text: readable(
                &[
                    self.window,
                    self.panel,
                    self.surface,
                    self.surface_hover,
                    self.surface_active,
                ],
                4.5,
            ),
            ..self
        }
    }
}

impl Default for Palette {
    fn default() -> Self {
        Self::dark()
    }
}

/// Paints egui's own widgets (buttons, fields, scroll bars) in the palette so
/// they match the custom views, and pins egui to the chosen light or dark
/// theme regardless of the OS appearance setting.
pub fn apply(ctx: &egui::Context, palette: &Palette) {
    let mut style = egui::Style::default();
    apply_to_style(&mut style, palette, crate::fonts::heading_family(ctx));
    let (theme, preference) = if palette.dark {
        (egui::Theme::Dark, egui::ThemePreference::Dark)
    } else {
        (egui::Theme::Light, egui::ThemePreference::Light)
    };
    ctx.set_style_of(theme, style);
    ctx.set_theme(preference);
}

/// Applies the user's choice. Match system gives egui both a dark and a light
/// style and lets it follow the operating system, so a change there shows on
/// the next frame with nothing for the app to watch.
pub fn apply_mode(ctx: &egui::Context, mode: ThemeMode, accent: Option<[u8; 3]>) {
    if mode != ThemeMode::System {
        apply(ctx, &mode.palette().with_accent(accent));
        return;
    }
    let heading = crate::fonts::heading_family(ctx);
    for (theme, palette) in [
        (egui::Theme::Dark, Palette::dark()),
        (egui::Theme::Light, Palette::light()),
    ] {
        let mut style = egui::Style::default();
        apply_to_style(&mut style, &palette.with_accent(accent), heading.clone());
        ctx.set_style_of(theme, style);
    }
    ctx.set_theme(egui::ThemePreference::System);
}

fn apply_to_style(style: &mut egui::Style, palette: &Palette, heading: egui::FontFamily) {
    let visuals = &mut style.visuals;
    *visuals = if palette.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    visuals.panel_fill = palette.panel;
    visuals.window_fill = palette.surface;
    visuals.extreme_bg_color = palette.surface;
    visuals.faint_bg_color = palette.surface;
    // Leave override_text_color unset so selected widgets (and text selection)
    // can use `selection.stroke.color` (white on red) while normal widgets use
    // `widgets.*.fg_stroke` (`palette.text`).
    visuals.override_text_color = None;
    visuals.weak_text_color = Some(palette.secondary);
    visuals.hyperlink_color = palette.text;
    visuals.error_fg_color = palette.danger;
    visuals.selection.bg_fill = palette.accent;
    visuals.selection.stroke = Stroke::new(1.0, palette.on_accent);
    visuals.window_stroke = Stroke::new(1.0, palette.outline);
    visuals.window_shadow.color = palette.shadow;
    visuals.popup_shadow.color = palette.shadow;
    visuals.text_cursor.stroke = Stroke::new(2.0, palette.accent);
    // A blinking cursor redraws the window twice a second for as long as the
    // search field has focus; a steady one keeps idle CPU at zero.
    visuals.text_cursor.blink = false;
    visuals.slider_trailing_fill = true;
    visuals.handle_shape = egui::style::HandleShape::Circle;

    let corner = CornerRadius::same(6);
    for widget in [
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        widget.corner_radius = corner;
        widget.bg_stroke = Stroke::NONE;
        widget.fg_stroke = Stroke::new(1.0, palette.text);
        widget.expansion = 0.0;
    }
    // egui draws a focused control (Tab key) in the active style; this outline
    // is what shows focus, even on the red selected entry.
    visuals.widgets.active.bg_stroke = Stroke::new(1.5, palette.text);
    visuals.widgets.noninteractive.bg_fill = palette.panel;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, palette.outline);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, palette.text);
    for (widget, fill) in [
        (&mut visuals.widgets.inactive, palette.surface),
        (&mut visuals.widgets.hovered, palette.surface_hover),
        (&mut visuals.widgets.active, palette.surface_active),
        (&mut visuals.widgets.open, palette.surface_hover),
    ] {
        widget.bg_fill = fill;
        widget.weak_bg_fill = fill;
    }

    if let Some(font) = style.text_styles.get_mut(&egui::TextStyle::Heading) {
        font.family = heading;
    }
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(12.0, 6.0);
    style.spacing.interact_size = Vec2::new(40.0, 28.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Accents hard to read on some theme: near its backgrounds, or with
    /// white text on them.
    const HARD_ACCENTS: [[u8; 3]; 8] = [
        [0, 0, 0],
        [255, 255, 255],
        [0x77, 0x77, 0x77],
        [255, 255, 0],
        [0, 0, 255],
        [0, 255, 0],
        [20, 20, 40],
        [250, 240, 250],
    ];

    #[test]
    fn text_is_readable_on_every_background_in_dark_and_light() {
        let themes = ThemeMode::ALL.map(ThemeMode::palette);
        let custom = themes
            .iter()
            .flat_map(|theme| HARD_ACCENTS.map(|accent| theme.with_accent(Some(accent))));
        for p in themes.into_iter().chain(custom) {
            for background in [
                p.window,
                p.panel,
                p.surface,
                p.surface_hover,
                p.surface_active,
            ] {
                assert!(
                    contrast(p.text, background) >= 7.0,
                    "{p:?} bg={background:?}",
                );
                assert!(
                    contrast(p.secondary, background) >= 4.5,
                    "{p:?} bg={background:?}",
                );
                assert!(
                    contrast(p.accent_text, background) >= 4.5,
                    "{p:?} bg={background:?}",
                );
                assert!(
                    contrast(p.danger, background) >= 4.5,
                    "{p:?} bg={background:?}",
                );
            }
            // The empty slider track stands out from the player bar. (The
            // filled part differs from it by hue, which this ratio ignores.)
            assert!(contrast(p.track, p.panel) >= 1.5, "{p:?}");
            // Text on a red button, and the red itself against the window.
            assert!(contrast(p.on_accent, p.accent) >= 4.5, "{p:?}");
            assert!(contrast(p.accent, p.window) >= 3.0, "{p:?}");
        }
    }

    #[test]
    fn a_readable_accent_is_used_as_picked_and_none_keeps_the_theme() {
        for theme in ThemeMode::ALL.map(ThemeMode::palette) {
            assert_eq!(theme.with_accent(None), theme);
            let [r, g, b] = if theme.dark {
                [0x4f, 0xc3, 0xf7]
            } else {
                [0x0b, 0x5a, 0x8a]
            };
            let picked = theme.with_accent(Some([r, g, b]));
            assert_eq!(picked.accent, Color32::from_rgb(r, g, b));
            assert_eq!(picked.window, theme.window);
        }
    }

    #[test]
    fn the_playing_songs_title_is_readable_in_any_picked_accent() {
        for theme in ThemeMode::ALL.map(ThemeMode::palette) {
            for accent in HARD_ACCENTS {
                let p = theme.with_accent(Some(accent));
                assert!(contrast(p.accent, p.window) >= 4.5, "{accent:?} {p:?}");
                assert!(contrast(p.accent, p.panel) >= 4.5, "{accent:?} {p:?}");
            }
        }
    }

    #[test]
    fn the_chosen_theme_wins_over_the_opposite_system_theme() {
        let ctx = egui::Context::default();
        for (palette, system_theme) in [
            (Palette::dark(), egui::Theme::Light),
            (Palette::graphite(), egui::Theme::Light),
            (Palette::purple(), egui::Theme::Light),
            (Palette::light(), egui::Theme::Dark),
            (Palette::lilac(), egui::Theme::Dark),
        ] {
            apply(&ctx, &palette);
            let input = egui::RawInput {
                system_theme: Some(system_theme),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |_| {});
            output.textures_delta.clear();
            let visuals = ctx.global_style().visuals.clone();
            assert_eq!(visuals.dark_mode, palette.dark);
            assert_eq!(visuals.selection.bg_fill, palette.accent);
            assert_eq!(visuals.selection.stroke.color, palette.on_accent);
            assert_eq!(visuals.panel_fill, palette.panel);
            assert!(
                visuals.widgets.active.bg_stroke.width > 0.0,
                "keyboard focus needs a visible outline"
            );
        }
    }
}
