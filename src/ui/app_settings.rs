use std::sync::Arc;

use egui::{Align2, RichText};

use crate::app::App;
use crate::theme;

use super::common::{card_header, card_header_plain, dialog_auto_focus, help_text};

fn shorten_update_notes(notes: &str) -> String {
    let cleaned = notes.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.chars().count() <= 220 {
        cleaned
    } else {
        format!("{}...", cleaned.chars().take(219).collect::<String>())
    }
}

/// One grouped heading in the app settings. Cards stay dense and flat; the
/// heading only separates related cards so the page is easy to scan.
fn section_title(ui: &mut egui::Ui, title: &str) {
    ui.label(
        RichText::new(title.to_uppercase())
            .size(10.5)
            .strong()
            .color(theme::accent()),
    );
    ui.add_space(1.0);
}

fn idle_lock_label(minutes: u32) -> String {
    match minutes {
        0 => "Off".to_string(),
        1 => "After 1 minute".to_string(),
        60 => "After 1 hour".to_string(),
        120 => "After 2 hours".to_string(),
        other => format!("After {other} minutes"),
    }
}

impl App {
    /// App-level settings for Crafthost itself. The global top bar opens this
    /// window on every screen, so a manual update check never depends on
    /// selecting or configuring a Minecraft server.
    pub fn app_settings_dialog(&mut self, ctx: &egui::Context) {
        if !self.update.settings_open {
            return;
        }
        let mut close = false;
        let mut open_whats_new = false;
        egui::Window::new("Crafthost settings")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 660.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 640.0));
                let intro = format!(
                    "Settings for the whole app, not for one server. Changes are kept on this {}.",
                    if cfg!(target_os = "android") {
                        "device"
                    } else {
                        "computer"
                    }
                );
                let mut whats_new = |ui: &mut egui::Ui| {
                    // The notes stay one click away after the startup panel.
                    if theme::chip_button(ui, "What's new").clicked() {
                        open_whats_new = true;
                    }
                };
                if theme::is_mobile(ctx) {
                    ui.label(RichText::new(&intro).size(10.5).color(theme::muted()));
                    whats_new(ui);
                } else {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(&intro).size(10.5).color(theme::muted()));
                        whats_new(ui);
                    });
                }
                ui.add_space(6.0);
                theme::scroll_area(
                    ui,
                    egui::ScrollArea::vertical()
                        .max_height(430.0)
                        .auto_shrink([false, true]),
                    |ui| {
                        let android = cfg!(target_os = "android");
                        let mut first = true;
                        let mut gap = |ui: &mut egui::Ui| {
                            if !first {
                                ui.add_space(8.0);
                            }
                            first = false;
                        };
                        gap(ui);
                        section_title(ui, "General");
                        self.anonymous_usage_card(ui);
                        gap(ui);
                        self.notifications_card(ui);
                        gap(ui);
                        self.discord_bot_card(ui);
                        gap(ui);
                        self.java_cleanup_card(ui);
                        if !android {
                            gap(ui);
                            self.startup_card(ui);
                            gap(ui);
                            self.test_client_card(ui);
                            gap(ui);
                            self.command_line_card(ui);
                        }
                        gap(ui);
                        section_title(ui, "Appearance");
                        self.appearance_card(ui);
                        gap(ui);
                        section_title(ui, "Updates");
                        self.update_card(ui);
                        gap(ui);
                        self.features_card(ui);
                        if !android {
                            gap(ui);
                            self.installation_card(ui);
                        }
                        gap(ui);
                        section_title(ui, "Content");
                        self.content_card(ui);
                        gap(ui);
                        section_title(ui, "Devices & downloads");
                        self.downloads_card(ui);
                        gap(ui);
                        // One networking section: connecting this device as a
                        // node and the node list stay together instead of two
                        // separate headings one after the other.
                        section_title(ui, "Network & nodes");
                        self.node_connect_card(ui);
                        // The 0.5.0 node overview belongs to every platform; on
                        // Android and phones it renders as full-width cards.
                        gap(ui);
                        self.nodes_card(ui);
                        gap(ui);
                        section_title(ui, "Account & access");
                        self.accounts_card(ui);
                        gap(ui);
                        self.curseforge_card(ui);
                        gap(ui);
                        section_title(ui, "Feedback");
                        self.feedback_card(ui);
                        gap(ui);
                        section_title(ui, "About & version");
                        about_card(ui);
                        if cfg!(windows) {
                            gap(ui);
                            self.defender_card(ui);
                        }
                    },
                );
                ui.add_space(8.0);
                let response = theme::ghost_button(ui, "Close");
                dialog_auto_focus(ctx, "app-settings-close", &response);
                if response.clicked() {
                    close = true;
                }
            });
        if close {
            self.update.settings_open = false;
        }
        if open_whats_new {
            self.open_whats_new();
        }
    }

    /// Collects background Defender checks and add attempts. It never starts
    /// an action; only the explicit Add exclusion button does that.
    fn defender_poll(&mut self) {
        if let Some(result) = self.defender_check.take() {
            self.defender_checked = true;
            match result {
                Ok(found) => {
                    self.defender_exclusion = Some(found);
                    self.defender_check_error = None;
                }
                Err(error) => {
                    self.defender_exclusion = None;
                    self.defender_check_error = Some(error);
                }
            }
        }
        if let Some(result) = self.defender_add.take() {
            match result {
                Ok(Ok(())) => {
                    self.defender_checked = true;
                    self.defender_exclusion = Some(true);
                    self.defender_check_error = None;
                    self.defender_error = None;
                    self.defender_confirm_open = false;
                    self.toast(
                        "Windows Defender exclusion added for the Crafthost folder. Get-MpPreference confirmed it.",
                        false,
                    );
                }
                Ok(Err(error)) => {
                    self.defender_checked = true;
                    self.defender_exclusion = Some(false);
                    self.defender_error = Some(error);
                }
                Err(error) => {
                    self.defender_error = Some(error);
                }
            }
        }
    }

    /// Windows Defender false positive card. It only opens the confirmation
    /// dialog; no Windows change happens until Add exclusion is clicked there.
    fn defender_card(&mut self, ui: &mut egui::Ui) {
        self.defender_poll();
        let Some(folder) = crate::firewall::app_folder() else {
            return;
        };
        if !self.defender_checked && !self.defender_check.running() {
            let path = folder.clone();
            let checker = Arc::clone(&self.defender_checker);
            self.defender_check.spawn(move || checker(&path));
        }
        let mut open = false;
        let mut recheck = false;
        let status = self.defender_exclusion;
        let check_error = self.defender_check_error.clone();
        let last_error = self.defender_error.clone();
        let running = self.defender_add.running();
        let checking = self.defender_check.running() || running;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "Windows Defender false positive",
                "Fix a false Trojan warning with one folder exclusion",
                |ui| {
                    if !checking && theme::ghost_button(ui, "Check again").clicked() {
                        recheck = true;
                    }
                },
            );
            ui.label(
                RichText::new(crate::firewall::defender_explanation(&folder))
                    .size(10.5)
                    .color(theme::muted()),
            );
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| match status {
                Some(true) => {
                    theme::chip(ui, "Exclusion active", theme::accent());
                }
                Some(false) => {
                    theme::chip(ui, "Not added", theme::muted());
                    if running {
                        ui.spinner();
                        ui.label(
                            RichText::new("Waiting for administrator approval...")
                                .size(10.5)
                                .color(theme::muted()),
                        );
                    } else if theme::primary_button(ui, "Fix Defender warning").clicked() {
                        open = true;
                    }
                }
                None => {
                    if let Some(error) = &check_error {
                        ui.label(
                            RichText::new(format!("Could not check Windows Defender: {error}"))
                                .size(10.5)
                                .color(theme::red()),
                        );
                    } else {
                        ui.spinner();
                        ui.label(
                            RichText::new("Checking Windows Defender...")
                                .size(10.5)
                                .color(theme::muted()),
                        );
                    }
                }
            });
            if let Some(error) = &last_error {
                ui.add_space(2.0);
                ui.label(
                    RichText::new(format!("The last Defender attempt failed: {error}"))
                        .size(10.5)
                        .color(theme::red()),
                );
            }
            help_text(
                ui,
                "Fix Defender warning explains the change and asks you to confirm first. It adds only one exclusion for this Crafthost folder. Windows then shows a UAC prompt; nothing changes if you cancel.",
            );
        });
        if recheck {
            self.defender_checked = false;
            self.defender_exclusion = None;
            self.defender_check_error = None;
            self.defender_error = None;
        }
        if open {
            self.defender_confirm_open = true;
            self.defender_error = None;
        }
    }

    /// Confirmation window for the Defender exclusion. It explains the exact
    /// change and the UAC prompt before the Add exclusion button can start
    /// PowerShell. Cancel never calls the helper.
    pub fn defender_confirm_dialog(&mut self, ctx: &egui::Context) {
        self.defender_poll();
        if !self.defender_confirm_open {
            return;
        }
        let Some(folder) = crate::firewall::app_folder() else {
            self.defender_confirm_open = false;
            return;
        };
        let running = self.defender_add.running();
        let error = self.defender_error.clone();
        let command = crate::firewall::defender_fallback_command(&folder);
        let mut confirm = false;
        let mut cancel = false;
        let mut copy = false;
        egui::Window::new("Fix Windows Defender warning")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 600.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 580.0));
                ui.label(
                    RichText::new("Stop the false Trojan warning")
                        .size(14.0)
                        .strong()
                        .color(theme::text_strong()),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(crate::firewall::defender_explanation(&folder))
                        .size(11.0)
                        .color(theme::muted()),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new("What happens when you click Add exclusion")
                        .size(11.5)
                        .strong()
                        .color(theme::text_strong()),
                );
                ui.label(
                    RichText::new(
                        "Crafthost starts PowerShell with administrator rights and runs Add-MpPreference -ExclusionPath for this folder only. Windows will now show a User Account Control (UAC) confirmation window. Click Yes in that window to allow the change. If you click Cancel here, close the UAC window, or your account cannot approve it, nothing changes.",
                    )
                    .size(11.0)
                    .color(theme::muted()),
                );
                ui.add_space(8.0);
                if running {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new("Waiting for administrator approval in the UAC window...")
                                .size(11.0)
                                .color(theme::muted()),
                        );
                    });
                } else {
                    ui.horizontal(|ui| {
                        let response = theme::primary_button(ui, "Add exclusion");
                        dialog_auto_focus(ctx, "defender-add", &response);
                        if response.clicked() {
                            confirm = true;
                        }
                        if theme::ghost_button(ui, "Cancel").clicked() {
                            cancel = true;
                        }
                    });
                }
                if let Some(error) = &error {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!("The Defender exclusion was not added: {error}"))
                            .size(11.0)
                            .color(theme::red()),
                    );
                }
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Manual fallback")
                        .size(11.5)
                        .strong()
                        .color(theme::text_strong()),
                );
                ui.label(
                    RichText::new(
                        "If the automatic way fails, open PowerShell as administrator (right-click Start, then Terminal (Admin) or Windows PowerShell (Admin)) and run this exact command:",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(&command)
                                .monospace()
                                .size(10.0)
                                .color(theme::text()),
                        )
                        .selectable(true),
                    );
                    if theme::ghost_button(ui, "Copy command").clicked() {
                        copy = true;
                    }
                });
            });
        if copy {
            self.ctx.copy_text(command);
            self.toast("Copied the Defender fallback command.", false);
        }
        if confirm {
            let adder = Arc::clone(&self.defender_adder);
            let path = folder.clone();
            self.defender_add.spawn(move || Ok(adder(&path)));
            self.defender_error = None;
        }
        if cancel {
            self.defender_confirm_open = false;
            self.defender_error = None;
        }
    }

    /// Start chooser preference and the remembered mode used when the
    /// chooser is switched off.
    fn startup_card(&mut self, ui: &mut egui::Ui) {
        let mut ask = self.cfg.ask_on_start.0;
        let mut mode = if self.cfg.start_mode.is_empty() {
            "desktop".to_string()
        } else {
            self.cfg.start_mode.clone()
        };
        let mut changed = false;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header_plain(
                ui,
                "Startup",
                "What the desktop app shows when it opens",
            );
            changed |= ui
                .checkbox(&mut ask, "Ask what to use at startup")
                .changed();
            help_text(
                ui,
                "When on, Crafthost asks which mode to use at each launch. When off, it opens the remembered choice directly.",
            );
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                let label = ui.label(
                    RichText::new("Remembered choice")
                        .size(10.5)
                        .color(theme::muted()),
                );
                theme::combo_box(
                    ui,
                    egui::ComboBox::from_id_salt("start-mode")
                        .selected_text(crate::ui::hub::start_mode_name(&mode))
                        .width(190.0),
                    |ui| {
                        for (value, text) in [
                            ("desktop", "Desktop servers"),
                            ("panel", "Web panel"),
                            ("cli", "CLI"),
                        ] {
                            if ui
                                .selectable_value(&mut mode, value.to_string(), text)
                                .clicked()
                            {
                                changed = true;
                            }
                        }
                    },
                )
                .response
                .labelled_by(label.id);
            });
            help_text(
                ui,
                "Used when the start question is off. The start screen's \"Don't ask again\" checkbox turns the question off and saves that mode too.",
            );
        });
        if changed {
            self.cfg.ask_on_start = crate::model::AskOnStart(ask);
            self.cfg.start_mode = mode;
            self.cfg.save();
        }
    }

    /// App-wide colour scheme. Both schemes use the same layout and widget
    /// sizes; only the palette table changes, for the desktop and terminal UI.
    fn appearance_card(&mut self, ui: &mut egui::Ui) {
        let today = theme::today();
        let automatic = self.cfg.auto_themes.0;
        let state = theme::resolve_theme(
            self.cfg.color_scheme,
            automatic,
            &self.cfg.disabled_auto_themes,
        );
        let forced = state.active.filter(|active| active.forced);
        let mut picked: Option<theme::ColorScheme> = None;
        let mut enable_automatic = false;
        let mut auto_switch = automatic;
        let mut auto_switch_changed = false;
        let mut theme_toggle: Option<(theme::ColorScheme, bool)> = None;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header_plain(
                ui,
                "Appearance",
                "Colour scheme for the app, Android and web panel",
            );
            if let Some(active) = forced {
                ui.label(
                    RichText::new(active.active_sentence())
                        .size(11.5)
                        .color(theme::text_strong()),
                );
                help_text(
                    ui,
                    "This theme is fixed for its period and cannot be turned off. The choices below are saved and apply again after the period.",
                );
            } else if let Some(active) = state.active {
                ui.label(
                    RichText::new(active.active_sentence())
                        .size(11.5)
                        .color(theme::text_strong()),
                );
                help_text(
                    ui,
                    "This automatic theme can be turned off or replaced with your own colour scheme. Your choice is saved.",
                );
            } else if let Some(disabled) = state.disabled {
                ui.label(
                    RichText::new(format!("{} is turned off for its period.", disabled.label()))
                        .size(11.5)
                        .color(theme::text_strong()),
                );
                if automatic
                    && theme::ghost_button(ui, &format!("Use {}", disabled.label())).clicked()
                {
                    enable_automatic = true;
                }
            } else {
                help_text(
                    ui,
                    "Amber: warm dark grey surfaces with amber highlights. Classic: neutral grey surfaces with green highlights. Both keep the same layout.",
                );
            }
            ui.add_space(4.0);
            if let Some(active) = forced {
                help_text(
                    ui,
                    &format!(
                        "Saved colour scheme for after {}: choose Amber or Classic below.",
                        active.label()
                    ),
                );
            }
            ui.horizontal_wrapped(|ui| {
                for scheme in theme::ColorScheme::ALL {
                    let selected = scheme == state.configured
                        && (state.active.is_none() || forced.is_some());
                    let response = if selected {
                        theme::primary_button(ui, scheme.label())
                    } else {
                        theme::ghost_button(ui, scheme.label())
                    };
                    if response.clicked() {
                        picked = Some(scheme);
                    }
                }
            });
            ui.add_space(4.0);
            auto_switch_changed = ui
                .checkbox(&mut auto_switch, "Automatic themes")
                .on_hover_text(
                    "On: seasonal themes switch on by date. Off: only your saved colour scheme shows; winter from 24 December to 5 January stays fixed.",
                )
                .changed();
            if !auto_switch {
                help_text(
                    ui,
                    "Automatic themes are off. Only your saved colour scheme shows. Winter from 24 December to 5 January still applies and cannot be turned off.",
                );
            }
            ui.add_enabled_ui(auto_switch, |ui| {
                for spec in theme::optional_themes() {
                    let mut enabled = !self.cfg.disabled_auto_themes.contains(&spec.scheme);
                    ui.horizontal_wrapped(|ui| {
                        let response = ui
                            .checkbox(&mut enabled, spec.label())
                            .on_hover_text(spec.period.schedule_text());
                        ui.label(
                            RichText::new(spec.period.schedule_text())
                                .size(10.0)
                                .color(theme::muted()),
                        );
                        if response.changed() {
                            theme_toggle = Some((spec.scheme, enabled));
                        }
                    });
                }
            });
            help_text(
                ui,
                &format!("Automatic themes: {}.", theme::automatic_schedule_text()),
            );
        });
        let mut changed = false;
        if let Some(scheme) = picked {
            self.cfg.color_scheme = scheme;
            for active in theme::active_optional_themes(today) {
                if !self.cfg.disabled_auto_themes.contains(&active.scheme) {
                    self.cfg.disabled_auto_themes.push(active.scheme);
                }
            }
            changed = true;
        }
        if enable_automatic {
            for active in theme::active_optional_themes(today) {
                self.cfg
                    .disabled_auto_themes
                    .retain(|scheme| *scheme != active.scheme);
            }
            changed = true;
        }
        if auto_switch_changed {
            self.cfg.auto_themes = crate::model::AutoThemes(auto_switch);
            changed = true;
        }
        if let Some((scheme, enabled)) = theme_toggle {
            if enabled {
                self.cfg.disabled_auto_themes.retain(|item| *item != scheme);
            } else if !self.cfg.disabled_auto_themes.contains(&scheme) {
                self.cfg.disabled_auto_themes.push(scheme);
            }
            changed = true;
        }
        if changed {
            self.cfg.save();
            let effective = theme::effective_theme(
                self.cfg.color_scheme,
                self.cfg.auto_themes.0,
                &self.cfg.disabled_auto_themes,
            );
            theme::set_scheme(effective);
            theme::install(ui.ctx());
            ui.ctx().request_repaint();
        }
    }

    /// Signed-in local account, entry to the user and sharing window, and the
    /// audit table. The session is local to this computer.
    fn accounts_card(&mut self, ui: &mut egui::Ui) {
        let user = self.current_user().cloned();
        let mut open_users = false;
        let mut open_audit = false;
        let mut sign_out = false;
        let mut lock_minutes = self.cfg.idle_lock_minutes;
        let lock_before = lock_minutes;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "Users & access",
                "Local accounts, server sharing and the audit log",
                |ui| {
                    if theme::ghost_button(ui, "Open audit log").clicked() {
                        open_audit = true;
                    }
                    if theme::primary_button(ui, "Open Users & access").clicked() {
                        open_users = true;
                    }
                },
            );
            if let Some(user) = &user {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("Signed in as")
                            .size(11.0)
                            .color(theme::muted()),
                    );
                    ui.label(
                        RichText::new(&user.username)
                            .size(11.5)
                            .strong()
                            .color(theme::text_strong()),
                    );
                    theme::chip(
                        ui,
                        user.role.label(),
                        if user.role == crate::users::Role::Owner {
                            theme::accent()
                        } else {
                            theme::muted()
                        },
                    );
                    if !user.has_password() {
                        ui.label(
                            RichText::new("No password set yet. This local owner signs in automatically.")
                                .size(10.5)
                                .color(theme::accent()),
                        );
                    }
                });
                ui.label(
                    RichText::new(
                        "Accounts, server sharing and the audit log stay on this computer. Passwords use Argon2id. The Owner role manages every user and server; other accounts see servers they own or that are shared with them.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
                help_text(
                    ui,
                    "Open Users & access creates local accounts, sets roles and shares servers. Open audit log lists sign-ins, settings changes and server actions.",
                );
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    let label = ui.label(
                        RichText::new("Lock after idle")
                            .size(10.5)
                            .color(theme::muted()),
                    );
                    theme::combo_box(
                        ui,
                        egui::ComboBox::from_id_salt("idle-lock-minutes")
                            .selected_text(idle_lock_label(lock_minutes))
                            .width(170.0),
                        |ui| {
                            for option in [0_u32, 1, 5, 15, 30, 60, 120] {
                                ui.selectable_value(&mut lock_minutes, option, idle_lock_label(option));
                            }
                        },
                    )
                    .response
                    .labelled_by(label.id);
                    ui.label(
                        RichText::new("Off by default. Locks the app and asks for your password again; accounts without a password are not locked.")
                            .size(10.0)
                            .color(theme::muted()),
                    );
                });
                ui.add_space(4.0);
                if theme::ghost_button(ui, "Sign out").clicked() {
                    sign_out = true;
                }
                help_text(
                    ui,
                    "Sign out closes this local session and asks for a password to open the app again.",
                );
            } else {
                ui.label(
                    RichText::new("No local account is signed in.")
                        .size(11.0)
                        .color(theme::muted()),
                );
            }
        });
        if lock_minutes != lock_before {
            self.cfg.idle_lock_minutes = lock_minutes;
            self.cfg.save();
            self.last_activity_at = self.now;
        }
        if open_users {
            self.open_users();
        }
        if open_audit {
            self.open_audit();
        }
        if sign_out {
            match self.sign_out() {
                Ok(()) => self.update.settings_open = false,
                Err(error) => self.toast(error, true),
            }
        }
    }

    /// Anonymous running-server count. The note names every field the request
    /// carries, so the switch is not a mystery. Off means no worker request at
    /// all, not a request with an empty body.
    fn anonymous_usage_card(&mut self, ui: &mut egui::Ui) {
        let mut enabled = self.cfg.share_anonymous_usage.0;
        let mut changed = false;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header_plain(
                ui,
                "Anonymous usage",
                "Live running server count on the website",
            );
            changed = ui
                .checkbox(&mut enabled, "Share anonymous usage (running server count)")
                .changed();
            help_text(
                ui,
                "On: Crafthost shares only a random install ID, its version, its operating system and how many Minecraft servers are running. No server names, folders, ports, player names or other machine details are sent. Off: no request is sent.",
            );
        });
        if changed {
            self.set_anonymous_usage(enabled);
        }
    }

    /// PATH is the only setup step the CLI needs on Windows. The card reads the
    /// registry and runs `crafthost --version` through a real shell, so a green
    /// state is proof that a new terminal can find the command.
    fn command_line_card(&mut self, ui: &mut egui::Ui) {
        use crate::cli::{self, CliPathStatus};
        let status = self
            .cli_path
            .get_or_insert_with(cli::cli_path_status)
            .clone();
        let mut fix = false;
        let mut recheck = false;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header_plain(
                ui,
                "Command line",
                "The CLI uses the same exe as the desktop app",
            );
            match &status {
                CliPathStatus::Ready { version } => {
                    ui.label(
                        RichText::new(format!(
                            "On PATH. The check passed: {version} answered through a new shell."
                        ))
                        .size(11.0)
                        .color(theme::accent()),
                    );
                    ui.label(
                        RichText::new(
                            "Open a new PowerShell or cmd window to run: crafthost list",
                        )
                        .size(10.5)
                        .color(theme::muted()),
                    );
                }
                CliPathStatus::NotInPath { error } => {
                    ui.label(
                        RichText::new(
                            "The Crafthost folder is not in the Windows user PATH. New terminals cannot find the command.",
                        )
                        .size(11.0)
                        .color(theme::red()),
                    );
                    if let Some(error) = error {
                        ui.label(
                            RichText::new(error)
                                .size(10.5)
                                .color(theme::red()),
                        );
                    }
                }
                CliPathStatus::MissingExe { folder } => {
                    ui.label(
                        RichText::new(format!(
                            "{folder} is on PATH, but crafthost.exe is missing. The release file has a version in its name, and Windows does not use it for the command name."
                        ))
                        .size(11.0)
                        .color(theme::red()),
                    );
                }
                CliPathStatus::Portable => {
                    ui.label(
                        RichText::new(
                            "Portable copy. The app keeps PATH unchanged by design. Open CLI still starts a terminal with this folder on its own PATH.",
                        )
                        .size(11.0)
                        .color(theme::muted()),
                    );
                }
                CliPathStatus::Unsupported => {
                    ui.label(
                        RichText::new(
                            "PATH setup is automatic only on Windows. On Linux, start crafthost from the folder on your PATH.",
                        )
                        .size(11.0)
                        .color(theme::muted()),
                    );
                }
                CliPathStatus::Error(error) => {
                    ui.label(
                        RichText::new(format!("The PATH check failed: {error}"))
                            .size(11.0)
                            .color(theme::red()),
                    );
                }
            };
            ui.add_space(4.0);
            help_text(
                ui,
                "Fix PATH adds the Crafthost folder to your user PATH on Windows. Check again tests the command in a fresh shell.",
            );
            ui.horizontal(|ui| {
                if !matches!(status, CliPathStatus::Ready { .. })
                    && theme::primary_button(ui, "Fix PATH").clicked()
                {
                    fix = true;
                }
                if theme::ghost_button(ui, "Check again").clicked() {
                    recheck = true;
                }
            });
        });
        if recheck {
            self.cli_path = None;
            ui.ctx().request_repaint();
        }
        if fix {
            match cli::repair_cli_path() {
                Ok(version) => {
                    self.cli_path = Some(CliPathStatus::Ready { version });
                    self.toast(
                        "PATH fixed and checked. Open a new terminal, then run: crafthost list",
                        false,
                    );
                }
                Err(error) => {
                    self.cli_path = Some(CliPathStatus::Error(error.clone()));
                    self.toast(format!("Could not fix PATH: {error}"), true);
                }
            }
        }
    }

    /// The owner's own CurseForge API key. CurseForge forbids an app from
    /// downloading its files with an app-owned key, so each user brings a free
    /// key of their own. The value lives only in this local config file.
    fn curseforge_card(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        let mut open_key_page = false;
        let mut clear = false;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "CurseForge (optional)",
                "Your own free API key is needed for CurseForge files",
                |ui| {
                    if theme::ghost_button(ui, "Get a free key").clicked() {
                        open_key_page = true;
                    }
                },
            );
            ui.label(
                RichText::new(
                    "CurseForge does not allow an app to download its files with the app's own key. Each user must get a free key from their own CurseForge account. The key stays on this computer and is sent only to the CurseForge API.",
                )
                .size(10.5)
                .color(theme::muted()),
            );
            ui.add_space(4.0);
            changed |= theme::field(
                ui,
                "CurseForge API key",
                "Paste the key from your CurseForge account",
                &mut self.cfg.curseforge_api_key,
            )
            .changed();
            ui.label(
                RichText::new(
                    "Stored only in Crafthost's own data folder. It is never written to a log, never shipped with the app, and never sent anywhere except api.curseforge.com.",
                )
                .size(10.0)
                .color(theme::muted()),
            );
            help_text(
                ui,
                "Get a free key opens the CurseForge console in your browser. Remove saved key deletes the stored key from this computer.",
            );
            if !self.cfg.curseforge_api_key.trim().is_empty()
                && theme::ghost_button(ui, "Remove saved key").clicked()
            {
                clear = true;
            }
        });
        if clear {
            self.cfg.curseforge_api_key.clear();
            changed = true;
        }
        if changed {
            self.cfg.curseforge_api_key = self.cfg.curseforge_api_key.trim().to_string();
            self.cfg.save();
        }
        if open_key_page {
            if let Err(error) = crate::join::open_url("https://console.curseforge.com/") {
                self.toast(error, true);
            }
        }
    }

    /// One global client command for Test join. Leaving it empty keeps the
    /// owner on Crafthost's own provisioned client; Crafthost never guesses a
    /// third-party launcher path or touches another launcher's folder.
    fn test_client_card(&mut self, ui: &mut egui::Ui) {
        let mut browse = false;
        let mut save = false;
        let mut changed = false;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "Test join client",
                "Optional: launch a client you already signed in to",
                |ui| {
                    if theme::ghost_button(ui, "Browse").clicked() {
                        browse = true;
                    }
                },
            );
            ui.label(
                RichText::new(
                    "Leave both fields empty to use Crafthost's own downloaded test client. A path here is used exactly as given; Crafthost does not read, sign in to, or write another launcher's folder.",
                )
                .size(10.5)
                .color(theme::muted()),
            );
            ui.add_space(4.0);
            changed |= theme::field(
                ui,
                "Client executable",
                r"C:\path\to\your-launcher.exe",
                &mut self.cfg.join_client_path,
            )
            .changed();
            help_text(
                ui,
                "Path to the launcher's .exe. Leave empty to use Crafthost's own downloaded test client.",
            );
            changed |= theme::field(
                ui,
                "Arguments",
                "--launch {version} --server {server} --port {port}",
                &mut self.cfg.join_client_args,
            )
            .changed();
            help_text(
                ui,
                "Extra flags passed to that launcher. Leave empty when it needs no extra flags.",
            );
            ui.label(
                RichText::new(
                    "Placeholders: {server}, {port}, {address}, {version}, {player}. The command is split into arguments without a shell.",
                )
                .size(10.0)
                .color(theme::muted()),
            );
            ui.add_space(4.0);
            if theme::primary_button(ui, "Save client settings").clicked() {
                save = true;
            }
            ui.label(
                RichText::new("Changes are saved automatically; this button just confirms them.")
                    .size(9.8)
                    .color(theme::muted()),
            );
        });
        if browse {
            if let Some(file) = self.pick_file_for(
                crate::rfd::FileDialog::new(),
                crate::rfd::PickAction::TestJoinClient,
            ) {
                self.cfg.join_client_path = file.display().to_string();
                changed = true;
            }
        }
        if save {
            self.cfg.join_client_path = self.cfg.join_client_path.trim().to_string();
            self.cfg.join_client_args = self.cfg.join_client_args.trim().to_string();
        }
        if changed || save {
            self.cfg.save();
        }
    }

    /// The Feedback entry in the app settings. It opens the small form that
    /// posts to the same route as the website; it is not a main sidebar tab.
    fn feedback_card(&mut self, ui: &mut egui::Ui) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "Feedback",
                "Send a bug, an idea or other feedback to the project owner",
                |ui| {
                    if theme::ghost_button(ui, "Write feedback").clicked() {
                        self.feedback.open = true;
                        self.update.settings_open = false;
                    }
                },
            );
            ui.label(
                RichText::new(
                    "The message goes to the project owner. No account is needed. Only what you type is sent; Crafthost adds no system details.",
                )
                .size(10.5)
                .color(theme::muted()),
            );
        });
    }

    /// Direct links to the newest build for every device and platform,
    /// including this one. The version and file names come from the update
    /// feed, and each link opens the site's counted download route, so a new
    /// release needs no app change.
    fn downloads_card(&mut self, ui: &mut egui::Ui) {
        let install_kind = crate::update::current_kind();
        let latest = self
            .update
            .latest_manifest
            .clone()
            .or_else(|| self.update.found.clone());
        let current = crate::update::current_version();
        let mut open: Option<String> = None;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header_plain(
                ui,
                "Devices & downloads",
                "Crafthost for every device, from the Crafthost site",
            );
            let Some(kind) = install_kind else {
                ui.label(
                    RichText::new("This system has no download links.")
                        .size(11.0)
                        .color(theme::muted()),
                );
                return;
            };
            ui.label(
                RichText::new(format!(
                    "This device: {} - Crafthost {}.",
                    crate::update::platform_name(kind),
                    current
                ))
                .size(11.0)
                .color(theme::muted()),
            );
            let Some(manifest) = latest else {
                ui.label(
                    RichText::new(
                        "The newest release for each system is not loaded yet. Check for updates to load it.",
                    )
                    .size(11.0)
                    .color(theme::muted()),
                );
                return;
            };
            ui.add_space(4.0);
            let groups = crate::update::platform_downloads(kind, &manifest);
            if groups.is_empty() {
                ui.label(
                    RichText::new("The update feed has no download for any system yet.")
                        .size(11.0)
                        .color(theme::muted()),
                );
                return;
            }
            let current_platform = crate::update::platform_name(kind);
            let mut first_group = true;
            for group in groups {
                if !first_group {
                    ui.add_space(6.0);
                }
                first_group = false;
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!("{} - v{}", group.platform, group.version))
                            .size(12.0)
                            .strong()
                            .color(theme::text_strong()),
                    );
                    theme::chip(ui, "Newest", theme::muted());
                    if group.platform == current_platform {
                        theme::chip(ui, "This device", theme::accent());
                    }
                });
                for link in group.links {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(format!("{}: {}", link.label, link.file_name))
                                .size(10.5)
                                .color(theme::muted()),
                        );
                        if theme::ghost_button(ui, link.action).clicked() {
                            open = Some(link.url.clone());
                        }
                    });
                }
            }
            help_text(
                ui,
                "Each link opens the download for the newest build in the update feed. The version and file name come from the same feed; beta builds open their pre-release file directly. This device is listed first and marked.",
            );
        });
        if let Some(url) = open {
            if let Err(error) = (self.panel_url_opener)(&url) {
                self.toast(error, true);
            }
        }
    }

    /// Installed (on PATH) versus portable, with a one-click move to the
    /// other type. The copy, PATH change and restart are automatic; only the
    /// portable destination folder is chosen by the user.
    fn installation_card(&mut self, ui: &mut egui::Ui) {
        use crate::install_move::{self, MoveMode};
        use crate::update::InstallMethod;
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let method = self.update_install_method();
        let support = install_move::support_with(method, &exe);
        let mut move_to_installed = false;
        let mut pick_portable = false;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header_plain(
                ui,
                "Installation type",
                "Installed on PATH or portable in its own folder",
            );
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("This copy")
                        .size(11.0)
                        .color(theme::muted()),
                );
                theme::chip(
                    ui,
                    match support.method {
                        InstallMethod::Installed => "Installed (on PATH)",
                        InstallMethod::Portable => "Portable (own folder)",
                    },
                    theme::accent(),
                );
                if let Some(kind) = support.kind {
                    theme::chip(ui, kind.package_label(), theme::muted());
                }
            });
            ui.label(
                RichText::new(format!("Running from: {}", exe.display()))
                    .size(10.5)
                    .color(theme::muted()),
            );
            ui.add_space(4.0);
            if let Some(mode) = support.direction {
                ui.label(
                    RichText::new(match mode {
                        MoveMode::ToInstalled => {
                            "Move to installed puts this app in the standard Crafthost folder and adds that folder to your user PATH. If this copy is already there, it is switched to installed in place and stays open. Otherwise Crafthost copies the app there, starts the new copy and removes the old copy after it closes."
                        }
                        MoveMode::ToPortable => {
                            "Move to portable copies this app to a folder you choose, marks it portable and removes the old folder from PATH. The old copy is removed after it closes."
                        }
                    })
                    .size(10.5)
                    .color(theme::muted()),
                );
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| match mode {
                    MoveMode::ToInstalled => {
                        if theme::primary_button(ui, "Move to installed").clicked() {
                            move_to_installed = true;
                        }
                    }
                    MoveMode::ToPortable => {
                        if theme::primary_button(ui, "Move to portable...").clicked() {
                            pick_portable = true;
                        }
                    }
                });
            } else if let Some(reason) = &support.reason {
                ui.label(
                    RichText::new(reason)
                        .size(10.5)
                        .color(theme::muted()),
                );
            }
            if let Some(error) = &self.update.install_move_error {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!("The move failed: {error}"))
                        .size(10.5)
                        .color(theme::red()),
                );
            }
        });
        if pick_portable {
            if let Some(folder) = self.pick_folder_for(
                crate::rfd::FileDialog::new()
                    .set_title("Choose a folder for the portable Crafthost copy"),
                false,
                crate::rfd::PickAction::InstallMoveFolder,
            ) {
                self.finish_install_move(Some(folder));
            }
        } else if move_to_installed {
            self.finish_install_move(None);
        }
    }

    /// Downloaded content package (themes, guides, translations, loader lists
    /// and flag definitions). Shows the installed version, channel, source and
    /// size, the download progress, and lets the user update or remove it.
    fn content_card(&mut self, ui: &mut egui::Ui) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let checking = self.content_check.running();
            let progress = self
                .content_progress
                .lock()
                .ok()
                .map(|guard| guard.clone())
                .unwrap_or_default();
            let mut refresh = false;
            let mut remove = false;
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Content package").size(12.5).strong());
                theme::chip(
                    ui,
                    &format!("{} channel", self.update.channel.label()),
                    theme::muted(),
                );
                if let Some(info) = &self.content {
                    theme::chip(ui, &format!("v{}", info.version), theme::muted());
                }
                if checking {
                    let label = if progress.phase == "downloading" {
                        "Downloading"
                    } else {
                        "Checking"
                    };
                    theme::chip(ui, label, theme::muted());
                } else if theme::ghost_button(ui, "Update").clicked() {
                    refresh = true;
                }
            });
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "Themes, guides, translations, loader lists and feature-flag definitions loaded from a signed package. The app verifies the signature, version and every file checksum at start; a damaged package is rejected and the last valid package or the built-in content stays in use. User settings are never touched.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                )
                .wrap(),
            );
            ui.add_space(4.0);
            if checking {
                let fraction = progress.fraction();
                let text = if progress.phase == "downloading" {
                    format!(
                        "Version {} · {} / {} ({:.0}%)",
                        progress.version,
                        crate::content_packages::format_size(progress.downloaded),
                        crate::content_packages::format_size(progress.total),
                        fraction * 100.0
                    )
                } else {
                    "Checking the signed content manifest...".to_string()
                };
                ui.add(egui::ProgressBar::new(fraction).text(text));
                ui.add_space(2.0);
            }
            if let Some(info) = &self.content {
                ui.label(
                    RichText::new(format!(
                        "Installed version {} (needs app {} or newer)",
                        info.version, info.min_app_version
                    ))
                    .size(11.0)
                    .color(theme::text()),
                );
                let source = if info.source == "server" {
                    "Crafthost server"
                } else {
                    "Saved copy"
                };
                ui.label(
                    RichText::new(format!(
                        "Channel {} · Source {} · Size {} · {} files",
                        info.channel,
                        source,
                        crate::content_packages::format_size(info.size),
                        info.files_count
                    ))
                    .size(10.5)
                    .color(theme::muted()),
                );
                if !checking && theme::ghost_button(ui, "Remove package").clicked() {
                    remove = true;
                }
            } else if !checking {
                ui.label(
                    RichText::new("No content package is installed. Built-in content is in use.")
                        .size(11.0)
                        .color(theme::text()),
                );
            }
            if let Some(error) = &self.content_error {
                let text = if self.content.is_some() {
                    format!(
                        "Last update failed: {error}. The installed package stays in use."
                    )
                } else {
                    format!("Content check failed: {error}. Built-in content is in use.")
                };
                ui.add(
                    egui::Label::new(RichText::new(text).size(9.5).color(theme::muted())).wrap(),
                );
            }
            if refresh {
                self.refresh_content();
            }
            if remove {
                self.remove_content_package();
            }
        });
    }

    /// Signed feature flags for this build's channel. The list comes from the
    /// verified server answer (or its verified offline cache); it is never
    /// typed in or guessed. A feature stays off without a valid answer.
    fn features_card(&mut self, ui: &mut egui::Ui) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let checking = self.features_check.running();
            let mut refresh = false;
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Beta features").size(12.5).strong());
                theme::chip(
                    ui,
                    &format!("{} channel", self.update.channel.label()),
                    theme::muted(),
                );
                if checking {
                    theme::chip(ui, "Checking", theme::muted());
                } else if theme::ghost_button(ui, "Refresh").clicked() {
                    refresh = true;
                }
            });
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "Features the Crafthost server allows for this build. The answer is signed and checked in the app. A saved signed copy keeps allowed features visible offline; without a valid signed answer every feature stays off.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                )
                .wrap(),
            );
            ui.add_space(4.0);
            if self.features.flags.is_empty() {
                ui.label(
                    RichText::new("No extra features are enabled for this channel right now.")
                        .size(11.0)
                        .color(theme::text()),
                );
            } else {
                for flag in &self.features.flags {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(&flag.title)
                                .size(11.5)
                                .strong()
                                .color(theme::text_strong()),
                        );
                        let color = if flag.stage == "stable" {
                            theme::muted()
                        } else {
                            theme::accent()
                        };
                        theme::chip(ui, &flag.stage, color);
                    });
                    if !flag.description.is_empty() {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&flag.description)
                                    .size(10.0)
                                    .color(theme::muted()),
                            )
                            .wrap(),
                        );
                    }
                    ui.add_space(2.0);
                }
            }
            if !self.features.status.is_empty() {
                ui.label(
                    RichText::new(&self.features.status)
                        .size(9.5)
                        .color(theme::muted()),
                );
            }
            if let Some(error) = &self.features_error {
                let text = if self.features.flags.is_empty() {
                    format!(
                        "Feature check failed: {error}. Every feature stays off until a valid signed answer arrives."
                    )
                } else {
                    format!("Last refresh failed: {error}. The saved signed copy stays in use.")
                };
                ui.add(
                    egui::Label::new(RichText::new(text).size(9.5).color(theme::muted())).wrap(),
                );
            }
            if refresh {
                self.refresh_features();
            }
        });
    }

    /// The single app-update card. It is rendered only by
    /// `app_settings_dialog`, never by a server's Settings tab.
    fn update_card(&mut self, ui: &mut egui::Ui) {
        let updates_supported = crate::platform::app_updates_supported();
        let install_kind = crate::update::current_kind();
        let current_platform = install_kind.map(crate::update::platform_name);
        let latest = self
            .update
            .latest_manifest
            .clone()
            .or_else(|| self.update.found.clone());
        let strategy = self.update_strategy();
        let system_installer = strategy == crate::update::InstallStrategy::SystemInstaller;
        let portable = strategy == crate::update::InstallStrategy::DownloadOnly;
        let install_command = self.update.ready.as_ref().and_then(|path| {
            system_installer
                .then(|| install_kind.and_then(|kind| crate::update::install_command(kind, path)))
                .flatten()
        });
        let current = crate::update::current_version().to_string();
        let current_channel = self.update.channel;
        let checking = self.update.check.running();
        let install_progress = self.update.install_progress.clone();
        let found = self.update.found.clone();
        let ready_path = self.update.ready.clone();
        let ready = ready_path.is_some();
        let portable_done = portable
            && found
                .as_ref()
                .is_some_and(|manifest| self.update.portable_done == manifest.version);
        let mandatory = found.as_ref().is_some_and(|manifest| manifest.mandatory);
        let skipped = !mandatory
            && found
                .as_ref()
                .is_some_and(|manifest| manifest.version == self.update.skipped);
        let blockers = self.update_blockers();
        let mut check = false;
        let mut download = false;
        let mut install = false;
        let mut defer = false;
        let mut skip: Option<bool> = None;
        let mut cancel_download = false;
        let mut copy_command = false;
        let mut choose_channel: Option<crate::update::Channel> = None;

        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "Updates",
                if updates_supported {
                    "Crafthost app updates, checked from the Crafthost site"
                } else {
                    "App updates are not available on this system"
                },
                |ui| {
                    if updates_supported
                        && theme::ghost_button(ui, "Check for updates").clicked()
                    {
                        check = true;
                    }
                },
            );
            if !updates_supported {
                ui.label(
                    RichText::new(
                        "This build has no in-app updater. Install a new Crafthost build from the download page when one is published.",
                    )
                    .size(11.0)
                    .color(theme::muted()),
                );
                return;
            }
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Current version")
                        .size(11.0)
                        .color(theme::muted()),
                );
                theme::chip(ui, &current, theme::accent());
                if crate::version::is_prerelease() {
                    theme::chip(ui, "Beta", theme::accent());
                }
                if !self.update.last_success.is_empty() {
                    ui.label(
                        RichText::new(format!("Updated to {}", self.update.last_success))
                            .size(11.0)
                            .color(theme::accent()),
                    );
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Update channel")
                        .size(11.0)
                        .color(theme::muted()),
                );
                for option in [crate::update::Channel::Stable, crate::update::Channel::Beta] {
                    if option == current_channel {
                        theme::chip(ui, option.label(), theme::accent());
                    } else if theme::ghost_button(ui, option.label()).clicked() {
                        choose_channel = Some(option);
                    }
                }
            });
            ui.label(
                RichText::new(match current_channel {
                    crate::update::Channel::Stable => {
                        "Stable gets normal releases only. Beta test builds are never offered here."
                    }
                    crate::update::Channel::Beta => {
                        "Beta gets test builds marked with a Beta badge. The next stable release replaces the beta automatically, and this channel stays on Beta for later beta builds."
                    }
                })
                .size(10.5)
                .color(theme::muted()),
            );
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Installed as")
                        .size(11.0)
                        .color(theme::muted()),
                );
                theme::chip(
                    ui,
                    install_kind
                        .map(|kind| kind.package_label())
                        .unwrap_or("Unknown package"),
                    theme::muted(),
                );
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new("Latest version by platform")
                    .size(10.5)
                    .color(theme::muted()),
            );
            if let Some(manifest) = &latest {
                for (platform, version) in crate::update::latest_by_platform(manifest) {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(platform)
                                .size(11.0)
                                .color(theme::text()),
                        );
                        match version {
                            Some(version) => {
                                theme::chip(ui, &format!("v{version}"), theme::accent());
                            }
                            None => {
                                ui.label(
                                    RichText::new("Not in the update feed")
                                        .size(10.5)
                                        .color(theme::muted()),
                                );
                            }
                        }
                        if current_platform == Some(platform) {
                            theme::chip(ui, "This device", theme::muted());
                        }
                    });
                }
            } else {
                ui.label(
                    RichText::new(
                        "Run Check for updates to load the newest version for each platform.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
            }

            ui.add_space(4.0);
            if checking {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new("Checking the Crafthost site...")
                            .size(11.5)
                            .color(theme::muted()),
                    );
                });
            } else if let Some(error) = &self.update.error {
                let title = if self.update.error_title.is_empty() {
                    "Update failed"
                } else {
                    &self.update.error_title
                };
                ui.label(
                    RichText::new(format!("{title}: {error}"))
                        .size(11.0)
                        .color(theme::red()),
                );
                ui.label(
                    RichText::new(
                        "Crafthost keeps working offline. You can try the check again at any time.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
            } else if let Some(manifest) = &found {
                let android_message = if install_kind == Some(crate::update::UpdateKind::Apk) {
                    manifest.android.apk.as_ref().map(|apk| {
                        crate::update::android_update_message(
                            &manifest.version,
                            apk.size,
                            ready,
                        )
                    })
                } else {
                    None
                };
                ui.label(
                    RichText::new(if let Some(message) = android_message {
                        message
                    } else if ready && portable {
                        match (&ready_path, portable_done) {
                            (Some(path), true) => format!(
                                "Version {} is downloaded and verified at {}. Crafthost marked this update as done. Replace this portable copy with the downloaded file when convenient.",
                                manifest.version,
                                path.display()
                            ),
                            (Some(path), false) => format!(
                                "Version {} is downloaded and verified at {}.",
                                manifest.version,
                                path.display()
                            ),
                            (None, _) => format!(
                                "Version {} is available from the Crafthost site.",
                                manifest.version
                            ),
                        }
                    } else if ready && install_kind == Some(crate::update::UpdateKind::Apk) {
                        format!(
                            "Version {} is downloaded and SHA-256 verified. Android is installing it or will ask for one confirmation.",
                            manifest.version
                        )
                    } else if ready && system_installer {
                        format!(
                            "Version {} is downloaded and SHA-256 verified. Open it with your system installer.",
                            manifest.version
                        )
                    } else if ready {
                        format!(
                            "Version {} is downloaded and SHA-256 verified. It is ready to install.",
                            manifest.version
                        )
                    } else {
                        format!(
                            "Version {} is available from the Crafthost site.",
                            manifest.version
                        )
                    })
                    .size(12.0)
                    .color(theme::text()),
                );
                if !manifest.notes.trim().is_empty() {
                    ui.label(
                        RichText::new(shorten_update_notes(&manifest.notes))
                            .size(10.5)
                            .color(theme::muted()),
                    );
                }
                if skipped {
                    ui.label(
                        RichText::new(
                            "This version is skipped for automatic offers. Manual checks still show it.",
                        )
                        .size(10.5)
                        .color(theme::muted()),
                    );
                }
            } else if self.update.checked {
                let up_to_date = if crate::version::is_prerelease()
                    && current_channel == crate::update::Channel::Stable
                {
                    "You are on a beta build. No newer stable release is out yet; the next stable release replaces this beta automatically."
                } else {
                    "You're up to date."
                };
                ui.label(
                    RichText::new(up_to_date)
                        .size(11.5)
                        .color(theme::muted()),
                );
            } else {
                ui.label(
                    RichText::new("Not checked yet. Crafthost checks once on startup when online.")
                        .size(11.0)
                        .color(theme::muted()),
                );
            }

            if let Some(download) = &self.update.download {
                if let Ok(progress) = download.progress.lock() {
                    ui.add_space(4.0);
                    ui.add(
                        egui::ProgressBar::new(progress.fraction)
                            .desired_height(7.0)
                            .fill(theme::accent()),
                    );
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(&progress.message)
                                .size(10.5)
                                .color(theme::muted()),
                        );
                        if theme::ghost_button(ui, "Cancel download").clicked() {
                            cancel_download = true;
                        }
                    });
                }
            }

            if let Some(install) = &install_progress {
                ui.add_space(4.0);
                ui.add(
                    egui::ProgressBar::new(install.fraction)
                        .desired_height(7.0)
                        .fill(theme::accent()),
                );
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new(&install.message)
                            .size(10.5)
                            .color(theme::muted()),
                    );
                });
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(150));
            }

            if install_kind == Some(crate::update::UpdateKind::Apk) {
                ui.label(
                    RichText::new(format!(
                        "Crafthost hands the verified APK to Android's package installer. Android updates in place without a tap when its rules allow it, and otherwise asks once to confirm the update. Android may also ask once to allow installs from Crafthost. Crafthost downloads Android APKs up to {}, even when they are larger than desktop updates; larger APKs must be installed by hand from the Crafthost site. After the install, open Crafthost again to run the new version; if Android asks for a permission or rejects the update, the exact reason appears above.",
                        crate::minecraft::human_bytes(crate::update::MAX_ANDROID_DOWNLOAD_BYTES)
                    ))
                    .size(10.5)
                    .color(theme::muted()),
                );
            } else if portable {
                ui.label(
                    RichText::new(
                        "Portable copy: Crafthost downloads the verified update file to its own updates folder and shows the exact path. It does not replace this copy automatically. Copy the downloaded file over your portable program when convenient.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
            } else if system_installer {
                ui.label(
                    RichText::new(
                        "The system package manager may ask for your administrator password. Crafthost never starts apt, dnf or zypper with root rights. After the install finishes, close and reopen Crafthost to run the new version; your servers keep running.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
            } else if !blockers.is_empty() {
                ui.label(
                    RichText::new(format!(
                        "An update must wait for {} to finish.",
                        blockers.join(", ")
                    ))
                    .size(10.5)
                    .color(theme::muted()),
                );
            } else {
                ui.label(
                    RichText::new(
                        "Running servers keep running while Crafthost installs the update and restarts. They reattach when Crafthost opens again.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
            }

            if found.is_some() {
                ui.add_space(2.0);
                ui.horizontal_wrapped(|ui| {
                    if portable {
                        if ready {
                            theme::chip(ui, "Downloaded", theme::accent());
                        } else if self.update.download.is_none()
                            && theme::primary_button(ui, "Download update").clicked()
                        {
                            download = true;
                        }
                    } else if ready && system_installer {
                        if let Some(install) = &install_progress {
                            theme::chip(ui, &install.message, theme::accent());
                        } else if theme::primary_button(
                            ui,
                            if install_kind == Some(crate::update::UpdateKind::Apk) {
                                "Install update"
                            } else {
                                "Open installer"
                            },
                        )
                        .clicked()
                        {
                            install = true;
                        }
                    } else if ready {
                        if theme::primary_button(ui, "Install and restart").clicked() {
                            install = true;
                        }
                        if !mandatory && theme::ghost_button(ui, "Update on exit").clicked() {
                            defer = true;
                        }
                    } else if self.update.download.is_none()
                        && theme::primary_button(ui, "Download update").clicked()
                    {
                        download = true;
                    }
                    if skipped {
                        if theme::ghost_button(ui, "Don't skip this version").clicked() {
                            skip = Some(false);
                        }
                    } else if !mandatory
                        && theme::ghost_button(ui, "Skip this version").clicked()
                    {
                        skip = Some(true);
                    }
                });
                if !system_installer && !portable {
                    help_text(
                        ui,
                        "Install and restart restarts Crafthost and keeps running servers running. Update on exit waits until you close the app. Skip this version hides automatic offers; manual checks still show it.",
                    );
                }
            }
            if let Some(command) = &install_command {
                ui.add_space(2.0);
                ui.label(
                    RichText::new("If the installer does not open, run this exact command:")
                        .size(10.5)
                        .color(theme::muted()),
                );
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(command)
                            .monospace()
                            .size(10.0)
                            .color(theme::text()),
                    );
                    if theme::ghost_button(ui, "Copy command").clicked() {
                        copy_command = true;
                    }
                });
            }
            ui.label(
                RichText::new(if portable {
                    "The update comes from the Crafthost site. Crafthost verifies the download's SHA-256 and keeps the file for you. A portable copy never replaces itself."
                } else if install_kind == Some(crate::update::UpdateKind::Apk) {
                    "The APK comes from the Crafthost site. Crafthost verifies its SHA-256 and uses Android's own package installer, with the standard Android installer as fallback."
                } else if system_installer {
                    "The package comes from the Crafthost site. Crafthost verifies its SHA-256 and hands it to your system installer. It never runs the package manager as root. If no installer appears, the exact command is shown above."
                } else {
                    "The update comes from the Crafthost site. Crafthost verifies the download's SHA-256 before offering it and never replaces this executable while it is running."
                })
                .size(10.0)
                .color(theme::muted()),
            );
        });

        if copy_command {
            if let Some(command) = &install_command {
                self.ctx.copy_text(command.clone());
                self.toast("Copied the update command.", false);
            }
        }
        if let Some(channel) = choose_channel {
            self.set_update_channel(channel);
        }

        if check {
            self.check_for_updates(true);
        }
        if download {
            self.begin_update_download();
        }
        if cancel_download {
            self.cancel_update_download();
        }
        if install {
            self.request_update_install();
        }
        if defer {
            self.request_update_on_exit();
        }
        if let Some(skipped) = skip {
            self.set_update_skipped(skipped);
        }
    }

    /// A mandatory update owns the whole window: version, one update button
    /// and no skip. A failed download can be put off for this session so a bad
    /// network never locks the owner out of local servers.
    pub fn mandatory_update_screen(&mut self, ctx: &egui::Context) -> bool {
        let Some(manifest) = self.update.found.clone() else {
            return false;
        };
        if !manifest.mandatory || self.update.mandatory_continue {
            return false;
        }
        let strategy = self.update_strategy();
        if strategy == crate::update::InstallStrategy::DownloadOnly
            && self.update.portable_done == manifest.version
        {
            return false;
        }
        // An automatic attempt must not block the normal window. Only a failed
        // download or install brings this screen forward.
        if self.update.mandatory_auto && self.update.error.is_none() {
            return false;
        }
        crate::ui::title_bar::show(ctx, |_| {});
        let progress = self.update.download.as_ref().and_then(|download| {
            download
                .progress
                .lock()
                .ok()
                .map(|guard| (guard.fraction, guard.message.clone()))
        });
        let ready = self.update.ready.is_some();
        let failed = self.update.error.is_some();
        let download_failed = self.update.error_title == "Update download failed";
        let mut update_now = false;
        let mut retry = false;
        let mut keep_working = false;
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::bg()))
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(74.0);
                    ui.label(
                        RichText::new("Mandatory update")
                            .size(30.0)
                            .strong()
                            .color(theme::text_strong()),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(format!(
                            "Crafthost {} is required before you can use this version.",
                            manifest.version
                        ))
                        .size(15.0)
                        .color(theme::text()),
                    );
                    ui.label(
                        RichText::new(format!(
                            "This computer has {}. The update keeps your servers and settings.",
                            crate::update::current_version()
                        ))
                        .size(11.5)
                        .color(theme::muted()),
                    );
                    ui.add_space(16.0);
                    egui::Frame::new()
                        .fill(theme::panel())
                        .stroke(egui::Stroke::new(1.0_f32, theme::line()))
                        .inner_margin(egui::Margin::same(18))
                        .show(ui, |ui| {
                            ui.set_width(theme::dialog_content_width(ui, 520.0));
                            if let Some(notes) = update_notes(&manifest.notes) {
                                ui.label(RichText::new(notes).size(11.0).color(theme::muted()));
                                ui.add_space(10.0);
                            }
                            if let Some((fraction, message)) = &progress {
                                ui.add(
                                    egui::ProgressBar::new(*fraction)
                                        .desired_height(8.0)
                                        .fill(theme::accent()),
                                );
                                ui.label(RichText::new(message).size(10.5).color(theme::muted()));
                                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                            } else if failed {
                                ui.label(
                                    RichText::new(format!(
                                        "{}: {}",
                                        if download_failed {
                                            "The download failed"
                                        } else {
                                            "The update could not be installed"
                                        },
                                        self.update.error.as_deref().unwrap_or("unknown error")
                                    ))
                                    .size(11.0)
                                    .color(theme::red()),
                                );
                                ui.add_space(8.0);
                                let retry_label = if download_failed {
                                    "Retry download"
                                } else {
                                    "Retry update"
                                };
                                if theme::primary_button(ui, retry_label).clicked() {
                                    retry = true;
                                }
                                if theme::ghost_button(ui, "Continue for this session").clicked() {
                                    keep_working = true;
                                }
                            } else if ready {
                                ui.label(
                                    RichText::new(
                                        "The update is downloaded and its SHA-256 is verified.",
                                    )
                                    .size(11.0)
                                    .color(theme::accent()),
                                );
                                ui.add_space(8.0);
                                if theme::primary_button(ui, "Update now").clicked() {
                                    update_now = true;
                                }
                            } else if theme::primary_button(ui, "Update now").clicked() {
                                update_now = true;
                            }
                        });
                });
            });
        if retry {
            self.update.error = None;
            self.update.error_title.clear();
            self.update.mandatory_auto = true;
            self.update.mandatory_install_attempted = false;
            if self.update.ready.is_none() {
                self.begin_update_download();
            }
        }
        if update_now {
            self.update.mandatory_auto = true;
            self.update.mandatory_install_attempted = false;
            if self.update.ready.is_some() {
                self.request_update_install();
                if self.update.error.is_none()
                    && self.update_strategy() == crate::update::InstallStrategy::SystemInstaller
                {
                    self.update.mandatory_continue = true;
                    self.update.mandatory_auto = false;
                }
            } else {
                self.begin_update_download();
            }
        }
        if keep_working {
            self.update.mandatory_continue = true;
            self.toast(
                "The mandatory update is postponed for this session. It will be required on the next start.",
                false,
            );
        }
        true
    }
}

fn update_notes(notes: &str) -> Option<String> {
    let notes = notes.trim();
    if notes.is_empty() {
        return None;
    }
    Some(shorten_update_notes(notes))
}

/// The About area. It shows only the running version and the public name;
/// the release notes open from the small link at the top of Settings.
fn about_card(ui: &mut egui::Ui) {
    use crate::legal;
    use crate::version;

    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        card_header_plain(ui, "About Crafthost", "Version and publisher");
        ui.horizontal(|ui| {
            // The same mark as the title bar and the packaged icon, so About
            // shows the app even when the dock falls back to a generic entry.
            let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(20.0), egui::Sense::hover());
            crate::ui::title_bar::paint_logo(ui, rect);
            ui.label(
                RichText::new(format!("Version {}", version::VERSION))
                    .size(11.0)
                    .color(theme::muted()),
            );
            if version::is_prerelease() {
                theme::chip(ui, "Beta", theme::accent());
            }
            ui.label(
                RichText::new(format!("Publisher: {}", legal::PUBLIC_NAME))
                    .size(11.0)
                    .color(theme::muted()),
            );
        });
    });
}
