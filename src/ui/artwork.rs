//! Bounded GPU texture cache and painting helpers for album, artist, and
//! playlist artwork.
//!
//! Views read textures from an immutable [`ArtworkCache`] and emit
//! [`Action::LoadArtwork`] when a visible cover is missing; network fetches and
//! image decoding always run on the backend runtime.

use std::collections::{HashMap, HashSet, VecDeque};

use eframe::egui::{self, CornerRadius, Stroke};

use super::Action;
use crate::backend::{ArtworkKey, DecodedImage};
use crate::theme::Palette;

/// Logical size in points for list thumbnails (40–48 pt across views).
const ROW_ART_PT: u32 = 48;

/// Logical size in points for detail headers and Home cards.
const HEADER_ART_PT: u32 = 112;

/// Maximum pixel scale decoded for covers: crisp up to 2× HiDPI without
/// oversizing textures on 3× displays or paying 4× RAM on 1× displays.
const MAX_ART_SCALE: f32 = 2.0;

/// Maximum GPU textures kept in memory (soft count cap alongside
/// [`MAX_TEXTURE_BYTES`]; currently visible covers are protected from eviction
/// up to [`HARD_MAX_TEXTURES`]).
const MAX_TEXTURES: usize = 128;

/// Absolute ceiling on cached GPU textures even if a single viewport shows
/// hundreds of covers at once.
const HARD_MAX_TEXTURES: usize = 256;

/// Maximum decoded RGBA bytes kept across cached textures (10 MiB; ~52 2×
/// headers or 128 1× headers).
const MAX_TEXTURE_BYTES: usize = 10 * 1024 * 1024;

/// Maximum failed URLs remembered so broken thumbnails are not retried every frame.
const MAX_FAILED: usize = 256;

/// One uploaded cover.
struct CachedArt {
    handle: egui::TextureHandle,
    bytes: usize,
    color: Option<[u8; 3]>,
}

/// Bounded cache of decoded artwork textures owned by [`crate::app::App`].
#[derive(Default)]
pub struct ArtworkCache {
    /// Bumped on [`Self::clear`] so late completions from before a cache reset
    /// (such as sign-out) cannot consume or poison a newer request for the same
    /// key.
    generation: u64,
    textures: HashMap<ArtworkKey, CachedArt>,
    order: VecDeque<ArtworkKey>,
    total_bytes: usize,
    in_flight: HashSet<ArtworkKey>,
    /// Decoded responses waiting for the current draw pass to confirm visibility
    /// before uploading a GPU texture (unseen responses are discarded at end of frame).
    staged: HashMap<ArtworkKey, DecodedImage>,
    failed: HashSet<ArtworkKey>,
    failed_order: VecDeque<ArtworkKey>,
    /// Covers that could not upload because [`HARD_MAX_TEXTURES`] visible
    /// covers already fill the cache; kept here so they do not re-fetch every
    /// frame until eviction frees room or the view changes.
    overflow: HashSet<ArtworkKey>,
}

impl ArtworkCache {
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn get(&self, key: &ArtworkKey) -> Option<&egui::TextureHandle> {
        self.textures.get(key).map(|art| &art.handle)
    }

    /// Any cached texture for `url` (preferring the largest decoded size), so
    /// changing display DPI or zoom keeps showing the previous cover while the
    /// new size loads or if fetching it fails.
    pub fn get_any_size(&self, url: &str) -> Option<(&ArtworkKey, &egui::TextureHandle)> {
        self.textures
            .iter()
            .filter(|(k, _)| k.url == url)
            .max_by_key(|(k, _)| k.target_px)
            .map(|(k, art)| (k, &art.handle))
    }

    /// The color picked from `url`'s cover, once any size of it is uploaded.
    /// The largest cached size that has a color decides, so a smaller copy
    /// loading for another page never changes it.
    pub fn color(&self, url: &str) -> Option<[u8; 3]> {
        self.textures
            .iter()
            .filter(|(k, art)| k.url == url && art.color.is_some())
            .max_by_key(|(k, _)| k.target_px)
            .and_then(|(_, art)| art.color)
    }

