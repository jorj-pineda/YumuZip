//! Album, artist, and playlist detail views.
//!
//! Draws whichever detail page is currently open and emits [`Action`]s when
//! the user clicks an artist, album, playlist, or retry button.
//
// The section and track-list layout follows Spotifast (MIT),
// src/ui/collection.rs and src/ui/artist.rs.

use std::collections::{HashSet, VecDeque};

use eframe::egui::{self, Align, CornerRadius, CursorIcon, Label, Layout, RichText, Stroke};

use super::artwork::{self, ArtStyle, ArtworkCache};
use super::{Action, Page, QueuePlace};
use crate::backend::{
    AlbumDetail, AlbumRef, ArtistDetail, ArtistRef, Detail, DetailKind, PlayTrack, PlaylistDetail,
    Row, TrackRow,
};
use crate::theme::Palette;

/// Maximum number of recently visited detail pages kept in memory so Back and
/// Forward feel instant without unbounded RAM growth.
const MAX_CACHE: usize = 16;

#[derive(Debug, PartialEq)]
pub enum DetailLoad {
    Loading,
    Loaded(Detail),
    Failed(String),
}

struct CachedDetail {
    kind: DetailKind,
    id: String,
    from_library: bool,
    detail: Detail,
    seen_tv_continuations: HashSet<String>,
}

#[derive(Default)]
pub struct DetailView {
    /// Counts detail requests so answers to earlier navigations are dropped.
    pub request: u64,
    /// Counts playlist pagination requests so late pages are dropped.
    pub more_request: u64,
    /// Whether another page of playlist tracks is currently loading.
    pub loading_more: bool,
    /// Error from the last "load more" request on the current playlist, if any.
    pub more_error: Option<String>,
    /// True if a Library playlist detail request failed while sign-out was in
    /// progress, so it should retry automatically if sign-out leaves the user
    /// signed in.
    pub retry_after_sign_out: bool,
    /// True if a Library playlist pagination request failed while sign-out was
    /// in progress, so it should retry automatically on `StillSignedIn`.
    pub retry_more_after_sign_out: bool,
    /// TV continuation tokens already completed for the currently open playlist,
    /// so a looping server response cannot append duplicate tracks indefinitely.
    pub seen_tv_continuations: HashSet<String>,
    /// The TV continuation token currently in flight for `more_request`, if any.
    pub pending_tv_continuation: Option<String>,
    /// State for the currently open detail page, if any.
    pub current: Option<DetailLoad>,
    /// Bounded LRU cache of recently loaded detail pages, keyed by
    /// `(kind, id, from_library)` so signed-in Library playlists and public
    /// playlists with the same ID never share cached tracks or continuations.
    /// Stores each playlist's completed TV continuation tokens so revisiting a
    /// cached playlist preserves loop protection across Back/Forward navigation.
    cache: VecDeque<CachedDetail>,
}

impl DetailView {
    /// Drop every cached copy of the page with this id, so it is fetched
    /// again on its next visit.
    pub fn forget(&mut self, id: &str) {
        self.cache.retain(|entry| entry.id != id);
    }

    /// Look up a cached detail page and its seen TV continuation tokens,
    /// promoting the entry to most-recent on hit.
    pub fn get_cached(
        &mut self,
        kind: DetailKind,
        id: &str,
        from_library: bool,
    ) -> Option<(Detail, HashSet<String>)> {
        let pos = self
            .cache
            .iter()
            .position(|e| e.kind == kind && e.id == id && e.from_library == from_library)?;
        let entry = self.cache.remove(pos)?;
        let out = (entry.detail.clone(), entry.seen_tv_continuations.clone());
        self.cache.push_back(entry);
        Some(out)
    }

    /// Insert or refresh a detail page and its seen TV continuation tokens in
    /// the bounded cache.
    pub fn insert_cache(
        &mut self,
        kind: DetailKind,
        id: String,
        from_library: bool,
        detail: Detail,
        seen_tv_continuations: HashSet<String>,
    ) {
        if let Some(pos) = self
            .cache
            .iter()
            .position(|e| e.kind == kind && e.id == id && e.from_library == from_library)
        {
            self.cache.remove(pos);
        }
        if self.cache.len() >= MAX_CACHE {
            self.cache.pop_front();
        }
        self.cache.push_back(CachedDetail {
            kind,
            id,
            from_library,
            detail,
            seen_tv_continuations,
        });
    }

    /// Clear all cached detail pages (for example after signing out, so
    /// private library playlists never linger in memory).
    pub fn clear_cache(&mut self) {
        self.cache.clear();
    }
}

/// Which detail page is being drawn (its kind, ID, fallback title, and
/// currently playing track ID for highlighting).
#[derive(Clone, Copy)]
pub struct DetailTarget<'a> {
    pub kind: DetailKind,
    pub id: &'a str,
    pub fallback_title: &'a str,
    pub playing_id: Option<&'a str>,
    /// See [`Page::Detail`].
    pub from_library: bool,
}

pub fn show(
    ui: &mut egui::Ui,
    target: DetailTarget<'_>,
    view: &DetailView,
    artwork: &ArtworkCache,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    match &view.current {
        None | Some(DetailLoad::Loading) => {
            ui.heading(target.fallback_title);
            ui.add_space(6.0);
            ui.label(RichText::new("Loading…").weak());
        }
        Some(DetailLoad::Failed(why)) => {
            ui.heading(target.fallback_title);
            ui.add_space(8.0);
            ui.colored_label(ui.visuals().error_fg_color, why);
            ui.add_space(10.0);
            if super::clicked(&ui.button("Retry")) {
                actions.push(Action::RetryDetail);
            }
        }
        Some(DetailLoad::Loaded(detail)) => {
            egui::ScrollArea::vertical()
                .id_salt((target.kind, target.id))
                .auto_shrink(false)
                .show(ui, |ui| {
                    super::scrolled::moves_as_one(ui);
                    match detail {
                        Detail::Album(album) => {
                            show_album(ui, album, target.playing_id, artwork, palette, actions)
                        }
                        Detail::Playlist(playlist) => show_playlist(
                            ui,
                            playlist,
                            target.id,
                            // A mix has no title of its own: the page names it.
                            if playlist.title.is_empty() {
                                target.fallback_title
                            } else {
                                &playlist.title
                            },
                            target.playing_id,
                            target.from_library,
                            view,
                            artwork,
                            palette,
                            actions,
                        ),
                        Detail::Artist(artist) => {
                            show_artist(ui, artist, target.playing_id, artwork, palette, actions)
                        }
                    }
                });
        }
    }
}

