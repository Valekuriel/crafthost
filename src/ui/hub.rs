//! Start chooser and the persistent Crafthost hub.
//!
//! The start chooser is a flat, full-window screen shown once on launch until
//! the user picks a mode or turns the question off. The hub is a small window
//! opened from the top bar at any time, even when no server is running.

use egui::{Align, Align2, Layout, RichText, Vec2};

use crate::app::App;
use crate::theme;

use super::common::dialog_auto_focus;

fn start_mode_label(mode: &str) -> &'static str {
    match mode {
        "panel" => "Web panel",
        "cli" => "CLI",
        _ => "Desktop servers",
    }
}

impl App {
    /// Full-window launch chooser. Every option is a real button, so Tab and
    /// Enter work as well as the mouse.
    pub fn start_screen(&mut self, ctx: &egui::Context) {
        crate::ui::title_bar::show(ctx, |_| {});
        let mut choice: Option<&'static str> = None;
        let mut skip = false;
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::bg()))
            .show(ctx, |ui| {
                crate::ui::winter::paint_background(ui);
                theme::scroll_area(
                    ui,
                    egui::ScrollArea::vertical().auto_shrink([false, false]),
                    |ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space(54.0);
                            let (tile, _) = ui.allocate_exact_size(
                                Vec2::splat(52.0),
                                egui::Sense::hover(),
                            );
                            ui.painter().rect_filled(tile, 0, theme::card_color());
                            ui.painter().rect_stroke(
                                tile,
                                0,
                                egui::Stroke::new(1.0_f32, theme::line()),
                                egui::StrokeKind::Inside,
                            );
                            crate::ui::title_bar::paint_logo(ui, tile.shrink(14.0));
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new("Crafthost")
                                    .size(30.0)
                                    .strong()
                                    .color(theme::text_strong()),
                            );
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new("Choose how you want to use Crafthost.")
                                    .size(12.5)
                                    .color(theme::muted()),
                            );
                            ui.add_space(22.0);

                            let width = 560.0_f32.min(ui.available_width() - 32.0).max(260.0);
                            let last_mode = if self.cfg.start_mode.is_empty() {
                                "desktop"
                            } else {
                                self.cfg.start_mode.as_str()
                            };
                            for (mode, title, description) in [
                                (
                                    "desktop",
                                    "Desktop servers",
                                    "Manage your Minecraft servers on this computer. This is the normal Crafthost window.",
                                ),
                                (
                                    "panel",
                                    "Web panel",
                                    "Open the local web panel in your browser and sign in automatically. Starts the panel if needed.",
                                ),
                                (
                                    "cli",
                                    "CLI",
                                    "Open a terminal with the Crafthost console interface.",
                                ),
                            ] {
                                let last = last_mode == mode;
                                ui.allocate_ui_with_layout(
                                    Vec2::new(width, 0.0),
                                    Layout::top_down(Align::Min),
                                    |ui| {
                                        ui.set_width(width);
                                        let button = egui::Button::new(
                                            RichText::new(title)
                                                .size(14.5)
                                                .strong()
                                                .color(theme::text_strong()),
                                        )
                                        .min_size(Vec2::new(width, 40.0))
                                        .fill(if last {
                                            theme::card_hover()
                                        } else {
                                            theme::card_color()
                                        })
                                        .stroke(egui::Stroke::new(
                                            1.0_f32,
                                            if last { theme::accent() } else { theme::line() },
                                        ));
                                        if ui.add(button).clicked() {
                                            choice = Some(mode);
                                        }
                                        ui.horizontal_wrapped(|ui| {
                                            ui.label(
                                                RichText::new(description)
                                                    .size(11.0)
                                                    .color(theme::muted()),
                                            );
                                            if last {
                                                theme::chip(ui, "Last used", theme::accent());
                                            }
                                        });
                                    },
                                );
                                ui.add_space(10.0);
                            }

                            ui.add_space(4.0);
                            ui.checkbox(
                                &mut self.start_remember,
                                "Don't ask again — use this choice next time",
                            );
                            ui.label(
                                RichText::new(
                                    "You can change this later in Crafthost settings under Startup.",
                                )
                                .size(10.5)
                                .color(theme::muted()),
                            );
                            ui.add_space(8.0);
                            if theme::ghost_button(ui, "Skip for now").clicked() {
                                skip = true;
                            }
                            ui.label(
                                RichText::new("Use Tab and Enter, or click an option.")
                                    .size(10.0)
                                    .color(theme::muted()),
                            );
                            ui.add_space(24.0);
                        });
                    },
                );
            });
        if let Some(mode) = choice {
            self.choose_start_mode(mode, self.start_remember);
        } else if skip {
            self.start_chooser_open = false;
        }
    }

    /// Persistent hub window. It works whether a server is running or not and
    /// keeps the panel status and controls in one place.
    pub fn hub_dialog(&mut self, ctx: &egui::Context) {
        if !self.hub_open {
            return;
        }
        let mut open = true;
        let mut action: Option<&'static str> = None;
        let mut open_panel_now = false;
        let mut stop_panel_now = false;
        let android = cfg!(target_os = "android");
        let last_mode = if self.cfg.start_mode.is_empty() {
            "desktop"
        } else {
            self.cfg.start_mode.as_str()
        };
        egui::Window::new("Crafthost Hub")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 500.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 480.0));
                ui.label(
                    RichText::new("Everything Crafthost can do, from one place.")
                        .size(11.5)
                        .color(theme::muted()),
                );
                ui.add_space(8.0);

                // Android has no local web panel or desktop terminal. Keep its
                // Hub limited to the screens that exist in the Android app.
                let mut entries: Vec<(&str, &str, &str)> = if android {
                    vec![
                        ("desktop", "Servers", "Open your Minecraft server list."),
                        (
                            "node",
                            "Connect as node",
                            "Use this device as a node for your main Crafthost computer.",
                        ),
                        (
                            "settings",
                            "Settings",
                            "Appearance, updates, accounts and feedback.",
                        ),
                        (
                            "accounts",
                            "Accounts",
                            "Open local accounts, server sharing and the audit log.",
                        ),
                    ]
                } else {
                    vec![
                        (
                            "desktop",
                            "Desktop servers",
                            "The local server manager and normal desktop window.",
                        ),
                        (
                            "panel",
                            "Web panel",
                            "Open the local web panel in your browser and sign in automatically.",
                        ),
                        (
                            "cli",
                            "CLI",
                            "Open a terminal with the Crafthost console interface.",
                        ),
                        (
                            "node",
                            "Connect as node",
                            "Use this computer as a node for your main Crafthost computer.",
                        ),
                        (
                            "settings",
                            "Settings",
                            "Appearance, startup, accounts, updates and feedback.",
                        ),
                        (
                            "accounts",
                            "Accounts",
                            "Open the panel accounts page, or the built-in account window if the panel cannot start.",
                        ),
                    ]
                };
                if cfg!(windows) && !android {
                    let pos = entries
                        .iter()
                        .position(|(key, _, _)| *key == "accounts")
                        .unwrap_or(entries.len());
                    entries.insert(
                        pos,
                        (
                            "defender",
                            "Fix Defender warning",
                            "Explain and add one Windows Defender exclusion for the Crafthost folder.",
                        ),
                    );
                }
                for (key, title, description) in entries {
                    ui.horizontal_wrapped(|ui| {
                        let response = theme::ghost_button(ui, title);
                        if key == "desktop" {
                            dialog_auto_focus(ctx, "hub-desktop", &response);
                        }
                        if response.clicked() {
                            action = Some(key);
                        }
                        if !android && key == last_mode && key != "settings" && key != "accounts" {
                            theme::chip(ui, "Last used", theme::accent());
                        }
                        ui.label(
                            RichText::new(description)
                                .size(10.5)
                                .color(theme::muted()),
                        );
                    });
                    ui.add_space(4.0);
                }

                if !android {
                    ui.separator();
                    ui.add_space(4.0);
                    if let Some(panel) = &self.panel_server {
                        ui.label(
                            RichText::new(format!(
                                "Panel running at {}",
                                panel.display_address()
                            ))
                            .size(12.0)
                            .strong()
                            .color(theme::accent()),
                        );
                        ui.label(
                            RichText::new("Local loopback only. The browser opens with a one-time sign-in.")
                                .size(10.5)
                                .color(theme::muted()),
                        );
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if theme::primary_button(ui, "Open again").clicked() {
                                open_panel_now = true;
                            }
                            if theme::ghost_button(ui, "Stop panel").clicked() {
                                stop_panel_now = true;
                            }
                        });
                    } else {
                        ui.label(
                            RichText::new("Panel is not running.")
                                .size(12.0)
                                .color(theme::muted()),
                        );
                        ui.add_space(6.0);
                        if theme::primary_button(ui, "Start & open panel").clicked() {
                            open_panel_now = true;
                        }
                    }
                }
                if let Some(error) = &self.panel_error {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(crate::redact::text(error))
                            .size(11.0)
                            .color(theme::red()),
                    );
                }
            });

        if !open {
            self.hub_open = false;
        }
        if open_panel_now {
            self.open_panel("");
        }
        if stop_panel_now {
            self.stop_panel();
        }
        if let Some(action) = action {
            self.hub_open = false;
            match action {
                "desktop" => {
                    self.show_server_list = true;
                    self.cfg.start_mode = "desktop".to_string();
                    self.cfg.save();
                }
                "panel" => {
                    self.cfg.start_mode = "panel".to_string();
                    self.cfg.save();
                    self.open_panel("");
                }
                "cli" => {
                    self.cfg.start_mode = "cli".to_string();
                    self.cfg.save();
                    self.open_cli_terminal();
                }
                "node" => {
                    self.open_node_connect();
                }
                "settings" => {
                    self.update.settings_open = true;
                }
                "defender" => {
                    self.update.settings_open = true;
                    self.defender_confirm_open = true;
                    self.defender_error = None;
                }
                "accounts" => {
                    if android {
                        self.open_users();
                    } else {
                        self.open_accounts();
                    }
                }
                _ => {}
            }
        }
    }
}

/// Human label for the remembered start mode, shared with settings.
pub fn start_mode_name(mode: &str) -> &'static str {
    start_mode_label(mode)
}
