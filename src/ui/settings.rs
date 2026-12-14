//! The full Settings page shown in the main view.
//!
//! Styled in the same clean card-section layout as Spotifast: Appearance,
//! Playback, Account, Updates (with Stable / Nightly channel selection), and
//! About & Feedback, plus clearly labelled placeholders for upcoming features.

use eframe::egui::{self, CornerRadius, RichText, Stroke};

use super::Action;
use super::auth::{Auth, AuthStatus};
use crate::backend::PremiumStatus;
use crate::settings::{RadioMode, UpdateChannel};
use crate::theme::{Palette, ThemeMode};
use crate::update::{BUILD_COMMIT, CURRENT_VERSION, UpdateStatus};

const REPO_URL: &str = "https://github.com/jorj-pineda/YumuZip";
const BUG_REPORT_URL: &str =
    "https://github.com/jorj-pineda/YumuZip/issues/new?template=bug_report.yml";
const FEATURE_REQUEST_URL: &str =
    "https://github.com/jorj-pineda/YumuZip/issues/new?template=feature_request.yml";

/// State drawn by the Settings page.
pub struct SettingsView<'a> {
    pub theme: ThemeMode,
    pub autoplay: bool,
    pub shuffle: bool,
    pub radio_mode: RadioMode,
    pub update_channel: UpdateChannel,
    pub update: &'a UpdateStatus,
    pub auth: &'a Auth,
    pub palette: &'a Palette,
}

