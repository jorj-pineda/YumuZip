//! The playback Queue panel on the right: Now playing, Up next (jump, remove,
//! clear), and Previously played.
//
// Layout follows Spotifast (MIT), src/ui/queue.rs, whose queue is a panel at
// the window's right edge.

use std::time::{Duration, Instant};

use eframe::egui::{self, Align, CornerRadius, Label, Layout, RichText};

use super::Action;
use super::artwork::{self, ArtStyle, ArtworkCache};
use super::detail::{
    SongPlace, draw_track_credits, register_offscreen_track_credits, track_context_menu,
};
use super::icons::{Icon, icon_button};
use super::player_bar::{PlayStatus, PlaybackState, Radio, SleepTimer};
use crate::backend::{self, PlayTrack};
use crate::theme::Palette;

/// The panel's width when it opens, and its narrowest. It pops in without
/// sliding, so opening it costs no animation frames.
pub const PANEL_WIDTH: f32 = 360.0;
pub const PANEL_MIN_WIDTH: f32 = 260.0;

/// The queue at the window's right edge, beside whatever page is open.
pub fn panel(
    ui: &mut egui::Ui,
    playback: &PlaybackState,
    autoplay: bool,
    radio_mode: crate::settings::RadioMode,
    artwork: &ArtworkCache,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    let frame = egui::Frame::side_top_panel(ui.style())
        .fill(palette.window)
        .inner_margin(egui::Margin::symmetric(16, 12));
    let widest =
        (ui.available_width() - super::lyrics::PAGE_MIN_WIDTH).clamp(PANEL_MIN_WIDTH, 520.0);
    egui::Panel::right("queue")
        .resizable(true)
        .default_size(PANEL_WIDTH.min(widest))
        .min_size(PANEL_MIN_WIDTH)
        .max_size(widest)
        .frame(frame)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Queue").heading().strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let close = icon_button(
                        ui,
                        Icon::Close,
                        16.0,
                        palette.secondary,
                        palette.text,
                        "Close queue",
                    )
                    .on_hover_text("Close queue (Cmd/Ctrl+4)");
                    if super::clicked(&close) {
                        actions.push(Action::ToggleQueue);
                    }
                });
            });
            ui.add_space(8.0);
            contents(
                ui, playback, autoplay, radio_mode, artwork, palette, actions,
            );
        });
}

/// The sleep timer's button, which says what it is set to, and its menu.
fn sleep_menu(
    ui: &mut egui::Ui,
    sleep: Option<SleepTimer>,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    let label = match sleep {
        None => RichText::new("Sleep timer"),
        Some(SleepTimer::At(at)) => {
            let left = at.saturating_duration_since(Instant::now());
            let minutes = left.as_secs_f32() / 60.0;
            RichText::new(format!("Sleep in {} min", minutes.ceil())).color(palette.accent_text)
        }
        Some(SleepTimer::EndOfSong) => {
            RichText::new("Sleep after this song").color(palette.accent_text)
        }
    };
    let menu = ui.menu_button(label, |ui| {
        for minutes in [15, 30, 45, 60] {
            if super::clicked(&ui.button(format!("{minutes} minutes"))) {
                let at = Instant::now() + Duration::from_secs(minutes * 60);
                actions.push(Action::SetSleep(Some(SleepTimer::At(at))));
                ui.close();
            }
        }
        if super::clicked(&ui.button("End of song")) {
            actions.push(Action::SetSleep(Some(SleepTimer::EndOfSong)));
            ui.close();
        }
        if sleep.is_some() && super::clicked(&ui.button("Turn off")) {
            actions.push(Action::SetSleep(None));
            ui.close();
        }
    });
    menu.response
        .on_hover_text("Pause the music after a while, or when this song ends");
}

