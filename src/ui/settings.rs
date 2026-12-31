//! The full Settings page shown in the main view.
//!
//! Styled in the same clean card-section layout as Spotifast: Appearance,
//! Playback, Account, Updates (with Stable / Nightly channel selection), and
//! About & Feedback, plus clearly labelled placeholders for upcoming features.

use eframe::egui::{self, CornerRadius, RichText, Stroke};

use super::Action;
use super::auth::{Auth, AuthStatus};
use crate::backend::PremiumStatus;
use crate::equalizer::{BAND_LABELS, BANDS, EqSettings, MAX_GAIN_DB, Preset};
use crate::output::OutputDevice;
use crate::settings::{RadioMode, UpdateChannel, ZOOM_MAX, ZOOM_MIN};
use crate::theme::{Palette, ThemeMode};
use crate::update::{BUILD_COMMIT, CURRENT_VERSION, UpdateStatus, short_commit};

const REPO_URL: &str = "https://github.com/jorj-pineda/YumuZip";
const BUG_REPORT_URL: &str =
    "https://github.com/jorj-pineda/YumuZip/issues/new?template=bug_report.yml";
const FEATURE_REQUEST_URL: &str =
    "https://github.com/jorj-pineda/YumuZip/issues/new?template=feature_request.yml";

/// State drawn by the Settings page.
pub struct SettingsView<'a> {
    pub theme: ThemeMode,
    /// The picked accent color; none uses the theme's own.
    pub accent: Option<[u8; 3]>,
    pub autoplay: bool,
    pub color_from_art: bool,
    pub normalize_volume: bool,
    pub equalizer: EqSettings,
    /// The chosen speakers or headphones; the system's default without.
    pub output: Option<&'a OutputDevice>,
    /// The connected ones, once looked up.
    pub outputs: Option<&'a [OutputDevice]>,
    pub shuffle: bool,
    pub radio_mode: RadioMode,
    pub update_channel: UpdateChannel,
    /// Interface zoom, 1.0 being 100%.
    pub zoom: f32,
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
            ui.heading(RichText::new("Settings").size(24.0).strong());
            ui.add_space(12.0);

            // 1. Appearance
            section_card(ui, palette, "Appearance", |ui| {
                setting_row(
                    ui,
                    "Theme",
                    "Match system follows your computer's light or dark appearance.",
                    THEME_MENU_WIDTH,
                    |ui| {
                        let combo = egui::ComboBox::from_id_salt("settings_theme")
                            .selected_text(view.theme.label())
                            .width(THEME_MENU_WIDTH)
                            .show_ui(ui, |ui| {
                                for choice in ThemeMode::ALL {
                                    let item =
                                        ui.selectable_label(choice == view.theme, choice.label());
                                    if super::clicked(&item) && choice != view.theme {
                                        actions.push(Action::SetTheme(choice));
                                    }
                                }
                            });
                        // Named for screen readers, which otherwise hear
                        // only the current theme.
                        combo.response.widget_info(|| {
                            let mut info = egui::WidgetInfo::labeled(
                                egui::WidgetType::ComboBox,
                                true,
                                "Theme",
                            );
                            info.current_text_value = Some(view.theme.label().to_owned());
                            info
                        });
                        scroll_if_focused(combo.response);
                    },
                );
                ui.add_space(8.0);
                setting_row(
                    ui,
                    "Accent color",
                    "For buttons and the playing song. Made lighter or darker when a theme needs it.",
                    ACCENT_WIDTH,
                    |ui| {
                        // Right to left: the color comes first, Reset beside it.
                        let [r, g, b, _] = palette.accent.to_array();
                        let mut color = view.accent.unwrap_or([r, g, b]);
                        let picker = scroll_if_focused(ui.color_edit_button_srgb(&mut color))
                            .on_hover_text("Choose the accent color");
                        picker.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::WidgetType::ColorButton,
                                true,
                                "Accent color",
                            )
                        });
                        if picker.changed() {
                            actions.push(Action::SetAccent(Some(color)));
                        }
                        let reset = ui
                            .add_enabled(view.accent.is_some(), egui::Button::new("Reset"))
                            .on_hover_text("Go back to the theme's own accent color");
                        if super::clicked(&scroll_if_focused(reset)) {
                            actions.push(Action::SetAccent(None));
                        }
                    },
                );
                ui.add_space(8.0);
                setting_row(
                    ui,
                    "Color from album art",
                    "Use the current cover's color on pages and the player bar.",
                    COLOR_FROM_ART_WIDTH,
                    |ui| {
                        let mut on = view.color_from_art;
                        let toggle = scroll_if_focused(super::checkbox(ui, &mut on, ""))
                            .on_hover_text(
                                "Color pages and the player bar from the playing song's cover",
                            );
                        toggle.widget_info(|| {
                            egui::WidgetInfo::selected(
                                egui::WidgetType::Checkbox,
                                true,
                                view.color_from_art,
                                "Color from album art",
                            )
                        });
                        if super::clicked(&toggle) {
                            actions.push(Action::ToggleColorFromArt);
                        }
                    },
                );
                ui.add_space(8.0);
                let shortcut = if cfg!(target_os = "macos") {
                    "Cmd"
                } else {
                    "Ctrl"
                };
                setting_row(
                    ui,
                    "Interface zoom",
                    &format!(
                        "{shortcut}+Plus and {shortcut}+Minus work anywhere; {shortcut}+0 resets."
                    ),
                    ZOOM_CONTROLS_WIDTH,
                    |ui| {
                        // Right to left: the + button comes first.
                        let bigger = ui.add_enabled(
                            view.zoom < ZOOM_MAX - 0.001,
                            egui::Button::new("+").min_size(egui::vec2(28.0, 28.0)),
                        );
                        if super::clicked(&scroll_if_focused(bigger.on_hover_text("Zoom in"))) {
                            actions.push(Action::SetZoom(view.zoom + 0.1));
                        }
                        ui.label(format!("{:.0}%", view.zoom * 100.0));
                        let smaller = ui.add_enabled(
                            view.zoom > ZOOM_MIN + 0.001,
                            egui::Button::new("-").min_size(egui::vec2(28.0, 28.0)),
                        );
                        if super::clicked(&scroll_if_focused(smaller.on_hover_text("Zoom out"))) {
                            actions.push(Action::SetZoom(view.zoom - 0.1));
                        }
                    },
                );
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
                let shuffle_cb = scroll_if_focused(
                    super::checkbox(ui, &mut shuffle, "Shuffle")
                        .on_hover_text("Play new queues and up-next tracks in shuffled order"),
                );
                if super::clicked(&shuffle_cb) {
                    actions.push(Action::ToggleShuffle);
                }
                ui.add_space(4.0);
                let mut autoplay = view.autoplay;
                let autoplay_cb = scroll_if_focused(
                    super::checkbox(ui, &mut autoplay, "Autoplay")
                        .on_hover_text("Keep playing similar songs when the queue ends"),
                );
                if super::clicked(&autoplay_cb) {
                    actions.push(Action::ToggleAutoplay);
                }
                ui.add_space(4.0);
                let mut normalize = view.normalize_volume;
                let normalize_cb = scroll_if_focused(
                    super::checkbox(ui, &mut normalize, "Normalize volume")
                        .on_hover_text("Turn loud songs down to the same level as the rest"),
                );
                if super::clicked(&normalize_cb) {
                    actions.push(Action::ToggleNormalizeVolume);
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
                        let btn = scroll_if_focused(ui.add(
                            egui::Button::selectable(active, label)
                                .min_size(egui::vec2(0.0, 28.0)),
                        ));
                        if super::clicked(&btn) && mode != view.radio_mode {
                            actions.push(Action::SetRadioMode(mode));
                        }
                    }
                });
                ui.add_space(2.0);
                ui.label(RichText::new(view.radio_mode.description()).weak().small());
                ui.add_space(10.0);
                setting_row(
                    ui,
                    "Audio output",
                    "Speakers or headphones to play through. If they disconnect, the system default takes over.",
                    OUTPUT_MENU_WIDTH,
                    |ui| output_menu(ui, view.output, view.outputs, actions),
                );
                ui.add_space(10.0);
                coming_soon_row(ui, "Crossfade", "Blend the end of a song into the next.");
            });

            ui.add_space(12.0);

            section_card(ui, palette, "Equalizer", |ui| {
                equalizer(ui, palette, view.equalizer, actions);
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
                        if matches!(premium, PremiumStatus::Free | PremiumStatus::Failed(_)) {
                            let recheck = scroll_if_focused(ui.button("Recheck Premium status"));
                            if super::clicked(&recheck) {
                                actions.push(Action::RetryPremiumCheck);
                            }
                        }
                        let sign_out = scroll_if_focused(ui.button("Sign out"));
                        if super::clicked(&sign_out) {
                            actions.push(Action::SignOut);
                        }
                    }
                    AuthStatus::CheckFailed(_) => {
                        let retry = scroll_if_focused(ui.button("Retry sign-in"));
                        if super::clicked(&retry) {
                            actions.push(Action::RetryAuthCheck);
                        }
                    }
                    AuthStatus::SignedOut | AuthStatus::Failed(_) => {
                        let btn = egui::Button::new(
                            RichText::new("Sign in").color(palette.on_accent),
                        )
                        .fill(palette.accent);
                        let resp = scroll_if_focused(ui.add(btn));
                        if super::clicked(&resp) {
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
                    Some(sha) => format!("YumuZip v{CURRENT_VERSION} ({})", short_commit(sha)),
                    None => format!("YumuZip v{CURRENT_VERSION}"),
                };
                let status_suffix = match view.update {
                    UpdateStatus::UpToDate | UpdateStatus::AheadOfStable(_) => " · Up to date",
                    UpdateStatus::Checking { manual: true } => " · Checking…",
                    UpdateStatus::Available(_) => " · Update available",
                    UpdateStatus::Downloading { .. } => " · Downloading update",
                    UpdateStatus::Ready { .. } => " · Update ready",
                    UpdateStatus::Restarting(_) => " · Restarting…",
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
                        // Fixed while an update downloads or installs.
                        let btn = scroll_if_focused(ui.add_enabled(
                            !view.update.installing(),
                            egui::Button::selectable(active, label)
                                .min_size(egui::vec2(0.0, 28.0)),
                        ));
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
                if let UpdateStatus::AheadOfStable(latest) = view.update {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!(
                            "v{CURRENT_VERSION} is newer than the latest Stable release \
                             (v{latest}). Stable updates start again with the first Stable \
                             release newer than v{CURRENT_VERSION}."
                        ))
                        .weak()
                        .small(),
                    );
                }
                if let UpdateStatus::Failed(why) | UpdateStatus::InstallFailed { why, .. } =
                    view.update
                {
                    ui.add_space(6.0);
                    ui.colored_label(ui.visuals().error_fg_color, why);
                }
                ui.add_space(8.0);
                let update_ctrl_id_key = egui::Id::new("settings_page_update_ctrl_ids");
                let prev_update_ids = ui
                    .data(|d| d.get_temp::<[Option<egui::Id>; 2]>(update_ctrl_id_key))
                    .unwrap_or([None, None]);
                let focused_id = ui.memory(|m| m.focused());
                let prev_update_focused = focused_id
                    .is_some_and(|fid| prev_update_ids.iter().flatten().any(|id| *id == fid));
                // Keeps keyboard focus on the update control when it changes
                // from one state's button to the next.
                let follow_focus = |button: &egui::Response| {
                    if prev_update_focused && focused_id != Some(button.id) {
                        button.request_focus();
                        button.scroll_to_me(None);
                    }
                };
                let active_update_ids = ui
                    .horizontal_wrapped(|ui| match view.update {
                        UpdateStatus::Available(release) => {
                            let btn = scroll_if_focused(
                                ui.scope_builder(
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
                                .inner,
                            );
                            let recheck = scroll_if_focused(
                                ui.scope_builder(
                                    egui::UiBuilder::new().id_salt("settings_page_recheck_updates"),
                                    |ui| {
                                        ui.add(
                                            egui::Button::new("Check again")
                                                .min_size(egui::vec2(0.0, 28.0)),
                                        )
                                    },
                                )
                                .inner,
                            );
                            if prev_update_focused
                                && focused_id != Some(btn.id)
                                && focused_id != Some(recheck.id)
                            {
                                btn.request_focus();
                                btn.scroll_to_me(None);
                            }
                            if super::sidebar::update_button_clicked(&btn) {
                                if release.installable {
                                    actions.push(Action::InstallUpdate);
                                } else {
                                    ui.ctx().open_url(egui::OpenUrl::new_tab(&release.url));
                                }
                            }
                            if super::sidebar::update_button_clicked(&recheck) {
                                actions.push(Action::CheckForUpdates);
                            }
                            [Some(btn.id), Some(recheck.id)]
                        }
                        UpdateStatus::Downloading { release, progress } => {
                            let label = match progress.and_then(|p| Some((p.done, p.total?))) {
                                Some((done, total)) if total > 0 => format!(
                                    "Downloading v{}… {}%",
                                    release.version,
                                    done.saturating_mul(100) / total
                                ),
                                _ => format!("Downloading v{}…", release.version),
                            };
                            let busy = update_button(
                                ui,
                                "settings_page_update_downloading",
                                egui::Button::new(RichText::new(label).weak()),
                            );
                            follow_focus(&busy);
                            let _ = super::clicked(&busy);
                            [Some(busy.id), None]
                        }
                        UpdateStatus::Ready { release, .. } => {
                            let restart = update_button(
                                ui,
                                "settings_page_update_restart",
                                egui::Button::new(
                                    RichText::new(format!("Restart to update to v{}", release.version))
                                        .color(palette.on_accent),
                                )
                                .fill(palette.accent),
                            );
                            follow_focus(&restart);
                            if super::sidebar::update_button_clicked(&restart) {
                                actions.push(Action::RestartToUpdate);
                            }
                            [Some(restart.id), None]
                        }
                        UpdateStatus::Restarting(_) => {
                            let busy = update_button(
                                ui,
                                "settings_page_update_restarting",
                                egui::Button::new(RichText::new("Restarting…").weak()),
                            );
                            follow_focus(&busy);
                            let _ = super::clicked(&busy);
                            [Some(busy.id), None]
                        }
                        UpdateStatus::InstallFailed { release, .. } => {
                            let retry = update_button(
                                ui,
                                "settings_page_update_retry",
                                egui::Button::new("Try again"),
                            );
                            let page = update_button(
                                ui,
                                "settings_page_update_page",
                                egui::Button::new("Download from GitHub"),
                            );
                            if prev_update_focused
                                && focused_id != Some(retry.id)
                                && focused_id != Some(page.id)
                            {
                                retry.request_focus();
                                retry.scroll_to_me(None);
                            }
                            if super::sidebar::update_button_clicked(&retry) {
                                actions.push(Action::InstallUpdate);
                            }
                            if super::sidebar::update_button_clicked(&page) {
                                ui.ctx().open_url(egui::OpenUrl::new_tab(&release.url));
                            }
                            [Some(retry.id), Some(page.id)]
                        }
                        UpdateStatus::Checking { manual: true } => {
                            let checking = scroll_if_focused(
                                ui.scope_builder(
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
                                .inner,
                            );
                            if prev_update_focused && focused_id != Some(checking.id) {
                                checking.request_focus();
                                checking.scroll_to_me(None);
                            }
                            let _ = super::clicked(&checking);
                            [Some(checking.id), None]
                        }
                        UpdateStatus::Idle
                        | UpdateStatus::Checking { manual: false }
                        | UpdateStatus::UpToDate
                        | UpdateStatus::AheadOfStable(_)
                        | UpdateStatus::Failed(_) => {
                            let check = scroll_if_focused(
                                ui.scope_builder(
                                    egui::UiBuilder::new().id_salt("settings_page_check_updates"),
                                    |ui| {
                                        ui.add(
                                            egui::Button::new("Check for updates")
                                                .min_size(egui::vec2(0.0, 28.0)),
                                        )
                                    },
                                )
                                .inner,
                            );
                            if prev_update_focused && focused_id != Some(check.id) {
                                check.request_focus();
                                check.scroll_to_me(None);
                            }
                            if super::sidebar::update_button_clicked(&check) {
                                actions.push(Action::CheckForUpdates);
                            }
                            [Some(check.id), None]
                        }
                    })
                    .inner;
                ui.data_mut(|d| d.insert_temp(update_ctrl_id_key, active_update_ids));
            });

            ui.add_space(12.0);

            section_card(ui, palette, "Keyboard shortcuts", |ui| {
                shortcuts(ui);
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
                    let github = scroll_if_focused(ui.button("GitHub"));
                    if super::clicked(&github) {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(REPO_URL));
                    }
                    let bug = scroll_if_focused(ui.button("Report a bug"));
                    if super::clicked(&bug) {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(BUG_REPORT_URL));
                    }
                    let feature = scroll_if_focused(ui.button("Request a feature"));
                    if super::clicked(&feature) {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(FEATURE_REQUEST_URL));
                    }
                });
            });

            ui.add_space(16.0);
        });
}

