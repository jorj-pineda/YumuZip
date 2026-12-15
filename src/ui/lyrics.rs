//! The words of the playing song, in a panel on the right.
//
// The side panel follows Spotifast (MIT), src/ui/lyrics.rs. Timed lyrics
// light up the line being sung; songs without timings show plain text.

use std::time::Duration;

use eframe::egui::{self, Align, Layout, RichText};

use super::Action;
use super::icons::{Icon, icon_button};
use crate::backend::{LyricLine, Lyrics, PlayTrack};
use crate::theme::Palette;

/// What the panel holds for the song it was opened on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LyricsLoad {
    #[default]
    Idle,
    Loading,
    /// `None` when YouTube Music has no lyrics for the song.
    Loaded(Option<Lyrics>),
    Failed(String),
}

#[derive(Default)]
pub struct LyricsView {
    pub open: bool,
    /// Numbers each fetch, so a late answer for an earlier song is dropped.
    pub request: u64,
    /// The song `state` belongs to.
    pub video_id: Option<String>,
    pub state: LyricsLoad,
}

impl LyricsView {
    /// The song the panel should show the words of, if it needs fetching:
    /// only while open, and only when the song changed. Marks it loading.
    pub fn wanted(&mut self, playing: Option<&str>) -> Option<(String, u64)> {
        if !self.open || self.video_id.as_deref() == playing {
            return None;
        }
        self.video_id = playing.map(str::to_string);
        self.request += 1;
        match playing {
            Some(id) => {
                self.state = LyricsLoad::Loading;
                Some((id.to_string(), self.request))
            }
            None => {
                self.state = LyricsLoad::Idle;
                None
            }
        }
    }

    /// Fetches again on the next frame.
    pub fn retry(&mut self) {
        self.video_id = None;
    }
}

pub const PANEL_WIDTH: f32 = 320.0;
/// The page between the sidebar and the panel keeps at least this much, so
/// its rows of buttons (sign-in, Search's tabs) stay whole.
pub const PAGE_MIN_WIDTH: f32 = 400.0;
pub const PANEL_MIN_WIDTH: f32 = 160.0;

pub fn panel(
    ui: &mut egui::Ui,
    view: &LyricsView,
    playing: Option<&PlayTrack>,
    position: Duration,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    let frame = egui::Frame::side_top_panel(ui.style())
        .fill(palette.window)
        .inner_margin(egui::Margin::symmetric(16, 12));
    let widest = (ui.available_width() - PAGE_MIN_WIDTH).clamp(PANEL_MIN_WIDTH, 520.0);
    egui::Panel::right("lyrics")
        .resizable(true)
        .default_size(PANEL_WIDTH.min(widest))
        .min_size(PANEL_MIN_WIDTH)
        .max_size(widest)
        .frame(frame)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Lyrics").heading().strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let close = icon_button(
                        ui,
                        Icon::Close,
                        16.0,
                        palette.secondary,
                        palette.text,
                        "Close lyrics",
                    )
                    .on_hover_text("Close lyrics (L)");
                    if super::clicked(&close) {
                        actions.push(Action::ToggleLyrics);
                    }
                });
            });
            ui.add_space(8.0);
            contents(ui, view, playing, position, palette, actions);
        });
}