fn contents(
    ui: &mut egui::Ui,
    playback: &PlaybackState,
    autoplay: bool,
    radio_mode: crate::settings::RadioMode,
    artwork: &ArtworkCache,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    let current_idx = playback.index.filter(|&i| i < playback.queue.len());
    let up_next_count = current_idx
        .map(|i| playback.queue.len().saturating_sub(i + 1))
        .unwrap_or(0);

    // Wraps, so a narrow panel puts the buttons on a second line.
    ui.horizontal_wrapped(|ui| {
        let mut on = autoplay;
        let toggle = super::checkbox(ui, &mut on, "Autoplay")
            .on_hover_text("When the queue ends, keep playing songs like the last one");
        if super::clicked(&toggle) {
            actions.push(Action::ToggleAutoplay);
        }
        let next_mode = match radio_mode {
            crate::settings::RadioMode::SimilarArtists => crate::settings::RadioMode::YouTubeRadio,
            crate::settings::RadioMode::YouTubeRadio => crate::settings::RadioMode::SimilarArtists,
        };
        let mode_btn = ui.button(radio_mode.label()).on_hover_text(format!(
            "{} Click to switch to {}.",
            radio_mode.description(),
            next_mode.label()
        ));
        if super::clicked(&mode_btn) {
            actions.push(Action::SetRadioMode(next_mode));
        }
        // Also stops a radio that is still finding songs to add.
        let radio_loading = matches!(playback.radio, Radio::Loading { .. });
        // A plain button, so the keyboard and screen readers reach the radio
        // without a song's context menu.
        let radio = ui.add_enabled(
            current_idx.is_some() && !radio_loading,
            egui::Button::new("Start radio"),
        );
        if super::clicked(&radio) {
            actions.push(Action::RadioFromCurrent);
        }
        let clear = ui.add_enabled(
            up_next_count > 0 || radio_loading || !playback.collections.is_empty(),
            egui::Button::new("Clear up next"),
        );
        if super::clicked(&clear) {
            actions.push(Action::ClearUpNext);
        }
        sleep_menu(ui, playback.sleep, palette, actions);
    });
    ui.add_space(8.0);
    match &playback.radio {
        Radio::Loading { .. } => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Finding songs like this one…").weak());
            });
            ui.add_space(8.0);
        }
        Radio::Failed(why) => {
            ui.colored_label(ui.visuals().error_fg_color, why);
            ui.add_space(8.0);
        }
        Radio::None => {}
    }

    let Some(cur) = current_idx else {
        ui.label(
            RichText::new(
                "Your queue is empty. Double-click any song or right-click to add songs to the queue.",
            )
            .weak(),
        );
        return;
    };

    egui::ScrollArea::vertical()
        .id_salt("queue_scroll")
        .auto_shrink(false)
        .show(ui, |ui| {
            super::scrolled::moves_as_one(ui);
            ui.label(RichText::new("Now playing").strong().size(15.0));
            ui.add_space(4.0);
            let current_item = &playback.queue[cur];
            let status_hint = match playback.status {
                PlayStatus::Loading { paused: true } => Some("Loading (paused)"),
                PlayStatus::Loading { paused: false } => Some("Loading…"),
                PlayStatus::Paused => Some("Paused"),
                PlayStatus::Stopped => Some("Stopped"),
                PlayStatus::Playing => None,
            };
            let (current_action, _) = draw_queue_row(
                ui,
                current_item.uid,
                &current_item.track,
                QueueRowOpts {
                    place: SongPlace::Playing,
                    status_hint,
                },
                artwork,
                palette,
                actions,
            );
            if current_action == RowAction::Jump {
                actions.push(Action::JumpToQueue(current_item.uid));
            }

            if up_next_count > 0 {
                ui.add_space(16.0);
                ui.label(
                    RichText::new(format!("Up next · {up_next_count}"))
                        .strong()
                        .size(15.0),
                );
                ui.add_space(4.0);
                let up_next = &playback.queue[cur + 1..];
                let mut rows = Vec::with_capacity(up_next.len());
                let mut drag = None;
                let mut focused = None;
                for item in up_next {
                    let (action, response) = draw_queue_row(
                        ui,
                        item.uid,
                        &item.track,
                        QueueRowOpts {
                            place: SongPlace::UpNext(item.uid),
                            status_hint: None,
                        },
                        artwork,
                        palette,
                        actions,
                    );
                    match action {
                        RowAction::Jump => actions.push(Action::JumpToQueue(item.uid)),
                        RowAction::Remove => actions.push(Action::RemoveFromQueue(item.uid)),
                        RowAction::None => {}
                    }
                    // Escape ends a drag too, with the button still down.
                    let dropped = response.drag_stopped() && ui.input(|i| i.pointer.any_released());
                    if response.dragged() || dropped {
                        drag = Some((item.uid, dropped));
                    }
                    if response.has_focus() {
                        focused = Some(rows.len());
                    }
                    rows.push((item.uid, response.rect));
                }
                // Not `gained_focus`: it misses focus moved by the arrow keys.
                let seen_id = egui::Id::new("queue_focused_song");
                let uid = focused.map(|i| rows[i].0);
                let seen = ui.data(|data| data.get_temp::<Option<u64>>(seen_id));
                if seen != Some(uid) {
                    ui.data_mut(|data| data.insert_temp(seen_id, uid));
                    if let Some(i) = focused {
                        let still = egui::style::ScrollAnimation::none();
                        ui.scroll_to_rect_animation(rows[i].1, None, still);
                    }
                }
                if let Some(from) = focused {
                    move_with_keys(ui, &rows, from, actions);
                }
                if let Some((uid, dropped)) = drag {
                    reorder(ui, &rows, uid, dropped, palette, actions);
                }
            }

            if cur > 0 {
                ui.add_space(16.0);
                ui.label(
                    RichText::new(format!("Earlier in queue · {cur}"))
                        .strong()
                        .size(15.0),
                );
                ui.add_space(4.0);
                for item in &playback.queue[..cur] {
                    let (action, _) = draw_queue_row(
                        ui,
                        item.uid,
                        &item.track,
                        QueueRowOpts {
                            place: SongPlace::Listed,
                            status_hint: None,
                        },
                        artwork,
                        palette,
                        actions,
                    );
                    match action {
                        RowAction::Jump => actions.push(Action::JumpToQueue(item.uid)),
                        RowAction::Remove => actions.push(Action::RemoveFromQueue(item.uid)),
                        RowAction::None => {}
                    }
                }
            }
        });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowAction {
    None,
    Jump,
    Remove,
}