fn scroll_if_focused(response: egui::Response) -> egui::Response {
    if response.gained_focus() {
        response.scroll_to_me(None);
    }
    response
}

/// The theme menu's width, and the room set aside for it.
const THEME_MENU_WIDTH: f32 = 200.0;
/// Room for the accent color button and Reset.
const ACCENT_WIDTH: f32 = 130.0;
/// The audio output menu's width.
const OUTPUT_MENU_WIDTH: f32 = 200.0;
const SYSTEM_DEFAULT: &str = "System default";
/// Room for the Color from album art checkbox.
const COLOR_FROM_ART_WIDTH: f32 = 24.0;
/// The equalizer preset menu's width.
const PRESET_MENU_WIDTH: f32 = 140.0;
/// How tall each equalizer band's slider is.
const EQ_SLIDER_HEIGHT: f32 = 120.0;
/// Room for the zoom row's -, percentage and + controls.
const ZOOM_CONTROLS_WIDTH: f32 = 120.0;

/// One setting: its name and description on the left, its control on the
/// right. The control's width is set aside first, so the description wraps
/// instead of pushing it out of the pane; a pane too narrow for both puts
/// the control under the text.
fn setting_row(
    ui: &mut egui::Ui,
    title: &str,
    description: &str,
    control_width: f32,
    control: impl FnOnce(&mut egui::Ui),
) {
    const MIN_TEXT: f32 = 140.0;
    let text = |ui: &mut egui::Ui| {
        ui.add(egui::Label::new(RichText::new(title).strong()).wrap());
        ui.add(egui::Label::new(RichText::new(description).weak().small()).wrap());
    };
    // The same id in both layouts, so a focused control keeps its focus
    // when the window is resized across the threshold.
    let control_id = ui.id().with(("setting_control", title));
    let control = |ui: &mut egui::Ui| {
        ui.scope_builder(egui::UiBuilder::new().id(control_id), control);
    };
    let gap = ui.spacing().item_spacing.x * 2.0;
    let text_width = ui.available_width() - control_width - gap;
    if text_width < MIN_TEXT {
        text(ui);
        ui.allocate_ui_with_layout(
            egui::vec2(control_width, 0.0),
            egui::Layout::right_to_left(egui::Align::Center),
            control,
        );
        return;
    }
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.set_width(text_width);
            text(ui);
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), control);
    });
}

