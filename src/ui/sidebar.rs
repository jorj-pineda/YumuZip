//! The left sidebar: where to go, playlists, and account status at the bottom.

use eframe::egui::{self, Align, Layout, RichText};

use super::artwork::{self, ArtStyle, ArtworkCache};
use super::auth::{Auth, AuthStatus};
use super::icons::Icon;
use super::library::{LibraryLoad, LibraryView};
use super::{Action, Page};
use crate::backend::{DetailKind, PremiumStatus, Row};
use crate::theme::Palette;
use crate::update::UpdateStatus;

/// The signed-in user's Liked Music playlist, pinned first in the list.
const LIKED_MUSIC: &str = "VLLM";

/// Logical size of a playlist's cover in the list.
const ROW_ART: f32 = 28.0;

#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut egui::Ui,
    current: &Page,
    auth: &Auth,
    library: &LibraryView,
    playing_from: Option<&str>,
    artwork: &ArtworkCache,
    palette: &Palette,
    update: &UpdateStatus,
    actions: &mut Vec<Action>,
) {
    ui.add_space(8.0);
    for (page, icon) in [
        (Page::Home, super::icons::Icon::Home),
        (Page::Search, super::icons::Icon::Search),
        (Page::Library, super::icons::Icon::Library),
        (Page::History, super::icons::Icon::History),
    ] {
        let active = *current == page;
        let color = if active {
            palette.on_accent
        } else {
            palette.text
        };
        let label = RichText::new(page.title()).color(color);
        let button = egui::Button::selectable(active, (icon.image(ui.ctx(), 18.0, color), label))
            .min_size(egui::vec2(ui.available_width(), 32.0));
        if super::clicked(&ui.add(button)) {
            actions.push(Action::Open(page));
        }
    }
    ui.add_space(16.0);
    ui.separator();
    ui.label(RichText::new("Playlists").strong());
    ui.add_space(4.0);

    // Account controls sit at the bottom of the sidebar; the playlists list
    // fills the remaining vertical space above them.
    ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
        ui.add_space(8.0);
        let width = ui.available_width();
        let settings_active = *current == Page::Settings;
        let settings_color = if settings_active {
            palette.on_accent
        } else {
            palette.text
        };
        let settings_btn = egui::Button::selectable(
            settings_active,
            (
                super::icons::Icon::Settings.image(ui.ctx(), 16.0, settings_color),
                RichText::new("Settings").color(settings_color),
            ),
        )
        .min_size(egui::vec2(width, 28.0));
        if super::clicked(&ui.add(settings_btn)) {
            actions.push(Action::Open(Page::Settings));
        }
        // Distinct, stable ID subtrees ensure an update arriving mid-click
        // never collides with or shifts the IDs of Sign in / account controls.
        ui.push_id("sidebar_update_available", |ui| {
            let accent = |label: String| {
                egui::Button::new(RichText::new(label).color(palette.on_accent))
                    .fill(palette.accent)
                    .min_size(egui::vec2(width, 28.0))
            };
            let busy = |label: String| {
                egui::Button::new(RichText::new(label).weak()).min_size(egui::vec2(width, 28.0))
            };
            match update {
                UpdateStatus::Available(release) => {
                    if update_button_clicked(&ui.add(accent(release.button_label()))) {
                        if release.installable {
                            actions.push(Action::InstallUpdate);
                        } else {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(&release.url));
                        }
                    }
                }
                UpdateStatus::Downloading { progress, .. } => {
                    let label = match progress.and_then(|p| Some((p.done, p.total?))) {
                        Some((done, total)) if total > 0 => {
                            format!("Downloading update… {}%", done.saturating_mul(100) / total)
                        }
                        _ => "Downloading update…".to_string(),
                    };
                    ui.add(busy(label));
                }
                UpdateStatus::Ready { .. } => {
                    if update_button_clicked(&ui.add(accent("Restart to update".into()))) {
                        actions.push(Action::RestartToUpdate);
                    }
                }
                UpdateStatus::Restarting(_) => {
                    ui.add(busy("Restarting…".into()));
                }
                // The reason and the ways forward are on the Settings page.
                UpdateStatus::InstallFailed { release, .. } => {
                    let button = ui.add(accent(release.button_label()));
                    if update_button_clicked(&button) {
                        actions.push(Action::Open(Page::Settings));
                    }
                }
                _ => {}
            }
        });
        // Only what needs the user's attention stays out of the menu.
        ui.push_id("sidebar_auth_controls", |ui| match &auth.status {
            AuthStatus::Checking => {
                ui.label(RichText::new("Checking sign-in…").weak());
            }
            AuthStatus::CheckFailed(why) => {
                let button = egui::Button::new("Retry sign-in").min_size(egui::vec2(width, 28.0));
                if super::clicked(&ui.add(button)) {
                    actions.push(Action::RetryAuthCheck);
                }
                ui.colored_label(ui.visuals().error_fg_color, why);
            }
            AuthStatus::SignedIn {
                premium,
                sign_out_error,
            } => {
                if let Some(why) = sign_out_error {
                    ui.colored_label(ui.visuals().error_fg_color, why);
                }
                match premium {
                    PremiumStatus::Checking => {
                        ui.label(RichText::new("Checking account…").weak());
                    }
                    PremiumStatus::Premium => {}
                    PremiumStatus::Free => {
                        let recheck =
                            egui::Button::new("Recheck status").min_size(egui::vec2(width, 28.0));
                        if super::clicked(&ui.add(recheck)) {
                            actions.push(Action::RetryPremiumCheck);
                        }
                        ui.label(RichText::new("Signed in · Free").weak());
                    }
                    PremiumStatus::Failed(why) => {
                        let retry = egui::Button::new("Retry Premium check")
                            .min_size(egui::vec2(width, 28.0));
                        if super::clicked(&ui.add(retry)) {
                            actions.push(Action::RetryPremiumCheck);
                        }
                        ui.colored_label(ui.visuals().error_fg_color, why);
                    }
                }
            }
            AuthStatus::SigningOut { .. } => {
                ui.label(RichText::new("Signing out…").weak());
            }
            AuthStatus::Saving => {
                ui.label(RichText::new("Saving sign-in…").weak());
            }
            AuthStatus::RequestingCode | AuthStatus::WaitingForCode { .. } => {
                if *current == Page::Library {
                    ui.label(RichText::new("Signing in…").weak());
                } else {
                    let button = egui::Button::new("Signing in…").min_size(egui::vec2(width, 28.0));
                    if super::clicked(&ui.add(button)) {
                        actions.push(Action::Open(Page::Library));
                    }
                }
            }
            AuthStatus::SignedOut | AuthStatus::Failed(_) => {
                let button = egui::Button::new("Sign in").min_size(egui::vec2(width, 28.0));
                if super::clicked(&ui.add(button)) {
                    actions.push(Action::StartSignIn);
                }
            }
        });
        ui.separator();

        // Fill the remaining middle height with the signed-in playlists list.
        ui.with_layout(Layout::top_down(Align::Min), |ui| {
            if !auth.is_signed_in() {
                ui.label(RichText::new("Sign in to see your playlists here.").weak());
                return;
            }
            match &library.state {
                LibraryLoad::Idle | LibraryLoad::Loading => {
                    ui.label(RichText::new("Loading playlists…").weak());
                }
                LibraryLoad::Failed(_) => {
                    ui.label(RichText::new("Could not load playlists.").weak());
                    ui.add_space(4.0);
                    if super::clicked(&ui.button("Retry")) {
                        actions.push(Action::RefreshLibrary);
                    }
                }
                LibraryLoad::Loaded(data) => match &data.playlists {
                    Err(_) => {
                        ui.label(RichText::new("Could not load playlists.").weak());
                        ui.add_space(4.0);
                        if super::clicked(&ui.button("Retry")) {
                            actions.push(Action::RefreshLibrary);
                        }
                    }
                    Ok(section) if section.rows.is_empty() && section.next_token.is_none() => {
                        ui.label(RichText::new("No saved playlists yet.").weak());
                    }
                    Ok(section) => {
                        let loading_playlists =
                            library.loading_more == Some(super::library::LibraryTab::Playlists);
                        let any_loading_more = library.loading_more.is_some();
                        let more_error = library.more_error(super::library::LibraryTab::Playlists);
                        egui::ScrollArea::vertical()
                            .id_salt("sidebar_playlists")
                            .auto_shrink(false)
                            .show(ui, |ui| {
                                let row_w = ui.available_width();
                                // Liked Music first, set apart, then the rest
                                // in the order YouTube Music lists them.
                                let liked = section.rows.iter().find(|r| r.id == LIKED_MUSIC);
                                let rest = section.rows.iter().filter(|r| r.id != LIKED_MUSIC);
                                if let Some(row) = liked {
                                    playlist_row(
                                        ui,
                                        row,
                                        current,
                                        playing_from,
                                        row_w,
                                        artwork,
                                        palette,
                                        actions,
                                    );
                                    ui.add_space(2.0);
                                    ui.separator();
                                    ui.add_space(2.0);
                                }
                                for row in rest {
                                    playlist_row(
                                        ui,
                                        row,
                                        current,
                                        playing_from,
                                        row_w,
                                        artwork,
                                        palette,
                                        actions,
                                    );
                                }
                                if section.next_token.is_some() {
                                    ui.add_space(4.0);
                                    if let Some(why) = more_error {
                                        ui.colored_label(ui.visuals().error_fg_color, why);
                                        ui.add_space(4.0);
                                    }
                                    let label = if loading_playlists {
                                        "Loading more…"
                                    } else {
                                        "Load more…"
                                    };
                                    let resp =
                                        ui.add_enabled(!any_loading_more, egui::Button::new(label));
                                    if resp.gained_focus() {
                                        resp.scroll_to_me_animation(
                                            None,
                                            egui::style::ScrollAnimation::none(),
                                        );
                                    }
                                    if super::clicked(&resp) {
                                        actions.push(Action::LoadMoreLibrary(
                                            super::library::LibraryTab::Playlists,
                                        ));
                                    }
                                }
                            });
                    }
                },
            }
        });
    });
}