    /// Whether the draw pass should report visible cached covers this frame
    /// (either because staged covers are about to upload, or because the cache
    /// is over budget / has overflow skips waiting to trim).
    pub fn tracks_visible(&self) -> bool {
        !self.staged.is_empty() || self.needs_trim()
    }

    /// Whether the cache currently exceeds its soft budget or holds overflow
    /// skips that should be retried once non-visible covers leave the viewport.
    pub fn needs_trim(&self) -> bool {
        self.total_bytes > MAX_TEXTURE_BYTES
            || self.textures.len() > MAX_TEXTURES
            || !self.overflow.is_empty()
    }

    /// Evict oldest non-visible textures until the cache is back within its
    /// soft byte and count limits. Returns `true` if previously overflow-skipped
    /// covers were unblocked and should be re-evaluated on the next frame.
    pub fn trim(&mut self, visible: &HashSet<ArtworkKey>) -> bool {
        let mut evicted = false;
        while self.textures.len() > MAX_TEXTURES || self.total_bytes > MAX_TEXTURE_BYTES {
            let Some(evict_pos) = self.order.iter().position(|k| !visible.contains(k)) else {
                break;
            };
            if let Some(oldest) = self.order.remove(evict_pos)
                && let Some(old) = self.textures.remove(&oldest)
            {
                self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
                evicted = true;
            }
        }
        let had_overflow = !self.overflow.is_empty();
        if had_overflow && (evicted || self.textures.len() < HARD_MAX_TEXTURES) {
            self.overflow.clear();
            true
        } else {
            false
        }
    }

    pub fn is_staged(&self, key: &ArtworkKey) -> bool {
        self.staged.contains_key(key)
    }

    pub fn should_request(&self, key: &ArtworkKey) -> bool {
        !self.textures.contains_key(key)
            && !self.in_flight.contains(key)
            && !self.staged.contains_key(key)
            && !self.failed.contains(key)
            && !self.overflow.contains(key)
    }

    /// Record `key` as in-flight after the backend admitted the request.
    pub fn mark_in_flight(&mut self, key: ArtworkKey) {
        self.in_flight.insert(key);
    }

    /// Receive a completed backend artwork response. Responses from an older
    /// generation (before [`Self::clear`]) are ignored so they cannot remove a
    /// newer in-flight request for the same key. Successful images are staged
    /// until the current frame confirms the cover is still visible; failures
    /// are remembered so the view does not retry every frame.
    pub fn receive(&mut self, generation: u64, key: ArtworkKey, image: Option<DecodedImage>) {
        if generation != self.generation || !self.in_flight.remove(&key) {
            return;
        }
        if let Some(decoded) = image {
            self.staged.insert(key, decoded);
        } else {
            self.mark_failed(key);
        }
    }

    /// Upload a staged image confirmed visible during this frame, protecting
    /// every key in `visible` from eviction so a large viewport never thrashes.
    /// Returns `true` if a new texture was uploaded.
    pub fn upload_staged(
        &mut self,
        ctx: &egui::Context,
        key: &ArtworkKey,
        visible: &HashSet<ArtworkKey>,
    ) -> bool {
        let Some(decoded) = self.staged.remove(key) else {
            return false;
        };
        if let Some(color_image) = to_color_image(&decoded) {
            self.insert_texture(ctx, key.clone(), color_image, decoded.color, visible)
        } else {
            self.mark_failed(key.clone());
            false
        }
    }

    /// Drop any decoded responses whose covers were not visible this frame so
    /// off-screen or navigated-away artwork never uploads or evicts live covers.
    pub fn discard_staged(&mut self) {
        self.staged.clear();
    }

    /// Forget overflow skips (e.g. after navigating to another view).
    pub fn clear_overflow(&mut self) {
        self.overflow.clear();
    }