struct QueueRowOpts<'a> {
    place: SongPlace,
    status_hint: Option<&'a str>,
}

fn draw_queue_row(
    ui: &mut egui::Ui,
    uid: u64,
    track: &PlayTrack,
    opts: QueueRowOpts<'_>,
    artwork: &ArtworkCache,
    palette: &Palette,
    actions: &mut Vec<Action>,
) -> (RowAction, egui::Response) {
    let is_current = opts.place == SongPlace::Playing;
    let removable = !is_current;
    let height = 52.0;
    let (_, rect) = ui.allocate_space(egui::vec2(ui.available_width(), height));
    // Explicit UID-derived widget IDs keep press/release stable across queue
    // shifts and auto-advance without inheriting any positional auto-ID.
    let sense = if matches!(opts.place, SongPlace::UpNext(_)) {
        egui::Sense::click_and_drag()
    } else {
        egui::Sense::CLICK
    };
    let response = ui.interact(rect, egui::Id::new(("queue_row", uid)), sense);
    // Named, so screen readers can say the song and open its menu.
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &track.title)
    });
    let play_now = !track.id.is_empty()
        && track_context_menu(&response, &|| track.clone(), opts.place, actions);
    let mut row_action = if play_now || response.double_clicked() {
        RowAction::Jump
    } else {
        RowAction::None
    };
    if !ui.is_rect_visible(rect) {
        if removable {
            // `new_child` (not `scope_builder`) avoids adding extra vertical
            // spacing while sharing the exact button ID with the visible path
            // and matching the `+1` auto-ID step of `new_child(inside)` below.
            let child = ui.new_child(
                egui::UiBuilder::new()
                    .id(egui::Id::new(("queue_remove", uid)))
                    .max_rect(rect),
            );
            let remove = child.interact(rect, child.next_auto_id(), egui::Sense::click());
            remove.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, child.is_enabled(), "Remove")
            });
            if remove.gained_focus() {
                remove.scroll_to_me_animation(None, egui::style::ScrollAnimation::none());
            }
            if super::clicked(&remove) {
                row_action = RowAction::Remove;
            }
        } else {
            ui.skip_ahead_auto_ids(1);
        }
        register_offscreen_track_credits(
            ui,
            rect,
            response.id,
            &track.artists,
            track.album.as_ref(),
            actions,
        );
        return (row_action, response);
    }
    let visible_rect = rect.intersect(ui.clip_rect());
    let row_hovered = response.hovered() || ui.rect_contains_pointer(visible_rect);
    if row_hovered {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), palette.surface_hover);
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(6),
            egui::Stroke::new(1.5, palette.text),
            egui::StrokeKind::Inside,
        );
    }

    let inside = egui::UiBuilder::new()
        .id(egui::Id::new(("queue_row_inner", uid)))
        .max_rect(rect.shrink2(egui::vec2(8.0, 4.0)))
        .layout(Layout::right_to_left(Align::Center));
    let ui = &mut ui.new_child(inside);
    if removable {
        let remove = ui
            .scope_builder(
                egui::UiBuilder::new().id(egui::Id::new(("queue_remove", uid))),
                |ui| ui.add(egui::Button::new("Remove").small()),
            )
            .inner;
        if remove.gained_focus() {
            remove.scroll_to_me_animation(None, egui::style::ScrollAnimation::none());
        }
        if super::clicked(&remove) {
            row_action = RowAction::Remove;
        }
        ui.add_space(6.0);
    }
    if let Some(secs) = track.duration_secs {
        ui.add(Label::new(RichText::new(backend::length(secs)).weak()).selectable(false));
    }
    if let Some(hint) = opts.status_hint {
        ui.add_space(8.0);
        ui.add(Label::new(RichText::new(hint).small().weak()).selectable(false));
    }
    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
        let (_, art_rect) = ui.allocate_space(egui::vec2(40.0, 40.0));
        if let Some(url) = &track.artwork {
            artwork::paint(
                ui,
                art_rect,
                url,
                ArtStyle::RowSquare,
                palette,
                artwork,
                actions,
            );
        } else {
            ui.painter()
                .rect_filled(art_rect, CornerRadius::same(4), palette.surface_hover);
        }
        if !is_current && super::detail::thumb_play_overlay(ui, art_rect, &response, row_hovered) {
            row_action = RowAction::Jump;
        }
        ui.add_space(4.0);
        ui.with_layout(Layout::top_down(Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let title = if is_current {
                RichText::new(&track.title).strong().color(palette.accent)
            } else {
                RichText::new(&track.title).strong()
            };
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

    (row_action, response)
}

/// Moves the up-next song that has keyboard focus, `rows[from]`, one place for
/// each Alt+Up or Alt+Down, and keeps it in view.
fn move_with_keys(
    ui: &mut egui::Ui,
    rows: &[(u64, egui::Rect)],
    from: usize,
    actions: &mut Vec<Action>,
) {
    let (up, down) = ui.input_mut(|i| {
        (
            i.count_and_consume_key(egui::Modifiers::ALT, egui::Key::ArrowUp),
            i.count_and_consume_key(egui::Modifiers::ALT, egui::Key::ArrowDown),
        )
    });
    let to = (from + down).saturating_sub(up).min(rows.len() - 1);
    if to == from {
        return;
    }
    // Moving down, it lands after the song now at `to`.
    let before = if to > from { to + 1 } else { to };
    actions.push(Action::MoveInQueue {
        uid: rows[from].0,
        before: rows.get(before).map(|&(uid, _)| uid),
    });
    ui.scroll_to_rect_animation(rows[to].1, None, egui::style::ScrollAnimation::none());
}

/// How close to the list's top or bottom a dragged song scrolls it.
const DRAG_SCROLL_EDGE: f32 = 32.0;

/// Follows the up-next song `uid` as it is dragged over `rows`: marks where
/// it would land, scrolls the list at its edges, and moves it on release.
fn reorder(
    ui: &mut egui::Ui,
    rows: &[(u64, egui::Rect)],
    uid: u64,
    dropped: bool,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    let list = ui.clip_rect();
    let Some(pointer) = ui.ctx().pointer_interact_pos() else {
        return;
    };
    // Let go outside the list: the song stays where it was. While dragging,
    // above and below it still scroll.
    if !list.x_range().contains(pointer.x) || (dropped && !list.contains(pointer)) {
        return;
    }
    let before = rows.iter().find(|(_, rect)| pointer.y < rect.center().y);
    if dropped {
        actions.push(Action::MoveInQueue {
            uid,
            before: before.map(|&(uid, _)| uid),
        });
        return;
    }
    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    if let Some(y) = before
        .map(|(_, rect)| rect.top())
        .or_else(|| rows.last().map(|(_, rect)| rect.bottom()))
    {
        let x = rows[0].1.x_range();
        ui.painter()
            .hline(x, y, egui::Stroke::new(2.0, palette.accent));
    }
    let past_top = list.top() + DRAG_SCROLL_EDGE - pointer.y;
    let past_bottom = pointer.y - (list.bottom() - DRAG_SCROLL_EDGE);
    let step = if past_top > 0.0 {
        past_top
    } else if past_bottom > 0.0 {
        -past_bottom
    } else {
        return;
    };
    ui.scroll_with_delta_animation(
        egui::vec2(0.0, step.clamp(-12.0, 12.0)),
        egui::style::ScrollAnimation::none(),
    );
    ui.ctx().request_repaint();
}
