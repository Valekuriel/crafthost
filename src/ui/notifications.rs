//! In-app notifications dialog and the notification settings card.
//!
//! The list and the switches live in the shared config, so the desktop app and
//! the web panel show the same entries. Discord and e-mail are prepared
//! switches: the values are stored and checked, but nothing is sent yet.

use egui::{Align2, RichText};

use crate::app::App;
use crate::notify;
use crate::theme;

use super::common::{card_header, help_text};

impl App {
    /// Opens the notification list from the top-bar bell. The dialog shows the
    /// newest entries first and marks them read on request.
    pub fn notifications_dialog(&mut self, ctx: &egui::Context) {
        if !self.notifications_open {
            return;
        }
        let mut open = true;
        let mut mark_read = false;
        let mut clear = false;
        let entries: Vec<notify::Notification> = self
            .cfg
            .notification_log
            .iter()
            .rev()
            .take(notify::MAX_NOTIFICATIONS)
            .cloned()
            .collect();
        let unread = notify::unread_count(&self.cfg);
        let discord_ready = self.cfg.notifications.discord_ready();
        let email_ready = self.cfg.notifications.email_ready();
        egui::Window::new("Notifications")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 560.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 540.0));
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} new of {}",
                            unread,
                            self.cfg.notification_log.len()
                        ))
                        .size(11.5)
                        .color(theme::muted()),
                    );
                    if unread > 0 && theme::ghost_button(ui, "Mark all as read").clicked() {
                        mark_read = true;
                    }
                    if !entries.is_empty() && theme::ghost_button(ui, "Clear all").clicked() {
                        clear = true;
                    }
                });
                ui.add_space(6.0);
                if entries.is_empty() {
                    ui.label(
                        RichText::new("No notifications yet. Crashes, failed tasks, node offline and server updates appear here.")
                            .size(11.5)
                            .color(theme::muted()),
                    );
                } else {
                    theme::scroll_area(
                        ui,
                        egui::ScrollArea::vertical()
                            .max_height(430.0)
                            .auto_shrink([false, true]),
                        |ui| {
                            for entry in &entries {
                                theme::card().show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal_wrapped(|ui| {
                                        if !entry.read {
                                            ui.label(
                                                RichText::new("NEW")
                                                    .size(9.5)
                                                    .strong()
                                                    .color(theme::accent()),
                                            );
                                        }
                                        ui.label(
                                            RichText::new(entry.kind.label())
                                                .size(10.0)
                                                .strong()
                                                .color(theme::muted()),
                                        );
                                        ui.label(
                                            RichText::new(crate::schedule::format_time(entry.at))
                                                .size(10.0)
                                                .color(theme::muted()),
                                        );
                                    });
                                    ui.label(
                                        RichText::new(&entry.title)
                                            .size(12.5)
                                            .strong()
                                            .color(theme::text_strong()),
                                    );
                                    if !entry.detail.is_empty() {
                                        ui.label(
                                            RichText::new(&entry.detail)
                                                .size(11.0)
                                                .color(theme::muted()),
                                        );
                                    }
                                });
                                ui.add_space(6.0);
                            }
                        },
                    );
                }
                ui.add_space(6.0);
                let channel_note = if self.cfg.notifications.in_app {
                    match (discord_ready, email_ready) {
                        (false, false) => {
                            "Discord and e-mail are prepared switches in Crafthost settings and do not send messages yet."
                        }
                        (true, false) => {
                            "Discord is switched on and ready; sending is not connected yet."
                        }
                        (false, true) => {
                            "E-mail is switched on and ready; sending is not connected yet."
                        }
                        (true, true) => {
                            "Discord and e-mail are switched on and ready; sending is not connected yet."
                        }
                    }
                } else {
                    "In-app notifications are off in Crafthost settings."
                };
                ui.label(RichText::new(channel_note).size(10.5).color(theme::muted()));
            });
        if mark_read && notify::mark_all_read(&mut self.cfg) {
            self.cfg.save();
        }
        if clear && notify::clear(&mut self.cfg) {
            self.cfg.save();
        }
        if !open {
            self.notifications_open = false;
        }
    }

    /// Settings card: in-app switch plus the prepared Discord and e-mail
    /// switches. No message is sent from these fields in this version.
    pub fn notifications_card(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "Notifications",
                "In-app alerts for crashes, tasks, nodes and server updates",
                |_| {},
            );
            let mut in_app = self.cfg.notifications.in_app;
            if ui
                .checkbox(&mut in_app, "Show notifications in the app")
                .changed()
            {
                self.cfg.notifications.in_app = in_app;
                changed = true;
            }
            help_text(
                ui,
                "In-app notifications appear in the top-bar bell in Crafthost and in the web panel. They cover server crashes, automatic restarts, failed tasks, nodes going offline or online and available server updates.",
            );
            ui.add_space(6.0);
            let mut discord = self.cfg.notifications.discord_enabled;
            if ui
                .checkbox(&mut discord, "Discord webhook (prepared, not sent yet)")
                .changed()
            {
                let mut candidate = self.cfg.notifications.clone();
                candidate.discord_enabled = discord;
                match candidate.validate() {
                    Ok(valid) => {
                        self.cfg.notifications = valid;
                        changed = true;
                    }
                    Err(error) => {
                        self.toast(error, true);
                    }
                }
            }
            if self.cfg.notifications.discord_enabled {
                let mut webhook = self.cfg.notifications.discord_webhook.clone();
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut webhook)
                            .hint_text("https://discord.com/api/webhooks/...")
                            .desired_width(f32::INFINITY),
                    )
                    .changed()
                {
                    self.cfg.notifications.discord_webhook = webhook;
                    changed = true;
                }
                help_text(
                    ui,
                    "Saved now. A later version can post the same alerts to this webhook; Crafthost sends nothing yet.",
                );
            }
            ui.add_space(6.0);
            let mut email = self.cfg.notifications.email_enabled;
            if ui
                .checkbox(&mut email, "E-mail (prepared, not sent yet)")
                .changed()
            {
                let mut candidate = self.cfg.notifications.clone();
                candidate.email_enabled = email;
                match candidate.validate() {
                    Ok(valid) => {
                        self.cfg.notifications = valid;
                        changed = true;
                    }
                    Err(error) => {
                        self.toast(error, true);
                    }
                }
            }
            if self.cfg.notifications.email_enabled {
                let mut address = self.cfg.notifications.email_to.clone();
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut address)
                            .hint_text("you@example.org")
                            .desired_width(f32::INFINITY),
                    )
                    .changed()
                {
                    self.cfg.notifications.email_to = address;
                    changed = true;
                }
                help_text(
                    ui,
                    "Saved now. No e-mail server is configured and nothing is sent yet.",
                );
            }
        });
        if changed {
            self.cfg.save();
        }
    }
}
