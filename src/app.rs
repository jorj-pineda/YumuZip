//! The app window: owns what the interface shows, draws it each frame, and
//! applies the actions the views asked for once drawing is done.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use eframe::egui;

use crate::art_color::ArtTint;
use crate::backend::{
    Backend, Detail, DetailKind, Event, Kind, PremiumStatus, SetupUpdate, SignOutOutcome,
};
use crate::equalizer::EqSettings;
use crate::media_keys::{Command, MediaKeys, Snapshot, State as MediaState};
use crate::player::{PlayerController, PlayerEvent};
use crate::settings::{RadioMode, RepeatMode, Settings, UpdateChannel};
use crate::theme::{self, Palette, ThemeMode};
use crate::ui::artwork::ArtworkCache;
use crate::ui::auth::{Auth, AuthStatus};
use crate::ui::detail::{DetailLoad, DetailTarget, DetailView};
use crate::ui::home::{HomeLoad, HomeView};
use crate::ui::library::{LibraryLoad, LibraryTab, LibraryView};
use crate::ui::lyrics::{LyricsLoad, LyricsView};
use crate::ui::player_bar::{Collection, PlayStatus, PlaybackState, Radio, SleepTimer};
use crate::ui::search::{FocusChange, Results, Search};
use crate::ui::{self, Action, Page, QueuePlace};

/// Whether eframe will skip drawing this frame (the window is minimized or
/// covered), the same test eframe makes before calling only `logic`.
fn is_hidden(ctx: &egui::Context) -> bool {
    ctx.input(|input| input.viewport().visible() == Some(false))
}

/// Maximum number of Back/Forward history entries kept in memory.
const MAX_HISTORY: usize = 50;

/// The full window's first size and the smallest it can be made.
const FULL_SIZE: [f32; 2] = [1100.0, 700.0];
const FULL_MIN_SIZE: [f32; 2] = [760.0, 480.0];

/// The signed-in user's Liked Music playlist.
const LIKED_MUSIC: &str = "VLLM";

/// Whether playback can run yet, while YumuZip gets its own yt-dlp.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Setup {
    /// Playback can run: YumuZip's own copy is in, or a system copy plays
    /// meanwhile.
    Ready,
    /// Checking for or downloading YumuZip's copy, with no system copy to play.
    Waiting(Option<crate::tools::Progress>),
    /// Getting it failed, and no system copy can play.
    Failed(String),
}

/// How long a saved edit overrides what a playlist's pages say. YouTube
/// Music lists the change within seconds; after this, its pages are trusted
/// again, so a change made in another app shows.
const PLAYLIST_EDIT_LIFETIME: Duration = Duration::from_secs(120);
/// How long after a failed loudness ask the song is asked about again.
const LOUDNESS_RETRY: Duration = Duration::from_secs(60);

/// A song added to or removed from a playlist this sign-in, as its pages
/// should show it.
enum PlaylistEdit {
    /// Added: listed (at the top of Liked Music, at the end of others), when
    /// its row is known.
    Added(Option<Box<crate::backend::TrackRow>>),
    /// Removed: not listed.
    Removed,
}

/// Edits saved this sign-in for one playlist, by video id.
type PlaylistEdits = HashMap<String, (Instant, PlaylistEdit)>;

/// A playlist's id without the "VL" its page id carries, so both name it.
fn playlist_key(id: &str) -> &str {
    id.strip_prefix("VL").unwrap_or(id)
}

/// Whether the song is in the playlist as far as the app knows: what
/// YouTube Music `listed`, unless an edit saved since says otherwise (its
/// lists lag a few seconds behind).
fn known_in_playlist(
    edits: &HashMap<String, PlaylistEdits>,
    video_id: &str,
    playlist_id: &str,
    listed: bool,
) -> bool {
    match edits
        .get(playlist_key(playlist_id))
        .and_then(|edits| edits.get(video_id))
    {
        Some((at, PlaylistEdit::Added(_))) if at.elapsed() < PLAYLIST_EDIT_LIFETIME => true,
        Some((at, PlaylistEdit::Removed)) if at.elapsed() < PLAYLIST_EDIT_LIFETIME => false,
        _ => listed,
    }
}

/// The songs of another page of `playlist` that belong after those loaded:
/// not one removed this sign-in, nor one already listed. Liked Music lists a
/// song once, and other playlists may repeat one, so there only a song added
/// this sign-in counts as listed.
fn new_on_page(
    edits: Option<&PlaylistEdits>,
    playlist: &crate::backend::PlaylistDetail,
    mut tracks: Vec<crate::backend::TrackRow>,
) -> Vec<crate::backend::TrackRow> {
    let liked_music = playlist.id == LIKED_MUSIC;
    let edit = |row: &crate::backend::TrackRow| {
        let (at, edit) = edits?.get(&row.id)?;
        (at.elapsed() < PLAYLIST_EDIT_LIFETIME).then_some(edit)
    };
    tracks.retain(|row| {
        let edit = edit(row);
        let listed = playlist.tracks.iter().any(|t| t.id == row.id);
        !matches!(edit, Some(PlaylistEdit::Removed))
            && !(listed && (liked_music || matches!(edit, Some(PlaylistEdit::Added(_)))))
    });
    // Now and then YouTube Music sends the playlist from the start again: all
    // songs loaded but the last, then the new ones. Anything else may be
    // songs the playlist repeats.
    let loaded = || playlist.tracks.iter().filter(|row| edit(row).is_none());
    let again = loaded().zip(&tracks);
    let again = again.take_while(|(had, new)| had.id == new.id).count();
    if again >= 10 {
        let last_edited = playlist.tracks.last().is_some_and(|t| edit(t).is_some());
        if again + 1 == loaded().count() + usize::from(last_edited) {
            tracks.drain(..again);
        }
    }
    tracks
}

/// Brings a playlist's loaded pages in line with edits saved this sign-in.
/// A song added to a playlist other than Liked Music shows only once its
/// last page is in, since that is where it goes.
fn apply_playlist_edits(edits: &PlaylistEdits, playlist: &mut crate::backend::PlaylistDetail) {
    let tracks = &mut playlist.tracks;
    tracks.retain(|row| !matches!(edits.get(&row.id), Some((_, PlaylistEdit::Removed))));
    let at_top = playlist.id == LIKED_MUSIC;
    for (id, (_, edit)) in edits {
        if at_top
            && let PlaylistEdit::Added(Some(row)) = edit
            && !tracks.iter().any(|t| &t.id == id)
        {
            tracks.insert(0, (**row).clone());
        }
    }
    let added = added_at_end(edits, playlist);
    playlist.tracks.extend(added);
}

/// The songs added this sign-in that go after the last page of `playlist`,
/// once that is in. Liked Music takes them at the top instead.
fn added_at_end(
    edits: &PlaylistEdits,
    playlist: &crate::backend::PlaylistDetail,
) -> Vec<crate::backend::TrackRow> {
    if playlist.id == LIKED_MUSIC || playlist.next_page.is_some() {
        return Vec::new();
    }
    let listed = |id: &String| playlist.tracks.iter().any(|t| &t.id == id);
    edits
        .iter()
        .filter(|(id, _)| !listed(id))
        .filter_map(|(_, (_, edit))| match edit {
            PlaylistEdit::Added(Some(row)) => Some((**row).clone()),
            _ => None,
        })
        .collect()
}

/// Pixels per side of the app icon build.rs renders; keep in step with its
/// `APP_ICON_SIDE`.
const APP_ICON_SIDE: u32 = 256;

/// The window and Dock icon, rendered from assets/app-icon.svg at build time.
fn app_icon() -> egui::IconData {
    egui::IconData {
        rgba: include_bytes!(concat!(env!("OUT_DIR"), "/app-icon.rgba")).to_vec(),
        width: APP_ICON_SIDE,
        height: APP_ICON_SIDE,
    }
}

/// Open the app window and run until it is closed.
pub fn run() -> eframe::Result {
    let settings = Settings::load_from(&crate::paths::settings_file());
    let history = crate::history::History::load_from(&crate::paths::history_file());
    let session = crate::session::Session::load_from(&crate::paths::session_file());
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("YumuZip")
            .with_app_id("yumuzip")
            .with_inner_size(FULL_SIZE)
            .with_min_inner_size(FULL_MIN_SIZE)
            .with_icon(app_icon()),
        ..Default::default()
    };
    eframe::run_native(
        "YumuZip",
        options,
        Box::new(move |cc| {
            let mut app = App::with_settings(
                Backend::new(cc.egui_ctx.clone()),
                PlayerController::new(cc.egui_ctx.clone(), settings.effective_volume()),
                settings,
            );
            app.history = history;
            app.restore_session(session);
            let ctx = cc.egui_ctx.clone();
            app.media = crate::media_keys::open(cc, move || ctx.request_repaint());
            // Fonts first, so the fonts thread hears about every title.
            crate::fonts::install(&cc.egui_ctx);
            theme::apply_mode(&cc.egui_ctx, app.theme, app.accent);
            crate::fonts::install_fallback(&cc.egui_ctx);
            app.check_auth();
            app.load_home();
            app.prepare_playback();
            app.check_for_updates(false);
            Ok(Box::new(app))
        }),
    )
}

pub struct App {
    page: Page,
    back: Vec<Page>,
    forward: Vec<Page>,
    theme: ThemeMode,
    /// The accent color picked in Settings; none uses the theme's own.
    accent: Option<[u8; 3]>,
    palette: Palette,
    theme_dirty: bool,
    /// How large the interface is drawn (1.0 = 100%), as saved.
    zoom: f32,
    /// A zoom chosen in Settings or loaded at start, for the next frame to
    /// give egui.
    zoom_pending: Option<f32>,
    /// The zoom egui drew the last frame at. The window size eframe reports
    /// at the start of a frame was measured at it, before a new zoom applies.
    measured_zoom: f32,
    /// Whether a radio of the last song carries on when the queue ends.
    autoplay: bool,
    /// Whether pages and the player bar take the playing cover's color.
    color_from_art: bool,
    /// Whether loud songs are turned down to a common level.
    normalize_volume: bool,
    /// Songs whose loudness is being asked for. Answers live in the
    /// player, which remembers them.
    loudness_asking: HashSet<String>,
    /// Songs whose loudness could not be asked for, and when, so a failure
    /// is tried again later but not on every frame.
    loudness_failed: HashMap<String, Instant>,
    equalizer: EqSettings,
    /// The speakers or headphones chosen in Settings.
    output: Option<crate::output::OutputDevice>,
    /// The connected ones, once looked up for Settings.
    outputs: Option<Vec<crate::output::OutputDevice>>,
    /// How Autoplay and Start radio pick follow-up songs.
    radio_mode: RadioMode,
    /// The radio request Autoplay started, cancelled if Autoplay is turned off.
    autoplay_request: Option<u64>,
    /// The queue entry that ended the queue while an album or playlist was
    /// on its way there. Autoplay follows it if none of them can.
    autoplay_waits: Option<u64>,
    /// The queue entry whose radio the user cleared; Autoplay does not
    /// start another for it.
    radio_declined: Option<u64>,
    volume_dirty: bool,
    close_requested: bool,
    /// Set until the first frame is drawn; then what an update left behind
    /// (the previous version, kept in case this one could not start) goes.
    tidy_pending: bool,
    /// Whether the window is the mini player.
    mini: bool,
    /// The full window's size when it became the mini player, to go back to,
    /// in points at 100% zoom.
    full_size: Option<egui::Vec2>,
    /// Whether the full window was maximized or fullscreen, to go back to.
    full_maximized: bool,
    full_fullscreen: bool,
    /// Whether the window was last made the mini player, so toggling twice
    /// in a frame changes nothing.
    window_mini: bool,
    /// The mini player's size is still to be set, once the window has left
    /// maximized or fullscreen (Wayland refuses it until then), with when
    /// that was asked so it gives up waiting.
    mini_resize_pending: Option<Instant>,
    /// The window must be resized and raised or lowered to match `mini`.
    window_mode_dirty: bool,
    /// Whether playback can run yet, while YumuZip gets its own yt-dlp.
    setup: Setup,
    /// Status of checking GitHub Releases for a newer YumuZip.
    update: crate::update::UpdateStatus,
    /// Release channel to check (Stable or Nightly).
    update_channel: UpdateChannel,
    /// Numbers each app update check so late responses are ignored.
    update_request: u64,
    /// A song was started while playback had to wait for yt-dlp.
    waiting_for_setup: bool,
    /// When a refused stream last made YumuZip look for a newer yt-dlp.
    forced_update_at: Option<Instant>,
    /// Covers the sidebar drew this frame that are waiting to upload.
    sidebar_uploads: Vec<crate::backend::ArtworkKey>,
    primary_was_down: bool,
    pending_input: Vec<egui::Event>,
    pending_post_search_actions: Vec<Action>,
    home: HomeView,
    library: LibraryView,
    search: Search,
    detail: DetailView,
    artwork: ArtworkCache,
    auth: Auth,
    playback: PlaybackState,
    backend: Backend,
    player: PlayerController,
    /// Numbers each "Start radio", so a late answer is known.
    radio_request: u64,
    /// Numbers each album or playlist fetched for the queue.
    collection_request: u64,
    /// Songs played in YumuZip, newest first, for the History page.
    history: crate::history::History,
    /// The playback generation last put in History, so a song counts once.
    history_generation: Option<u64>,
    /// What the saved session was last written for, to notice a change.
    session_seen: Option<u64>,
    /// Whether the restored song's download has been asked for.
    restored_prepared: bool,
    /// The lyrics panel and the words it holds.
    lyrics: LyricsView,
    /// Whether the Queue panel is open at the right. Only one of it and the
    /// lyrics panel shows at a time, as in Spotifast's right pane.
    queue_open: bool,
    /// Which songs the signed-in user likes.
    likes: ui::likes::Likes,
    /// The open Save to playlist dialog.
    save_to: Option<ui::save_to::SaveTo>,
    /// Edits to playlists from that dialog, kept apart from it so closing
    /// and reopening it never loses or doubles one.
    save_edits: ui::save_to::PlaylistEdits,
    /// The request for the dialog's playlist list.
    save_request: u64,
    /// The reason last given for refusing a song, while it may still show.
    refusal: Option<&'static str>,
    /// The song row to give the keyboard focus back to after the dialog.
    focus_after_dialog: Option<egui::Id>,
    /// A song whose save failed while another song's dialog was open; its
    /// dialog opens when that one closes, to say so.
    failed_save: Vec<crate::backend::PlayTrack>,
    /// The queue entry the likes last looked at, to notice it changing.
    like_seen: Option<u64>,
    /// Likes saved this sign-in, applied to Liked Music pages that arrive
    /// later, since YouTube Music lists the change only seconds after.
    playlist_edits: HashMap<String, PlaylistEdits>,
    /// The rows of songs being liked, kept from the moment of the click in
    /// case the queue changes before the save lands.
    like_rows: HashMap<String, crate::backend::TrackRow>,
    /// The media keys and the system's Now Playing panel.
    media: MediaKeys,
    /// What the views asked for this frame, applied after drawing.
    actions: Vec<Action>,
}

impl App {
    #[cfg(test)]
    fn new(backend: Backend) -> Self {
        let settings = Settings::default();
        Self::with_settings(
            backend,
            PlayerController::noop(settings.effective_volume()),
            settings,
        )
    }

    fn current_settings(&self) -> Settings {
        Settings {
            theme: self.theme,
            accent: self.accent,
            volume: if self.playback.muted {
                self.playback.unmuted_volume
            } else {
                self.playback.volume
            },
            muted: self.playback.muted,
            autoplay: self.autoplay,
            shuffle: self.playback.shuffle,
            repeat: self.playback.repeat,
            radio_mode: self.radio_mode,
            update_channel: self.update_channel,
            zoom: self.zoom,
            color_from_art: self.color_from_art,
            normalize_volume: self.normalize_volume,
            equalizer: self.equalizer,
            output: self.output.clone(),
        }
    }

    fn with_settings(backend: Backend, player: PlayerController, settings: Settings) -> Self {
        let theme = settings.theme;
        player.set_normalize(settings.normalize_volume);
        player.set_equalizer(&settings.equalizer);
        player.choose_output(settings.output.as_ref().map(|output| output.id.clone()));
        Self {
            page: Page::default(),
            back: Vec::new(),
            forward: Vec::new(),
            theme,
            accent: settings.accent,
            palette: theme.palette().with_accent(settings.accent),
            theme_dirty: false,
            zoom: settings.zoom,
            zoom_pending: (settings.zoom != 1.0).then_some(settings.zoom),
            measured_zoom: 1.0,
            autoplay: settings.autoplay,
            color_from_art: settings.color_from_art,
            normalize_volume: settings.normalize_volume,
            loudness_asking: HashSet::new(),
            loudness_failed: HashMap::new(),
            equalizer: settings.equalizer,
            output: settings.output,
            outputs: None,
            radio_mode: settings.radio_mode,
            autoplay_request: None,
            autoplay_waits: None,
            radio_declined: None,
            volume_dirty: false,
            close_requested: false,
            tidy_pending: true,
            mini: false,
            full_size: None,
            full_maximized: false,
            full_fullscreen: false,
            window_mini: false,
            mini_resize_pending: None,
            window_mode_dirty: false,
            setup: Setup::Ready,
            update: crate::update::UpdateStatus::Idle,
            update_channel: settings.update_channel,
            update_request: 0,
            waiting_for_setup: false,
            forced_update_at: None,
            sidebar_uploads: Vec::new(),
            primary_was_down: false,
            pending_input: Vec::new(),
            pending_post_search_actions: Vec::new(),
            home: HomeView::default(),
            library: LibraryView::default(),
            search: Search::default(),
            detail: DetailView::default(),
            artwork: ArtworkCache::default(),
            auth: Auth::default(),
            playback: PlaybackState::from_settings(
                settings.volume,
                settings.muted,
                settings.shuffle,
                settings.repeat,
            ),
            backend,
            player,
            radio_request: 0,
            collection_request: 0,
            history: crate::history::History::default(),
            history_generation: None,
            session_seen: None,
            restored_prepared: false,
            lyrics: LyricsView::default(),
            queue_open: false,
            likes: ui::likes::Likes::default(),
            save_to: None,
            save_edits: ui::save_to::PlaylistEdits::default(),
            save_request: 0,
            refusal: None,
            focus_after_dialog: None,
            failed_save: Vec::new(),
            like_seen: None,
            playlist_edits: HashMap::new(),
            like_rows: HashMap::new(),
            media: MediaKeys::none(),
            actions: Vec::new(),
        }
    }

    fn check_auth(&mut self) {
        self.auth.attempt += 1;
        self.auth.status = AuthStatus::Checking;
        self.backend.check_auth(self.auth.attempt);
    }

    fn check_premium(&mut self) {
        self.auth.premium_request += 1;
        self.backend
            .check_premium(self.auth.attempt, self.auth.premium_request);
    }

    fn load_library(&mut self) {
        self.library.request += 1;
        self.library.more_request += 1;
        self.library.loading_more = None;
        self.library.more_playlists_error = None;
        self.library.more_albums_error = None;
        self.library.more_artists_error = None;
        self.library.artists_loading = false;
        self.library.state = LibraryLoad::Loading;
        self.backend
            .load_library(self.auth.attempt, self.library.request);
    }

    fn clear_signed_in_session_data(&mut self) {
        self.artwork.clear();
        self.playback.queue.clear();
        self.playback.collections.clear();
        self.playback.collection_error = None;
        self.autoplay_waits = None;
        self.playback.index = None;
        self.playback.from = None;
        self.playback.unshuffled_order = None;
        self.playback.play_next_uids.clear();
        self.library.request += 1;
        self.library.more_request += 1;
        self.library.loading_more = None;
        self.library.more_playlists_error = None;
        self.library.more_albums_error = None;
        self.library.more_artists_error = None;
        self.library.artists_loading = false;
        self.library.state = LibraryLoad::Idle;
        self.detail.clear_cache();
        self.detail.retry_after_sign_out = false;
        self.detail.retry_more_after_sign_out = false;
        self.detail.seen_tv_continuations.clear();
        self.detail.pending_tv_continuation = None;
        self.back.retain(|p| !p.is_signed_in_page());
        self.forward.retain(|p| !p.is_signed_in_page());
        if self.page.is_signed_in_page() {
            self.page = Page::Home;
            self.detail.request += 1;
            self.detail.more_request += 1;
            self.detail.loading_more = false;
            self.detail.more_error = None;
            self.detail.current = None;
        }
    }

    fn require_premium(&mut self) -> bool {
        let Some((why, prompt)) = self.premium_refusal() else {
            return true;
        };
        self.playback.error = Some(why.to_string());
        self.playback.needs_sign_in_prompt = prompt;
        self.refusal = Some(why);
        false
    }

    /// Keeps the reason a song was refused in step with the sign-in: gone
    /// once it can play, or the new reason when that changed.
    fn sync_refusal(&mut self) {
        let Some(shown) = self.refusal else {
            return;
        };
        if self.playback.error.as_deref() != Some(shown) {
            // Something else is shown by now.
            self.refusal = None;
        } else if self.require_premium() {
            self.refusal = None;
            self.playback.error = None;
            self.playback.needs_sign_in_prompt = false;
        }
    }

    /// Why a song cannot play with the current sign-in, if it cannot, and
    /// whether to offer the Library to do something about it.
    fn premium_refusal(&self) -> Option<(&'static str, bool)> {
        if self.auth.has_premium() {
            return None;
        }
        Some(match &self.auth.status {
            AuthStatus::Checking
            | AuthStatus::SignedIn {
                premium: PremiumStatus::Checking,
                ..
            } => ("Checking your YouTube Music Premium status…", false),
            AuthStatus::SignedIn {
                premium: PremiumStatus::Free,
                ..
            } => ("Playback in YumuZip requires YouTube Music Premium.", true),
            AuthStatus::SignedIn {
                premium: PremiumStatus::Failed(_),
                ..
            } => (
                "Confirm your YouTube Music Premium status in Library before playing.",
                true,
            ),
            _ => (
                "Sign in with a YouTube Music Premium account to play songs.",
                true,
            ),
        })
    }

    fn sync_player_next(&self) {
        let next_id = self
            .playback
            .follow_index()
            .and_then(|i| self.playback.queue.get(i))
            .map(|item| item.track.id.clone());
        self.player.set_next(self.playback.generation, next_id);
    }

    /// Queues `tracks` in order, right after the playing song (`next`) or at
    /// the end. They play at once when nothing else is left to.
    fn queue_tracks(&mut self, tracks: Vec<crate::backend::PlayTrack>, next: bool) {
        let playback = &mut self.playback;
        let len = playback.queue.len();
        let at = match playback.index {
            Some(cur) if next && cur < len => cur + 1,
            _ => len,
        };
        let uids = self.queue_tracks_at(tracks, at, None, true);
        if next && at > 0 {
            self.playback.play_next_uids.extend(uids);
        }
    }

    /// Queues more songs of a picked `collection` after its entries, or at the
    /// end when those are gone.
    fn queue_more(&mut self, tracks: Vec<crate::backend::PlayTrack>, collection: &Collection) {
        let playback = &self.playback;
        let ours = |uid: &u64| collection.queued.contains(uid);
        let play_next =
            |uid| playback.play_next_uids.contains(uid) || collection.play_next.contains(uid);
        let mut at = playback.queue.len();
        if let Some(last) = playback.queue.iter().rposition(|item| ours(&item.uid)) {
            // Not among the songs already played, nor before a song picked to
            // play next.
            at = last.max(playback.index.unwrap_or(0)) + 1;
            let up_next = playback.queue[at..].iter();
            at += up_next.take_while(|item| play_next(&item.uid)).count();
        }
        // Later pages carry on a queue that ran out waiting for them, not one
        // stopped by an error or the sleep timer.
        let current = playback.index.and_then(|i| playback.queue.get(i));
        let ran_out = current.is_some_and(|item| self.autoplay_waits == Some(item.uid));
        // Play now under shuffle shuffles the whole playlist, so its later
        // songs go anywhere after the playing one and those to play next.
        let shuffled = playback.shuffle && collection.place == QueuePlace::Now;
        let mix_from = shuffled.then(|| {
            let start = playback.index.map_or(0, |cur| cur + 1);
            let up_next = playback.queue[start..at].iter();
            start + up_next.take_while(|item| play_next(&item.uid)).count()
        });
        let carry_on = collection.queued.is_empty() || ran_out;
        let uids = self.queue_tracks_at(tracks, at, mix_from, carry_on);
        let playback = &mut self.playback;
        if collection.place == QueuePlace::Now {
            playback.from_uids.extend(&uids);
        }
        // Shuffle turned on meanwhile puts them back together when it goes off.
        if let Some(order) = &mut playback.unshuffled_order {
            let at = if let Some(last) = order.iter().rposition(ours) {
                // Songs already played do not matter there.
                let up_next = playback.index.map_or(0, |cur| cur + 1);
                let played = &playback.queue[..up_next];
                let played = |uid: &u64| played.iter().any(|item| item.uid == *uid);
                let rest = order[last + 1..].iter();
                let kept = rest.take_while(|uid| played(uid) || collection.play_next.contains(uid));
                last + 1 + kept.count()
            } else if shuffled {
                // Behind all that was up next, also what was added since.
                let start = playback.index.map_or(0, |cur| cur + 1);
                for item in &playback.queue[start..] {
                    if !uids.contains(&item.uid) && !order.contains(&item.uid) {
                        order.push(item.uid);
                    }
                }
                order.len()
            } else {
                // Queued last and in order already.
                return;
            };
            order.splice(at..at, uids);
        }
    }

    /// Queues songs at `at`, or mixed with those from `mix_from` up to there.
    /// If the queue had stopped right before them, they play when `carry_on`.
    fn queue_tracks_at(
        &mut self,
        tracks: Vec<crate::backend::PlayTrack>,
        at: usize,
        mix_from: Option<usize>,
        carry_on: bool,
    ) -> Vec<u64> {
        let items: Vec<_> = tracks
            .into_iter()
            .map(|track| self.playback.alloc_item(track))
            .collect();
        let uids = items.iter().map(|item| item.uid).collect();
        let len = self.playback.queue.len();
        let Some(cur) = self.playback.index.filter(|&cur| cur < len) else {
            self.playback.queue = items;
            self.start_queue_index(0);
            return uids;
        };
        if let Some(from) = mix_from {
            let queued = self.playback.queue.drain(from..at).collect();
            let mixed = ui::player_bar::mix(queued, items);
            self.playback.queue.splice(from..from, mixed);
        } else {
            self.playback.queue.splice(at..at, items);
        }
        if carry_on && self.playback.status == PlayStatus::Stopped && at == cur + 1 {
            // The queue had finished: play what was added instead of
            // stranding it.
            self.start_queue_index(at);
        } else {
            self.sync_player_next();
        }
        uids
    }

    /// Plays or queues an album or playlist, once its songs are here.
    fn queue_collection(&mut self, page: Page, place: QueuePlace, start: usize) {
        let Some((kind, id)) = page.detail_key() else {
            return;
        };
        if !self.require_premium() {
            return;
        }
        // Autoplay lets what the user picked go first.
        if let Radio::Loading { request, seed } = self.playback.radio
            && self.autoplay_request == Some(request)
        {
            self.playback.radio = Radio::None;
            self.autoplay_waits = Some(seed);
        }
        if place == QueuePlace::Now {
            // It replaces the queue, and all still on its way there. Until it
            // does, one that is partly there still gets the rest.
            let collections = &mut self.playback.collections;
            collections.retain(|collection| !collection.queued.is_empty());
        }
        self.playback.collection_error = None;
        self.collection_request += 1;
        let request = self.collection_request;
        self.playback.collections.push_back(Collection {
            request,
            title: page.title().to_string(),
            place,
            start,
            from: (kind == DetailKind::Playlist).then(|| id.to_string()),
            songs: Vec::new(),
            loading: true,
            failed: None,
            queued: HashSet::new(),
            play_next: HashSet::new(),
            playlist: None,
            pages: HashSet::new(),
        });
        let library_only = page.is_library_playlist();
        // The open page may have more songs than its cached copy, or none.
        let here = match &self.detail.current {
            Some(DetailLoad::Loaded(detail)) if self.page.same_destination(&page) => {
                Some((detail.clone(), self.detail.seen_tv_continuations.clone()))
            }
            _ => self.detail.get_cached(kind, id, library_only),
        };
        if let Some((detail, seen)) = here {
            if let Some(collection) = self.playback.collections.back_mut() {
                collection.pages = seen;
            }
            self.collection_loaded(request, Ok(detail));
        } else {
            let auth_attempt = self.auth.is_signed_in().then_some(self.auth.attempt);
            self.backend
                .load_collection(request, auth_attempt, kind, id.to_string(), library_only);
        }
    }

    /// Takes in the songs of a picked album or playlist. One the user has
    /// moved on from is no longer listed, so its late answer does nothing.
    fn collection_loaded(&mut self, request: u64, result: Result<Detail, String>) {
        let result = result.map(|mut detail| {
            self.patch_saved_edits(&mut detail);
            detail
        });
        let mut collections = self.playback.collections.iter_mut();
        let Some(collection) = collections.find(|c| c.request == request) else {
            return;
        };
        collection.loading = false;
        match result {
            Ok(detail) => {
                collection.songs = ui::detail::collection_songs(&detail);
                // Play now and Add to queue take all of a long playlist, page
                // by page.
                if let Detail::Playlist(playlist) = detail
                    && collection.place != QueuePlace::Next
                {
                    collection.playlist = Some(playlist);
                }
            }
            Err(why) => collection.failed = Some(why),
        }
        self.load_collection_page(request);
        self.queue_loaded_collections();
    }

    /// Asks for the next page of a playlist being played or added to the
    /// queue, if it has one.
    fn load_collection_page(&mut self, request: u64) {
        let mut collections = self.playback.collections.iter_mut();
        let Some(collection) = collections.find(|c| c.request == request) else {
            return;
        };
        let playlist = collection.playlist.as_ref();
        let Some(next) = playlist.and_then(|p| p.next_page.clone()) else {
            return;
        };
        collection.pages.insert(next.token().to_string());
        collection.loading = true;
        let auth_attempt = self.auth.is_signed_in().then_some(self.auth.attempt);
        self.backend
            .load_collection_page(request, auth_attempt, next);
    }

    fn collection_page_loaded(
        &mut self,
        request: u64,
        result: Result<crate::backend::PlaylistPage, String>,
    ) {
        let mut collections = self.playback.collections.iter_mut();
        let Some(collection) = collections.find(|c| c.request == request) else {
            return;
        };
        let Some(playlist) = &mut collection.playlist else {
            return;
        };
        collection.loading = false;
        let result = result.and_then(|page| match &page.next_page {
            // It leads back to an earlier page.
            Some(next) if collection.pages.contains(next.token()) => {
                Err("Could not load more songs right now.".to_string())
            }
            _ => Ok(page),
        });
        match result {
            Ok(page) => {
                let edits = self.playlist_edits.get_mut(playlist_key(&playlist.id));
                let edits = edits.map(|edits| {
                    edits.retain(|_, (at, _)| at.elapsed() < PLAYLIST_EDIT_LIFETIME);
                    &*edits
                });
                let mut tracks = new_on_page(edits, playlist, page.tracks);
                playlist.next_page = page.next_page;
                playlist.tracks.extend(tracks.iter().cloned());
                if let Some(edits) = edits {
                    tracks.extend(added_at_end(edits, playlist));
                }
                let artwork = playlist.artwork.as_deref();
                let songs = tracks.iter().filter(|track| !track.id.is_empty());
                collection.songs.extend(songs.map(|track| {
                    crate::backend::PlayTrack::from_track_row(track, &[], None, artwork)
                }));
            }
            Err(why) => {
                collection.failed = Some(why);
                collection.playlist = None;
            }
        }
        self.load_collection_page(request);
        self.queue_loaded_collections();
    }

    /// Queues the songs that are here of the picked albums and playlists, up
    /// to the first one with none in the queue yet.
    fn queue_loaded_collections(&mut self) {
        // Shown last: a song that starts clears it.
        let mut failed = None;
        let mut at = 0;
        while let Some(mut collection) = self.playback.collections.remove(at) {
            let songs = std::mem::take(&mut collection.songs);
            if !songs.is_empty() {
                if !self.require_premium() {
                    self.playback.collections.clear();
                    return;
                }
                let newest = self.playback.queue.iter().map(|item| item.uid).max();
                match collection.place {
                    QueuePlace::Now if collection.queued.is_empty() => {
                        // Starting a queue drops what is on its way to the
                        // old one; these were picked for this one.
                        let later = self.playback.collections.split_off(at);
                        at = 0;
                        self.apply(Action::PlayQueue {
                            tracks: songs,
                            start_index: collection.start,
                            from: collection.from.clone(),
                        });
                        self.playback.collections = later;
                    }
                    QueuePlace::Next => self.queue_tracks(songs, true),
                    QueuePlace::Now | QueuePlace::Last => self.queue_more(songs, &collection),
                }
                let entries = self.playback.queue.iter().map(|item| item.uid);
                let new = entries.filter(|&uid| Some(uid) > newest);
                collection.queued.extend(new);
            }
            if collection.loading {
                // What was picked after it waits for its first songs only:
                // the rest go after those.
                let waits = collection.queued.is_empty();
                self.playback.collections.insert(at, collection);
                if waits {
                    break;
                }
                at += 1;
            } else if let Some(why) = collection.failed {
                failed = Some(if !collection.queued.is_empty() {
                    format!("Only part of {} was added. {why}", collection.title)
                } else {
                    why
                });
            } else if collection.queued.is_empty() {
                failed = Some(format!(
                    "There are no songs to play in {}.",
                    collection.title
                ));
            }
        }
        if failed.is_some() {
            self.playback.collection_error = failed;
        }
        if self.playback.collections.is_empty()
            && let Some(uid) = self.autoplay_waits.take()
            && self.playback.repeat == RepeatMode::Off
            && self.playback.status == PlayStatus::Stopped
            && self.playback.index_of_uid(uid) == self.playback.index
        {
            self.autoplay_from_end();
        }
    }

    /// Brings a playlist that just loaded in line with edits saved this
    /// sign-in. Returns whether there were any.
    fn patch_saved_edits(&mut self, detail: &mut Detail) -> bool {
        let Detail::Playlist(playlist) = detail else {
            return false;
        };
        let Some(edits) = self.playlist_edits.get_mut(playlist_key(&playlist.id)) else {
            return false;
        };
        edits.retain(|_, (at, _)| at.elapsed() < PLAYLIST_EDIT_LIFETIME);
        apply_playlist_edits(edits, playlist);
        !edits.is_empty()
    }

    fn start_queue_index(&mut self, index: usize) {
        self.start_queue_at(index, false, Duration::ZERO);
    }

    /// Start the queue at `index`; `follows` when it comes after the song
    /// that just ended, so one already playing on from it carries on. `at`
    /// is how far into the song to start.
    fn start_queue_at(&mut self, index: usize, follows: bool, at: Duration) {
        let Some(item) = self.playback.queue.get(index) else {
            return;
        };
        let video_id = item.track.id.clone();
        // Paused as one song ended into the next: the next stays paused.
        let paused = follows
            && matches!(
                self.playback.status,
                PlayStatus::Paused | PlayStatus::Loading { paused: true }
            );
        self.playback.generation += 1;
        self.playback.pending_seek = None;
        self.playback.pending_resume = None;
        self.playback.index = Some(index);
        let next_id = self
            .playback
            .follow_index()
            .and_then(|i| self.playback.queue.get(i))
            .map(|next| next.track.id.clone());
        self.playback.status = PlayStatus::Loading { paused };
        self.playback.unloaded = false;
        self.playback.position = at;
        self.playback.error = None;
        self.playback.needs_sign_in_prompt = false;
        self.playback.collection_error = None;
        self.autoplay_waits = None;
        match &self.setup {
            Setup::Ready if follows => {
                self.player
                    .play_following(self.playback.generation, video_id, next_id, paused);
            }
            Setup::Ready if !at.is_zero() => {
                self.playback.resume_seq += 1;
                let resume_id = self.playback.resume_seq;
                self.playback.pending_resume = Some(resume_id);
                self.player
                    .play_from(self.playback.generation, video_id, next_id, at, resume_id);
            }
            Setup::Ready => self
                .player
                .play(self.playback.generation, video_id, next_id),
            // Shown as the playing song at once; it starts when yt-dlp is in.
            Setup::Waiting(_) => self.waiting_for_setup = true,
            Setup::Failed(why) => {
                self.playback.stop_loading();
                self.playback.error = Some(format!("Playback is not set up: {why}"));
                self.waiting_for_setup = true;
            }
        }
    }

    /// Looks for a newer yt-dlp when YouTube refused a stream, at most once
    /// an hour.
    fn update_yt_dlp_if_refused(&mut self, error: &str) {
        if !error.contains(crate::player::REFUSED) {
            return;
        }
        let recent = self
            .forced_update_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(60 * 60));
        if !recent {
            self.forced_update_at = Some(Instant::now());
            self.backend.update_yt_dlp_now();
        }
    }

    /// Makes sure YumuZip's own yt-dlp is there, getting it when it is missing.
    fn prepare_playback(&mut self) {
        self.setup = Setup::Waiting(None);
        self.sync_setup_notice();
        self.backend.prepare_playback();
    }

    /// Checks GitHub Releases for a newer stable version of YumuZip.
    /// Quiet startup checks (`manual = false`) keep errors silent; manual
    /// checks (`manual = true`) show busy feedback and any error in Settings.
    fn check_for_updates(&mut self, manual: bool) {
        // A download or install in progress is not interrupted.
        if self.update.installing() {
            return;
        }
        match self.update {
            crate::update::UpdateStatus::Checking { manual: true } => return,
            crate::update::UpdateStatus::Checking { manual: false } if manual => {
                // Promote the in-flight startup check instead of firing a second request.
                self.update = crate::update::UpdateStatus::Checking { manual: true };
                return;
            }
            crate::update::UpdateStatus::Checking { manual: false } => return,
            _ => {}
        }
        self.update_request += 1;
        self.update = crate::update::UpdateStatus::Checking { manual };
        self.backend
            .check_for_updates(self.update_channel, self.update_request);
    }

    fn handle_setup(&mut self, update: SetupUpdate) {
        self.setup = match update {
            SetupUpdate::Ready | SetupUpdate::Missing { system: true } => Setup::Ready,
            SetupUpdate::Missing { system: false } => Setup::Waiting(None),
            // A system yt-dlp plays meanwhile: the download stays quiet.
            SetupUpdate::Downloading(_) if self.setup == Setup::Ready => Setup::Ready,
            SetupUpdate::Downloading(progress) => Setup::Waiting(Some(progress)),
            SetupUpdate::Failed { system: true, .. } => Setup::Ready,
            SetupUpdate::Failed { why, system: false } => Setup::Failed(why),
        };
        self.sync_setup_notice();
        match &self.setup {
            Setup::Ready => {
                // A song waiting on setup, or stopped by a setup that failed
                // and was tried again, starts now.
                if std::mem::take(&mut self.waiting_for_setup)
                    && let Some(index) = self.playback.index
                    && (self.playback.unloaded
                        || matches!(
                            self.playback.status,
                            PlayStatus::Loading { .. } | PlayStatus::Stopped
                        ))
                {
                    let paused = self.playback.status == PlayStatus::Loading { paused: true };
                    self.start_queue_at(index, false, self.playback.position);
                    if paused {
                        self.playback.status = PlayStatus::Loading { paused: true };
                        self.player.pause(self.playback.generation);
                    }
                }
            }
            Setup::Failed(why) => {
                // Still waiting: trying again and succeeding plays it.
                if self.waiting_for_setup
                    && matches!(self.playback.status, PlayStatus::Loading { .. })
                {
                    self.playback.stop_loading();
                    self.playback.error = Some(format!("Playback is not set up: {why}"));
                }
            }
            Setup::Waiting(_) => {}
        }
    }

    fn sync_setup_notice(&mut self) {
        self.playback.setup_failed = matches!(self.setup, Setup::Failed(_));
        self.playback.setup_notice = match &self.setup {
            Setup::Ready => None,
            Setup::Waiting(None) => Some("Setting up playback…".into()),
            Setup::Waiting(Some(p)) if p.total.is_some_and(|total| p.done >= total) => {
                Some("Getting playback ready…".into())
            }
            Setup::Waiting(Some(p)) => Some(match p.total {
                Some(total) => format!(
                    "Setting up playback… {} of {} MB",
                    p.done / 1_000_000,
                    total.div_ceil(1_000_000)
                ),
                None => format!("Setting up playback… {} MB", p.done / 1_000_000),
            }),
            Setup::Failed(why) => Some(format!("Could not set up playback: {why}")),
        };
    }

    fn stop_playback(&mut self) {
        // Stopped on purpose: a later setup must not start it.
        self.waiting_for_setup = false;
        self.playback.generation += 1;
        self.playback.pending_seek = None;
        self.playback.pending_resume = None;
        self.playback.status = PlayStatus::Stopped;
        self.playback.unloaded = false;
        self.playback.position = Duration::ZERO;
        // A radio still loading would start playing again when it lands.
        self.playback.radio = Radio::None;
        // So would an album or playlist, unless its first songs are here: the
        // rest only join them.
        let collections = &mut self.playback.collections;
        collections.retain(|collection| !collection.queued.is_empty());
        self.autoplay_waits = None;
        self.player.stop(self.playback.generation);
    }

    /// Stops playback once the sleep timer runs out. Returns how long until
    /// the timer needs another look: when its minutes left change, so the
    /// Queue panel shows them right.
    fn sync_sleep(&mut self, now: Instant) -> Option<Duration> {
        const MINUTE: Duration = Duration::from_secs(60);
        let Some(SleepTimer::At(at)) = self.playback.sleep else {
            return None;
        };
        let left = at.saturating_duration_since(now);
        if !left.is_zero() {
            let whole_minutes = (left.as_nanos() - 1) / MINUTE.as_nanos();
            return Some(left - MINUTE * whole_minutes as u32);
        }
        self.playback.sleep = None;
        match self.playback.status {
            PlayStatus::Playing | PlayStatus::Loading { paused: false } => {
                self.apply(Action::TogglePause);
            }
            // Between songs: a radio still loading must not start playing.
            PlayStatus::Stopped => self.stop_playback(),
            PlayStatus::Paused | PlayStatus::Loading { paused: true } => {}
        }
        Some(Duration::ZERO)
    }

    /// Moves the playing or paused song to `to`.
    fn seek_to(&mut self, to: Duration) {
        self.playback.position = to;
        // Nothing to seek in yet; Play starts there.
        if self.playback.unloaded {
            return;
        }
        self.playback.seek_seq += 1;
        let seek_id = self.playback.seek_seq;
        self.playback.pending_seek = Some(seek_id);
        self.player.seek(self.playback.generation, seek_id, to);
    }

    /// Opens with the queue and position the app was last closed with,
    /// paused.
    fn restore_session(&mut self, session: crate::session::Session) {
        if session.queue.is_empty() {
            return;
        }
        self.playback.replace_queue(session.queue, None);
        self.playback.index = Some(session.index);
        self.playback.position = Duration::from_secs(session.position_secs);
        self.playback.status = PlayStatus::Paused;
        self.playback.unloaded = true;
    }

    /// Downloads the song the app opened on, so Play resumes it at once
    /// rather than after fetching everything up to where it stopped. Waits
    /// for yt-dlp and for Premium, which playing needs.
    fn sync_restored_song(&mut self) {
        if self.restored_prepared
            || !self.playback.unloaded
            || self.setup != Setup::Ready
            || !self.auth.has_premium()
        {
            return;
        }
        if let Some(item) = self.playback.index.and_then(|i| self.playback.queue.get(i)) {
            self.restored_prepared = true;
            self.player.prepare(item.track.id.clone());
        }
    }

    /// Saves the queue when it, the current song or playing or not changes.
    /// The position goes with it, and is saved again on exit, so nothing is
    /// written while a song just plays.
    fn sync_session(&mut self) {
        let playback = &self.playback;
        let mut hasher = std::hash::DefaultHasher::new();
        for item in &playback.queue {
            item.uid.hash(&mut hasher);
        }
        playback.index.hash(&mut hasher);
        playback.is_playing().hash(&mut hasher);
        let key = hasher.finish();
        if self
            .session_seen
            .replace(key)
            .is_some_and(|seen| seen != key)
        {
            self.save_session();
        }
    }

    fn save_session(&self) {
        let playback = &self.playback;
        let session = match playback.index {
            Some(index) if index < playback.queue.len() => crate::session::Session::new(
                playback.queue.iter().map(|item| &item.track),
                index,
                playback.position.as_secs(),
            ),
            _ => crate::session::Session::default(),
        };
        self.backend.save_session(session);
    }

    /// Puts the song whose audio just started at the top of History.
    /// Only once it is heard: a song that loads paused counts when resumed,
    /// and one skipped before that never counts.
    fn record_history(&mut self) {
        let generation = self.playback.generation;
        if self.playback.status != PlayStatus::Playing
            // Started, but silent until it resumes further in.
            || self.playback.pending_resume.is_some()
            || self.history_generation == Some(generation)
        {
            return;
        }
        let Some(item) = self.playback.index.and_then(|i| self.playback.queue.get(i)) else {
            return;
        };
        self.history_generation = Some(generation);
        if self.history.record(&item.track) {
            self.backend
                .save_history(crate::history::HistoryChange::Played(item.track.clone()));
        }
    }

    fn handle_player_event(&mut self, event: PlayerEvent) {
        match event {
            PlayerEvent::Started {
                generation,
                duration,
            } if generation == self.playback.generation => {
                if let Some(dur) = duration
                    && let Some(item) = self
                        .playback
                        .index
                        .and_then(|i| self.playback.queue.get_mut(i))
                    && item.track.duration_secs.is_none()
                {
                    item.track.duration_secs = Some(dur.as_secs().min(u64::from(u32::MAX)) as u32);
                }
                self.playback.status = match self.playback.status {
                    PlayStatus::Loading { paused: true } => PlayStatus::Paused,
                    PlayStatus::Loading { paused: false } | PlayStatus::Playing => {
                        PlayStatus::Playing
                    }
                    PlayStatus::Paused => PlayStatus::Paused,
                    PlayStatus::Stopped => PlayStatus::Stopped,
                };
                self.record_history();
            }
            PlayerEvent::Resumed {
                generation,
                resume_id,
                result,
            } if generation == self.playback.generation => {
                if self.playback.pending_resume == Some(resume_id) {
                    self.playback.pending_resume = None;
                    match result {
                        Ok(()) => {
                            self.playback.error = None;
                            self.playback.needs_sign_in_prompt = false;
                            self.playback.status = PlayStatus::Playing;
                            self.record_history();
                        }
                        Err(error) => {
                            self.playback.error = Some(error);
                            self.playback.needs_sign_in_prompt = false;
                            if self.playback.status == PlayStatus::Playing {
                                self.playback.status = PlayStatus::Paused;
                            }
                        }
                    }
                }
            }
            PlayerEvent::Position {
                generation,
                position,
            } if generation == self.playback.generation => {
                if self.playback.pending_seek.is_none()
                    && matches!(
                        self.playback.status,
                        PlayStatus::Playing | PlayStatus::Paused
                    )
                {
                    self.playback.position = position;
                }
            }
            PlayerEvent::Seeked {
                generation,
                seek_id,
                result,
                paused,
            } if generation == self.playback.generation => {
                if self.playback.pending_seek == Some(seek_id) {
                    self.playback.pending_seek = None;
                    match result {
                        Ok(position) => {
                            self.playback.position = position;
                            self.playback.error = None;
                        }
                        Err(error) => {
                            self.playback.error = Some(error);
                            self.playback.needs_sign_in_prompt = false;
                        }
                    }
                    if paused
                        && self.playback.status == PlayStatus::Playing
                        && self.playback.pending_resume.is_none()
                    {
                        self.playback.status = PlayStatus::Paused;
                    }
                }
            }
            PlayerEvent::Failed { generation, error } if generation == self.playback.generation => {
                self.update_yt_dlp_if_refused(&error);
                self.playback.pending_seek = None;
                self.playback.pending_resume = None;
                self.playback.error = Some(error);
                self.playback.needs_sign_in_prompt = false;
                if matches!(self.playback.status, PlayStatus::Loading { .. }) {
                    self.playback.stop_loading();
                }
            }
            PlayerEvent::OutputsListed(outputs) => self.outputs = Some(outputs),
            PlayerEvent::OutputLost { generation, error }
                if generation == self.playback.generation
                    && self.playback.status == PlayStatus::Playing =>
            {
                self.playback.status = PlayStatus::Paused;
                self.playback.error = Some(error);
                self.playback.needs_sign_in_prompt = false;
            }
            PlayerEvent::TrackEnded { generation, error }
                if generation == self.playback.generation =>
            {
                self.playback.pending_seek = None;
                self.playback.pending_resume = None;
                let sleep = &mut self.playback.sleep;
                if sleep.take_if(|s| *s == SleepTimer::EndOfSong).is_some() {
                    self.player.set_end_after_song(false);
                    if error.is_none() {
                        self.playback.error = None;
                        self.stop_playback();
                        return;
                    }
                }
                let goes_on = error.is_none()
                    && self.auth.has_premium()
                    && self.playback.follow_index().is_some();
                if !goes_on {
                    // The player may already be playing the song it was told
                    // comes next; it does not, so stop it.
                    self.player.stop(self.playback.generation);
                }
                if let Some(why) = error {
                    self.update_yt_dlp_if_refused(&why);
                    self.playback.error = Some(format!("Stopped early: {why}"));
                    self.playback.needs_sign_in_prompt = false;
                    self.playback.status = PlayStatus::Stopped;
                } else if let Some(i) = self.playback.follow_index()
                    && self.auth.has_premium()
                {
                    self.start_queue_at(i, true, Duration::ZERO);
                } else {
                    self.playback.status = PlayStatus::Stopped;
                    self.playback.position = Duration::ZERO;
                    // The song played to its end, so an earlier error (a
                    // failed seek, say) no longer applies, and cannot keep a
                    // radio arriving later from playing on.
                    self.playback.error = None;
                    if self.playback.collections.is_empty() {
                        self.autoplay_from_end();
                    } else {
                        // What the user picked comes first.
                        self.autoplay_waits = self
                            .playback
                            .index
                            .and_then(|i| self.playback.queue.get(i))
                            .map(|item| item.uid);
                    }
                }
            }
            _ => {}
        }
    }

    /// The queue ran out: carry on with songs like the last one. The radio
    /// plays its first song when it arrives. A radio already loading for
    /// this song will do; one for an earlier song, or one that failed, is
    /// replaced.
    fn autoplay_from_end(&mut self) {
        if let Some(i) = self.playback.index
            && i + 1 == self.playback.queue.len()
            && self.autoplay
            && self.auth.has_premium()
            && !self.playback.queue[i].track.id.is_empty()
            && self.radio_declined != Some(self.playback.queue[i].uid)
            && !matches!(
                self.playback.radio,
                Radio::Loading { seed, .. } if seed == self.playback.queue[i].uid
            )
        {
            self.radio_from(i);
            self.autoplay_request = Some(self.radio_request);
        }
    }

    /// Fetch songs like the queue entry at `index`, to follow it.
    fn radio_from(&mut self, index: usize) {
        let seed = &self.playback.queue[index];
        let (video_id, artist_id, seed) = (
            seed.track.id.clone(),
            seed.track.artists.first().and_then(|a| a.id.clone()),
            seed.uid,
        );
        self.radio_request += 1;
        self.playback.radio = Radio::Loading {
            request: self.radio_request,
            seed,
        };
        self.backend
            .load_radio(video_id, artist_id, self.radio_mode, self.radio_request);
    }

    fn load_home(&mut self) {
        self.home.request += 1;
        self.home.state = HomeLoad::Loading;
        self.backend.load_home(self.home.request);
    }

    fn search_is_focused(&self, ctx: &egui::Context) -> bool {
        self.page == Page::Search
            && match self.search.focus {
                FocusChange::Focus => true,
                FocusChange::Blur | FocusChange::FocusThenBlur => false,
                FocusChange::Keep => ctx.text_edit_focused(),
            }
    }

    fn blur_search(&mut self) {
        self.search.focus = match self.search.focus {
            FocusChange::Focus | FocusChange::FocusThenBlur => FocusChange::FocusThenBlur,
            FocusChange::Keep | FocusChange::Blur => FocusChange::Blur,
        };
    }

    fn navigate_to(&mut self, next: Page) {
        if self.page.same_destination(&next) {
            if next == Page::Search {
                self.search.focus = FocusChange::Focus;
            }
            return;
        }
        let previous = std::mem::replace(&mut self.page, next);
        if self.back.len() >= MAX_HISTORY {
            self.back.remove(0);
        }
        self.back.push(previous);
        self.forward.clear();
        if self.page == Page::Settings {
            // Before the output menu opens: it keeps the height it opens at.
            self.player.list_outputs();
        }
        if self.page == Page::Search {
            self.search.focus = FocusChange::Focus;
        } else {
            self.blur_search();
        }
        self.sync_detail(false);
    }

    /// Synchronize the detail view with `self.page`: hit the cache if present,
    /// otherwise enter `Loading` immediately and ask the backend to fetch it.
    fn sync_detail(&mut self, force_refresh: bool) {
        self.detail.request += 1;
        self.detail.more_request += 1;
        self.detail.loading_more = false;
        self.detail.more_error = None;
        self.detail.retry_after_sign_out = false;
        self.detail.retry_more_after_sign_out = false;
        self.detail.seen_tv_continuations.clear();
        self.detail.pending_tv_continuation = None;
        let Some((kind, id)) = self.page.detail_key() else {
            self.detail.current = None;
            return;
        };
        let id = id.to_string();
        let library_only = self.page.is_library_playlist();
        if !force_refresh
            && let Some((cached, seen)) = self.detail.get_cached(kind, &id, library_only)
        {
            self.detail.seen_tv_continuations = seen;
            self.detail.current = Some(DetailLoad::Loaded(cached));
            return;
        }
        self.detail.current = Some(DetailLoad::Loading);
        let auth_attempt = self.auth.is_signed_in().then_some(self.auth.attempt);
        self.backend
            .load_detail(self.detail.request, auth_attempt, kind, id, library_only);
    }

    fn apply(&mut self, action: Action) {
        // Going somewhere in the app needs the full window to show it.
        let leaving_mini = self.mini
            && match &action {
                Action::Open(_) | Action::ToggleQueue | Action::ToggleLyrics => true,
                Action::GoBack => !self.back.is_empty(),
                Action::GoForward => !self.forward.is_empty(),
                _ => false,
            };
        if leaving_mini {
            self.mini = false;
            self.window_mode_dirty = true;
        }
        match action {
            Action::ToggleMiniPlayer => {
                self.mini = !self.mini;
                self.window_mode_dirty = true;
            }
            Action::Open(page) => self.navigate_to(page),
            Action::GoBack => {
                if let Some(prev) = self.back.pop() {
                    let current = std::mem::replace(&mut self.page, prev);
                    if self.forward.len() >= MAX_HISTORY {
                        self.forward.remove(0);
                    }
                    self.forward.push(current);
                    self.blur_search();
                    self.sync_detail(false);
                }
            }
            Action::GoForward => {
                if let Some(next) = self.forward.pop() {
                    let current = std::mem::replace(&mut self.page, next);
                    if self.back.len() >= MAX_HISTORY {
                        self.back.remove(0);
                    }
                    self.back.push(current);
                    self.blur_search();
                    self.sync_detail(false);
                }
            }
            Action::RefreshHome => {
                if !matches!(self.home.state, HomeLoad::Loading) {
                    self.artwork.clear_failed();
                    self.load_home();
                    // The signed-in part is asked for again too.
                    self.home.for_you_attempt = None;
                    self.sync_for_you();
                }
            }
            Action::RetryDetail => {
                if self.page.detail_key().is_some() {
                    self.artwork.clear_failed();
                    self.sync_detail(true);
                }
            }
            Action::LoadMorePlaylist => {
                if self.detail.loading_more {
                    return;
                }
                let Some((DetailKind::Playlist, page_id)) = self.page.detail_key() else {
                    return;
                };
                let next = match &self.detail.current {
                    Some(DetailLoad::Loaded(Detail::Playlist(p))) => p.next_page.clone(),
                    _ => None,
                };
                if let Some(next) = next {
                    if let crate::backend::PlaylistContinuation::TvBrowse { token } = &next
                        && self.detail.seen_tv_continuations.contains(token)
                    {
                        self.detail.more_error =
                            Some("Could not load more songs right now. Try again.".to_string());
                        return;
                    }
                    self.detail.more_request += 1;
                    self.detail.loading_more = true;
                    self.detail.more_error = None;
                    self.detail.retry_more_after_sign_out = false;
                    self.detail.pending_tv_continuation = match &next {
                        crate::backend::PlaylistContinuation::TvBrowse { token } => {
                            Some(token.clone())
                        }
                        crate::backend::PlaylistContinuation::RustyPipe { .. } => None,
                    };
                    let auth_attempt = self.auth.is_signed_in().then_some(self.auth.attempt);
                    self.backend.load_playlist_more(
                        self.detail.more_request,
                        auth_attempt,
                        page_id.to_string(),
                        next,
                    );
                }
            }
            Action::RefreshLibrary => {
                if self.auth.is_signed_in() && !matches!(self.library.state, LibraryLoad::Loading) {
                    self.artwork.clear_failed();
                    self.load_library();
                }
            }
            Action::LoadMoreLibrary(tab) => {
                if !self.auth.is_signed_in() || self.library.loading_more.is_some() {
                    return;
                }
                let LibraryLoad::Loaded(data) = &self.library.state else {
                    return;
                };
                let section = match tab {
                    LibraryTab::Playlists => data.playlists.as_ref().ok(),
                    LibraryTab::Albums => data.albums.as_ref().ok(),
                    LibraryTab::Artists => data.artists.as_ref().ok(),
                };
                let Some(section) = section else {
                    return;
                };
                let Some(token) = section.next_token.clone() else {
                    return;
                };
                let seen_tokens = section.seen_tokens.clone();
                self.library.more_request += 1;
                self.library.loading_more = Some(tab);
                self.library.set_more_error(tab, None);
                self.backend.load_library_more(
                    self.auth.attempt,
                    self.library.more_request,
                    tab.kind(),
                    token,
                    seen_tokens,
                );
            }
            Action::LibraryTab(tab) => {
                self.library.tab = tab;
            }
            Action::Suggest(query) => {
                // The terms shown stay until newer ones arrive, so the list
                // does not flicker on every key.
                self.search.suggestions.request += 1;
                if query.is_empty() {
                    self.search.suggestions.clear();
                }
                let request = self.search.suggestions.request;
                self.backend.suggest(query, request);
            }
            Action::Search(query) => {
                // A suggestion still on its way would cover the results.
                self.search.suggestions.clear();
                self.backend
                    .suggest(String::new(), self.search.suggestions.request);
                self.artwork.clear_failed();
                self.search.query = query;
                self.search.id += 1;
                self.search.results.clear();
                self.fetch(self.search.kind);
            }
            Action::SearchKind(kind) => {
                self.search.kind = kind;
                if !self.search.results.contains_key(&kind) {
                    self.fetch(kind);
                }
            }
            Action::RetrySearch => {
                let kind = self.search.kind;
                if matches!(self.search.results.get(&kind), Some(Results::Failed(_))) {
                    self.artwork.clear_failed();
                    self.fetch(kind);
                }
            }
            Action::RetryAuthCheck => {
                if matches!(self.auth.status, AuthStatus::CheckFailed(_)) {
                    self.check_auth();
                }
            }
            Action::RetryPremiumCheck => {
                if let AuthStatus::SignedIn { premium, .. } = &mut self.auth.status
                    && matches!(premium, PremiumStatus::Free | PremiumStatus::Failed(_))
                {
                    *premium = PremiumStatus::Checking;
                    self.check_premium();
                }
            }
            Action::StartSignIn => {
                if matches!(
                    self.auth.status,
                    AuthStatus::Checking | AuthStatus::Saving | AuthStatus::SigningOut { .. }
                ) {
                    return;
                }
                self.navigate_to(Page::Library);
                self.auth.attempt += 1;
                self.auth.status = AuthStatus::RequestingCode;
                self.backend.start_sign_in(self.auth.attempt);
            }
            Action::CancelSignIn => {
                if !self.auth.is_signing_in() {
                    return;
                }
                let cancelled = self.auth.attempt;
                self.auth.attempt += 1;
                self.auth.status = AuthStatus::SignedOut;
                self.backend.cancel_sign_in(cancelled, self.auth.attempt);
            }
            Action::CodeCopied => {
                if let AuthStatus::WaitingForCode { copied, .. } = &mut self.auth.status {
                    *copied = true;
                }
            }
            Action::RetrySetup => {
                // The song a failed setup stopped waits again, and the old
                // reason gives way to the new attempt's progress.
                if self.waiting_for_setup
                    && self.playback.index.is_some()
                    && self.playback.status == PlayStatus::Stopped
                {
                    self.playback.status = PlayStatus::Loading { paused: false };
                    self.playback.error = None;
                }
                self.prepare_playback();
            }
            Action::PlayQueue {
                tracks,
                start_index,
                from,
            } => {
                if !self.require_premium() {
                    return;
                }
                if start_index < tracks.len() {
                    self.playback.collections.clear();
                    self.playback.replace_queue(tracks, from);
                    let start_index = if self.playback.shuffle {
                        self.playback.shuffle_from(start_index)
                    } else {
                        start_index
                    };
                    self.start_queue_index(start_index);
                }
            }
            Action::TogglePause => match self.playback.status {
                PlayStatus::Playing => {
                    self.playback.pending_resume = None;
                    self.playback.status = PlayStatus::Paused;
                    self.player.pause(self.playback.generation);
                }
                PlayStatus::Paused if self.playback.unloaded => {
                    if let Some(i) = self.playback.index
                        && self.require_premium()
                    {
                        self.start_queue_at(i, false, self.playback.position);
                    }
                }
                PlayStatus::Paused => {
                    self.playback.resume_seq += 1;
                    let resume_id = self.playback.resume_seq;
                    self.playback.pending_resume = Some(resume_id);
                    self.playback.status = PlayStatus::Playing;
                    self.player.resume(self.playback.generation, resume_id);
                }
                PlayStatus::Loading { paused: false } => {
                    self.playback.pending_resume = None;
                    self.playback.status = PlayStatus::Loading { paused: true };
                    self.player.pause(self.playback.generation);
                }
                PlayStatus::Loading { paused: true } => {
                    self.playback.resume_seq += 1;
                    let resume_id = self.playback.resume_seq;
                    self.playback.pending_resume = Some(resume_id);
                    self.playback.status = PlayStatus::Loading { paused: false };
                    self.player.resume(self.playback.generation, resume_id);
                }
                PlayStatus::Stopped => {
                    if let Some(i) = self.playback.index
                        && self.auth.has_premium()
                    {
                        self.start_queue_index(i);
                    }
                }
            },
            Action::NextTrack => {
                if let Some(i) = self.playback.next_index()
                    && self.auth.has_premium()
                {
                    self.start_queue_index(i);
                }
            }
            Action::PrevTrack => {
                if let Some(i) = self.playback.index
                    && self.auth.has_premium()
                {
                    if self.playback.position >= Duration::from_secs(3) || i == 0 {
                        if matches!(
                            self.playback.status,
                            PlayStatus::Playing | PlayStatus::Paused
                        ) {
                            self.seek_to(Duration::ZERO);
                        } else {
                            self.start_queue_index(i);
                        }
                    } else {
                        self.start_queue_index(i - 1);
                    }
                }
            }
            Action::Seek(to) => {
                if self.auth.has_premium()
                    && matches!(
                        self.playback.status,
                        PlayStatus::Playing | PlayStatus::Paused
                    )
                    && let Some(track) = self.playback.current()
                {
                    let clamped = track
                        .duration_secs
                        .map_or(to, |total| to.min(Duration::from_secs(u64::from(total))));
                    self.seek_to(clamped);
                }
            }
            Action::SetVolume { volume, commit } => {
                let vol = volume.clamp(0.0, 1.0);
                let changed = (vol - self.playback.volume).abs() >= 1e-4;
                if changed {
                    self.playback.volume = vol;
                    self.playback.muted = vol == 0.0;
                    self.player.set_volume(vol);
                    self.volume_dirty = true;
                }
                // Not while dragging: a drag down to zero passes every level
                // on the way, and unmuting goes back to where it started.
                if commit && vol > 0.0 {
                    self.playback.unmuted_volume = vol;
                }
                if commit && self.volume_dirty {
                    self.volume_dirty = false;
                    self.backend.save_settings(self.current_settings());
                }
            }
            Action::AdjustVolume(delta) => {
                let next = (((self.playback.volume + delta).clamp(0.0, 1.0)) * 20.0).round() / 20.0;
                self.apply(Action::SetVolume {
                    volume: next,
                    commit: true,
                });
            }
            Action::ToggleMute => {
                if self.playback.muted || self.playback.volume == 0.0 {
                    let restored = if self.playback.unmuted_volume > 0.0 {
                        self.playback.unmuted_volume
                    } else {
                        1.0
                    };
                    self.playback.muted = false;
                    self.playback.volume = restored;
                } else {
                    self.playback.unmuted_volume = self.playback.volume;
                    self.playback.muted = true;
                    self.playback.volume = 0.0;
                }
                self.player.set_volume(self.playback.volume);
                self.volume_dirty = false;
                self.backend.save_settings(self.current_settings());
            }
            Action::ToggleLyrics => {
                // From the Mini player it always opens: the panel was hidden,
                // so closing it would look like nothing happened.
                self.lyrics.open = leaving_mini || !self.lyrics.open;
                if self.lyrics.open {
                    self.queue_open = false;
                }
                self.sync_lyrics();
            }
            Action::OpenSaveToPlaylist {
                track,
                return_focus,
            } => {
                if !self.auth.is_signed_in() || track.id.is_empty() {
                    return;
                }
                self.open_save_to(track, return_focus);
            }
            Action::SetInPlaylist { playlist_id, add } => {
                let Some(save) = &self.save_to else {
                    return;
                };
                if save.attempt != self.auth.attempt || !self.auth.is_signed_in() {
                    self.save_to = None;
                    return;
                }
                let listed = save.listed(&playlist_id).unwrap_or(false);
                let known = self.known_in_playlist(&save.track.id, &playlist_id, listed);
                let known = self.save_edits.shown(&save.track.id, &playlist_id, known);
                if let Some((video_id, playlist_id, add, request)) =
                    self.save_edits
                        .set(&save.track, &playlist_id, add, known, self.auth.attempt)
                {
                    self.backend.save_to_playlist(
                        self.auth.attempt,
                        video_id,
                        playlist_id,
                        add,
                        request,
                    );
                }
            }
            Action::RetrySaveToPlaylist => {
                if let Some(save) = &mut self.save_to
                    && matches!(save.choices, ui::save_to::Choices::Failed(_))
                {
                    self.save_request += 1;
                    save.retry(self.save_request);
                    self.backend.load_playlist_choices(
                        save.attempt,
                        save.track.id.clone(),
                        save.request,
                    );
                }
            }
            Action::CloseSaveToPlaylist => {
                if let Some(save) = self.save_to.take() {
                    let next = (!self.failed_save.is_empty() && self.auth.is_signed_in())
                        .then(|| self.failed_save.remove(0));
                    match next {
                        Some(track) => self.open_save_to(track, save.return_focus),
                        None => self.focus_after_dialog = save.return_focus,
                    }
                }
            }
            Action::SeekBy { by, forward } => {
                let to = if forward {
                    self.playback.position + by
                } else {
                    self.playback.position.saturating_sub(by)
                };
                self.apply(Action::Seek(to));
            }
            Action::ToggleLike => {
                if let Some(heart) = Self::heart(&self.playback, &self.auth, &self.likes) {
                    let like = Action::SetLike {
                        video_id: heart.video_id.to_string(),
                        liked: !heart.liked,
                    };
                    self.apply(like);
                }
            }
            Action::SetLike { video_id, liked } => {
                self.sync_like();
                if !self.auth.is_signed_in() {
                    return;
                }
                if liked
                    && let Some(track) = self
                        .playback
                        .queue
                        .iter()
                        .find(|item| item.track.id == video_id)
                {
                    self.like_rows.insert(
                        video_id.clone(),
                        crate::backend::TrackRow::from_play_track(&track.track),
                    );
                }
                if let Some((id, liked, request)) = self.likes.set(&video_id, liked) {
                    self.backend
                        .save_like(self.auth.attempt, id, liked, request);
                }
            }
            Action::RetryLyrics => {
                self.lyrics.retry();
                self.sync_lyrics();
            }
            Action::ToggleQueue => {
                // From the Mini player it always opens: the panel was hidden,
                // so closing it would look like nothing happened.
                self.queue_open = leaving_mini || !self.queue_open;
                if self.queue_open && self.lyrics.open {
                    self.lyrics.open = false;
                    self.sync_lyrics();
                }
            }
            Action::JumpToQueue(uid) => {
                if !self.require_premium() {
                    return;
                }
                if let Some(index) = self.playback.index_of_uid(uid) {
                    // One already playing still gets the rest of its songs.
                    self.playback
                        .collections
                        .retain(|c| c.place != QueuePlace::Now || !c.queued.is_empty());
                    self.start_queue_index(index);
                    self.queue_loaded_collections();
                }
            }
            Action::StartRadio(track) => {
                if track.id.is_empty() || !self.require_premium() {
                    return;
                }
                // The song plays at once; the songs like it follow when they
                // arrive.
                let video_id = track.id.clone();
                let artist_id = track.artists.first().and_then(|a| a.id.clone());
                self.playback.collections.clear();
                self.playback.replace_queue(vec![track], None);
                self.start_queue_index(0);
                self.radio_request += 1;
                self.playback.radio = Radio::Loading {
                    request: self.radio_request,
                    seed: self.playback.queue[0].uid,
                };
                self.backend
                    .load_radio(video_id, artist_id, self.radio_mode, self.radio_request);
            }
            Action::RadioFromCurrent => {
                let Some(cur) = self
                    .playback
                    .index
                    .filter(|&i| i < self.playback.queue.len())
                else {
                    return;
                };
                if self.playback.queue[cur].track.id.is_empty() || !self.require_premium() {
                    return;
                }
                // What was up next goes at once; the radio's songs replace it.
                self.playback.collections.clear();
                self.playback.queue.truncate(cur + 1);
                self.sync_player_next();
                self.radio_from(cur);
            }
            Action::ToggleAutoplay => {
                self.autoplay = !self.autoplay;
                if !self.autoplay
                    && let Radio::Loading { request, .. } = self.playback.radio
                    && self.autoplay_request == Some(request)
                {
                    self.playback.radio = Radio::None;
                }
                self.volume_dirty = false;
                self.backend.save_settings(self.current_settings());
            }
            Action::ToggleNormalizeVolume => {
                self.normalize_volume = !self.normalize_volume;
                self.player.set_normalize(self.normalize_volume);
                self.volume_dirty = false;
                self.backend.save_settings(self.current_settings());
            }
            Action::ToggleColorFromArt => {
                self.color_from_art = !self.color_from_art;
                self.volume_dirty = false;
                self.backend.save_settings(self.current_settings());
            }
            Action::ListOutputs => self.player.list_outputs(),
            Action::SetOutput(output) => {
                if output != self.output {
                    self.player
                        .choose_output(output.as_ref().map(|output| output.id.clone()));
                    self.output = output;
                    self.volume_dirty = false;
                    self.backend.save_settings(self.current_settings());
                }
            }
            Action::SetEqualizer(equalizer) => {
                let equalizer = equalizer.clamped();
                if equalizer != self.equalizer {
                    self.equalizer = equalizer;
                    self.player.set_equalizer(&equalizer);
                    self.volume_dirty = false;
                    self.backend.save_settings(self.current_settings());
                }
            }
            Action::SetSleep(sleep) => {
                self.playback.sleep = sleep;
                self.player
                    .set_end_after_song(sleep == Some(SleepTimer::EndOfSong));
                self.sync_player_next();
            }
            Action::ToggleShuffle => {
                self.playback.set_shuffle(!self.playback.shuffle);
                self.sync_player_next();
                self.volume_dirty = false;
                self.backend.save_settings(self.current_settings());
            }
            Action::CycleRepeat => {
                self.playback.repeat = self.playback.repeat.cycled();
                // Repeat now decides what follows, so a radio autoplay asked
                // for before must not start; one the user asked for stays.
                if self.playback.repeat != RepeatMode::Off
                    && let Radio::Loading { request, .. } = self.playback.radio
                    && self.autoplay_request == Some(request)
                {
                    self.playback.radio = Radio::None;
                }
                self.sync_player_next();
                self.volume_dirty = false;
                self.backend.save_settings(self.current_settings());
            }
            Action::SetRadioMode(mode) => {
                if self.radio_mode != mode {
                    self.radio_mode = mode;
                    self.volume_dirty = false;
                    self.backend.save_settings(self.current_settings());
                }
            }
            Action::PlayNext(track) => {
                if !track.id.is_empty() && self.require_premium() {
                    self.queue_tracks(vec![track], true);
                }
            }
            Action::AddToQueue(track) => {
                if !track.id.is_empty() && self.require_premium() {
                    self.queue_tracks(vec![track], false);
                }
            }
            Action::QueueCollection { page, place, start } => {
                self.queue_collection(page, place, start);
            }
            Action::RemoveFromQueue(uid) => {
                let Some(remove_idx) = self.playback.index_of_uid(uid) else {
                    return;
                };
                if self.playback.index == Some(remove_idx) {
                    return;
                }
                self.playback.queue.remove(remove_idx);
                self.playback.play_next_uids.remove(&uid);
                if let Some(order) = &mut self.playback.unshuffled_order {
                    order.retain(|&id| id != uid);
                }
                if let Some(cur) = &mut self.playback.index
                    && remove_idx < *cur
                {
                    *cur -= 1;
                }
                self.sync_player_next();
            }
            Action::MoveInQueue { uid, before } => {
                if self.playback.move_up_next(uid, before) {
                    self.sync_player_next();
                }
            }
            Action::PlayQueuedNext(uid) => {
                let start = self.playback.index.map_or(0, |cur| cur + 1);
                let up_next = self.playback.queue.get(start..).unwrap_or_default();
                if let Some(first) = up_next.first().map(|item| item.uid)
                    && up_next.iter().any(|item| item.uid == uid)
                {
                    // Turning shuffle off leaves it there, even if it was
                    // already first.
                    self.playback.play_next_uids.insert(uid);
                    if self.playback.move_up_next(uid, Some(first)) {
                        self.sync_player_next();
                    }
                }
            }
            Action::ClearUpNext => {
                self.playback.collections.clear();
                self.autoplay_waits = None;
                // Clearing what is up next also stops a radio still filling
                // it, and Autoplay does not bring one back for that song.
                if let Radio::Loading { seed, .. } = self.playback.radio {
                    self.radio_declined = Some(seed);
                }
                self.playback.radio = Radio::None;
                if let Some(cur) = self.playback.index
                    && cur + 1 < self.playback.queue.len()
                {
                    let removed: HashSet<u64> = self.playback.queue[cur + 1..]
                        .iter()
                        .map(|item| item.uid)
                        .collect();
                    self.playback.queue.truncate(cur + 1);
                    self.playback
                        .play_next_uids
                        .retain(|id| !removed.contains(id));
                    if let Some(order) = &mut self.playback.unshuffled_order {
                        order.retain(|id| !removed.contains(id));
                    }
                    self.sync_player_next();
                }
            }
            Action::SetZoom(zoom) => {
                let zoom = crate::settings::clamp_zoom(zoom);
                if zoom != self.zoom {
                    self.zoom = zoom;
                    self.zoom_pending = Some(zoom);
                    self.volume_dirty = false;
                    self.backend.save_settings(self.current_settings());
                }
            }
            Action::SetTheme(theme) => {
                self.theme = theme;
                self.palette = self.theme.palette().with_accent(self.accent);
                self.theme_dirty = true;
                self.volume_dirty = false;
                self.backend.save_settings(self.current_settings());
            }
            Action::SetAccent(accent) => {
                self.accent = accent;
                self.palette = self.theme.palette().with_accent(accent);
                self.theme_dirty = true;
                self.volume_dirty = false;
                self.backend.save_settings(self.current_settings());
            }
            Action::CloseWindow => {
                if self.volume_dirty {
                    self.volume_dirty = false;
                    self.backend.save_settings(self.current_settings());
                }
                self.close_requested = true;
            }
            Action::LoadArtwork(key) => {
                if self.artwork.should_request(&key)
                    && self
                        .backend
                        .load_artwork(self.artwork.generation(), key.clone())
                {
                    self.artwork.mark_in_flight(key);
                }
            }
            Action::UploadArtwork(_) | Action::KeepArtwork(_) => {}
            Action::SignOut => {
                let AuthStatus::SignedIn { premium, .. } = &self.auth.status else {
                    return;
                };
                let previous_premium = premium.clone();
                self.stop_playback();
                // A radio still loading is dropped too, so its late answer
                // cannot start playback if the sign-out fails.
                self.playback.radio = Radio::None;
                self.playback.collections.clear();
                self.auth.attempt += 1;
                self.auth.status = AuthStatus::SigningOut { previous_premium };
                self.backend.sign_out(self.auth.attempt);
            }
            Action::CheckForUpdates => {
                self.check_for_updates(true);
            }
            Action::ClearHistory => {
                self.history = crate::history::History::default();
                self.backend
                    .save_history(crate::history::HistoryChange::Cleared);
            }
            Action::SetUpdateChannel(channel) => {
                // The channel stays put while an update is on its way in
                // (Settings disables it), so a retry never offers the other
                // channel's release.
                if self.update_channel != channel && !self.update.installing() {
                    self.update_channel = channel;
                    self.volume_dirty = false;
                    self.backend.save_settings(self.current_settings());
                    // Trigger a fresh check on the newly selected channel.
                    self.update = crate::update::UpdateStatus::Idle;
                    self.check_for_updates(true);
                }
            }
            Action::InstallUpdate => {
                use crate::update::UpdateStatus;
                let release = match &self.update {
                    UpdateStatus::Available(release)
                    | UpdateStatus::InstallFailed { release, .. } => release.clone(),
                    _ => return,
                };
                if release.installable {
                    self.backend.download_update(release.version.clone());
                    self.update = UpdateStatus::Downloading {
                        release,
                        progress: None,
                    };
                }
            }
            Action::RestartToUpdate => {
                use crate::update::UpdateStatus;
                if let UpdateStatus::Ready { release, staged } = &self.update {
                    self.backend.apply_update(staged.clone());
                    self.update = UpdateStatus::Restarting(release.clone());
                }
            }
        }
    }

    /// Show the tab as loading at once, and ask the backend to fill it.
    fn fetch(&mut self, kind: Kind) {
        self.search.results.insert(kind, Results::Loading);
        let query = self.search.query.clone();
        self.backend.search(self.search.id, query, kind);
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Setup(update) => self.handle_setup(update),
            Event::UpdateChecked { request, result } => {
                if request != self.update_request || self.update.installing() {
                    return;
                }
                let manual = matches!(
                    self.update,
                    crate::update::UpdateStatus::Checking { manual: true }
                );
                self.update = match result {
                    Ok(crate::update::CheckOutcome::Available(release)) => {
                        crate::update::UpdateStatus::Available(release)
                    }
                    Ok(crate::update::CheckOutcome::UpToDate) => {
                        crate::update::UpdateStatus::UpToDate
                    }
                    Ok(crate::update::CheckOutcome::AheadOfStable(latest)) => {
                        crate::update::UpdateStatus::AheadOfStable(latest)
                    }
                    Err(why) if manual => crate::update::UpdateStatus::Failed(why),
                    Err(_) => crate::update::UpdateStatus::Idle,
                };
            }
            Event::UpdateProgress(progress) => {
                if let crate::update::UpdateStatus::Downloading {
                    progress: shown, ..
                } = &mut self.update
                {
                    *shown = Some(progress);
                }
            }
            Event::UpdateStaged(result) => {
                use crate::update::UpdateStatus;
                if let UpdateStatus::Downloading { release, .. } = &self.update {
                    let release = release.clone();
                    self.update = match result {
                        Ok(staged) => UpdateStatus::Ready { release, staged },
                        Err(why) => UpdateStatus::InstallFailed { release, why },
                    };
                }
            }
            Event::UpdateApplied(result) => {
                use crate::update::UpdateStatus;
                if let UpdateStatus::Restarting(release) = &self.update {
                    match result {
                        // The new app is starting and waits for this one.
                        Ok(()) => self.close_requested = true,
                        Err(why) => {
                            let release = release.clone();
                            self.update = UpdateStatus::InstallFailed { release, why };
                        }
                    }
                }
            }
            Event::Suggested { request, terms } => {
                let suggestions = &mut self.search.suggestions;
                if request == suggestions.request {
                    suggestions.incoming = Some(terms);
                }
            }
            Event::Searched {
                search,
                kind,
                result,
            } => {
                // An answer to an older search, or for a tab already filled,
                // is dropped rather than replacing what is shown.
                let waiting = self.search.results.get(&kind) == Some(&Results::Loading);
                if search == self.search.id && waiting {
                    let results = match result {
                        Ok(rows) => Results::Loaded(rows),
                        Err(why) => Results::Failed(why),
                    };
                    self.search.results.insert(kind, results);
                }
            }
            Event::RadioLoaded { request, result } => {
                let Radio::Loading {
                    request: waiting,
                    seed,
                } = self.playback.radio
                else {
                    return;
                };
                if request != waiting {
                    return;
                }
                // The user may have started something else meanwhile. An
                // Autoplay radio only follows its song while that song is
                // still the one at the end; a later song gets its own.
                let seed_index = self.playback.index_of_uid(seed);
                let autoplay_moved_on =
                    self.autoplay_request == Some(request) && seed_index != self.playback.index;
                if seed_index.is_none() || autoplay_moved_on {
                    self.playback.radio = Radio::None;
                    return;
                }
                match result {
                    Ok(tracks) => {
                        self.playback.radio = Radio::None;
                        // Radios start with the seed itself; nothing already
                        // queued is added twice.
                        let mut seen: std::collections::HashSet<String> = self
                            .playback
                            .queue
                            .iter()
                            .map(|item| item.track.id.clone())
                            .collect();
                        let was_last = self
                            .playback
                            .index
                            .is_some_and(|i| i + 1 == self.playback.queue.len());
                        const RADIO_ADD_LIMIT: usize = 25;
                        let mut added = 0;
                        for track in tracks {
                            if added >= RADIO_ADD_LIMIT {
                                break;
                            }
                            if !track.id.is_empty() && seen.insert(track.id.clone()) {
                                let item = self.playback.alloc_item(track);
                                self.playback.queue.push(item);
                                added += 1;
                            }
                        }
                        match self.playback.index {
                            // The seed already finished: carry on with the radio.
                            Some(i)
                                if was_last
                                    && self.auth.has_premium()
                                    && self.playback.status == PlayStatus::Stopped
                                    && self.playback.error.is_none()
                                    && self.playback.sleep != Some(SleepTimer::EndOfSong)
                                    && i + 1 < self.playback.queue.len() =>
                            {
                                self.start_queue_index(i + 1);
                            }
                            _ => self.sync_player_next(),
                        }
                    }
                    Err(why) => self.playback.radio = Radio::Failed(why),
                }
            }
            Event::LikeLoaded {
                video_id,
                request,
                result,
            } => self.likes.loaded(&video_id, request, result),
            Event::LikeSaved {
                video_id,
                request,
                result,
            } => {
                let saved = self.likes.saved(&video_id, request, result);
                if let Some((id, liked, request)) = saved.send {
                    self.backend
                        .save_like(self.auth.attempt, id, liked, request);
                }
                if let Some(liked) = saved.changed_to {
                    self.liked_music_changed(&video_id, liked);
                }
            }
            Event::PlaylistChoicesLoaded {
                video_id,
                request,
                result,
            } => {
                if let Some(save) = &mut self.save_to
                    && save.track.id == video_id
                {
                    save.loaded(request, result);
                }
            }
            Event::PlaylistEditSaved {
                video_id,
                playlist_id,
                request,
                result,
            } => {
                let landed = self.save_edits.saved(
                    &video_id,
                    &playlist_id,
                    request,
                    result,
                    self.auth.attempt,
                    self.auth.is_signed_in(),
                );
                if let Some((video_id, playlist_id, add, request)) = landed.send {
                    self.backend.save_to_playlist(
                        self.auth.attempt,
                        video_id,
                        playlist_id,
                        add,
                        request,
                    );
                }
                if let Some(added) = landed.changed_to {
                    let edit = if added {
                        PlaylistEdit::Added(landed.track.as_ref().map(|track| {
                            Box::new(crate::backend::TrackRow::from_play_track(track))
                        }))
                    } else {
                        PlaylistEdit::Removed
                    };
                    self.playlist_changed(&playlist_id, &video_id, edit);
                    // An open dialog keeps it after the two minutes, too.
                    if let Some(save) = &mut self.save_to
                        && save.track.id == video_id
                    {
                        save.confirm(&playlist_id, added);
                    }
                }
                if landed.failed {
                    // Whether an earlier save still holds is unknown now:
                    // what YouTube Music lists next is trusted.
                    if let Some(edits) = self.playlist_edits.get_mut(playlist_key(&playlist_id)) {
                        edits.remove(&video_id);
                    }
                    // It may have been saved before the answer was lost:
                    // the playlist is fetched again on its next visit.
                    let key = playlist_key(&playlist_id).to_string();
                    self.detail.forget(&key);
                    self.detail.forget(&format!("VL{key}"));
                }
                // A failure with the dialog closed opens it again, so the
                // user sees the song was not saved.
                if landed.failed
                    && let Some(track) = landed.track
                    && self.auth.is_signed_in()
                {
                    match &self.save_to {
                        None => self.open_save_to(track, None),
                        Some(save) if save.track.id == track.id => {}
                        // Another song's dialog: this one's opens after it.
                        Some(_) => {
                            if !self.failed_save.iter().any(|t| t.id == track.id) {
                                self.failed_save.push(track);
                            }
                        }
                    }
                }
            }
            Event::LoudnessLoaded { video_id, result } => {
                self.loudness_asking.remove(&video_id);
                match result {
                    Ok(db) => {
                        self.loudness_failed.remove(&video_id);
                        self.player.learn_loudness(&video_id, db);
                    }
                    Err(_) => {
                        if self.loudness_failed.len() >= 1024 {
                            self.loudness_failed.clear();
                        }
                        self.loudness_failed.insert(video_id, Instant::now());
                    }
                }
            }
            Event::LyricsLoaded { request, result } => {
                if request == self.lyrics.request {
                    self.lyrics.state = match result {
                        Ok(lyrics) => LyricsLoad::Loaded(lyrics),
                        Err(why) => LyricsLoad::Failed(why),
                    };
                }
            }
            Event::ForYouLoaded {
                attempt,
                request,
                result,
            } => {
                if attempt == self.auth.attempt && request == self.home.for_you_request {
                    // A shelf whose call failed keeps what it showed.
                    if let Ok(update) = result {
                        let for_you = self.home.for_you.get_or_insert_default();
                        if let Some(mixes) = update.mixes {
                            for_you.mixes = mixes;
                        }
                        if let Some(recent) = update.recent {
                            for_you.recent = recent;
                        }
                    }
                }
            }
            Event::HomeLoaded { request, result } => {
                if request == self.home.request && matches!(self.home.state, HomeLoad::Loading) {
                    self.home.state = match result {
                        Ok(feed) => HomeLoad::Loaded(feed),
                        Err(why) => HomeLoad::Failed(why),
                    };
                }
            }
            Event::DetailLoaded {
                request,
                kind,
                id,
                result,
            } => {
                let matches_page = self.page.detail_key() == Some((kind, id.as_str()));
                if request == self.detail.request && matches_page {
                    self.detail.current = Some(match result {
                        Ok(mut detail) => {
                            // A page patched with saved edits is not cached:
                            // it would outlive them.
                            let patched = self.patch_saved_edits(&mut detail);
                            self.detail.retry_after_sign_out = false;
                            if detail.kind() == kind && !patched {
                                // Cache under the requested ID and Library
                                // origin so redirected artists hit the cache
                                // and public/Library playlists never cross-contaminate.
                                self.detail.insert_cache(
                                    kind,
                                    id,
                                    self.page.is_library_playlist(),
                                    detail.clone(),
                                    std::collections::HashSet::new(),
                                );
                            }
                            DetailLoad::Loaded(detail)
                        }
                        Err(why) => {
                            if matches!(self.auth.status, AuthStatus::SigningOut { .. })
                                && self.page.is_library_playlist()
                            {
                                self.detail.retry_after_sign_out = true;
                            }
                            DetailLoad::Failed(why)
                        }
                    });
                }
            }
            Event::CollectionPageLoaded { request, result } => {
                self.collection_page_loaded(request, result);
            }
            Event::CollectionLoaded { request, result } => {
                self.collection_loaded(request, result);
            }
            Event::PlaylistMoreLoaded {
                request,
                id,
                result,
            } => {
                let matches_page =
                    self.page.detail_key() == Some((DetailKind::Playlist, id.as_str()));
                if request == self.detail.more_request && matches_page {
                    self.detail.loading_more = false;
                    let requested_token = self.detail.pending_tv_continuation.take();
                    match result {
                        Ok(page) => {
                            self.detail.retry_more_after_sign_out = false;
                            let repeated_token = match (&requested_token, &page.next_page) {
                                (
                                    Some(req),
                                    Some(crate::backend::PlaylistContinuation::TvBrowse { token }),
                                ) => {
                                    token == req
                                        || self.detail.seen_tv_continuations.contains(token)
                                }
                                (
                                    None,
                                    Some(crate::backend::PlaylistContinuation::TvBrowse { token }),
                                ) => self.detail.seen_tv_continuations.contains(token),
                                _ => false,
                            };
                            if repeated_token {
                                self.detail.more_error = Some(
                                    "Could not load more songs right now. Try again.".to_string(),
                                );
                            } else {
                                if let Some(req) = requested_token {
                                    self.detail.seen_tv_continuations.insert(req);
                                }
                                if let Some(DetailLoad::Loaded(Detail::Playlist(playlist))) =
                                    &mut self.detail.current
                                {
                                    let edits =
                                        self.playlist_edits.get_mut(playlist_key(&playlist.id));
                                    let tracks =
                                        new_on_page(edits.as_deref(), playlist, page.tracks);
                                    playlist.tracks.extend(tracks);
                                    playlist.next_page = page.next_page;
                                    let mut patched = false;
                                    if let Some(edits) = edits {
                                        edits.retain(|_, (at, _)| {
                                            at.elapsed() < PLAYLIST_EDIT_LIFETIME
                                        });
                                        patched = !edits.is_empty();
                                        apply_playlist_edits(edits, playlist);
                                    }
                                    if patched {
                                        self.detail.forget(&id);
                                    } else {
                                        let updated = Detail::Playlist(playlist.clone());
                                        let seen = self.detail.seen_tv_continuations.clone();
                                        self.detail.insert_cache(
                                            DetailKind::Playlist,
                                            id,
                                            self.page.is_library_playlist(),
                                            updated,
                                            seen,
                                        );
                                    }
                                }
                            }
                        }
                        Err(why) => {
                            if matches!(self.auth.status, AuthStatus::SigningOut { .. })
                                && self.page.is_library_playlist()
                            {
                                self.detail.retry_more_after_sign_out = true;
                            }
                            self.detail.more_error = Some(why);
                        }
                    }
                }
            }
            Event::AuthChecked { attempt, result } => {
                if attempt == self.auth.attempt && self.auth.status == AuthStatus::Checking {
                    match result {
                        Ok(true) => {
                            self.auth.status = AuthStatus::SignedIn {
                                premium: PremiumStatus::Checking,
                                sign_out_error: None,
                            };
                            self.check_premium();
                            self.load_library();
                        }
                        Ok(false) => self.auth.status = AuthStatus::SignedOut,
                        Err(why) => self.auth.status = AuthStatus::CheckFailed(why),
                    }
                }
            }
            Event::SignInCode { attempt, result } => {
                if attempt == self.auth.attempt && self.auth.status == AuthStatus::RequestingCode {
                    self.auth.status = match result {
                        Ok(code) => AuthStatus::WaitingForCode {
                            code,
                            copied: false,
                        },
                        Err(why) => AuthStatus::Failed(why),
                    };
                }
            }
            Event::SignInApproved { attempt } => {
                if attempt == self.auth.attempt
                    && matches!(self.auth.status, AuthStatus::WaitingForCode { .. })
                {
                    self.auth.status = AuthStatus::Saving;
                    self.backend.persist_sign_in(attempt);
                }
            }
            Event::SignInFinished { attempt, result } => {
                if attempt == self.auth.attempt
                    && matches!(
                        self.auth.status,
                        AuthStatus::WaitingForCode { .. } | AuthStatus::Saving
                    )
                {
                    match result {
                        Ok(()) => {
                            self.auth.status = AuthStatus::SignedIn {
                                premium: PremiumStatus::Checking,
                                sign_out_error: None,
                            };
                            self.check_premium();
                            self.load_library();
                        }
                        Err(why) => self.auth.status = AuthStatus::Failed(why),
                    }
                }
            }
            Event::SignedOut { attempt, outcome } => {
                if attempt == self.auth.attempt
                    && let AuthStatus::SigningOut { previous_premium } = &self.auth.status
                {
                    let previous_premium = previous_premium.clone();
                    match outcome {
                        SignOutOutcome::Complete => {
                            self.auth.status = AuthStatus::SignedOut;
                            self.clear_signed_in_session_data();
                        }
                        SignOutOutcome::StillSignedIn(why) => {
                            let needs_check = matches!(previous_premium, PremiumStatus::Checking);
                            let needs_library = matches!(
                                self.library.state,
                                LibraryLoad::Idle | LibraryLoad::Loading
                            );
                            let retry_library_more = if needs_library {
                                None
                            } else {
                                self.library.loading_more.take()
                            };
                            let is_lib = self.page.is_library_playlist();
                            let needs_detail = is_lib
                                && (matches!(self.detail.current, Some(DetailLoad::Loading))
                                    || self.detail.retry_after_sign_out);
                            let needs_more = is_lib
                                && !needs_detail
                                && (self.detail.loading_more
                                    || self.detail.retry_more_after_sign_out);
                            self.detail.retry_after_sign_out = false;
                            self.detail.retry_more_after_sign_out = false;
                            self.auth.status = AuthStatus::SignedIn {
                                premium: previous_premium,
                                sign_out_error: Some(why),
                            };
                            if needs_check {
                                self.check_premium();
                            }
                            if needs_library {
                                self.load_library();
                            } else if let Some(tab) = retry_library_more {
                                self.apply(Action::LoadMoreLibrary(tab));
                            }
                            if needs_detail {
                                self.sync_detail(true);
                            } else if needs_more {
                                self.detail.loading_more = false;
                                self.apply(Action::LoadMorePlaylist);
                            }
                        }
                        SignOutOutcome::RevokedLocallyLeft(why) => {
                            self.auth.status = AuthStatus::Failed(why);
                            self.clear_signed_in_session_data();
                        }
                    }
                }
            }
            Event::PremiumChecked {
                attempt,
                request,
                result,
            } => {
                if attempt == self.auth.attempt
                    && request == self.auth.premium_request
                    && let AuthStatus::SignedIn { premium, .. } = &mut self.auth.status
                    && *premium == PremiumStatus::Checking
                {
                    *premium = match result {
                        Ok(true) => PremiumStatus::Premium,
                        Ok(false) => PremiumStatus::Free,
                        Err(why) => PremiumStatus::Failed(why),
                    };
                }
            }
            Event::LibraryLoaded {
                attempt,
                request,
                result,
            } => {
                if attempt == self.auth.attempt
                    && request == self.library.request
                    && self.auth.is_signed_in()
                    && matches!(self.library.state, LibraryLoad::Loading)
                {
                    self.library.artists_loading = result.is_ok();
                    self.library.state = match result {
                        Ok(data) => LibraryLoad::Loaded(Box::new(data)),
                        Err(why) => LibraryLoad::Failed(why),
                    };
                }
            }
            Event::LibraryArtistsLoaded {
                attempt,
                request,
                result,
            } => {
                if attempt == self.auth.attempt
                    && request == self.library.request
                    && self.auth.is_signed_in()
                    && self.library.artists_loading
                    && let LibraryLoad::Loaded(data) = &mut self.library.state
                {
                    self.library.artists_loading = false;
                    data.artists = result;
                }
            }
            Event::LibraryMoreLoaded {
                attempt,
                request,
                kind,
                result,
            } => {
                let tab = LibraryTab::from_kind(kind);
                if attempt == self.auth.attempt
                    && request == self.library.more_request
                    && self.auth.is_signed_in()
                    && self.library.loading_more == Some(tab)
                {
                    self.library.loading_more = None;
                    match result {
                        Ok(batch) => {
                            self.library.set_more_error(tab, None);
                            if let LibraryLoad::Loaded(data) = &mut self.library.state {
                                let target = match tab {
                                    LibraryTab::Playlists => data.playlists.as_mut().ok(),
                                    LibraryTab::Albums => data.albums.as_mut().ok(),
                                    LibraryTab::Artists => data.artists.as_mut().ok(),
                                };
                                if let Some(section) = target {
                                    let mut existing: std::collections::HashSet<String> =
                                        section.rows.iter().map(|r| r.id.clone()).collect();
                                    for row in batch.rows {
                                        if existing.insert(row.id.clone()) {
                                            section.rows.push(row);
                                        }
                                    }
                                    section.next_token = batch.next_token;
                                    section.seen_tokens.extend(batch.seen_tokens);
                                }
                            }
                        }
                        Err(why) => {
                            self.library.set_more_error(tab, Some(why));
                        }
                    }
                }
            }
            Event::ArtworkLoaded {
                generation,
                key,
                image,
            } => self.artwork.receive(generation, key, image),
        }
    }

    /// Snapshot of the currently displayed view and content generation, so
    /// staged artwork confirmed visible during draw is uploaded only when the
    /// same content stays on screen after this frame's actions run.
    #[allow(clippy::type_complexity)]
    fn visible_content_key(
        &self,
    ) -> (
        Page,
        u64,
        u64,
        u64,
        LibraryTab,
        u64,
        Kind,
        u64,
        u64,
        bool,
        bool,
    ) {
        (
            self.page.clone(),
            self.home.request,
            // Home's signed-in shelves change with the sign-in.
            self.auth.attempt,
            self.library.request,
            self.library.tab,
            self.search.id,
            self.search.kind,
            self.detail.request,
            self.playback.generation,
            // Entering the Mini player hides the views.
            self.mini,
            // The Queue panel's rows have covers too.
            self.queue_open,
        )
    }

    /// What decides whether the sidebar's covers stay on screen: it shows
    /// outside the Mini player, and its playlists change with the sign-in and
    /// each Library load.
    fn sidebar_content_key(&self) -> (bool, u64, u64) {
        (self.mini, self.auth.attempt, self.library.request)
    }

    fn apply_actions(&mut self) {
        for action in std::mem::take(&mut self.actions) {
            self.apply(action);
        }
    }
    fn draw_frame(&mut self, ui: &mut egui::Ui) {
        // Match system follows the appearance egui resolved for this frame.
        if self.theme == ThemeMode::System {
            self.palette = self
                .theme
                .palette_for(ui.ctx().theme())
                .with_accent(self.accent);
        }
        for command in self.media.poll() {
            self.media_command(ui.ctx(), command);
        }
        self.zoom_keys(ui.ctx());
        if let Some(next) = self.sync_sleep(Instant::now()) {
            ui.ctx().request_repaint_after(next);
        }
        // Replay any focused Search text captured after a click on the previous
        // frame. When the previous frame also carried leaving actions after
        // that text (e.g. `[click, Cmd+2, text, Cmd+1]`), flush the carried
        // Search text and carried leave before evaluating this frame's own
        // keyboard/shortcut events. Otherwise, simply prepend the carried
        // Search text so typing continues seamlessly in the same frame.
        let carried_post_search = std::mem::take(&mut self.pending_post_search_actions);
        let carried_input = std::mem::take(&mut self.pending_input);
        let (before_click_events, after_click_events, mirrored_tail_len) =
            if !carried_post_search.is_empty() {
                let frame_events = ui
                    .ctx()
                    .input_mut(|input| std::mem::take(&mut input.events));
                let (draw_events, before_click, after_click) =
                    ui::keys::split_carried_frame(frame_events, self.primary_was_down);
                ui.ctx().input_mut(|input| {
                    input.events = if self.page == Page::Search {
                        carried_input
                    } else {
                        Vec::new()
                    };
                    input.events.extend(draw_events);
                });
                (before_click, after_click, 0)
            } else {
                if !carried_input.is_empty() && self.page == Page::Search {
                    ui.ctx().input_mut(|input| {
                        input.events.splice(0..0, carried_input);
                    });
                }
                let split = ui::keys::split_after_last_click(
                    ui.ctx(),
                    self.search_is_focused(ui.ctx()),
                    self.primary_was_down,
                );
                (Vec::new(), split.events, split.mirrored_len)
            };

        // Consume and apply global shortcuts from before any click so shortcut
        // navigation renders immediately on this frame and search shortcuts
        // never drop text typed in the same frame.
        let pending_search_focus = self.page == Page::Search
            && matches!(
                self.search.focus,
                FocusChange::Focus | FocusChange::FocusThenBlur
            );
        let key_actions = ui::keys::handle(
            ui.ctx(),
            &self.page,
            &self.back,
            &self.forward,
            pending_search_focus,
            mirrored_tail_len,
        );
        // Shortcuts wait while the dialog is open: it has the keyboard.
        let dialog_open = self.save_to.is_some() && !self.mini;
        let mut key_actions = key_actions;
        if dialog_open {
            key_actions.pre.clear();
            key_actions.post.clear();
        }
        self.actions.extend(key_actions.pre);
        self.apply_actions();
        // Once the dialog's layer is gone too: egui hands focus behind a
        // modal back to it for a frame after it closes.
        if let Some(id) = self.focus_after_dialog {
            if ui.ctx().memory(|m| m.top_modal_layer()).is_none() {
                ui.ctx().memory_mut(|m| m.request_focus(id));
                self.focus_after_dialog = None;
            } else {
                ui.ctx().request_repaint();
            }
        }
        // Reset per-pass keyboard activation tracking before drawing widgets.
        let _ = ui::keys::take_key_activation(ui.ctx());
        // Defer SignInApproved until after this frame's clicks are applied so a
        // click on the visible Cancel button always beats an approval that
        // arrived before the click was processed.
        let mut pending_approval = None;
        // Radios wait too, so a click on Clear up next or Stop beats a radio
        // that would start its first song. Picked albums wait for a click on
        // a queued song, which they would replace, and for a song's end, which
        // would clear why one failed.
        // So do a song's like status and saves, so a click on the heart the
        // user saw is not read against an answer that landed in the same
        // frame.
        let mut pending_radio = Vec::new();
        let mut pending_collections = Vec::new();
        while let Some(event) = self.backend.poll() {
            match event {
                Event::SignInApproved { attempt } => pending_approval = Some(attempt),
                later @ (Event::RadioLoaded { .. }
                | Event::LikeLoaded { .. }
                | Event::LikeSaved { .. }
                | Event::PlaylistChoicesLoaded { .. }
                | Event::PlaylistEditSaved { .. }) => pending_radio.push(later),
                later @ (Event::CollectionLoaded { .. } | Event::CollectionPageLoaded { .. }) => {
                    pending_collections.push(later);
                }
                other => self.handle(other),
            }
        }
        // Defer TrackEnded until after this frame's clicks are applied so
        // clicking "Clear up next" or "Remove" on the visible queue beats an
        // auto-advance that arrived right before the click was processed.
        let mut pending_track_ended = Vec::new();
        while let Some(event) = self.player.poll() {
            match event {
                ev @ PlayerEvent::TrackEnded { .. } => pending_track_ended.push(ev),
                other => self.handle_player_event(other),
            }
        }
        // Before drawing, so the panel never shows one song's lyrics under
        // the next song's title.
        self.sync_lyrics();
        self.sync_save_to();
        self.sync_refusal();
        self.sync_for_you();
        ui::set_can_save_to_playlists(ui.ctx(), self.auth.is_signed_in());
        if self.mini {
            ui::mini::show(
                ui,
                &self.playback,
                self.auth.has_premium(),
                &self.artwork,
                &self.palette,
                &mut self.actions,
            );
        } else {
            let art_tint = self
                .color_from_art
                .then(|| self.playback.current()?.artwork.as_deref())
                .flatten()
                .and_then(|url| self.artwork.color(url))
                .map(|color| ArtTint::new(color, &self.palette));
            let bar_frame = egui::Frame::side_top_panel(ui.style())
                .fill(art_tint.map_or(self.palette.surface, |tint| tint.bar))
                .inner_margin(egui::Margin::symmetric(14, 10));
            egui::Panel::bottom("player_bar")
                .exact_size(76.0)
                .frame(bar_frame)
                .show(ui, |ui| {
                    ui::player_bar::show(
                        ui,
                        &self.playback,
                        self.auth.has_premium(),
                        ui::player_bar::Open {
                            queue: self.queue_open,
                            lyrics: self.lyrics.open,
                        },
                        Self::heart(&self.playback, &self.auth, &self.likes),
                        &self.artwork,
                        &self.palette,
                        &mut self.actions,
                    )
                });
            // With a right panel open the sidebar gives up width first, so the
            // page keeps its minimum even in the narrowest window.
            let right_panel_min = if self.lyrics.open {
                Some(ui::lyrics::PANEL_MIN_WIDTH)
            } else if self.queue_open {
                Some(ui::queue::PANEL_MIN_WIDTH)
            } else {
                None
            };
            let sidebar_max = match right_panel_min {
                Some(panel_min) => (ui.available_width() - ui::lyrics::PAGE_MIN_WIDTH - panel_min)
                    .clamp(160.0, 360.0),
                None => 360.0,
            };
            let sidebar_start = self.actions.len();
            egui::Panel::left("sidebar")
                .resizable(true)
                .default_size(220.0)
                .min_size(160.0)
                .max_size(sidebar_max)
                .show(ui, |ui| {
                    ui::sidebar::show(
                        ui,
                        &self.page,
                        &self.auth,
                        &self.library,
                        self.playback.playing_from(),
                        &self.artwork,
                        &self.palette,
                        &self.update,
                        &mut self.actions,
                    )
                });
            // The sidebar stays when the page changes, so its covers are
            // confirmed against the sidebar alone.
            let sidebar_actions = self.actions.split_off(sidebar_start);
            for action in sidebar_actions {
                match action {
                    Action::UploadArtwork(key) => self.sidebar_uploads.push(key),
                    other => self.actions.push(other),
                }
            }
            if self.lyrics.open {
                ui::lyrics::panel(
                    ui,
                    &self.lyrics,
                    self.playback.current(),
                    self.playback.position,
                    &self.palette,
                    &mut self.actions,
                );
            } else if self.queue_open {
                ui::queue::panel(
                    ui,
                    &self.playback,
                    self.autoplay,
                    self.radio_mode,
                    &self.artwork,
                    &self.palette,
                    &mut self.actions,
                );
            }
            let main = egui::Frame::central_panel(ui.style()).fill(self.palette.window);
            egui::CentralPanel::default().frame(main).show(ui, |ui| {
                if let Some(tint) = art_tint {
                    crate::art_color::paint_page_gradient(ui, tint.page_top, self.palette.window);
                }
                ui.horizontal(|ui| {
                    use ui::icons::{Icon, icon_button};
                    let (rest, hover) = (self.palette.secondary, self.palette.text);
                    let back = ui.add_enabled_ui(!self.back.is_empty(), |ui| {
                        icon_button(ui, Icon::Back, 20.0, rest, hover, "Back").on_hover_text("Back")
                    });
                    if ui::clicked(&back.inner) {
                        self.actions.push(Action::GoBack);
                    }
                    let forward = ui.add_enabled_ui(!self.forward.is_empty(), |ui| {
                        icon_button(ui, Icon::Forward, 20.0, rest, hover, "Forward")
                            .on_hover_text("Forward")
                    });
                    if ui::clicked(&forward.inner) {
                        self.actions.push(Action::GoForward);
                    }
                });
                ui.add_space(6.0);
                let playing_id = self
                    .playback
                    .is_active()
                    .then(|| self.playback.current_id())
                    .flatten();
                match &self.page {
                    Page::Search => ui::search::show(
                        ui,
                        &mut self.search,
                        &self.artwork,
                        playing_id,
                        &self.palette,
                        &mut self.actions,
                    ),
                    Page::Library => match &self.auth.status {
                        AuthStatus::SignedIn {
                            premium,
                            sign_out_error,
                        } => ui::library::show_signed_in(
                            ui,
                            premium,
                            sign_out_error.as_deref(),
                            &self.library,
                            &self.artwork,
                            &self.palette,
                            &mut self.actions,
                        ),
                        _ => ui::auth::show(ui, &self.auth, &self.palette, &mut self.actions),
                    },
                    Page::Detail {
                        kind,
                        id,
                        title,
                        from_library,
                    } => ui::detail::show(
                        ui,
                        DetailTarget {
                            kind: *kind,
                            id,
                            fallback_title: title,
                            playing_id,
                            from_library: *from_library,
                        },
                        &self.detail,
                        &self.artwork,
                        &self.palette,
                        &mut self.actions,
                    ),
                    Page::History => ui::detail::show_history(
                        ui,
                        &self.history.tracks,
                        playing_id,
                        &self.artwork,
                        &self.palette,
                        &mut self.actions,
                    ),
                    Page::Home => ui::home::show(
                        ui,
                        &self.home,
                        &self.artwork,
                        &self.palette,
                        &mut self.actions,
                    ),
                    Page::Settings => ui::settings::show(
                        ui,
                        ui::settings::SettingsView {
                            theme: self.theme,
                            accent: self.accent,
                            autoplay: self.autoplay,
                            color_from_art: self.color_from_art,
                            normalize_volume: self.normalize_volume,
                            equalizer: self.equalizer,
                            output: self.output.as_ref(),
                            outputs: self.outputs.as_deref(),
                            shuffle: self.playback.shuffle,
                            radio_mode: self.radio_mode,
                            update_channel: self.update_channel,
                            zoom: self.zoom,
                            update: &self.update,
                            auth: &self.auth,
                            palette: &self.palette,
                        },
                        &mut self.actions,
                    ),
                }
            });
            // Not over the mini player, which has no room for it; it shows
            // again with the full window.
            if let Some(save) = &mut self.save_to {
                let edits = &self.playlist_edits;
                let video_id = save.track.id.clone();
                ui::save_to::show(
                    ui.ctx(),
                    save,
                    &self.save_edits,
                    &|playlist_id, listed| known_in_playlist(edits, &video_id, playlist_id, listed),
                    &self.palette,
                    &mut self.actions,
                );
            }
        }
        let widget_handled_key = ui::keys::take_key_activation(ui.ctx());
        if self.page != Page::Search {
            self.search.focus = FocusChange::Keep;
        }
        let content_drawn = self.visible_content_key();
        let sidebar_drawn = self.sidebar_content_key();
        let sidebar_uploads = std::mem::take(&mut self.sidebar_uploads);
        let mut upload_keys = Vec::new();
        let mut visible_artwork = HashSet::new();
        let mut draw_actions = Vec::new();
        for action in std::mem::take(&mut self.actions) {
            match action {
                Action::UploadArtwork(key) => upload_keys.push(key),
                Action::KeepArtwork(key) => {
                    visible_artwork.insert(key);
                }
                other => draw_actions.push(other),
            }
        }
        // Apply any deferred leaving actions from before a click (or carried
        // from a previous frame's post-click Search text) before this frame's
        // view clicks, so later clicks always win.
        let mut had_actions = !carried_post_search.is_empty()
            || !key_actions.post.is_empty()
            || draw_actions
                .iter()
                .any(|action| !matches!(action, Action::LoadArtwork(_)));
        for action in carried_post_search {
            if !(self.save_to.is_some() && !self.mini) {
                self.apply(action);
            }
        }
        if !before_click_events.is_empty() {
            let before_click = ui::keys::handle_after_click(
                before_click_events,
                0,
                false,
                &self.page,
                &self.back,
                &self.forward,
                ui::keys::KeyFocus {
                    editing_text: self.search_is_focused(ui.ctx()),
                    widget_focused: ui.ctx().memory(|m| m.focused().is_some()),
                },
            );
            if !before_click.actions.is_empty()
                || !before_click.pending_search_input.is_empty()
                || !before_click.deferred_after_search.is_empty()
            {
                had_actions = true;
            }
            for action in before_click.actions {
                if !dialog_open {
                    self.apply(action);
                }
            }
            self.pending_input.extend(before_click.pending_search_input);
            self.pending_post_search_actions
                .extend(before_click.deferred_after_search);
        }
        for action in key_actions.post {
            self.apply(action);
        }
        for action in draw_actions {
            self.apply(action);
        }

        // Now evaluate events that arrived after a click in this frame against
        // the real post-click page, history, and focus state.
        if !after_click_events.is_empty() {
            let after_click = ui::keys::handle_after_click(
                after_click_events,
                mirrored_tail_len,
                widget_handled_key,
                &self.page,
                &self.back,
                &self.forward,
                ui::keys::KeyFocus {
                    editing_text: self.search_is_focused(ui.ctx()),
                    widget_focused: ui.ctx().memory(|m| m.focused().is_some()),
                },
            );
            if !after_click.actions.is_empty()
                || !after_click.pending_search_input.is_empty()
                || !after_click.deferred_after_search.is_empty()
            {
                had_actions = true;
            }
            for action in after_click.actions {
                // A click this frame may have opened it.
                if !(self.save_to.is_some() && !self.mini) {
                    self.apply(action);
                }
            }
            self.pending_input.extend(after_click.pending_search_input);
            self.pending_post_search_actions
                .extend(after_click.deferred_after_search);
        }
        // Only upload staged covers that were confirmed visible on the content
        // staying on screen; discard unseen or replaced-view responses.
        if self.visible_content_key() == content_drawn {
            for key in upload_keys {
                if self.artwork.upload_staged(ui.ctx(), &key, &visible_artwork) {
                    visible_artwork.insert(key);
                    had_actions = true;
                }
            }
        } else {
            self.artwork.clear_overflow();
        }
        if self.sidebar_content_key() == sidebar_drawn {
            for key in sidebar_uploads {
                if self.artwork.upload_staged(ui.ctx(), &key, &visible_artwork) {
                    visible_artwork.insert(key);
                    had_actions = true;
                }
            }
        }
        if self.visible_content_key() == content_drawn
            && self.sidebar_content_key() == sidebar_drawn
            && self.artwork.needs_trim()
            && self.artwork.trim(&visible_artwork)
        {
            had_actions = true;
        }
        self.artwork.discard_staged();

        // Focus a page change left on a text field goes. Search and a
        // playlist's find box are the fields a page can hold.
        let find_box = match self.page.detail_key() {
            Some((DetailKind::Playlist, id)) => Some(ui::detail::find_id(id)),
            _ => None,
        };
        if self.page != Page::Search && ui.ctx().text_edit_focused() {
            ui.ctx().memory_mut(|memory| {
                if let Some(id) = memory.focused().filter(|&id| Some(id) != find_box) {
                    memory.surrender_focus(id);
                }
            });
        }
        if std::mem::take(&mut self.close_requested) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if std::mem::take(&mut self.window_mode_dirty) {
            self.apply_window_mode(ui.ctx());
        }
        self.finish_mini_resize(ui.ctx());
        if std::mem::take(&mut self.theme_dirty) {
            theme::apply_mode(ui.ctx(), self.theme, self.accent);
        }
        self.sync_zoom(ui.ctx());
        if had_actions {
            ui.ctx().request_repaint();
        }
        if let Some(attempt) = pending_approval {
            self.handle(Event::SignInApproved { attempt });
            ui.ctx().request_repaint();
        }
        for event in pending_radio {
            self.handle(event);
            ui.ctx().request_repaint();
        }
        for event in pending_track_ended {
            self.handle_player_event(event);
            ui.ctx().request_repaint();
        }
        for event in pending_collections {
            self.handle(event);
            ui.ctx().request_repaint();
        }
        self.primary_was_down = ui.ctx().input(|input| input.pointer.primary_down());
        self.sync_lyrics();
        // First, so the restored song's loudness is asked for with it.
        self.sync_restored_song();
        self.sync_loudness();
        self.sync_like();
        self.sync_session();
        self.publish_now_playing();
    }

    /// Resizes the window for the mini player or back, and keeps the mini
    /// player above other windows.
    fn apply_window_mode(&mut self, ctx: &egui::Context) {
        use egui::ViewportCommand as Cmd;
        if self.mini == self.window_mini {
            return;
        }
        self.window_mini = self.mini;
        // A focused toggle button gives its focus to the one replacing it.
        ui::mini::pass_toggle_focus(ctx, !self.mini);
        if self.mini {
            let measured_zoom = self.measured_zoom;
            let zoom_now = ctx.zoom_factor();
            let (size, maximized, fullscreen) = ctx.input(|i| {
                let v = i.viewport();
                (
                    // Kept as at 100% zoom, so a zoom changed in the mini
                    // player restores the same window on screen. Wayland
                    // gives no inner rect; the drawing area has the same size.
                    Some(
                        v.inner_rect
                            .map_or(i.viewport_rect().size() * zoom_now, |r| {
                                r.size() * measured_zoom
                            }),
                    ),
                    v.maximized.unwrap_or(false),
                    v.fullscreen.unwrap_or(false),
                )
            });
            self.full_size = size;
            self.full_maximized = maximized;
            self.full_fullscreen = fullscreen;
            // A maximized or fullscreen window ignores a new size.
            if fullscreen {
                ctx.send_viewport_cmd(Cmd::Fullscreen(false));
            }
            if maximized {
                ctx.send_viewport_cmd(Cmd::Maximized(false));
            }
            ctx.send_viewport_cmd(Cmd::WindowLevel(egui::WindowLevel::AlwaysOnTop));
            self.mini_resize_pending = Some(Instant::now());
        } else {
            self.mini_resize_pending = None;
            ctx.send_viewport_cmd(Cmd::WindowLevel(egui::WindowLevel::Normal));
            let size = self
                .full_size
                .take()
                .map(|s| s / ctx.zoom_factor())
                .unwrap_or(egui::vec2(FULL_SIZE[0], FULL_SIZE[1]))
                .max(egui::vec2(FULL_MIN_SIZE[0], FULL_MIN_SIZE[1]));
            ctx.send_viewport_cmd(Cmd::InnerSize(size));
            ctx.send_viewport_cmd(Cmd::MinInnerSize(egui::vec2(
                FULL_MIN_SIZE[0],
                FULL_MIN_SIZE[1],
            )));
            if std::mem::take(&mut self.full_maximized) {
                ctx.send_viewport_cmd(Cmd::Maximized(true));
            }
            if std::mem::take(&mut self.full_fullscreen) {
                ctx.send_viewport_cmd(Cmd::Fullscreen(true));
            }
        }
    }

    /// Steps the zoom on Cmd+Plus (or Cmd+=), Cmd+Minus and Cmd+0. egui's
    /// own handler is turned off: it runs after the frame, so it would draw
    /// one frame past the limits and could step from 100% before the saved
    /// zoom is applied. Here each press starts from the saved zoom and is
    /// clamped before any frame draws at it.
    fn zoom_keys(&mut self, ctx: &egui::Context) {
        use egui::gui_zoom::kb_shortcuts as keys;
        if ctx.options(|o| o.zoom_with_keyboard) {
            ctx.options_mut(|o| o.zoom_with_keyboard = false);
        }
        // Each press in order, clamped as it goes, so two presses in one
        // frame count twice and Plus then Minus at 200% ends at 190%.
        let steps = [
            (keys::ZOOM_RESET, None),
            (keys::ZOOM_IN, Some(0.1)),
            (keys::ZOOM_IN_SECONDARY, Some(0.1)),
            (keys::ZOOM_OUT, Some(-0.1)),
        ];
        let mut zoom = self.zoom;
        ctx.input_mut(|i| {
            i.events.retain(|event| {
                let egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = event
                else {
                    return true;
                };
                let Some((_, step)) = steps.iter().find(|(shortcut, _)| {
                    *key == shortcut.logical_key && modifiers.matches_logically(shortcut.modifiers)
                }) else {
                    return true;
                };
                zoom = match step {
                    Some(step) => crate::settings::clamp_zoom(zoom + step),
                    None => 1.0,
                };
                false
            });
        });
        if zoom != self.zoom {
            self.apply(Action::SetZoom(zoom));
        }
    }

    /// Hands egui a zoom chosen in Settings, with the keyboard, or loaded at
    /// start. Nothing to do on most frames, so idle CPU is unchanged.
    /// The mini player's window is sized in points, so it is resized again
    /// on the next frame, once egui draws at the new zoom.
    fn sync_zoom(&mut self, ctx: &egui::Context) {
        if let Some(zoom) = self.zoom_pending.take() {
            ctx.set_zoom_factor(zoom);
            if self.window_mini {
                self.mini_resize_pending = Some(Instant::now());
            }
        }
        self.measured_zoom = ctx.zoom_factor();
    }

    /// Gives the window the mini player's size once it is neither maximized
    /// nor fullscreen. It is asked again every frame until then, since some
    /// window systems refuse a size while leaving those states.
    fn finish_mini_resize(&mut self, ctx: &egui::Context) {
        use egui::ViewportCommand as Cmd;
        let Some(asked) = self.mini_resize_pending else {
            return;
        };
        let settled = ctx.input(|i| {
            let v = i.viewport();
            !v.maximized.unwrap_or(false) && !v.fullscreen.unwrap_or(false)
        });
        ctx.send_viewport_cmd(Cmd::MinInnerSize(ui::mini::MIN_SIZE));
        ctx.send_viewport_cmd(Cmd::InnerSize(ui::mini::SIZE));
        if settled || asked.elapsed() > Duration::from_secs(2) {
            self.mini_resize_pending = None;
        } else {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    /// Asks for the playing song's lyrics when the panel is open and the
    /// song changed; the panel shows it loading at once.
    /// The player bar's heart for the playing song, when signed in.
    fn heart<'a>(
        playback: &'a PlaybackState,
        auth: &Auth,
        likes: &'a ui::likes::Likes,
    ) -> Option<ui::player_bar::Heart<'a>> {
        let id = playback.current_id()?;
        (auth.is_signed_in() && likes.attempt == auth.attempt).then(|| ui::player_bar::Heart {
            video_id: id,
            liked: likes.liked(id),
            error: likes.error_for(id),
        })
    }

    /// Keeps Liked Music true to a saved like: an open page gains or loses
    /// the song at once, a cached copy is fetched again on its next visit,
    /// and pages still on their way get the change too. (YouTube Music
    /// itself lists it only seconds later.)
    fn liked_music_changed(&mut self, video_id: &str, liked: bool) {
        let edit = if liked {
            let row = self.like_rows.remove(video_id).or_else(|| {
                self.playback
                    .queue
                    .iter()
                    .find(|item| item.track.id == video_id)
                    .map(|item| crate::backend::TrackRow::from_play_track(&item.track))
            });
            PlaylistEdit::Added(row.map(Box::new))
        } else {
            PlaylistEdit::Removed
        };
        self.playlist_changed(LIKED_MUSIC, video_id, edit);
    }

    /// Keeps a playlist true to a saved edit: an open page changes at once, a
    /// cached copy is fetched again on its next visit, and pages still on
    /// their way get the change too.
    fn playlist_changed(&mut self, playlist_id: &str, video_id: &str, edit: PlaylistEdit) {
        let key = playlist_key(playlist_id).to_string();
        let edits = self.playlist_edits.entry(key.clone()).or_default();
        edits.retain(|_, (at, _)| at.elapsed() < PLAYLIST_EDIT_LIFETIME);
        edits.insert(video_id.to_string(), (Instant::now(), edit));
        self.detail.forget(&key);
        self.detail.forget(&format!("VL{key}"));
        if let Some(DetailLoad::Loaded(Detail::Playlist(playlist))) = &mut self.detail.current
            && playlist_key(&playlist.id) == key
        {
            apply_playlist_edits(&self.playlist_edits[&key], playlist);
        }
    }

    /// Opens the Save to playlist dialog for a song and asks for its list.
    fn open_save_to(&mut self, track: crate::backend::PlayTrack, return_focus: Option<egui::Id>) {
        // Shortcuts held for after Search text wait no longer: the dialog
        // has the keyboard.
        self.pending_post_search_actions.clear();
        self.save_request += 1;
        let request = self.save_request;
        self.backend
            .load_playlist_choices(self.auth.attempt, track.id.clone(), request);
        self.save_to = Some(ui::save_to::SaveTo::new(
            track,
            self.auth.attempt,
            request,
            return_focus,
        ));
    }

    /// Whether the song is in the playlist as far as the app knows: what
    /// YouTube Music `listed`, unless an edit saved since says otherwise
    /// (its lists lag a few seconds behind).
    fn known_in_playlist(&self, video_id: &str, playlist_id: &str, listed: bool) -> bool {
        known_in_playlist(&self.playlist_edits, video_id, playlist_id, listed)
    }

    /// Closes the Save to playlist dialog when the sign-in changed: it
    /// belongs to another account. Edits in flight still land.
    fn sync_save_to(&mut self) {
        let attempt = self.auth.attempt;
        let signed_in = self.auth.is_signed_in();
        if self
            .save_to
            .as_ref()
            .is_some_and(|save| save.attempt != attempt || !signed_in)
        {
            self.save_to = None;
        }
    }

    /// Asks whether the user likes the playing song, once per song and
    /// sign-in. Another sign-in starts over.
    fn sync_like(&mut self) {
        if self.likes.attempt != self.auth.attempt {
            self.likes.restart(self.auth.attempt);
            self.like_rows.clear();
        }
        // Saved edits stay through a sign-out that fails: the account is the
        // same. They go once signed out, with saves still in flight, so
        // their answers never reach another account's session.
        if matches!(
            self.auth.status,
            AuthStatus::SignedOut
                | AuthStatus::RequestingCode
                | AuthStatus::WaitingForCode { .. }
                | AuthStatus::Saving
        ) {
            self.playlist_edits.clear();
            self.save_edits = ui::save_to::PlaylistEdits::default();
            self.failed_save.clear();
        }
        if !self.auth.is_signed_in() {
            return;
        }
        let Some(item) = self.playback.index.and_then(|i| self.playback.queue.get(i)) else {
            return;
        };
        let (id, uid) = (item.track.id.clone(), item.uid);
        // A song played again gets another chance at a read that failed.
        if self.like_seen != Some(uid) {
            self.likes.visit(&id);
            self.like_seen = Some(uid);
        }
        if let Some(request) = self.likes.wants_status(&id) {
            self.backend.load_like(self.auth.attempt, id, request);
        }
    }

    /// Asks for Home's signed-in part once per sign-in, and drops it when
    /// signed out. A sign-out in flight keeps it: if revoking fails the user
    /// is still signed in and should still see their shelves.
    fn sync_for_you(&mut self) {
        if matches!(self.auth.status, AuthStatus::SigningOut { .. }) {
            return;
        }
        if !self.auth.is_signed_in() {
            self.home.for_you = None;
            self.home.for_you_attempt = None;
            return;
        }
        if self.home.for_you_attempt == Some(self.auth.attempt) {
            return;
        }
        if self
            .home
            .for_you_attempt
            .is_some_and(|a| a != self.auth.attempt)
        {
            self.home.for_you = None;
        }
        self.home.for_you_attempt = Some(self.auth.attempt);
        self.home.for_you_request += 1;
        self.backend
            .load_for_you(self.auth.attempt, self.home.for_you_request);
    }

    /// Asks how loud the playing and the next song are, so the player knows
    /// before they start: once each while the player remembers the answer,
    /// and again a while after a failed ask.
    fn sync_loudness(&mut self) {
        self.sync_loudness_at(Instant::now());
    }

    fn sync_loudness_at(&mut self, now: Instant) {
        // A queue kept from last time asks once its song is downloaded
        // ahead, so it does not start loud and then turn down.
        if !self.normalize_volume || (self.playback.unloaded && !self.restored_prepared) {
            return;
        }
        let next = self
            .playback
            .follow_index()
            .and_then(|i| self.playback.queue.get(i));
        let wanted = [
            self.playback.current_id(),
            next.map(|item| item.track.id.as_str()),
        ];
        for video_id in wanted.into_iter().flatten() {
            let failed_lately = self
                .loudness_failed
                .get(video_id)
                .is_some_and(|at| now.saturating_duration_since(*at) < LOUDNESS_RETRY);
            if self.loudness_asking.contains(video_id)
                || failed_lately
                || self.player.knows_loudness(video_id)
            {
                continue;
            }
            self.loudness_asking.insert(video_id.to_owned());
            self.backend.load_loudness(video_id.to_owned());
        }
    }

    fn sync_lyrics(&mut self) {
        if let Some((video_id, request)) = self.lyrics.wanted(self.playback.current_id()) {
            self.backend.load_lyrics(video_id, request);
        }
    }

    /// Keeps playback going while the window is minimized or covered, when
    /// eframe runs no drawing pass: the media keys still work, the queue
    /// moves on when a song ends, and the Now Playing panel follows.
    fn tick_hidden(&mut self, ctx: &egui::Context) {
        for command in self.media.poll() {
            self.media_command(ctx, command);
        }
        while let Some(event) = self.backend.poll() {
            self.handle(event);
        }
        while let Some(event) = self.player.poll() {
            self.handle_player_event(event);
        }
        if let Some(next) = self.sync_sleep(Instant::now()) {
            ctx.request_repaint_after(next);
        }
        self.apply_actions();
        if std::mem::take(&mut self.close_requested) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        self.sync_session();
        self.sync_restored_song();
        self.publish_now_playing();
    }

    /// Does what a media key or the system's Now Playing panel asked.
    fn media_command(&mut self, ctx: &egui::Context, command: Command) {
        let playing = matches!(
            self.playback.status,
            PlayStatus::Playing | PlayStatus::Loading { paused: false }
        );
        match command {
            Command::Toggle => self.apply(Action::TogglePause),
            Command::Play if !playing => self.apply(Action::TogglePause),
            Command::Pause if playing => self.apply(Action::TogglePause),
            Command::Play | Command::Pause => {}
            Command::Next => self.apply(Action::NextTrack),
            Command::Previous => self.apply(Action::PrevTrack),
            // Skipped just after a new track: the panel may have meant the
            // track before it.
            Command::SetPosition(to) if !self.media.track_just_changed(Instant::now()) => {
                self.apply(Action::Seek(to));
            }
            Command::SetPosition(_) => {}
            Command::SeekBy(by, forward) => self.apply(Action::SeekBy { by, forward }),
            // A new generation, so the stopped track's last events (its end
            // arriving just now) cannot start the next one.
            Command::Stop if self.playback.current().is_some() => self.stop_playback(),
            Command::Stop => {}
        }
        ctx.request_repaint();
    }

    /// Keeps the system's Now Playing panel in step with playback.
    fn publish_now_playing(&mut self) {
        let track = self
            .playback
            .index
            .and_then(|i| self.playback.queue.get(i))
            .map(|item| (item.uid, &item.track));
        let state = match self.playback.status {
            // A song kept from last time leaves the panel to whatever is
            // playing now.
            _ if self.playback.unloaded => MediaState::Stopped,
            PlayStatus::Stopped => MediaState::Stopped,
            PlayStatus::Playing | PlayStatus::Loading { paused: false } => MediaState::Playing,
            PlayStatus::Paused | PlayStatus::Loading { paused: true } => MediaState::Paused,
        };
        let snapshot = Snapshot {
            track,
            state,
            position: self.playback.position,
            seek: self.playback.seek_seq,
        };
        self.media.publish(snapshot, Instant::now());
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if is_hidden(ctx) {
            self.tick_hidden(ctx);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw_frame(ui);
        if std::mem::take(&mut self.tidy_pending) {
            self.backend.tidy_update();
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.media.shut_down();
        if self.volume_dirty {
            self.volume_dirty = false;
            self.backend.save_settings(self.current_settings());
        }
        // An empty queue here may be a second window's; keep the other's.
        if self.playback.index.is_some() {
            self.save_session();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{DeviceCode, Row};

    #[test]
    fn the_lyrics_panel_follows_the_playing_song() {
        let song = |id: &str| crate::backend::PlayTrack {
            id: id.to_string(),
            title: format!("Song {id}"),
            subtitle: "Artist".to_string(),
            artists: Vec::new(),
            album: None,
            duration_secs: Some(200),
            artwork: None,
        };
        let mut app = App::new(Backend::offline("offline"));
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        app.apply(Action::PlayQueue {
            tracks: vec![song("1"), song("2")],
            start_index: 0,
            from: None,
        });
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let labels = |app: &mut App| {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            let tree = output
                .platform_output
                .accesskit_update
                .expect("accesskit is on");
            tree.nodes
                .iter()
                .filter_map(|(_, node)| node.label().or(node.value()).map(str::to_string))
                .collect::<Vec<_>>()
        };

        // Closed: nothing is fetched.
        labels(&mut app);
        assert_eq!(app.lyrics.request, 0);

        // Opened: the panel loads at once, then shows the backend's answer.
        app.apply(Action::ToggleLyrics);
        assert_eq!(app.lyrics.state, LyricsLoad::Loading);
        assert_eq!(app.lyrics.video_id.as_deref(), Some("1"));
        let first = app.lyrics.request;
        // This offline backend answers with a failure, shown with Retry.
        let drawn = labels(&mut app);
        assert_eq!(app.lyrics.state, LyricsLoad::Failed("offline".into()));
        assert!(drawn.iter().any(|l| l == "Retry"), "{drawn:?}");
        app.handle(Event::LyricsLoaded {
            request: first,
            result: Ok(Some(crate::backend::Lyrics {
                body: "First line".into(),
                source: "Source: Test".into(),
                lines: Vec::new(),
            })),
        });
        let drawn = labels(&mut app);
        assert!(drawn.iter().any(|l| l == "First line"), "{drawn:?}");
        assert!(drawn.iter().any(|l| l == "Source: Test"), "{drawn:?}");

        // The next song: loading again, and a late answer for the first
        // song is dropped.
        app.apply(Action::NextTrack);
        let drawn = labels(&mut app);
        assert!(!drawn.iter().any(|l| l == "First line"), "{drawn:?}");
        assert!(drawn.iter().any(|l| l == "Loading lyrics…"), "{drawn:?}");
        assert_eq!(app.lyrics.state, LyricsLoad::Loading);
        assert_eq!(app.lyrics.video_id.as_deref(), Some("2"));
        assert!(app.lyrics.request > first);
        app.handle(Event::LyricsLoaded {
            request: first,
            result: Ok(None),
        });
        assert_eq!(app.lyrics.state, LyricsLoad::Loading);
        labels(&mut app); // delivers this offline backend's own answer
        app.handle(Event::LyricsLoaded {
            request: app.lyrics.request,
            result: Ok(None),
        });
        let drawn = labels(&mut app);
        assert!(
            drawn.iter().any(|l| l == "No lyrics for this song."),
            "{drawn:?}"
        );

        // Closing the panel asks for nothing more.
        app.apply(Action::ToggleLyrics);
        let request = app.lyrics.request;
        app.apply(Action::PrevTrack);
        labels(&mut app);
        assert_eq!(app.lyrics.request, request);
    }

    #[test]
    fn every_search_tab_stays_on_a_narrow_page() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut search = Search {
            query: "ado".into(),
            ..Search::default()
        };
        let palette = Palette::dark();
        let mut actions = Vec::new();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(200.0, 400.0),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            ui::search::show(
                ui,
                &mut search,
                &ArtworkCache::default(),
                None,
                &palette,
                &mut actions,
            );
        });
        output.textures_delta.clear();
        let tree = output
            .platform_output
            .accesskit_update
            .expect("accesskit is on");
        for kind in Kind::ALL {
            let bounds = tree
                .nodes
                .iter()
                .find(|(_, node)| node.label() == Some(kind.label()))
                .and_then(|(_, node)| node.bounds())
                .unwrap_or_else(|| panic!("{} tab is drawn", kind.label()));
            assert!(bounds.x1 <= 200.0, "{}: {bounds:?}", kind.label());
        }
    }

    #[test]
    fn the_lyrics_panel_leaves_the_page_its_minimum_in_a_narrow_window() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline("offline"));
        theme::apply(&ctx, &app.palette);
        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(720.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            app.apply_actions();
            output
                .platform_output
                .accesskit_update
                .expect("accesskit is on")
        };
        let left_of = |tree: &egui::accesskit::TreeUpdate, label: &str| {
            tree.nodes
                .iter()
                .find(|(_, node)| node.label().or(node.value()) == Some(label))
                .and_then(|(_, node)| node.bounds())
                .map(|b| b.x0)
                .unwrap_or_else(|| panic!("{label} is drawn"))
        };
        // Widen the sidebar as far as it goes by dragging its edge.
        let tree = draw(&mut app, vec![]);
        let edge = left_of(&tree, "Back") as f32 - 9.0;
        let at = |x: f32| egui::pos2(x, 300.0);
        let button = |pressed, x| egui::Event::PointerButton {
            pos: at(x),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        draw(&mut app, vec![egui::Event::PointerMoved(at(edge))]);
        draw(&mut app, vec![button(true, edge)]);
        draw(&mut app, vec![egui::Event::PointerMoved(at(500.0))]);
        draw(&mut app, vec![button(false, 500.0)]);
        let wide = left_of(&draw(&mut app, vec![]), "Back");
        assert!(wide > 300.0, "the sidebar was widened: {wide}");

        app.apply(Action::ToggleLyrics);
        draw(&mut app, vec![]);
        let tree = draw(&mut app, vec![]);
        let page = left_of(&tree, "Back");
        let panel = left_of(&tree, "Lyrics");
        assert!(
            panel - page >= f64::from(ui::lyrics::PAGE_MIN_WIDTH) - 32.0,
            "page {page}..{panel}"
        );
    }

    #[test]
    fn media_keys_drive_playback_and_now_playing_follows_it() {
        use crate::media_keys::tests::Recorder;
        let song = |id: &str| crate::backend::PlayTrack {
            id: id.to_string(),
            title: format!("Song {id}"),
            subtitle: "Artist".to_string(),
            artists: Vec::new(),
            album: None,
            duration_secs: Some(200),
            artwork: None,
        };
        let recorder = Recorder::default();
        let (send, commands) = std::sync::mpsc::channel();
        let mut app = App::new(Backend::offline("offline"));
        app.media = MediaKeys::with_panel(Some(Box::new(recorder.clone())), commands);
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        app.apply(Action::PlayQueue {
            tracks: vec![song("1"), song("2"), song("3")],
            start_index: 0,
            from: None,
        });
        let ctx = egui::Context::default();
        let frame = |app: &mut App| {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| app.draw_frame(ui));
            output.textures_delta.clear();
        };
        frame(&mut app);

        // Play while already playing changes nothing; Pause pauses.
        send.send(Command::Play).unwrap();
        frame(&mut app);
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: false });
        send.send(Command::Pause).unwrap();
        frame(&mut app);
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: true });
        send.send(Command::Toggle).unwrap();
        frame(&mut app);
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: false });
        send.send(Command::Next).unwrap();
        frame(&mut app);
        assert_eq!(app.playback.current_id(), Some("2"));

        // Minimized, eframe calls only `logic`: the keys still work there.
        let mut hidden = egui::RawInput::default();
        hidden.viewports.insert(
            egui::ViewportId::ROOT,
            egui::ViewportInfo {
                minimized: Some(true),
                ..Default::default()
            },
        );
        let tick = |app: &mut App| {
            ctx.run_logic(&hidden, |ctx| {
                assert!(is_hidden(ctx));
                app.tick_hidden(ctx);
            })
        };
        send.send(Command::Next).unwrap();
        tick(&mut app);
        assert_eq!(app.playback.current_id(), Some("3"));
        // Stop: the end of the stopped track, arriving just after, does not
        // start the next one, and Play starts the track again.
        let stopped = app.playback.generation;
        send.send(Command::Stop).unwrap();
        tick(&mut app);
        assert_eq!(app.playback.status, PlayStatus::Stopped);
        app.player.push_event_for_test(PlayerEvent::TrackEnded {
            generation: stopped,
            error: None,
        });
        tick(&mut app);
        assert_eq!(app.playback.status, PlayStatus::Stopped);
        assert_eq!(app.playback.current_id(), Some("3"));
        send.send(Command::Play).unwrap();
        tick(&mut app);
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: false });

        assert_eq!(
            *recorder.0.borrow(),
            [
                "track Song 1",
                "Playing at 0.0",
                "Paused at 0.0",
                "Playing at 0.0",
                "track Song 2",
                "Playing at 0.0",
                "track Song 3",
                "Playing at 0.0",
                "Stopped at 0.0",
                "Playing at 0.0",
            ]
        );
    }

    #[test]
    fn opening_a_page_shows_it_after_drawing() {
        let mut app = App::new(Backend::offline("offline"));
        assert_eq!(app.page, Page::Home);
        app.actions.push(Action::Open(Page::Search));
        assert_eq!(app.page, Page::Home, "actions wait until drawing is done");
        app.apply_actions();
        assert_eq!(app.page, Page::Search);
        assert!(app.actions.is_empty());
    }

    fn searched(search: u64, kind: Kind, result: Result<Vec<Row>, String>) -> Event {
        Event::Searched {
            search,
            kind,
            result,
        }
    }

    fn song(title: &str) -> Row {
        Row {
            id: title.into(),
            title: title.into(),
            subtitle: "Radiohead".into(),
            length: Some("5:18".into()),
            duration_secs: Some(318),
            artwork: None,
            artists: Vec::new(),
            album: None,
        }
    }

    #[test]
    fn a_search_shows_loading_at_once_then_the_answer() {
        let mut app = App::new(Backend::offline("No connection in tests."));
        app.apply(Action::Search("radiohead".into()));
        assert_eq!(app.search.results[&Kind::Songs], Results::Loading);
        let answer = app.backend.poll().expect("the backend answers");
        app.handle(answer);
        assert_eq!(
            app.search.results[&Kind::Songs],
            Results::Failed("No connection in tests.".into())
        );
    }

    #[test]
    fn an_answer_to_an_older_search_is_dropped() {
        let mut app = App::new(Backend::offline("offline"));
        // The same words twice, as when retrying after an error.
        app.apply(Action::Search("radiohead".into()));
        app.apply(Action::Search("radiohead".into()));
        app.handle(searched(1, Kind::Songs, Err("timed out".into())));
        assert_eq!(app.search.results[&Kind::Songs], Results::Loading);
        app.handle(searched(2, Kind::Songs, Ok(vec![song("Reckoner")])));
        assert_eq!(
            app.search.results[&Kind::Songs],
            Results::Loaded(vec![song("Reckoner")])
        );
    }

    #[test]
    fn each_tab_is_fetched_once_per_search() {
        let mut app = App::new(Backend::offline("offline"));
        app.apply(Action::Search("radiohead".into()));
        app.apply(Action::SearchKind(Kind::Albums));
        assert_eq!(app.search.kind, Kind::Albums);
        while app.backend.poll().is_some() {}
        app.handle(searched(1, Kind::Songs, Ok(vec![song("Reckoner")])));
        app.apply(Action::SearchKind(Kind::Songs));
        assert!(app.backend.poll().is_none(), "Songs was asked for again");
        assert_eq!(
            app.search.results[&Kind::Songs],
            Results::Loaded(vec![song("Reckoner")])
        );
        // A new search starts every tab over.
        app.apply(Action::Search("bjork".into()));
        assert_eq!(app.search.results.len(), 1);
        assert_eq!(app.search.results[&Kind::Songs], Results::Loading);
    }

    #[test]
    fn a_failed_search_can_be_retried_without_losing_the_other_tabs() {
        let mut app = App::new(Backend::offline("offline"));
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        theme::apply(&ctx, &app.palette);
        app.apply(Action::Open(Page::Search));
        app.apply(Action::Search("radiohead".into()));
        app.apply(Action::SearchKind(Kind::Albums));
        while app.backend.poll().is_some() {}
        app.handle(searched(1, Kind::Songs, Ok(vec![song("Reckoner")])));
        app.handle(searched(1, Kind::Albums, Err("timed out".into())));
        // Words typed since are not what failed.
        app.search.typed = "bjork".into();

        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            app.apply_actions();
            output.platform_output
        };
        let output = draw(&mut app, vec![]);
        let tree = output.accesskit_update.expect("accesskit is on");
        let (retry, _) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Retry"))
            .expect("a failed search offers Retry");
        draw(
            &mut app,
            vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: *retry,
                    data: None,
                },
            )],
        );

        assert_eq!(app.search.query, "radiohead");
        assert_eq!(app.search.results[&Kind::Albums], Results::Loading);
        assert_eq!(
            app.search.results[&Kind::Songs],
            Results::Loaded(vec![song("Reckoner")])
        );
        assert!(
            matches!(
                app.backend.poll(),
                Some(Event::Searched {
                    search: 1,
                    kind: Kind::Albums,
                    ..
                })
            ),
            "only the failed tab is asked for again"
        );
        assert!(app.backend.poll().is_none());
    }

    #[test]
    fn typing_and_pressing_enter_asks_to_search() {
        let ctx = egui::Context::default();
        let mut search = Search {
            focus: FocusChange::Focus,
            ..Search::default()
        };
        let mut actions = Vec::new();
        let key = |pressed| egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        for events in [
            vec![],
            vec![egui::Event::Text("  radiohead ".into())],
            vec![key(true), key(false)],
        ] {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                ui::search::show(
                    ui,
                    &mut search,
                    &ArtworkCache::default(),
                    None,
                    &Palette::dark(),
                    &mut actions,
                )
            });
            output.textures_delta.clear();
        }
        assert_eq!(
            actions,
            [
                Action::Suggest("radiohead".into()),
                Action::Search("radiohead".into())
            ]
        );
    }

    #[test]
    fn suggestions_complete_the_search_from_keys_or_a_click() {
        let ctx = egui::Context::default();
        let mut app = App::new(Backend::offline("offline"));
        app.apply(Action::Open(Page::Search));
        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            app.apply_actions();
        };
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let answer = |app: &mut App, terms: &[&str]| {
            app.handle(Event::Suggested {
                request: app.search.suggestions.request,
                terms: terms.iter().map(|t| t.to_string()).collect(),
            });
        };
        app.search.focus = FocusChange::Focus;
        draw(&mut app, vec![]);
        draw(&mut app, vec![egui::Event::Text("ad".into())]);
        let asked = app.search.suggestions.request;
        assert!(asked > 0, "typing asks for suggestions");

        // An answer to an earlier request is dropped.
        app.handle(Event::Suggested {
            request: asked - 1,
            terms: vec!["old".into()],
        });
        assert!(app.search.suggestions.terms.is_empty());
        answer(&mut app, &["ado", "adele", "adore you"]);
        draw(&mut app, vec![]);

        // Shift+Down selects text, so the list leaves it alone.
        draw(
            &mut app,
            vec![egui::Event::Key {
                key: egui::Key::ArrowDown,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::SHIFT,
            }],
        );
        assert_eq!(app.search.suggestions.highlight, None);
        // Presses in one frame all count, in order.
        draw(
            &mut app,
            vec![
                key(egui::Key::ArrowDown),
                key(egui::Key::ArrowDown),
                key(egui::Key::ArrowUp),
                key(egui::Key::ArrowDown),
            ],
        );
        assert_eq!(app.search.suggestions.highlight, Some(1));
        // Newer terms keep the picked one picked, wherever it moved.
        answer(&mut app, &["adele", "ado"]);
        draw(&mut app, vec![]);
        assert_eq!(app.search.suggestions.highlight, Some(0));
        // Keys in the frame an answer lands act on the terms on screen.
        answer(&mut app, &["ado", "adele", "adore you"]);
        // On screen, Down moves from "adele" to "ado"; the new list keeps
        // "ado" picked, now first.
        draw(&mut app, vec![key(egui::Key::ArrowDown)]);
        assert_eq!(app.search.suggestions.highlight, Some(0));
        // Arrows after Enter in one frame do not change what Enter searched.
        draw(
            &mut app,
            vec![key(egui::Key::Enter), key(egui::Key::ArrowDown)],
        );
        assert_eq!(app.search.query, "ado");
        app.search.focus = FocusChange::Focus;
        draw(&mut app, vec![]);
        draw(&mut app, vec![egui::Event::Text("x".into())]);
        answer(&mut app, &["ado", "adele", "adore you"]);
        draw(&mut app, vec![]);
        app.search.suggestions.highlight = None;

        // Down twice and Up once picks the second term; Enter searches it.
        draw(&mut app, vec![key(egui::Key::ArrowDown)]);
        draw(&mut app, vec![key(egui::Key::ArrowDown)]);
        draw(&mut app, vec![key(egui::Key::ArrowUp)]);
        assert_eq!(app.search.suggestions.highlight, Some(0));
        draw(&mut app, vec![key(egui::Key::ArrowDown)]);
        draw(&mut app, vec![key(egui::Key::Enter)]);
        assert_eq!(app.search.query, "adele");
        assert_eq!(app.search.typed, "adele");
        assert!(
            app.search.suggestions.terms.is_empty(),
            "a search closes them"
        );

        // Escape hides the list but keeps the field focused; typing shows it again.
        app.search.focus = FocusChange::Focus;
        draw(&mut app, vec![]);
        draw(&mut app, vec![egui::Event::Text("x".into())]);
        answer(&mut app, &["adelex"]);
        draw(&mut app, vec![]);
        draw(&mut app, vec![key(egui::Key::Escape)]);
        assert!(app.search.suggestions.hidden);
        assert!(
            ctx.memory(|m| m.focused()).is_some(),
            "the first Escape keeps the field focused"
        );
        draw(&mut app, vec![egui::Event::Text("y".into())]);
        assert!(!app.search.suggestions.hidden);

        // Focus moving onto a term, by Tab or a screen reader, keeps the list up.
        answer(&mut app, &["adelexy"]);
        draw(&mut app, vec![]);
        let row = app.search.suggestions.last_row_ids()[0];
        // Tab from the field moves into the list.
        draw(&mut app, vec![key(egui::Key::Tab)]);
        draw(&mut app, vec![]);
        assert_eq!(ctx.memory(|m| m.focused()), Some(row));
        assert!(app.search.suggestions.last_rect().is_some());
        app.search.focus = FocusChange::Focus;
        draw(&mut app, vec![]);

        // Clicking a term searches it, though the press takes focus off the field.
        answer(&mut app, &["adelexy", "something else"]);
        draw(&mut app, vec![]);
        let rect = app
            .search
            .suggestions
            .last_rect()
            .expect("the list is shown");
        let second = egui::pos2(rect.center().x, rect.top() + 6.0 + 24.0 + 12.0);
        draw(&mut app, vec![egui::Event::PointerMoved(second)]);
        draw(
            &mut app,
            vec![egui::Event::PointerButton {
                pos: second,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        // Newer terms arriving mid-click wait, so the pressed row stays.
        answer(&mut app, &["completely new"]);
        draw(
            &mut app,
            vec![egui::Event::PointerButton {
                pos: second,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(app.search.query, "something else");
    }

    #[test]
    fn clicking_a_sidebar_entry_asks_to_open_it() {
        let ctx = egui::Context::default();
        // Screen readers' view of the window tells us where "Search" is.
        ctx.enable_accesskit();
        let frame = |events: Vec<egui::Event>| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(240.0, 480.0),
            )),
            events,
            ..Default::default()
        };
        let mut actions = Vec::new();
        // Draw one frame of the sidebar. There is no GPU here, so drop the
        // texture updates a renderer would upload.
        let draw = |events, actions: &mut Vec<Action>| {
            let auth = Auth::default();
            let palette = Palette::dark();
            let mut output = ctx.run_ui(frame(events), |ui| {
                ui::sidebar::show(
                    ui,
                    &Page::Home,
                    &auth,
                    &LibraryView::default(),
                    None,
                    &ArtworkCache::default(),
                    &palette,
                    &crate::update::UpdateStatus::Idle,
                    actions,
                )
            });
            output.textures_delta.clear();
            output
        };
        let drawn = draw(vec![], &mut actions);
        let tree = drawn
            .platform_output
            .accesskit_update
            .expect("accesskit is on");
        let bounds = tree
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Search"))
            .and_then(|(_, node)| node.bounds())
            .expect("the sidebar has a Search entry");
        let at = egui::pos2(
            ((bounds.x0 + bounds.x1) / 2.0) as f32,
            ((bounds.y0 + bounds.y1) / 2.0) as f32,
        );
        assert!(actions.is_empty(), "drawing alone asks for nothing");

        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        for events in [
            vec![egui::Event::PointerMoved(at), button(true)],
            vec![button(false)],
        ] {
            draw(events, &mut actions);
        }
        assert_eq!(actions, [Action::Open(Page::Search)]);
    }

    #[test]
    fn sign_in_moves_through_code_and_drops_cancelled_answers() {
        let mut app = App::new(Backend::offline("offline"));
        app.apply(Action::StartSignIn);
        assert_eq!(app.page, Page::Library);
        assert_eq!(app.auth.status, AuthStatus::RequestingCode);
        // Drain the offline error so we can drive the real sequence.
        let _ = app.backend.poll();

        let code = DeviceCode {
            user_code: "ABCD-EFGH".into(),
        };
        app.handle(Event::SignInCode {
            attempt: 1,
            result: Ok(code.clone()),
        });
        assert_eq!(
            app.auth.status,
            AuthStatus::WaitingForCode {
                code: code.clone(),
                copied: false,
            }
        );

        app.apply(Action::CodeCopied);
        assert_eq!(
            app.auth.status,
            AuthStatus::WaitingForCode { code, copied: true }
        );

        // Cancel invalidates attempt 1; a late SignInApproved or SignInFinished
        // must not save or sign in.
        app.apply(Action::CancelSignIn);
        assert_eq!(app.auth.status, AuthStatus::SignedOut);
        app.handle(Event::SignInApproved { attempt: 1 });
        assert_eq!(app.auth.status, AuthStatus::SignedOut);
        app.handle(Event::SignInFinished {
            attempt: 1,
            result: Ok(()),
        });
        assert_eq!(app.auth.status, AuthStatus::SignedOut);
    }

    #[test]
    fn startup_auth_check_blocks_sign_in_until_resolved() {
        let mut app = App::new(Backend::offline("offline"));
        app.check_auth();
        assert_eq!(app.auth.status, AuthStatus::Checking);

        // Explicit sign-in waits until startup validation finishes.
        app.apply(Action::StartSignIn);
        assert_eq!(app.auth.status, AuthStatus::Checking);
        assert_eq!(app.auth.attempt, 1);

        let checked = app.backend.poll().expect("startup check answers");
        app.handle(checked);
        assert_eq!(app.auth.status, AuthStatus::SignedOut);

        // Transient check error enters CheckFailed and can be retried without
        // forcing a fresh device-code flow.
        app.check_auth();
        let _ = app.backend.poll();
        app.handle(Event::AuthChecked {
            attempt: 2,
            result: Err("offline".into()),
        });
        assert_eq!(app.auth.status, AuthStatus::CheckFailed("offline".into()));

        app.apply(Action::RetryAuthCheck);
        assert_eq!(app.auth.status, AuthStatus::Checking);
        let _ = app.backend.poll();
        app.handle(Event::AuthChecked {
            attempt: 3,
            result: Ok(true),
        });
        assert!(app.auth.is_signed_in());
        while app.backend.poll().is_some() {}
        app.handle(Event::PremiumChecked {
            attempt: 3,
            request: app.auth.premium_request,
            result: Ok(true),
        });

        app.apply(Action::SignOut);
        assert_eq!(
            app.auth.status,
            AuthStatus::SigningOut {
                previous_premium: PremiumStatus::Premium,
            }
        );
        let event = app.backend.poll().expect("offline sign-out answers");
        app.handle(event);
        assert_eq!(
            app.auth.status,
            AuthStatus::SignedIn {
                premium: PremiumStatus::Premium,
                sign_out_error: Some("offline".into()),
            }
        );

        // If Google revoked the session but local cleanup failed, do not claim
        // SignedIn anymore; surface the failure in the signed-out view.
        app.apply(Action::SignOut);
        app.handle(Event::SignedOut {
            attempt: 5,
            outcome: SignOutOutcome::RevokedLocallyLeft("disk full".into()),
        });
        assert_eq!(app.auth.status, AuthStatus::Failed("disk full".into()));

        // A late AuthChecked after an explicit sign-out is ignored.
        app.handle(Event::AuthChecked {
            attempt: 3,
            result: Ok(true),
        });
        assert_eq!(app.auth.status, AuthStatus::Failed("disk full".into()));
    }

    #[test]
    fn clicking_sign_in_in_the_library_asks_to_start() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let frame = |events: Vec<egui::Event>| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 480.0),
            )),
            events,
            ..Default::default()
        };
        let auth = Auth::default();
        let palette = Palette::dark();
        let mut actions = Vec::new();
        let draw = |events, actions: &mut Vec<Action>| {
            let mut output = ctx.run_ui(frame(events), |ui| {
                ui::auth::show(ui, &auth, &palette, actions)
            });
            output.textures_delta.clear();
            output
        };
        let drawn = draw(vec![], &mut actions);
        let tree = drawn
            .platform_output
            .accesskit_update
            .expect("accesskit is on");
        let bounds = tree
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Sign in with a code"))
            .and_then(|(_, node)| node.bounds())
            .expect("sign-in button is shown");
        let at = egui::pos2(
            ((bounds.x0 + bounds.x1) / 2.0) as f32,
            ((bounds.y0 + bounds.y1) / 2.0) as f32,
        );
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        for events in [
            vec![egui::Event::PointerMoved(at), button(true)],
            vec![button(false)],
        ] {
            draw(events, &mut actions);
        }
        assert_eq!(actions, [Action::StartSignIn]);
    }

    #[test]
    fn open_device_page_button_requests_fixed_google_device_url() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let frame = |events: Vec<egui::Event>| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 480.0),
            )),
            events,
            ..Default::default()
        };
        let auth = Auth {
            status: AuthStatus::WaitingForCode {
                code: DeviceCode {
                    user_code: "ABCD-EFGH".into(),
                },
                copied: false,
            },
            attempt: 1,
            premium_request: 0,
        };
        let palette = Palette::dark();
        let mut actions = Vec::new();
        let draw = |events, actions: &mut Vec<Action>| {
            let mut output = ctx.run_ui(frame(events), |ui| {
                ui::auth::show(ui, &auth, &palette, actions)
            });
            output.textures_delta.clear();
            output
        };
        let drawn = draw(vec![], &mut actions);
        let tree = drawn
            .platform_output
            .accesskit_update
            .expect("accesskit is on");
        let bounds = tree
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Open google.com/device"))
            .and_then(|(_, node)| node.bounds())
            .expect("device URL button is shown");
        let at = egui::pos2(
            ((bounds.x0 + bounds.x1) / 2.0) as f32,
            ((bounds.y0 + bounds.y1) / 2.0) as f32,
        );
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        draw(
            vec![egui::Event::PointerMoved(at), button(true)],
            &mut actions,
        );
        let released = draw(vec![button(false)], &mut actions);
        let opened = released.platform_output.commands.iter().any(|cmd| {
            matches!(
                cmd,
                egui::OutputCommand::OpenUrl(url)
                    if url.url == crate::backend::DEVICE_LOGIN_URL && url.new_tab
            )
        });
        assert!(opened, "clicking the button must open the fixed device URL");
    }

    #[test]
    fn same_frame_cancel_click_beats_sign_in_approved_and_keeps_prior_session() {
        let dir = std::path::PathBuf::from("target")
            .join("test-auth")
            .join(format!("same-frame-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let auth_path = dir.join("auth.json");
        let prior = r#"{"oauth_token":{"access_token":"a1","refresh_token":"ref-prior"}}"#;
        let replacement = r#"{"oauth_token":{"access_token":"b1","refresh_token":"ref-new"}}"#;
        std::fs::write(&auth_path, prior).unwrap();

        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline_with_auth_path(
            "offline",
            auth_path.clone(),
        ));
        app.page = Page::Library;
        app.auth.attempt = 1;
        app.auth.status = AuthStatus::WaitingForCode {
            code: DeviceCode {
                user_code: "ABCD-EFGH".into(),
            },
            copied: false,
        };

        // The clock advances so animations (a shelf's scroll bar fading in)
        // finish, as they do in the running app.
        let now = std::cell::Cell::new(0.0_f64);
        let frame = |events: Vec<egui::Event>| {
            now.set(now.get() + 0.5);
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                time: Some(now.get()),
                events,
                ..Default::default()
            }
        };
        let draw = |app: &mut App, events| {
            let mut output = ctx.run_ui(frame(events), |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            output
        };

        // Frame 1: locate the visible Cancel button and press the mouse on it.
        let drawn = draw(&mut app, vec![]);
        let tree = drawn
            .platform_output
            .accesskit_update
            .expect("accesskit is on");
        let bounds = tree
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Cancel"))
            .and_then(|(_, node)| node.bounds())
            .expect("Cancel button is shown");
        let at = egui::pos2(
            ((bounds.x0 + bounds.x1) / 2.0) as f32,
            ((bounds.y0 + bounds.y1) / 2.0) as f32,
        );
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        draw(&mut app, vec![egui::Event::PointerMoved(at), button(true)]);

        // Before the mouse-release frame runs, Google approves attempt 1 and
        // queues SignInApproved on the backend channel.
        app.backend
            .stage_approved_for_test(1, replacement.to_string());

        // Frame 2: both SignInApproved and the Cancel click release arrive in
        // the same frame. Cancel must win and leave the prior session intact.
        draw(&mut app, vec![button(false)]);
        assert_eq!(app.auth.status, AuthStatus::SignedOut);
        drop(app);
        assert_eq!(std::fs::read_to_string(&auth_path).unwrap(), prior);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_release_followed_by_search_shortcut_and_text_still_beats_approval() {
        let dir = std::path::PathBuf::from("target")
            .join("test-auth")
            .join(format!("cancel-then-search-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let auth_path = dir.join("auth.json");
        let prior = r#"{"oauth_token":{"access_token":"a1","refresh_token":"ref-prior"}}"#;
        let replacement = r#"{"oauth_token":{"access_token":"b1","refresh_token":"ref-new"}}"#;
        std::fs::write(&auth_path, prior).unwrap();

        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline_with_auth_path(
            "offline",
            auth_path.clone(),
        ));
        app.page = Page::Library;
        app.auth.attempt = 1;
        app.auth.status = AuthStatus::WaitingForCode {
            code: DeviceCode {
                user_code: "ABCD-EFGH".into(),
            },
            copied: false,
        };

        // The clock advances so animations (a shelf's scroll bar fading in)
        // finish, as they do in the running app.
        let now = std::cell::Cell::new(0.0_f64);
        let frame = |events: Vec<egui::Event>| {
            now.set(now.get() + 0.5);
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                time: Some(now.get()),
                events,
                ..Default::default()
            }
        };
        let draw = |app: &mut App, events| {
            let mut output = ctx.run_ui(frame(events), |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            output
        };

        let drawn = draw(&mut app, vec![]);
        let tree = drawn
            .platform_output
            .accesskit_update
            .expect("accesskit is on");
        let bounds = tree
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Cancel"))
            .and_then(|(_, node)| node.bounds())
            .expect("Cancel button is shown");
        let at = egui::pos2(
            ((bounds.x0 + bounds.x1) / 2.0) as f32,
            ((bounds.y0 + bounds.y1) / 2.0) as f32,
        );
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        draw(&mut app, vec![egui::Event::PointerMoved(at), button(true)]);

        app.backend
            .stage_approved_for_test(1, replacement.to_string());

        // Release Cancel, then press Cmd+2 and type `q` in the same frame.
        draw(
            &mut app,
            vec![
                button(false),
                egui::Event::Key {
                    key: egui::Key::Num2,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::COMMAND,
                },
                egui::Event::Text("q".into()),
            ],
        );
        assert_eq!(app.auth.status, AuthStatus::SignedOut);
        assert_eq!(app.page, Page::Search);
        draw(&mut app, vec![]);
        assert_eq!(app.search.typed, "q");
        drop(app);
        assert_eq!(std::fs::read_to_string(&auth_path).unwrap(), prior);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opening_detail_pages_tracks_history_drops_stale_answers_and_caches_hits() {
        use crate::backend::{AlbumDetail, Detail, TrackRow};

        let mut app = App::new(Backend::offline("offline"));
        let album_a = Page::detail(DetailKind::Album, "A".into(), "In Rainbows".into());
        let album_b = Page::detail(DetailKind::Album, "B".into(), "OK Computer".into());

        app.apply(Action::Open(album_a.clone()));
        assert_eq!(app.page, album_a);
        assert_eq!(app.detail.current, Some(DetailLoad::Loading));
        assert_eq!(app.back, [Page::Home]);
        // Drain offline answer from request 1.
        let _ = app.backend.poll();

        // Navigate to B before A arrives: A's late response (request 1) is
        // ignored and never replaces B.
        app.apply(Action::Open(album_b.clone()));
        let _ = app.backend.poll();
        let loaded_a = Detail::Album(AlbumDetail {
            id: "A".into(),
            title: "In Rainbows".into(),
            subtitle: "Album · 2007".into(),
            artwork: None,
            artists: vec![],
            description: None,
            tracks: vec![TrackRow {
                id: "t1".into(),
                number: Some(1),
                title: "15 Step".into(),
                subtitle: String::new(),
                length: Some("3:57".into()),
                duration_secs: Some(237),
                artwork: None,
                artists: Vec::new(),
                album: None,
            }],
        });
        app.handle(Event::DetailLoaded {
            request: 1,
            kind: DetailKind::Album,
            id: "A".into(),
            result: Ok(loaded_a),
        });
        assert_eq!(app.detail.current, Some(DetailLoad::Loading));

        let loaded_b = Detail::Album(AlbumDetail {
            id: "B".into(),
            title: "OK Computer".into(),
            subtitle: "Album · 1997".into(),
            artwork: None,
            artists: vec![],
            description: None,
            tracks: vec![],
        });
        app.handle(Event::DetailLoaded {
            request: 2,
            kind: DetailKind::Album,
            id: "B".into(),
            result: Ok(loaded_b.clone()),
        });
        assert_eq!(
            app.detail.current,
            Some(DetailLoad::Loaded(loaded_b.clone()))
        );

        // GoBack returns to A (not cached yet -> fetches), then GoForward
        // returns to B immediately from cache with no backend request.
        app.apply(Action::GoBack);
        assert_eq!(app.page, album_a);
        assert!(app.backend.poll().is_some());
        app.apply(Action::GoForward);
        assert_eq!(app.page, album_b);
        assert_eq!(app.detail.current, Some(DetailLoad::Loaded(loaded_b)));
        assert!(
            app.backend.poll().is_none(),
            "cached detail page should open without refetching"
        );
    }

    #[test]
    fn clicking_an_album_title_text_in_search_opens_its_detail_page() {
        let ctx = egui::Context::default();
        let palette = Palette::dark();
        // Use YumuZip's real theme so label selection behavior matches the app.
        theme::apply(&ctx, &palette);
        ctx.enable_accesskit();
        let mut search = Search {
            typed: "radiohead".into(),
            query: "radiohead".into(),
            id: 1,
            kind: Kind::Albums,
            results: std::collections::HashMap::from([(
                Kind::Albums,
                Results::Loaded(vec![Row {
                    id: "MPREb_1".into(),
                    title: "In Rainbows".into(),
                    subtitle: "Album · Radiohead · 2007".into(),
                    length: None,
                    duration_secs: None,
                    artwork: None,
                    artists: Vec::new(),
                    album: None,
                }]),
            )]),
            focus: FocusChange::Keep,
            suggestions: Default::default(),
        };
        let mut actions = Vec::new();
        let frame = |events: Vec<egui::Event>| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 480.0),
            )),
            events,
            ..Default::default()
        };
        let draw = |search: &mut Search, events, actions: &mut Vec<Action>| {
            let mut output = ctx.run_ui(frame(events), |ui| {
                ui::search::show(
                    ui,
                    search,
                    &ArtworkCache::default(),
                    None,
                    &palette,
                    actions,
                )
            });
            output.textures_delta.clear();
            output
        };
        let drawn = draw(&mut search, vec![], &mut actions);
        let tree = ui::scrolled::in_window(
            drawn
                .platform_output
                .accesskit_update
                .expect("accesskit is on"),
        );
        let bounds = tree
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("In Rainbows"))
            .and_then(|(_, node)| node.bounds())
            .expect("album row is exposed by title");
        // Click directly on the rendered title text near the left of the row,
        // not the trailing empty space.
        let at = egui::pos2((bounds.x0 + 20.0) as f32, (bounds.y0 + 14.0) as f32);
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        draw(
            &mut search,
            vec![egui::Event::PointerMoved(at), button(true)],
            &mut actions,
        );
        draw(&mut search, vec![button(false)], &mut actions);
        assert_eq!(
            actions,
            [Action::Open(Page::detail(
                DetailKind::Album,
                "MPREb_1".into(),
                "In Rainbows".into()
            ))]
        );
    }

    #[test]
    fn playlist_pagination_appends_second_page_and_updates_cache() {
        use crate::backend::{PlaylistContinuation, PlaylistDetail, PlaylistPage, TrackRow};
        use rustypipe::model::paginator::ContinuationEndpoint;

        let mut app = App::new(Backend::offline("offline"));
        let playlist_page = Page::detail(DetailKind::Playlist, "PL1".into(), "Mix".into());
        app.apply(Action::Open(playlist_page.clone()));
        let _ = app.backend.poll();

        let page1 = Detail::Playlist(PlaylistDetail {
            id: "PL1".into(),
            title: "Mix".into(),
            subtitle: "Playlist · 2 songs".into(),
            artwork: None,
            description: None,
            tracks: vec![TrackRow {
                id: "t1".into(),
                number: None,
                title: "First".into(),
                subtitle: "Artist".into(),
                length: Some("3:00".into()),
                duration_secs: Some(180),
                artwork: None,
                artists: Vec::new(),
                album: None,
            }],
            next_page: Some(PlaylistContinuation::RustyPipe {
                ctoken: "tok2".into(),
                endpoint: ContinuationEndpoint::MusicBrowse,
                visitor_data: None,
            }),
        });
        app.handle(Event::DetailLoaded {
            request: 1,
            kind: DetailKind::Playlist,
            id: "PL1".into(),
            result: Ok(page1),
        });

        app.apply(Action::LoadMorePlaylist);
        assert!(app.detail.loading_more);
        let _ = app.backend.poll();
        app.handle(Event::PlaylistMoreLoaded {
            request: app.detail.more_request,
            id: "PL1".into(),
            result: Ok(PlaylistPage {
                tracks: vec![TrackRow {
                    id: "t2".into(),
                    number: None,
                    title: "Second".into(),
                    subtitle: "Artist".into(),
                    length: Some("4:00".into()),
                    duration_secs: Some(240),
                    artwork: None,
                    artists: Vec::new(),
                    album: None,
                }],
                next_page: None,
            }),
        });
        assert!(!app.detail.loading_more);

        // Navigating away and back returns both pages from cache with no refetch.
        app.apply(Action::GoBack);
        app.apply(Action::GoForward);
        assert!(app.backend.poll().is_none());
        match &app.detail.current {
            Some(DetailLoad::Loaded(Detail::Playlist(p))) => {
                assert_eq!(p.tracks.len(), 2);
                assert_eq!(p.tracks[0].title, "First");
                assert_eq!(p.tracks[1].title, "Second");
                assert!(p.next_page.is_none());
            }
            other => panic!("expected 2-page cached playlist, got {other:?}"),
        }
    }

    #[test]
    fn redirected_artist_is_cached_under_its_requested_id() {
        use crate::backend::ArtistDetail;

        let mut app = App::new(Backend::offline("offline"));
        let artist_page = Page::detail(DetailKind::Artist, "old_id".into(), "Radiohead".into());
        app.apply(Action::Open(artist_page.clone()));
        let _ = app.backend.poll();

        let redirected = Detail::Artist(ArtistDetail {
            id: "canonical_id".into(),
            name: "Radiohead".into(),
            subtitle: "Artist".into(),
            artwork: None,
            description: None,
            top_songs: vec![],
            albums: vec![],
            playlists: vec![],
            similar_artists: vec![],
        });
        app.handle(Event::DetailLoaded {
            request: 1,
            kind: DetailKind::Artist,
            id: "old_id".into(),
            result: Ok(redirected.clone()),
        });

        app.apply(Action::GoBack);
        app.apply(Action::GoForward);
        assert!(
            app.backend.poll().is_none(),
            "revisiting redirected artist must hit cache"
        );
        assert_eq!(app.detail.current, Some(DetailLoad::Loaded(redirected)));
    }

    #[test]
    fn tabbing_past_the_viewport_scrolls_the_focused_row_into_view() {
        let ctx = egui::Context::default();
        let palette = Palette::dark();
        theme::apply(&ctx, &palette);
        ctx.enable_accesskit();

        let rows: Vec<Row> = (1..=15)
            .map(|i| Row {
                id: format!("id-{i}"),
                title: format!("Album {i}"),
                subtitle: "Artist".into(),
                length: None,
                duration_secs: None,
                artwork: None,
                artists: Vec::new(),
                album: None,
            })
            .collect();
        let mut search = Search {
            typed: "albums".into(),
            query: "albums".into(),
            id: 1,
            kind: Kind::Albums,
            results: std::collections::HashMap::from([(Kind::Albums, Results::Loaded(rows))]),
            focus: FocusChange::Keep,
            suggestions: Default::default(),
        };
        let viewport_h = 400.0_f32;
        let frame = |events: Vec<egui::Event>| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(480.0, viewport_h),
            )),
            events,
            ..Default::default()
        };
        let tab = || {
            vec![
                egui::Event::Key {
                    key: egui::Key::Tab,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Key {
                    key: egui::Key::Tab,
                    physical_key: None,
                    pressed: false,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };

        let mut actions = Vec::new();
        let mut draw = |events| {
            let mut output = ctx.run_ui(frame(events), |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui::search::show(
                        ui,
                        &mut search,
                        &ArtworkCache::default(),
                        None,
                        &palette,
                        &mut actions,
                    );
                });
            });
            output.textures_delta.clear();
            output
        };

        // Initial layout frame, then tab past the search box, 4 tabs, and down
        // to the 10th album (well below the 260px viewport).
        draw(vec![]);
        draw(vec![]);
        for _ in 0..16 {
            // Frame 1: Tab moves focus at end of pass; Frame 2: newly focused
            // row calls scroll_to_me_animation; Frame 3: ScrollArea applies the
            // new offset.
            draw(tab());
            draw(vec![]);
            let settled = draw(vec![]);
            let focused_bounds = settled
                .platform_output
                .accesskit_update
                .map(ui::scrolled::in_window)
                .as_ref()
                .and_then(|u| {
                    let focus = u.focus;
                    u.nodes
                        .iter()
                        .find(|(id, _)| *id == focus)
                        .map(|(_, node)| (node.label().map(str::to_string), node.bounds()))
                });
            if let Some((Some(label), Some(bounds))) = focused_bounds
                && label == "Album 10"
            {
                assert!(
                    bounds.y1 <= f64::from(viewport_h) + 1.0 && bounds.y0 >= 0.0,
                    "focused off-screen row must scroll into viewport: {bounds:?}"
                );
                return;
            }
        }
        panic!("never reached Album 10 via Tab");
    }

    #[test]
    fn tabbing_to_load_more_in_a_long_playlist_scrolls_it_into_view() {
        use crate::backend::{PlaylistContinuation, PlaylistDetail, TrackRow};
        use rustypipe::model::paginator::ContinuationEndpoint;

        let ctx = egui::Context::default();
        let palette = Palette::dark();
        theme::apply(&ctx, &palette);
        ctx.enable_accesskit();

        let tracks: Vec<TrackRow> = (1..=100)
            .map(|i| TrackRow {
                id: format!("t-{i}"),
                number: None,
                title: format!("Track {i}"),
                subtitle: "Artist".into(),
                length: Some("3:30".into()),
                duration_secs: Some(210),
                artwork: None,
                artists: Vec::new(),
                album: None,
            })
            .collect();
        let mut view = DetailView::default();
        view.current = Some(DetailLoad::Loaded(Detail::Playlist(PlaylistDetail {
            id: "PL100".into(),
            title: "Big Playlist".into(),
            subtitle: "Playlist · 200 songs".into(),
            artwork: None,
            description: None,
            tracks,
            next_page: Some(PlaylistContinuation::RustyPipe {
                ctoken: "next".into(),
                endpoint: ContinuationEndpoint::MusicBrowse,
                visitor_data: None,
            }),
        })));

        let viewport_h = 480.0_f32;
        let frame = |events: Vec<egui::Event>| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, viewport_h),
            )),
            events,
            ..Default::default()
        };
        let tab = vec![
            egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: false,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        let mut actions = Vec::new();
        let mut draw = |events| {
            let mut output = ctx.run_ui(frame(events), |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui::detail::show(
                        ui,
                        DetailTarget {
                            kind: DetailKind::Playlist,
                            id: "PL100",
                            fallback_title: "Big Playlist",
                            playing_id: None,
                            from_library: false,
                        },
                        &view,
                        &ArtworkCache::default(),
                        &palette,
                        &mut actions,
                    );
                });
            });
            output.textures_delta.clear();
            output
        };

        // A song off screen both before and after, as AccessKit is told of it.
        let song = |output: &egui::FullOutput| {
            let tree = output.platform_output.accesskit_update.as_ref().unwrap();
            let mut nodes = tree.nodes.iter();
            let song = nodes.find(|(_, node)| node.label() == Some("Track 50"));
            song.expect("Track 50 is in the tree").clone()
        };

        draw(vec![]);
        let song_before = song(&draw(vec![]));
        // Tab goes from the header's Play button to the find box, then past
        // all 100 tracks straight to "Load more songs".
        draw(tab.clone());
        draw(vec![]);
        draw(tab.clone());
        draw(vec![]);
        draw(tab);
        draw(vec![]);
        let settled = draw(vec![]);
        // Else assistive tools would be told of every song on each frame.
        if ui::scrolled::SUPPORTED {
            assert_eq!(song(&settled), song_before, "scrolling leaves it alone");
        }
        let tree = ui::scrolled::in_window(
            settled
                .platform_output
                .accesskit_update
                .expect("accesskit is on"),
        );
        let focused = tree
            .nodes
            .iter()
            .find(|(id, _)| *id == tree.focus)
            .map(|(_, node)| (node.label(), node.bounds()))
            .expect("Load more button should gain focus");
        assert_eq!(focused.0, Some("Load more songs"));
        let bounds = focused.1.expect("button has bounds");
        assert!(
            bounds.y1 <= f64::from(viewport_h) + 1.0 && bounds.y0 >= 0.0,
            "Load more button must scroll into viewport: {bounds:?}"
        );
    }

    #[test]
    fn reaching_the_end_of_a_playlist_loads_the_next_page() {
        use crate::backend::{PlaylistContinuation, PlaylistDetail, TrackRow};

        let palette = Palette::dark();
        let playlist = |songs: usize, more_error: Option<&str>| {
            let tracks = (1..=songs)
                .map(|i| TrackRow {
                    id: format!("t-{i}"),
                    number: None,
                    title: format!("Track {i}"),
                    subtitle: "Artist".into(),
                    length: Some("3:30".into()),
                    duration_secs: Some(210),
                    artwork: None,
                    artists: Vec::new(),
                    album: None,
                })
                .collect();
            let mut view = DetailView::default();
            view.more_error = more_error.map(Into::into);
            view.current = Some(DetailLoad::Loaded(Detail::Playlist(PlaylistDetail {
                id: "VLLM".into(),
                title: "Liked Music".into(),
                subtitle: "Auto playlist".into(),
                artwork: None,
                description: None,
                tracks,
                next_page: Some(PlaylistContinuation::TvBrowse {
                    token: "next".into(),
                }),
            })));
            view
        };
        // Draws one frame of the page and returns what it asked for.
        // Also which song rows were drawn, with `find` typed in the box.
        let asked_finding = |view: &DetailView, find: &str| {
            let ctx = egui::Context::default();
            theme::apply(&ctx, &palette);
            ctx.enable_accesskit();
            ctx.data_mut(|data| {
                data.insert_temp(
                    egui::Id::new(("find_in_playlist", "VLLM")),
                    find.to_string(),
                )
            });
            let mut actions = Vec::new();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(640.0, 480.0),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui::detail::show(
                        ui,
                        DetailTarget {
                            kind: DetailKind::Playlist,
                            id: "VLLM",
                            fallback_title: "Liked Music",
                            playing_id: None,
                            from_library: false,
                        },
                        view,
                        &ArtworkCache::default(),
                        &palette,
                        &mut actions,
                    );
                });
            });
            output.textures_delta.clear();
            let tree = output
                .platform_output
                .accesskit_update
                .expect("accesskit is on");
            let rows: Vec<String> = tree
                .nodes
                .iter()
                .filter_map(|(_, node)| node.label())
                .filter(|label| label.starts_with("Track "))
                .map(str::to_string)
                .collect();
            (actions, rows)
        };
        let asked = |view: &DetailView| asked_finding(view, "").0;
        assert_eq!(asked(&playlist(2, None)), [Action::LoadMorePlaylist]);
        assert!(
            asked(&playlist(100, None)).is_empty(),
            "the end of a long list is not on screen yet"
        );
        assert!(
            asked(&playlist(2, Some("Could not load more songs."))).is_empty(),
            "after an error the page waits for Retry"
        );

        // Finding shows what matches and fetches the rest of the playlist,
        // though the end of the list is off screen.
        let (actions, rows) = asked_finding(&playlist(100, None), "ARTIST 100");
        assert_eq!(rows, ["Track 100"]);
        assert_eq!(actions, [Action::LoadMorePlaylist]);
        let failed = playlist(100, Some("Could not load more songs."));
        assert!(asked_finding(&failed, "track 100").0.is_empty());
    }

    #[test]
    fn focused_search_field_paints_a_readable_focus_border_in_both_themes() {
        for palette in [Palette::dark(), Palette::light()] {
            let ctx = egui::Context::default();
            theme::apply(&ctx, &palette);
            let mut search = Search {
                focus: FocusChange::Focus,
                ..Search::default()
            };
            let mut actions = Vec::new();
            let frame = || egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(640.0, 480.0),
                )),
                ..Default::default()
            };
            // Frame 1 requests focus; frame 2 draws the focused search field.
            let artwork = ArtworkCache::default();
            let mut first = ctx.run_ui(frame(), |ui| {
                ui::search::show(ui, &mut search, &artwork, None, &palette, &mut actions);
            });
            first.textures_delta.clear();
            let mut second = ctx.run_ui(frame(), |ui| {
                ui::search::show(ui, &mut search, &artwork, None, &palette, &mut actions);
            });
            second.textures_delta.clear();

            let has_focus_border = second.shapes.iter().any(|clipped| {
                matches!(
                    &clipped.shape,
                    egui::Shape::Rect(rect)
                        if rect.stroke.color == palette.text && rect.stroke.width >= 1.5
                )
            });
            assert!(
                has_focus_border,
                "focused search field must paint a readable focus outline (dark={})",
                palette.dark
            );
        }
    }

    #[test]
    fn checkboxes_have_square_corners() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline("offline"));
        theme::apply(&ctx, &app.palette);
        app.apply(Action::Open(Page::Settings));
        app.apply(Action::ToggleQueue);
        let mut draw = || {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1400.0, 3000.0),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            output
        };
        draw();
        let output = draw();
        let tree = output.platform_output.accesskit_update.unwrap();
        let checkboxes: Vec<_> = tree
            .nodes
            .iter()
            .filter(|(_, node)| node.role() == egui::accesskit::Role::CheckBox)
            .map(|(_, node)| (node.label(), node.bounds().unwrap()))
            .collect();
        // Five on Settings and the queue's Autoplay.
        assert_eq!(checkboxes.len(), 6, "{checkboxes:?}");
        for (label, bounds) in checkboxes {
            let bounds = egui::Rect::from_min_max(
                egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
            );
            let side = ctx.global_style().spacing.icon_width;
            let corners = output
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Rect(shape)
                        if bounds.expand(1.0).contains_rect(shape.rect)
                            && (shape.rect.width() - side).abs() < 0.5 =>
                    {
                        Some(shape.corner_radius)
                    }
                    _ => None,
                });
            assert_eq!(corners, Some(egui::CornerRadius::ZERO), "{label:?}");
        }
    }

    #[test]
    fn zoom_from_settings_or_keyboard_stays_in_range_and_is_saved() {
        let ctx = egui::Context::default();
        let frame_with = |app: &mut App, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            let mut drawn_at = 0.0;
            ctx.run_ui(input, |ui| {
                drawn_at = ui.ctx().zoom_factor();
                app.draw_frame(ui);
            })
            .textures_delta
            .clear();
            drawn_at
        };
        let key = |key: egui::Key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        };

        // A saved 150%, with Cmd+Plus pressed on the very first frame,
        // steps from 150%, not from egui's 100%.
        let settings = Settings {
            zoom: 1.5,
            ..Settings::default()
        };
        let mut app = App::with_settings(
            Backend::offline("offline"),
            PlayerController::noop(settings.effective_volume()),
            settings,
        );
        frame_with(&mut app, vec![key(egui::Key::Plus)]);
        assert_eq!(app.zoom, 1.6);
        assert_eq!(app.current_settings().zoom, 1.6, "saved");
        assert_eq!(frame_with(&mut app, vec![]), 1.6, "the window draws at it");

        // Held Cmd+Plus never draws a frame past 200%.
        for _ in 0..6 {
            let drawn = frame_with(&mut app, vec![key(egui::Key::Equals)]);
            assert!(drawn <= crate::settings::ZOOM_MAX, "drew at {drawn}");
        }
        assert_eq!(app.zoom, crate::settings::ZOOM_MAX);
        assert_eq!(frame_with(&mut app, vec![]), crate::settings::ZOOM_MAX);

        // Cmd+0 resets; Cmd+Minus never draws below 50%.
        frame_with(&mut app, vec![key(egui::Key::Num0)]);
        assert_eq!(app.zoom, 1.0);
        for _ in 0..8 {
            let drawn = frame_with(&mut app, vec![key(egui::Key::Minus)]);
            assert!(drawn >= crate::settings::ZOOM_MIN, "drew at {drawn}");
        }
        assert_eq!(app.zoom, crate::settings::ZOOM_MIN);

        // Presses arriving in one frame each count, in order.
        frame_with(&mut app, vec![key(egui::Key::Plus), key(egui::Key::Plus)]);
        assert_eq!(app.zoom, 0.7);
        app.apply(Action::SetZoom(2.0));
        frame_with(&mut app, vec![key(egui::Key::Plus), key(egui::Key::Minus)]);
        assert_eq!(app.zoom, 1.9);

        // In the mini player, a new zoom sizes the window again.
        app.apply(Action::ToggleMiniPlayer);
        frame_with(&mut app, vec![]);
        frame_with(&mut app, vec![]);
        app.mini_resize_pending = None;
        frame_with(&mut app, vec![key(egui::Key::Minus)]);
        assert!(app.mini_resize_pending.is_some(), "mini window resized");

        // Leaving the mini player after a zoom change restores the window
        // that was left, not one scaled by the new zoom.
        app.full_size = Some(egui::vec2(1100.0, 700.0) * 1.8);
        app.apply(Action::SetZoom(1.0));
        frame_with(&mut app, vec![]);
        app.apply(Action::ToggleMiniPlayer);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 600.0),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
        output.textures_delta.clear();
        let asked = output.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .iter()
            .find_map(|c| match c {
                egui::ViewportCommand::InnerSize(size) => Some(*size),
                _ => None,
            });
        assert_eq!(asked, Some(egui::vec2(1980.0, 1260.0)));

        // Entering the mini player on the frame a new zoom takes effect keeps
        // the size eframe measured at the old zoom.
        let mut app = App::new(Backend::offline("offline"));
        frame_with(&mut app, vec![key(egui::Key::Plus)]);
        app.apply(Action::ToggleMiniPlayer);
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1100.0, 700.0),
            )),
            ..Default::default()
        };
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .inner_rect = Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1100.0, 700.0),
        ));
        ctx.run_ui(input, |ui| {
            assert_eq!(ui.ctx().zoom_factor(), 1.1, "the new zoom is in effect");
            app.draw_frame(ui);
        })
        .textures_delta
        .clear();
        assert_eq!(app.full_size, Some(egui::vec2(1100.0, 700.0)));

        app.apply(Action::SetZoom(0.1));
        assert_eq!(
            app.zoom,
            crate::settings::ZOOM_MIN,
            "Settings can't go below"
        );
    }

    #[test]
    fn match_system_follows_the_operating_system_as_it_changes() {
        let ctx = egui::Context::default();
        let mut app = App::new(Backend::offline("offline"));
        app.apply(Action::SetTheme(ThemeMode::System));
        theme::apply_mode(&ctx, app.theme, app.accent);
        for system_theme in [egui::Theme::Light, egui::Theme::Dark, egui::Theme::Light] {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                system_theme: Some(system_theme),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                app.draw_frame(ui);
                assert_eq!(ui.visuals().dark_mode, system_theme == egui::Theme::Dark);
            });
            output.textures_delta.clear();
            let expected = match system_theme {
                egui::Theme::Dark => Palette::dark(),
                egui::Theme::Light => Palette::light(),
            };
            assert_eq!(app.palette, expected, "{system_theme:?}");
            assert_eq!(app.theme, ThemeMode::System);
        }
    }

    #[test]
    fn toggling_theme_in_the_sidebar_switches_between_dark_and_light() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline("offline"));
        theme::apply(&ctx, &app.palette);

        let frame = |events: Vec<egui::Event>, system_theme| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 600.0),
            )),
            system_theme: Some(system_theme),
            events,
            ..Default::default()
        };
        let draw = |app: &mut App, events, system_theme| {
            let mut output = ctx.run_ui(frame(events, system_theme), |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            output
        };
        let has_fill = |output: &egui::FullOutput, fill: egui::Color32| {
            output.shapes.iter().any(
                |clipped| matches!(&clipped.shape, egui::Shape::Rect(rect) if rect.fill == fill),
            )
        };
        let click_button =
            |app: &mut App, label: &str, system_theme: egui::Theme| -> egui::FullOutput {
                let drawn = draw(app, vec![], system_theme);
                let tree = drawn
                    .platform_output
                    .accesskit_update
                    .expect("accesskit is on");
                let bounds = tree
                    .nodes
                    .iter()
                    .find(|(_, node)| {
                        if label == "Theme menu" {
                            node.role() == egui::accesskit::Role::ComboBox
                                && node.label() == Some("Theme")
                        } else {
                            node.label() == Some(label)
                        }
                    })
                    .and_then(|(_, node)| node.bounds())
                    .unwrap_or_else(|| panic!("{label:?} button is shown"));
                let at = egui::pos2(
                    ((bounds.x0 + bounds.x1) / 2.0) as f32,
                    ((bounds.y0 + bounds.y1) / 2.0) as f32,
                );
                let button = |pressed| egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                draw(
                    app,
                    vec![egui::Event::PointerMoved(at), button(true)],
                    system_theme,
                );
                draw(app, vec![button(false)], system_theme)
            };

        // Dark -> Light while OS reports Dark.
        // The toggle is in the Settings menu.
        click_button(&mut app, "Settings", egui::Theme::Dark);
        // Open the theme menu, then choose.
        click_button(&mut app, "Theme menu", egui::Theme::Dark);
        let clicked_to_light = click_button(&mut app, "Light theme", egui::Theme::Dark);
        assert_eq!(app.theme, ThemeMode::Light);
        assert_eq!(
            clicked_to_light.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            std::time::Duration::ZERO,
            "switching to light theme must request an immediate repaint"
        );
        let light_frame = draw(&mut app, vec![], egui::Theme::Dark);
        assert!(
            ctx.repaint_causes()
                .iter()
                .any(|c| c.file.ends_with("app.rs")),
            "the theme switch itself must request a repaint"
        );
        assert!(!ctx.global_style().visuals.dark_mode);
        assert!(has_fill(&light_frame, Palette::light().panel));
        assert!(has_fill(&light_frame, Palette::light().window));

        // Light -> Dark while OS reports Light.
        click_button(&mut app, "Settings", egui::Theme::Light);
        click_button(&mut app, "Theme menu", egui::Theme::Light);
        let clicked_to_dark = click_button(&mut app, "Dark theme", egui::Theme::Light);
        assert_eq!(app.theme, ThemeMode::Dark);
        assert_eq!(
            clicked_to_dark.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            std::time::Duration::ZERO,
            "switching to dark theme must request an immediate repaint"
        );
        let dark_frame = draw(&mut app, vec![], egui::Theme::Light);
        assert!(
            ctx.repaint_causes()
                .iter()
                .any(|c| c.file.ends_with("app.rs")),
            "the theme switch itself must request a repaint"
        );
        assert!(ctx.global_style().visuals.dark_mode);
        assert!(has_fill(&dark_frame, Palette::dark().panel));
        assert!(has_fill(&dark_frame, Palette::dark().window));
    }

    #[test]
    fn the_theme_menu_keeps_its_id_when_its_row_stacks() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline("offline"));
        app.apply(Action::Open(Page::Settings));
        let menu_at = |app: &mut App, width: f32| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 600.0),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            let tree = output.platform_output.accesskit_update.expect("accesskit");
            let (id, node) = tree
                .nodes
                .iter()
                .find(|(_, n)| {
                    n.role() == egui::accesskit::Role::ComboBox && n.label() == Some("Theme")
                })
                .expect("theme menu shown");
            (
                *id,
                node.bounds().expect("placed").x1 - node.bounds().unwrap().x0,
            )
        };
        menu_at(&mut app, 1300.0);
        let (wide, _) = menu_at(&mut app, 1300.0);
        app.apply(Action::ToggleQueue);
        menu_at(&mut app, 760.0);
        let (narrow, width) = menu_at(&mut app, 760.0);
        assert!(width <= 200.5, "stacked at its own width, got {width}");
        assert_eq!(wide, narrow, "focus follows the menu across layouts");
    }

    #[test]
    fn the_settings_page_opens_from_the_keyboard_and_applies_theme() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline("offline"));
        theme::apply(&ctx, &app.palette);
        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 760.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            output
                .platform_output
                .accesskit_update
                .expect("accesskit is on")
        };
        let key_tap = |key| {
            vec![
                egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: false,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };
        let node = |tree: &egui::accesskit::TreeUpdate, label: &str| {
            tree.nodes
                .iter()
                .find(|(_, node)| node.label() == Some(label))
                .map(|(id, node)| (*id, node.clone()))
        };

        let tree = draw(&mut app, vec![]);
        let (settings, _) = node(&tree, "Settings").expect("Settings is shown");
        assert!(
            node(&tree, "Light theme").is_none(),
            "Settings page is not open on Home"
        );

        // Focus Settings and press Enter: opens Page::Settings in the main view.
        draw(
            &mut app,
            vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Focus,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: settings,
                    data: None,
                },
            )],
        );
        draw(&mut app, key_tap(egui::Key::Enter));
        let tree = draw(&mut app, vec![]);
        assert_eq!(app.page, Page::Settings);
        assert!(node(&tree, "Stable").is_some());
        assert!(node(&tree, "Nightly").is_some());

        // Focus the theme menu and press Enter to open it.
        let (menu, _) = tree
            .nodes
            .iter()
            .find(|(_, n)| {
                n.role() == egui::accesskit::Role::ComboBox && n.label() == Some("Theme")
            })
            .map(|(id, n)| (*id, n.clone()))
            .expect("theme menu shown on Settings");
        assert_eq!(
            tree.nodes
                .iter()
                .find(|(id, _)| *id == menu)
                .and_then(|(_, n)| n.label()),
            Some("Theme"),
            "named for screen readers"
        );
        draw(
            &mut app,
            vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Focus,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: menu,
                    data: None,
                },
            )],
        );
        draw(&mut app, key_tap(egui::Key::Enter));
        let tree = draw(&mut app, vec![]);
        let (graphite, _) = node(&tree, "Graphite theme").expect("theme choices in the open menu");

        // Focus Graphite theme and press Enter: applies the theme.
        draw(
            &mut app,
            vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Focus,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: graphite,
                    data: None,
                },
            )],
        );
        draw(&mut app, key_tap(egui::Key::Enter));
        assert_eq!(
            app.theme,
            ThemeMode::Graphite,
            "Enter applies the focused theme on Settings"
        );
    }

    // These tests send separate taps. Without a release egui treats every
    // subsequent Enter as auto-repeat, even across unrelated frames.
    fn release_enter_after_tap(mut events: Vec<egui::Event>) -> Vec<egui::Event> {
        if let Some(modifiers) = events.iter().find_map(|event| match event {
            egui::Event::Key {
                key: egui::Key::Enter,
                pressed: true,
                modifiers,
                ..
            } => Some(*modifiers),
            _ => None,
        }) {
            events.push(egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: false,
                repeat: false,
                modifiers,
            });
        }
        events
    }

    #[test]
    fn keyboard_shortcuts_navigate_focus_search_and_respect_text_editing() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline("offline"));
        theme::apply(&ctx, &app.palette);

        let key_press = |modifiers: egui::Modifiers, key: egui::Key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        // The clock advances so animations (a shelf's scroll bar fading in)
        // finish, as they do in the running app.
        let now = std::cell::Cell::new(0.0_f64);
        let frame = |events: Vec<egui::Event>| {
            now.set(now.get() + 0.5);
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                time: Some(now.get()),
                events: release_enter_after_tap(events),
                ..Default::default()
            }
        };
        let draw = |app: &mut App, events| {
            let mut output = ctx.run_ui(frame(events), |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            output
        };

        // Initial layout frame on Home.
        draw(&mut app, vec![]);
        assert_eq!(app.page, Page::Home);

        // Shift+/ (`?`) must NOT open Search.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::SHIFT, egui::Key::Slash)],
        );
        assert_eq!(app.page, Page::Home);

        // Plain `/` opens Search, focuses the field on the same frame, drops
        // the trigger `/`, and keeps text typed right after it in the same frame.
        draw(
            &mut app,
            vec![
                key_press(egui::Modifiers::NONE, egui::Key::Slash),
                egui::Event::Text("/".into()),
                egui::Event::Text("r".into()),
            ],
        );
        assert_eq!(app.page, Page::Search);
        assert!(ctx.text_edit_focused(), "search field should be focused");
        assert_eq!(
            app.search.typed, "r",
            "trigger `/` must not leak and same-frame text must not be dropped"
        );

        // While editing text, `/` types normally and Alt+Left does NOT go back.
        draw(
            &mut app,
            vec![
                key_press(egui::Modifiers::NONE, egui::Key::Slash),
                egui::Event::Text("/".into()),
                key_press(egui::Modifiers::ALT, egui::Key::ArrowLeft),
            ],
        );
        assert_eq!(app.page, Page::Search);
        assert_eq!(app.search.typed, "r/");

        // Cmd+3 opens Library even while editing text, and Cmd+[ / Cmd+] move
        // through history.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num3)],
        );
        assert_eq!(app.page, Page::Library);
        assert!(!ctx.text_edit_focused());

        // Alt+Left goes back to Search, Alt+Right goes forward to Library.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::ALT, egui::Key::ArrowLeft)],
        );
        assert_eq!(app.page, Page::Search);
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::ALT, egui::Key::ArrowRight)],
        );
        assert_eq!(app.page, Page::Library);

        // Multiple shortcuts in one frame run in event order without collapsing:
        // two rapid Back presses move from Library -> Search -> Home.
        draw(
            &mut app,
            vec![
                key_press(egui::Modifiers::COMMAND, egui::Key::OpenBracket),
                key_press(egui::Modifiers::COMMAND, egui::Key::OpenBracket),
            ],
        );
        assert_eq!(app.page, Page::Home);

        // Cmd+] moves forward, and Cmd+3 followed by Cmd+1 in one frame ends on
        // Home rather than reordering 1 before 3.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::CloseBracket)],
        );
        assert_eq!(app.page, Page::Search);
        draw(
            &mut app,
            vec![
                key_press(egui::Modifiers::COMMAND, egui::Key::Num3),
                key_press(egui::Modifiers::COMMAND, egui::Key::Num1),
            ],
        );
        assert_eq!(app.page, Page::Home);

        // Cmd+Ctrl+F (macOS fullscreen) must NOT open Search.
        draw(
            &mut app,
            vec![key_press(
                egui::Modifiers::MAC_CMD | egui::Modifiers::COMMAND | egui::Modifiers::CTRL,
                egui::Key::F,
            )],
        );
        assert_eq!(app.page, Page::Home);

        // Cmd+K opens Search, and text arriving on the immediately following
        // frame (with no intervening empty frame) is not dropped.
        app.search.typed.clear();
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::K)],
        );
        assert_eq!(app.page, Page::Search);
        assert!(ctx.text_edit_focused());
        draw(&mut app, vec![egui::Event::Text("a".into())]);
        assert_eq!(app.search.typed, "a");

        // Opening Search via a post-draw action (like clicking the sidebar)
        // also accepts text on the very first Search frame.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num1)],
        );
        assert_eq!(app.page, Page::Home);
        app.actions.push(Action::Open(Page::Search));
        app.apply_actions();
        draw(&mut app, vec![egui::Event::Text("b".into())]);
        assert_eq!(app.search.typed, "ab");

        // From Home, earlier keys/text before Cmd+K in the same frame (such as
        // Enter or stray printable text) must NOT leak into Search, while text
        // after Cmd+K is kept.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num1)],
        );
        assert_eq!(app.page, Page::Home);
        app.search.typed.clear();
        draw(
            &mut app,
            vec![
                key_press(egui::Modifiers::NONE, egui::Key::Enter),
                egui::Event::Text("x".into()),
                key_press(egui::Modifiers::COMMAND, egui::Key::K),
                egui::Event::Text("z".into()),
            ],
        );
        assert_eq!(app.page, Page::Search);
        assert!(ctx.text_edit_focused());
        assert_eq!(
            app.search.typed, "z",
            "pre-shortcut Enter and text must not leak into the newly focused search field"
        );
        assert!(
            app.search.query.is_empty(),
            "pre-shortcut Enter must not submit a search"
        );

        // From a focused Search field, Cmd+[ followed by `/` in one frame goes
        // back (clearing focus) and lets `/` reopen Search, matching separate
        // frames. Mouse Extra1 followed by `/` behaves the same way.
        draw(
            &mut app,
            vec![
                key_press(egui::Modifiers::COMMAND, egui::Key::OpenBracket),
                key_press(egui::Modifiers::NONE, egui::Key::Slash),
                egui::Event::Text("/".into()),
                egui::Event::Text("m".into()),
            ],
        );
        assert_eq!(app.page, Page::Search);
        assert!(ctx.text_edit_focused());
        assert_eq!(app.search.typed, "zm");

        // From focused Search, text typed BEFORE `Cmd+[` is preserved when `/`
        // refocuses Search in the same frame, while text typed while unfocused
        // on Home (`x`) is dropped.
        app.search.typed.clear();
        draw(
            &mut app,
            vec![
                egui::Event::Text("a".into()),
                key_press(egui::Modifiers::COMMAND, egui::Key::OpenBracket),
                egui::Event::Text("x".into()),
                key_press(egui::Modifiers::NONE, egui::Key::Slash),
                egui::Event::Text("/".into()),
                egui::Event::Text("b".into()),
            ],
        );
        assert_eq!(app.page, Page::Search);
        assert!(ctx.text_edit_focused());
        assert_eq!(app.search.typed, "ab");

        // A same-frame history round trip preserves text typed BEFORE `Cmd+[`,
        // drops text and Enter pressed on Home, leaves Search unfocused, and
        // does not submit the draft.
        app.search.typed.clear();
        draw(
            &mut app,
            vec![
                egui::Event::Text("a".into()),
                key_press(egui::Modifiers::COMMAND, egui::Key::OpenBracket),
                egui::Event::Text("x".into()),
                key_press(egui::Modifiers::NONE, egui::Key::Enter),
                key_press(egui::Modifiers::COMMAND, egui::Key::CloseBracket),
            ],
        );
        assert_eq!(app.page, Page::Search);
        assert!(
            !ctx.text_edit_focused(),
            "returning to Search via history must not keep focus"
        );
        assert_eq!(
            app.search.typed, "a",
            "text typed before Back is kept and text typed on Home is dropped"
        );
        assert!(
            app.search.query.is_empty(),
            "Enter pressed on Home must not submit Search"
        );

        // Pressing Enter on the very next frame while Search is still unfocused
        // must NOT submit the draft either.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::NONE, egui::Key::Enter)],
        );
        assert!(
            app.search.query.is_empty(),
            "unfocused Enter on the next frame must not submit Search"
        );

        // From Home, Cmd+K -> type `a` -> Cmd+[ -> Cmd+] in one frame preserves
        // `a` typed while focused and ends on unfocused Search.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num1)],
        );
        assert_eq!(app.page, Page::Home);
        app.search.typed.clear();
        draw(
            &mut app,
            vec![
                key_press(egui::Modifiers::COMMAND, egui::Key::K),
                egui::Event::Text("a".into()),
                key_press(egui::Modifiers::COMMAND, egui::Key::OpenBracket),
                key_press(egui::Modifiers::COMMAND, egui::Key::CloseBracket),
            ],
        );
        assert_eq!(app.page, Page::Search);
        assert!(!ctx.text_edit_focused());
        assert_eq!(
            app.search.typed, "a",
            "text entered after Search gained focus must survive a same-frame history round trip"
        );

        // From Home, Cmd+K -> type `a` -> Enter in one frame submits `a`.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num1)],
        );
        assert_eq!(app.page, Page::Home);
        app.search.typed.clear();
        app.search.query.clear();
        draw(
            &mut app,
            vec![
                key_press(egui::Modifiers::COMMAND, egui::Key::K),
                egui::Event::Text("a".into()),
                key_press(egui::Modifiers::NONE, egui::Key::Enter),
            ],
        );
        assert_eq!(app.page, Page::Search);
        assert_eq!(
            app.search.query, "a",
            "same-frame Cmd+K + text + Enter must submit the query"
        );
        app.search.query.clear();

        // Typing into focused Search and pressing Cmd+1 in the same frame
        // preserves the new text, lands on Home unfocused, and drops any text
        // typed after Cmd+1.
        app.search.typed.clear();
        draw(
            &mut app,
            vec![
                key_press(egui::Modifiers::COMMAND, egui::Key::F),
                egui::Event::Text("old".into()),
            ],
        );
        assert!(ctx.text_edit_focused());
        assert_eq!(app.search.typed, "old");
        draw(
            &mut app,
            vec![
                egui::Event::Text("!".into()),
                key_press(egui::Modifiers::COMMAND, egui::Key::Num1),
                egui::Event::Text("x".into()),
            ],
        );
        assert_eq!(app.page, Page::Home);
        assert!(!ctx.text_edit_focused());
        assert_eq!(
            app.search.typed, "old!",
            "text typed into focused Search before Cmd+1 must be preserved"
        );

        // From Home, Cmd+K -> type `hi` -> Cmd+1 in one frame also preserves
        // `hi` and ends on unfocused Home.
        app.search.typed.clear();
        draw(
            &mut app,
            vec![
                key_press(egui::Modifiers::COMMAND, egui::Key::K),
                egui::Event::Text("hi".into()),
                key_press(egui::Modifiers::COMMAND, egui::Key::Num1),
            ],
        );
        assert_eq!(app.page, Page::Home);
        assert!(!ctx.text_edit_focused());
        assert_eq!(app.search.typed, "hi");

        // Opening Search via a post-draw action (like clicking the sidebar)
        // followed on the very next frame by `Text("h")` and `Cmd+1` preserves
        // `h` before switching to Home.
        app.search.typed.clear();
        app.actions.push(Action::Open(Page::Search));
        app.apply_actions();
        draw(
            &mut app,
            vec![
                egui::Event::Text("h".into()),
                key_press(egui::Modifiers::COMMAND, egui::Key::Num1),
            ],
        );
        assert_eq!(app.page, Page::Home);
        assert!(!ctx.text_edit_focused());
        assert_eq!(
            app.search.typed, "h",
            "first-frame text after opening Search from the sidebar must survive Cmd+1"
        );

        // With Search focused, typing `!`, pressing Cmd+1, and clicking Library
        // in the sidebar on the same frame keeps `!` and lets the later click
        // win over the deferred Cmd+1.
        app.search.typed.clear();
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::F)],
        );
        assert!(ctx.text_edit_focused());
        let drawn = draw(&mut app, vec![]);
        let tree = drawn
            .platform_output
            .accesskit_update
            .expect("accesskit is on");
        let node_info = |label: &str| {
            let (id, node) = tree
                .nodes
                .iter()
                .find(|(_, node)| node.label() == Some(label))
                .unwrap_or_else(|| panic!("{label:?} sidebar button is shown"));
            let bounds = node.bounds().expect("sidebar button has bounds");
            let center = egui::pos2(
                ((bounds.x0 + bounds.x1) / 2.0) as f32,
                ((bounds.y0 + bounds.y1) / 2.0) as f32,
            );
            (*id, center)
        };
        let (library_id, library_pos) = node_info("Library");
        let (_, search_pos) = node_info("Search");
        draw(
            &mut app,
            vec![
                egui::Event::Text("!".into()),
                key_press(egui::Modifiers::COMMAND, egui::Key::Num1),
                egui::Event::PointerMoved(library_pos),
                egui::Event::PointerButton {
                    pos: library_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: library_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert_eq!(
            app.page,
            Page::Library,
            "a sidebar click later in the frame must win over deferred Cmd+1"
        );
        assert_eq!(app.search.typed, "!");

        // Same with clicking the currently-active Search sidebar button after
        // `[Text("!"), Cmd+1]`: keeps `!` and stays on Search instead of Home.
        app.search.typed.clear();
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::F)],
        );
        assert!(ctx.text_edit_focused());
        draw(
            &mut app,
            vec![
                egui::Event::Text("!".into()),
                key_press(egui::Modifiers::COMMAND, egui::Key::Num1),
                egui::Event::PointerMoved(search_pos),
                egui::Event::PointerButton {
                    pos: search_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: search_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert_eq!(
            app.page,
            Page::Search,
            "clicking Search after deferred Cmd+1 must keep Search active"
        );
        assert_eq!(app.search.typed, "!");

        // AccessKit activation of Library after `[Text("!"), Cmd+1]` also wins
        // over the earlier deferred Cmd+1.
        app.search.typed.clear();
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::F)],
        );
        assert!(ctx.text_edit_focused());
        draw(
            &mut app,
            vec![
                egui::Event::Text("!".into()),
                key_press(egui::Modifiers::COMMAND, egui::Key::Num1),
                egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: library_id,
                    data: None,
                }),
            ],
        );
        assert_eq!(
            app.page,
            Page::Library,
            "a later AccessKit activation must win over deferred Cmd+1"
        );
        assert_eq!(app.search.typed, "!");

        // Reversed order: typing `!`, clicking Library, and then pressing Cmd+1
        // in the same frame keeps `!` and lets the later Cmd+1 win over Library.
        app.search.typed.clear();
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::F)],
        );
        assert!(ctx.text_edit_focused());
        draw(
            &mut app,
            vec![
                egui::Event::Text("!".into()),
                egui::Event::PointerMoved(library_pos),
                egui::Event::PointerButton {
                    pos: library_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: library_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
                key_press(egui::Modifiers::COMMAND, egui::Key::Num1),
                // An orphan primary release after Cmd+1 (e.g. a secondary touch
                // lifting with no preceding press) must not reorder the click.
                egui::Event::PointerButton {
                    pos: library_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert_eq!(
            app.page,
            Page::Home,
            "a later Cmd+1 must win over an earlier sidebar click even with an orphan release"
        );
        assert!(!ctx.text_edit_focused());
        assert_eq!(app.search.typed, "!");

        // Without focused search text, clicking Library and then pressing Cmd+2
        // in the same frame lets the later Cmd+2 win over Library.
        draw(
            &mut app,
            vec![
                egui::Event::PointerMoved(library_pos),
                egui::Event::PointerButton {
                    pos: library_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: library_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
                key_press(egui::Modifiers::COMMAND, egui::Key::Num2),
            ],
        );
        assert_eq!(
            app.page,
            Page::Search,
            "a later Cmd+2 must win over an earlier sidebar click even without focused text"
        );

        // Same with text typed right after Cmd+2 in the same frame: Search wins,
        // Library is in Back history, and the typed text is delivered on the
        // immediate repaint frame.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num1)],
        );
        assert_eq!(app.page, Page::Home);
        app.search.typed.clear();
        draw(
            &mut app,
            vec![
                egui::Event::PointerMoved(library_pos),
                egui::Event::PointerButton {
                    pos: library_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: library_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
                key_press(egui::Modifiers::COMMAND, egui::Key::Num2),
                egui::Event::Text("q".into()),
            ],
        );
        assert_eq!(app.page, Page::Search);
        assert_eq!(app.back.last(), Some(&Page::Library));
        // Repaint frame processes the queued post-click Search text.
        draw(&mut app, vec![]);
        assert_eq!(app.search.typed, "q");

        // From Home, clicking Search and typing `/` in the same frame opens
        // Search and keeps `/` as typed query text (not consumed as a shortcut).
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num1)],
        );
        assert_eq!(app.page, Page::Home);
        app.search.typed.clear();
        draw(
            &mut app,
            vec![
                egui::Event::PointerMoved(search_pos),
                egui::Event::PointerButton {
                    pos: search_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: search_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
                key_press(egui::Modifiers::NONE, egui::Key::Slash),
                egui::Event::Text("/".into()),
            ],
        );
        assert_eq!(app.page, Page::Search);
        draw(&mut app, vec![]);
        assert_eq!(
            app.search.typed, "/",
            "`/` typed right after clicking Search in the same frame must not be dropped"
        );

        // From Home with an existing Search draft, `[Click(Search), Cmd+A,
        // Text("x")]` in one frame preserves Select All alongside `x` so the
        // existing draft is replaced instead of appended to.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num1)],
        );
        assert_eq!(app.page, Page::Home);
        app.search.typed = "draft".into();
        draw(
            &mut app,
            vec![
                egui::Event::PointerMoved(search_pos),
                egui::Event::PointerButton {
                    pos: search_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: search_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
                key_press(egui::Modifiers::COMMAND, egui::Key::A),
                egui::Event::Text("x".into()),
            ],
        );
        assert_eq!(app.page, Page::Search);
        draw(&mut app, vec![]);
        assert_eq!(
            app.search.typed, "x",
            "Cmd+A after clicking Search must select and replace the existing draft"
        );

        // From Home, `[click Library, Cmd+2, Text("q"), Cmd+1]` followed on the
        // repaint frame by `Cmd+2`: the older carried `Cmd+1` runs BEFORE the
        // newer `Cmd+2`, so Search ends active with `q` preserved.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num1)],
        );
        assert_eq!(app.page, Page::Home);
        app.search.typed.clear();
        draw(
            &mut app,
            vec![
                egui::Event::PointerMoved(library_pos),
                egui::Event::PointerButton {
                    pos: library_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: library_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
                key_press(egui::Modifiers::COMMAND, egui::Key::Num2),
                egui::Event::Text("q".into()),
                key_press(egui::Modifiers::COMMAND, egui::Key::Num1),
            ],
        );
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num2)],
        );
        assert_eq!(
            app.page,
            Page::Search,
            "a newer Cmd+2 on the repaint frame must win over the carried Cmd+1"
        );
        assert_eq!(app.search.typed, "q");

        // Same carried leave followed on the repaint frame by `/` AND an
        // AccessKit click on the theme toggle: the carried Cmd+1 leaves Search
        // first, then `/` reopens Search with `q` preserved (not `q/`) and the
        // theme toggle still applies.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num1)],
        );
        assert_eq!(app.page, Page::Home);
        app.search.typed.clear();
        let queue_before_carried_click = app.queue_open;
        let queue_id_for_carried = draw(&mut app, vec![])
            .platform_output
            .accesskit_update
            .expect("accesskit is on")
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Queue"))
            .map(|(id, _)| *id)
            .expect("Queue toggle is shown");
        draw(
            &mut app,
            vec![
                egui::Event::PointerMoved(library_pos),
                egui::Event::PointerButton {
                    pos: library_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: library_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
                key_press(egui::Modifiers::COMMAND, egui::Key::Num2),
                egui::Event::Text("q".into()),
                key_press(egui::Modifiers::COMMAND, egui::Key::Num1),
            ],
        );
        draw(
            &mut app,
            vec![
                key_press(egui::Modifiers::NONE, egui::Key::Slash),
                egui::Event::Text("/".into()),
                egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: queue_id_for_carried,
                    data: None,
                }),
            ],
        );
        assert_eq!(
            app.page,
            Page::Search,
            "`/` after a carried Cmd+1 must reopen Search even when the repaint frame also clicks"
        );
        assert_eq!(
            app.search.typed, "q",
            "`/` after a carried Cmd+1 must not type `/` into the Search draft"
        );
        assert_ne!(app.queue_open, queue_before_carried_click);
        // Close Queue so subsequent sections start cleanly.
        app.queue_open = false;
        draw(&mut app, vec![]);

        // With the Library button focused on Home, an AccessKit click on the
        // Queue toggle followed by Enter in the same frame toggles the Queue
        // AND replays Enter to activate the focused Library button.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num1)],
        );
        assert_eq!(app.page, Page::Home);
        let initial_queue_open = app.queue_open;
        let home_tree = draw(&mut app, vec![])
            .platform_output
            .accesskit_update
            .expect("accesskit is on");
        let queue_toggle_id = home_tree
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Queue"))
            .map(|(id, _)| *id)
            .expect("Queue toggle is shown");
        // Focus the Library sidebar button via AccessKit, then send AccessKit
        // Click(Queue) + Enter in the same frame.
        draw(
            &mut app,
            vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Focus,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: library_id,
                    data: None,
                },
            )],
        );
        draw(
            &mut app,
            vec![
                egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: queue_toggle_id,
                    data: None,
                }),
                key_press(egui::Modifiers::NONE, egui::Key::Enter),
                egui::Event::Text("x".into()),
            ],
        );
        assert_ne!(
            app.queue_open, initial_queue_open,
            "Queue toggle must still apply"
        );
        assert_eq!(
            app.page,
            Page::Library,
            "Enter after an AccessKit click must activate the focused button even when Text follows"
        );

        // `Shift+Enter` and `Backspace, Enter` after an AccessKit theme click
        // must also activate the focused Library button.
        for extra_events in [
            vec![key_press(egui::Modifiers::SHIFT, egui::Key::Enter)],
            vec![
                key_press(egui::Modifiers::NONE, egui::Key::Backspace),
                key_press(egui::Modifiers::NONE, egui::Key::Enter),
            ],
        ] {
            draw(
                &mut app,
                vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num1)],
            );
            assert_eq!(app.page, Page::Home);
            let toggle_id = draw(&mut app, vec![])
                .platform_output
                .accesskit_update
                .expect("accesskit is on")
                .nodes
                .iter()
                .find(|(_, node)| node.label() == Some("Queue"))
                .map(|(id, _)| *id)
                .expect("Queue toggle is shown");
            draw(
                &mut app,
                vec![egui::Event::AccessKitActionRequest(
                    egui::accesskit::ActionRequest {
                        action: egui::accesskit::Action::Focus,
                        target_tree: egui::accesskit::TreeId::ROOT,
                        target_node: library_id,
                        data: None,
                    },
                )],
            );
            let queue_before = app.queue_open;
            let mut events = vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: toggle_id,
                    data: None,
                },
            )];
            events.extend(extra_events);
            draw(&mut app, events);
            assert_ne!(app.queue_open, queue_before);
            assert_eq!(
                app.page,
                Page::Library,
                "Shift+Enter and Backspace+Enter after an AccessKit click must activate Library"
            );
        }

        // Same `[AccessKit Click(Queue), Enter]` with Library focused,
        // followed on the next frame by `[Cmd+1, AccessKit Click(Queue)]`:
        // Enter runs on frame 1, then frame 2 ends on Home with Queue toggled.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num1)],
        );
        assert_eq!(app.page, Page::Home);
        let queue_id_f1 = draw(&mut app, vec![])
            .platform_output
            .accesskit_update
            .expect("accesskit is on")
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Queue"))
            .map(|(id, _)| *id)
            .expect("Queue toggle is shown");
        draw(
            &mut app,
            vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Focus,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: library_id,
                    data: None,
                },
            )],
        );
        draw(
            &mut app,
            vec![
                egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: queue_id_f1,
                    data: None,
                }),
                key_press(egui::Modifiers::NONE, egui::Key::Enter),
            ],
        );
        assert_eq!(app.page, Page::Library);
        let queue_before_f2 = app.queue_open;
        let queue_id_f2 = draw(&mut app, vec![])
            .platform_output
            .accesskit_update
            .expect("accesskit is on")
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Queue"))
            .map(|(id, _)| *id)
            .expect("Queue toggle is shown");
        draw(
            &mut app,
            vec![
                key_press(egui::Modifiers::COMMAND, egui::Key::Num1),
                egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: queue_id_f2,
                    data: None,
                }),
            ],
        );
        assert_eq!(
            app.page,
            Page::Home,
            "Cmd+1 + Queue click on the next frame must end on Home"
        );
        assert_ne!(app.queue_open, queue_before_f2);

        // From Home with an empty draft, `[Queue click, Cmd+2, Text("q")]`
        // followed on the repaint frame by `[Text("x"), AccessKit Click(Library)]`
        // appends `x` before leaving for Library, keeping `qx` in the draft.
        app.search.typed.clear();
        let next_queue_id = draw(&mut app, vec![])
            .platform_output
            .accesskit_update
            .expect("accesskit is on")
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Queue"))
            .map(|(id, _)| *id)
            .expect("Queue toggle is shown");
        draw(
            &mut app,
            vec![
                egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: next_queue_id,
                    data: None,
                }),
                key_press(egui::Modifiers::COMMAND, egui::Key::Num2),
                egui::Event::Text("q".into()),
            ],
        );
        assert_eq!(app.page, Page::Search);
        draw(
            &mut app,
            vec![
                egui::Event::Text("x".into()),
                egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: library_id,
                    data: None,
                }),
            ],
        );
        assert_eq!(app.page, Page::Library);
        assert_eq!(
            app.search.typed, "qx",
            "typing before a click on the repaint frame must preserve both q and x"
        );

        // On Search with the Library sidebar button focused (not the search
        // field), `[AccessKit Click(theme), Enter]` toggles the theme and
        // activates Library on the same frame.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num2)],
        );
        assert_eq!(app.page, Page::Search);
        let search_tree = draw(&mut app, vec![])
            .platform_output
            .accesskit_update
            .expect("accesskit is on");
        let search_queue_id = search_tree
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Queue"))
            .map(|(id, _)| *id)
            .expect("Queue toggle is shown");
        let search_btn_id = search_tree
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Search"))
            .map(|(id, _)| *id)
            .expect("Search sidebar button is shown");
        draw(
            &mut app,
            vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Focus,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: library_id,
                    data: None,
                },
            )],
        );
        assert!(!ctx.text_edit_focused());
        let queue_before_search_enter = app.queue_open;
        draw(
            &mut app,
            vec![
                egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: search_queue_id,
                    data: None,
                }),
                key_press(egui::Modifiers::NONE, egui::Key::Enter),
            ],
        );
        assert_ne!(app.queue_open, queue_before_search_enter);
        assert_eq!(
            app.page,
            Page::Library,
            "Enter after a theme click must activate a focused sidebar button even while on Search"
        );

        // From Home with an empty draft, `[Cmd+2, AccessKit Click(Search),
        // Text("x")]` must not duplicate `x`, and `[Cmd+2, AccessKit
        // Click(Library), Text("x")]` must not leak `x` into Search.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num1)],
        );
        assert_eq!(app.page, Page::Home);
        app.search.typed.clear();
        draw(
            &mut app,
            vec![
                key_press(egui::Modifiers::COMMAND, egui::Key::Num2),
                egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: search_btn_id,
                    data: None,
                }),
                egui::Event::Text("x".into()),
            ],
        );
        assert_eq!(app.page, Page::Search);
        draw(&mut app, vec![]);
        assert_eq!(
            app.search.typed, "x",
            "Cmd+2 before a Search click must not duplicate post-click text"
        );

        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num1)],
        );
        assert_eq!(app.page, Page::Home);
        app.search.typed.clear();
        draw(
            &mut app,
            vec![
                key_press(egui::Modifiers::COMMAND, egui::Key::Num2),
                egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: library_id,
                    data: None,
                }),
                egui::Event::Text("x".into()),
            ],
        );
        assert_eq!(app.page, Page::Library);
        draw(&mut app, vec![]);
        assert!(
            app.search.typed.is_empty(),
            "text after clicking Library must not leak into Search opened earlier in the frame"
        );

        // From Home, `[Cmd+2, Text("a"), Cmd+1, AccessKit Click(Library),
        // Text("x")]` preserves `a`, keeps the Library click intact (never
        // truncated away), drops `x`, and ends on Library instead of Home.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num1)],
        );
        assert_eq!(app.page, Page::Home);
        app.search.typed.clear();
        draw(
            &mut app,
            vec![
                key_press(egui::Modifiers::COMMAND, egui::Key::Num2),
                egui::Event::Text("a".into()),
                key_press(egui::Modifiers::COMMAND, egui::Key::Num1),
                egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: library_id,
                    data: None,
                }),
                egui::Event::Text("x".into()),
            ],
        );
        assert_eq!(
            app.page,
            Page::Library,
            "removing mirrored post-click events must never delete the AccessKit click"
        );
        assert_eq!(app.search.typed, "a");

        // On Search with a nonempty draft and the Search sidebar button focused
        // (not the text field), `[AccessKit Click(theme), Enter]` toggles the
        // theme and focuses the search field without replaying Enter to submit
        // the existing draft.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num2)],
        );
        app.search.typed = "radiohead".into();
        app.search.query.clear();
        let toggle_id = draw(&mut app, vec![])
            .platform_output
            .accesskit_update
            .expect("accesskit is on")
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Queue"))
            .map(|(id, _)| *id)
            .expect("Queue toggle is shown");
        draw(
            &mut app,
            vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Focus,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: search_btn_id,
                    data: None,
                },
            )],
        );
        assert!(!ctx.text_edit_focused());
        let queue_before_submit_check = app.queue_open;
        draw(
            &mut app,
            vec![
                egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: toggle_id,
                    data: None,
                }),
                key_press(egui::Modifiers::NONE, egui::Key::Enter),
            ],
        );
        assert_ne!(app.queue_open, queue_before_submit_check);
        assert_eq!(app.page, Page::Search);
        // Repaint frame focuses the search field without submitting the draft.
        draw(&mut app, vec![]);
        assert!(ctx.text_edit_focused());
        assert!(
            app.search.query.is_empty(),
            "Enter that activated the Search sidebar button must not also submit the draft"
        );

        // With Library's Sign-in button focused, `[Cmd+1, AccessKit
        // Click(Search), Enter]` leaves Library before drawing (so the Sign-in
        // button does not draw or handle Enter); Enter must still be replayed
        // into Search and submit the draft.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num3)],
        );
        app.auth.status = AuthStatus::SignedOut;
        let lib_tree = draw(&mut app, vec![])
            .platform_output
            .accesskit_update
            .expect("accesskit is on");
        let sign_in_id = lib_tree
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Sign in with a code"))
            .map(|(id, _)| *id)
            .expect("Library Sign in with a code button is shown");
        draw(
            &mut app,
            vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Focus,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: sign_in_id,
                    data: None,
                },
            )],
        );
        app.search.typed = "radiohead".into();
        app.search.query.clear();
        draw(
            &mut app,
            vec![
                key_press(egui::Modifiers::COMMAND, egui::Key::Num1),
                egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: search_btn_id,
                    data: None,
                }),
                key_press(egui::Modifiers::NONE, egui::Key::Enter),
            ],
        );
        assert_eq!(app.page, Page::Search);
        draw(&mut app, vec![]);
        assert_eq!(
            app.search.query, "radiohead",
            "stale focus from a previous page must not drop a valid post-click Enter"
        );

        // Starting on Home with no focus, `[AccessKit Click(theme),
        // Focus(Search), Enter]` lets the Search sidebar button gain focus and
        // handle Enter during drawing; Enter must not ALSO replay to submit.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num1)],
        );
        if let Some(focused) = ctx.memory(|memory| memory.focused()) {
            ctx.memory_mut(|memory| memory.surrender_focus(focused));
        }
        app.search.typed = "radiohead".into();
        app.search.query.clear();
        let home_toggle_id = draw(&mut app, vec![])
            .platform_output
            .accesskit_update
            .expect("accesskit is on")
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Queue"))
            .map(|(id, _)| *id)
            .expect("Queue toggle is shown");
        assert!(ctx.memory(|memory| memory.focused()).is_none());
        let queue_before_focus_enter = app.queue_open;
        draw(
            &mut app,
            vec![
                egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: home_toggle_id,
                    data: None,
                }),
                egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Focus,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: search_btn_id,
                    data: None,
                }),
                key_press(egui::Modifiers::NONE, egui::Key::Enter),
            ],
        );
        assert_ne!(app.queue_open, queue_before_focus_enter);
        assert_eq!(app.page, Page::Search);
        draw(&mut app, vec![]);
        assert!(ctx.text_edit_focused());
        assert!(
            app.search.query.is_empty(),
            "Enter handled by a button focused in the same frame must not replay to submit Search"
        );

        // On Home with the Search sidebar button focused and an unsent draft,
        // releasing a pointer click on the theme toggle and pressing Enter in
        // the same frame toggles the theme and opens Search without also
        // replaying Enter to submit the draft (even though the pointer click
        // clears Search button focus after Enter activates it).
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num1)],
        );
        app.search.typed = "radiohead".into();
        app.search.query.clear();
        let ptr_tree = draw(&mut app, vec![])
            .platform_output
            .accesskit_update
            .expect("accesskit is on");
        let ptr_toggle_bounds = ptr_tree
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Queue"))
            .and_then(|(_, node)| node.bounds())
            .expect("Queue toggle is shown");
        let ptr_toggle_pos = egui::pos2(
            ((ptr_toggle_bounds.x0 + ptr_toggle_bounds.x1) / 2.0) as f32,
            ((ptr_toggle_bounds.y0 + ptr_toggle_bounds.y1) / 2.0) as f32,
        );
        let queue_before_ptr_enter = app.queue_open;
        draw(
            &mut app,
            vec![
                egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Focus,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: search_btn_id,
                    data: None,
                }),
                egui::Event::PointerMoved(ptr_toggle_pos),
                egui::Event::PointerButton {
                    pos: ptr_toggle_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: ptr_toggle_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
                key_press(egui::Modifiers::NONE, egui::Key::Enter),
            ],
        );
        assert_ne!(app.queue_open, queue_before_ptr_enter);
        assert_eq!(app.page, Page::Search);
        draw(&mut app, vec![]);
        assert!(ctx.text_edit_focused());
        assert!(
            app.search.query.is_empty(),
            "Enter that activated Search alongside a pointer Queue click must not submit the draft"
        );

        // Same with Space + `Text(" ")`: Space opens Search and its paired
        // `Text(" ")` must not be inserted into the Search draft.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num1)],
        );
        app.search.typed = "radiohead".into();
        let space_toggle_bounds = draw(&mut app, vec![])
            .platform_output
            .accesskit_update
            .expect("accesskit is on")
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Queue"))
            .and_then(|(_, node)| node.bounds())
            .expect("Queue toggle is shown");
        let space_toggle_pos = egui::pos2(
            ((space_toggle_bounds.x0 + space_toggle_bounds.x1) / 2.0) as f32,
            ((space_toggle_bounds.y0 + space_toggle_bounds.y1) / 2.0) as f32,
        );
        let queue_before_space = app.queue_open;
        draw(
            &mut app,
            vec![
                egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Focus,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: search_btn_id,
                    data: None,
                }),
                egui::Event::PointerMoved(space_toggle_pos),
                egui::Event::PointerButton {
                    pos: space_toggle_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: space_toggle_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
                key_press(egui::Modifiers::NONE, egui::Key::Space),
                egui::Event::Text(" ".into()),
            ],
        );
        assert_ne!(app.queue_open, queue_before_space);
        assert_eq!(app.page, Page::Search);
        draw(&mut app, vec![]);
        assert_eq!(
            app.search.typed, "radiohead",
            "Space activation paired with Text(\" \") must not edit the Search draft"
        );

        // A Space press that emits no text (such as Ctrl+Space) followed by
        // `Text("x") -> Text(" ")` must preserve the later standalone space.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num1)],
        );
        app.search.typed.clear();
        let ctrl_space_toggle_bounds = draw(&mut app, vec![])
            .platform_output
            .accesskit_update
            .expect("accesskit is on")
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Queue"))
            .and_then(|(_, node)| node.bounds())
            .expect("Queue toggle is shown");
        let ctrl_space_toggle_pos = egui::pos2(
            ((ctrl_space_toggle_bounds.x0 + ctrl_space_toggle_bounds.x1) / 2.0) as f32,
            ((ctrl_space_toggle_bounds.y0 + ctrl_space_toggle_bounds.y1) / 2.0) as f32,
        );
        draw(
            &mut app,
            vec![
                egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Focus,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: search_btn_id,
                    data: None,
                }),
                egui::Event::PointerMoved(ctrl_space_toggle_pos),
                egui::Event::PointerButton {
                    pos: ctrl_space_toggle_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: ctrl_space_toggle_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
                key_press(egui::Modifiers::CTRL, egui::Key::Space),
                egui::Event::Text("x".into()),
                egui::Event::Text(" ".into()),
            ],
        );
        assert_eq!(app.page, Page::Search);
        draw(&mut app, vec![]);
        assert_eq!(
            app.search.typed, "x ",
            "a Space press without paired text must not discard a later standalone space"
        );

        // Return to Home so the next section starts from a known page.
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::Num1)],
        );
        assert_eq!(app.page, Page::Home);

        // Refocus via Cmd+F, clear draft, and check same-frame Extra1 + `/`.
        app.search.typed.clear();
        draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::F)],
        );
        assert!(ctx.text_edit_focused());
        draw(
            &mut app,
            vec![
                egui::Event::PointerButton {
                    pos: egui::pos2(100.0, 100.0),
                    button: egui::PointerButton::Extra1,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                key_press(egui::Modifiers::NONE, egui::Key::Slash),
                egui::Event::Text("/".into()),
                egui::Event::Text("n".into()),
            ],
        );
        assert_eq!(app.page, Page::Search);
        assert!(ctx.text_edit_focused());
        assert_eq!(app.search.typed, "n");

        // Surrendering focus while on Search, then pressing Cmd+F refocuses the field.
        if let Some(focused) = ctx.memory(|memory| memory.focused()) {
            ctx.memory_mut(|memory| memory.surrender_focus(focused));
        }
        draw(&mut app, vec![]);
        assert!(!ctx.text_edit_focused());
        draw(
            &mut app,
            vec![
                key_press(egui::Modifiers::COMMAND, egui::Key::F),
                egui::Event::Text("c".into()),
            ],
        );
        assert!(ctx.text_edit_focused());
        assert_eq!(app.search.typed, "nc");

        // Mouse Extra1 / Extra2 navigate back and forward.
        draw(
            &mut app,
            vec![egui::Event::PointerButton {
                pos: egui::pos2(100.0, 100.0),
                button: egui::PointerButton::Extra1,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(app.page, Page::Home);
        draw(
            &mut app,
            vec![egui::Event::PointerButton {
                pos: egui::pos2(100.0, 100.0),
                button: egui::PointerButton::Extra2,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(app.page, Page::Search);

        // Idle frames settle with no scheduled repaint.
        draw(&mut app, vec![]);
        let settled = draw(&mut app, vec![]);
        assert_eq!(
            settled.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            std::time::Duration::MAX,
            "settled frame should not schedule idle repaints"
        );

        // Cmd+Shift+Q must NOT close the window; Cmd+W closes it.
        let shift_q = draw(
            &mut app,
            vec![key_press(
                egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                egui::Key::Q,
            )],
        );
        assert!(
            !shift_q.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .contains(&egui::ViewportCommand::Close)
        );
        let cmd_w = draw(
            &mut app,
            vec![key_press(egui::Modifiers::COMMAND, egui::Key::W)],
        );
        assert!(
            cmd_w.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .contains(&egui::ViewportCommand::Close)
        );
    }

    #[test]
    fn home_loads_drops_stale_answers_opens_details_and_settles_idle() {
        use crate::backend::HomeFeed;

        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline("offline"));
        theme::apply(&ctx, &app.palette);

        // The clock advances so animations (a shelf's scroll bar fading in)
        // finish, as they do in the running app.
        let now = std::cell::Cell::new(0.0_f64);
        let frame = |events: Vec<egui::Event>| {
            now.set(now.get() + 0.5);
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    // Tall enough for all three shelves of cards.
                    egui::vec2(900.0, 1000.0),
                )),
                time: Some(now.get()),
                events,
                ..Default::default()
            }
        };
        let draw = |app: &mut App, events| {
            let mut output = ctx.run_ui(frame(events), |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            output
        };

        // Starting a load enters Loading and settles with no idle repaints.
        app.load_home();
        assert_eq!(app.home.request, 1);
        assert_eq!(app.home.state, HomeLoad::Loading);
        let offline_err = app.backend.poll().expect("offline answer queued");
        draw(&mut app, vec![]);
        draw(&mut app, vec![]);
        let loading_settled = draw(&mut app, vec![]);
        assert_eq!(
            loading_settled.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            std::time::Duration::MAX,
            "Home loading state must cost 0% idle CPU"
        );

        // Apply the error, then click Retry (request 2).
        app.handle(offline_err);
        assert!(matches!(app.home.state, HomeLoad::Failed(_)));
        let retry_bounds = draw(&mut app, vec![])
            .platform_output
            .accesskit_update
            .expect("accesskit is on")
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Retry"))
            .and_then(|(_, node)| node.bounds())
            .expect("Retry button is shown");
        let retry_pos = egui::pos2(
            ((retry_bounds.x0 + retry_bounds.x1) / 2.0) as f32,
            ((retry_bounds.y0 + retry_bounds.y1) / 2.0) as f32,
        );
        draw(
            &mut app,
            vec![
                egui::Event::PointerMoved(retry_pos),
                egui::Event::PointerButton {
                    pos: retry_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: retry_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert_eq!(app.home.request, 2);
        assert_eq!(app.home.state, HomeLoad::Loading);
        let _ = app.backend.poll();

        // A stale response for request 1 is ignored.
        app.handle(Event::HomeLoaded {
            request: 1,
            result: Ok(HomeFeed::default()),
        });
        assert_eq!(app.home.state, HomeLoad::Loading);

        // Request 2 loads sections for albums, artists, and playlists.
        let feed = HomeFeed {
            new_releases: vec![Row {
                id: "MPREb_1".into(),
                title: "In Rainbows".into(),
                subtitle: "Radiohead · 2007".into(),
                length: None,
                duration_secs: None,
                artwork: None,
                artists: Vec::new(),
                album: None,
            }],
            top_artists: vec![Row {
                id: "UC_1".into(),
                title: "Radiohead".into(),
                subtitle: "10M monthly audience".into(),
                length: None,
                duration_secs: None,
                artwork: None,
                artists: Vec::new(),
                album: None,
            }],
            charts: vec![Row {
                id: "PL_1".into(),
                title: "Top 100 Songs".into(),
                subtitle: "YouTube Music".into(),
                length: None,
                duration_secs: None,
                artwork: None,
                artists: Vec::new(),
                album: None,
            }],
        };
        app.handle(Event::HomeLoaded {
            request: 2,
            result: Ok(feed),
        });
        assert!(matches!(app.home.state, HomeLoad::Loaded(_)));

        // Loaded Home settles with 0 scheduled repaints.
        draw(&mut app, vec![]);
        draw(&mut app, vec![]);
        let loaded_settled = draw(&mut app, vec![]);
        assert_eq!(
            loaded_settled.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            std::time::Duration::MAX,
            "loaded Home must settle with 0% idle CPU (causes: {:?})",
            ctx.repaint_causes()
        );

        // Clicking an album row opens its Album detail page, and going Back
        // returns to Home without refetching.
        let tree = loaded_settled
            .platform_output
            .accesskit_update
            .expect("accesskit is on");
        let click_label = |app: &mut App, needle: &str| {
            let bounds = tree
                .nodes
                .iter()
                .find(|(_, node)| node.label().is_some_and(|l| l.contains(needle)))
                .and_then(|(_, node)| node.bounds())
                .unwrap_or_else(|| panic!("{needle:?} row is shown"));
            let pos = egui::pos2(
                ((bounds.x0 + bounds.x1) / 2.0) as f32,
                ((bounds.y0 + bounds.y1) / 2.0) as f32,
            );
            draw(
                app,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        };
        click_label(&mut app, "In Rainbows");
        assert_eq!(
            app.page,
            Page::detail(DetailKind::Album, "MPREb_1".into(), "In Rainbows".into())
        );
        let _ = app.backend.poll();
        app.apply(Action::GoBack);
        assert_eq!(app.page, Page::Home);
        assert!(
            app.backend.poll().is_none(),
            "returning to Home must not refetch already-loaded sections"
        );
        draw(&mut app, vec![]);

        click_label(&mut app, "Top 100 Songs");
        assert_eq!(
            app.page,
            Page::detail(DetailKind::Playlist, "PL_1".into(), "Top 100 Songs".into())
        );
    }

    #[test]
    fn tabbing_into_a_lower_shelf_scrolls_the_focused_card_into_view() {
        use crate::backend::HomeFeed;

        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline("offline"));
        theme::apply(&ctx, &app.palette);
        let shelf = |prefix: &str| -> Vec<Row> {
            (1..=3)
                .map(|i| Row {
                    id: format!("{prefix}{i}"),
                    title: format!("{prefix} card {i}"),
                    subtitle: "Artist".into(),
                    length: None,
                    duration_secs: None,
                    artwork: None,
                    artists: Vec::new(),
                    album: None,
                })
                .collect()
        };
        app.home.state = HomeLoad::Loaded(HomeFeed {
            new_releases: shelf("Album"),
            top_artists: shelf("Artist"),
            charts: shelf("Chart"),
        });

        // A short window: only the first shelf fits.
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 420.0));
        let mut now = 0.0_f64;
        let mut draw = |app: &mut App, events: Vec<egui::Event>| {
            now += 0.5;
            let input = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(now),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            output
        };
        let tab = egui::Event::Key {
            key: egui::Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        draw(&mut app, vec![]);

        // Tab until a Charts card has focus, then let the scroll settle.
        let mut reached = false;
        for _ in 0..40 {
            draw(&mut app, vec![tab.clone()]);
            let mut out = draw(&mut app, vec![]);
            for _ in 0..4 {
                out = draw(&mut app, vec![]);
            }
            let tree = out
                .platform_output
                .accesskit_update
                .expect("accesskit is on");
            let focused = tree
                .nodes
                .iter()
                .find(|(id, _)| *id == tree.focus)
                .map(|(_, node)| node);
            if let Some(node) = focused
                && node.label().is_some_and(|l| l.starts_with("Chart card"))
            {
                let bounds = node.bounds().expect("card has bounds");
                assert!(
                    bounds.y0 >= 0.0 && bounds.y1 as f32 <= screen.bottom(),
                    "focused card must be on screen, got {bounds:?}"
                );
                reached = true;
                break;
            }
        }
        assert!(reached, "Tab reaches the Charts shelf");
    }

    #[test]
    fn the_transport_buttons_share_one_centre_line() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline("offline"));
        theme::apply(&ctx, &app.palette);
        let mut tree = None;
        for _ in 0..2 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1100.0, 700.0),
                    )),
                    ..Default::default()
                },
                |ui| app.draw_frame(ui),
            );
            out.textures_delta.clear();
            tree = out.platform_output.accesskit_update;
        }
        let tree = tree.expect("accesskit is on");
        let centre = |label: &str| {
            let b = tree
                .nodes
                .iter()
                .find(|(_, node)| node.label() == Some(label))
                .and_then(|(_, node)| node.bounds())
                .unwrap_or_else(|| panic!("{label} is shown"));
            ((b.y0 + b.y1) / 2.0, (b.x0 + b.x1) / 2.0)
        };
        let (prev, play, next) = (centre("Prev"), centre("Play"), centre("Next"));
        assert!((prev.0 - play.0).abs() < 0.5, "{prev:?} {play:?}");
        assert!((next.0 - play.0).abs() < 0.5, "{next:?} {play:?}");
        assert!(prev.1 < play.1 && play.1 < next.1);
    }

    #[test]
    fn scrolling_home_does_not_scroll_search_results() {
        use crate::backend::HomeFeed;

        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline("offline"));
        theme::apply(&ctx, &app.palette);

        let albums: Vec<Row> = (1..=20)
            .map(|i| Row {
                id: format!("A{i}"),
                title: if i == 1 {
                    "First Home Album".into()
                } else {
                    format!("Home Album {i}")
                },
                subtitle: "Artist".into(),
                length: None,
                duration_secs: None,
                artwork: None,
                artists: Vec::new(),
                album: None,
            })
            .collect();
        // Three shelves of cards, so Home is taller than the window.
        app.home.state = HomeLoad::Loaded(HomeFeed {
            new_releases: albums.clone(),
            top_artists: albums.clone(),
            charts: albums,
        });
        app.search.query = "radiohead".into();
        app.search.kind = Kind::Albums;
        let search_albums: Vec<Row> = (1..=20)
            .map(|i| Row {
                id: format!("SA{i}"),
                title: if i == 1 {
                    "First Search Album".into()
                } else {
                    format!("Search Album {i}")
                },
                subtitle: "Radiohead".into(),
                length: None,
                duration_secs: None,
                artwork: None,
                artists: Vec::new(),
                album: None,
            })
            .collect();
        app.search
            .results
            .insert(Kind::Albums, Results::Loaded(search_albums));

        let mut now = 0.0_f64;
        let mut draw = |app: &mut App, events: Vec<egui::Event>| {
            now += 0.05;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 480.0),
                )),
                time: Some(now),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            output
        };

        // Measure First Search Album's initial y position on Search.
        app.page = Page::Search;
        draw(&mut app, vec![]);
        let initial_search = draw(&mut app, vec![]);
        let search_top = |output: &egui::FullOutput| {
            output
                .platform_output
                .accesskit_update
                .clone()
                .map(ui::scrolled::in_window)
                .expect("accesskit is on")
                .nodes
                .iter()
                .find(|(_, node)| {
                    node.label()
                        .is_some_and(|l| l.contains("First Search Album"))
                })
                .and_then(|(_, node)| node.bounds())
                .expect("First Search Album is rendered")
                .y0
        };
        let initial_search_y = search_top(&initial_search);

        // Switch to Home and scroll well down the list.
        app.page = Page::Home;
        let home_initial = draw(&mut app, vec![]);
        let home_album_y0 = home_initial
            .platform_output
            .accesskit_update
            .map(ui::scrolled::in_window)
            .as_ref()
            .expect("accesskit is on")
            .nodes
            .iter()
            .find(|(_, node)| node.label().is_some_and(|l| l.contains("First Home Album")))
            .and_then(|(_, node)| node.bounds())
            .expect("First Home Album is shown")
            .y0;
        let over_home = egui::pos2(450.0, 240.0);
        draw(
            &mut app,
            vec![
                egui::Event::PointerMoved(over_home),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -320.0),
                    phase: egui::TouchPhase::Move,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        // Let Home finish applying the wheel delta before switching pages.
        let mut home_scrolled = draw(&mut app, vec![]);
        for _ in 0..8 {
            home_scrolled = draw(&mut app, vec![]);
        }
        let home_album_y1 = home_scrolled
            .platform_output
            .accesskit_update
            .map(ui::scrolled::in_window)
            .as_ref()
            .expect("accesskit is on")
            .nodes
            .iter()
            .find(|(_, node)| node.label().is_some_and(|l| l.contains("First Home Album")))
            .and_then(|(_, node)| node.bounds())
            .expect("First Home Album still exists")
            .y0;
        assert!(
            home_album_y1 < home_album_y0 - 100.0,
            "Home should have scrolled down"
        );

        // Reopen Search: Search Album 1 must still sit at its top position.
        app.page = Page::Search;
        draw(&mut app, vec![]);
        let reopened_search = draw(&mut app, vec![]);
        let reopened_search_y = search_top(&reopened_search);
        assert!(
            (reopened_search_y - initial_search_y).abs() < 1.0,
            "scrolling Home must not move Search's scroll position (was {initial_search_y}, now {reopened_search_y})"
        );
    }

    #[test]
    fn toggling_theme_persists_latest_choice_for_next_launch() {
        let dir =
            std::env::temp_dir().join(format!("yumu-app-settings-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("settings.json");

        {
            let backend = Backend::offline_with_settings_path("offline", path.clone());
            let loaded = Settings::load_from(&path);
            let mut app =
                App::with_settings(backend, PlayerController::noop(loaded.volume), loaded);
            assert_eq!(app.theme, ThemeMode::Dark);
            // Rapid theme changes coalesce off the UI thread and persist the final choice.
            app.apply(Action::SetTheme(ThemeMode::Light));
            app.apply(Action::SetTheme(ThemeMode::Dark));
            app.apply(Action::SetTheme(ThemeMode::Light));
            assert_eq!(app.theme, ThemeMode::Light);
            // Dropping App flushes the pending atomic write before exit.
        }

        let reloaded = Settings::load_from(&path);
        assert_eq!(reloaded.theme, ThemeMode::Light);
        let next_app = App::with_settings(
            Backend::offline("offline"),
            PlayerController::noop(reloaded.volume),
            reloaded,
        );
        assert_eq!(next_app.theme, ThemeMode::Light);
        assert_eq!(next_app.palette, Palette::light());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn visible_artwork_requests_deduplicate_upload_and_settle_idle() {
        use crate::backend::{ArtworkKey, DecodedImage, HomeFeed};
        use crate::ui::artwork::ArtStyle;

        let ctx = egui::Context::default();
        let mut app = App::new(Backend::offline("offline"));
        theme::apply(&ctx, &app.palette);

        let shared_url = "https://cdn.example/shared.jpg".to_string();
        let mut albums = vec![
            Row {
                id: "A1".into(),
                title: "First".into(),
                subtitle: "Artist".into(),
                length: None,
                duration_secs: None,
                artwork: Some(shared_url.clone()),
                artists: Vec::new(),
                album: None,
            },
            Row {
                id: "A2".into(),
                title: "Second".into(),
                subtitle: "Artist".into(),
                length: None,
                duration_secs: None,
                artwork: Some(shared_url.clone()),
                artists: Vec::new(),
                album: None,
            },
        ];
        for i in 3..=30 {
            albums.push(Row {
                id: format!("A{i}"),
                title: format!("Album {i}"),
                subtitle: "Artist".into(),
                length: None,
                duration_secs: None,
                artwork: Some(format!("https://cdn.example/offscreen-{i}.jpg")),
                artists: Vec::new(),
                album: None,
            });
        }
        app.home.state = HomeLoad::Loaded(HomeFeed {
            new_releases: albums,
            top_artists: vec![],
            charts: vec![],
        });

        let mut now = 0.0_f64;
        let mut draw = |app: &mut App| {
            now += 0.5;
            let input = egui::RawInput {
                time: Some(now),
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 320.0),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            output
        };

        // Frame 1 requests visible rows only (not row 30) and deduplicates shared_url.
        draw(&mut app);
        let mut events = Vec::new();
        while let Some(ev) = app.backend.poll() {
            events.push(ev);
        }
        let header_px = ArtStyle::HeaderSquare.target_px(ctx.pixels_per_point());
        let shared_key = ArtworkKey {
            url: shared_url,
            target_px: header_px,
        };
        let offscreen_key = ArtworkKey {
            url: "https://cdn.example/offscreen-30.jpg".into(),
            target_px: header_px,
        };
        assert_eq!(
            events
                .iter()
                .filter(|ev| matches!(ev, Event::ArtworkLoaded { key, .. } if key == &shared_key))
                .count(),
            1,
            "duplicate visible artwork URLs must trigger only one backend request"
        );
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, Event::ArtworkLoaded { key, .. } if key == &offscreen_key)),
            "off-screen rows must not request artwork before scrolling into view"
        );

        // Stage the shared cover with real decoded RGBA pixels (and mark the
        // other offline responses failed), then draw so the visible row
        // confirms and uploads the texture and settles to 0% idle CPU.
        for ev in events {
            if let Event::ArtworkLoaded {
                generation,
                key,
                image,
            } = ev
            {
                let payload = if key == shared_key {
                    Some(DecodedImage {
                        size: [4, 4],
                        rgba: vec![255; 64],
                        color: None,
                    })
                } else {
                    image
                };
                app.handle(Event::ArtworkLoaded {
                    generation,
                    key,
                    image: payload,
                });
            }
        }
        assert!(
            app.artwork.get(&shared_key).is_none(),
            "decoded artwork stays staged until a draw confirms visibility"
        );

        // First draw confirms visibility and uploads; subsequent draws paint
        // the texture and let egui's ScrollArea finish its initial layout pass.
        draw(&mut app);
        assert!(app.artwork.get(&shared_key).is_some());
        draw(&mut app);
        draw(&mut app);
        let settled = draw(&mut app);
        assert_eq!(
            settled.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            std::time::Duration::MAX,
            "loaded artwork must settle with 0% idle CPU (causes: {:?})",
            ctx.repaint_causes()
        );
    }

    #[test]
    fn artwork_arriving_after_navigation_is_discarded_without_uploading() {
        use crate::backend::{ArtworkKey, DecodedImage, HomeFeed};
        use crate::ui::artwork::ArtStyle;

        let ctx = egui::Context::default();
        let mut app = App::new(Backend::offline("offline"));
        theme::apply(&ctx, &app.palette);

        let url = "https://cdn.example/home-only.jpg".to_string();
        let key = ArtworkKey {
            url: url.clone(),
            target_px: ArtStyle::HeaderSquare.target_px(ctx.pixels_per_point()),
        };
        app.home.state = HomeLoad::Loaded(HomeFeed {
            new_releases: vec![Row {
                id: "A1".into(),
                title: "Home Album".into(),
                subtitle: "Artist".into(),
                length: None,
                duration_secs: None,
                artwork: Some(url),
                artists: Vec::new(),
                album: None,
            }],
            top_artists: vec![],
            charts: vec![],
        });

        let draw = |app: &mut App| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 480.0),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            output
        };

        // Frame 1 on Home starts the in-flight artwork request.
        draw(&mut app);
        while app.backend.poll().is_some() {}

        // User navigates away to Library before the artwork arrives.
        app.apply(Action::Open(Page::Library));
        app.handle(Event::ArtworkLoaded {
            generation: app.artwork.generation(),
            key: key.clone(),
            image: Some(DecodedImage {
                size: [4, 4],
                rgba: vec![255; 64],
                color: None,
            }),
        });

        // Drawing Library must discard the off-page cover without uploading it.
        draw(&mut app);
        assert!(
            app.artwork.get(&key).is_none(),
            "navigated-away cover must not upload a texture"
        );
        assert!(
            !app.artwork.is_staged(&key),
            "unseen staged cover must be discarded at the end of the frame"
        );
        assert!(
            app.artwork.should_request(&key),
            "discarded cover can be requested again if the user returns to Home"
        );

        // Same-frame content replacement without changing `self.page` (e.g.
        // clicking the Albums tab on Search while a Songs cover finishes) must
        // also discard the outgoing cover instead of uploading it.
        ctx.enable_accesskit();
        let song_url = "https://cdn.example/song-cover.jpg".to_string();
        // Search song rows use list-row covers, not Home's card size.
        let song_key = ArtworkKey {
            url: song_url.clone(),
            target_px: ArtStyle::RowSquare.target_px(ctx.pixels_per_point()),
        };
        app.page = Page::Search;
        app.search.query = "radiohead".into();
        app.search.id = 1;
        app.search.kind = Kind::Songs;
        app.search.results.insert(
            Kind::Songs,
            Results::Loaded(vec![Row {
                id: "S1".into(),
                title: "Reckoner".into(),
                subtitle: "Radiohead".into(),
                length: Some("4:50".into()),
                duration_secs: Some(290),
                artwork: Some(song_url),
                artists: Vec::new(),
                album: None,
            }]),
        );
        // Frame 1 on Search -> Songs starts the cover fetch and exposes the Albums tab bounds.
        let search_frame = draw(&mut app);
        while app.backend.poll().is_some() {}
        let albums_tab = search_frame
            .platform_output
            .accesskit_update
            .map(ui::scrolled::in_window)
            .as_ref()
            .expect("accesskit is on")
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Albums"))
            .and_then(|(_, node)| node.bounds())
            .expect("Albums tab is shown");
        let tab_pos = egui::pos2(
            ((albums_tab.x0 + albums_tab.x1) / 2.0) as f32,
            ((albums_tab.y0 + albums_tab.y1) / 2.0) as f32,
        );

        // Deliver the Songs cover and click the Albums tab in the same frame.
        app.handle(Event::ArtworkLoaded {
            generation: app.artwork.generation(),
            key: song_key.clone(),
            image: Some(DecodedImage {
                size: [4, 4],
                rgba: vec![255; 64],
                color: None,
            }),
        });
        assert!(
            app.artwork.is_staged(&song_key),
            "the Songs cover was requested, so it is staged for the next draw"
        );
        let click_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 480.0),
            )),
            events: vec![
                egui::Event::PointerMoved(tab_pos),
                egui::Event::PointerButton {
                    pos: tab_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: tab_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        let mut out = ctx.run_ui(click_input, |ui| app.draw_frame(ui));
        out.textures_delta.clear();

        assert_eq!(app.search.kind, Kind::Albums);
        assert!(
            app.artwork.get(&song_key).is_none(),
            "outgoing Search tab cover must not upload when switching tabs in the same frame"
        );
        assert!(!app.artwork.is_staged(&song_key));
    }

    #[test]
    fn clicking_artist_and_album_links_on_song_rows_opens_detail_pages() {
        use crate::backend::{AlbumRef, ArtistRef, PlaylistDetail, TrackRow};

        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline("offline"));
        theme::apply(&ctx, &app.palette);

        app.page = Page::Search;
        app.search.query = "reckoner".into();
        app.search.id = 1;
        app.search.kind = Kind::Songs;
        app.search.results.insert(
            Kind::Songs,
            Results::Loaded(vec![Row {
                id: "S1".into(),
                title: "Reckoner".into(),
                subtitle: "Radiohead · In Rainbows".into(),
                length: Some("4:50".into()),
                duration_secs: Some(290),
                artwork: None,
                artists: vec![ArtistRef {
                    id: Some("UC_RADIOHEAD".into()),
                    name: "Radiohead".into(),
                }],
                album: Some(AlbumRef {
                    id: Some("MPREb_INRAINBOWS".into()),
                    name: "In Rainbows".into(),
                }),
            }]),
        );

        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            output
        };

        let find_link = |app: &mut App, label: &str| {
            let frame = draw(app, vec![]);
            let (node_id, bounds) = frame
                .platform_output
                .accesskit_update
                .map(ui::scrolled::in_window)
                .as_ref()
                .expect("accesskit is on")
                .nodes
                .iter()
                .find(|(_, node)| {
                    node.role() == egui::accesskit::Role::Link && node.label() == Some(label)
                })
                .and_then(|(id, node)| Some((*id, node.bounds()?)))
                .unwrap_or_else(|| panic!("Link {label:?} is shown"));
            (node_id, bounds)
        };

        let click_link = |app: &mut App, label: &str| {
            let (_, bounds) = find_link(app, label);
            let pos = egui::pos2(
                ((bounds.x0 + bounds.x1) / 2.0) as f32,
                ((bounds.y0 + bounds.y1) / 2.0) as f32,
            );
            draw(
                app,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        };

        // Clicking the artist link on a Search song row opens the Artist page.
        click_link(&mut app, "Radiohead");
        assert_eq!(
            app.page,
            Page::detail(
                DetailKind::Artist,
                "UC_RADIOHEAD".into(),
                "Radiohead".into()
            )
        );

        // Going back to Search and clicking the album link opens the Album page.
        app.apply(Action::GoBack);
        assert_eq!(app.page, Page::Search);
        click_link(&mut app, "In Rainbows");
        assert_eq!(
            app.page,
            Page::detail(
                DetailKind::Album,
                "MPREb_INRAINBOWS".into(),
                "In Rainbows".into()
            )
        );

        // Inside a Playlist detail view, focusing a track's album link and
        // activating it with Enter opens the Album page via keyboard.
        app.page = Page::detail(DetailKind::Playlist, "PL1".into(), "Mix".into());
        app.detail.current = Some(DetailLoad::Loaded(Detail::Playlist(PlaylistDetail {
            id: "PL1".into(),
            title: "Mix".into(),
            subtitle: "Playlist · 1 song".into(),
            artwork: None,
            description: None,
            tracks: vec![TrackRow {
                id: "T1".into(),
                number: None,
                title: "Weird Fishes".into(),
                subtitle: "Radiohead · In Rainbows".into(),
                length: Some("5:18".into()),
                duration_secs: Some(318),
                artwork: None,
                artists: vec![ArtistRef {
                    id: Some("UC_RADIOHEAD".into()),
                    name: "Radiohead".into(),
                }],
                album: Some(AlbumRef {
                    id: Some("MPREb_INRAINBOWS".into()),
                    name: "In Rainbows".into(),
                }),
            }],
            next_page: None,
        })));
        let (album_node_id, _) = find_link(&mut app, "In Rainbows");
        draw(
            &mut app,
            vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Focus,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: album_node_id,
                    data: None,
                },
            )],
        );
        draw(
            &mut app,
            vec![
                egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: false,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert_eq!(
            app.page,
            Page::detail(
                DetailKind::Album,
                "MPREb_INRAINBOWS".into(),
                "In Rainbows".into()
            )
        );

        // Narrow credit layout:
        // 1. When a following credit does not fit (including when the preceding
        //    credit leaves less than an ellipsis width), no trailing separator
        //    is painted and an ellipsis always marks the omission.
        // 2. Short following credits such as "U2" still render when they fit.
        let render_credits = |width: f32, artists: &[ArtistRef], album: Option<&AlbumRef>| {
            let narrow_ctx = egui::Context::default();
            let palette = Palette::dark();
            theme::apply(&narrow_ctx, &palette);
            let mut actions = Vec::new();
            let mut out = narrow_ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 40.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(ui, |ui| {
                            ui::detail::draw_track_credits(
                                ui,
                                egui::Id::new("test_credits"),
                                artists,
                                album,
                                "",
                                &palette,
                                &mut actions,
                            );
                        });
                },
            );
            out.textures_delta.clear();
            out.shapes
                .iter()
                .filter_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(t) => Some((t.galley.text().to_string(), t.galley.elided)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        let artist_only = render_credits(
            400.0,
            &[ArtistRef {
                id: Some("UC1".into()),
                name: "Long Artist Name".into(),
            }],
            None,
        );
        assert_eq!(artist_only, [("Long Artist Name".into(), false)]);

        // Sweep narrow widths from 60 px to 140 px: whenever "Hidden Album" is
        // omitted, there must never be a trailing "·" and either an explicit
        // "…" or an elided credit must mark the omission.
        let long_artist = [ArtistRef {
            id: Some("UC1".into()),
            name: "Long Artist Name".into(),
        }];
        let hidden_album = AlbumRef {
            id: Some("MPRE1".into()),
            name: "Hidden Album".into(),
        };
        let mut saw_omitted = false;
        let mut saw_elided_credit = false;
        let mut saw_explicit_ellipsis = false;
        for w in 60..=140 {
            let painted = render_credits(w as f32, &long_artist, Some(&hidden_album));
            if !painted.iter().any(|(t, _)| t == "Hidden Album") {
                saw_omitted = true;
                assert!(
                    !painted.iter().any(|(t, _)| t.contains('·')),
                    "width {w}: must not paint trailing separator: {painted:?}"
                );
                let has_explicit = painted.iter().any(|(t, _)| t.contains('…'));
                let has_elided = painted.iter().any(|(_, elided)| *elided);
                saw_explicit_ellipsis |= has_explicit;
                saw_elided_credit |= has_elided;
                assert!(
                    has_explicit || has_elided,
                    "width {w}: must mark omitted album with ellipsis or elision: {painted:?}"
                );
            }
        }
        assert!(saw_omitted, "sweep must cover widths that omit the album");
        assert!(saw_elided_credit, "sweep must exercise elided credit path");
        assert!(
            saw_explicit_ellipsis,
            "sweep must exercise explicit ellipsis path"
        );

        // A very narrow current credit such as "I" followed by an omitted album
        // also leaves an ellipsis marker when remaining width cannot fit both.
        let tiny_artist = [ArtistRef {
            id: Some("UC_TINY".into()),
            name: "I".into(),
        }];
        for w in 10..=28 {
            let painted = render_credits(w as f32, &tiny_artist, Some(&hidden_album));
            if !painted.iter().any(|(t, _)| t == "Hidden Album") {
                assert!(
                    !painted.iter().any(|(t, _)| t.contains('·')),
                    "width {w}: tiny credit must not paint trailing separator: {painted:?}"
                );
                assert!(
                    painted.iter().any(|(t, elided)| t.contains('…') || *elided),
                    "width {w}: tiny credit must still show an ellipsis when album is omitted: {painted:?}"
                );
            }
        }

        // Short credit "U2" renders in full when separator + "U2" fits (even
        // though "U2" itself is narrower than 24 px).
        let short_album = AlbumRef {
            id: Some("MPRE2".into()),
            name: "U2".into(),
        };
        let mut saw_u2_fits = false;
        for w in (100..=145).step_by(2) {
            let painted = render_credits(w as f32, &long_artist, Some(&short_album));
            if painted.iter().any(|(t, elided)| t == "U2" && !*elided) {
                saw_u2_fits = true;
                break;
            }
        }
        assert!(
            saw_u2_fits,
            "short credit \"U2\" should render in full as soon as separator + \"U2\" fits"
        );
    }

    #[test]
    fn premium_status_transitions_retries_and_drops_stale_answers() {
        let mut app = App::new(Backend::offline("offline"));
        app.check_auth();
        let _ = app.backend.poll();
        app.handle(Event::AuthChecked {
            attempt: 1,
            result: Ok(true),
        });
        assert_eq!(
            app.auth.status,
            AuthStatus::SignedIn {
                premium: PremiumStatus::Checking,
                sign_out_error: None,
            }
        );
        let req1 = app.auth.premium_request;
        assert!(req1 >= 1);

        // Transient failure offers retry.
        let offline_answer = app.backend.poll().expect("offline check_premium answers");
        app.handle(offline_answer);
        assert_eq!(
            app.auth.status,
            AuthStatus::SignedIn {
                premium: PremiumStatus::Failed("offline".into()),
                sign_out_error: None,
            }
        );

        // Retry starts a new request; an answer to req1 is dropped.
        app.apply(Action::RetryPremiumCheck);
        let req2 = app.auth.premium_request;
        assert!(req2 > req1);
        let _ = app.backend.poll();
        app.handle(Event::PremiumChecked {
            attempt: 1,
            request: req1,
            result: Ok(true),
        });
        assert_eq!(
            app.auth.status,
            AuthStatus::SignedIn {
                premium: PremiumStatus::Checking,
                sign_out_error: None,
            }
        );

        // Free account is shown, and recheck can upgrade to Premium.
        app.handle(Event::PremiumChecked {
            attempt: 1,
            request: req2,
            result: Ok(false),
        });
        assert_eq!(
            app.auth.status,
            AuthStatus::SignedIn {
                premium: PremiumStatus::Free,
                sign_out_error: None,
            }
        );
        app.apply(Action::RetryPremiumCheck);
        let req3 = app.auth.premium_request;
        let _ = app.backend.poll();
        app.handle(Event::PremiumChecked {
            attempt: 1,
            request: req3,
            result: Ok(true),
        });
        assert_eq!(
            app.auth.status,
            AuthStatus::SignedIn {
                premium: PremiumStatus::Premium,
                sign_out_error: None,
            }
        );

        // Signing out ignores any late PremiumChecked from the old attempt.
        app.apply(Action::SignOut);
        app.handle(Event::SignedOut {
            attempt: app.auth.attempt,
            outcome: SignOutOutcome::Complete,
        });
        assert_eq!(app.auth.status, AuthStatus::SignedOut);
        app.handle(Event::PremiumChecked {
            attempt: 1,
            request: req3,
            result: Ok(true),
        });
        assert_eq!(app.auth.status, AuthStatus::SignedOut);
    }

    #[test]
    fn why_a_song_was_refused_follows_the_sign_in() {
        let mut app = App::new(Backend::offline("offline"));
        let ctx = egui::Context::default();
        theme::apply(&ctx, &app.palette);
        let draw = |app: &mut App| {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| app.draw_frame(ui));
            output.textures_delta.clear();
        };
        let signed_in = |premium| AuthStatus::SignedIn {
            premium,
            sign_out_error: None,
        };
        let play = || Action::PlayQueue {
            tracks: vec![crate::backend::PlayTrack::from_song_row(&song("a"))],
            start_index: 0,
            from: None,
        };
        let shown = |app: &App| app.playback.error.clone().unwrap_or_default();

        // Picked while the account is still being checked, as at launch.
        app.auth.status = signed_in(PremiumStatus::Checking);
        app.apply(play());
        draw(&mut app);
        assert!(shown(&app).starts_with("Checking"), "{}", shown(&app));
        app.handle(Event::PremiumChecked {
            attempt: app.auth.attempt,
            request: app.auth.premium_request,
            result: Ok(true),
        });
        draw(&mut app);
        assert_eq!(app.playback.error, None, "the check is over");

        // It was a free account: say so, and offer the Library.
        app.auth.status = signed_in(PremiumStatus::Checking);
        app.apply(play());
        app.auth.status = signed_in(PremiumStatus::Free);
        draw(&mut app);
        assert!(shown(&app).contains("requires"), "{}", shown(&app));
        assert!(app.playback.needs_sign_in_prompt);

        // Signing in with Premium answers the request to do so.
        app.auth.status = AuthStatus::SignedOut;
        app.apply(play());
        draw(&mut app);
        assert!(shown(&app).starts_with("Sign in"), "{}", shown(&app));
        app.auth.status = signed_in(PremiumStatus::Premium);
        draw(&mut app);
        assert_eq!(app.playback.error, None);
        assert!(!app.playback.needs_sign_in_prompt);

        // An error about the song itself stays.
        app.auth.status = AuthStatus::SignedOut;
        app.apply(play());
        app.playback.error = Some("Could not seek".into());
        app.auth.status = signed_in(PremiumStatus::Premium);
        draw(&mut app);
        assert_eq!(shown(&app), "Could not seek");
    }

    #[test]
    fn playback_requires_premium_plays_optimistically_advances_and_stops_on_sign_out() {
        use crate::backend::PlayTrack;

        let track = |id: &str, title: &str| PlayTrack {
            id: id.into(),
            title: title.into(),
            subtitle: "Radiohead".into(),
            artists: vec![],
            album: None,
            duration_secs: None,
            artwork: None,
        };
        let queue = vec![track("v1", "15 Step"), track("v2", "Bodysnatchers")];

        let mut app = App::new(Backend::offline("offline"));
        // Signed out: refuses playback with a plain sign-in prompt.
        app.apply(Action::PlayQueue {
            tracks: queue.clone(),
            start_index: 0,
            from: None,
        });
        assert_eq!(app.playback.status, PlayStatus::Stopped);
        assert!(app.playback.needs_sign_in_prompt);
        assert!(
            app.playback
                .error
                .as_deref()
                .is_some_and(|e| e.contains("Premium"))
        );

        // Free account: refuses playback without starting yt-dlp.
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Free,
            sign_out_error: None,
        };
        app.apply(Action::PlayQueue {
            tracks: queue.clone(),
            start_index: 0,
            from: None,
        });
        assert_eq!(app.playback.status, PlayStatus::Stopped);
        assert!(
            app.playback
                .error
                .as_deref()
                .is_some_and(|e| e.contains("requires YouTube Music Premium"))
        );

        // Premium account: enters Loading optimistically at once.
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        app.apply(Action::PlayQueue {
            tracks: queue,
            start_index: 0,
            from: None,
        });
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: false });
        assert_eq!(app.playback.current_id(), Some("v1"));
        assert!(app.playback.error.is_none());

        // Pausing while Loading stays paused once Started arrives (zero flicker).
        app.apply(Action::TogglePause);
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: true });
        let gen1 = app.playback.generation;
        app.player.push_event_for_test(PlayerEvent::Started {
            generation: gen1,
            duration: Some(Duration::from_secs(237)),
        });
        while let Some(ev) = app.player.poll() {
            app.handle_player_event(ev);
        }
        assert_eq!(app.playback.status, PlayStatus::Paused);
        assert_eq!(app.playback.current().unwrap().duration_secs, Some(237));

        // Resume failure reverts Playing -> Paused with the error; a stale
        // earlier resume failure is ignored once a newer resume is in flight,
        // and the newer resume success clears the error and keeps Playing.
        app.apply(Action::TogglePause);
        let r1 = app.playback.pending_resume.expect("resume 1 pending");
        assert_eq!(app.playback.status, PlayStatus::Playing);
        app.handle_player_event(PlayerEvent::Resumed {
            generation: gen1,
            resume_id: r1,
            result: Err("could not open the audio output".into()),
        });
        assert_eq!(app.playback.status, PlayStatus::Paused);
        assert!(
            app.playback
                .error
                .as_deref()
                .is_some_and(|e| e.contains("audio output"))
        );
        app.apply(Action::TogglePause);
        let r2 = app.playback.pending_resume.expect("resume 2 pending");
        assert!(r2 > r1);
        assert_eq!(app.playback.status, PlayStatus::Playing);
        // A late failure from r1 must not revert status back to Paused.
        app.handle_player_event(PlayerEvent::Resumed {
            generation: gen1,
            resume_id: r1,
            result: Err("stale failure".into()),
        });
        assert_eq!(app.playback.status, PlayStatus::Playing);
        app.handle_player_event(PlayerEvent::Resumed {
            generation: gen1,
            resume_id: r2,
            result: Ok(()),
        });
        assert_eq!(app.playback.status, PlayStatus::Playing);
        assert!(app.playback.error.is_none());

        // Advance position past 3s, PrevTrack restarts at 0:00 and
        // ignores stale pre-seek Position updates until Seeked lands.
        app.handle_player_event(PlayerEvent::Position {
            generation: gen1,
            position: Duration::from_secs(12),
        });
        assert_eq!(app.playback.position, Duration::from_secs(12));
        app.apply(Action::PrevTrack);
        assert_eq!(app.playback.current_id(), Some("v1"));
        assert_eq!(app.playback.position, Duration::ZERO);
        let seek_id = app.playback.pending_seek.expect("seek should be pending");
        app.handle_player_event(PlayerEvent::Position {
            generation: gen1,
            position: Duration::from_secs(12),
        });
        assert_eq!(
            app.playback.position,
            Duration::ZERO,
            "stale pre-seek Position must not overwrite optimistic 0:00"
        );
        app.handle_player_event(PlayerEvent::Seeked {
            generation: gen1,
            seek_id,
            result: Ok(Duration::ZERO),
            paused: false,
        });
        assert!(app.playback.pending_seek.is_none());
        app.handle_player_event(PlayerEvent::Position {
            generation: gen1,
            position: Duration::from_secs(1),
        });
        assert_eq!(app.playback.position, Duration::from_secs(1));

        // Finishing track 1 auto-advances to track 2.
        app.handle_player_event(PlayerEvent::TrackEnded {
            generation: gen1,
            error: None,
        });
        assert_eq!(app.playback.current_id(), Some("v2"));
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: false });
        let gen2 = app.playback.generation;
        assert!(gen2 > gen1);

        // Stale event from gen1 is ignored.
        app.handle_player_event(PlayerEvent::Failed {
            generation: gen1,
            error: "stale".into(),
        });
        assert!(app.playback.error.is_none());

        // When track 2 fails during startup, status stops with the error, and
        // the player bar keeps Prev/Play/Next visible alongside the error so
        // the listener can retry or move through the queue.
        app.handle_player_event(PlayerEvent::Failed {
            generation: gen2,
            error: "This song is unavailable.".into(),
        });
        assert_eq!(app.playback.status, PlayStatus::Stopped);
        assert_eq!(
            app.playback.error.as_deref(),
            Some("This song is unavailable.")
        );
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(960.0, 600.0),
                )),
                ..Default::default()
            },
            |ui| app.draw_frame(ui),
        );
        out.textures_delta.clear();
        let painted: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                _ => None,
            })
            .collect();
        // The transport buttons are icons, so they are found by their names.
        let controls: Vec<String> = out
            .platform_output
            .accesskit_update
            .expect("accesskit is on")
            .nodes
            .iter()
            .filter_map(|(_, node)| node.label().map(str::to_string))
            .collect();
        assert!(
            controls.iter().any(|t| t == "Play")
                && controls.iter().any(|t| t == "Prev")
                && controls.iter().any(|t| t == "Next")
                && painted.iter().any(|t| t.contains("unavailable")),
            "stopped failed track should keep transport controls and error: {controls:?} {painted:?}"
        );

        // PrevTrack near start of track 2 jumps back to track 1.
        app.apply(Action::PrevTrack);
        assert_eq!(app.playback.current_id(), Some("v1"));

        // Pausing then unpausing while still Loading tracks the resume ID so
        // if startup committed to starting paused and the queued resume fails,
        // the UI reverts from Playing back to Paused instead of lying.
        let gen3 = app.playback.generation;
        app.apply(Action::TogglePause);
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: true });
        app.apply(Action::TogglePause);
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: false });
        let loading_resume = app
            .playback
            .pending_resume
            .expect("loading unpause must track resume_id");
        app.handle_player_event(PlayerEvent::Started {
            generation: gen3,
            duration: Some(Duration::from_secs(200)),
        });
        assert_eq!(app.playback.status, PlayStatus::Playing);
        app.handle_player_event(PlayerEvent::Resumed {
            generation: gen3,
            resume_id: loading_resume,
            result: Err("audio output unavailable".into()),
        });
        assert_eq!(app.playback.status, PlayStatus::Paused);
        assert!(
            app.playback
                .error
                .as_deref()
                .is_some_and(|e| e.contains("audio output"))
        );

        // Sign out immediately stops playback.
        app.apply(Action::SignOut);
        assert_eq!(app.playback.status, PlayStatus::Stopped);
    }

    #[test]
    fn now_playing_bar_seeks_mutes_persists_volume_opens_links_and_handles_shortcuts() {
        use crate::backend::{AlbumRef, ArtistRef, PlayTrack};

        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let settings_path = std::env::temp_dir().join(format!(
            "yumu-now-playing-settings-{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&settings_path);
        let initial = Settings {
            theme: ThemeMode::Dark,
            accent: None,
            volume: 0.75,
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
        };
        let mut app = App::with_settings(
            Backend::offline_with_settings_path("offline", settings_path.clone()),
            PlayerController::noop(initial.volume),
            initial,
        );
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        let queue = vec![
            PlayTrack {
                id: "t1".into(),
                title: "Weird Fishes".into(),
                subtitle: "Radiohead · In Rainbows".into(),
                artists: vec![ArtistRef {
                    id: Some("UC_RH".into()),
                    name: "Radiohead".into(),
                }],
                album: Some(AlbumRef {
                    id: Some("MPRE_IR".into()),
                    name: "In Rainbows".into(),
                }),
                duration_secs: Some(300),
                artwork: None,
            },
            PlayTrack {
                id: "t2".into(),
                title: "Reckoner".into(),
                subtitle: "Radiohead".into(),
                artists: vec![],
                album: None,
                duration_secs: Some(290),
                artwork: None,
            },
        ];
        app.apply(Action::PlayQueue {
            tracks: queue,
            start_index: 0,
            from: None,
        });
        let gen1 = app.playback.generation;
        app.handle_player_event(PlayerEvent::Started {
            generation: gen1,
            duration: Some(Duration::from_secs(300)),
        });
        assert_eq!(app.playback.status, PlayStatus::Playing);

        let mut time = 0.0_f64;
        let mut run = |app: &mut App, events: Vec<egui::Event>| {
            time += 0.5;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(960.0, 600.0),
                    )),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| app.draw_frame(ui),
            );
            out.textures_delta.clear();
            out
        };

        // 1. Clicking artist credit in the Now Playing bar opens the Artist page.
        let out = run(&mut app, vec![]);
        let update = out.platform_output.accesskit_update.as_ref().unwrap();
        let artist_bounds = update
            .nodes
            .iter()
            .find(|(_, n)| n.label() == Some("Radiohead"))
            .and_then(|(_, n)| n.bounds())
            .expect("Now Playing artist link is rendered");
        let artist_pos = egui::pos2(
            ((artist_bounds.x0 + artist_bounds.x1) / 2.0) as f32,
            ((artist_bounds.y0 + artist_bounds.y1) / 2.0) as f32,
        );
        run(
            &mut app,
            vec![
                egui::Event::PointerMoved(artist_pos),
                egui::Event::PointerButton {
                    pos: artist_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: artist_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert_eq!(
            app.page,
            Page::detail(DetailKind::Artist, "UC_RH".into(), "Radiohead".into())
        );

        // 2. Seeking clamps to track duration and sets pending_seek until Seeked.
        app.apply(Action::Seek(Duration::from_secs(999)));
        assert_eq!(app.playback.position, Duration::from_secs(300));
        let seek_id = app.playback.pending_seek.expect("seek pending");
        app.handle_player_event(PlayerEvent::Seeked {
            generation: gen1,
            seek_id,
            result: Ok(Duration::from_secs(150)),
            paused: false,
        });
        assert_eq!(app.playback.position, Duration::from_secs(150));
        assert!(app.playback.pending_seek.is_none());

        // A queued `Seeked { paused: true }` arriving after the user pressed
        // Play (so a resume is pending) must not flip the UI back to Paused.
        app.apply(Action::Seek(Duration::from_secs(120)));
        let paused_seek_id = app.playback.pending_seek.expect("seek pending");
        app.apply(Action::TogglePause); // Paused
        app.apply(Action::TogglePause); // Playing (pending_resume is Some)
        assert!(app.playback.pending_resume.is_some());
        app.handle_player_event(PlayerEvent::Seeked {
            generation: gen1,
            seek_id: paused_seek_id,
            result: Ok(Duration::from_secs(120)),
            paused: true,
        });
        assert_eq!(
            app.playback.status,
            PlayStatus::Playing,
            "stale Seeked {{ paused: true }} must not override newer Play intent"
        );
        app.playback.pending_resume = None;

        let key = |modifiers: egui::Modifiers, key: egui::Key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };

        let bar_out = run(&mut app, vec![]);
        let mute_id = bar_out
            .platform_output
            .accesskit_update
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .find(|(_, n)| n.label() == Some("Mute"))
            .map(|(id, _)| *id)
            .expect("Mute button is rendered");
        run(
            &mut app,
            vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Focus,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: mute_id,
                    data: None,
                },
            )],
        );
        assert!(!app.playback.muted);
        for activation in [egui::Key::Space, egui::Key::Enter] {
            let events = |pressed, repeat| {
                let mut events = vec![egui::Event::Key {
                    key: activation,
                    physical_key: None,
                    pressed,
                    repeat,
                    modifiers: egui::Modifiers::NONE,
                }];
                if pressed && activation == egui::Key::Space {
                    events.push(egui::Event::Text(" ".into()));
                }
                events
            };
            run(&mut app, events(true, false));
            assert!(app.playback.muted, "{activation:?} should mute");
            run(&mut app, events(true, true));
            assert!(
                app.playback.muted,
                "holding {activation:?} must keep Mute on"
            );
            run(&mut app, events(false, false));
            app.apply(Action::ToggleMute);
        }
        ctx.memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });

        // 3. Playback shortcuts: Space toggles pause/play, M mutes and restores
        //    previous volume, Cmd+Up/Down steps volume, Cmd+Right skips track.
        run(
            &mut app,
            vec![
                key(egui::Modifiers::NONE, egui::Key::Space),
                egui::Event::Text(" ".into()),
                // Holding Space (repeat: true) must not toggle back to Playing.
                egui::Event::Key {
                    key: egui::Key::Space,
                    physical_key: None,
                    pressed: true,
                    repeat: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Text(" ".into()),
            ],
        );
        assert_eq!(app.playback.status, PlayStatus::Paused);

        run(
            &mut app,
            vec![
                key(egui::Modifiers::NONE, egui::Key::M),
                egui::Event::Text("m".into()),
                // Holding M (repeat: true) must not unmute.
                egui::Event::Key {
                    key: egui::Key::M,
                    physical_key: None,
                    pressed: true,
                    repeat: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Text("m".into()),
                egui::Event::Key {
                    key: egui::Key::M,
                    physical_key: None,
                    pressed: false,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert!(app.playback.muted);
        assert!((app.playback.volume - 0.0).abs() < 1e-4);
        run(
            &mut app,
            vec![
                key(egui::Modifiers::NONE, egui::Key::M),
                egui::Event::Text("m".into()),
                egui::Event::Key {
                    key: egui::Key::M,
                    physical_key: None,
                    pressed: false,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert!(!app.playback.muted);
        assert!((app.playback.volume - 0.75).abs() < 1e-4);

        // L opens the lyrics panel once, however long it is held.
        run(
            &mut app,
            vec![
                key(egui::Modifiers::NONE, egui::Key::L),
                egui::Event::Text("l".into()),
                egui::Event::Key {
                    key: egui::Key::L,
                    physical_key: None,
                    pressed: true,
                    repeat: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Text("l".into()),
                egui::Event::Key {
                    key: egui::Key::L,
                    physical_key: None,
                    pressed: false,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert!(app.lyrics.open);
        run(&mut app, vec![key(egui::Modifiers::NONE, egui::Key::L)]);
        assert!(!app.lyrics.open);

        run(
            &mut app,
            vec![key(egui::Modifiers::COMMAND, egui::Key::ArrowUp)],
        );
        assert!((app.playback.volume - 0.80).abs() < 1e-4);

        run(
            &mut app,
            vec![key(egui::Modifiers::COMMAND, egui::Key::ArrowRight)],
        );
        assert_eq!(app.playback.current_id(), Some("t2"));

        // 4. Shortcuts are blocked while typing in Search (Space/M/Cmd+Arrows
        //    must not toggle pause, mute, or skip tracks).
        run(
            &mut app,
            vec![key(egui::Modifiers::COMMAND, egui::Key::Num2)],
        );
        assert_eq!(app.page, Page::Search);
        run(&mut app, vec![]);
        let vol_before = app.playback.volume;
        let id_before = app.playback.current_id().map(str::to_string);
        run(
            &mut app,
            vec![
                key(egui::Modifiers::NONE, egui::Key::M),
                egui::Event::Text("m".into()),
                key(egui::Modifiers::NONE, egui::Key::L),
                egui::Event::Text("l".into()),
                key(egui::Modifiers::NONE, egui::Key::Space),
                egui::Event::Text(" ".into()),
                key(egui::Modifiers::COMMAND, egui::Key::ArrowDown),
                key(egui::Modifiers::COMMAND, egui::Key::ArrowLeft),
            ],
        );
        assert_eq!(app.search.typed, "ml ");
        assert!(!app.lyrics.open);
        assert!(!app.playback.muted);
        assert!((app.playback.volume - vol_before).abs() < 1e-4);
        assert_eq!(app.playback.current_id(), id_before.as_deref());

        // 5. Idle settling with the full Now Playing bar rendered produces
        //    no continuous repaint loop.
        run(
            &mut app,
            vec![key(egui::Modifiers::COMMAND, egui::Key::Num1)],
        );
        app.playback.status = PlayStatus::Paused;
        let _ = run(&mut app, vec![]);
        let _ = run(&mut app, vec![]);
        let settled = run(&mut app, vec![]);
        assert_eq!(
            settled.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            Duration::MAX,
            "idle Now Playing bar must settle without repaint loops"
        );

        // 6. Muting at 20%, relaunching from settings.json, and unmuting
        //    restores 20% instead of jumping back to 100%.
        app.apply(Action::SetVolume {
            volume: 0.20,
            commit: true,
        });
        app.apply(Action::ToggleMute);
        assert!(app.playback.muted);
        drop(app);
        let saved = Settings::load_from(&settings_path);
        assert!(saved.muted);
        assert!((saved.volume - 0.20).abs() < 1e-4);
        assert_eq!(saved.effective_volume(), 0.0);

        let mut relaunched = App::with_settings(
            Backend::offline_with_settings_path("offline", settings_path.clone()),
            PlayerController::noop(saved.effective_volume()),
            saved,
        );
        assert!(relaunched.playback.muted);
        assert_eq!(relaunched.playback.volume, 0.0);
        relaunched.apply(Action::ToggleMute);
        assert!(!relaunched.playback.muted);
        assert!((relaunched.playback.volume - 0.20).abs() < 1e-4);
        drop(relaunched);
        let _ = std::fs::remove_file(&settings_path);
    }

    #[test]
    fn dragging_the_volume_to_zero_remembers_where_the_drag_started() {
        let mut app = App::new(Backend::offline("offline"));
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        theme::apply(&ctx, &app.palette);
        let track = crate::backend::PlayTrack::from_song_row(&song("a"));
        app.playback.replace_queue(vec![track], None);
        app.playback.index = Some(0);
        app.playback.status = PlayStatus::Paused;
        app.apply(Action::SetVolume {
            volume: 0.8,
            commit: true,
        });
        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 700.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            app.apply_actions();
            output.platform_output
        };
        draw(&mut app, vec![]);
        let output = draw(&mut app, vec![]);
        let tree = output.accesskit_update.expect("accesskit is on");
        let bounds = tree
            .nodes
            .iter()
            .filter(|(_, node)| node.role() == egui::accesskit::Role::Slider)
            .find(|(_, node)| node.max_numeric_value() == Some(100.0))
            .and_then(|(_, node)| node.bounds())
            .expect("the volume slider is shown");
        let y = (bounds.y0 + bounds.y1) as f32 / 2.0;
        let at = |share: f64| {
            let x = bounds.x0 + (bounds.x1 - bounds.x0) * share;
            egui::pos2(x as f32, y)
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let drag_to = |app: &mut App, shares: &[f64]| {
            let (first, last) = (at(shares[0]), at(shares[shares.len() - 1]));
            draw(app, vec![egui::Event::PointerMoved(first)]);
            draw(app, vec![button(first, true)]);
            for share in shares {
                draw(app, vec![egui::Event::PointerMoved(at(*share))]);
            }
            draw(app, vec![button(last, false)]);
            draw(app, vec![]);
        };

        // Down to silence, by way of every level between.
        drag_to(&mut app, &[0.8, 0.5, 0.2, 0.1, 0.0]);
        assert!(app.playback.muted);
        assert_eq!(app.playback.volume, 0.0);
        let saved = app.current_settings().volume;
        assert!((saved - 0.8).abs() < 1e-4, "saved {saved}");
        app.apply(Action::ToggleMute);
        let restored = app.playback.volume;
        assert!((restored - 0.8).abs() < 1e-4, "restored {restored}");

        // A drag that ends above zero is the new level to come back to.
        drag_to(&mut app, &[0.8, 0.5, 0.4]);
        let chosen = app.playback.volume;
        assert!((0.3..0.5).contains(&chosen), "chose {chosen}");
        drag_to(&mut app, &[0.4, 0.2, 0.0]);
        app.apply(Action::ToggleMute);
        assert_eq!(app.playback.volume, chosen);
    }

    #[test]
    fn queue_view_supports_play_next_add_remove_clear_jump_and_toggle() {
        use crate::backend::PlayTrack;

        let track = |id: &str, title: &str| PlayTrack {
            id: id.into(),
            title: title.into(),
            subtitle: "Radiohead".into(),
            artists: vec![],
            album: None,
            duration_secs: Some(240),
            artwork: None,
        };

        let mut app = App::new(Backend::offline("offline"));
        // Non-Premium cannot queue via PlayNext/AddToQueue.
        app.apply(Action::PlayNext(track("t1", "15 Step")));
        assert!(app.playback.queue.is_empty());
        assert!(app.playback.needs_sign_in_prompt);

        // Premium: PlayNext on empty queue starts playing immediately.
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        app.apply(Action::PlayNext(track("t1", "15 Step")));
        assert_eq!(app.playback.current_id(), Some("t1"));
        assert_eq!(app.playback.queue.len(), 1);

        // AddToQueue appends to end; PlayNext inserts right after current.
        app.apply(Action::AddToQueue(track("t3", "Nude")));
        app.apply(Action::PlayNext(track("t2", "Bodysnatchers")));
        fn ids(a: &App) -> Vec<&str> {
            a.playback
                .queue
                .iter()
                .map(|item| item.track.id.as_str())
                .collect()
        }
        assert_eq!(ids(&app), ["t1", "t2", "t3"]);
        assert_eq!(app.playback.index, Some(0));

        // Jump to t2 by stable UID makes t1 "Earlier in queue" and t3 "Up next".
        let uid_t1 = app.playback.queue[0].uid;
        let uid_t2 = app.playback.queue[1].uid;
        let uid_t3 = app.playback.queue[2].uid;
        assert_ne!(uid_t1, uid_t2);
        assert_ne!(uid_t2, uid_t3);
        app.apply(Action::JumpToQueue(uid_t2));
        assert_eq!(app.playback.current_id(), Some("t2"));
        assert_eq!(app.playback.index, Some(1));

        // Removing the currently playing track by UID is ignored; removing t1
        // shifts current index from 1 to 0.
        app.apply(Action::RemoveFromQueue(uid_t2));
        assert_eq!(ids(&app), ["t1", "t2", "t3"]);
        app.apply(Action::RemoveFromQueue(uid_t1));
        assert_eq!(ids(&app), ["t2", "t3"]);
        assert_eq!(app.playback.index, Some(0));
        assert_eq!(app.playback.current_id(), Some("t2"));

        // ClearUpNext truncates everything after current.
        app.apply(Action::AddToQueue(track("t4", "Weird Fishes")));
        assert_eq!(ids(&app), ["t2", "t3", "t4"]);
        app.apply(Action::ClearUpNext);
        assert_eq!(ids(&app), ["t2"]);

        // Once the final track finishes (Stopped), AddToQueue and PlayNext
        // start playing the newly queued song instead of stranding it.
        let gen_t2 = app.playback.generation;
        app.handle_player_event(PlayerEvent::TrackEnded {
            generation: gen_t2,
            error: None,
        });
        assert_eq!(app.playback.status, PlayStatus::Stopped);
        app.apply(Action::AddToQueue(track("t5", "Reckoner")));
        assert_eq!(app.playback.current_id(), Some("t5"));
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: false });
        let gen_t5 = app.playback.generation;
        app.handle_player_event(PlayerEvent::TrackEnded {
            generation: gen_t5,
            error: None,
        });
        assert_eq!(app.playback.status, PlayStatus::Stopped);
        app.apply(Action::PlayNext(track("t6", "Jigsaw")));
        assert_eq!(app.playback.current_id(), Some("t6"));
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: false });

        // Cmd+4 opens the Queue panel beside the page, which stays.
        let page_before = app.page.clone();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(960.0, 600.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| app.draw_frame(ui),
            );
            out.textures_delta.clear();
            out
        };
        draw(
            &mut app,
            vec![egui::Event::Key {
                key: egui::Key::Num4,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND,
            }],
        );
        assert!(app.queue_open);
        assert_eq!(app.page, page_before);
        let out = draw(&mut app, vec![]);
        let painted: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                _ => None,
            })
            .collect();
        assert!(
            painted.iter().any(|t| t == "Now playing")
                && painted.iter().any(|t| t == "Jigsaw")
                && painted.iter().any(|t| t == "Earlier in queue · 2"),
            "Queue view should render Now playing and Earlier in queue sections: {painted:?}"
        );
        // One right panel at a time: lyrics replaces the queue, and back.
        app.apply(Action::ToggleLyrics);
        assert!(app.lyrics.open && !app.queue_open);
        app.apply(Action::ToggleQueue);
        assert!(app.queue_open && !app.lyrics.open);
        // From the Mini player the shortcut shows the queue or lyrics, never hides them.
        app.apply(Action::ToggleMiniPlayer);
        app.apply(Action::ToggleQueue);
        assert!(!app.mini && app.queue_open);
        app.apply(Action::ToggleLyrics);
        assert!(app.lyrics.open && !app.queue_open);
        app.apply(Action::ToggleMiniPlayer);
        app.apply(Action::ToggleLyrics);
        assert!(!app.mini && app.lyrics.open && !app.queue_open);
        app.apply(Action::ToggleQueue);
        assert!(app.queue_open && !app.lyrics.open);

        // Press/release on a Remove button keeps its stable UID-derived widget
        // identity even when a queue edit shifts the row's position between
        // pointer-down and pointer-up.
        app.apply(Action::PlayQueue {
            tracks: vec![
                track("a", "Track A"),
                track("b", "Track B"),
                track("c", "Track C"),
            ],
            start_index: 0,
            from: None,
        });
        let remove_buttons =
            |out: &egui::FullOutput| -> Vec<(egui::accesskit::NodeId, egui::Pos2)> {
                let mut items: Vec<_> = out
                    .platform_output
                    .accesskit_update
                    .clone()
                    .map(ui::scrolled::in_window)
                    .unwrap()
                    .nodes
                    .iter()
                    .filter(|(_, n)| n.label() == Some("Remove"))
                    .filter_map(|(id, n)| {
                        let b = n.bounds()?;
                        Some((
                            *id,
                            egui::pos2(((b.x0 + b.x1) / 2.0) as f32, ((b.y0 + b.y1) / 2.0) as f32),
                        ))
                    })
                    .collect();
                items.sort_by(|a, b| a.1.y.total_cmp(&b.1.y));
                items
            };
        let before = draw(&mut app, vec![]);
        let btns_before = remove_buttons(&before);
        assert_eq!(btns_before.len(), 2, "B and C each have a Remove button");
        let (_b_node, b_pos) = btns_before[0];
        let (c_node_before, _) = btns_before[1];

        // 1. Pointer-down on B's Remove button, then auto-advance moves B to
        //    Now playing and shifts C into B's exact screen coordinates:
        //    pointer-up at B's old spot must NOT retarget and delete C.
        draw(
            &mut app,
            vec![
                egui::Event::PointerMoved(b_pos),
                egui::Event::PointerButton {
                    pos: b_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        let gen_a0 = app.playback.generation;
        app.handle_player_event(PlayerEvent::TrackEnded {
            generation: gen_a0,
            error: None,
        });
        assert_eq!(app.playback.current_id(), Some("b"));
        let shifted = draw(
            &mut app,
            vec![
                egui::Event::PointerMoved(b_pos),
                egui::Event::PointerButton {
                    pos: b_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert_eq!(
            ids(&app),
            ["a", "b", "c"],
            "auto-advance between press and release must not retarget B's click onto C"
        );
        // 2. C's Remove button kept the exact same UID-derived node ID even
        //    though it shifted from position 2 to position 1 in Up next.
        let btns_after = remove_buttons(&shifted);
        assert_eq!(
            btns_after[0].0, c_node_before,
            "C's Remove button must keep its exact UID-derived widget ID across queue shifts"
        );
        // 3. Pressing and releasing on C's Remove button removes C even if an
        //    earlier track ("a") is removed in between (queue indices shift).
        let c_pos = btns_after[0].1;
        draw(
            &mut app,
            vec![
                egui::Event::PointerMoved(c_pos),
                egui::Event::PointerButton {
                    pos: c_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        let a_uid = app.playback.queue[0].uid;
        app.apply(Action::RemoveFromQueue(a_uid));
        assert_eq!(ids(&app), ["b", "c"]);
        draw(
            &mut app,
            vec![
                egui::Event::PointerMoved(c_pos),
                egui::Event::PointerButton {
                    pos: c_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert_eq!(
            ids(&app),
            ["b"],
            "C's Remove button must complete press+release cleanly after queue index shift"
        );

        // Clicking "Clear up next" on the same frame TrackEnded arrives must
        // clear the upcoming track instead of auto-advancing into it.
        app.apply(Action::AddToQueue(track("next_one", "Next One")));
        assert_eq!(ids(&app), ["b", "next_one"]);
        let gen_b = app.playback.generation;
        let pre_clear = draw(&mut app, vec![]);
        let clear_bounds = pre_clear
            .platform_output
            .accesskit_update
            .map(ui::scrolled::in_window)
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .find(|(_, n)| n.label() == Some("Clear up next"))
            .and_then(|(_, n)| n.bounds())
            .expect("Clear up next button is rendered");
        let clear_pos = egui::pos2(
            ((clear_bounds.x0 + clear_bounds.x1) / 2.0) as f32,
            ((clear_bounds.y0 + clear_bounds.y1) / 2.0) as f32,
        );
        app.player.push_event_for_test(PlayerEvent::TrackEnded {
            generation: gen_b,
            error: None,
        });
        draw(
            &mut app,
            vec![
                egui::Event::PointerMoved(clear_pos),
                egui::Event::PointerButton {
                    pos: clear_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: clear_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert_eq!(
            ids(&app),
            ["b"],
            "Clear up next click must beat same-frame TrackEnded"
        );
        assert_eq!(app.playback.status, PlayStatus::Stopped);

        app.apply(Action::ToggleQueue);
        assert_eq!(app.page, Page::Home);
    }

    #[test]
    fn signed_in_library_loads_playlists_and_albums_drops_stale_and_clears_on_sign_out() {
        use crate::backend::{LibraryData, LibrarySection, PlaylistDetail};

        let mut app = App::new(Backend::offline("offline"));
        app.check_auth();
        let _ = app.backend.poll();
        app.handle(Event::AuthChecked {
            attempt: 1,
            result: Ok(true),
        });
        assert_eq!(app.library.state, LibraryLoad::Loading);
        let req1 = app.library.request;
        assert!(req1 >= 1);

        // Drain offline answers from check_premium and load_library.
        while let Some(ev) = app.backend.poll() {
            app.handle(ev);
        }
        assert!(matches!(app.library.state, LibraryLoad::Failed(_)));

        // Refresh starts req2; a stale answer for req1 is ignored.
        app.apply(Action::RefreshLibrary);
        let req2 = app.library.request;
        assert!(req2 > req1);
        let _ = app.backend.poll();
        app.handle(Event::LibraryLoaded {
            attempt: 1,
            request: req1,
            result: Ok(LibraryData::default()),
        });
        assert_eq!(app.library.state, LibraryLoad::Loading);

        // Partial failure (playlists failed, albums loaded) preserves the error
        // and Retry action instead of looking like an empty playlists section.
        let partial = LibraryData {
            artists: Ok(LibrarySection::default()),
            playlists: Err("Could not load your library right now. Try again.".into()),
            albums: Ok(LibrarySection {
                rows: vec![Row {
                    id: "MPREb_IR".into(),
                    title: "In Rainbows".into(),
                    subtitle: "Radiohead".into(),
                    length: None,
                    duration_secs: None,
                    artwork: None,
                    artists: vec![],
                    album: None,
                }],
                next_token: None,
                seen_tokens: Default::default(),
            }),
        };
        app.handle(Event::LibraryLoaded {
            attempt: 1,
            request: req2,
            result: Ok(partial),
        });
        assert!(matches!(app.library.state, LibraryLoad::Loaded(_)));

        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(960.0, 600.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| app.draw_frame(ui),
            );
            out.textures_delta.clear();
            out
        };
        app.apply(Action::Open(Page::Library));
        let partial_out = draw(&mut app, vec![]);
        let partial_texts: Vec<String> = partial_out
            .shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                _ => None,
            })
            .collect();
        assert!(
            partial_texts
                .iter()
                .any(|t| t == "Could not load playlists."),
            "sidebar should show playlists error on partial failure: {partial_texts:?}"
        );
        assert!(
            !partial_texts.iter().any(|t| t == "No saved playlists yet."),
            "partial failure must not appear as an empty playlists list: {partial_texts:?}"
        );

        // Reloading succeeds with both playlists and albums.
        app.apply(Action::RefreshLibrary);
        let req3 = app.library.request;
        assert!(req3 > req2);
        let _ = app.backend.poll();
        let data = LibraryData {
            artists: Ok(LibrarySection::default()),
            playlists: Ok(LibrarySection {
                rows: vec![
                    Row {
                        id: "VLLM".into(),
                        title: "Liked Music".into(),
                        subtitle: "42 songs".into(),
                        length: None,
                        duration_secs: None,
                        artwork: None,
                        artists: vec![],
                        album: None,
                    },
                    Row {
                        id: "VLPL123".into(),
                        title: "Late Night".into(),
                        subtitle: "Playlist".into(),
                        length: None,
                        duration_secs: None,
                        artwork: None,
                        artists: vec![],
                        album: None,
                    },
                ],
                next_token: Some("pl_more_1".into()),
                seen_tokens: Default::default(),
            }),
            albums: Ok(LibrarySection {
                rows: vec![Row {
                    id: "MPREb_IR".into(),
                    title: "In Rainbows".into(),
                    subtitle: "Radiohead".into(),
                    length: None,
                    duration_secs: None,
                    artwork: None,
                    artists: vec![],
                    album: None,
                }],
                next_token: None,
                seen_tokens: Default::default(),
            }),
        };
        app.handle(Event::LibraryLoaded {
            attempt: 1,
            request: req3,
            result: Ok(data),
        });
        assert!(matches!(app.library.state, LibraryLoad::Loaded(_)));

        // Artists follow the rest of the library; a stale answer is ignored.
        assert!(app.library.artists_loading);
        let artist = |id: &str| Row {
            id: id.into(),
            title: id.into(),
            subtitle: String::new(),
            length: None,
            duration_secs: None,
            artwork: None,
            artists: vec![],
            album: None,
        };
        let artists = |id: &str| {
            Ok(LibrarySection {
                rows: vec![artist(id)],
                next_token: None,
                seen_tokens: Default::default(),
            })
        };
        app.handle(Event::LibraryArtistsLoaded {
            attempt: 1,
            request: req3 - 1,
            result: artists("UCstale"),
        });
        assert!(
            app.library.artists_loading,
            "an older request's artists wait"
        );
        app.handle(Event::LibraryArtistsLoaded {
            attempt: 1,
            request: req3,
            result: artists("UC1"),
        });
        assert!(!app.library.artists_loading);
        let LibraryLoad::Loaded(loaded) = &app.library.state else {
            panic!("library stays loaded");
        };
        assert_eq!(loaded.artists.as_ref().unwrap().rows[0].id, "UC1");

        // While Albums is loading another batch, the sidebar Playlists
        // "Load more…" button is disabled so clicks are never silently dropped.
        app.library.loading_more = Some(LibraryTab::Albums);
        let busy_out = draw(&mut app, vec![]);
        let sidebar_more_disabled = busy_out
            .platform_output
            .accesskit_update
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .find(|(_, n)| n.label() == Some("Load more…"))
            .is_some_and(|(_, n)| n.is_disabled());
        assert!(
            sidebar_more_disabled,
            "sidebar Load more must be disabled while another library section is paginating"
        );
        app.library.loading_more = None;

        // A failed sidebar pagination surfaces its error in the sidebar.
        app.apply(Action::LoadMoreLibrary(LibraryTab::Playlists));
        let failed_more_req = app.library.more_request;
        while app.backend.poll().is_some() {}
        app.handle(Event::LibraryMoreLoaded {
            attempt: 1,
            request: failed_more_req,
            kind: crate::backend::LibraryKind::Playlists,
            result: Err("Could not load your library right now. Try again.".into()),
        });
        let err_out = draw(&mut app, vec![]);
        let err_texts: Vec<String> = err_out
            .shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                _ => None,
            })
            .collect();
        assert!(
            err_texts
                .iter()
                .any(|t| t.contains("Could not load your library")),
            "sidebar should surface pagination errors: {err_texts:?}"
        );

        // Large Library section with a remaining continuation token exposes
        // LoadMoreLibrary and appends deduplicated rows from the next batch.
        app.apply(Action::LoadMoreLibrary(LibraryTab::Playlists));
        let more_lib_req = app.library.more_request;
        assert_eq!(app.library.loading_more, Some(LibraryTab::Playlists));
        while app.backend.poll().is_some() {}
        app.handle(Event::LibraryMoreLoaded {
            attempt: 1,
            request: more_lib_req,
            kind: crate::backend::LibraryKind::Playlists,
            result: Ok(LibrarySection {
                rows: vec![
                    Row {
                        id: "VLLM".into(),
                        title: "Liked Music".into(),
                        subtitle: "42 songs".into(),
                        length: None,
                        duration_secs: None,
                        artwork: None,
                        artists: vec![],
                        album: None,
                    },
                    Row {
                        id: "VLPL999".into(),
                        title: "Page 21 Mix".into(),
                        subtitle: "Playlist".into(),
                        length: None,
                        duration_secs: None,
                        artwork: None,
                        artists: vec![],
                        album: None,
                    },
                ],
                next_token: None,
                seen_tokens: ["pl_more_1".to_string()].into_iter().collect(),
            }),
        });
        assert_eq!(app.library.loading_more, None);
        if let LibraryLoad::Loaded(data) = &app.library.state {
            let playlists = data.playlists.as_ref().unwrap();
            assert_eq!(playlists.rows.len(), 3);
            assert_eq!(playlists.rows[2].id, "VLPL999");
            assert_eq!(playlists.next_token, None);
        } else {
            panic!("expected loaded library");
        }

        // Sidebar renders Liked Music & Late Night; clicking Liked Music opens
        // its playlist detail page. Liked Music is listed last here, to show
        // the sidebar pins it first anyway.
        if let LibraryLoad::Loaded(data) = &mut app.library.state {
            data.playlists.as_mut().unwrap().rows.rotate_left(1);
        }
        let out = draw(&mut app, vec![]);
        let liked_bounds = out
            .platform_output
            .accesskit_update
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .find(|(_, n)| n.label() == Some("Liked Music"))
            .and_then(|(_, n)| n.bounds())
            .expect("Liked Music playlist is rendered");
        // Liked Music is pinned above the playlist YouTube Music listed first.
        let first_title = match &app.library.state {
            LibraryLoad::Loaded(data) => data.playlists.as_ref().unwrap().rows[0].title.clone(),
            _ => unreachable!(),
        };
        assert_ne!(first_title, "Liked Music");
        // The sidebar's entries, left of any on the Library page.
        let sidebar_bounds = |label: &str| {
            out.platform_output
                .accesskit_update
                .as_ref()
                .unwrap()
                .nodes
                .iter()
                .filter(|(_, n)| n.label() == Some(label))
                .filter_map(|(_, n)| n.bounds())
                .min_by(|a, b| a.x0.total_cmp(&b.x0))
                .expect("playlist is rendered")
        };
        let (liked_side, first_side) =
            (sidebar_bounds("Liked Music"), sidebar_bounds(&first_title));
        assert!(
            liked_side.y0 < first_side.y0,
            "{liked_side:?} {first_side:?}"
        );
        let liked_pos = egui::pos2(
            ((liked_bounds.x0 + liked_bounds.x1) / 2.0) as f32,
            ((liked_bounds.y0 + liked_bounds.y1) / 2.0) as f32,
        );
        draw(
            &mut app,
            vec![
                egui::Event::PointerMoved(liked_pos),
                egui::Event::PointerButton {
                    pos: liked_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: liked_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert_eq!(
            app.page,
            Page::library_playlist("VLLM".into(), "Liked Music".into())
        );

        // Failed sign-out recovery works regardless of event order:
        // (a) StillSignedIn arrives while detail is still Loading.
        while app.backend.poll().is_some() {}
        app.detail.current = Some(DetailLoad::Loading);
        let detail_req_before = app.detail.request;
        app.apply(Action::SignOut);
        let failed_sign_out_attempt = app.auth.attempt;
        app.handle(Event::SignedOut {
            attempt: failed_sign_out_attempt,
            outcome: SignOutOutcome::StillSignedIn("network down".into()),
        });
        assert!(app.detail.request > detail_req_before);
        while app.backend.poll().is_some() {}

        // (b) Stale DetailLoaded error arrives BEFORE StillSignedIn.
        app.detail.current = Some(DetailLoad::Loading);
        let detail_req_err_first = app.detail.request;
        app.apply(Action::SignOut);
        let failed_sign_out_attempt_err_first = app.auth.attempt;
        app.handle(Event::DetailLoaded {
            request: detail_req_err_first,
            kind: DetailKind::Playlist,
            id: "VLLM".into(),
            result: Err("Could not load this playlist right now. Try again.".into()),
        });
        assert!(matches!(app.detail.current, Some(DetailLoad::Failed(_))));
        app.handle(Event::SignedOut {
            attempt: failed_sign_out_attempt_err_first,
            outcome: SignOutOutcome::StillSignedIn("network down".into()),
        });
        assert!(app.detail.request > detail_req_err_first);
        while app.backend.poll().is_some() {}

        // (c) Load More pagination: both StillSignedIn-first and Error-first recover.
        let loaded_playlist = Detail::Playlist(PlaylistDetail {
            id: "VLLM".into(),
            title: "Liked Music".into(),
            subtitle: "42 songs".into(),
            artwork: None,
            description: None,
            tracks: vec![],
            next_page: Some(crate::backend::PlaylistContinuation::TvBrowse {
                token: "next_tok".into(),
            }),
        });
        app.detail.current = Some(DetailLoad::Loaded(loaded_playlist.clone()));
        app.detail.loading_more = true;
        let more_req_before = app.detail.more_request;
        app.apply(Action::SignOut);
        let failed_sign_out_attempt2 = app.auth.attempt;
        app.handle(Event::SignedOut {
            attempt: failed_sign_out_attempt2,
            outcome: SignOutOutcome::StillSignedIn("network down".into()),
        });
        assert!(app.detail.more_request > more_req_before);
        while app.backend.poll().is_some() {}

        app.detail.current = Some(DetailLoad::Loaded(loaded_playlist));
        app.detail.loading_more = true;
        let more_req_err_first = app.detail.more_request;
        app.apply(Action::SignOut);
        let failed_sign_out_attempt3 = app.auth.attempt;
        app.handle(Event::PlaylistMoreLoaded {
            request: more_req_err_first,
            id: "VLLM".into(),
            result: Err("Could not load this playlist right now. Try again.".into()),
        });
        assert!(!app.detail.loading_more);
        app.handle(Event::SignedOut {
            attempt: failed_sign_out_attempt3,
            outcome: SignOutOutcome::StillSignedIn("network down".into()),
        });
        assert!(app.detail.more_request > more_req_err_first);
        while app.backend.poll().is_some() {}

        // Repeated TV continuation tokens are rejected before appending
        // duplicate tracks to a playlist — both immediately (A -> A) and across
        // Back/Forward cache restores (A -> B, leave, return, B -> A).
        app.detail.current = Some(DetailLoad::Loaded(Detail::Playlist(PlaylistDetail {
            id: "VLLM".into(),
            title: "Liked Music".into(),
            subtitle: "42 songs".into(),
            artwork: None,
            description: None,
            tracks: vec![],
            next_page: Some(crate::backend::PlaylistContinuation::TvBrowse {
                token: "tok_a".into(),
            }),
        })));
        app.detail.loading_more = false;
        app.apply(Action::LoadMorePlaylist);
        let loop_req = app.detail.more_request;
        while app.backend.poll().is_some() {}
        app.handle(Event::PlaylistMoreLoaded {
            request: loop_req,
            id: "VLLM".into(),
            result: Ok(crate::backend::PlaylistPage {
                tracks: vec![crate::backend::TrackRow {
                    id: "dup1".into(),
                    number: None,
                    title: "Dup".into(),
                    subtitle: "Artist".into(),
                    length: None,
                    duration_secs: None,
                    artwork: None,
                    artists: vec![],
                    album: None,
                }],
                next_page: Some(crate::backend::PlaylistContinuation::TvBrowse {
                    token: "tok_a".into(),
                }),
            }),
        });
        assert!(app.detail.more_error.is_some());
        if let Some(DetailLoad::Loaded(Detail::Playlist(p))) = &app.detail.current {
            assert!(
                p.tracks.is_empty(),
                "repeated TV continuation token must be rejected before appending tracks"
            );
        } else {
            panic!("expected loaded playlist");
        }

        // Advance cleanly from tok_a -> tok_b, navigate away and Back from
        // cache, then verify tok_b -> tok_a is still rejected.
        app.apply(Action::LoadMorePlaylist);
        let req_a = app.detail.more_request;
        while app.backend.poll().is_some() {}
        app.handle(Event::PlaylistMoreLoaded {
            request: req_a,
            id: "VLLM".into(),
            result: Ok(crate::backend::PlaylistPage {
                tracks: vec![crate::backend::TrackRow {
                    id: "trk1".into(),
                    number: None,
                    title: "Track 1".into(),
                    subtitle: "Artist".into(),
                    length: None,
                    duration_secs: None,
                    artwork: None,
                    artists: vec![],
                    album: None,
                }],
                next_page: Some(crate::backend::PlaylistContinuation::TvBrowse {
                    token: "tok_b".into(),
                }),
            }),
        });
        app.apply(Action::Open(Page::Home));
        app.apply(Action::GoBack);
        app.apply(Action::LoadMorePlaylist);
        let req_b = app.detail.more_request;
        while app.backend.poll().is_some() {}
        app.handle(Event::PlaylistMoreLoaded {
            request: req_b,
            id: "VLLM".into(),
            result: Ok(crate::backend::PlaylistPage {
                tracks: vec![crate::backend::TrackRow {
                    id: "trk1".into(),
                    number: None,
                    title: "Track 1".into(),
                    subtitle: "Artist".into(),
                    length: None,
                    duration_secs: None,
                    artwork: None,
                    artists: vec![],
                    album: None,
                }],
                next_page: Some(crate::backend::PlaylistContinuation::TvBrowse {
                    token: "tok_a".into(),
                }),
            }),
        });
        assert!(app.detail.more_error.is_some());
        if let Some(DetailLoad::Loaded(Detail::Playlist(p))) = &app.detail.current {
            assert_eq!(
                p.tracks.len(),
                1,
                "cached playlist must preserve seen TV tokens across Back/Forward"
            );
        } else {
            panic!("expected loaded playlist");
        }

        app.detail.insert_cache(
            DetailKind::Playlist,
            "VLLM".into(),
            true,
            Detail::Playlist(PlaylistDetail {
                id: "VLLM".into(),
                title: "Liked Music".into(),
                subtitle: "42 songs".into(),
                artwork: None,
                description: None,
                tracks: vec![],
                next_page: None,
            }),
            std::collections::HashSet::new(),
        );
        // Public and Library playlists with the same ID do not share cache entries.
        app.detail.insert_cache(
            DetailKind::Playlist,
            "VLPL123".into(),
            true,
            Detail::Playlist(PlaylistDetail {
                id: "VLPL123".into(),
                title: "Private Copy".into(),
                subtitle: "1 song".into(),
                artwork: None,
                description: None,
                tracks: vec![],
                next_page: None,
            }),
            std::collections::HashSet::new(),
        );
        assert!(
            app.detail
                .get_cached(DetailKind::Playlist, "VLPL123", false)
                .is_none(),
            "public playlist lookup must not reuse signed-in Library cache entry"
        );
        assert!(
            app.detail
                .get_cached(DetailKind::Playlist, "VLPL123", true)
                .is_some()
        );

        // Switching to Albums tab in Library shows saved albums.
        app.apply(Action::Open(Page::Library));
        app.apply(Action::LibraryTab(LibraryTab::Albums));
        let albums_out = draw(&mut app, vec![]);
        let painted: Vec<String> = albums_out
            .shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                _ => None,
            })
            .collect();
        assert!(
            painted.iter().any(|t| t == "In Rainbows"),
            "Albums tab should render saved album: {painted:?}"
        );

        // Seed both a cached artwork texture and an in-flight private cover.
        let cached_art = crate::backend::ArtworkKey {
            url: "https://img.example/private_cached.jpg".into(),
            target_px: 96,
        };
        let inflight_art = crate::backend::ArtworkKey {
            url: "https://img.example/private_inflight.jpg".into(),
            target_px: 96,
        };
        let old_art_gen = app.artwork.generation();
        app.artwork.mark_in_flight(cached_art.clone());
        app.artwork.receive(
            old_art_gen,
            cached_art.clone(),
            Some(crate::backend::DecodedImage {
                size: [1, 1],
                rgba: vec![255, 0, 0, 255],
                color: None,
            }),
        );
        assert!(
            app.artwork
                .upload_staged(&ctx, &cached_art, &HashSet::new())
        );
        assert!(app.artwork.get(&cached_art).is_some());
        app.artwork.mark_in_flight(inflight_art.clone());

        // Sign out clears library state, artwork cache + in-flight entries,
        // cached private playlists, and private playlist history entries.
        app.apply(Action::Open(Page::library_playlist(
            "VLLM".into(),
            "Liked Music".into(),
        )));
        app.apply(Action::SignOut);
        let sign_out_attempt = app.auth.attempt;
        app.handle(Event::SignedOut {
            attempt: sign_out_attempt,
            outcome: SignOutOutcome::Complete,
        });
        assert_eq!(app.library.state, LibraryLoad::Idle);
        assert_eq!(app.page, Page::Home);
        assert!(app.artwork.get(&cached_art).is_none());
        // Late response from the pre-sign-out generation is discarded even if
        // the same key was re-requested after sign-out.
        let new_art_gen = app.artwork.generation();
        assert!(new_art_gen > old_art_gen);
        app.artwork.mark_in_flight(inflight_art.clone());
        app.artwork.receive(old_art_gen, inflight_art.clone(), None);
        app.artwork.receive(
            new_art_gen,
            inflight_art.clone(),
            Some(crate::backend::DecodedImage {
                size: [1, 1],
                rgba: vec![0, 255, 0, 255],
                color: None,
            }),
        );
        assert!(
            app.artwork
                .upload_staged(&ctx, &inflight_art, &HashSet::new())
        );
        assert!(
            app.detail
                .get_cached(DetailKind::Playlist, "VLLM", true)
                .is_none()
        );
        assert!(
            !app.back
                .iter()
                .any(|p| p.detail_key() == Some((DetailKind::Playlist, "VLLM")))
        );
    }

    #[test]
    fn start_radio_plays_at_once_and_queues_songs_like_it() {
        let song = |id: &str| crate::backend::PlayTrack {
            id: id.to_string(),
            title: format!("Song {id}"),
            subtitle: "Artist".to_string(),
            artists: Vec::new(),
            album: None,
            duration_secs: Some(200),
            artwork: None,
        };
        let ids = |app: &App| -> Vec<String> {
            app.playback
                .queue
                .iter()
                .map(|item| item.track.id.clone())
                .collect()
        };
        let mut app = App::new(Backend::offline("offline"));
        // Not Premium: nothing starts.
        app.apply(Action::StartRadio(song("seed")));
        assert!(app.playback.queue.is_empty());

        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        app.apply(Action::PlayQueue {
            tracks: vec![song("old1"), song("old2")],
            start_index: 0,
            from: None,
        });
        app.apply(Action::StartRadio(song("seed")));
        // The seed plays at once, alone, while the radio loads.
        assert_eq!(ids(&app), ["seed"]);
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: false });
        let Radio::Loading { request, .. } = app.playback.radio else {
            panic!("radio is loading");
        };
        // Songs like it follow, without the seed twice.
        app.handle(Event::RadioLoaded {
            request,
            result: Ok(vec![song("seed"), song("a"), song("b"), song("a")]),
        });
        assert_eq!(ids(&app), ["seed", "a", "b"]);
        assert_eq!(app.playback.radio, Radio::None);
        assert_eq!(app.playback.current_id(), Some("seed"));

        // A radio answer that comes after the user played something else is
        // dropped.
        app.apply(Action::StartRadio(song("seed2")));
        let Radio::Loading { request, .. } = app.playback.radio else {
            panic!("radio is loading");
        };
        app.apply(Action::PlayQueue {
            tracks: vec![song("x")],
            start_index: 0,
            from: None,
        });
        app.handle(Event::RadioLoaded {
            request,
            result: Ok(vec![song("c")]),
        });
        assert_eq!(ids(&app), ["x"]);

        // If the seed already ended, the radio carries on with its first song.
        app.apply(Action::StartRadio(song("seed3")));
        let Radio::Loading { request, .. } = app.playback.radio else {
            panic!("radio is loading");
        };
        let generation = app.playback.generation;
        app.player.push_event_for_test(PlayerEvent::TrackEnded {
            generation,
            error: None,
        });
        while let Some(event) = app.player.poll() {
            app.handle_player_event(event);
        }
        assert_eq!(app.playback.status, PlayStatus::Stopped);
        app.handle(Event::RadioLoaded {
            request,
            result: Ok(vec![song("d")]),
        });
        assert_eq!(app.playback.current_id(), Some("d"));
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: false });

        // A failure is said in the Queue view; the seed keeps playing.
        app.apply(Action::StartRadio(song("seed4")));
        let Radio::Loading { request, .. } = app.playback.radio else {
            panic!("radio is loading");
        };
        app.handle(Event::RadioLoaded {
            request,
            result: Err("No radio".into()),
        });
        assert_eq!(app.playback.radio, Radio::Failed("No radio".into()));
        assert_eq!(app.playback.current_id(), Some("seed4"));

        // Signing out while a radio loads: its answer starts nothing.
        app.apply(Action::StartRadio(song("seed5")));
        let Radio::Loading { request, .. } = app.playback.radio else {
            panic!("radio is loading");
        };
        app.apply(Action::SignOut);
        assert_eq!(app.playback.status, PlayStatus::Stopped);
        assert_eq!(app.playback.radio, Radio::None);
        // The sign-out fails, so Premium is back before the radio answers:
        // the answer still starts nothing.
        let attempt = app.auth.attempt;
        app.handle(Event::SignedOut {
            attempt,
            outcome: SignOutOutcome::StillSignedIn("network down".into()),
        });
        assert!(app.auth.has_premium());
        app.handle(Event::RadioLoaded {
            request,
            result: Ok(vec![song("e")]),
        });
        assert_eq!(app.playback.status, PlayStatus::Stopped);
        assert!(!ids(&app).contains(&"e".to_string()));

        // A radio from the playing song keeps it and replaces what is up next.
        let _ = app.backend.poll();
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        app.apply(Action::PlayQueue {
            tracks: vec![song("p"), song("q"), song("r")],
            start_index: 0,
            from: None,
        });
        let playing = app.playback.queue[0].uid;
        app.apply(Action::RadioFromCurrent);
        assert_eq!(ids(&app), ["p"]);
        assert_eq!(app.playback.queue[0].uid, playing);
        let Radio::Loading { request, seed } = app.playback.radio else {
            panic!("radio is loading");
        };
        assert_eq!(seed, playing);
        while app.backend.poll().is_some() {}
        app.handle(Event::RadioLoaded {
            request,
            result: Ok(vec![song("p"), song("s"), song("t")]),
        });
        assert_eq!(ids(&app), ["p", "s", "t"]);
        assert_eq!(app.playback.index, Some(0));
    }

    #[test]
    fn a_songs_menu_copies_its_link() {
        let mut app = App::new(Backend::offline("offline"));
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        theme::apply(&ctx, &app.palette);
        app.apply(Action::Open(Page::Search));
        app.apply(Action::Search("airbag".into()));
        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            app.apply_actions();
            output.platform_output
        };
        let request = |action, target_node| {
            egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                action,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node,
                data: None,
            })
        };
        let node = |output: &egui::PlatformOutput, label: &str| {
            let tree = output.accesskit_update.as_ref().expect("accesskit is on");
            tree.nodes
                .iter()
                .find(|(_, node)| node.label() == Some(label))
                .map(|(id, _)| *id)
        };

        while app.backend.poll().is_some() {}
        app.handle(searched(
            app.search.id,
            Kind::Songs,
            Ok(vec![song("Airbag")]),
        ));
        let output = draw(&mut app, vec![]);
        let row = node(&output, "Airbag").expect("the song row is shown");
        draw(
            &mut app,
            vec![request(egui::accesskit::Action::ShowContextMenu, row)],
        );
        let output = draw(&mut app, vec![]);
        let copy = node(&output, "Copy link").expect("the menu offers the link");
        let output = draw(
            &mut app,
            vec![request(egui::accesskit::Action::Click, copy)],
        );
        assert!(output.commands.contains(&egui::OutputCommand::CopyText(
            "https://music.youtube.com/watch?v=Airbag".into()
        )));
    }

    #[test]
    fn a_songs_menu_opens_its_artist_and_album() {
        let mut app = App::new(Backend::offline("offline"));
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        theme::apply(&ctx, &app.palette);
        app.apply(Action::Open(Page::Search));
        app.apply(Action::Search("airbag".into()));
        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            app.apply_actions();
            output.platform_output
        };
        let request = |action, target_node| {
            egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                action,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node,
                data: None,
            })
        };
        let node = |output: &egui::PlatformOutput, label: &str| {
            let tree = output.accesskit_update.as_ref().expect("accesskit is on");
            tree.nodes
                .iter()
                .find(|(_, node)| node.label() == Some(label))
                .map(|(id, _)| *id)
        };

        let mut airbag = song("Airbag");
        airbag.artists = vec![
            crate::backend::ArtistRef {
                id: None,
                name: "A guest".into(),
            },
            crate::backend::ArtistRef {
                id: Some("UC1".into()),
                name: "Radiohead".into(),
            },
        ];
        airbag.album = Some(crate::backend::AlbumRef {
            id: Some("MPRE1".into()),
            name: "OK Computer".into(),
        });
        while app.backend.poll().is_some() {}
        app.handle(searched(app.search.id, Kind::Songs, Ok(vec![airbag])));
        for (item, kind, id) in [
            ("Go to artist", DetailKind::Artist, "UC1"),
            ("Go to album", DetailKind::Album, "MPRE1"),
        ] {
            app.apply(Action::Open(Page::Search));
            let output = draw(&mut app, vec![]);
            let row = node(&output, "Airbag").expect("the song row is shown");
            draw(
                &mut app,
                vec![request(egui::accesskit::Action::ShowContextMenu, row)],
            );
            let output = draw(&mut app, vec![]);
            let go = node(&output, item).expect("the menu offers the page");
            draw(&mut app, vec![request(egui::accesskit::Action::Click, go)]);
            assert_eq!(app.page.detail_key(), Some((kind, id)), "{item}");
        }
    }

    #[test]
    fn dragging_an_up_next_song_reorders_the_queue() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline("offline"));
        theme::apply(&ctx, &app.palette);
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        let track = |id: &str, title: &str| crate::backend::PlayTrack {
            id: id.into(),
            title: title.into(),
            subtitle: "Radiohead".into(),
            artists: vec![],
            album: None,
            duration_secs: None,
            artwork: None,
        };
        for (id, title) in [("a", "Airbag"), ("b", "Bloom"), ("c", "Creep")] {
            app.apply(Action::AddToQueue(track(id, title)));
        }
        app.apply(Action::ToggleQueue);
        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 700.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            app.apply_actions();
            output
                .platform_output
                .accesskit_update
                .map(ui::scrolled::in_window)
        };
        let titles = |app: &App| -> Vec<String> {
            app.playback
                .queue
                .iter()
                .map(|item| item.track.title.clone())
                .collect()
        };
        draw(&mut app, vec![]);
        let tree = draw(&mut app, vec![]).expect("accesskit is on");
        // Each up-next row has a Remove button; drag from left of it.
        let mut removes: Vec<_> = tree
            .nodes
            .iter()
            .filter(|(_, node)| node.label() == Some("Remove"))
            .filter_map(|(_, node)| node.bounds())
            .collect();
        removes.sort_by(|a, b| a.y0.total_cmp(&b.y0));
        assert_eq!(removes.len(), 2, "two songs are up next");
        let row = |i: usize, dy: f32| {
            let b = removes[i];
            egui::pos2(b.x0 as f32 - 90.0, ((b.y0 + b.y1) / 2.0) as f32 + dy)
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let from = row(1, 0.0);
        let to = row(0, -20.0);
        draw(&mut app, vec![egui::Event::PointerMoved(from)]);
        draw(&mut app, vec![button(from, true)]);
        draw(&mut app, vec![egui::Event::PointerMoved(to)]);
        draw(&mut app, vec![button(to, false)]);
        assert_eq!(titles(&app), ["Airbag", "Creep", "Bloom"]);

        // Let go above the list, or give up with Escape: nothing moves.
        let above = egui::pos2(from.x, 5.0);
        let escape = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        for events in [
            [egui::Event::PointerMoved(above), button(above, false)],
            [egui::Event::PointerMoved(to), escape],
        ] {
            draw(&mut app, vec![egui::Event::PointerMoved(from)]);
            draw(&mut app, vec![button(from, true)]);
            let [moved, end] = events;
            draw(&mut app, vec![moved]);
            draw(&mut app, vec![end]);
            draw(&mut app, vec![button(to, false)]);
            assert_eq!(titles(&app), ["Airbag", "Creep", "Bloom"]);
        }

        // The playing song cannot be moved, nor anything in front of it.
        let playing = app.playback.queue[0].uid;
        let last = app.playback.queue[2].uid;
        app.apply(Action::MoveInQueue {
            uid: playing,
            before: None,
        });
        app.apply(Action::MoveInQueue {
            uid: last,
            before: Some(playing),
        });
        assert_eq!(titles(&app), ["Airbag", "Creep", "Bloom"]);
        app.apply(Action::MoveInQueue {
            uid: app.playback.queue[1].uid,
            before: None,
        });
        assert_eq!(titles(&app), ["Airbag", "Bloom", "Creep"]);
    }

    /// A signed-in app with `songs` in its queue, and the answer a fetched
    /// album gives.
    fn app_with_queue(songs: &[&str]) -> App {
        let mut app = App::new(Backend::offline("offline"));
        app.setup = Setup::Ready;
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        for id in songs {
            app.apply(Action::AddToQueue(
                crate::backend::PlayTrack::from_song_row(&song(id)),
            ));
        }
        app
    }

    fn album_answer(request: u64, songs: &[&str]) -> Event {
        let tracks = songs
            .iter()
            .map(|id| {
                let track = crate::backend::PlayTrack::from_song_row(&song(id));
                crate::backend::TrackRow::from_play_track(&track)
            })
            .collect();
        Event::CollectionLoaded {
            request,
            result: Ok(Detail::Album(crate::backend::AlbumDetail {
                id: "MPRE1".into(),
                title: "Album".into(),
                subtitle: String::new(),
                artwork: None,
                artists: vec![],
                description: None,
                tracks,
            })),
        }
    }

    fn queue_ids(app: &App) -> String {
        let queue = app.playback.queue.iter();
        queue.map(|item| item.track.id.as_str()).collect()
    }

    /// Picks a collection and returns the request its answer must carry.
    fn pick(app: &mut App, place: QueuePlace) -> u64 {
        app.apply(Action::QueueCollection {
            page: Page::detail(DetailKind::Album, "MPRE1".into(), "Album".into()),
            place,
            start: 0,
        });
        app.collection_request
    }

    #[test]
    fn picked_albums_reach_the_queue_in_the_order_they_were_picked() {
        let mut app = app_with_queue(&["a", "b"]);
        let last = pick(&mut app, QueuePlace::Last);
        let next = pick(&mut app, QueuePlace::Next);
        let another = pick(&mut app, QueuePlace::Last);
        assert!(app.playback.collection_notice().is_some());
        // The later answers wait for the first.
        app.handle(album_answer(another, &["x", "y"]));
        app.handle(album_answer(next, &["n", "m"]));
        assert_eq!(queue_ids(&app), "ab");
        app.handle(album_answer(last, &["p", "q"]));
        assert_eq!(queue_ids(&app), "anmbpqxy");
        assert_eq!(app.playback.current_id(), Some("a"), "a plays on");
        assert_eq!(app.playback.collection_notice(), None);

        // Play now takes over the queue, and what is picked after it follows.
        let now = pick(&mut app, QueuePlace::Now);
        let after = pick(&mut app, QueuePlace::Last);
        app.handle(album_answer(now, &["s", "t"]));
        app.handle(album_answer(after, &["u"]));
        assert_eq!(queue_ids(&app), "stu");
        assert_eq!(app.playback.current_id(), Some("s"));
    }

    #[test]
    fn a_picked_album_does_not_replace_what_the_user_played_since() {
        let mut app = app_with_queue(&["a", "b"]);
        // A song from the queue: only Play now is given up.
        let now = pick(&mut app, QueuePlace::Now);
        let last = pick(&mut app, QueuePlace::Last);
        app.handle(album_answer(last, &["p"]));
        app.apply(Action::JumpToQueue(app.playback.queue[1].uid));
        app.handle(album_answer(now, &["s"]));
        assert_eq!(queue_ids(&app), "abp");
        assert_eq!(app.playback.current_id(), Some("b"));

        // Another list, and stopping: all of it is.
        for since in [
            Action::PlayQueue {
                tracks: vec![crate::backend::PlayTrack::from_song_row(&song("z"))],
                start_index: 0,
                from: None,
            },
            Action::SignOut,
        ] {
            let now = pick(&mut app, QueuePlace::Now);
            let last = pick(&mut app, QueuePlace::Last);
            app.apply(since);
            let before = queue_ids(&app);
            app.handle(album_answer(now, &["s"]));
            app.handle(album_answer(last, &["p"]));
            assert_eq!(queue_ids(&app), before);
            assert_eq!(app.playback.collection_notice(), None);
        }
    }

    #[test]
    fn an_album_that_cannot_load_says_why_and_lets_later_ones_through() {
        let mut app = app_with_queue(&["a"]);
        let fails = pick(&mut app, QueuePlace::Now);
        let works = pick(&mut app, QueuePlace::Last);
        app.handle(album_answer(works, &["p"]));
        app.handle(Event::CollectionLoaded {
            request: fails,
            result: Err("No connection".into()),
        });
        assert_eq!(queue_ids(&app), "ap");
        assert_eq!(app.playback.current_id(), Some("a"));
        assert_eq!(
            app.playback.collection_error.as_deref(),
            Some("No connection")
        );

        // Nothing playable in it is a failure too.
        let empty = pick(&mut app, QueuePlace::Last);
        assert_eq!(app.playback.collection_error, None);
        app.handle(album_answer(empty, &[]));
        assert!(app.playback.collection_error.is_some());

        // One that fails while an earlier one loads still says so after that
        // one has started playing.
        let works = pick(&mut app, QueuePlace::Now);
        let fails = pick(&mut app, QueuePlace::Last);
        app.handle(album_answer(fails, &[]));
        app.handle(album_answer(works, &["s"]));
        assert_eq!(app.playback.current_id(), Some("s"));
        assert!(app.playback.collection_error.is_some());
    }

    fn playlist_page(songs: &[&str], token: &str) -> crate::backend::PlaylistPage {
        let tracks = songs.iter().map(|id| {
            let track = crate::backend::PlayTrack::from_song_row(&song(id));
            crate::backend::TrackRow::from_play_track(&track)
        });
        let next = || crate::backend::PlaylistContinuation::TvBrowse {
            token: token.into(),
        };
        crate::backend::PlaylistPage {
            tracks: tracks.collect(),
            next_page: (!token.is_empty()).then(next),
        }
    }

    /// The first songs of a playlist, with more under `token` unless empty.
    fn playlist_answer(request: u64, songs: &[&str], token: &str) -> Event {
        let page = playlist_page(songs, token);
        Event::CollectionLoaded {
            request,
            result: Ok(Detail::Playlist(crate::backend::PlaylistDetail {
                id: "VLPL1".into(),
                title: "Long".into(),
                subtitle: String::new(),
                artwork: None,
                description: None,
                tracks: page.tracks,
                next_page: page.next_page,
            })),
        }
    }

    fn page_answer(request: u64, songs: &[&str], token: &str) -> Event {
        Event::CollectionPageLoaded {
            request,
            result: Ok(playlist_page(songs, token)),
        }
    }

    #[test]
    fn add_to_queue_takes_every_page_of_a_long_playlist() {
        let (first, page) = (playlist_answer, page_answer);

        // Songs join as they come. The first ones let later picks through,
        // and the rest still go before those.
        let mut app = app_with_queue(&["a"]);
        let long = pick(&mut app, QueuePlace::Last);
        let album = pick(&mut app, QueuePlace::Last);
        app.handle(first(long, &["p"], "2"));
        app.handle(album_answer(album, &["x"]));
        assert_eq!(queue_ids(&app), "apx");
        app.handle(page(long, &["q", "r"], "3"));
        assert_eq!(queue_ids(&app), "apqrx");
        assert!(app.playback.collection_notice().is_some());
        app.handle(page(long, &["s"], ""));
        assert_eq!(queue_ids(&app), "apqrsx");
        assert_eq!(app.playback.collection_notice(), None);

        // A page that starts the playlist over adds only what is new, also
        // when a song was removed meanwhile. Songs the playlist repeats stay.
        for removed in [None, Some("3"), Some("p")] {
            let mut app = app_with_queue(&["a"]);
            let long = pick(&mut app, QueuePlace::Last);
            let start = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "o", "p"];
            app.handle(first(long, &start, "2"));
            if let Some(id) = removed {
                let edits = app.playlist_edits.entry("PL1".into()).or_default();
                edits.insert(id.into(), (Instant::now(), PlaylistEdit::Removed));
            }
            let mut over = start;
            over[11] = "q";
            app.handle(page(long, &over, "3"));
            assert_eq!(queue_ids(&app), "a0123456789opq");
            app.handle(page(
                long,
                &["0", "1", "2", "4", "5", "6", "7", "8", "9", "o", "r"],
                "",
            ));
            assert_eq!(queue_ids(&app), "a0123456789opq012456789or");
        }

        // They stay together when the user removes or shuffles songs, but let
        // one picked to play next go first.
        let mut app = app_with_queue(&["a"]);
        let long = pick(&mut app, QueuePlace::Last);
        app.handle(first(long, &["p", "q"], "2"));
        app.apply(Action::AddToQueue(
            crate::backend::PlayTrack::from_song_row(&song("x")),
        ));
        app.apply(Action::RemoveFromQueue(app.playback.queue[2].uid));
        app.handle(page(long, &["r"], "3"));
        assert_eq!(queue_ids(&app), "aprx");
        app.apply(Action::ToggleShuffle);
        app.handle(page(long, &["s"], "4"));
        app.apply(Action::ToggleShuffle);
        assert_eq!(queue_ids(&app), "aprsx");
        app.apply(Action::JumpToQueue(app.playback.queue[3].uid));
        app.apply(Action::PlayNext(crate::backend::PlayTrack::from_song_row(
            &song("n"),
        )));
        app.apply(Action::ToggleShuffle);
        app.apply(Action::ToggleShuffle);
        app.handle(page(long, &["t"], ""));
        assert_eq!(queue_ids(&app), "aprsntx");
        // Once all are there, it can be dragged like any other.
        let uid = app.playback.queue[4].uid;
        app.apply(Action::MoveInQueue { uid, before: None });
        app.apply(Action::ToggleShuffle);
        app.apply(Action::ToggleShuffle);
        assert_eq!(queue_ids(&app), "aprstxn");

        // Also when shuffle goes off, on, and off again around a page.
        let mut app = app_with_queue(&["a"]);
        let long = pick(&mut app, QueuePlace::Last);
        app.handle(first(long, &["p"], "2"));
        app.apply(Action::AddToQueue(
            crate::backend::PlayTrack::from_song_row(&song("x")),
        ));
        app.apply(Action::JumpToQueue(app.playback.queue[2].uid));
        app.apply(Action::PlayNext(crate::backend::PlayTrack::from_song_row(
            &song("n"),
        )));
        for _ in 0..3 {
            app.apply(Action::ToggleShuffle);
        }
        app.handle(page(long, &["q", "r"], ""));
        app.apply(Action::ToggleShuffle);
        assert_eq!(queue_ids(&app), "apxnqr");

        // A queue that ran out waiting for a page plays on, but one that an
        // error stopped does not.
        for error in [None, Some("Broken".to_string())] {
            let mut app = app_with_queue(&["a"]);
            let long = pick(&mut app, QueuePlace::Last);
            app.handle(first(long, &["p"], "2"));
            app.apply(Action::JumpToQueue(app.playback.queue[1].uid));
            let failed = error.is_some();
            app.handle_player_event(PlayerEvent::TrackEnded {
                generation: app.playback.generation,
                error,
            });
            // Repeat only keeps Autoplay from going on.
            app.apply(Action::CycleRepeat);
            app.handle(page(long, &["q"], ""));
            assert_eq!(queue_ids(&app), "apq");
            let current = app.playback.current_id();
            assert_eq!(current, Some(if failed { "p" } else { "q" }));
            assert_eq!(app.playback.error.is_some(), failed);
        }

        // Nor does one the user stopped, which still gets the rest.
        let mut app = app_with_queue(&["a"]);
        let long = pick(&mut app, QueuePlace::Last);
        app.handle(first(long, &["p"], "2"));
        app.apply(Action::JumpToQueue(app.playback.queue[1].uid));
        app.stop_playback();
        app.handle(page(long, &["q"], ""));
        assert_eq!(queue_ids(&app), "apq");
        assert_eq!(app.playback.status, PlayStatus::Stopped);

        // Signing out drops the rest, rather than asking to sign in for it.
        let long = pick(&mut app, QueuePlace::Last);
        app.handle(first(long, &["r"], "2"));
        app.apply(Action::SignOut);
        app.handle(page(long, &["s"], ""));
        assert!(!app.playback.needs_sign_in_prompt);

        // One that stops early keeps what came and says so.
        let mut app = app_with_queue(&["a"]);
        let long = pick(&mut app, QueuePlace::Last);
        app.handle(first(long, &["t"], "2"));
        app.handle(Event::CollectionPageLoaded {
            request: long,
            result: Err("No connection".into()),
        });
        assert_eq!(queue_ids(&app), "at");
        let why = app.playback.collection_error.as_deref();
        assert_eq!(why, Some("Only part of Album was added. No connection"));

        // So does one whose pages lead back to an earlier one.
        let long = pick(&mut app, QueuePlace::Last);
        app.handle(first(long, &["u"], "2"));
        app.handle(page(long, &["u"], "2"));
        assert_eq!(queue_ids(&app), "atu");
        assert_eq!(app.playback.collection_notice(), None);
        assert!(app.playback.collection_error.is_some());

        // Clear up next stops one still loading.
        let long = pick(&mut app, QueuePlace::Last);
        app.handle(first(long, &["w"], "2"));
        app.apply(Action::ClearUpNext);
        app.handle(page(long, &["y"], ""));
        assert_eq!(queue_ids(&app), "a");
    }

    #[test]
    fn playing_from_a_playlists_page_starts_at_once_and_takes_the_rest() {
        let mut app = app_with_queue(&["a"]);
        app.page = Page::detail(DetailKind::Playlist, "VLPL1".into(), "Long".into());
        let Event::CollectionLoaded { result, .. } = playlist_answer(0, &["p", "q"], "3") else {
            unreachable!();
        };
        app.detail.current = Some(DetailLoad::Loaded(result.unwrap()));
        app.detail.seen_tv_continuations.insert("2".into());
        // The page's own Play button.
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        theme::apply(&ctx, &app.palette);
        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1000.0, 700.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| app.draw_frame(ui),
            );
            output.textures_delta.clear();
            output
                .platform_output
                .accesskit_update
                .map(ui::scrolled::in_window)
        };
        draw(&mut app, vec![]);
        let tree = draw(&mut app, vec![]).unwrap();
        let mut plays = tree.nodes.iter().filter(|(_, node)| {
            // The player bar's is at the bottom.
            node.label() == Some("Play") && node.bounds().is_some_and(|b| b.y1 < 350.0)
        });
        let (play, _) = plays.next().expect("the page has a Play button");
        assert!(plays.next().is_none());
        let click = egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
            action: egui::accesskit::Action::Click,
            target_tree: egui::accesskit::TreeId::ROOT,
            target_node: *play,
            data: None,
        });
        draw(&mut app, vec![click]);
        assert_eq!(queue_ids(&app), "pq", "at once, though not cached");
        assert_eq!(app.playback.current_id(), Some("p"));
        let request = app.collection_request;
        app.handle(page_answer(request, &["r"], "4"));
        assert_eq!(queue_ids(&app), "pqr");
        // A page that leads back to one the open page had is a loop.
        app.handle(page_answer(request, &["p"], "2"));
        assert_eq!(queue_ids(&app), "pqr");
        assert!(app.playback.collection_error.is_some());

        // Double-clicking a song starts there, with the whole playlist queued
        // around it. This one lists "p" twice and has a song that cannot play.
        let Some(DetailLoad::Loaded(Detail::Playlist(playlist))) = &mut app.detail.current else {
            unreachable!();
        };
        let mut gone = playlist.tracks[0].clone();
        gone.id.clear();
        playlist.tracks.insert(0, gone);
        playlist
            .tracks
            .extend(playlist_page(&["p", "s"], "").tracks);
        for shuffle in [false, true] {
            if shuffle {
                app.apply(Action::ToggleShuffle);
            }
            let tree = draw(&mut app, vec![]).unwrap();
            let rows = tree.nodes.iter().filter(|(_, node)| {
                // Not the player bar's title.
                node.label() == Some("p") && node.bounds().is_some_and(|b| b.y1 < 600.0)
            });
            let bounds = rows.filter_map(|(_, node)| node.bounds());
            let last = bounds.max_by(|a, b| a.y0.total_cmp(&b.y0)).unwrap();
            let pos = egui::pos2(last.x1 as f32 - 60.0, ((last.y0 + last.y1) / 2.0) as f32);
            // Long enough after the last click not to be a third one.
            for _ in 0..60 {
                draw(&mut app, vec![egui::Event::PointerMoved(pos)]);
            }
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            for pressed in [true, false, true, false] {
                draw(&mut app, vec![button(pressed)]);
            }
            if !shuffle {
                assert_eq!(queue_ids(&app), "pqps");
                assert_eq!(app.playback.index, Some(2), "the one clicked");
            }
            assert_eq!(app.playback.current_id(), Some("p"));
            let generation = app.playback.generation;
            app.handle(page_answer(app.collection_request, &["t", "u"], ""));
            if shuffle {
                assert_eq!(app.playback.index, Some(0));
                app.apply(Action::ToggleShuffle);
                assert_eq!(queue_ids(&app), "ppqstu");
            } else {
                assert_eq!(queue_ids(&app), "pqpstu");
            }
            assert_eq!(app.playback.generation, generation, "p plays on");
            assert_eq!(app.playback.playing_from(), Some("VLPL1"));
        }
    }

    #[test]
    fn play_now_takes_every_page_of_a_long_playlist() {
        let play = |app: &mut App| {
            app.apply(Action::QueueCollection {
                page: Page::detail(DetailKind::Playlist, "VLPL1".into(), "Long".into()),
                place: QueuePlace::Now,
                start: 0,
            });
            app.collection_request
        };
        // The first songs replace the queue and play; the rest join them, and
        // are the playlist's too.
        let mut app = app_with_queue(&["a", "b"]);
        let long = play(&mut app);
        let album = pick(&mut app, QueuePlace::Last);
        app.handle(playlist_answer(long, &["p", "q"], "2"));
        app.handle(album_answer(album, &["x"]));
        assert_eq!(queue_ids(&app), "pqx");
        let generation = app.playback.generation;
        app.apply(Action::JumpToQueue(app.playback.queue[1].uid));
        app.handle(page_answer(long, &["r", "s"], "3"));
        app.handle(page_answer(long, &["t"], ""));
        assert_eq!(queue_ids(&app), "pqrstx");
        assert_eq!(app.playback.current_id(), Some("q"));
        assert_eq!(app.playback.generation, generation + 1, "q plays on");
        assert_eq!(app.playback.collection_notice(), None);
        app.apply(Action::JumpToQueue(app.playback.queue[4].uid));
        assert_eq!(app.playback.playing_from(), Some("VLPL1"));
        app.apply(Action::JumpToQueue(app.playback.queue[5].uid));
        assert_eq!(app.playback.playing_from(), None);

        // Playing something else drops the rest.
        let long = play(&mut app);
        app.handle(playlist_answer(long, &["p"], "2"));
        app.apply(Action::PlayQueue {
            tracks: vec![crate::backend::PlayTrack::from_song_row(&song("z"))],
            start_index: 0,
            from: None,
        });
        app.handle(page_answer(long, &["q"], ""));
        assert_eq!(queue_ids(&app), "z");

        // Unless that cannot load, so the playlist plays on.
        for loads in [true, false] {
            let long = play(&mut app);
            app.handle(playlist_answer(long, &["p"], "2"));
            let album = pick(&mut app, QueuePlace::Now);
            app.handle(page_answer(long, &["q"], "3"));
            app.handle(album_answer(album, if loads { &["x"] } else { &[] }));
            app.handle(page_answer(long, &["r"], ""));
            assert_eq!(queue_ids(&app), if loads { "x" } else { "pqr" });
        }

        // Shuffle mixes the later songs in, after one picked to play next and
        // before an album added since. Turning it off puts them in order.
        let mut app = app_with_queue(&["a"]);
        app.apply(Action::ToggleShuffle);
        let long = play(&mut app);
        let album = pick(&mut app, QueuePlace::Last);
        app.handle(playlist_answer(
            long,
            &["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"],
            "2",
        ));
        app.handle(album_answer(album, &["x"]));
        app.apply(Action::PlayNext(crate::backend::PlayTrack::from_song_row(
            &song("n"),
        )));
        let before = queue_ids(&app);
        let more: Vec<String> = ('A'..='Z').map(String::from).collect();
        let more: Vec<&str> = more.iter().map(String::as_str).collect();
        app.handle(page_answer(long, &more, ""));
        let queue = queue_ids(&app);
        assert!(queue.starts_with("0n") && queue.ends_with('x'), "{queue}");
        let old: String = queue.chars().filter(|c| !c.is_uppercase()).collect();
        assert_eq!(old, before);
        let mixed = &queue[2..queue.len() - 1];
        let added: String = mixed.chars().filter(|c| c.is_uppercase()).collect();
        assert_eq!(added.len(), 26);
        assert_ne!(added, more.concat());
        assert!(!mixed.ends_with(&added), "mixed in, not after: {queue}");
        app.apply(Action::ToggleShuffle);
        assert_eq!(queue_ids(&app), format!("0n123456789{}x", more.concat()));

        // Also when its first songs were removed meanwhile.
        let mut app = app_with_queue(&["a"]);
        app.apply(Action::ToggleShuffle);
        let long = play(&mut app);
        app.handle(playlist_answer(long, &["0"], "2"));
        for id in ["x", "y"] {
            let track = crate::backend::PlayTrack::from_song_row(&song(id));
            app.apply(Action::AddToQueue(track));
        }
        app.apply(Action::JumpToQueue(app.playback.queue[1].uid));
        app.apply(Action::RemoveFromQueue(app.playback.queue[0].uid));
        app.handle(page_answer(long, &more, ""));
        assert_ne!(queue_ids(&app), format!("xy{}", more.concat()));
        app.apply(Action::ToggleShuffle);
        assert_eq!(queue_ids(&app), format!("xy{}", more.concat()));

        // Play next still takes only the first songs.
        let long = pick(&mut app, QueuePlace::Next);
        app.handle(playlist_answer(long, &["p"], "2"));
        assert_eq!(app.playback.collection_notice(), None);
    }

    #[test]
    fn autoplay_waits_for_a_picked_album() {
        let end = |app: &mut App| {
            let generation = app.playback.generation;
            app.handle_player_event(PlayerEvent::TrackEnded {
                generation,
                error: None,
            });
        };
        let mut app = app_with_queue(&["a"]);
        let works = pick(&mut app, QueuePlace::Last);
        end(&mut app);
        assert_eq!(app.playback.radio, Radio::None);
        app.handle(album_answer(works, &["p"]));
        assert_eq!(app.playback.current_id(), Some("p"));

        // It carries on after all when the album cannot load.
        let fails = pick(&mut app, QueuePlace::Last);
        end(&mut app);
        assert_eq!(app.playback.radio, Radio::None);
        app.handle(album_answer(fails, &[]));
        let Radio::Loading { request, .. } = app.playback.radio else {
            panic!("autoplay fetches a radio");
        };
        app.handle(Event::RadioLoaded {
            request,
            result: Ok(vec![crate::backend::PlayTrack::from_song_row(&song("r"))]),
        });
        assert_eq!(app.playback.current_id(), Some("r"));

        // One picked while Autoplay already looks for songs goes first too.
        app.apply(Action::ClearUpNext);
        end(&mut app);
        let Radio::Loading { request, .. } = app.playback.radio else {
            panic!("autoplay fetches a radio");
        };
        let works = pick(&mut app, QueuePlace::Last);
        app.handle(Event::RadioLoaded {
            request,
            result: Ok(vec![crate::backend::PlayTrack::from_song_row(&song("x"))]),
        });
        app.handle(album_answer(works, &["q"]));
        assert_eq!(app.playback.current_id(), Some("q"));
    }

    #[test]
    fn clear_up_next_beats_a_picked_album_that_lands_in_the_same_frame() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = app_with_queue(&["a"]);
        theme::apply(&ctx, &app.palette);
        app.queue_open = true;
        let last = pick(&mut app, QueuePlace::Last);
        // The offline backend's own answer.
        while app.backend.poll().is_some() {}
        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 700.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            output.platform_output
        };
        draw(&mut app, vec![]);
        let tree = draw(&mut app, vec![]).accesskit_update.unwrap();
        let (clear, _) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Clear up next"))
            .expect("the button is shown");
        let click = egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
            action: egui::accesskit::Action::Click,
            target_tree: egui::accesskit::TreeId::ROOT,
            target_node: *clear,
            data: None,
        });
        app.backend.push_event_for_test(album_answer(last, &["p"]));
        draw(&mut app, vec![click]);
        assert_eq!(queue_ids(&app), "a");
        assert_eq!(app.playback.collection_notice(), None);
    }

    /// Right-clicks the card or row called `title` on the open page and picks
    /// `item` from its menu. Gives nothing when the menu does not have it.
    fn choose(
        ctx: &egui::Context,
        app: &mut App,
        title: &str,
        item: &str,
    ) -> Option<egui::PlatformOutput> {
        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 1000.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            app.apply_actions();
            output.platform_output
        };
        // On the page: the sidebar lists the user's playlists too.
        let node = |output: &egui::PlatformOutput, label: &str| {
            let tree = output.accesskit_update.clone().expect("accesskit is on");
            let tree = ui::scrolled::in_window(tree);
            let mut nodes = tree.nodes.iter();
            nodes.find_map(|(id, node)| {
                let bounds = node.bounds().filter(|bounds| bounds.x0 > 220.0)?;
                (node.label() == Some(label)).then_some((*id, bounds))
            })
        };
        let (_, at) = node(&draw(app, vec![]), title).expect("it is on the page");
        let pos = egui::pos2(at.x0 as f32 + 20.0, at.y0 as f32 + 20.0);
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        draw(app, vec![egui::Event::PointerMoved(pos), button(true)]);
        draw(app, vec![button(false)]);
        let target = node(&draw(app, vec![]), item).map(|(id, _)| id);
        let click = target.map(|target_node| {
            egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                action: egui::accesskit::Action::Click,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node,
                data: None,
            })
        });
        let output = click.map(|click| draw(app, vec![click]));
        egui::Popup::close_all(ctx);
        output
    }

    #[test]
    fn album_and_playlist_cards_have_a_menu_and_artist_cards_do_not() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = app_with_queue(&["a"]);
        theme::apply(&ctx, &app.palette);
        let card = |id: &str, title: &str| Row {
            id: id.into(),
            ..song(title)
        };
        let mut album = card("MPRE1", "Kid A");
        album.artists = vec![crate::backend::ArtistRef {
            id: Some("UC1".into()),
            name: "Radiohead".into(),
        }];
        app.home.state = HomeLoad::Loaded(crate::backend::HomeFeed {
            new_releases: vec![album],
            top_artists: vec![card("UC2", "Björk")],
            charts: vec![card("VLPL1", "Top 100")],
        });
        for (item, place) in [
            ("Play next", QueuePlace::Next),
            ("Add to queue", QueuePlace::Last),
            ("Play now", QueuePlace::Now),
        ] {
            choose(&ctx, &mut app, "Kid A", item).expect("the album's menu has it");
            let picked = app.playback.collections.back().expect("it is loading");
            assert_eq!((picked.title.as_str(), picked.place), ("Kid A", place));
            assert_eq!(app.page, Page::Home, "the album does not open");
        }
        for (card, link) in [
            ("Kid A", "https://music.youtube.com/browse/MPRE1"),
            ("Top 100", "https://music.youtube.com/playlist?list=PL1"),
        ] {
            let output = choose(&ctx, &mut app, card, "Copy link").expect("the menu has it");
            let copied = egui::OutputCommand::CopyText(link.into());
            assert!(output.commands.contains(&copied), "{card}");
        }
        assert!(choose(&ctx, &mut app, "Björk", "Copy link").is_none());
        choose(&ctx, &mut app, "Kid A", "Go to artist").expect("its artist is known");
        assert_eq!(app.page.detail_key(), Some((DetailKind::Artist, "UC1")),);
    }

    #[test]
    fn album_and_playlist_rows_have_the_menu_of_their_cards() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = app_with_queue(&["a"]);
        theme::apply(&ctx, &app.palette);
        let row = |id: &str, title: &str| Row {
            id: id.into(),
            ..song(title)
        };
        let picks = |app: &mut App, title: &str| {
            choose(&ctx, app, title, "Add to queue").expect("the row's menu has it");
            let picked = app.playback.collections.back().expect("it is loading");
            assert_eq!(picked.title, title);
        };

        app.page = Page::Search;
        app.search.query = "a".into();
        for (kind, id, title) in [
            (Kind::Albums, "MPRE1", "Kid A"),
            (Kind::Playlists, "PL1", "Top 100"),
            (Kind::Artists, "UC2", "Björk"),
        ] {
            let rows = Results::Loaded(vec![row(id, title)]);
            app.search.results.insert(kind, rows);
        }
        app.search.kind = Kind::Albums;
        picks(&mut app, "Kid A");
        app.search.kind = Kind::Playlists;
        picks(&mut app, "Top 100");
        app.search.kind = Kind::Artists;
        assert!(choose(&ctx, &mut app, "Björk", "Add to queue").is_none());
        assert_eq!(app.page, Page::Search, "nothing opened");

        app.page = Page::Library;
        let section = |rows| {
            Ok(crate::backend::LibrarySection {
                rows,
                ..Default::default()
            })
        };
        app.library.state = LibraryLoad::Loaded(Box::new(crate::backend::LibraryData {
            playlists: section(vec![row("VLLM", "Liked Music"), row("VLPL2", "Late Night")]),
            albums: section(vec![row("MPRE2", "Amnesiac")]),
            artists: section(vec![row("UC3", "Portishead")]),
        }));
        app.library.tab = LibraryTab::Playlists;
        picks(&mut app, "Liked Music");
        picks(&mut app, "Late Night");
        // A link to Liked Music would open someone else's own.
        assert!(choose(&ctx, &mut app, "Liked Music", "Copy link").is_none());
        choose(&ctx, &mut app, "Late Night", "Copy link").expect("it can be shared");
        app.library.tab = LibraryTab::Albums;
        picks(&mut app, "Amnesiac");
        app.library.tab = LibraryTab::Artists;
        assert!(choose(&ctx, &mut app, "Portishead", "Add to queue").is_none());
        assert_eq!(app.page, Page::Library, "nothing opened");

        // Rows in the same place on two tabs are told apart, so a menu left
        // open while the tab changes does not act on the other one's row.
        let row_id = |app: &mut App, title: &str| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 1000.0),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            let tree = ui::scrolled::in_window(output.platform_output.accesskit_update.unwrap());
            let mut nodes = tree.nodes.iter();
            let on_page = |node: &egui::accesskit::Node| {
                node.label() == Some(title) && node.bounds().is_some_and(|b| b.x0 > 220.0)
            };
            nodes.find(|(_, node)| on_page(node)).unwrap().0
        };
        app.library.tab = LibraryTab::Playlists;
        let playlist = row_id(&mut app, "Liked Music");
        app.library.tab = LibraryTab::Albums;
        assert_ne!(playlist, row_id(&mut app, "Amnesiac"));
        app.page = Page::Search;
        app.search.kind = Kind::Albums;
        let album = row_id(&mut app, "Kid A");
        app.search.kind = Kind::Playlists;
        assert_ne!(album, row_id(&mut app, "Top 100"));
    }

    #[test]
    fn alt_arrows_move_the_focused_up_next_song() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline("offline"));
        theme::apply(&ctx, &app.palette);
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        for id in ["a", "b", "c", "d"] {
            app.apply(Action::AddToQueue(crate::backend::PlayTrack {
                id: id.into(),
                title: id.into(),
                subtitle: "Radiohead".into(),
                artists: vec![],
                album: None,
                duration_secs: None,
                artwork: None,
            }));
        }
        app.apply(Action::ToggleQueue);
        // Too short to show the whole queue.
        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 360.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            app.apply_actions();
        };
        let order = |app: &App| -> String {
            let queue = app.playback.queue.iter();
            queue.map(|item| item.track.id.as_str()).collect()
        };
        let alt = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::ALT,
        };
        let (up, down) = (alt(egui::Key::ArrowUp), alt(egui::Key::ArrowDown));

        // No song has focus: nothing moves.
        draw(&mut app, vec![]);
        draw(&mut app, vec![down.clone()]);
        assert_eq!(order(&app), "abcd");

        let in_view = |app: &mut App, id| {
            // A scroll takes a few frames to show.
            for _ in 0..3 {
                draw(app, vec![]);
            }
            let row = ctx.read_response(id).expect("the row is drawn");
            row.interact_rect.height() >= row.rect.height()
        };

        // A row off screen comes into view when it gets focus.
        let last = egui::Id::new(("queue_row", app.playback.queue[3].uid));
        assert!(!in_view(&mut app, last));
        ctx.memory_mut(|m| m.request_focus(last));
        draw(&mut app, vec![]);
        assert!(in_view(&mut app, last));

        let row = egui::Id::new(("queue_row", app.playback.queue[1].uid));
        ctx.memory_mut(|m| m.request_focus(row));
        draw(&mut app, vec![]);
        // Focus goes with the song, so it can be moved again. It stops at
        // the end of the queue and behind the playing song.
        for (events, expected) in [
            (vec![down.clone()], "acbd"),
            (vec![down.clone()], "acdb"),
            (vec![down], "acdb"),
            (vec![up.clone(), up.clone()], "abcd"),
            (vec![up], "abcd"),
        ] {
            draw(&mut app, events);
            assert_eq!(order(&app), expected);
            assert!(ctx.memory(|m| m.has_focus(row)));
            assert!(in_view(&mut app, row), "{expected}");
        }
    }

    #[test]
    fn queued_songs_and_the_playing_one_have_the_song_menu() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline("offline"));
        theme::apply(&ctx, &app.palette);
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        for title in ["Airbag", "Bloom", "Creep"] {
            app.apply(Action::AddToQueue(
                crate::backend::PlayTrack::from_song_row(&song(title)),
            ));
        }
        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 700.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            app.apply_actions();
            ui::scrolled::in_window(output.platform_output.accesskit_update.expect("accesskit"))
        };
        let find = |tree: &egui::accesskit::TreeUpdate, label: &str| {
            tree.nodes
                .iter()
                .find(|(_, node)| {
                    node.role() == egui::accesskit::Role::Button && node.label() == Some(label)
                })
                .map(|(id, node)| (*id, node.bounds()))
        };
        let request = |action, target_node| {
            egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                action,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node,
                data: None,
            })
        };
        let choose = |app: &mut App, title: &str, item: &str| {
            let tree = draw(app, vec![]);
            let (row, _) = find(&tree, title).expect("the song is shown");
            draw(
                app,
                vec![request(egui::accesskit::Action::ShowContextMenu, row)],
            );
            let tree = draw(app, vec![]);
            let (item, _) = find(&tree, item).expect("the menu has the item");
            draw(app, vec![request(egui::accesskit::Action::Click, item)]);
            draw(app, vec![]);
        };
        let titles = |app: &App| -> Vec<String> {
            let queue = app.playback.queue.iter();
            queue.map(|item| item.track.title.clone()).collect()
        };

        // Play next moves a queued song rather than adding it twice, and
        // turning shuffle off does not move it back.
        app.apply(Action::ToggleQueue);
        app.apply(Action::ToggleShuffle);
        choose(&mut app, "Creep", "Play next");
        assert_eq!(titles(&app), ["Airbag", "Creep", "Bloom"]);
        app.apply(Action::ToggleShuffle);
        assert_eq!(titles(&app), ["Airbag", "Creep", "Bloom"]);
        choose(&mut app, "Creep", "Play now");
        assert_eq!(app.playback.current_id(), Some("Creep"));
        assert_eq!(titles(&app), ["Airbag", "Creep", "Bloom"]);
        app.apply(Action::ToggleQueue);

        // In the bar, a right-click on the title opens it too.
        let tree = draw(&mut app, vec![]);
        let title = tree
            .nodes
            .iter()
            .find(|(_, node)| {
                node.role() == egui::accesskit::Role::Label && node.value() == Some("Creep")
            })
            .and_then(|(_, node)| node.bounds())
            .expect("the bar shows the title");
        let pos = egui::pos2(title.x0 as f32 + 5.0, title.y0 as f32 + 5.0);
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        draw(&mut app, vec![egui::Event::PointerMoved(pos)]);
        draw(&mut app, vec![button(true)]);
        draw(&mut app, vec![button(false)]);
        let tree = draw(&mut app, vec![]);
        assert!(find(&tree, "Play next").is_some(), "the menu opened");
        assert!(
            find(&tree, "Play now").is_none(),
            "the song already plays now"
        );
        // Its radio replaces what is up next and keeps the song playing.
        let (radio, _) = find(&tree, "Start radio").expect("the menu offers a radio");
        let (uid, generation) = (app.playback.queue[1].uid, app.playback.generation);
        draw(
            &mut app,
            vec![request(egui::accesskit::Action::Click, radio)],
        );
        assert_eq!(titles(&app), ["Airbag", "Creep"]);
        assert_eq!(app.playback.queue[1].uid, uid);
        assert_eq!(app.playback.generation, generation);
    }

    #[test]
    fn typing_in_a_playlists_find_box_stays_in_it() {
        use crate::backend::{PlaylistDetail, TrackRow};

        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline("offline"));
        theme::apply(&ctx, &app.palette);
        app.apply(Action::Open(Page::detail(
            DetailKind::Playlist,
            "PL1".into(),
            "Mix".into(),
        )));
        app.detail.current = Some(DetailLoad::Loaded(Detail::Playlist(PlaylistDetail {
            id: "PL1".into(),
            title: "Mix".into(),
            subtitle: "Playlist".into(),
            artwork: None,
            description: None,
            tracks: vec![TrackRow {
                id: "t1".into(),
                number: None,
                title: "Airbag".into(),
                subtitle: "Radiohead".into(),
                length: None,
                duration_secs: None,
                artwork: None,
                artists: Vec::new(),
                album: None,
            }],
            next_page: None,
        })));
        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 700.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            app.apply_actions();
            output
                .platform_output
                .accesskit_update
                .map(ui::scrolled::in_window)
        };
        while app.backend.poll().is_some() {}
        draw(&mut app, vec![]);
        let tree = draw(&mut app, vec![]).expect("accesskit is on");
        let bounds = tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == egui::accesskit::Role::TextInput)
            .and_then(|(_, node)| node.bounds())
            .expect("the find box is shown");
        let at = egui::pos2((bounds.x0 + 10.0) as f32, (bounds.y0 + 5.0) as f32);
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        draw(&mut app, vec![egui::Event::PointerMoved(at), button(true)]);
        draw(&mut app, vec![button(false)]);
        draw(&mut app, vec![]);
        // "m" would mute the player if the box had not kept the focus.
        draw(
            &mut app,
            vec![
                egui::Event::Key {
                    key: egui::Key::M,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Text("m".into()),
            ],
        );
        assert!(!app.playback.muted);
        let typed: Option<String> = ctx.data(|data| data.get_temp(ui::detail::find_id("PL1")));
        assert_eq!(typed.as_deref(), Some("m"));
    }

    #[test]
    fn a_screen_reader_opens_a_song_menu_and_starts_a_radio() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline("offline"));
        theme::apply(&ctx, &app.palette);
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        app.apply(Action::Open(Page::Search));
        app.apply(Action::Search("airbag".into()));
        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                events: release_enter_after_tap(events),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            app.apply_actions();
            output
                .platform_output
                .accesskit_update
                .expect("accesskit is on")
        };
        let key = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let node = |tree: &egui::accesskit::TreeUpdate, label: &str| {
            tree.nodes
                .iter()
                .find(|(_, node)| node.label() == Some(label))
                .map(|(id, node)| (*id, node.clone()))
        };
        let focused_label = |tree: &egui::accesskit::TreeUpdate| {
            tree.nodes
                .iter()
                .find(|(id, _)| *id == tree.focus)
                .and_then(|(_, node)| node.label().map(str::to_string))
        };

        // Drop this offline backend's own failed answer.
        while app.backend.poll().is_some() {}
        app.handle(searched(
            app.search.id,
            Kind::Songs,
            Ok(vec![song("Airbag")]),
        ));
        let tree = draw(&mut app, vec![]);
        let (row, row_node) = node(&tree, "Airbag").expect("the song row is shown");
        assert!(
            row_node.supports_action(egui::accesskit::Action::ShowContextMenu),
            "screen readers can open the row's menu"
        );
        draw(
            &mut app,
            vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::ShowContextMenu,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: row,
                    data: None,
                },
            )],
        );
        let tree = draw(&mut app, vec![]);
        assert_eq!(focused_label(&tree).as_deref(), Some("Play now"));
        let (radio, _) = node(&tree, "Start radio").expect("the menu offers a radio");
        draw(
            &mut app,
            vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Focus,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: radio,
                    data: None,
                },
            )],
        );
        draw(&mut app, vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
        assert_eq!(app.playback.current_id(), Some("Airbag"));
        assert!(matches!(
            app.playback.radio,
            Radio::Loading { .. } | Radio::Failed(_)
        ));

        // The Queue panel's button reaches a radio from the keyboard alone,
        // with no song menu, and keeps the playing song going.
        app.apply(Action::ClearUpNext);
        let playing = app.playback.queue[0].uid;
        app.apply(Action::ToggleQueue);
        draw(&mut app, vec![]);
        let mut found = false;
        for _ in 0..30 {
            let tree = draw(&mut app, vec![key(egui::Key::Tab, egui::Modifiers::NONE)]);
            if focused_label(&tree).as_deref() == Some("Start radio") {
                found = true;
                break;
            }
        }
        assert!(found, "Tab reaches the Queue panel's Start radio button");
        draw(&mut app, vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
        assert!(matches!(app.playback.radio, Radio::Loading { .. }));
        assert_eq!(
            app.playback.queue[0].uid, playing,
            "the song is not restarted"
        );
        assert_eq!(app.playback.index, Some(0));
    }

    #[test]
    fn loudness_is_asked_once_per_song_while_normalizing() {
        let mut app = App::new(Backend::offline("offline"));
        assert!(app.normalize_volume, "on by default");
        let song = |id: &str| crate::backend::PlayTrack {
            id: id.into(),
            title: "Song".into(),
            subtitle: "Artist".into(),
            artists: vec![],
            album: None,
            duration_secs: Some(200),
            artwork: None,
        };
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        app.apply(Action::PlayQueue {
            tracks: vec![song("a"), song("b"), song("c")],
            start_index: 0,
            from: None,
        });
        let asking = |app: &App| {
            let mut ids: Vec<_> = app.loudness_asking.iter().cloned().collect();
            ids.sort();
            ids
        };
        let answer = |app: &mut App, id: &str, result| {
            app.handle(Event::LoudnessLoaded {
                video_id: id.into(),
                result,
            });
        };
        let start = Instant::now();
        app.sync_loudness_at(start);
        assert_eq!(asking(&app), ["a", "b"], "the playing song and the next");
        answer(&mut app, "a", Ok(Some(6.0)));
        answer(&mut app, "b", Ok(None));
        app.sync_loudness_at(start);
        assert!(
            asking(&app).is_empty(),
            "answered songs are not asked again"
        );

        // Forgotten by the player (it keeps only so many): asked again.
        app.player = PlayerController::noop(1.0);
        app.sync_loudness_at(start);
        assert_eq!(asking(&app), ["a", "b"]);

        // A failed ask waits a while, then is tried again.
        answer(&mut app, "a", Err("offline".into()));
        answer(&mut app, "b", Ok(None));
        app.sync_loudness_at(start + Duration::from_secs(1));
        assert!(asking(&app).is_empty(), "not on every frame");
        app.sync_loudness_at(start + LOUDNESS_RETRY + Duration::from_secs(1));
        assert_eq!(asking(&app), ["a"], "tried again later");
        answer(&mut app, "a", Ok(Some(6.0)));

        app.apply(Action::ToggleNormalizeVolume);
        assert!(!app.current_settings().normalize_volume, "saved off");
        app.apply(Action::NextTrack);
        app.sync_loudness_at(start);
        assert!(asking(&app).is_empty(), "off asks nothing");
        app.apply(Action::ToggleNormalizeVolume);
        app.sync_loudness_at(start);
        assert_eq!(asking(&app), ["c"], "back on, the next is asked");

        // A queue kept from last time waits, until its song is downloaded
        // ahead: then the loudness must be there before Play.
        app.loudness_asking.clear();
        app.restore_session(crate::session::Session {
            queue: vec![song("d")],
            index: 0,
            position_secs: 30,
        });
        app.sync_loudness_at(start);
        assert!(asking(&app).is_empty());
        app.sync_restored_song();
        app.sync_loudness_at(start);
        assert_eq!(asking(&app), ["d"]);
    }

    #[test]
    fn a_picked_accent_shows_at_once_is_kept_across_themes_and_resets() {
        let ctx = egui::Context::default();
        let mut app = App::new(Backend::offline("offline"));
        let teal = [0x14, 0x8a, 0x8a];
        app.apply(Action::SetAccent(Some(teal)));
        app.apply(Action::SetTheme(ThemeMode::System));
        for (system_theme, theme) in [
            (egui::Theme::Light, Palette::light()),
            (egui::Theme::Dark, Palette::dark()),
        ] {
            // The first frame applies the change, the next draws with it.
            for _ in 0..2 {
                let input = egui::RawInput {
                    system_theme: Some(system_theme),
                    ..Default::default()
                };
                let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
                output.textures_delta.clear();
            }
            assert_eq!(app.palette, theme.with_accent(Some(teal)));
            let selected = ctx.global_style().visuals.selection.bg_fill;
            assert_eq!(selected, app.palette.accent, "egui's own widgets too");
        }
        assert_eq!(app.current_settings().accent, Some(teal));

        app.apply(Action::SetTheme(ThemeMode::Lilac));
        app.apply(Action::SetAccent(None));
        assert_eq!(app.palette, Palette::lilac());
        assert_eq!(app.current_settings().accent, None);
    }

    #[test]
    fn the_sleep_timer_pauses_when_it_runs_out() {
        let mut app = playing(["a", "b"]);
        let now = Instant::now();
        let minutes = |m: u64| Duration::from_secs(m * 60);
        app.apply(Action::SetSleep(Some(SleepTimer::At(now + minutes(15)))));
        assert_eq!(app.sync_sleep(now), Some(minutes(1)));
        assert_eq!(
            app.sync_sleep(now + Duration::from_secs(70)),
            Some(Duration::from_secs(50)),
            "looked at again when the minutes left change"
        );
        assert_eq!(app.playback.status, PlayStatus::Playing);

        app.sync_sleep(now + minutes(15));
        assert_eq!(app.playback.status, PlayStatus::Paused);
        assert_eq!(app.playback.sleep, None, "once only");

        // Already paused, it stays paused rather than starting to play.
        app.apply(Action::SetSleep(Some(SleepTimer::At(now))));
        app.sync_sleep(now);
        assert_eq!(app.playback.status, PlayStatus::Paused);
    }

    #[test]
    fn the_sleep_timer_works_while_the_window_is_hidden() {
        let mut app = playing(["a", "b"]);
        app.apply(Action::SetSleep(Some(SleepTimer::At(Instant::now()))));
        app.tick_hidden(&egui::Context::default());
        assert_eq!(app.playback.status, PlayStatus::Paused);
    }

    #[test]
    fn sleeping_after_the_song_plays_nothing_more() {
        let mut app = playing(["a", "b"]);
        app.apply(Action::SetSleep(Some(SleepTimer::EndOfSong)));
        assert_eq!(app.playback.follow_index(), None, "nothing is lined up");
        let plays = app.player.test_plays.lock().unwrap().len();
        let generation = app.playback.generation;
        app.handle_player_event(PlayerEvent::TrackEnded {
            generation,
            error: None,
        });
        assert_eq!(app.playback.status, PlayStatus::Stopped);
        assert_eq!(app.player.test_plays.lock().unwrap().len(), plays);
        assert!(!app.player.test_stops.lock().unwrap().is_empty());
        assert_eq!(app.playback.sleep, None);
        assert_eq!(app.playback.follow_index(), Some(1), "back to normal");

        // At the end of the queue, Autoplay adds nothing either.
        let mut app = playing(["a"]);
        app.apply(Action::SetSleep(Some(SleepTimer::EndOfSong)));
        let generation = app.playback.generation;
        app.handle_player_event(PlayerEvent::TrackEnded {
            generation,
            error: None,
        });
        assert_eq!(app.playback.radio, Radio::None);

        // Set once the queue has ended, it holds back a radio on its way.
        let mut app = playing(["a"]);
        let generation = app.playback.generation;
        app.handle_player_event(PlayerEvent::TrackEnded {
            generation,
            error: None,
        });
        let Radio::Loading { request, .. } = app.playback.radio else {
            panic!("Autoplay looks for more songs");
        };
        app.apply(Action::SetSleep(Some(SleepTimer::EndOfSong)));
        let more = playing(["b"]).playback.queue.remove(0).track;
        app.handle(Event::RadioLoaded {
            request,
            result: Ok(vec![more]),
        });
        assert_eq!(app.playback.queue.len(), 2);
        assert_eq!(app.playback.status, PlayStatus::Stopped);
    }

    /// An app with a Premium account playing the first of these songs.
    fn playing<const N: usize>(ids: [&str; N]) -> App {
        let mut app = App::new(Backend::offline("offline"));
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        app.apply(Action::PlayQueue {
            tracks: ids
                .map(|id| crate::backend::PlayTrack {
                    id: id.to_string(),
                    title: format!("Song {id}"),
                    subtitle: "Artist".to_string(),
                    artists: Vec::new(),
                    album: None,
                    duration_secs: Some(200),
                    artwork: None,
                })
                .into(),
            start_index: 0,
            from: None,
        });
        app.playback.status = PlayStatus::Playing;
        app
    }

    #[test]
    fn the_app_opens_with_the_queue_and_position_it_was_closed_with() {
        use eframe::App as _;
        let dir = std::env::temp_dir().join(format!("yumu-session-app-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let open = || {
            let mut app = App::with_settings(
                Backend::offline_with_settings_path("offline", dir.join("settings.json")),
                PlayerController::noop(0.5),
                Settings::default(),
            );
            app.restore_session(crate::session::Session::load_from(
                &dir.join("session.json"),
            ));
            app.auth.status = AuthStatus::SignedIn {
                premium: PremiumStatus::Premium,
                sign_out_error: None,
            };
            app.sync_session();
            app
        };
        let song = |id: &str| crate::backend::PlayTrack {
            id: id.to_string(),
            title: format!("Song {id}"),
            subtitle: "Artist".to_string(),
            artists: Vec::new(),
            album: None,
            duration_secs: Some(200),
            artwork: None,
        };
        let mut app = open();
        assert_eq!(app.playback.status, PlayStatus::Stopped, "first run");
        app.apply(Action::PlayQueue {
            tracks: vec![song("a"), song("b"), song("c")],
            start_index: 1,
            from: None,
        });
        app.playback.status = PlayStatus::Playing;
        app.sync_session();
        app.playback.position = Duration::from_millis(61_500);
        app.on_exit(None);
        drop(app);

        let mut app = open();
        assert_eq!(app.playback.status, PlayStatus::Paused);
        assert_eq!(app.playback.current_id(), Some("b"));
        assert_eq!(app.playback.position, Duration::from_secs(61));
        assert!(app.player.test_plays.lock().unwrap().is_empty());
        // Adding a song leaves it paused where it was.
        app.apply(Action::PlayNext(song("d")));
        assert_eq!(app.playback.status, PlayStatus::Paused);
        // The restored song is downloaded ahead, once, and only when it
        // could be played: by a Premium account with yt-dlp ready.
        let prepared = |app: &App| app.player.test_prepared.lock().unwrap().clone();
        let premium = app.auth.status.clone();
        app.auth.status = AuthStatus::SignedOut;
        app.sync_restored_song();
        app.auth.status = premium;
        app.setup = Setup::Waiting(None);
        app.sync_restored_song();
        assert!(prepared(&app).is_empty());
        app.setup = Setup::Ready;
        app.sync_restored_song();
        app.sync_restored_song();
        assert_eq!(prepared(&app), ["b"]);
        assert!(app.player.test_plays.lock().unwrap().is_empty());
        // Seeking moves where Play starts; the player has nothing to seek.
        app.apply(Action::Seek(Duration::from_secs(90)));
        assert_eq!(app.playback.pending_seek, None);
        app.apply(Action::TogglePause);
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: false });
        let resume_id = app.playback.pending_resume.unwrap();
        assert_eq!(
            app.player.test_froms.lock().unwrap().as_slice(),
            [Some((Duration::from_secs(90), resume_id))]
        );
        // It could not load: Play tries again from the same place.
        let generation = app.playback.generation;
        app.handle_player_event(PlayerEvent::Failed {
            generation,
            error: "offline".into(),
        });
        app.apply(Action::TogglePause);
        let froms = app.player.test_froms.lock().unwrap().clone();
        assert_eq!(froms[1].unwrap().0, Duration::from_secs(90));

        // Setup failed meanwhile: the same, by itself once it is retried.
        app.setup = Setup::Failed("no disk space".into());
        let generation = app.playback.generation;
        app.handle_player_event(PlayerEvent::Failed {
            generation,
            error: "offline".into(),
        });
        app.apply(Action::TogglePause);
        assert_eq!(app.playback.position, Duration::from_secs(90));
        app.handle_setup(SetupUpdate::Ready);
        let froms = app.player.test_froms.lock().unwrap().clone();
        assert_eq!(froms[2].unwrap().0, Duration::from_secs(90));
        // It counts for History once it is heard, not once it is loaded.
        let generation = app.playback.generation;
        app.handle_player_event(PlayerEvent::Started {
            generation,
            duration: None,
        });
        assert!(app.history.tracks.is_empty());
        app.handle_player_event(PlayerEvent::Resumed {
            generation,
            resume_id: froms[2].unwrap().1,
            result: Ok(()),
        });
        assert_eq!(app.history.tracks.len(), 1);

        // Signing out leaves nothing behind.
        app.clear_signed_in_session_data();
        app.sync_session();
        app.on_exit(None);
        drop(app);
        let saved = crate::session::Session::load_from(&dir.join("session.json"));
        assert_eq!(saved, crate::session::Session::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn color_from_art_is_saved_and_restored() {
        let settings = Settings::default();
        let mut app = App::with_settings(
            Backend::offline("offline"),
            PlayerController::noop(settings.effective_volume()),
            settings,
        );
        assert!(!app.color_from_art, "off by default");
        app.apply(Action::ToggleColorFromArt);
        let saved = app.current_settings();
        assert!(saved.color_from_art);

        let reopened = App::with_settings(
            Backend::offline("offline"),
            PlayerController::noop(saved.effective_volume()),
            saved,
        );
        assert!(reopened.color_from_art);
    }

    #[test]
    fn a_song_that_ends_into_the_next_carries_on_and_a_chosen_one_starts_over() {
        let song = |id: &str| crate::backend::PlayTrack {
            id: id.to_string(),
            title: format!("Song {id}"),
            subtitle: "Artist".to_string(),
            artists: Vec::new(),
            album: None,
            duration_secs: Some(200),
            artwork: None,
        };
        let mut app = App::new(Backend::offline("offline"));
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        app.autoplay = false;
        app.apply(Action::PlayQueue {
            tracks: vec![song("a"), song("b")],
            start_index: 0,
            from: None,
        });
        let plays = |app: &App| app.player.test_plays.lock().unwrap().clone();
        assert_eq!(
            plays(&app),
            [("a".to_owned(), false, false)],
            "chosen: from the start"
        );

        let generation = app.playback.generation;
        app.handle_player_event(PlayerEvent::TrackEnded {
            generation,
            error: None,
        });
        assert_eq!(
            plays(&app).last(),
            Some(&("b".to_owned(), true, false)),
            "the next song carries on if it already took over"
        );
        assert!(app.player.test_stops.lock().unwrap().is_empty());
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: false });

        // Paused just as the song ended into the next: the next stays paused
        // until Resume.
        app.apply(Action::PlayQueue {
            tracks: vec![song("a"), song("b"), song("c")],
            start_index: 0,
            from: None,
        });
        app.playback.status = PlayStatus::Playing;
        app.apply(Action::TogglePause);
        assert_eq!(app.playback.status, PlayStatus::Paused);
        let generation = app.playback.generation;
        app.handle_player_event(PlayerEvent::TrackEnded {
            generation,
            error: None,
        });
        assert_eq!(
            plays(&app).last(),
            Some(&("b".to_owned(), true, true)),
            "asked to play paused, in the same command"
        );
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: true });
        assert!(
            app.player.desired_paused_for_test(),
            "the player keeps it paused when it takes the song over"
        );
        app.apply(Action::TogglePause);
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: false });
        assert!(!app.player.desired_paused_for_test());

        // The last song ends with nothing after it: the player is told to
        // stop, in case it was already playing something it was told came next.
        app.apply(Action::PlayQueue {
            tracks: vec![song("z")],
            start_index: 0,
            from: None,
        });
        let generation = app.playback.generation;
        app.handle_player_event(PlayerEvent::TrackEnded {
            generation,
            error: None,
        });
        assert_eq!(*app.player.test_stops.lock().unwrap(), [generation]);
        assert_eq!(app.playback.status, PlayStatus::Stopped);
    }

    #[test]
    fn the_chosen_output_is_saved_and_a_lost_one_pauses_in_place() {
        let mut app = App::new(Backend::offline("offline"));
        let headphones = crate::output::OutputDevice {
            id: "coreaudio:headphones".into(),
            name: "Headphones".into(),
        };
        app.apply(Action::SetOutput(Some(headphones.clone())));
        assert_eq!(app.current_settings().output, Some(headphones));
        app.apply(Action::SetOutput(None));
        assert_eq!(app.current_settings().output, None);

        app.playback.generation = 7;
        app.playback.status = PlayStatus::Playing;
        app.playback.position = Duration::from_secs(42);
        let lost = |generation| PlayerEvent::OutputLost {
            generation,
            error: "no output".into(),
        };
        app.handle_player_event(lost(6));
        assert_eq!(app.playback.status, PlayStatus::Playing, "an earlier song");
        app.handle_player_event(lost(7));
        assert_eq!(app.playback.status, PlayStatus::Paused);
        assert_eq!(app.playback.position, Duration::from_secs(42));
        assert_eq!(app.playback.error.as_deref(), Some("no output"));
    }

    #[test]
    fn the_equalizer_is_saved_and_restored() {
        let settings = Settings::default();
        let mut app = App::with_settings(
            Backend::offline("offline"),
            PlayerController::noop(settings.effective_volume()),
            settings,
        );
        assert!(!app.equalizer.enabled, "off by default");
        let bass = EqSettings {
            enabled: true,
            gains: crate::equalizer::Preset::BassBoost.gains(),
        };
        app.apply(Action::SetEqualizer(bass));
        let saved = app.current_settings();
        assert_eq!(saved.equalizer, bass);

        let reopened = App::with_settings(
            Backend::offline("offline"),
            PlayerController::noop(saved.effective_volume()),
            saved,
        );
        assert_eq!(reopened.equalizer, bass);
    }

    #[test]
    fn autoplay_carries_on_with_songs_like_the_last_one() {
        let song = |id: &str| crate::backend::PlayTrack {
            id: id.to_string(),
            title: format!("Song {id}"),
            subtitle: "Artist".to_string(),
            artists: Vec::new(),
            album: None,
            duration_secs: Some(200),
            artwork: None,
        };
        let end = |app: &mut App| {
            let generation = app.playback.generation;
            app.handle_player_event(PlayerEvent::TrackEnded {
                generation,
                error: None,
            });
        };
        let mut app = App::new(Backend::offline("offline"));
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        assert!(app.autoplay, "autoplay is on by default");
        app.apply(Action::PlayQueue {
            tracks: vec![song("a"), song("b")],
            start_index: 0,
            from: None,
        });
        // Not the last song: the queue just moves on.
        end(&mut app);
        assert_eq!(app.playback.current_id(), Some("b"));
        assert_eq!(app.playback.radio, Radio::None);

        // The last song ends: a radio of it is fetched and plays on arrival.
        let b = app.playback.queue[1].uid;
        end(&mut app);
        assert_eq!(app.playback.status, PlayStatus::Stopped);
        let Radio::Loading { request, seed } = app.playback.radio else {
            panic!("autoplay fetches a radio");
        };
        assert_eq!(seed, b);
        while app.backend.poll().is_some() {}
        app.handle(Event::RadioLoaded {
            request,
            result: Ok(vec![song("b"), song("c"), song("d")]),
        });
        assert_eq!(app.playback.current_id(), Some("c"));
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: false });

        // Stop while a radio loads: its answer starts nothing.
        app.apply(Action::PlayQueue {
            tracks: vec![song("g")],
            start_index: 0,
            from: None,
        });
        end(&mut app);
        let Radio::Loading { request, .. } = app.playback.radio else {
            panic!("autoplay fetches a radio");
        };
        app.media_command(&egui::Context::default(), Command::Stop);
        assert_eq!(app.playback.radio, Radio::None);
        app.handle(Event::RadioLoaded {
            request,
            result: Ok(vec![song("h")]),
        });
        assert_eq!(app.playback.status, PlayStatus::Stopped);

        // A radio for an earlier song, or one that failed, does not stop
        // the next song's own; a stale seek error does not either.
        app.apply(Action::PlayQueue {
            tracks: vec![song("i")],
            start_index: 0,
            from: None,
        });
        end(&mut app);
        let Radio::Loading { request: for_i, .. } = app.playback.radio else {
            panic!("autoplay fetches a radio");
        };
        app.apply(Action::AddToQueue(song("j")));
        assert_eq!(app.playback.current_id(), Some("j"));
        // i's answer arriving while j plays is not queued after j.
        app.handle(Event::RadioLoaded {
            request: for_i,
            result: Ok(vec![song("from-i")]),
        });
        assert_eq!(app.playback.radio, Radio::None);
        assert_eq!(app.playback.queue.len(), 2);
        app.playback.error = Some("Could not seek".into());
        end(&mut app);
        let Radio::Loading {
            request: for_j,
            seed,
        } = app.playback.radio
        else {
            panic!("j gets its own radio");
        };
        assert_eq!(seed, app.playback.queue[1].uid);
        assert!(app.playback.error.is_none());
        app.handle(Event::RadioLoaded {
            request: for_i,
            result: Ok(vec![song("from-i")]),
        });
        assert_eq!(
            app.playback.status,
            PlayStatus::Stopped,
            "i's radio is stale"
        );
        app.handle(Event::RadioLoaded {
            request: for_j,
            result: Err("No radio".into()),
        });
        app.apply(Action::AddToQueue(song("k")));
        end(&mut app);
        assert!(
            matches!(app.playback.radio, Radio::Loading { .. }),
            "a failed radio does not block the next"
        );

        // A manual radio for the last song plays on despite an earlier
        // seek error, once the song has played to its end.
        app.apply(Action::PlayQueue {
            tracks: vec![song("m")],
            start_index: 0,
            from: None,
        });
        app.apply(Action::RadioFromCurrent);
        let Radio::Loading {
            request: manual, ..
        } = app.playback.radio
        else {
            panic!("radio is loading");
        };
        app.playback.error = Some("Could not seek".into());
        end(&mut app);
        assert_eq!(
            app.playback.radio,
            Radio::Loading {
                request: manual,
                seed: app.playback.queue[0].uid
            }
        );
        app.handle(Event::RadioLoaded {
            request: manual,
            result: Ok(vec![song("n")]),
        });
        assert_eq!(app.playback.current_id(), Some("n"));
        app.apply(Action::PlayQueue {
            tracks: vec![song("k2")],
            start_index: 0,
            from: None,
        });
        end(&mut app);

        // Clearing a radio for the last song keeps Autoplay from starting
        // another when that song ends.
        app.apply(Action::PlayQueue {
            tracks: vec![song("p")],
            start_index: 0,
            from: None,
        });
        app.apply(Action::RadioFromCurrent);
        app.apply(Action::ClearUpNext);
        end(&mut app);
        assert_eq!(app.playback.radio, Radio::None);
        assert_eq!(app.playback.status, PlayStatus::Stopped);
        app.apply(Action::PlayQueue {
            tracks: vec![song("k3")],
            start_index: 0,
            from: None,
        });
        end(&mut app);

        // Turning Autoplay off cancels the radio it started.
        app.apply(Action::ToggleAutoplay);
        assert_eq!(app.playback.radio, Radio::None);
        app.apply(Action::ToggleAutoplay);
        assert!(app.autoplay);

        // A song that stops with an error does not start a radio.
        app.apply(Action::PlayQueue {
            tracks: vec![song("e")],
            start_index: 0,
            from: None,
        });
        let generation = app.playback.generation;
        app.handle_player_event(PlayerEvent::TrackEnded {
            generation,
            error: Some("broken pipe".into()),
        });
        assert_eq!(app.playback.radio, Radio::None);

        // Turned off, the queue just stops at its end.
        app.apply(Action::ToggleAutoplay);
        assert!(!app.autoplay);
        assert!(!app.current_settings().autoplay, "the choice is saved");
        app.apply(Action::PlayQueue {
            tracks: vec![song("f")],
            start_index: 0,
            from: None,
        });
        end(&mut app);
        assert_eq!(app.playback.status, PlayStatus::Stopped);
        assert_eq!(app.playback.radio, Radio::None);
    }

    #[test]
    fn clear_up_next_beats_a_radio_landing_on_the_same_frame() {
        let track = |id: &str, title: &str| crate::backend::PlayTrack {
            id: id.into(),
            title: title.into(),
            subtitle: "Artist".into(),
            artists: vec![],
            album: None,
            duration_secs: None,
            artwork: None,
        };
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline("offline"));
        theme::apply(&ctx, &app.palette);
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            app.apply_actions();
            output
        };
        app.apply(Action::PlayQueue {
            tracks: vec![track("a", "A")],
            start_index: 0,
            from: None,
        });
        app.apply(Action::ToggleQueue);
        let generation = app.playback.generation;
        app.handle_player_event(PlayerEvent::TrackEnded {
            generation,
            error: None,
        });
        let Radio::Loading { request, .. } = app.playback.radio else {
            panic!("autoplay fetches a radio");
        };
        // Drop this offline backend's own failed answer.
        while app.backend.poll().is_some() {}
        let shown = draw(&mut app, vec![]);
        let bounds = shown
            .platform_output
            .accesskit_update
            .map(ui::scrolled::in_window)
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .find(|(_, n)| n.label() == Some("Clear up next"))
            .and_then(|(_, n)| n.bounds())
            .expect("Clear up next is shown");
        let pos = egui::pos2(
            ((bounds.x0 + bounds.x1) / 2.0) as f32,
            ((bounds.y0 + bounds.y1) / 2.0) as f32,
        );
        app.backend.push_event_for_test(Event::RadioLoaded {
            request,
            result: Ok(vec![track("b", "B"), track("c", "C")]),
        });
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        draw(
            &mut app,
            vec![egui::Event::PointerMoved(pos), button(true), button(false)],
        );
        assert_eq!(app.playback.current_id(), Some("a"));
        assert_eq!(app.playback.status, PlayStatus::Stopped);
        assert_eq!(app.playback.queue.len(), 1);
    }

    #[test]
    fn the_mini_player_shrinks_the_window_and_comes_back() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline("offline"));
        theme::apply(&ctx, &app.palette);
        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 650.0),
                )),
                events,
                ..Default::default()
            };
            input
                .viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .inner_rect = Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1000.0, 650.0),
            ));
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            app.apply_actions();
            let commands = output
                .viewport_output
                .get(&egui::ViewportId::ROOT)
                .map(|v| v.commands.clone())
                .unwrap_or_default();
            let names: Vec<String> = output
                .platform_output
                .accesskit_update
                .expect("accesskit is on")
                .nodes
                .iter()
                .filter_map(|(_, n)| n.label().map(str::to_string))
                .collect();
            (commands, names)
        };
        let shortcut = egui::Event::Key {
            key: egui::Key::M,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
        };
        let (_, names) = draw(&mut app, vec![]);
        assert!(
            names.iter().any(|n| n == "Mini player"),
            "the bar offers it"
        );

        let (commands, _) = draw(&mut app, vec![shortcut.clone()]);
        assert!(app.mini);
        assert!(commands.contains(&egui::ViewportCommand::InnerSize(ui::mini::SIZE)));
        assert!(commands.contains(&egui::ViewportCommand::WindowLevel(
            egui::WindowLevel::AlwaysOnTop
        )));
        let (_, names) = draw(&mut app, vec![]);
        assert!(names.iter().any(|n| n == "Full window"));
        assert!(
            !names.iter().any(|n| n == "Home"),
            "only the player is drawn"
        );

        // Going to a page brings back the full window at its old size.
        app.apply(Action::Open(Page::Search));
        assert!(!app.mini);
        let (commands, _) = draw(&mut app, vec![]);
        assert!(commands.contains(&egui::ViewportCommand::InnerSize(egui::vec2(1000.0, 650.0))));
        assert!(commands.contains(&egui::ViewportCommand::WindowLevel(
            egui::WindowLevel::Normal
        )));
        assert_eq!(app.page, Page::Search);
    }

    #[test]
    fn keys_seek_from_where_the_song_is_and_like_the_playing_song() {
        let mut app = App::new(Backend::offline("offline"));
        let song = crate::backend::PlayTrack {
            id: "v1".into(),
            title: "Song".into(),
            subtitle: "Artist".into(),
            artists: vec![],
            album: None,
            duration_secs: Some(200),
            artwork: None,
        };
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        app.apply(Action::PlayQueue {
            tracks: vec![song],
            start_index: 0,
            from: None,
        });
        app.playback.status = PlayStatus::Playing;
        app.playback.position = Duration::from_secs(30);
        let step = Duration::from_secs(5);
        app.apply(Action::SeekBy {
            by: step,
            forward: true,
        });
        assert_eq!(app.playback.position, Duration::from_secs(35));
        app.apply(Action::SeekBy {
            by: Duration::from_secs(60),
            forward: false,
        });
        assert_eq!(
            app.playback.position,
            Duration::ZERO,
            "not before the start"
        );
        app.playback.position = Duration::from_secs(198);
        app.apply(Action::SeekBy {
            by: step,
            forward: true,
        });
        assert_eq!(
            app.playback.position,
            Duration::from_secs(200),
            "not past the end"
        );

        app.apply(Action::ToggleLike);
        assert!(app.likes.liked("v1"), "liked at once");

        // Signed out there is no heart, so the like key does nothing.
        app.auth.status = AuthStatus::SignedOut;
        app.apply(Action::ToggleLike);
        assert!(app.likes.liked("v1"), "no unlike either");
    }

    #[test]
    fn the_heart_likes_the_playing_song_and_goes_back_if_saving_fails() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline("offline"));
        theme::apply(&ctx, &app.palette);
        let draw = |app: &mut App| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 600.0),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            app.apply_actions();
            output
                .platform_output
                .accesskit_update
                .expect("accesskit is on")
        };
        let has = |tree: &egui::accesskit::TreeUpdate, label: &str| {
            tree.nodes.iter().any(|(_, n)| n.label() == Some(label))
        };
        let song = crate::backend::PlayTrack {
            id: "v1".into(),
            title: "Song".into(),
            subtitle: "Artist".into(),
            artists: vec![],
            album: None,
            duration_secs: Some(200),
            artwork: None,
        };
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        app.apply(Action::PlayQueue {
            tracks: vec![song],
            start_index: 0,
            from: None,
        });
        let tree = draw(&mut app);
        assert!(
            has(&tree, "Like"),
            "signed in, the playing song has a heart"
        );

        // The click shows at once; this offline backend then fails the save,
        // and the heart goes back with the reason.
        app.apply(Action::SetLike {
            video_id: "v1".into(),
            liked: true,
        });
        assert!(app.likes.liked("v1"));
        for _ in 0..50 {
            if app.likes.error_for("v1").is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            draw(&mut app);
        }
        assert!(!app.likes.liked("v1"));
        assert_eq!(
            app.likes.error_for("v1"),
            Some("Sign in again to like songs.")
        );
        // A screen reader hears why, not just the colour change.
        assert!(has(&draw(&mut app), "Like. Sign in again to like songs."));

        // Signed out, there is no heart.
        app.auth.status = AuthStatus::SignedOut;
        app.auth.attempt += 1;
        assert!(!has(&draw(&mut app), "Like"));
    }

    #[test]
    fn an_open_liked_music_page_follows_saved_likes() {
        let mut app = App::new(Backend::offline("offline"));
        let song = |id: &str| crate::backend::PlayTrack {
            id: id.into(),
            title: format!("Song {id}"),
            subtitle: "Artist".into(),
            artists: vec![],
            album: None,
            duration_secs: Some(200),
            artwork: None,
        };
        app.playback.replace_queue(vec![song("new")], None);
        app.page = Page::Detail {
            kind: DetailKind::Playlist,
            id: "VLLM".into(),
            title: "Liked Music".into(),
            from_library: true,
        };
        app.detail.current = Some(DetailLoad::Loaded(Detail::Playlist(
            crate::backend::PlaylistDetail {
                id: "VLLM".into(),
                title: "Liked Music".into(),
                subtitle: String::new(),
                artwork: None,
                description: None,
                tracks: vec![crate::backend::TrackRow::from_play_track(&song("old"))],
                next_page: None,
            },
        )));
        let ids = |app: &App| match &app.detail.current {
            Some(DetailLoad::Loaded(Detail::Playlist(p))) => {
                p.tracks.iter().map(|t| t.id.clone()).collect::<Vec<_>>()
            }
            _ => panic!("the page is loaded"),
        };
        let (_, _, request) = app.likes.set("new", true).unwrap();
        app.handle(Event::LikeSaved {
            video_id: "new".into(),
            request,
            result: Ok(()),
        });
        assert_eq!(ids(&app), ["new", "old"], "a new like shows at the top");
        let (_, _, request) = app.likes.set("old", false).unwrap();
        app.handle(Event::LikeSaved {
            video_id: "old".into(),
            request,
            result: Ok(()),
        });
        assert_eq!(ids(&app), ["new"], "a removed like leaves at once");
    }

    #[test]
    fn liked_music_loaded_after_a_save_keeps_the_saved_likes() {
        let mut app = App::new(Backend::offline("offline"));
        let song = |id: &str| crate::backend::PlayTrack {
            id: id.into(),
            title: format!("Song {id}"),
            subtitle: "Artist".into(),
            artists: vec![],
            album: None,
            duration_secs: Some(200),
            artwork: None,
        };
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        app.apply(Action::PlayQueue {
            tracks: vec![song("new")],
            start_index: 0,
            from: None,
        });
        app.apply(Action::SetLike {
            video_id: "new".into(),
            liked: true,
        });
        // The queue moves on before the save lands; the row was kept.
        app.apply(Action::PlayQueue {
            tracks: vec![song("other")],
            start_index: 0,
            from: None,
        });
        let (_, _, request) = app.likes.set("old", false).unwrap();
        app.handle(Event::LikeSaved {
            video_id: "old".into(),
            request,
            result: Ok(()),
        });
        // The like was the save just before.
        let like_request = request - 1;
        app.handle(Event::LikeSaved {
            video_id: "new".into(),
            request: like_request,
            result: Ok(()),
        });
        // A page fetched before YouTube Music caught up.
        app.page = Page::Detail {
            kind: DetailKind::Playlist,
            id: "VLLM".into(),
            title: "Liked Music".into(),
            from_library: true,
        };
        app.handle(Event::DetailLoaded {
            request: app.detail.request,
            kind: DetailKind::Playlist,
            id: "VLLM".into(),
            result: Ok(Detail::Playlist(crate::backend::PlaylistDetail {
                id: "VLLM".into(),
                title: "Liked Music".into(),
                subtitle: String::new(),
                artwork: None,
                description: None,
                tracks: vec![
                    crate::backend::TrackRow::from_play_track(&song("old")),
                    crate::backend::TrackRow::from_play_track(&song("kept")),
                ],
                next_page: None,
            })),
        });
        let Some(DetailLoad::Loaded(Detail::Playlist(page))) = &app.detail.current else {
            panic!("the page is loaded");
        };
        let ids: Vec<_> = page.tracks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["new", "kept"]);
        assert_eq!(page.tracks[0].title, "Song new");
    }

    #[test]
    fn a_playlist_list_that_failed_can_be_retried_in_the_dialog() {
        use crate::ui::save_to::Choices;
        let mut app = App::new(Backend::offline("offline"));
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        theme::apply(&ctx, &app.palette);
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        let focus = Some(egui::Id::new("the song's row"));
        app.apply(Action::OpenSaveToPlaylist {
            track: crate::backend::PlayTrack::from_song_row(&song("v1")),
            return_focus: focus,
        });
        while app.backend.poll().is_some() {}
        let answer = |request, result| Event::PlaylistChoicesLoaded {
            video_id: "v1".into(),
            request,
            result,
        };
        let listed = || {
            Ok(vec![crate::backend::PlaylistChoice {
                id: "PL1".into(),
                title: "Mine".into(),
                contains: false,
            }])
        };
        let first = app.save_request;
        app.handle(answer(first, Err("timed out".into())));
        // An add sent before the list failed lands meanwhile.
        app.save_to.as_mut().unwrap().confirm("PL1", true);

        let draw = |app: &mut App, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            app.apply_actions();
            output.platform_output
        };
        // A modal is measured on its first frame and shown on the next.
        draw(&mut app, vec![]);
        let output = draw(&mut app, vec![]);
        let tree = output.accesskit_update.expect("accesskit is on");
        let (retry, _) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Retry"))
            .expect("the dialog offers Retry");
        let focus_retry = egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
            action: egui::accesskit::Action::Focus,
            target_tree: egui::accesskit::TreeId::ROOT,
            target_node: *retry,
            data: None,
        });
        draw(&mut app, vec![focus_retry]);
        // Enter is pressed on it, and held down from here on.
        let enter = |pressed| egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        draw(&mut app, vec![enter(true)]);

        let save = app.save_to.as_ref().expect("the dialog is open");
        assert!(matches!(save.choices, Choices::Loading));
        assert_eq!(save.return_focus, focus);
        let second = app.save_request;
        assert_ne!(second, first);
        assert!(
            matches!(
                app.backend.poll(),
                Some(Event::PlaylistChoicesLoaded { request, .. }) if request == second
            ),
            "the list is asked for again"
        );
        // The held key closes nothing while the list loads.
        for _ in 0..3 {
            draw(&mut app, vec![enter(true)]);
        }
        assert!(app.save_to.is_some(), "the dialog stays open");
        // Only the new answer counts.
        app.handle(answer(first, Err("timed out".into())));
        app.handle(answer(second, listed()));
        let save = app.save_to.as_ref().expect("the dialog is open");
        assert_eq!(save.listed("PL1"), Some(true), "the add is kept");
        // Nor does it pick a playlist, until it is let go and pressed again.
        for _ in 0..3 {
            draw(&mut app, vec![enter(true)]);
        }
        assert!(app.save_edits.shown("v1", "PL1", true), "still in it");
        draw(&mut app, vec![enter(false)]);
        draw(&mut app, vec![enter(true)]);
        assert!(!app.save_edits.shown("v1", "PL1", true), "now removed");
    }

    #[test]
    fn saving_to_a_playlist_updates_its_open_page_even_after_closing() {
        let mut app = App::new(Backend::offline("offline"));
        let song = crate::backend::PlayTrack {
            id: "v1".into(),
            title: "Song".into(),
            subtitle: "Artist".into(),
            artists: vec![],
            album: None,
            duration_secs: Some(200),
            artwork: None,
        };
        app.apply(Action::OpenSaveToPlaylist {
            track: song.clone(),
            return_focus: None,
        });
        assert!(app.save_to.is_none(), "signed out: no dialog");
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        app.apply(Action::OpenSaveToPlaylist {
            track: song.clone(),
            return_focus: None,
        });
        let request = app.save_request;
        app.handle(Event::PlaylistChoicesLoaded {
            video_id: "v1".into(),
            request,
            result: Ok(vec![crate::backend::PlaylistChoice {
                id: "PL1".into(),
                title: "j".into(),
                contains: false,
            }]),
        });
        app.page = Page::Detail {
            kind: DetailKind::Playlist,
            id: "VLPL1".into(),
            title: "j".into(),
            from_library: true,
        };
        app.detail.current = Some(DetailLoad::Loaded(Detail::Playlist(
            crate::backend::PlaylistDetail {
                id: "VLPL1".into(),
                title: "j".into(),
                subtitle: String::new(),
                artwork: None,
                description: None,
                tracks: vec![],
                next_page: None,
            },
        )));
        app.apply(Action::SetInPlaylist {
            playlist_id: "PL1".into(),
            add: true,
        });
        app.apply(Action::CloseSaveToPlaylist);
        assert!(app.save_to.is_none());
        // Opened again before the add lands: the checkmark is still there.
        app.apply(Action::OpenSaveToPlaylist {
            track: song.clone(),
            return_focus: None,
        });
        let list = app.save_request;
        app.handle(Event::PlaylistChoicesLoaded {
            video_id: "v1".into(),
            request: list,
            result: Ok(vec![crate::backend::PlaylistChoice {
                id: "PL1".into(),
                title: "j".into(),
                contains: false,
            }]),
        });
        assert!(app.save_edits.shown("v1", "PL1", false));
        // Unchecked there: it waits for the add rather than racing it.
        app.apply(Action::SetInPlaylist {
            playlist_id: "PL1".into(),
            add: false,
        });
        app.apply(Action::CloseSaveToPlaylist);
        app.handle(Event::PlaylistEditSaved {
            video_id: "v1".into(),
            playlist_id: "PL1".into(),
            request: 1,
            result: Ok(()),
        });
        let Some(DetailLoad::Loaded(Detail::Playlist(page))) = &app.detail.current else {
            panic!("the page is loaded");
        };
        assert_eq!(page.tracks.len(), 1, "the add landed");
        assert_eq!(page.tracks[0].id, "v1");
        // A copy of the playlist fetched before the add still shows it.
        app.handle(Event::DetailLoaded {
            request: app.detail.request,
            kind: DetailKind::Playlist,
            id: "VLPL1".into(),
            result: Ok(Detail::Playlist(crate::backend::PlaylistDetail {
                id: "VLPL1".into(),
                title: "j".into(),
                subtitle: String::new(),
                artwork: None,
                description: None,
                tracks: vec![],
                next_page: None,
            })),
        });
        let Some(DetailLoad::Loaded(Detail::Playlist(page))) = &app.detail.current else {
            panic!("the page is loaded");
        };
        assert_eq!(page.tracks.len(), 1);
        // The removal that waited went out and fails: the dialog comes back
        // to say so, and what YouTube Music lists next is trusted, since the
        // removal may have gone through.
        app.handle(Event::PlaylistEditSaved {
            video_id: "v1".into(),
            playlist_id: "PL1".into(),
            request: 2,
            result: Err("offline".into()),
        });
        let save = app.save_to.as_ref().expect("the dialog says so");
        assert_eq!(app.save_edits.error_for("v1", "PL1"), Some("offline"));
        assert!(!known_in_playlist(
            &app.playlist_edits,
            &save.track.id,
            "PL1",
            false
        ));
    }

    #[test]
    fn a_home_shelf_whose_call_failed_keeps_its_rows() {
        let mut app = App::new(Backend::offline("offline"));
        let row = |id: &str| crate::backend::Row {
            id: id.into(),
            title: id.into(),
            subtitle: String::new(),
            length: None,
            duration_secs: None,
            artwork: None,
            artists: Vec::new(),
            album: None,
        };
        let attempt = app.auth.attempt;
        app.home.for_you_request = 1;
        app.handle(Event::ForYouLoaded {
            attempt,
            request: 1,
            result: Ok(crate::backend::ForYouUpdate {
                mixes: Some(vec![row("RDEM1")]),
                recent: Some(vec![row("UC1")]),
            }),
        });
        app.home.for_you_request = 2;
        app.handle(Event::ForYouLoaded {
            attempt,
            request: 2,
            result: Ok(crate::backend::ForYouUpdate {
                mixes: Some(vec![]),
                recent: None,
            }),
        });
        let for_you = app.home.for_you.as_ref().expect("shelves");
        assert!(for_you.mixes.is_empty(), "an empty answer empties it");
        assert_eq!(for_you.recent[0].id, "UC1", "a failed one keeps its rows");
        // An answer for an older request changes nothing.
        app.handle(Event::ForYouLoaded {
            attempt,
            request: 1,
            result: Ok(crate::backend::ForYouUpdate {
                mixes: Some(vec![row("RDEM9")]),
                recent: None,
            }),
        });
        assert!(app.home.for_you.as_ref().unwrap().mixes.is_empty());
        // A sign-out in flight keeps the shelves; a finished one drops them.
        app.auth.status = AuthStatus::SigningOut {
            previous_premium: PremiumStatus::Premium,
        };
        app.sync_for_you();
        assert_eq!(app.home.for_you.as_ref().unwrap().recent[0].id, "UC1");
        app.auth.status = AuthStatus::SignedOut;
        app.sync_for_you();
        assert!(app.home.for_you.is_none());
    }

    #[test]
    fn the_app_icon_is_a_full_opaque_tile_with_clear_corners() {
        let icon = app_icon();
        let side = APP_ICON_SIDE as usize;
        assert_eq!(icon.rgba.len(), side * side * 4);
        let pixel = |x: usize, y: usize| &icon.rgba[(y * side + x) * 4..][..4];
        assert_eq!(pixel(0, 0)[3], 0, "the padding is transparent");
        // Just inside the tile's left edge, halfway down: the red background.
        let edge = pixel(side * 3 / 20, side / 2);
        assert_eq!(edge[3], 255);
        assert!(edge[0] > 150 && edge[1] < 80 && edge[2] < 80, "{edge:?}");
        // Non-macOS targets crop out Apple's Dock padding so taskbar icons fill
        // the full square.
        if !cfg!(target_os = "macos") {
            let near_edge = pixel(side / 20, side / 2);
            assert_eq!(near_edge[3], 255, "full-bleed tile reaches near the edge");
            assert!(
                near_edge[0] > 150 && near_edge[1] < 80 && near_edge[2] < 80,
                "{near_edge:?}"
            );
        }
    }

    #[test]
    fn the_sidebar_knows_which_playlist_is_playing() {
        use crate::backend::PlayTrack;
        let track = |id: &str| PlayTrack {
            id: id.into(),
            title: id.into(),
            subtitle: String::new(),
            artists: vec![],
            album: None,
            duration_secs: None,
            artwork: None,
        };
        let mut app = App::new(Backend::offline("offline"));
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        app.apply(Action::PlayQueue {
            tracks: vec![track("v1"), track("v2")],
            start_index: 0,
            from: Some("VLPL1".into()),
        });
        assert_eq!(app.playback.playing_from(), Some("VLPL1"));
        // Adding to the queue keeps where it came from.
        app.apply(Action::AddToQueue(track("v3")));
        assert_eq!(app.playback.playing_from(), Some("VLPL1"));
        // Starting a radio keeps the mark while the playlist's song plays.
        app.apply(Action::RadioFromCurrent);
        assert_eq!(app.playback.playing_from(), Some("VLPL1"));
        // A song queued later is not the playlist's, even when it plays.
        app.apply(Action::AddToQueue(track("v5")));
        let added = app.playback.queue.len() - 1;
        app.playback.index = Some(added);
        assert_eq!(app.playback.queue[added].track.id, "v5");
        assert_eq!(app.playback.playing_from(), None);
        // Stopped music marks nothing.
        app.playback.index = Some(0);
        assert_eq!(app.playback.playing_from(), Some("VLPL1"));
        app.playback.status = PlayStatus::Stopped;
        assert_eq!(app.playback.playing_from(), None);
        // Songs started from search come from no playlist.
        app.apply(Action::PlayQueue {
            tracks: vec![track("v4")],
            start_index: 0,
            from: None,
        });
        assert_eq!(app.playback.playing_from(), None);
    }

    #[test]
    fn a_song_started_during_setup_waits_and_then_plays() {
        use crate::backend::PlayTrack;
        use crate::tools::Progress;
        let track = |id: &str| PlayTrack {
            id: id.into(),
            title: id.into(),
            subtitle: String::new(),
            artists: vec![],
            album: None,
            duration_secs: None,
            artwork: None,
        };
        let mut app = App::new(Backend::offline("offline"));
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        app.handle_setup(SetupUpdate::Missing { system: false });
        app.handle_setup(SetupUpdate::Downloading(Progress {
            done: 12_000_000,
            total: Some(54_200_000),
        }));
        assert_eq!(
            app.playback.setup_notice.as_deref(),
            Some("Setting up playback… 12 of 55 MB")
        );
        app.apply(Action::PlayQueue {
            tracks: vec![track("v1")],
            start_index: 0,
            from: None,
        });
        // Shown as the playing song at once, waiting on yt-dlp.
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: false });
        assert!(app.waiting_for_setup);
        let generation = app.playback.generation;
        app.handle_setup(SetupUpdate::Ready);
        assert!(!app.waiting_for_setup);
        assert_eq!(app.playback.setup_notice, None);
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: false });
        assert!(app.playback.generation > generation, "started for real");
    }

    #[test]
    fn a_failed_setup_says_why_and_offers_another_try() {
        use crate::backend::PlayTrack;
        let mut app = App::new(Backend::offline("offline"));
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        app.handle_setup(SetupUpdate::Missing { system: false });
        app.apply(Action::PlayQueue {
            tracks: vec![PlayTrack {
                id: "v1".into(),
                title: "v1".into(),
                subtitle: String::new(),
                artists: vec![],
                album: None,
                duration_secs: None,
                artwork: None,
            }],
            start_index: 0,
            from: None,
        });
        app.handle_setup(SetupUpdate::Failed {
            why: "Could not reach GitHub.".into(),
            system: false,
        });
        assert_eq!(app.playback.status, PlayStatus::Stopped);
        assert!(
            app.playback
                .error
                .as_deref()
                .unwrap()
                .contains("Could not reach GitHub.")
        );
        assert!(app.playback.setup_failed);
        // Trying again shows the new attempt, and a new failure its reason.
        app.apply(Action::RetrySetup);
        assert_eq!(app.playback.error, None);
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: false });
        app.handle_setup(SetupUpdate::Failed {
            why: "GitHub answered 503.".into(),
            system: false,
        });
        assert!(app.playback.error.as_deref().unwrap().contains("503"));
        // Trying again and succeeding plays the song and clears the error.
        app.apply(Action::RetrySetup);
        app.handle_setup(SetupUpdate::Ready);
        assert_eq!(app.playback.error, None);
        assert_eq!(app.playback.status, PlayStatus::Loading { paused: false });
        // With a system yt-dlp, a failed download changes nothing.
        let mut app = App::new(Backend::offline("offline"));
        app.handle_setup(SetupUpdate::Missing { system: true });
        app.handle_setup(SetupUpdate::Failed {
            why: "Could not reach GitHub.".into(),
            system: true,
        });
        assert_eq!(app.setup, Setup::Ready);
        assert_eq!(app.playback.setup_notice, None);
    }

    #[test]
    fn an_update_downloads_installs_on_restart_and_is_never_interrupted() {
        use crate::self_update::Staged;
        use crate::tools::Progress;
        use crate::update::{CheckOutcome, Release, UpdateStatus};
        let mut app = App::new(Backend::offline("offline"));
        let release = Release {
            version: "0.1.3".into(),
            url: "https://github.com/jorj-pineda/YumuZip/releases/tag/v0.1.3".into(),
            installable: true,
        };
        app.update = UpdateStatus::Available(release.clone());

        app.apply(Action::InstallUpdate);
        assert_eq!(
            app.update,
            UpdateStatus::Downloading {
                release: release.clone(),
                progress: None
            }
        );
        let half = Progress {
            done: 5,
            total: Some(10),
        };
        app.handle(Event::UpdateProgress(half));
        assert!(matches!(
            app.update,
            UpdateStatus::Downloading { progress: Some(p), .. } if p == half
        ));

        // Neither a check nor a channel switch interrupts the download.
        let channel = app.update_channel;
        let other = match channel {
            UpdateChannel::Stable => UpdateChannel::Nightly,
            UpdateChannel::Nightly => UpdateChannel::Stable,
        };
        app.apply(Action::CheckForUpdates);
        app.apply(Action::SetUpdateChannel(other));
        assert_eq!(app.update_channel, channel, "the channel stays put");
        app.handle(Event::UpdateChecked {
            request: app.update_request,
            result: Ok(CheckOutcome::UpToDate),
        });
        assert!(
            app.update.installing(),
            "still downloading: {:?}",
            app.update
        );

        // A failed download keeps the release, and Try again starts over.
        app.handle(Event::UpdateStaged(Err(
            "The download was interrupted.".into()
        )));
        assert_eq!(
            app.update,
            UpdateStatus::InstallFailed {
                release: release.clone(),
                why: "The download was interrupted.".into()
            }
        );
        app.apply(Action::InstallUpdate);
        assert!(matches!(app.update, UpdateStatus::Downloading { .. }));

        let staged = Staged::for_tests("0.1.3");
        app.handle(Event::UpdateStaged(Ok(staged.clone())));
        assert_eq!(
            app.update,
            UpdateStatus::Ready {
                release: release.clone(),
                staged
            }
        );
        app.apply(Action::RestartToUpdate);
        assert_eq!(app.update, UpdateStatus::Restarting(release.clone()));
        assert!(!app.close_requested);

        // If the swap fails the app stays open and says why.
        app.handle(Event::UpdateApplied(Err("No room on the disk.".into())));
        assert!(matches!(app.update, UpdateStatus::InstallFailed { .. }));
        assert!(!app.close_requested);

        // Once the new app is started, this one closes.
        app.update = UpdateStatus::Restarting(release);
        app.handle(Event::UpdateApplied(Ok(())));
        assert!(app.close_requested);
    }

    #[test]
    fn an_update_this_copy_cannot_install_is_not_downloaded() {
        use crate::update::{Release, UpdateStatus};
        let mut app = App::new(Backend::offline("offline"));
        let release = Release {
            version: "0.1.3".into(),
            url: "https://github.com/jorj-pineda/YumuZip/releases/tag/v0.1.3".into(),
            installable: false,
        };
        app.update = UpdateStatus::Available(release.clone());
        app.apply(Action::InstallUpdate);
        assert_eq!(app.update, UpdateStatus::Available(release));
    }

    #[test]
    fn a_refused_stream_looks_for_a_newer_yt_dlp_once_an_hour() {
        let mut app = App::new(Backend::offline("offline"));
        app.update_yt_dlp_if_refused("This song is unavailable.");
        assert_eq!(app.forced_update_at, None);
        app.update_yt_dlp_if_refused(crate::player::REFUSED);
        let first = app.forced_update_at.expect("looked");
        app.update_yt_dlp_if_refused(&format!("Stopped early: {}", crate::player::REFUSED));
        assert_eq!(
            app.forced_update_at,
            Some(first),
            "not again within the hour"
        );
    }

    #[test]
    fn app_update_check_keeps_startup_errors_quiet_and_reports_manual_ones() {
        use crate::update::{CheckOutcome, Release, UpdateStatus};
        let mut app = App::new(Backend::offline("offline"));

        // Quiet startup check fails silently so offline startup shows no error.
        app.check_for_updates(false);
        assert_eq!(app.update, UpdateStatus::Checking { manual: false });
        let req1 = app.update_request;
        app.handle(Event::UpdateChecked {
            request: req1,
            result: Err("Could not reach GitHub.".into()),
        });
        assert_eq!(app.update, UpdateStatus::Idle);

        // Promoting an in-flight startup check to manual reuses the request
        // and surfaces its failure.
        app.check_for_updates(false);
        let req2 = app.update_request;
        app.apply(Action::CheckForUpdates);
        assert_eq!(app.update_request, req2);
        assert_eq!(app.update, UpdateStatus::Checking { manual: true });
        app.handle(Event::UpdateChecked {
            request: req2,
            result: Err("GitHub rate limit reached. Try again later.".into()),
        });
        assert_eq!(
            app.update,
            UpdateStatus::Failed("GitHub rate limit reached. Try again later.".into())
        );

        // Stale response for an earlier request is ignored.
        app.apply(Action::CheckForUpdates);
        let req3 = app.update_request;
        assert!(req3 > req2);
        app.handle(Event::UpdateChecked {
            request: req2,
            result: Ok(CheckOutcome::UpToDate),
        });
        assert_eq!(app.update, UpdateStatus::Checking { manual: true });

        // Current response moves to Available.
        let release = Release {
            version: "0.2.0".into(),
            url: "https://github.com/jorj-pineda/YumuZip/releases/tag/v0.2.0".into(),
            installable: false,
        };
        app.handle(Event::UpdateChecked {
            request: req3,
            result: Ok(CheckOutcome::Available(release.clone())),
        });
        assert_eq!(app.update, UpdateStatus::Available(release));
    }

    #[test]
    fn sidebar_update_button_opens_release_url_and_settings_page_checks_updates() {
        use crate::update::{Release, UpdateStatus};
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let frame = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(760.0, 1400.0),
            )),
            events,
            ..Default::default()
        };

        // 1. On the Settings page, clicking "Check for updates" emits
        // Action::CheckForUpdates.
        let draw_settings = |update: &UpdateStatus, events, actions: &mut Vec<Action>| {
            let auth = Auth::default();
            let palette = Palette::dark();
            let mut output = ctx.run_ui(frame(events), |ui| {
                ui::settings::show(
                    ui,
                    ui::settings::SettingsView {
                        theme: ThemeMode::Dark,
                        accent: None,
                        autoplay: true,
                        color_from_art: false,
                        normalize_volume: true,
                        equalizer: EqSettings::default(),
                        output: None,
                        outputs: None,
                        shuffle: false,
                        radio_mode: RadioMode::SimilarArtists,
                        update_channel: UpdateChannel::Stable,
                        zoom: 1.0,
                        update,
                        auth: &auth,
                        palette: &palette,
                    },
                    actions,
                )
            });
            output.textures_delta.clear();
            output
        };

        let mut actions = Vec::new();
        let drawn = draw_settings(&UpdateStatus::Idle, vec![], &mut actions);
        let tree = drawn
            .platform_output
            .accesskit_update
            .expect("accesskit is on");
        let check_bounds = tree
            .nodes
            .iter()
            .find_map(|(_, node)| {
                (node.label() == Some("Check for updates")).then(|| node.bounds())
            })
            .flatten()
            .expect("Check for updates button should be on Settings page");
        let pos = egui::pos2(
            ((check_bounds.x0 + check_bounds.x1) * 0.5) as f32,
            ((check_bounds.y0 + check_bounds.y1) * 0.5) as f32,
        );
        draw_settings(
            &UpdateStatus::Idle,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut actions,
        );
        draw_settings(
            &UpdateStatus::Idle,
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            &mut actions,
        );
        assert!(actions.contains(&Action::CheckForUpdates));

        // 2. When an update is available, the sidebar shows "Update to v0.2.0"
        // and clicking it opens the release URL.
        let draw_sidebar = |update: &UpdateStatus, events, actions: &mut Vec<Action>| {
            let auth = Auth::default();
            let palette = Palette::dark();
            let mut output = ctx.run_ui(frame(events), |ui| {
                ui::sidebar::show(
                    ui,
                    &Page::Home,
                    &auth,
                    &LibraryView::default(),
                    None,
                    &ArtworkCache::default(),
                    &palette,
                    update,
                    actions,
                )
            });
            output.textures_delta.clear();
            output
        };
        let release = Release {
            version: "0.2.0".into(),
            url: "https://github.com/jorj-pineda/YumuZip/releases/tag/v0.2.0".into(),
            installable: false,
        };
        let available = UpdateStatus::Available(release.clone());
        let drawn = draw_sidebar(&available, vec![], &mut actions);
        let tree = drawn
            .platform_output
            .accesskit_update
            .expect("accesskit is on");
        let update_bounds = tree
            .nodes
            .iter()
            .find_map(|(_, node)| (node.label() == Some("Update to v0.2.0")).then(|| node.bounds()))
            .flatten()
            .expect("Update to v0.2.0 button should appear in sidebar");
        let pos = egui::pos2(
            ((update_bounds.x0 + update_bounds.x1) * 0.5) as f32,
            ((update_bounds.y0 + update_bounds.y1) * 0.5) as f32,
        );
        draw_sidebar(
            &available,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut actions,
        );
        let click_out = draw_sidebar(
            &available,
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            &mut actions,
        );
        let opened_url = click_out.platform_output.commands.iter().find_map(|cmd| {
            if let egui::OutputCommand::OpenUrl(open) = cmd {
                Some(open.url.as_str())
            } else {
                None
            }
        });
        assert_eq!(opened_url, Some(release.url.as_str()));
    }

    #[test]
    fn update_arriving_mid_click_cannot_redirect_sign_in_or_check_for_updates() {
        use crate::update::{Release, UpdateStatus};
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let frame = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(760.0, 900.0),
            )),
            events,
            ..Default::default()
        };
        let draw_sidebar = |update: &UpdateStatus, events, actions: &mut Vec<Action>| {
            let auth = Auth::default();
            let palette = Palette::dark();
            let mut output = ctx.run_ui(frame(events), |ui| {
                ui::sidebar::show(
                    ui,
                    &Page::Home,
                    &auth,
                    &LibraryView::default(),
                    None,
                    &ArtworkCache::default(),
                    &palette,
                    update,
                    actions,
                )
            });
            output.textures_delta.clear();
            output
        };
        let draw_settings = |update: &UpdateStatus, events, actions: &mut Vec<Action>| {
            let auth = Auth::default();
            let palette = Palette::dark();
            let mut output = ctx.run_ui(frame(events), |ui| {
                ui::settings::show(
                    ui,
                    ui::settings::SettingsView {
                        theme: ThemeMode::Dark,
                        accent: None,
                        autoplay: true,
                        color_from_art: false,
                        normalize_volume: true,
                        equalizer: EqSettings::default(),
                        output: None,
                        outputs: None,
                        shuffle: false,
                        radio_mode: RadioMode::SimilarArtists,
                        update_channel: UpdateChannel::Stable,
                        zoom: 1.0,
                        update,
                        auth: &auth,
                        palette: &palette,
                    },
                    actions,
                )
            });
            output.textures_delta.clear();
            output
        };
        let button_center = |output: &egui::FullOutput, label: &str| {
            let tree = output
                .platform_output
                .accesskit_update
                .as_ref()
                .expect("accesskit is on");
            let bounds = tree
                .nodes
                .iter()
                .find_map(|(_, node)| (node.label() == Some(label)).then(|| node.bounds()))
                .flatten()
                .unwrap_or_else(|| panic!("{label:?} button should be present"));
            egui::pos2(
                ((bounds.x0 + bounds.x1) * 0.5) as f32,
                ((bounds.y0 + bounds.y1) * 0.5) as f32,
            )
        };
        let release = Release {
            version: "0.2.0".into(),
            url: "https://github.com/jorj-pineda/YumuZip/releases/tag/v0.2.0".into(),
            installable: false,
        };
        let available = UpdateStatus::Available(release);

        // 1. Press down on "Sign in", then have an update arrive before release.
        let mut actions = Vec::new();
        let drawn = draw_sidebar(&UpdateStatus::Idle, vec![], &mut actions);
        let sign_in_pos = button_center(&drawn, "Sign in");
        draw_sidebar(
            &UpdateStatus::Idle,
            vec![
                egui::Event::PointerMoved(sign_in_pos),
                egui::Event::PointerButton {
                    pos: sign_in_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut actions,
        );
        let release_out = draw_sidebar(
            &available,
            vec![egui::Event::PointerButton {
                pos: sign_in_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            &mut actions,
        );
        assert!(
            !release_out
                .platform_output
                .commands
                .iter()
                .any(|c| matches!(c, egui::OutputCommand::OpenUrl(_))),
            "releasing a Sign in click when an update appears must not open the release URL"
        );

        // 2. Press down on "Check for updates" on Settings page, then have an
        // update arrive before release.
        let drawn = draw_settings(&UpdateStatus::Idle, vec![], &mut actions);
        let check_pos = button_center(&drawn, "Check for updates");
        draw_settings(
            &UpdateStatus::Idle,
            vec![
                egui::Event::PointerMoved(check_pos),
                egui::Event::PointerButton {
                    pos: check_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut actions,
        );
        let release_out = draw_settings(
            &available,
            vec![egui::Event::PointerButton {
                pos: check_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            &mut actions,
        );
        assert!(
            !release_out
                .platform_output
                .commands
                .iter()
                .any(|c| matches!(c, egui::OutputCommand::OpenUrl(_))),
            "releasing a Check for updates click when an update appears must not open the release URL"
        );

        // 3. Press down on "Checking for updates…" while busy, let the check
        // finish as UpToDate, then release: must NOT start a second check.
        actions.clear();
        let checking = UpdateStatus::Checking { manual: true };
        let drawn = draw_settings(&checking, vec![], &mut actions);
        let busy_pos = button_center(&drawn, "Checking for updates…");
        draw_settings(
            &checking,
            vec![
                egui::Event::PointerMoved(busy_pos),
                egui::Event::PointerButton {
                    pos: busy_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut actions,
        );
        draw_settings(
            &UpdateStatus::UpToDate,
            vec![egui::Event::PointerButton {
                pos: busy_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            &mut actions,
        );
        assert!(
            !actions.contains(&Action::CheckForUpdates),
            "releasing a press that began while busy must not trigger a second update check"
        );
    }

    #[test]
    fn keyboard_update_check_keeps_focus_and_blocks_space_from_toggling_playback() {
        use crate::backend::PlayTrack;
        use crate::update::{CheckOutcome, Release, UpdateStatus};

        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut app = App::new(Backend::offline("offline"));
        app.playback.queue = vec![crate::ui::player_bar::QueueItem {
            uid: 1,
            track: PlayTrack {
                id: "v1".into(),
                title: "Track 1".into(),
                subtitle: "Artist".into(),
                artists: vec![],
                album: None,
                duration_secs: Some(180),
                artwork: None,
            },
        }];
        app.playback.index = Some(0);
        app.playback.status = PlayStatus::Playing;

        let now = std::cell::Cell::new(0.0);
        let draw = |app: &mut App, events: Vec<egui::Event>| {
            now.set(now.get() + 0.05);
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                time: Some(now.get()),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.draw_frame(ui));
            output.textures_delta.clear();
            output
        };
        let key_event = |key: egui::Key, pressed: bool| egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let key_tap = |key: egui::Key| vec![key_event(key, true), key_event(key, false)];
        let focused_label = |output: &egui::FullOutput| -> Option<String> {
            let tree = output.platform_output.accesskit_update.as_ref()?;
            let focus = tree.focus;
            tree.nodes
                .iter()
                .find(|(id, _)| *id == focus)
                .and_then(|(_, node)| node.label().map(str::to_string))
        };

        // Open Settings page and Tab until "Check for updates" is focused.
        app.apply(Action::Open(Page::Settings));
        draw(&mut app, vec![]);
        let mut found = false;
        for _ in 0..40 {
            let out = draw(&mut app, key_tap(egui::Key::Tab));
            if focused_label(&out).as_deref() == Some("Check for updates") {
                found = true;
                break;
            }
        }
        assert!(
            found,
            "Tab should reach 'Check for updates' on Settings page"
        );

        // Press Space to start a manual update check; playback must stay Playing.
        draw(&mut app, key_tap(egui::Key::Space));
        assert_eq!(app.update, UpdateStatus::Checking { manual: true });
        assert_eq!(app.playback.status, PlayStatus::Playing);

        // Draw while checking: focus transfers to the checking button, and
        // pressing Space again must NOT toggle playback.
        draw(&mut app, vec![]);
        let busy_out = draw(&mut app, vec![]);
        assert_eq!(
            focused_label(&busy_out).as_deref(),
            Some("Checking for updates…")
        );
        draw(&mut app, key_tap(egui::Key::Space));
        assert_eq!(
            app.playback.status,
            PlayStatus::Playing,
            "Space while checking for updates must not pause playback"
        );

        // When the check fails (error label appears above the button), focus
        // transfers to "Check for updates", and Space retries instead of
        // pausing playback.
        let req1 = app.update_request;
        app.handle(Event::UpdateChecked {
            request: req1,
            result: Err("Could not reach GitHub.".into()),
        });
        draw(&mut app, vec![]);
        let failed_out = draw(&mut app, vec![]);
        assert_eq!(
            focused_label(&failed_out).as_deref(),
            Some("Check for updates")
        );
        // Retry via Enter and keep Enter held down until UpToDate arrives.
        draw(&mut app, vec![key_event(egui::Key::Enter, true)]);
        assert_eq!(app.update, UpdateStatus::Checking { manual: true });
        assert_eq!(
            app.playback.status,
            PlayStatus::Playing,
            "Enter after failed update check must retry rather than pause playback"
        );
        // Retry hides the error label again; focus stays on "Checking for updates…".
        draw(&mut app, vec![]);
        let retry_busy_out = draw(&mut app, vec![]);
        assert_eq!(
            focused_label(&retry_busy_out).as_deref(),
            Some("Checking for updates…")
        );

        // When the check finishes UpToDate while Enter is still held, focus
        // transfers to "Check for updates" and Enter auto-repeat must NOT
        // start another check.
        let req2 = app.update_request;
        app.handle(Event::UpdateChecked {
            request: req2,
            result: Ok(CheckOutcome::UpToDate),
        });
        draw(&mut app, vec![]);
        let up_to_date_out = draw(&mut app, vec![]);
        assert_eq!(
            focused_label(&up_to_date_out).as_deref(),
            Some("Check for updates")
        );
        draw(
            &mut app,
            vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: true,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(
            app.update,
            UpdateStatus::UpToDate,
            "held Enter auto-repeat must not start a second check"
        );
        // Release Enter before starting the next check.
        draw(&mut app, vec![key_event(egui::Key::Enter, false)]);

        // Start another check by pressing and holding Enter, then finish with
        // Available: focus transfers cleanly to "Update to v0.2.0" and held
        // Enter auto-repeat must NOT open the browser.
        draw(&mut app, vec![key_event(egui::Key::Enter, true)]);
        assert_eq!(app.update, UpdateStatus::Checking { manual: true });
        draw(&mut app, vec![]);
        let req3 = app.update_request;
        app.handle(Event::UpdateChecked {
            request: req3,
            result: Ok(CheckOutcome::Available(Release {
                version: "0.2.0".into(),
                url: "https://github.com/jorj-pineda/YumuZip/releases/tag/v0.2.0".into(),
                installable: false,
            })),
        });
        draw(&mut app, vec![]);
        let avail_out = draw(&mut app, vec![]);
        assert_eq!(
            focused_label(&avail_out).as_deref(),
            Some("Update to v0.2.0")
        );
        assert_eq!(app.playback.status, PlayStatus::Playing);

        let repeat_out = draw(
            &mut app,
            vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: true,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(
            !repeat_out
                .platform_output
                .commands
                .iter()
                .any(|c| matches!(c, egui::OutputCommand::OpenUrl(_))),
            "held Enter auto-repeat must not open the release URL"
        );
        draw(&mut app, vec![key_event(egui::Key::Enter, false)]);
        let fresh_out = draw(&mut app, key_tap(egui::Key::Enter));
        assert!(
            fresh_out.platform_output.commands.iter().any(|c| matches!(
                c,
                egui::OutputCommand::OpenUrl(open)
                    if open.url == "https://github.com/jorj-pineda/YumuZip/releases/tag/v0.2.0"
            )),
            "a fresh Enter press should open the release URL"
        );
    }

    #[test]
    fn repeat_goes_round_the_queue_or_replays_one_song_and_is_saved() {
        use crate::backend::PlayTrack;
        let track = |id: &str| PlayTrack {
            id: id.into(),
            title: id.into(),
            subtitle: String::new(),
            artists: vec![],
            album: None,
            duration_secs: None,
            artwork: None,
        };
        let mut app = App::new(Backend::offline("offline"));
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        app.apply(Action::PlayQueue {
            tracks: vec![track("a"), track("b")],
            start_index: 1,
            from: None,
        });
        let end = |app: &mut App| {
            app.handle_player_event(PlayerEvent::TrackEnded {
                generation: app.playback.generation,
                error: None,
            });
        };
        assert!(!app.playback.has_next(), "off: the last song has no next");

        app.apply(Action::CycleRepeat);
        assert_eq!(app.playback.repeat, RepeatMode::All);
        assert_eq!(app.current_settings().repeat, RepeatMode::All, "saved");
        assert!(app.playback.has_next(), "all: next wraps to the first");
        end(&mut app);
        assert_eq!(app.playback.current_id(), Some("a"), "all: starts over");
        assert!(
            matches!(app.playback.radio, Radio::None),
            "repeat wins over autoplay"
        );

        app.apply(Action::CycleRepeat);
        assert_eq!(app.playback.repeat, RepeatMode::One);
        end(&mut app);
        assert_eq!(app.playback.current_id(), Some("a"), "one: same song again");
        app.apply(Action::NextTrack);
        assert_eq!(app.playback.current_id(), Some("b"), "Next still skips");
        assert!(!app.playback.has_next(), "one: Next does not wrap");
        app.apply(Action::NextTrack);
        assert_eq!(app.playback.index, Some(1), "one: Next at the end stays");

        app.apply(Action::CycleRepeat);
        assert_eq!(app.playback.repeat, RepeatMode::Off);
        end(&mut app);
        assert_eq!(app.playback.status, PlayStatus::Stopped, "off: queue ends");
    }

    #[test]
    fn shuffle_preserves_current_track_and_restores_original_order_when_disabled() {
        use crate::backend::PlayTrack;
        let track = |id: &str| PlayTrack {
            id: id.into(),
            title: id.into(),
            subtitle: String::new(),
            artists: vec![],
            album: None,
            duration_secs: None,
            artwork: None,
        };
        let tracks: Vec<PlayTrack> = (0..12).map(|i| track(&format!("v{i}"))).collect();

        let mut app = App::new(Backend::offline("offline"));
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };

        // Start a queue at index 2 with shuffle off.
        app.apply(Action::PlayQueue {
            tracks: tracks.clone(),
            start_index: 2,
            from: None,
        });
        assert!(!app.playback.shuffle);
        assert_eq!(app.playback.index, Some(2));
        assert_eq!(app.playback.current_id(), Some("v2"));

        // Toggle shuffle ON: keeps 0..=2 in place and retains all 12 tracks.
        app.apply(Action::ToggleShuffle);
        assert!(app.playback.shuffle);
        assert_eq!(app.playback.index, Some(2));
        assert_eq!(app.playback.current_id(), Some("v2"));
        assert_eq!(app.playback.queue.len(), 12);
        assert_eq!(app.playback.queue[0].track.id, "v0");
        assert_eq!(app.playback.queue[1].track.id, "v1");
        assert_eq!(app.playback.queue[2].track.id, "v2");

        // Toggle shuffle OFF: restores exact original order and keeps v2 active.
        app.apply(Action::ToggleShuffle);
        assert!(!app.playback.shuffle);
        assert_eq!(app.playback.index, Some(2));
        assert_eq!(app.playback.current_id(), Some("v2"));
        let ids: Vec<&str> = app
            .playback
            .queue
            .iter()
            .map(|i| i.track.id.as_str())
            .collect();
        let expected: Vec<String> = (0..12).map(|i| format!("v{i}")).collect();
        let expected_refs: Vec<&str> = expected.iter().map(String::as_str).collect();
        assert_eq!(ids, expected_refs);

        // Starting a new queue with shuffle ON puts the clicked track first
        // at index 0, keeps all tracks, and unshuffling keeps v4 at index 0
        // while restoring the remaining tracks in original order.
        app.apply(Action::ToggleShuffle);
        assert!(app.playback.shuffle);
        app.apply(Action::PlayQueue {
            tracks,
            start_index: 4,
            from: None,
        });
        assert_eq!(app.playback.index, Some(0));
        assert_eq!(app.playback.current_id(), Some("v4"));
        assert_eq!(app.playback.queue.len(), 12);

        app.apply(Action::ToggleShuffle);
        assert!(!app.playback.shuffle);
        assert_eq!(app.playback.index, Some(0));
        assert_eq!(app.playback.current_id(), Some("v4"));
        let restored_up_next: Vec<&str> = app.playback.queue[1..]
            .iter()
            .map(|i| i.track.id.as_str())
            .collect();
        assert_eq!(
            restored_up_next,
            vec![
                "v0", "v1", "v2", "v3", "v5", "v6", "v7", "v8", "v9", "v10", "v11"
            ]
        );

        // Play Next while shuffled stays immediately after the current track
        // when shuffle is turned off.
        app.apply(Action::PlayQueue {
            tracks: vec![track("A"), track("B")],
            start_index: 0,
            from: None,
        });
        app.apply(Action::ToggleShuffle);
        app.apply(Action::PlayNext(track("X")));
        app.apply(Action::ToggleShuffle);
        let ids: Vec<&str> = app
            .playback
            .queue
            .iter()
            .map(|i| i.track.id.as_str())
            .collect();
        assert_eq!(ids, vec!["A", "X", "B"]);

        // Clearing Up Next while shuffled stays cleared after turning shuffle
        // off (played history never moves back into Up Next).
        app.apply(Action::ToggleShuffle);
        app.apply(Action::PlayQueue {
            tracks: vec![track("A"), track("B")],
            start_index: 1,
            from: None,
        });
        app.apply(Action::NextTrack);
        assert_eq!(app.playback.current_id(), Some("A"));
        app.apply(Action::AddToQueue(track("X")));
        app.apply(Action::ClearUpNext);
        assert_eq!(app.playback.queue.len(), 2);
        app.apply(Action::ToggleShuffle);
        assert_eq!(
            app.playback.index,
            Some(1),
            "current track stays at end with empty Up Next"
        );
        assert_eq!(app.playback.queue.len(), 2);

        // Play Next added BEFORE enabling shuffle stays immediately after the
        // current track when shuffle is turned on.
        app.apply(Action::PlayQueue {
            tracks: (0..8).map(|i| track(&format!("s{i}"))).collect(),
            start_index: 0,
            from: None,
        });
        assert!(!app.playback.shuffle);
        app.apply(Action::PlayNext(track("PN")));
        app.apply(Action::ToggleShuffle);
        assert!(app.playback.shuffle);
        assert_eq!(app.playback.queue[0].track.id, "s0");
        assert_eq!(app.playback.queue[1].track.id, "PN");
    }

    #[test]
    fn songs_that_start_go_to_the_top_of_history_and_clear_empties_it() {
        use crate::backend::PlayTrack;

        let dir = std::env::temp_dir().join(format!("yumu-history-app-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let settings_path = dir.join("settings.json");
        let history_path = dir.join("history.json");
        let song = |id: &str, title: &str| PlayTrack {
            id: id.into(),
            title: title.into(),
            subtitle: "Artist".into(),
            artists: vec![],
            album: None,
            duration_secs: Some(200),
            artwork: None,
        };
        let mut app = App::with_settings(
            Backend::offline_with_settings_path("offline", settings_path.clone()),
            PlayerController::noop(0.5),
            Settings::default(),
        );
        app.auth.status = AuthStatus::SignedIn {
            premium: PremiumStatus::Premium,
            sign_out_error: None,
        };
        app.apply(Action::PlayQueue {
            tracks: vec![
                song("t0", "Skipped Song"),
                song("t1", "First Song"),
                song("t2", "Second Song"),
            ],
            start_index: 0,
            from: None,
        });
        // Paused while loading, then skipped: never heard, never recorded.
        app.apply(Action::TogglePause);
        app.handle_player_event(PlayerEvent::Started {
            generation: app.playback.generation,
            duration: None,
        });
        assert_eq!(app.playback.status, PlayStatus::Paused);
        assert!(
            app.history.tracks.is_empty(),
            "a song that loaded paused is not recorded yet"
        );
        app.apply(Action::NextTrack);
        app.handle_player_event(PlayerEvent::Started {
            generation: app.playback.generation,
            duration: None,
        });
        if app.playback.status == PlayStatus::Paused {
            // Still paused: it counts once it is resumed.
            assert!(app.history.tracks.is_empty());
            app.apply(Action::TogglePause);
            let resume_id = app.playback.pending_resume.expect("resume is tracked");
            app.handle_player_event(PlayerEvent::Resumed {
                generation: app.playback.generation,
                resume_id,
                result: Ok(()),
            });
        }
        let ids: Vec<_> = app.history.tracks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["t1"]);
        // Pausing and resuming the same song does not record it again.
        app.apply(Action::TogglePause);
        app.apply(Action::TogglePause);
        if let Some(resume_id) = app.playback.pending_resume {
            app.handle_player_event(PlayerEvent::Resumed {
                generation: app.playback.generation,
                resume_id,
                result: Ok(()),
            });
        }
        assert_eq!(app.history.tracks.len(), 1);
        app.apply(Action::NextTrack);
        app.handle_player_event(PlayerEvent::Started {
            generation: app.playback.generation,
            duration: None,
        });
        let ids: Vec<_> = app.history.tracks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["t2", "t1"]);

        // The page lists them, newest first.
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        app.apply(Action::Open(Page::History));
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(960.0, 600.0),
                )),
                ..Default::default()
            },
            |ui| app.draw_frame(ui),
        );
        out.textures_delta.clear();
        let labels: Vec<String> = out
            .platform_output
            .accesskit_update
            .expect("accesskit is on")
            .nodes
            .iter()
            .filter_map(|(_, node)| node.label().map(str::to_string))
            .collect();
        let second = labels.iter().position(|l| l == "Second Song");
        let first = labels.iter().position(|l| l == "First Song");
        assert!(
            second.is_some() && first.is_some() && second < first,
            "History lists both songs, newest first: {labels:?}"
        );

        // Dropping the app finishes the pending write.
        drop(app);
        let saved = crate::history::History::load_from(&history_path);
        let ids: Vec<_> = saved.tracks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["t2", "t1"]);

        let mut app = App::with_settings(
            Backend::offline_with_settings_path("offline", settings_path),
            PlayerController::noop(0.5),
            Settings::default(),
        );
        app.history = saved;
        app.apply(Action::ClearHistory);
        assert!(app.history.tracks.is_empty());
        drop(app);
        assert!(
            crate::history::History::load_from(&history_path)
                .tracks
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn back_and_forward_with_empty_history_do_not_leave_the_mini_player() {
        let mut app = App::new(Backend::offline("offline"));
        app.apply(Action::ToggleMiniPlayer);
        app.window_mode_dirty = false;

        // With nowhere to go back or forward, stay in the Mini player.
        app.apply(Action::GoBack);
        assert!(app.mini && !app.window_mode_dirty);
        app.apply(Action::GoForward);
        assert!(app.mini && !app.window_mode_dirty);

        // Once there is a page to go back to, GoBack leaves the Mini player.
        app.apply(Action::Open(Page::Library));
        assert!(!app.mini && app.page == Page::Library);
        app.apply(Action::ToggleMiniPlayer);
        app.window_mode_dirty = false;
        app.apply(Action::GoForward);
        assert!(app.mini && !app.window_mode_dirty);
        app.apply(Action::GoBack);
        assert!(!app.mini && app.window_mode_dirty && app.page == Page::Home);

        // And GoForward leaves the Mini player when forward history exists.
        app.apply(Action::ToggleMiniPlayer);
        app.window_mode_dirty = false;
        app.apply(Action::GoForward);
        assert!(!app.mini && app.window_mode_dirty && app.page == Page::Library);
    }
}