/// The History page: songs played in YumuZip, newest first.
pub fn show_history(
    ui: &mut egui::Ui,
    tracks: &[PlayTrack],
    playing_id: Option<&str>,
    artwork: &ArtworkCache,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    let confirm_id = ui.id().with("history_confirm_clear");
    let mut confirming = ui.data(|d| d.get_temp::<bool>(confirm_id).unwrap_or(false));
    ui.heading("History");
    ui.add_space(4.0);
    ui.label(
        RichText::new("Songs you played in YumuZip, newest first. Kept on this computer.").weak(),
    );
    let rows: Vec<TrackRow> = tracks.iter().map(TrackRow::from_play_track).collect();
    if !rows.is_empty() {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let play = egui::Button::new(RichText::new("Play").color(palette.on_accent))
                .fill(palette.accent);
            if super::clicked(&ui.add(play)) {
                emit_play_tracks(&rows, 0, &[], None, None, None, actions);
            }
            if confirming {
                let songs = crate::backend::song_count_label(rows.len() as u64);
                ui.label(format!("Clear {songs} from History?"));
                if super::clicked(&ui.button("Clear")) {
                    actions.push(Action::ClearHistory);
                    confirming = false;
                }
                if super::clicked(&ui.button("Cancel")) {
                    confirming = false;
                }
            } else if super::clicked(&ui.button("Clear history")) {
                confirming = true;
            }
        });
    } else {
        confirming = false;
    }
    ui.data_mut(|d| d.insert_temp(confirm_id, confirming));
    ui.add_space(12.0);
    ui.separator();
    ui.add_space(4.0);
    if rows.is_empty() {
        ui.label(RichText::new("Songs you play will show up here.").weak());
        return;
    }
    egui::ScrollArea::vertical()
        .id_salt("history")
        .auto_shrink(false)
        .show(ui, |ui| {
            super::scrolled::moves_as_one(ui);
            for (i, (row, track)) in rows.iter().zip(tracks).enumerate() {
                if draw_track_row(
                    ui,
                    row,
                    playing_id == Some(row.id.as_str()),
                    &|| track.clone(),
                    artwork,
                    palette,
                    actions,
                ) {
                    emit_play_tracks(&rows, i, &[], None, None, None, actions);
                }
            }
        });
}

fn emit_play_tracks(
    tracks: &[TrackRow],
    start: usize,
    fallback_artists: &[ArtistRef],
    fallback_album: Option<&AlbumRef>,
    fallback_artwork: Option<&str>,
    from: Option<&str>,
    actions: &mut Vec<Action>,
) {
    let mut queue = Vec::new();
    let mut start_index = 0;
    for (i, t) in tracks.iter().enumerate() {
        if t.id.is_empty() {
            continue;
        }
        if i == start {
            start_index = queue.len();
        }
        queue.push(PlayTrack::from_track_row(
            t,
            fallback_artists,
            fallback_album,
            fallback_artwork,
        ));
    }
    if !queue.is_empty() {
        actions.push(Action::PlayQueue {
            tracks: queue,
            start_index,
            from: from.map(str::to_owned),
        });
    }
}

fn show_album(
    ui: &mut egui::Ui,
    album: &AlbumDetail,
    playing_id: Option<&str>,
    artwork: &ArtworkCache,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    let album_ref = AlbumRef {
        id: (!album.id.is_empty()).then(|| album.id.clone()),
        name: album.title.clone(),
    };
    ui.horizontal(|ui| {
        if let Some(url) = &album.artwork {
            let (_, art_rect) = ui.allocate_space(egui::vec2(112.0, 112.0));
            artwork::paint(
                ui,
                art_rect,
                url,
                ArtStyle::HeaderSquare,
                palette,
                artwork,
                actions,
            );
            ui.add_space(8.0);
        }
        ui.vertical(|ui| {
            ui.heading(&album.title);
            if !album.artists.is_empty() {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for (i, artist) in album.artists.iter().enumerate() {
                        if i > 0 {
                            ui.label(RichText::new(",").weak());
                        }
                        if let Some(id) = &artist.id {
                            let button = ui.button(&artist.name);
                            if button.gained_focus() {
                                button.scroll_to_me_animation(
                                    None,
                                    egui::style::ScrollAnimation::none(),
                                );
                            }
                            if super::clicked(&button) {
                                actions.push(Action::Open(Page::detail(
                                    DetailKind::Artist,
                                    id.clone(),
                                    artist.name.clone(),
                                )));
                            }
                        } else {
                            ui.label(&artist.name);
                        }
                    }
                });
            }
            if !album.subtitle.is_empty() {
                ui.add_space(4.0);
                ui.label(RichText::new(&album.subtitle).weak());
            }
            if album.tracks.iter().any(|t| !t.id.is_empty()) {
                ui.add_space(8.0);
                let play = egui::Button::new(RichText::new("Play").color(palette.on_accent))
                    .fill(palette.accent);
                if super::clicked(&ui.add(play)) {
                    emit_play_tracks(
                        &album.tracks,
                        0,
                        &album.artists,
                        Some(&album_ref),
                        album.artwork.as_deref(),
                        None,
                        actions,
                    );
                }
            }
        });
    });
    if let Some(desc) = &album.description {
        ui.add_space(8.0);
        draw_description(ui, ("album", &album.id), desc, palette);
    }
    ui.add_space(12.0);
    ui.separator();
    ui.add_space(4.0);
    if album.tracks.is_empty() {
        ui.label(RichText::new("No tracks listed for this album.").weak());
    } else {
        for (i, track) in album.tracks.iter().enumerate() {
            if draw_track_row(
                ui,
                track,
                playing_id == Some(track.id.as_str()),
                &|| {
                    PlayTrack::from_track_row(
                        track,
                        &album.artists,
                        Some(&album_ref),
                        album.artwork.as_deref(),
                    )
                },
                artwork,
                palette,
                actions,
            ) && !track.id.is_empty()
            {
                emit_play_tracks(
                    &album.tracks,
                    i,
                    &album.artists,
                    Some(&album_ref),
                    album.artwork.as_deref(),
                    None,
                    actions,
                );
            }
        }
    }
}

/// The find box of a playlist's page.
pub fn find_id(playlist_id: &str) -> egui::Id {
    egui::Id::new(("find_in_playlist", playlist_id))
}

/// The playlist page's "find" box. What is typed is kept per playlist.
fn find_field(ui: &mut egui::Ui, playlist_id: &str, palette: &Palette) -> String {
    let key = find_id(playlist_id);
    let mut find = ui.data(|data| data.get_temp::<String>(key).unwrap_or_default());
    ui.horizontal(|ui| {
        let field = ui.add(
            egui::TextEdit::singleline(&mut find)
                .id(key)
                .hint_text("Find in this playlist")
                .desired_width(ui.available_width().min(320.0)),
        );
        if field.changed() {
            crate::fonts::notice(&find);
        }
        if field.gained_focus() {
            field.scroll_to_me_animation(None, egui::style::ScrollAnimation::none());
        }
        // egui draws a focused TextEdit border with `selection.stroke` (white
        // on red), which is nearly invisible on light themes. Paint the same
        // high-contrast focus outline used on Search and other controls.
        if field.has_focus() {
            ui.painter().rect_stroke(
                field.rect,
                CornerRadius::same(6),
                Stroke::new(1.5, palette.text),
                egui::StrokeKind::Inside,
            );
        }
        if !find.is_empty() && super::clicked(&ui.button("Clear")) {
            find.clear();
        }
    });
    ui.data_mut(|data| data.insert_temp(key, find.clone()));
    ui.add_space(6.0);
    find
}

/// Whether each of the lowercase `words` is in the song's title or credits.
fn matches_words(track: &TrackRow, words: &[String]) -> bool {
    if words.is_empty() {
        return true;
    }
    let mut text = format!("{}\n{}", track.title, track.subtitle);
    let credits = track.artists.iter().map(|a| &a.name);
    for name in credits.chain(track.album.iter().map(|a| &a.name)) {
        text.push('\n');
        text.push_str(name);
    }
    let text = text.to_lowercase();
    words.iter().all(|word| text.contains(word.as_str()))
}

