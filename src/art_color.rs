//! Color from album art: one color picked from a cover, then fitted to the
//! theme so text drawn over it stays readable.
//!
//! [`cover_color`] runs on the backend's decode thread, once per decoded
//! cover. [`ArtTint::new`] is a few float operations the UI may run per frame.

use eframe::egui::{self, Color32};

use crate::theme::Palette;

/// Most pixels looked at per cover. A 224 px header has ~50,000; every
/// pixel past this adds time but no better color.
const MAX_SAMPLES: usize = 4096;

/// Hue buckets, 30° each.
const HUE_BUCKETS: usize = 12;

/// The cover's most prominent vivid color, or its average color when the
/// cover has too little color to pick one (black and white photos, grey
/// type). `None` when `rgba` holds no opaque pixel.
pub fn cover_color(rgba: &[u8]) -> Option<[u8; 3]> {
    let pixels = rgba.len() / 4;
    let step = pixels.div_ceil(MAX_SAMPLES).max(1);
    let mut buckets = [[0.0_f32; 4]; HUE_BUCKETS];
    let mut total = [0.0_f32; 3];
    let mut count = 0_usize;
    for px in rgba.as_chunks::<4>().0.iter().step_by(step) {
        if px[3] < 128 {
            continue;
        }
        let rgb = [f32::from(px[0]), f32::from(px[1]), f32::from(px[2])];
        for (sum, channel) in total.iter_mut().zip(rgb) {
            *sum += channel;
        }
        count += 1;
        let (hue, saturation, lightness) = hsl(rgb);
        // Near-black and near-white pixels read as no color at all.
        if saturation < 0.25 || !(0.12..=0.9).contains(&lightness) {
            continue;
        }
        let bucket = &mut buckets[((hue / 30.0) as usize).min(HUE_BUCKETS - 1)];
        // Weighted by saturation, so a vivid patch beats a wider dull one.
        for (sum, channel) in bucket.iter_mut().zip(rgb) {
            *sum += channel * saturation;
        }
        bucket[3] += saturation;
    }
    if count == 0 {
        return None;
    }
    let [r, g, b, weight] = buckets
        .into_iter()
        .max_by(|a, b| a[3].total_cmp(&b[3]))
        .unwrap_or_default();
    // A few colored pixels on a grey cover are not its color.
    if weight >= count as f32 * 0.05 {
        return Some([r, g, b].map(|sum| (sum / weight).round() as u8));
    }
    Some(total.map(|sum| (sum / count as f32).round() as u8))
}

/// Colors derived from one cover for the current theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArtTint {
    /// The top of the page's gradient, fading into the window color.
    pub page_top: Color32,
    /// The player bar's fill.
    pub bar: Color32,
}

impl ArtTint {
    pub fn new(cover: [u8; 3], palette: &Palette) -> Self {
        let (hue, saturation, _) = hsl(cover.map(f32::from));
        let saturation = saturation.min(0.55);
        // As bright as the theme's own colors there, so text, the seek bar
        // and the volume slider keep the contrast the theme was made with.
        // Lightness alone would not do: yellow is far brighter than blue at
        // the same lightness.
        let matching = |target: Color32| {
            let goal = luminance(target);
            let (mut low, mut high) = (0.0_f32, 1.0_f32);
            for _ in 0..16 {
                let mid = (low + high) / 2.0;
                if luminance(from_hsl(hue, saturation, mid)) < goal {
                    low = mid;
                } else {
                    high = mid;
                }
            }
            from_hsl(hue, saturation, (low + high) / 2.0)
        };
        Self {
            page_top: matching(palette.surface_active),
            bar: matching(palette.surface),
        }
    }
}

/// WCAG contrast ratio between two colors, from 1 (same) to 21.
pub fn contrast(a: Color32, b: Color32) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Relative luminance, as WCAG defines it for contrast.
fn luminance(color: Color32) -> f32 {
    let linear = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(color.r()) + 0.7152 * linear(color.g()) + 0.0722 * linear(color.b())
}

/// How far down the page the gradient fades into the window color.
const PAGE_GRADIENT_HEIGHT: f32 = 320.0;