    /// Forget previously failed thumbnails (e.g. when the user clicks Refresh
    /// or Retry after reconnecting).
    pub fn clear_failed(&mut self) {
        self.failed.clear();
        self.failed_order.clear();
    }

    /// Drop all cached textures, staged images, in-flight entries, and failed
    /// URLs (for example on sign-out so private account artwork does not linger
    /// in memory and in-flight private responses are discarded).
    pub fn clear(&mut self) {
        self.generation += 1;
        self.textures.clear();
        self.order.clear();
        self.total_bytes = 0;
        self.in_flight.clear();
        self.staged.clear();
        self.failed.clear();
        self.failed_order.clear();
        self.overflow.clear();
    }

    fn insert_texture(
        &mut self,
        ctx: &egui::Context,
        key: ArtworkKey,
        color_image: egui::ColorImage,
        color: Option<[u8; 3]>,
        visible: &HashSet<ArtworkKey>,
    ) -> bool {
        if self.textures.contains_key(&key) {
            return false;
        }
        let bytes = color_image.pixels.len().saturating_mul(4);
        while self.textures.len() >= MAX_TEXTURES
            || self.total_bytes.saturating_add(bytes) > MAX_TEXTURE_BYTES
        {
            let Some(evict_pos) = self.order.iter().position(|k| !visible.contains(k)) else {
                if self.textures.len() >= HARD_MAX_TEXTURES {
                    self.overflow.insert(key);
                    return false;
                }
                break;
            };
            if let Some(oldest) = self.order.remove(evict_pos)
                && let Some(old) = self.textures.remove(&oldest)
            {
                self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
                self.overflow.clear();
            }
        }
        let name = format!("yumu-art:{}:{}", key.target_px, key.url);
        let handle = ctx.load_texture(name, color_image, egui::TextureOptions::LINEAR);
        self.order.push_back(key.clone());
        self.textures.insert(
            key,
            CachedArt {
                handle,
                bytes,
                color,
            },
        );
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        true
    }

    fn mark_failed(&mut self, key: ArtworkKey) {
        if self.failed.contains(&key) {
            return;
        }
        if self.failed.len() >= MAX_FAILED
            && let Some(oldest) = self.failed_order.pop_front()
        {
            self.failed.remove(&oldest);
        }
        self.failed_order.push_back(key.clone());
        self.failed.insert(key);
    }
}

fn to_color_image(decoded: &DecodedImage) -> Option<egui::ColorImage> {
    let [w, h] = decoded.size;
    let expected = w.checked_mul(h)?.checked_mul(4)?;
    if w == 0 || h == 0 || decoded.rgba.len() != expected {
        return None;
    }
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [w, h],
        &decoded.rgba,
    ))
}

/// Visual style and decode resolution for a painted cover thumbnail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtStyle {
    RowSquare,
    RowCircle,
    HeaderSquare,
    HeaderCircle,
}

impl ArtStyle {
    /// Decoded pixel size for this style at the display's `pixels_per_point`
    /// scale, clamped to 1×–2× so 1× screens do not pay 4× texture memory.
    pub fn target_px(self, pixels_per_point: f32) -> u32 {
        let base = match self {
            Self::RowSquare | Self::RowCircle => ROW_ART_PT,
            Self::HeaderSquare | Self::HeaderCircle => HEADER_ART_PT,
        };
        let scale = if pixels_per_point.is_finite() {
            pixels_per_point.clamp(1.0, MAX_ART_SCALE)
        } else {
            1.0
        };
        (f32::from(base as u16) * scale).ceil() as u32
    }

    pub fn rounding(self) -> CornerRadius {
        match self {
            Self::RowSquare => CornerRadius::same(4),
            Self::RowCircle => CornerRadius::same(20),
            Self::HeaderSquare => CornerRadius::same(8),
            Self::HeaderCircle => CornerRadius::same(56),
        }
    }
}