fn contents(
    ui: &mut egui::Ui,
    view: &LyricsView,
    playing: Option<&PlayTrack>,
    position: Duration,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    let Some(track) = playing else {
        ui.label(RichText::new("Play a song to see its lyrics here.").weak());
        return;
    };
    // Whatever is held belongs to another song until the new fetch starts.
    let state = if view.video_id.as_deref() == Some(track.id.as_str()) {
        &view.state
    } else {
        &LyricsLoad::Loading
    };
    ui.add(egui::Label::new(RichText::new(&track.title).strong()).truncate());
    ui.add(egui::Label::new(RichText::new(&track.subtitle).color(palette.secondary)).truncate());
    ui.add_space(12.0);
    match state {
        LyricsLoad::Idle | LyricsLoad::Loading => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Loading lyrics…").weak());
            });
        }
        LyricsLoad::Loaded(None) => {
            ui.label(RichText::new("No lyrics for this song.").weak());
        }
        LyricsLoad::Failed(why) => {
            ui.colored_label(ui.visuals().error_fg_color, why);
            ui.add_space(4.0);
            if super::clicked(&ui.button("Retry")) {
                actions.push(Action::RetryLyrics);
            }
        }
        LyricsLoad::Loaded(Some(lyrics)) => {
            egui::ScrollArea::vertical()
                .id_salt(("lyrics", view.video_id.as_deref()))
                .auto_shrink(false)
                .show(ui, |ui| {
                    if lyrics.lines.is_empty() {
                        let body = RichText::new(&lyrics.body)
                            .size(16.0)
                            .line_height(Some(24.0))
                            .color(palette.text);
                        ui.add(egui::Label::new(body).selectable(true).wrap());
                    } else {
                        timed_lines(ui, &lyrics.lines, position, palette);
                    }
                    if !lyrics.source.is_empty() {
                        ui.add_space(16.0);
                        ui.label(RichText::new(&lyrics.source).small().weak());
                    }
                    ui.add_space(8.0);
                });
        }
    }
}

/// The line being sung at `position`: the last one started, lit until the
/// next starts. Instrumental breaks come as their own lines ("♪"), so only
/// the outro after the last line goes dark.
fn current_line(lines: &[LyricLine], position: Duration) -> Option<usize> {
    let current = lines
        .partition_point(|line| line.start <= position)
        .checked_sub(1)?;
    (current + 1 < lines.len() || position < lines[current].end).then_some(current)
}

/// Every line, the one being sung bright and the rest dimmed. When the sung
/// line changes, the panel scrolls it to the middle.
fn timed_lines(ui: &mut egui::Ui, lines: &[LyricLine], position: Duration, palette: &Palette) {
    let current = current_line(lines, position);
    let shown_id = ui.id().with("lyrics_scrolled_to");
    let scrolled_to = ui.data(|d| d.get_temp::<Option<usize>>(shown_id)).flatten();
    for (i, line) in lines.iter().enumerate() {
        let sung = Some(i) == current;
        let text = RichText::new(&line.text)
            .size(16.0)
            .line_height(Some(24.0))
            .color(if sung {
                palette.text
            } else {
                palette.secondary
            });
        let text = if sung { text.strong() } else { text };
        let label = ui.add(egui::Label::new(text).wrap());
        if sung && scrolled_to != current {
            label.scroll_to_me(Some(Align::Center));
        }
        ui.add_space(6.0);
    }
    ui.data_mut(|d| d.insert_temp(shown_id, current));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sung_line_is_the_last_one_started() {
        let line = |s: u64, e: u64| LyricLine {
            start: Duration::from_secs(s),
            end: Duration::from_secs(e),
            text: format!("at {s}"),
        };
        let lines = [line(5, 8), line(10, 18), line(20, 25)];
        let at = |s: f32| current_line(&lines, Duration::from_secs_f32(s));
        assert_eq!(at(0.0), None, "before the first line");
        assert_eq!(at(5.0), Some(0));
        assert_eq!(at(9.9), Some(0), "lit until the next line starts");
        assert_eq!(at(10.0), Some(1));
        assert_eq!(at(24.9), Some(2));
        assert_eq!(at(25.0), None, "the outro after the last line is dark");
        assert_eq!(current_line(&[], Duration::ZERO), None);
    }

    #[test]
    fn fetches_only_while_open_and_once_per_song() {
        let mut view = LyricsView::default();
        assert_eq!(view.wanted(Some("a")), None, "closed");
        view.open = true;
        assert_eq!(view.wanted(Some("a")), Some(("a".to_string(), 1)));
        assert_eq!(view.state, LyricsLoad::Loading);
        assert_eq!(view.wanted(Some("a")), None, "already fetching");
        assert_eq!(view.wanted(Some("b")), Some(("b".to_string(), 2)));
        assert_eq!(view.wanted(None), None);
        assert_eq!(view.state, LyricsLoad::Idle);
        view.video_id = Some("b".into());
        view.retry();
        assert_eq!(view.wanted(Some("b")), Some(("b".to_string(), 4)));
    }
}