#[allow(clippy::too_many_arguments)]
fn show_playlist(
    ui: &mut egui::Ui,
    playlist: &PlaylistDetail,
    id: &str,
    title: &str,
    playing_id: Option<&str>,
    from_library: bool,
    view: &DetailView,
    artwork: &ArtworkCache,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    ui.horizontal(|ui| {
        if let Some(url) = &playlist.artwork {
            let (_, art_rect) = ui.allocate_space(egui::vec2(112.0, 112.0));
            artwork::paint(
                ui,
                art_rect,
                url,
                ArtStyle::HeaderSquare,
                palette,
                artwork,
                actions,
            );
            ui.add_space(8.0);
        }
        ui.vertical(|ui| {
            ui.heading(title);
            if !playlist.subtitle.is_empty() {
                ui.add_space(4.0);
                ui.label(RichText::new(&playlist.subtitle).weak());
            }
            if playlist.tracks.iter().any(|t| !t.id.is_empty()) {
                ui.add_space(8.0);
                let play = egui::Button::new(RichText::new("Play").color(palette.on_accent))
                    .fill(palette.accent);
                if super::clicked(&ui.add(play)) {
                    actions.push(Action::QueueCollection {
                        page: Page::Detail {
                            kind: DetailKind::Playlist,
                            id: id.to_owned(),
                            title: title.to_owned(),
                            from_library,
                        },
                        place: QueuePlace::Now,
                    });
                }
            }
        });
    });
    if let Some(desc) = &playlist.description {
        ui.add_space(8.0);
        draw_description(ui, ("playlist", &playlist.id), desc, palette);
    }
    ui.add_space(12.0);
    ui.separator();
    ui.add_space(4.0);
    let mut find = String::new();
    if !playlist.tracks.is_empty() {
        find = find_field(ui, id, palette);
    }
    // Every word, in any of the title or credits.
    let words: Vec<String> = find.split_whitespace().map(str::to_lowercase).collect();
    if playlist.tracks.is_empty() && playlist.next_page.is_none() {
        ui.label(RichText::new("No songs in this playlist.").weak());
    } else if !playlist.tracks.is_empty() {
        let mut found = false;
        for (i, track) in playlist.tracks.iter().enumerate() {
            if !matches_words(track, &words) {
                continue;
            }
            found = true;
            if draw_track_row(
                ui,
                track,
                playing_id == Some(track.id.as_str()),
                &|| PlayTrack::from_track_row(track, &[], None, playlist.artwork.as_deref()),
                artwork,
                palette,
                actions,
            ) && !track.id.is_empty()
            {
                emit_play_tracks(
                    &playlist.tracks,
                    i,
                    &[],
                    None,
                    playlist.artwork.as_deref(),
                    Some(id),
                    actions,
                );
            }
        }
        if !found {
            ui.label(
                RichText::new(if playlist.next_page.is_some() {
                    "Nothing found yet."
                } else {
                    "No songs match."
                })
                .weak(),
            );
        }
    }
    if playlist.next_page.is_some() {
        ui.add_space(10.0);
        if view.loading_more {
            ui.label(RichText::new("Loading more songs…").weak());
        } else {
            if let Some(why) = &view.more_error {
                ui.colored_label(ui.visuals().error_fg_color, why);
                ui.add_space(6.0);
            }
            let label = if view.more_error.is_some() {
                "Retry loading more songs"
            } else {
                "Load more songs"
            };
            let button = ui.button(label);
            if button.gained_focus() {
                button.scroll_to_me_animation(None, egui::style::ScrollAnimation::none());
            }
            // Scrolling to the end of the list loads the next page by itself,
            // as in Spotifast; Liked Music comes 15 songs at a time. After an
            // error the button waits to be pressed, so a failing page is not
            // asked for again every frame.
            // Finding looks through the whole playlist, so it asks as well.
            let wanted =
                view.more_error.is_none() && (!words.is_empty() || ui.is_rect_visible(button.rect));
            if super::clicked(&button) || wanted {
                actions.push(Action::LoadMorePlaylist);
            }
        }
    }
}

fn show_artist(
    ui: &mut egui::Ui,
    artist: &ArtistDetail,
    playing_id: Option<&str>,
    artwork: &ArtworkCache,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    let artist_ref = [ArtistRef {
        id: (!artist.id.is_empty()).then(|| artist.id.clone()),
        name: artist.name.clone(),
    }];
    ui.horizontal(|ui| {
        if let Some(url) = &artist.artwork {
            let (_, art_rect) = ui.allocate_space(egui::vec2(112.0, 112.0));
            artwork::paint(
                ui,
                art_rect,
                url,
                ArtStyle::HeaderCircle,
                palette,
                artwork,
                actions,
            );
            ui.add_space(8.0);
        }
        ui.vertical(|ui| {
            ui.heading(&artist.name);
            if !artist.subtitle.is_empty() {
                ui.add_space(4.0);
                ui.label(RichText::new(&artist.subtitle).weak());
            }
            // Play sits with the name, as on album and playlist pages, and
            // plays the top songs.
            if artist.top_songs.iter().any(|t| !t.id.is_empty()) {
                ui.add_space(8.0);
                let play = egui::Button::new(RichText::new("Play").color(palette.on_accent))
                    .fill(palette.accent);
                if super::clicked(&ui.add(play)) {
                    emit_play_tracks(&artist.top_songs, 0, &artist_ref, None, None, None, actions);
                }
            }
        });
    });

    if !artist.top_songs.is_empty() {
        ui.add_space(14.0);
        ui.label(RichText::new("Top songs").strong().size(16.0));
        ui.add_space(4.0);
        for (i, track) in artist.top_songs.iter().enumerate() {
            if draw_track_row(
                ui,
                track,
                playing_id == Some(track.id.as_str()),
                &|| PlayTrack::from_track_row(track, &artist_ref, None, None),
                artwork,
                palette,
                actions,
            ) && !track.id.is_empty()
            {
                emit_play_tracks(&artist.top_songs, i, &artist_ref, None, None, None, actions);
            }
        }
    }

    show_row_section(
        ui,
        "Albums",
        &artist.albums,
        DetailKind::Album,
        artwork,
        palette,
        actions,
    );
    show_row_section(
        ui,
        "Playlists",
        &artist.playlists,
        DetailKind::Playlist,
        artwork,
        palette,
        actions,
    );
    show_row_section(
        ui,
        "Similar artists",
        &artist.similar_artists,
        DetailKind::Artist,
        artwork,
        palette,
        actions,
    );

    if let Some(desc) = &artist.description {
        ui.add_space(16.0);
        ui.label(RichText::new("About").strong().size(16.0));
        ui.add_space(4.0);
        draw_description(ui, ("artist", &artist.id), desc, palette);
    }

    if artist.top_songs.is_empty()
        && artist.albums.is_empty()
        && artist.playlists.is_empty()
        && artist.similar_artists.is_empty()
        && artist.description.is_none()
    {
        ui.add_space(12.0);
        ui.label(RichText::new("Nothing listed for this artist yet.").weak());
    }
}

/// Lines of a description shown before "More".
const DESCRIPTION_LINES: usize = 2;