/// Paint artwork into `rect` when visible, or a placeholder surface box while
/// loading. Emits [`Action::LoadArtwork`] the first time an uncached visible
/// URL is drawn.
pub fn paint(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    url: &str,
    style: ArtStyle,
    palette: &Palette,
    cache: &ArtworkCache,
    actions: &mut Vec<Action>,
) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let rounding = style.rounding();
    let key = ArtworkKey {
        url: url.to_string(),
        target_px: style.target_px(ui.ctx().pixels_per_point()),
    };
    if let Some(handle) = cache.get(&key) {
        egui::Image::from_texture(egui::load::SizedTexture::from_handle(handle))
            .corner_radius(rounding)
            .paint_at(ui, rect);
        if cache.tracks_visible() {
            actions.push(Action::KeepArtwork(key));
        }
        return;
    }
    if let Some((fallback_key, handle)) = cache.get_any_size(url) {
        egui::Image::from_texture(egui::load::SizedTexture::from_handle(handle))
            .corner_radius(rounding)
            .paint_at(ui, rect);
        if cache.tracks_visible() {
            actions.push(Action::KeepArtwork(fallback_key.clone()));
        }
    } else {
        ui.painter().rect_filled(rect, rounding, palette.surface);
        ui.painter().rect_stroke(
            rect,
            rounding,
            Stroke::new(1.0, palette.outline),
            egui::StrokeKind::Inside,
        );
    }
    if cache.is_staged(&key) {
        actions.push(Action::UploadArtwork(key));
    } else if cache.should_request(&key) {
        actions.push(Action::LoadArtwork(key));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: usize) -> ArtworkKey {
        ArtworkKey {
            url: format!("https://example.com/{n}.jpg"),
            target_px: ArtStyle::RowSquare.target_px(2.0),
        }
    }

    fn pixel_image() -> DecodedImage {
        DecodedImage {
            size: [2, 2],
            rgba: vec![200; 16],
            color: None,
        }
    }

    #[test]
    fn target_px_scales_with_display_dpi_and_clamps_to_2x() {
        assert_eq!(ArtStyle::RowSquare.target_px(1.0), 48);
        assert_eq!(ArtStyle::RowSquare.target_px(1.5), 72);
        assert_eq!(ArtStyle::RowSquare.target_px(2.0), 96);
        assert_eq!(ArtStyle::RowSquare.target_px(3.0), 96);
        assert_eq!(ArtStyle::HeaderSquare.target_px(1.0), 112);
        assert_eq!(ArtStyle::HeaderSquare.target_px(1.25), 140);
        assert_eq!(ArtStyle::HeaderSquare.target_px(2.0), 224);
        assert_eq!(ArtStyle::HeaderSquare.target_px(f32::NAN), 112);
    }

    #[test]
    fn evicts_oldest_textures_when_byte_budget_is_exceeded() {
        let ctx = egui::Context::default();
        let mut cache = ArtworkCache::default();
        let gen0 = cache.generation();
        // 224×224 RGBA = 200,704 bytes (~52 fit in 10 MiB, well under MAX_TEXTURES = 128).
        let side = 224;
        let each_bytes = side * side * 4;
        let capacity = MAX_TEXTURE_BYTES / each_bytes;
        assert!(capacity < MAX_TEXTURES);

        let none_visible = HashSet::new();
        for i in 0..capacity + 3 {
            let k = ArtworkKey {
                url: format!("https://example.com/header-{i}.jpg"),
                target_px: side as u32,
            };
            cache.mark_in_flight(k.clone());
            cache.receive(
                gen0,
                k.clone(),
                Some(DecodedImage {
                    size: [side, side],
                    rgba: vec![128; each_bytes],
                    color: None,
                }),
            );
            assert!(cache.upload_staged(&ctx, &k, &none_visible));
        }

        assert!(cache.total_bytes <= MAX_TEXTURE_BYTES);
        assert_eq!(cache.textures.len(), capacity);
        assert!(
            cache
                .get(&ArtworkKey {
                    url: "https://example.com/header-0.jpg".into(),
                    target_px: side as u32,
                })
                .is_none(),
            "oldest header evicted once byte budget filled"
        );
        assert!(
            cache
                .get(&ArtworkKey {
                    url: format!("https://example.com/header-{}.jpg", capacity + 2),
                    target_px: side as u32,
                })
                .is_some()
        );

        cache.clear();
        assert_eq!(cache.total_bytes, 0);
    }

    #[test]
    fn visible_textures_are_protected_from_eviction_and_dpi_change_keeps_fallback() {
        let ctx = egui::Context::default();
        let mut cache = ArtworkCache::default();
        let gen0 = cache.generation();
        let side = 224;
        let each_bytes = side * side * 4;
        let capacity = MAX_TEXTURE_BYTES / each_bytes;

        // Fill past MAX_TEXTURE_BYTES while every cover stays visible: none
        // of the visible covers are evicted, preventing a refetch loop.
        let mut visible = HashSet::new();
        for i in 0..capacity + 5 {
            let k = ArtworkKey {
                url: format!("https://example.com/visible-{i}.jpg"),
                target_px: side as u32,
            };
            cache.mark_in_flight(k.clone());
            cache.receive(
                gen0,
                k.clone(),
                Some(DecodedImage {
                    size: [side, side],
                    rgba: vec![128; each_bytes],
                    color: None,
                }),
            );
            assert!(cache.upload_staged(&ctx, &k, &visible));
            visible.insert(k);
        }
        assert_eq!(cache.textures.len(), capacity + 5);
        for k in &visible {
            assert!(cache.get(k).is_some(), "visible cover must not be evicted");
        }

        // Once the user navigates to an empty view (no uploads at all),
        // `trim` evicts non-visible covers back within MAX_TEXTURE_BYTES.
        assert!(cache.needs_trim());
        assert!(!cache.trim(&HashSet::new()));
        assert!(cache.total_bytes <= MAX_TEXTURE_BYTES);
        assert!(!cache.needs_trim());

        // Upload one cover at 112px, then verify DPI fallback finds it.
        let next = ArtworkKey {
            url: "https://example.com/next-view.jpg".into(),
            target_px: 112,
        };
        cache.mark_in_flight(next.clone());
        cache.receive(
            gen0,
            next.clone(),
            Some(DecodedImage {
                size: [112, 112],
                rgba: vec![64; 112 * 112 * 4],
                color: None,
            }),
        );
        assert!(cache.upload_staged(&ctx, &next, &HashSet::new()));

        // Changing DPI for a cached URL finds the previous size as a fallback.
        let (fallback_key, _) = cache
            .get_any_size("https://example.com/next-view.jpg")
            .expect("cached 112px cover stays available on DPI change");
        assert_eq!(fallback_key.target_px, 112);

        // At HARD_MAX_TEXTURES, overflow blocks refetches while stationary,
        // then scrolling (leaving cached covers off-screen) evicts and unblocks.
        cache.clear();
        let gen1 = cache.generation();
        let mut all_visible = HashSet::new();
        for i in 0..HARD_MAX_TEXTURES {
            let k = key(i);
            cache.mark_in_flight(k.clone());
            cache.receive(gen1, k.clone(), Some(pixel_image()));
            assert!(cache.upload_staged(&ctx, &k, &all_visible));
            all_visible.insert(k);
        }
        let extra = key(HARD_MAX_TEXTURES + 1);
        cache.mark_in_flight(extra.clone());
        cache.receive(gen1, extra.clone(), Some(pixel_image()));
        assert!(!cache.upload_staged(&ctx, &extra, &all_visible));
        assert!(!cache.should_request(&extra), "overflow blocks refetch");
        assert!(!cache.trim(&all_visible), "stationary trim stays idle");
        assert!(!cache.should_request(&extra));
        // Scrolling leaves half the covers off-screen: trim evicts and unblocks.
        let scrolled_visible: HashSet<_> = all_visible.into_iter().take(10).collect();
        assert!(cache.trim(&scrolled_visible));
        assert!(cache.textures.len() <= MAX_TEXTURES);
        assert!(cache.should_request(&extra));
    }

    #[test]
    fn evicts_oldest_texture_at_capacity_and_uploads_only_confirmed_visible_keys() {
        let ctx = egui::Context::default();
        let mut cache = ArtworkCache::default();
        let none_visible = HashSet::new();

        let first = key(0);
        let gen0 = cache.generation();
        assert!(cache.should_request(&first));
        cache.mark_in_flight(first.clone());
        assert!(!cache.should_request(&first));
        cache.receive(gen0, first.clone(), Some(pixel_image()));
        assert!(
            cache.get(&first).is_none(),
            "staged until confirmed visible"
        );
        assert!(cache.upload_staged(&ctx, &first, &none_visible));
        assert!(cache.get(&first).is_some());
        assert!(!cache.should_request(&first));

        // Unseen staged response is discarded without uploading or evicting.
        let unseen = key(999);
        cache.mark_in_flight(unseen.clone());
        cache.receive(gen0, unseen.clone(), Some(pixel_image()));
        cache.discard_staged();
        assert!(cache.get(&unseen).is_none());
        assert!(cache.should_request(&unseen));

        for i in 1..=MAX_TEXTURES {
            let k = key(i);
            cache.mark_in_flight(k.clone());
            cache.receive(gen0, k.clone(), Some(pixel_image()));
            assert!(cache.upload_staged(&ctx, &k, &none_visible));
        }

        assert_eq!(cache.textures.len(), MAX_TEXTURES);
        assert!(cache.get(&first).is_none(), "oldest texture evicted");
        assert!(cache.get(&key(MAX_TEXTURES)).is_some());
    }

    #[test]
    fn a_cover_color_is_known_once_any_size_uploads_and_forgotten_on_clear() {
        let ctx = egui::Context::default();
        let mut cache = ArtworkCache::default();
        let k = key(3);
        assert_eq!(cache.color(&k.url), None);

        cache.mark_in_flight(k.clone());
        cache.receive(
            cache.generation(),
            k.clone(),
            Some(DecodedImage {
                color: Some([30, 90, 220]),
                ..pixel_image()
            }),
        );
        assert_eq!(cache.color(&k.url), None, "not before it uploads");
        assert!(cache.upload_staged(&ctx, &k, &HashSet::new()));
        assert_eq!(cache.color(&k.url), Some([30, 90, 220]));

        cache.clear();
        assert_eq!(cache.color(&k.url), None);
    }

    #[test]
    fn failed_artwork_is_remembered_until_cleared() {
        let mut cache = ArtworkCache::default();
        let k = key(42);
        let gen0 = cache.generation();

        cache.mark_in_flight(k.clone());
        cache.receive(gen0, k.clone(), None);
        assert!(!cache.should_request(&k));

        cache.clear_failed();
        assert!(cache.should_request(&k));
    }

    #[test]
    fn clear_bumps_generation_so_late_failure_cannot_consume_new_request() {
        let ctx = egui::Context::default();
        let mut cache = ArtworkCache::default();
        let shared = key(7);

        let old_gen = cache.generation();
        cache.mark_in_flight(shared.clone());

        // Sign-out clears the cache, then Home re-requests the same cover URL.
        cache.clear();
        let new_gen = cache.generation();
        assert!(new_gen > old_gen);
        assert!(cache.should_request(&shared));
        cache.mark_in_flight(shared.clone());

        // Old request fails first: must be ignored and must not mark failed or
        // remove the new in-flight entry.
        cache.receive(old_gen, shared.clone(), None);
        assert!(!cache.should_request(&shared));

        // New request succeeds and uploads cleanly.
        cache.receive(new_gen, shared.clone(), Some(pixel_image()));
        assert!(cache.upload_staged(&ctx, &shared, &HashSet::new()));
        assert!(cache.get(&shared).is_some());
    }
}