/// One of the Updates card's buttons, under its own id so a state change
/// never reuses another state's id.
fn update_button(ui: &mut egui::Ui, id_salt: &str, button: egui::Button) -> egui::Response {
    scroll_if_focused(
        ui.scope_builder(egui::UiBuilder::new().id_salt(id_salt), |ui| {
            ui.add(button.min_size(egui::vec2(0.0, 28.0)))
        })
        .inner,
    )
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
            // An unticked checkbox is filled like the card it sits on; the
            // track color keeps its box in sight.
            ui.visuals_mut().widgets.inactive.bg_fill = palette.track;
            add_contents(ui);
        });
}

/// The list of keyboard shortcuts, with Cmd or Ctrl as on this computer.
fn shortcuts(ui: &mut egui::Ui) {
    ui.label(
        RichText::new(
            "Single keys work while you aren't typing in a field. Those marked * also need \
             no button or slider selected: click an empty spot first.",
        )
        .weak()
        .small(),
    );
    ui.add_space(6.0);
    let modifier = if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    };
    egui::Grid::new("settings_shortcuts")
        .num_columns(2)
        .spacing([24.0, 6.0])
        .show(ui, |ui| {
            for (keys, what) in super::keys::SHORTCUTS {
                ui.label(RichText::new(keys.replace("{mod}", modifier)).monospace());
                ui.label(*what);
                ui.end_row();
            }
        });
}