/// A description, two lines long until the user asks for more. `page`
/// names the page it belongs to, so expanding one page's text never expands
/// another's. The Wikipedia credit YouTube Music appends stays visible as one
/// short line naming the source and licence (the text is shown under it), and
/// in full once expanded.
fn draw_description(
    ui: &mut egui::Ui,
    page: impl std::hash::Hash + std::fmt::Debug,
    desc: &str,
    palette: &Palette,
) {
    let desc = desc.replace("\r\n", "\n");
    let (body, credit) = split_credit(&desc);
    let id = ui.make_persistent_id(("description", page));
    let expanded = ui.data(|data| data.get_temp::<bool>(id).unwrap_or(false));
    let mut cut = false;
    if !body.is_empty() {
        let format = egui::TextFormat {
            font_id: egui::TextStyle::Body.resolve(ui.style()),
            color: palette.secondary,
            ..Default::default()
        };
        let mut job = egui::text::LayoutJob::single_section(body.to_string(), format);
        job.wrap.max_width = ui.available_width();
        if !expanded {
            job.wrap.max_rows = DESCRIPTION_LINES;
            job.wrap.overflow_character = Some('…');
        }
        let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
        cut = galley.elided;
        ui.add(Label::new(galley).selectable(true));
    }
    let short = credit.and_then(short_credit);
    // More also opens the full credit, with its links, when only the short
    // one shows.
    if cut || expanded || credit.is_some() {
        // The toggle moves when the text above it grows or shrinks, so it is
        // scrolled back into view the frame after, keeping its focus visible.
        let scroll_id = id.with("scroll");
        let toggle = inline_link(
            ui,
            id.with("toggle"),
            if expanded { "Less" } else { "More" },
            palette,
        );
        if ui.data_mut(|data| data.remove_temp::<bool>(scroll_id).is_some()) {
            toggle.scroll_to_me(None);
        }
        if super::clicked(&toggle) {
            ui.data_mut(|data| {
                data.insert_temp(id, !expanded);
                data.insert_temp(scroll_id, true);
            });
        }
    }
    if let Some(credit) = credit {
        let text = match (&short, expanded) {
            (Some(short), false) => short.as_str(),
            _ => credit,
        };
        // Wrapped rather than cut, so the licence is never clipped away.
        ui.add(Label::new(RichText::new(text).small().weak()).wrap());
    }
}

/// Splits YouTube Music's Wikipedia credit off the end of a description:
/// a last paragraph like "From Wikipedia (link) under Creative Commons
/// Attribution CC-BY-SA 3.0 (link)". Ordinary prose that merely starts with
/// "From Wikipedia" stays in the body.
fn split_credit(desc: &str) -> (&str, Option<&str>) {
    let desc = desc.trim_end();
    let (body, last) = match desc.rfind("\n\n") {
        Some(at) => (&desc[..at], &desc[at..]),
        None => ("", desc),
    };
    let last = last.trim();
    let is_credit = last.starts_with("From Wikipedia")
        && last.contains(" under ")
        && last.contains("Creative Commons");
    if is_credit {
        (body.trim_end(), Some(last))
    } else {
        (desc, None)
    }
}

/// "From Wikipedia under CC-BY-SA 3.0": the source and licence without the
/// links, short enough for one line.
fn short_credit(credit: &str) -> Option<String> {
    let licence = credit.rsplit_once(" under ")?.1;
    let licence = licence.split(" (").next()?.trim();
    let licence = licence
        .strip_prefix("Creative Commons Attribution ")
        .unwrap_or(licence);
    (!licence.is_empty()).then(|| format!("From Wikipedia under {licence}"))
}

fn show_row_section(
    ui: &mut egui::Ui,
    heading: &str,
    items: &[Row],
    kind: DetailKind,
    artwork: &ArtworkCache,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    if items.is_empty() {
        return;
    }
    let art_style = row_art_style(kind);
    ui.add_space(14.0);
    ui.label(RichText::new(heading).strong().size(16.0));
    ui.add_space(4.0);
    for row in items {
        let response = draw_nav_row(ui, row, art_style, artwork, palette, actions);
        if super::clicked(&response) {
            actions.push(Action::Open(Page::detail(
                kind,
                row.id.clone(),
                row.title.clone(),
            )));
        }
    }
}

fn row_art_style(kind: DetailKind) -> ArtStyle {
    match kind {
        DetailKind::Artist => ArtStyle::RowCircle,
        DetailKind::Album | DetailKind::Playlist => ArtStyle::RowSquare,
    }
}

/// Draw a clickable list row (album, artist, or playlist) with hover highlight,
/// optional cover thumbnail, and keyboard focus outline.
fn draw_nav_row(
    ui: &mut egui::Ui,
    row: &Row,
    art_style: ArtStyle,
    artwork: &ArtworkCache,
    palette: &Palette,
    actions: &mut Vec<Action>,
) -> egui::Response {
    let height = if row.artwork.is_some() { 52.0 } else { 48.0 };
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::click(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &row.title)
    });
    if response.gained_focus() {
        response.scroll_to_me_animation(None, egui::style::ScrollAnimation::none());
    }
    if !ui.is_rect_visible(rect) {
        // Keep the parent's auto-ID counter in sync with the skipped `new_child`
        // below so scrolling never shifts widget IDs after this row.
        ui.skip_ahead_auto_ids(1);
        return response;
    }
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), palette.surface_hover);
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(6),
            Stroke::new(1.5, palette.text),
            egui::StrokeKind::Inside,
        );
    }
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let inside = egui::UiBuilder::new()
        .id(response.id.with("inner"))
        .max_rect(rect.shrink2(egui::vec2(8.0, 4.0)))
        .layout(Layout::right_to_left(Align::Center));
    let ui = &mut ui.new_child(inside);
    if let Some(length) = &row.length {
        ui.add(Label::new(RichText::new(length).weak()).selectable(false));
    }
    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
        if let Some(url) = &row.artwork {
            let (_, art_rect) = ui.allocate_space(egui::vec2(40.0, 40.0));
            artwork::paint(ui, art_rect, url, art_style, palette, artwork, actions);
            ui.add_space(2.0);
        }
        ui.with_layout(Layout::top_down(Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.add(
                Label::new(RichText::new(&row.title).strong())
                    .truncate()
                    .selectable(false),
            );
            if !row.subtitle.is_empty() {
                ui.add(
                    Label::new(RichText::new(&row.subtitle).weak())
                        .truncate()
                        .selectable(false),
                );
            }
        });
    });
    response
}