/// One playlist in the list: its cover (a heart for Liked Music), its name,
/// and a speaker while the music playing came from it.
#[allow(clippy::too_many_arguments)]
fn playlist_row(
    ui: &mut egui::Ui,
    row: &Row,
    current: &Page,
    playing_from: Option<&str>,
    width: f32,
    artwork: &ArtworkCache,
    palette: &Palette,
    actions: &mut Vec<Action>,
) {
    let active = current.is_library_playlist()
        && current.detail_key() == Some((DetailKind::Playlist, row.id.as_str()));
    let playing = playing_from.is_some_and(|id| same_playlist(id, &row.id));
    let color = if active {
        palette.on_accent
    } else if playing {
        palette.accent_text
    } else {
        palette.text
    };
    let art_id = egui::Id::new(("sidebar_art", &row.id));
    let mut button = egui::Button::selectable(
        active,
        (
            egui::Atom::custom(art_id, egui::vec2(ROW_ART, ROW_ART)),
            RichText::new(&row.title).color(color),
        ),
    )
    .truncate()
    .min_size(egui::vec2(width, ROW_ART + 8.0));
    if playing {
        button = button.right_text(Icon::Volume.image(ui.ctx(), 14.0, color));
    }
    let resp = button.atom_ui(ui);
    if let Some(rect) = resp.rect(art_id) {
        if row.id == LIKED_MUSIC {
            let tile = if active {
                palette.on_accent
            } else {
                palette.accent
            };
            let heart = if active {
                palette.accent
            } else {
                palette.on_accent
            };
            ui.painter()
                .rect_filled(rect, egui::CornerRadius::same(4), tile);
            Icon::HeartFilled.image(ui.ctx(), 16.0, heart).paint_at(
                ui,
                egui::Rect::from_center_size(rect.center(), egui::vec2(16.0, 16.0)),
            );
        } else if let Some(url) = &row.artwork {
            artwork::paint(
                ui,
                rect,
                url,
                ArtStyle::RowSquare,
                palette,
                artwork,
                actions,
            );
        } else {
            ui.painter()
                .rect_filled(rect, egui::CornerRadius::same(4), palette.surface);
            Icon::Queue
                .image(ui.ctx(), 14.0, palette.secondary)
                .paint_at(
                    ui,
                    egui::Rect::from_center_size(rect.center(), egui::vec2(14.0, 14.0)),
                );
        }
    }
    if playing {
        // Screen readers hear the speaker too.
        resp.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::Button,
                true,
                active,
                format!("{}, playing", row.title),
            )
        });
    }
    if resp.gained_focus() {
        resp.scroll_to_me_animation(None, egui::style::ScrollAnimation::none());
    }
    if super::clicked(&resp) {
        actions.push(Action::Open(Page::library_playlist(
            row.id.clone(),
            row.title.clone(),
        )));
    }
}