pub fn show(ui: &mut egui::Ui, view: SettingsView<'_>, actions: &mut Vec<Action>) {
    let palette = view.palette;
    egui::ScrollArea::vertical()
        .id_salt("settings_page")
        .auto_shrink(false)
        .show(ui, |ui| {
            let max_w = ui.available_width().min(680.0);
            ui.set_max_width(max_w);

            ui.heading(RichText::new("Settings").size(24.0).strong());
            ui.add_space(12.0);

            // 1. Appearance
            section_card(ui, palette, "Appearance", |ui| {
                ui.label(RichText::new("Theme").strong());
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for choice in ThemeMode::ALL {
                        let active = choice == view.theme;
                        let label = if active {
                            RichText::new(choice.label()).color(palette.on_accent)
                        } else {
                            RichText::new(choice.label()).color(palette.text)
                        };
                        let btn = ui.add(
                            egui::Button::selectable(active, label)
                                .min_size(egui::vec2(0.0, 28.0)),
                        );
                        if super::clicked(&btn) && choice != view.theme {
                            actions.push(Action::SetTheme(choice));
                        }
                    }
                });
                ui.add_space(10.0);
                coming_soon_row(
                    ui,
                    "Layout & compact mode",
                    "Custom panel sizes and compact window layouts.",
                );
            });

            ui.add_space(12.0);

            // 2. Playback
            section_card(ui, palette, "Playback", |ui| {
                let mut shuffle = view.shuffle;
                if super::clicked(
                    &ui.checkbox(&mut shuffle, "Shuffle")
                        .on_hover_text("Play new queues and up-next tracks in shuffled order"),
                ) {
                    actions.push(Action::ToggleShuffle);
                }
                ui.add_space(4.0);
                let mut autoplay = view.autoplay;
                if super::clicked(
                    &ui.checkbox(&mut autoplay, "Autoplay")
                        .on_hover_text("Keep playing similar songs when the queue ends"),
                ) {
                    actions.push(Action::ToggleAutoplay);
                }
                ui.add_space(10.0);
                ui.label(RichText::new("Radio & Autoplay style").strong());
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for mode in RadioMode::ALL {
                        let active = mode == view.radio_mode;
                        let label = if active {
                            RichText::new(mode.label()).color(palette.on_accent)
                        } else {
                            RichText::new(mode.label()).color(palette.text)
                        };
                        let btn = ui.add(
                            egui::Button::selectable(active, label)
                                .min_size(egui::vec2(0.0, 28.0)),
                        );
                        if super::clicked(&btn) && mode != view.radio_mode {
                            actions.push(Action::SetRadioMode(mode));
                        }
                    }
                });
                ui.add_space(2.0);
                ui.label(RichText::new(view.radio_mode.description()).weak().small());
                ui.add_space(10.0);
                coming_soon_row(
                    ui,
                    "Audio output device & crossfade",
                    "Choose a specific output device and configure crossfade or gapless playback.",
                );
            });

            ui.add_space(12.0);

            // 3. Account
            section_card(ui, palette, "Account", |ui| {
                let status_text = match &view.auth.status {
                    AuthStatus::SignedIn { premium, .. } => match premium {
                        PremiumStatus::Premium => "Signed in · YouTube Music Premium",
                        PremiumStatus::Free => "Signed in · Free account (playback requires Premium)",
                        PremiumStatus::Checking => "Signed in · Checking Premium status…",
                        PremiumStatus::Failed(_) => "Signed in · Could not verify Premium status",
                    },
                    AuthStatus::SigningOut { .. } => "Signing out…",
                    AuthStatus::Checking => "Checking sign-in…",
                    AuthStatus::CheckFailed(_) => "Could not verify saved sign-in",
                    AuthStatus::RequestingCode | AuthStatus::WaitingForCode { .. } => {
                        "Sign-in in progress in Library…"
                    }
                    AuthStatus::Saving => "Saving sign-in…",
                    AuthStatus::SignedOut | AuthStatus::Failed(_) => {
                        "Not signed in (browse & search work without signing in)"
                    }
                };
                ui.label(RichText::new(status_text).weak());
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| match &view.auth.status {
                    AuthStatus::SignedIn { premium, .. } => {
                        if matches!(premium, PremiumStatus::Free | PremiumStatus::Failed(_))
                            && super::clicked(&ui.button("Recheck Premium status"))
                        {
                            actions.push(Action::RetryPremiumCheck);
                        }
                        if super::clicked(&ui.button("Sign out")) {
                            actions.push(Action::SignOut);
                        }
                    }
                    AuthStatus::CheckFailed(_) => {
                        if super::clicked(&ui.button("Retry sign-in")) {
                            actions.push(Action::RetryAuthCheck);
                        }
                    }
                    AuthStatus::SignedOut | AuthStatus::Failed(_) => {
                        let btn = egui::Button::new(
                            RichText::new("Sign in").color(palette.on_accent),
                        )
                        .fill(palette.accent);
                        if super::clicked(&ui.add(btn)) {
                            actions.push(Action::StartSignIn);
                        }
                    }
                    _ => {}
                });
            });

            ui.add_space(12.0);

            // 4. Updates
            section_card(ui, palette, "Updates", |ui| {
                let version_line = match BUILD_COMMIT {
                    Some(sha) => format!("YumuZip v{CURRENT_VERSION} ({sha})"),
                    None => format!("YumuZip v{CURRENT_VERSION}"),
                };
                let status_suffix = match view.update {
                    UpdateStatus::UpToDate => " · Up to date",
                    UpdateStatus::Checking { manual: true } => " · Checking…",
                    UpdateStatus::Available(_) => " · Update available",
                    _ => "",
                };
                ui.label(RichText::new(format!("{version_line}{status_suffix}")).strong());
                ui.add_space(8.0);
                ui.label(RichText::new("Release channel").weak());
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for channel in UpdateChannel::ALL {
                        let active = channel == view.update_channel;
                        let label = if active {
                            RichText::new(channel.label()).color(palette.on_accent)
                        } else {
                            RichText::new(channel.label()).color(palette.text)
                        };
                        let btn = ui.add(
                            egui::Button::selectable(active, label)
                                .min_size(egui::vec2(0.0, 28.0)),
                        );
                        if super::clicked(&btn) && channel != view.update_channel {
                            actions.push(Action::SetUpdateChannel(channel));
                        }
                    }
                });
                ui.add_space(2.0);
                ui.label(
                    RichText::new(view.update_channel.description())
                        .weak()
                        .small(),
                );
                if let UpdateStatus::Failed(why) = view.update {
                    ui.add_space(6.0);
                    ui.colored_label(ui.visuals().error_fg_color, why);
                }
                ui.add_space(8.0);
                let update_ctrl_id_key = egui::Id::new("settings_page_update_ctrl_id");
                let prev_update_id = ui
                    .data(|d| d.get_temp::<Option<egui::Id>>(update_ctrl_id_key))
                    .flatten();
                let prev_update_focused =
                    prev_update_id.is_some_and(|id| ui.memory(|m| m.focused() == Some(id)));
                let active_update_id = ui
                    .horizontal_wrapped(|ui| match view.update {
                        UpdateStatus::Available(release) => {
                            let btn = ui
                                .scope_builder(
                                    egui::UiBuilder::new()
                                        .id_salt("settings_page_update_available"),
                                    |ui| {
                                        ui.add(
                                            egui::Button::new(
                                                RichText::new(release.button_label())
                                                    .color(palette.on_accent),
                                            )
                                            .fill(palette.accent)
                                            .min_size(egui::vec2(0.0, 28.0)),
                                        )
                                    },
                                )
                                .inner;
                            if prev_update_focused && prev_update_id != Some(btn.id) {
                                btn.request_focus();
                            }
                            if super::sidebar::update_button_clicked(&btn) {
                                ui.ctx().open_url(egui::OpenUrl::new_tab(&release.url));
                            }
                            let recheck = ui
                                .scope_builder(
                                    egui::UiBuilder::new().id_salt("settings_page_recheck_updates"),
                                    |ui| {
                                        ui.add(
                                            egui::Button::new("Check again")
                                                .min_size(egui::vec2(0.0, 28.0)),
                                        )
                                    },
                                )
                                .inner;
                            if super::sidebar::update_button_clicked(&recheck) {
                                actions.push(Action::CheckForUpdates);
                            }
                            btn.id
                        }
                        UpdateStatus::Checking { manual: true } => {
                            let checking = ui
                                .scope_builder(
                                    egui::UiBuilder::new()
                                        .id_salt("settings_page_checking_updates"),
                                    |ui| {
                                        ui.add(
                                            egui::Button::new(
                                                RichText::new("Checking for updates…").weak(),
                                            )
                                            .min_size(egui::vec2(0.0, 28.0)),
                                        )
                                    },
                                )
                                .inner;
                            if prev_update_focused && prev_update_id != Some(checking.id) {
                                checking.request_focus();
                            }
                            let _ = super::clicked(&checking);
                            checking.id
                        }
                        UpdateStatus::Idle
                        | UpdateStatus::Checking { manual: false }
                        | UpdateStatus::UpToDate
                        | UpdateStatus::Failed(_) => {
                            let check = ui
                                .scope_builder(
                                    egui::UiBuilder::new().id_salt("settings_page_check_updates"),
                                    |ui| {
                                        ui.add(
                                            egui::Button::new("Check for updates")
                                                .min_size(egui::vec2(0.0, 28.0)),
                                        )
                                    },
                                )
                                .inner;
                            if prev_update_focused && prev_update_id != Some(check.id) {
                                check.request_focus();
                            }
                            if super::sidebar::update_button_clicked(&check) {
                                actions.push(Action::CheckForUpdates);
                            }
                            check.id
                        }
                    })
                    .inner;
                ui.data_mut(|d| d.insert_temp(update_ctrl_id_key, Some(active_update_id)));
            });

            ui.add_space(12.0);

            // 5. About & Feedback
            section_card(ui, palette, "About & Feedback", |ui| {
                ui.label(
                    RichText::new(
                        "YumuZip is an independent, open-source desktop client for YouTube Music. Not affiliated with Google.",
                    )
                    .weak(),
                );
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    if super::clicked(&ui.button("GitHub")) {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(REPO_URL));
                    }
                    if super::clicked(&ui.button("Report a bug")) {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(BUG_REPORT_URL));
                    }
                    if super::clicked(&ui.button("Request a feature")) {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(FEATURE_REQUEST_URL));
                    }
                });
                ui.add_space(10.0);
                coming_soon_row(
                    ui,
                    "Keyboard shortcuts",
                    "View and customize global and window keyboard shortcuts.",
                );
            });

            ui.add_space(16.0);
        });
}

fn section_card(
    ui: &mut egui::Ui,
    palette: &Palette,
    title: &str,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    egui::Frame::NONE
        .fill(palette.surface)
        .stroke(Stroke::new(1.0, palette.track))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new(title).size(15.0).strong());
            ui.add_space(8.0);
            add_contents(ui);
        });
}

fn coming_soon_row(ui: &mut egui::Ui, title: &str, description: &str) {
    ui.separator();
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(title).weak());
        ui.label(RichText::new("· Coming soon").weak().small());
    });
    ui.label(RichText::new(description).weak().small());
}