/// Draw clickable inline artist and album links for a song row's subtitle line,
/// falling back to plain `fallback_subtitle` when no structured credits exist.
/// `row_id` keys each clickable credit so off-screen placeholders registered by
/// [`register_offscreen_track_credits`] share the exact same widget IDs.
pub fn draw_track_credits(
    ui: &mut egui::Ui,
    row_id: egui::Id,
    artists: &[ArtistRef],
    album: Option<&AlbumRef>,
    fallback_subtitle: &str,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    if artists.is_empty() && album.is_none() {
        if !fallback_subtitle.is_empty() {
            // Not selectable, so a press on it selects or drags the row.
            ui.add(
                Label::new(RichText::new(fallback_subtitle).weak())
                    .truncate()
                    .selectable(false),
            );
        }
        return;
    }
    struct Credit<'a> {
        sep: &'static str,
        kind: DetailKind,
        id: Option<&'a str>,
        name: &'a str,
    }
    let mut credits = Vec::new();
    for artist in artists {
        if !artist.name.is_empty() {
            let sep = if credits.is_empty() { "" } else { ", " };
            credits.push(Credit {
                sep,
                kind: DetailKind::Artist,
                id: artist.id.as_deref(),
                name: &artist.name,
            });
        }
    }
    if let Some(album) = album
        && !album.name.is_empty()
    {
        let sep = if credits.is_empty() { "" } else { " · " };
        credits.push(Credit {
            sep,
            kind: DetailKind::Album,
            id: album.id.as_deref(),
            name: &album.name,
        });
    }
    if credits.is_empty() {
        return;
    }

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let font_id = egui::TextStyle::Body.resolve(ui.style());
        let measure = |ui: &egui::Ui, text: &str| {
            ui.fonts_mut(|f| {
                f.layout_no_wrap(text.to_string(), font_id.clone(), palette.secondary)
                    .size()
                    .x
            })
        };
        let ellipsis_w = measure(ui, "…");
        let min_trunc_w = measure(ui, "M…");
        let draw_credit =
            |ui: &mut egui::Ui, i: usize, c: &Credit<'_>, actions: &mut Vec<Action>| {
                if let Some(id) = c.id {
                    let widget_id = row_id.with(("credit", i));
                    if draw_inline_link(ui, widget_id, c.name, palette) {
                        actions.push(Action::Open(Page::detail(
                            c.kind,
                            id.to_string(),
                            c.name.to_string(),
                        )));
                    }
                } else {
                    ui.add(
                        Label::new(RichText::new(c.name).weak())
                            .truncate()
                            .selectable(false),
                    );
                }
            };
        // If keyboard focus was on a credit omitted by truncation (e.g. after
        // Shift+Tabbing into an off-screen narrow row), keep that credit's own
        // widget ID and activation target on the visible truncation marker,
        // with a focus outline and popup label identifying what Enter opens.
        let preserve_omitted_focus =
            |ui: &mut egui::Ui,
             omitted_from: usize,
             ellipsis_rect: egui::Rect,
             actions: &mut Vec<Action>| {
                for (j, c) in credits.iter().enumerate().skip(omitted_from) {
                    let Some(id) = c.id else {
                        continue;
                    };
                    let widget_id = row_id.with(("credit", j));
                    if ui.ctx().memory(|m| m.has_focus(widget_id)) {
                        let response = register_offscreen_link(
                            ui,
                            ellipsis_rect,
                            widget_id,
                            c.kind,
                            id,
                            c.name,
                            actions,
                        );
                        if response.has_focus() {
                            ui.painter().rect_stroke(
                                ellipsis_rect,
                                CornerRadius::same(2),
                                Stroke::new(1.5, palette.text),
                                egui::StrokeKind::Outside,
                            );
                            egui::Area::new(widget_id.with("focus_label"))
                                .order(egui::Order::Tooltip)
                                .fixed_pos(ellipsis_rect.left_bottom() + egui::vec2(0.0, 2.0))
                                .interactable(false)
                                .show(ui.ctx(), |ui| {
                                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                                        ui.add(Label::new(c.name).extend());
                                    });
                                });
                        }
                        break;
                    }
                }
            };

        for (i, credit) in credits.iter().enumerate() {
            if !credit.sep.is_empty() {
                ui.add(Label::new(RichText::new(credit.sep).weak()).selectable(false));
            }
            let Some(next) = credits.get(i + 1) else {
                draw_credit(ui, i, credit, actions);
                return;
            };
            let avail = ui.available_width();
            let credit_w = measure(ui, credit.name);
            let next_need = measure(ui, next.sep) + measure(ui, next.name).min(min_trunc_w);
            if credit_w + next_need <= avail {
                draw_credit(ui, i, credit, actions);
            } else if credit_w + ellipsis_w <= avail {
                draw_credit(ui, i, credit, actions);
                let ellipsis = ui.add(Label::new(RichText::new("…").weak()).selectable(false));
                preserve_omitted_focus(ui, i + 1, ellipsis.rect, actions);
                return;
            } else if credit_w <= min_trunc_w {
                let ellipsis = ui.add(Label::new(RichText::new("…").weak()).selectable(false));
                preserve_omitted_focus(ui, i, ellipsis.rect, actions);
                return;
            } else {
                // Force this credit to truncate with "…" so the omitted
                // following credit always leaves a visible truncation marker.
                let cap = avail.min(credit_w - ellipsis_w).max(ellipsis_w);
                let rect = ui
                    .allocate_ui(egui::vec2(cap, ui.available_height()), |ui| {
                        draw_credit(ui, i, credit, actions);
                    })
                    .response
                    .rect;
                preserve_omitted_focus(ui, i + 1, rect, actions);
                return;
            }
        }
    });
}

/// Registers clickable artist and album credits for an off-screen row using the
/// same widget IDs as [`draw_track_credits`], without shaping text or laying
/// out child widgets. Keeps Tab focus, focus retention across scrolling, and
/// the accessibility tree intact while skipping off-screen layout work.
pub fn register_offscreen_track_credits(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    row_id: egui::Id,
    artists: &[ArtistRef],
    album: Option<&AlbumRef>,
    actions: &mut Vec<Action>,
) {
    let mut i = 0usize;
    for artist in artists {
        if artist.name.is_empty() {
            continue;
        }
        if let Some(id) = artist.id.as_deref() {
            register_offscreen_link(
                ui,
                rect,
                row_id.with(("credit", i)),
                DetailKind::Artist,
                id,
                &artist.name,
                actions,
            );
        }
        i += 1;
    }
    if let Some(album) = album
        && !album.name.is_empty()
        && let Some(id) = album.id.as_deref()
    {
        register_offscreen_link(
            ui,
            rect,
            row_id.with(("credit", i)),
            DetailKind::Album,
            id,
            &album.name,
            actions,
        );
    }
}

fn register_offscreen_link(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    widget_id: egui::Id,
    kind: DetailKind,
    target_id: &str,
    name: &str,
    actions: &mut Vec<Action>,
) -> egui::Response {
    let response = ui.interact(rect, widget_id, egui::Sense::click());
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Link, ui.is_enabled(), name));
    if response.gained_focus() {
        response.scroll_to_me_animation(None, egui::style::ScrollAnimation::none());
    }
    if super::clicked(&response) {
        actions.push(Action::Open(Page::detail(
            kind,
            target_id.to_string(),
            name.to_string(),
        )));
    }
    response
}

fn draw_inline_link(ui: &mut egui::Ui, id: egui::Id, text: &str, palette: &Palette) -> bool {
    super::clicked(&inline_link(ui, id, text, palette))
}

/// A text link: underlined on hover, outlined when focused. Painted directly
/// from a truncated galley so the accessibility tree has a single `Link` node
/// rather than both a `Label` and a `Link`.
fn inline_link(ui: &mut egui::Ui, id: egui::Id, text: &str, palette: &Palette) -> egui::Response {
    let mut job = (*egui::WidgetText::from(RichText::new(text).color(palette.secondary))
        .into_layout_job(ui.style(), egui::FontSelection::Default, egui::Align::LEFT))
    .clone();
    job.wrap.max_width = ui.available_width().max(0.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    let elided = galley.elided;
    let (_, rect) = ui.allocate_space(galley.size());
    let response = ui.interact(rect, id, egui::Sense::click());
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Link, ui.is_enabled(), text));
    if response.gained_focus() {
        response.scroll_to_me_animation(None, egui::style::ScrollAnimation::none());
    }
    if ui.is_rect_visible(rect) {
        ui.painter().galley(rect.min, galley, palette.secondary);
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        let y = response.rect.bottom() - 1.0;
        ui.painter().line_segment(
            [
                egui::pos2(response.rect.left(), y),
                egui::pos2(response.rect.right(), y),
            ],
            Stroke::new(1.0, palette.secondary),
        );
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            response.rect,
            CornerRadius::same(2),
            Stroke::new(1.5, palette.text),
            egui::StrokeKind::Outside,
        );
    }
    if elided {
        response.on_hover_text(text)
    } else {
        response
    }
}

/// Where a song with a menu is, for the items that work on the queue.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SongPlace {
    /// On a page, or already played.
    Listed,
    /// The playing song: it has no `Play now`, and its radio keeps it playing.
    Playing,
    /// Up next in the queue as this uid: `Play next` moves it.
    UpNext(u64),
}