/// The equalizer's switch, presets and ten band sliders.
fn equalizer(ui: &mut egui::Ui, palette: &Palette, eq: EqSettings, actions: &mut Vec<Action>) {
    setting_row(
        ui,
        "Equalizer",
        "Shape the sound. Boosting a band turns the rest down a little so songs don't distort.",
        PRESET_MENU_WIDTH + 40.0,
        |ui| {
            let mut on = eq.enabled;
            let toggle = scroll_if_focused(super::checkbox(ui, &mut on, ""))
                .on_hover_text("Turn the equalizer on or off");
            toggle.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::WidgetType::Checkbox,
                    true,
                    eq.enabled,
                    "Equalizer",
                )
            });
            if super::clicked(&toggle) {
                actions.push(Action::SetEqualizer(EqSettings {
                    enabled: !eq.enabled,
                    ..eq
                }));
            }
            let preset = Preset::matching(&eq.gains);
            let current = preset.map_or("Custom", Preset::label);
            ui.add_enabled_ui(eq.enabled, |ui| {
                let combo = egui::ComboBox::from_id_salt("settings_eq_preset")
                    .selected_text(current)
                    .width(PRESET_MENU_WIDTH)
                    .show_ui(ui, |ui| {
                        for choice in Preset::ALL {
                            let item = ui.selectable_label(preset == Some(choice), choice.label());
                            if super::clicked(&item) && preset != Some(choice) {
                                actions.push(Action::SetEqualizer(EqSettings {
                                    gains: choice.gains(),
                                    ..eq
                                }));
                            }
                        }
                    });
                combo.response.widget_info(|| {
                    let mut info = egui::WidgetInfo::labeled(
                        egui::WidgetType::ComboBox,
                        eq.enabled,
                        "Equalizer preset",
                    );
                    info.current_text_value = Some(current.to_owned());
                    info
                });
                scroll_if_focused(combo.response);
            });
        },
    );
    ui.add_space(12.0);
    ui.add_enabled_ui(eq.enabled, |ui| {
        ui.spacing_mut().slider_width = EQ_SLIDER_HEIGHT;
        // The rail is drawn in the resting widget color, which is the card's
        // own; the player bar's track color shows where it runs.
        ui.visuals_mut().widgets.inactive.bg_fill = palette.track;
        ui.columns(BAND_LABELS.len(), |columns| {
            for (band, ui) in columns.iter_mut().enumerate() {
                ui.vertical_centered(|ui| {
                    let mut gain = eq.gains[band];
                    ui.label(RichText::new(format!("{gain:+.0}")).weak().small());
                    let slider = egui::Slider::new(&mut gain, -MAX_GAIN_DB..=MAX_GAIN_DB)
                        .vertical()
                        .step_by(1.0)
                        .show_value(false);
                    // A slider lays itself out left to right, so it gets a
                    // box its own width to sit in the middle of the column.
                    let size = egui::vec2(ui.spacing().interact_size.y, EQ_SLIDER_HEIGHT);
                    let response = ui
                        .allocate_ui_with_layout(
                            size,
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| ui.add(slider),
                        )
                        .inner;
                    let response = scroll_if_focused(response)
                        .on_hover_text(format!("{}: {gain:+.0} dB", band_name(band, "Hz", "kHz")));
                    response.widget_info(|| {
                        egui::WidgetInfo::slider(
                            eq.enabled,
                            f64::from(gain),
                            band_name(band, "hertz", "kilohertz"),
                        )
                    });
                    if response.changed() {
                        let mut gains = eq.gains;
                        gains[band] = gain;
                        actions.push(Action::SetEqualizer(EqSettings { gains, ..eq }));
                    }
                    ui.label(RichText::new(BAND_LABELS[band]).small());
                });
            }
        });
    });
}