/// Whether two playlist ids name the same playlist. The Library lists a
/// playlist as `VLPL…` where search and links name it `PL…`.
fn same_playlist(a: &str, b: &str) -> bool {
    fn bare(id: &str) -> &str {
        id.strip_prefix("VL").unwrap_or(id)
    }
    bare(a) == bare(b)
}

/// Like [`super::clicked`], but ignores keyboard auto-repeat presses (such as
/// holding Enter across an update check finishing) so a held key cannot start
/// a second check or open the browser without a fresh press.
pub(super) fn update_button_clicked(response: &egui::Response) -> bool {
    if !super::clicked(response) {
        return false;
    }
    let from_pointer = response.clicked_by(egui::PointerButton::Primary);
    let from_accesskit = response
        .ctx
        .input(|i| i.has_accesskit_action_request(response.id, egui::accesskit::Action::Click));
    if from_pointer || from_accesskit {
        return true;
    }
    response.ctx.input(|i| {
        i.events.iter().any(|ev| {
            matches!(
                ev,
                egui::Event::Key {
                    key: egui::Key::Enter | egui::Key::Space,
                    pressed: true,
                    repeat: false,
                    ..
                }
            )
        })
    })
}

#[cfg(test)]
mod tests {
    use super::same_playlist;

    #[test]
    fn a_playlist_is_the_same_with_or_without_its_library_prefix() {
        assert!(same_playlist("VLPL123", "PL123"));
        assert!(same_playlist("PL123", "VLPL123"));
        assert!(same_playlist("VLLM", "VLLM"));
        assert!(!same_playlist("VLPL123", "PL124"));
    }
}