/// Attach a right-click context menu (`Play now`, `Play next`, `Add to queue`,
/// `Start radio`, `Save to playlist…` when signed in, `Go to artist` and
/// `Go to album` when their pages are known, and `Copy link`)
/// to a playable song row. Returns `true` if `Play now` was selected.
pub fn track_context_menu(
    response: &egui::Response,
    make_track: &dyn Fn() -> PlayTrack,
    place: SongPlace,
    actions: &mut Vec<Action>,
) -> bool {
    let mut play_now = false;
    context_menu(response, |ui, opened| {
        let play = (place != SongPlace::Playing).then(|| ui.button("Play now"));
        let next = ui.button("Play next");
        if opened.just_from_keys {
            play.as_ref().unwrap_or(&next).request_focus();
        }
        if play.is_some_and(|play| super::clicked(&play)) {
            play_now = true;
            ui.close();
        }
        if super::clicked(&next) {
            actions.push(match place {
                SongPlace::UpNext(uid) => Action::PlayQueuedNext(uid),
                _ => Action::PlayNext(make_track()),
            });
            ui.close();
        }
        if super::clicked(&ui.button("Add to queue")) {
            actions.push(Action::AddToQueue(make_track()));
            ui.close();
        }
        ui.separator();
        if super::clicked(&ui.button("Start radio")) {
            actions.push(match place {
                SongPlace::Playing => Action::RadioFromCurrent,
                _ => Action::StartRadio(make_track()),
            });
            ui.close();
        }
        if super::can_save_to_playlists(ui.ctx()) && super::clicked(&ui.button("Save to playlist…"))
        {
            actions.push(Action::OpenSaveToPlaylist {
                track: make_track(),
                return_focus: opened.from_keys.then_some(response.id),
            });
            ui.close();
        }
        let track = make_track();
        // A song by several artists opens the first one with a page.
        let artist = track
            .artists
            .iter()
            .find_map(|a| Some((a.id.as_ref()?, &a.name)));
        let album = track
            .album
            .as_ref()
            .and_then(|a| Some((a.id.as_ref()?, &a.name)));
        for (label, kind, page) in [
            ("Go to artist", DetailKind::Artist, artist),
            ("Go to album", DetailKind::Album, album),
        ] {
            if let Some((id, name)) = page
                && super::clicked(&ui.button(label))
            {
                actions.push(Action::Open(Page::detail(kind, id.clone(), name.clone())));
                ui.close();
            }
        }
        if super::clicked(&ui.button("Copy link")) {
            ui.ctx().copy_text(crate::player::song_url(&track.id));
            ui.close();
        }
    });
    play_now
}

/// A row of a list of albums, artists or playlists, which opens `page`. An
/// album or playlist has a menu.
pub fn draw_collection_row(
    ui: &mut egui::Ui,
    row: &Row,
    kind: DetailKind,
    page: impl Fn() -> Page,
    artwork: &ArtworkCache,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    // Told apart by what they list, not only by place: a menu left open while
    // the list changes must not act on what took the row's place.
    let row_ui =
        |ui: &mut egui::Ui| draw_nav_row(ui, row, row_art_style(kind), artwork, palette, actions);
    let response = ui.push_id(&row.id, row_ui).inner;
    if kind != DetailKind::Artist {
        collection_context_menu(&response, row, &page, actions);
    }
    if super::clicked(&response) {
        actions.push(Action::Open(page()));
    }
}

/// The menu of an album or playlist: `Play now`, `Play next`,
/// `Add to queue`, `Go to artist` when its page is known, and `Copy link`.
/// `page` is what its card or row opens.
pub fn collection_context_menu(
    response: &egui::Response,
    row: &Row,
    page: impl Fn() -> Page,
    actions: &mut Vec<Action>,
) {
    context_menu(response, |ui, opened| {
        for (label, place) in [
            ("Play now", QueuePlace::Now),
            ("Play next", QueuePlace::Next),
            ("Add to queue", QueuePlace::Last),
        ] {
            let item = ui.button(label);
            if opened.just_from_keys && place == QueuePlace::Now {
                item.request_focus();
            }
            if super::clicked(&item) {
                actions.push(Action::QueueCollection {
                    page: page(),
                    place,
                });
                ui.close();
            }
        }
        let artist = row
            .artists
            .iter()
            .find_map(|a| Some((a.id.as_ref()?, &a.name)));
        let link = crate::player::collection_url(&row.id);
        if artist.is_some() || link.is_some() {
            ui.separator();
        }
        if let Some((id, name)) = artist
            && super::clicked(&ui.button("Go to artist"))
        {
            let page = Page::detail(DetailKind::Artist, id.clone(), name.clone());
            actions.push(Action::Open(page));
            ui.close();
        }
        if let Some(link) = link
            && super::clicked(&ui.button("Copy link"))
        {
            ui.ctx().copy_text(link);
            ui.close();
        }
    });
}

/// The songs of a loaded album or playlist, as its page's Play button
/// queues them.
pub fn collection_songs(detail: &Detail) -> Vec<PlayTrack> {
    let (tracks, artists, album, artwork) = match detail {
        Detail::Album(album) => {
            let album_ref = AlbumRef {
                id: (!album.id.is_empty()).then(|| album.id.clone()),
                name: album.title.clone(),
            };
            let artists = album.artists.as_slice();
            (&album.tracks, artists, Some(album_ref), &album.artwork)
        }
        Detail::Playlist(list) => (&list.tracks, [].as_slice(), None, &list.artwork),
        Detail::Artist(_) => return Vec::new(),
    };
    tracks
        .iter()
        .filter(|track| !track.id.is_empty())
        .map(|track| PlayTrack::from_track_row(track, artists, album.as_ref(), artwork.as_deref()))
        .collect()
}

/// How a [`context_menu`] was opened, for its items.
pub struct MenuOpened {
    /// From the keyboard or a screen reader, not by a right-click.
    pub from_keys: bool,
    /// That happened just now: the first item takes focus.
    pub just_from_keys: bool,
}

/// Opens a menu with `items` on a right-click, Shift+F10 with focus on
/// `response`, or a screen reader's "show menu".
pub fn context_menu(response: &egui::Response, items: impl FnOnce(&mut egui::Ui, MenuOpened)) {
    // Screen readers open it with their "show menu" command, and keyboards
    // with Shift+F10 on a row that has focus. Opened that way it hangs under
    // the row, not at the pointer, and focus starts on its first item.
    let ctx = &response.ctx;
    let menu_id = egui::Popup::default_response_id(response);
    let from_keys = menu_id.with("from-keys");
    let focus_first = menu_id.with("focus-first");
    ctx.accesskit_node_builder(response.id, |node| {
        node.add_action(egui::accesskit::Action::ShowContextMenu);
    });
    // Nothing behind an open dialog opens its menu.
    let behind_modal = ctx.memory(|m| m.top_modal_layer()).is_some();
    let asked = !behind_modal
        && ((response.has_focus()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::F10)))
            || ctx.input(|i| {
                i.has_accesskit_action_request(
                    response.id,
                    egui::accesskit::Action::ShowContextMenu,
                )
            }));
    if asked {
        egui::Popup::open_id(ctx, menu_id);
        ctx.data_mut(|data| {
            data.insert_temp(from_keys, true);
            data.insert_temp(focus_first, true);
        });
    }
    let mut popup = egui::Popup::context_menu(response);
    if response.secondary_clicked() || !egui::Popup::is_id_open(ctx, menu_id) {
        ctx.data_mut(|data| data.remove_temp::<bool>(from_keys));
    } else if ctx.data(|data| data.get_temp::<bool>(from_keys).is_some()) {
        popup = popup
            .open_memory(None)
            .at_position(response.rect.left_bottom());
    }
    popup.show(|ui| {
        let opened = MenuOpened {
            from_keys: ctx.data(|data| data.get_temp::<bool>(from_keys).is_some()),
            just_from_keys: ui.data_mut(|data| data.remove_temp::<bool>(focus_first).is_some()),
        };
        items(ui, opened);
    });
}