/// A band's frequency spelled out, such as "125 Hz" or "1 kHz".
fn band_name(band: usize, hz: &str, khz: &str) -> String {
    let freq = BANDS[band];
    if freq >= 1000.0 {
        format!("{} {khz}", freq / 1000.0)
    } else {
        format!("{freq} {hz}")
    }
}

/// Picks the speakers or headphones. Opening it looks up what is connected.
fn output_menu(
    ui: &mut egui::Ui,
    chosen: Option<&OutputDevice>,
    connected: Option<&[OutputDevice]>,
    actions: &mut Vec<Action>,
) {
    let current = chosen.map_or(SYSTEM_DEFAULT, |output| output.name.as_str());
    let combo = egui::ComboBox::from_id_salt("settings_output")
        .selected_text(current)
        .width(OUTPUT_MENU_WIDTH)
        .truncate()
        .show_ui(ui, |ui| {
            let item = ui.selectable_label(chosen.is_none(), SYSTEM_DEFAULT);
            if super::clicked(&item) {
                actions.push(Action::SetOutput(None));
            }
            if let Some(output) = chosen
                && let Some(connected) = connected
                && !connected.iter().any(|other| other.id == output.id)
            {
                let _ = ui.selectable_label(true, format!("{} (not connected)", output.name));
            }
            for output in connected.unwrap_or_default() {
                let active = chosen.is_some_and(|chosen| chosen.id == output.id);
                if super::clicked(&ui.selectable_label(active, &output.name)) {
                    actions.push(Action::SetOutput(Some(output.clone())));
                }
            }
        });
    if super::clicked(&combo.response) {
        actions.push(Action::ListOutputs);
    }
    combo.response.widget_info(|| {
        let mut info = egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, true, "Audio output");
        info.current_text_value = Some(current.to_owned());
        info
    });
    scroll_if_focused(combo.response);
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

#[cfg(test)]
mod tests {
    use super::band_name;

    #[test]
    fn band_names_spell_out_the_frequency() {
        assert_eq!(band_name(0, "Hz", "kHz"), "32 Hz");
        assert_eq!(band_name(5, "hertz", "kilohertz"), "1 kilohertz");
        assert_eq!(band_name(9, "Hz", "kHz"), "16 kHz");
    }
}