/// Paint the page's gradient from `tint` at the top of `ui`'s panel down to
/// `window`, behind whatever the page draws next.
pub fn paint_page_gradient(ui: &egui::Ui, tint: Color32, window: Color32) {
    let panel = ui.clip_rect();
    let rect = egui::Rect::from_min_size(
        panel.min,
        egui::vec2(panel.width(), PAGE_GRADIENT_HEIGHT.min(panel.height())),
    );
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.left_top(), tint);
    mesh.colored_vertex(rect.right_top(), tint);
    mesh.colored_vertex(rect.left_bottom(), window);
    mesh.colored_vertex(rect.right_bottom(), window);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 2, 3);
    ui.painter().add(mesh);
}

/// Hue in degrees, saturation and lightness from 0 to 1.
pub fn hsl([r, g, b]: [f32; 3]) -> (f32, f32, f32) {
    let (r, g, b) = (r / 255.0, g / 255.0, b / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let lightness = (max + min) / 2.0;
    let delta = max - min;
    if delta <= f32::EPSILON {
        return (0.0, 0.0, lightness);
    }
    let saturation = delta / (1.0 - (2.0 * lightness - 1.0).abs());
    let hue = if max == r {
        60.0 * ((g - b) / delta).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / delta + 2.0)
    } else {
        60.0 * ((r - g) / delta + 4.0)
    };
    (hue, saturation.min(1.0), lightness)
}

pub fn from_hsl(hue: f32, saturation: f32, lightness: f32) -> Color32 {
    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let x = chroma * (1.0 - ((hue / 60.0).rem_euclid(2.0) - 1.0).abs());
    let (r, g, b) = match (hue / 60.0) as u32 {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    let m = lightness - chroma / 2.0;
    let channel = |c: f32| ((c + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgb(channel(r), channel(g), channel(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(pixels: &[([u8; 3], usize)]) -> Vec<u8> {
        pixels
            .iter()
            .flat_map(|&(rgb, n)| std::iter::repeat_n([rgb[0], rgb[1], rgb[2], 255], n))
            .flatten()
            .collect()
    }

    #[test]
    fn a_vivid_patch_wins_over_a_larger_dark_background() {
        let cover = image(&[([10, 10, 12], 800), ([30, 90, 220], 200)]);
        assert_eq!(cover_color(&cover), Some([30, 90, 220]));
    }

    #[test]
    fn a_grey_cover_gives_its_average() {
        let cover = image(&[([40, 40, 40], 500), ([200, 200, 200], 500)]);
        assert_eq!(cover_color(&cover), Some([120, 120, 120]));
    }

    #[test]
    fn a_few_colored_pixels_do_not_color_a_grey_cover() {
        let cover = image(&[([128, 128, 128], 990), ([255, 0, 0], 10)]);
        let [r, g, b] = cover_color(&cover).unwrap();
        assert!(r.abs_diff(g) < 5 && g.abs_diff(b) < 5, "{r} {g} {b}");
    }

    #[test]
    fn transparent_or_empty_covers_have_no_color() {
        assert_eq!(cover_color(&[]), None);
        assert_eq!(cover_color(&[255, 0, 0, 0]), None);
    }

    #[test]
    fn hsl_round_trips() {
        for rgb in [[255, 0, 0], [30, 90, 220], [12, 200, 90], [128, 128, 128]] {
            let (h, s, l) = hsl(rgb.map(f32::from));
            let back = from_hsl(h, s, l);
            let got = [back.r(), back.g(), back.b()];
            for (a, b) in got.iter().zip(rgb) {
                assert!(a.abs_diff(b) <= 1, "{rgb:?} -> {got:?}");
            }
        }
    }

    #[test]
    fn tints_keep_text_readable_in_every_theme() {
        let covers = [
            [255, 255, 0],
            [0, 255, 255],
            [255, 0, 0],
            [0, 0, 255],
            [0, 0, 0],
            [255, 255, 255],
        ];
        for palette in [
            Palette::dark(),
            Palette::graphite(),
            Palette::purple(),
            Palette::light(),
            Palette::lilac(),
        ] {
            for cover in covers {
                let tint = ArtTint::new(cover, &palette);
                for bg in [tint.page_top, tint.bar] {
                    assert!(
                        contrast(palette.text, bg) >= 7.0,
                        "{cover:?} dark={}: {}",
                        palette.dark,
                        contrast(palette.text, bg)
                    );
                    assert!(contrast(palette.secondary, bg) >= 3.0);
                }
                // The empty seek bar and volume slider stay as visible on
                // the tinted bar as on the plain one.
                let plain = contrast(palette.track, palette.surface);
                assert!(
                    contrast(palette.track, tint.bar) >= plain * 0.95,
                    "{cover:?} dark={}",
                    palette.dark
                );
            }
        }
    }
}