/// Paints a translucent dark scrim and centered Play triangle over a song
/// row's thumbnail while the row is hovered, and returns `true` when the
/// thumbnail is primary-clicked. Inspects the parent row's `response` directly
/// rather than registering a child widget so secondary right-clicks over the
/// thumbnail still open the track context menu.
pub fn thumb_play_overlay(
    ui: &mut egui::Ui,
    art_rect: egui::Rect,
    row_response: &egui::Response,
    row_hovered: bool,
) -> bool {
    let over_thumb = ui.rect_contains_pointer(art_rect.intersect(ui.clip_rect()));
    if over_thumb {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    if row_hovered || over_thumb {
        ui.painter().rect_filled(
            art_rect,
            CornerRadius::same(4),
            egui::Color32::from_black_alpha(150),
        );
        let glyph_size = 18.0;
        let nudge = egui::vec2(glyph_size * 0.055, 0.0);
        super::icons::Icon::Play
            .image(ui.ctx(), glyph_size, egui::Color32::WHITE)
            .paint_at(
                ui,
                egui::Rect::from_center_size(
                    art_rect.center() + nudge,
                    egui::Vec2::splat(glyph_size),
                ),
            );
    }
    row_response.clicked_by(egui::PointerButton::Primary)
        && row_response
            .interact_pointer_pos()
            .is_some_and(|pos| art_rect.contains(pos))
}

fn draw_track_row(
    ui: &mut egui::Ui,
    track: &TrackRow,
    is_playing: bool,
    make_track: &dyn Fn() -> PlayTrack,
    artwork: &ArtworkCache,
    palette: &Palette,
    actions: &mut Vec<Action>,
) -> bool {
    let has_subtitle =
        !track.artists.is_empty() || track.album.is_some() || !track.subtitle.is_empty();
    let height = if track.artwork.is_some() {
        52.0
    } else if !has_subtitle {
        36.0
    } else {
        48.0
    };
    // Named, so screen readers can say the song and open its menu. Rows are
    // not Tab stops: Tab moves past a long list to its controls.
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), height), egui::Sense::CLICK);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &track.title)
    });
    if !ui.is_rect_visible(rect) {
        ui.skip_ahead_auto_ids(1);
        register_offscreen_track_credits(
            ui,
            rect,
            response.id,
            &track.artists,
            track.album.as_ref(),
            actions,
        );
        let play_now = !track.id.is_empty()
            && track_context_menu(&response, make_track, SongPlace::Listed, actions);
        return response.double_clicked() || play_now;
    }
    let visible_rect = rect.intersect(ui.clip_rect());
    let row_hovered = response.hovered() || ui.rect_contains_pointer(visible_rect);
    if row_hovered {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), palette.surface_hover);
    }
    let inside = egui::UiBuilder::new()
        .id(response.id.with("inner"))
        .max_rect(rect.shrink2(egui::vec2(8.0, 4.0)))
        .layout(Layout::right_to_left(Align::Center));
    let ui = &mut ui.new_child(inside);
    if let Some(length) = &track.length {
        ui.add(Label::new(RichText::new(length).weak()).selectable(false));
    }
    let mut thumb_clicked = false;
    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
        if let Some(url) = &track.artwork {
            let (_, art_rect) = ui.allocate_space(egui::vec2(40.0, 40.0));
            artwork::paint(
                ui,
                art_rect,
                url,
                ArtStyle::RowSquare,
                palette,
                artwork,
                actions,
            );
            if !track.id.is_empty() && thumb_play_overlay(ui, art_rect, &response, row_hovered) {
                thumb_clicked = true;
            }
            ui.add_space(2.0);
        }
        let title = if is_playing {
            RichText::new(&track.title).strong().color(palette.accent)
        } else {
            RichText::new(&track.title).strong()
        };
        let number = track.number.map(|num| {
            let text = if is_playing {
                RichText::new(num.to_string()).color(palette.accent)
            } else {
                RichText::new(num.to_string()).weak()
            };
            Label::new(text).selectable(false).extend()
        });
        if !has_subtitle {
            // One line: the number and the title both sit in the middle.
            if let Some(number) = number {
                ui.add_sized(egui::vec2(26.0, 18.0), number);
            }
            ui.add(Label::new(title).truncate().selectable(false));
            return;
        }
        // Two lines start at the top, so the number does too, level with
        // the title rather than halfway between the title and the credits.
        if let Some(number) = number {
            ui.allocate_ui_with_layout(
                egui::vec2(26.0, ui.available_height()),
                Layout::top_down(Align::Center),
                |ui| ui.add(number),
            );
        }
        ui.with_layout(Layout::top_down(Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.add(Label::new(title).truncate().selectable(false));
            draw_track_credits(
                ui,
                response.id,
                &track.artists,
                track.album.as_ref(),
                &track.subtitle,
                palette,
                actions,
            );
        });
    });
    let play_now = !track.id.is_empty()
        && track_context_menu(&response, make_track, SongPlace::Listed, actions);
    response.double_clicked() || thumb_clicked || play_now
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clearing_history_counts_one_song_as_one() {
        let question = |songs: usize| {
            let tracks: Vec<PlayTrack> = (0..songs)
                .map(|n| PlayTrack {
                    id: format!("v{n}"),
                    title: format!("Song {n}"),
                    subtitle: String::new(),
                    artists: vec![],
                    album: None,
                    duration_secs: None,
                    artwork: None,
                })
                .collect();
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            let draw = |events| {
                let input = egui::RawInput {
                    events,
                    ..Default::default()
                };
                let mut output = ctx.run_ui(input, |ui| {
                    let artwork = ArtworkCache::default();
                    let palette = crate::theme::ThemeMode::Dark.palette();
                    show_history(ui, &tracks, None, &artwork, &palette, &mut Vec::new());
                });
                output.textures_delta.clear();
                let tree = output.platform_output.accesskit_update;
                tree.expect("accesskit is on").nodes
            };
            let nodes = draw(vec![]);
            let (clear, _) = nodes
                .iter()
                .find(|(_, node)| node.label() == Some("Clear history"))
                .expect("the button is shown");
            let click = egui::accesskit::ActionRequest {
                action: egui::accesskit::Action::Click,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node: *clear,
                data: None,
            };
            draw(vec![egui::Event::AccessKitActionRequest(click)]);
            draw(vec![])
                .iter()
                .filter_map(|(_, node)| node.value().or(node.label()))
                .find(|text| text.ends_with("from History?"))
                .expect("it asks first")
                .to_string()
        };
        assert_eq!(question(1), "Clear 1 song from History?");
        assert_eq!(question(2), "Clear 2 songs from History?");
    }

    #[test]
    fn the_wikipedia_credit_is_split_from_the_description() {
        let desc = "Ado's Best Adobum is the first greatest hits album.\r\n\r\nFrom Wikipedia (https://en.wikipedia.org/wiki/Ado's_B...) under Creative Commons Attribution CC-BY-SA 3.0 (https://creativecommons.org/licenses/...)".replace("\r\n", "\n");
        let (body, credit) = split_credit(&desc);
        assert_eq!(body, "Ado's Best Adobum is the first greatest hits album.");
        let credit = credit.expect("credit found");
        assert!(credit.starts_with("From Wikipedia (https://en.wikipedia.org"));
        assert_eq!(
            short_credit(credit).as_deref(),
            Some("From Wikipedia under CC-BY-SA 3.0")
        );

        assert_eq!(
            split_credit("Just a playlist.\n"),
            ("Just a playlist.", None)
        );
        // A credit on its own is still a credit.
        let only = "From Wikipedia (https://x...) under Creative Commons Attribution CC-BY-SA 3.0 (https://y...)";
        assert_eq!(split_credit(only), ("", Some(only)));
        // Blank lines after the credit do not hide it in the body.
        let trailing = format!("Songs.\n\n{only}\n\n");
        assert_eq!(split_credit(&trailing), ("Songs.", Some(only)));
        // Prose that only starts like a credit stays in the body.
        let prose = "Songs.\n\nFrom Wikipedia to TikTok, her music spread.";
        assert_eq!(split_credit(prose), (prose, None));
    }

    #[test]
    fn a_long_description_shows_two_lines_until_more_is_pressed() {
        let ctx = egui::Context::default();
        let desc = "word ".repeat(400);
        let mut heights = Vec::new();
        for expand in [false, true] {
            let id = egui::Id::new("description-test");
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 3000.0),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                ui.push_id(id, |ui| {
                    let top = ui.cursor().top();
                    if expand {
                        let key = ui.make_persistent_id(("description", "page"));
                        ui.data_mut(|data| data.insert_temp(key, true));
                    }
                    draw_description(ui, "page", &desc, &Palette::dark());
                    heights.push(ui.cursor().top() - top);
                });
            });
            output.textures_delta.clear();
        }
        let row = ctx.global_style().text_styles[&egui::TextStyle::Body].size;
        // Two lines and the More link, against the whole text.
        assert!(heights[0] < row * 5.0, "{heights:?}");
        assert!(heights[1] > heights[0] * 3.0, "{heights:?}");
    }

    #[test]
    fn offscreen_playlist_rows_skip_label_layout_but_keep_credit_links() {
        let make_tracks = |count: usize| -> Vec<TrackRow> {
            (0..count)
                .map(|i| TrackRow {
                    id: format!("id-{i}"),
                    number: Some(i as u16 + 1),
                    title: format!("Track {i}"),
                    subtitle: format!("Artist {i}"),
                    length: Some("3:30".into()),
                    duration_secs: Some(210),
                    artwork: Some(format!("https://cdn.example/{i}.jpg")),
                    artists: vec![ArtistRef {
                        id: Some(format!("UC{i}")),
                        name: format!("Artist {i}"),
                    }],
                    album: None,
                })
                .collect()
        };
        let render_tree = |count: usize| -> (usize, usize, bool) {
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            let tracks = make_tracks(count);
            let artwork = ArtworkCache::default();
            let palette = Palette::dark();
            let mut actions = Vec::new();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, 300.0),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        for track in &tracks {
                            draw_track_row(
                                ui,
                                track,
                                false,
                                &|| PlayTrack::from_track_row(track, &[], None, None),
                                &artwork,
                                &palette,
                                &mut actions,
                            );
                        }
                    });
            });
            output.textures_delta.clear();
            let tree = output
                .platform_output
                .accesskit_update
                .expect("accesskit enabled");
            let labels = tree
                .nodes
                .iter()
                .filter(|(_, n)| n.role() == egui::accesskit::Role::Label)
                .count();
            let links = tree
                .nodes
                .iter()
                .filter(|(_, n)| n.role() == egui::accesskit::Role::Link)
                .count();
            let last_name = format!("Artist {}", count - 1);
            let has_last_link = tree.nodes.iter().any(|(_, n)| {
                n.role() == egui::accesskit::Role::Link && n.label() == Some(&last_name)
            });
            (labels, links, has_last_link)
        };
        let (labels_10, links_10, _) = render_tree(10);
        let (labels_100, links_100, has_last_link) = render_tree(100);
        assert_eq!(links_10, 10);
        assert_eq!(links_100, 100);
        assert!(has_last_link, "off-screen artist link must stay reachable");
        // Only the rows inside the 300 px viewport should lay out labels;
        // without culling, 100 rows would create ~10× as many Label nodes.
        assert_eq!(
            labels_100, labels_10,
            "off-screen rows must skip Label layout (10 rows={labels_10}, 100 rows={labels_100})"
        );
    }

    #[test]
    fn visible_credit_link_emits_no_duplicate_label_and_keeps_focus_on_truncation() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let palette = Palette::dark();
        let row_id = egui::Id::new("narrow_row");
        let artists = vec![ArtistRef {
            id: Some("UC1".into()),
            name: "Very Long Artist Name".into(),
        }];
        let album = Some(AlbumRef {
            id: Some("MPRE1".into()),
            name: "Omitted Album Title".into(),
        });

        // Simulate focus landing on the album link while the row was off-screen.
        let album_link_id = row_id.with(("credit", 1));
        ctx.memory_mut(|m| m.request_focus(album_link_id));

        let mut actions = Vec::new();
        let mut draw = || {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(140.0, 120.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.set_max_width(120.0);
                    draw_track_credits(
                        ui,
                        row_id,
                        &artists,
                        album.as_ref(),
                        "",
                        &palette,
                        &mut actions,
                    );
                });
            });
            out.textures_delta.clear();
            out
        };

        // Frame 1 activates the requested focus (as Shift+Tab does off-screen);
        // Frame 2 keeps focus on the album's own widget ID with a visible label
        // rather than silently switching targets to the preceding artist link.
        let first = draw();
        let first_tree = first
            .platform_output
            .accesskit_update
            .expect("accesskit enabled");
        let artist_labels = first_tree
            .nodes
            .iter()
            .filter(|(_, n)| {
                n.role() == egui::accesskit::Role::Label
                    && n.value().is_some_and(|v| v.contains("Very Long Artist"))
            })
            .count();
        assert_eq!(
            artist_labels, 0,
            "inline_link must not emit a duplicate Label node"
        );
        let second = draw();
        assert!(
            ctx.memory(|m| m.has_focus(album_link_id)),
            "focus must stay on the album link instead of moving to the artist link"
        );
        let second_tree = second
            .platform_output
            .accesskit_update
            .expect("accesskit enabled");
        assert!(
            second_tree.nodes.iter().any(|(_, n)| {
                n.value() == Some("Omitted Album Title") && n.role() == egui::accesskit::Role::Label
            }),
            "focused omitted album link must show a visible label identifying the album"
        );
    }

    #[test]
    fn focused_playlist_find_field_paints_a_readable_focus_border_in_both_themes() {
        for palette in [Palette::dark(), Palette::light()] {
            let ctx = egui::Context::default();
            crate::theme::apply(&ctx, &palette);
            let playlist_id = "PL_FOCUS";
            let key = find_id(playlist_id);
            ctx.memory_mut(|m| m.request_focus(key));
            let frame = || egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(640.0, 480.0),
                )),
                ..Default::default()
            };
            let mut first = ctx.run_ui(frame(), |ui| {
                find_field(ui, playlist_id, &palette);
            });
            first.textures_delta.clear();
            let mut second = ctx.run_ui(frame(), |ui| {
                find_field(ui, playlist_id, &palette);
            });
            second.textures_delta.clear();

            assert!(
                ctx.memory(|m| m.has_focus(key)),
                "playlist find field should be focused"
            );
            let has_focus_border = second.shapes.iter().any(|clipped| {
                matches!(
                    &clipped.shape,
                    egui::Shape::Rect(rect)
                        if rect.stroke.color == palette.text && rect.stroke.width >= 1.5
                )
            });
            assert!(
                has_focus_border,
                "focused playlist find field must paint a readable focus outline (dark={})",
                palette.dark
            );
        }
    }
}
