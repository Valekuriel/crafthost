//! In-app notifications dialog and the notification settings card.
//!
//! The list and the switches live in the shared config, so the desktop app and
//! the web panel show the same entries. A Discord webhook receives new alerts
//! while the app is open; e-mail is still a prepared switch.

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
                        RichText::new("No notifications yet. Crashes, failed tasks, node offline, server updates and high RAM or disk use appear here.")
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
                let channel_note = if !self.cfg.notifications.in_app {
                    "In-app notifications are off in Crafthost settings."
                } else if discord_ready && email_ready {
                    "Discord posts new alerts while Crafthost is open. E-mail is saved but not sent yet."
                } else if discord_ready {
                    "Discord posts new alerts to the saved webhook while Crafthost is open."
                } else if email_ready {
                    "E-mail is saved but no e-mail server is connected yet."
                } else {
                    "E-mail is a prepared switch in Crafthost settings and does not send messages yet."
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

    /// Settings card: in-app switch, Discord webhook and the prepared e-mail
    /// switch.
    pub fn notifications_card(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        let mut save_clicked = false;
        let mut test_clicked = false;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "Notifications",
                "In-app alerts for crashes, tasks, nodes, updates and resource use",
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
                "In-app notifications appear in the top-bar bell in Crafthost and in the web panel. They cover server crashes, automatic restarts, failed tasks, nodes going offline or online, available server updates and RAM or disk use at 85% or more of a server limit.",
            );
            ui.add_space(6.0);
            let mut discord = self.cfg.notifications.discord_enabled;
            if ui.checkbox(&mut discord, "Discord webhook").changed() {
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
            let webhook_label = ui.label(
                RichText::new("Discord webhook URL")
                    .size(11.0)
                    .color(theme::muted()),
            );
            let mut webhook = self.cfg.notifications.discord_webhook.clone();
            if ui
                .add(
                    egui::TextEdit::singleline(&mut webhook)
                        .hint_text("https://discord.com/api/webhooks/...")
                        .desired_width(f32::INFINITY),
                )
                .labelled_by(webhook_label.id)
                .changed()
            {
                self.cfg.notifications.discord_webhook = webhook;
            }
            help_text(
                ui,
                "Paste the webhook URL from Discord channel settings under Integrations, then save it. New alerts are posted while Crafthost or the web panel is open.",
            );
            ui.horizontal_wrapped(|ui| {
                if theme::ghost_button(ui, "Save webhook").clicked() {
                    save_clicked = true;
                }
                if ui
                    .add_enabled(
                        self.cfg.notifications.discord_ready(),
                        egui::Button::new("Send test message"),
                    )
                    .clicked()
                {
                    test_clicked = true;
                }
            });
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
            let address_label = ui.label(
                RichText::new("E-mail address")
                    .size(11.0)
                    .color(theme::muted()),
            );
            let mut address = self.cfg.notifications.email_to.clone();
            if ui
                .add(
                    egui::TextEdit::singleline(&mut address)
                        .hint_text("you@example.org")
                        .desired_width(f32::INFINITY),
                )
                .labelled_by(address_label.id)
                .changed()
            {
                self.cfg.notifications.email_to = address;
            }
            help_text(
                ui,
                "Saved now. No e-mail server is configured and nothing is sent yet.",
            );
        });
        if save_clicked {
            match self.cfg.notifications.clone().validate() {
                Ok(valid) => {
                    self.cfg.notifications = valid;
                    self.cfg.save();
                    self.toast("Notification webhook saved.", false);
                }
                Err(error) => self.toast(error, true),
            }
        } else if changed {
            self.cfg.save();
        }
        if test_clicked {
            match notify::send_test_message(&self.cfg.notifications) {
                Ok(()) => self.toast("Test message sent to Discord.", false),
                Err(error) => self.toast(format!("Test message failed: {error}"), true),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::kittest::Queryable;
    use egui_kittest::Harness;

    fn temp_data_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-notify-ui-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn replace_text(harness: &mut Harness<'_, App>, label: &str, text: &str) {
        {
            harness.get_by_label(label).focus();
        }
        harness.run_steps(2);
        harness.press_key_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        harness.run_steps(2);
        harness
            .input_mut()
            .events
            .push(egui::Event::Text(text.to_string()));
        harness.run_steps(2);
    }

    #[test]
    fn webhook_card_rejects_a_bad_url_and_sends_a_loopback_test_message() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let dir = temp_data_dir("card");
        std::env::set_var("CRAFTHOST_DATA_DIR", &dir);
        std::env::set_var("CRAFTHOST_NO_SECRET_SERVICE", "1");
        let ctx = egui::Context::default();
        let app = App::with_config(&ctx, crate::model::AppConfig::default());
        let mut harness =
            Harness::new_ui_state(|ui, app: &mut App| app.notifications_card(ui), app);
        harness.run_ok();
        // The webhook field is visible before the switch is on, so the user
        // can enter a URL. An invalid URL refuses to enable Discord with a
        // clear error.
        assert!(harness.query_by_label("Save webhook").is_some());
        assert!(harness.query_by_label("Send test message").is_some());
        replace_text(
            &mut harness,
            "Discord webhook URL",
            "http://example.org/hook",
        );
        harness.get_by_label("Discord webhook").click();
        harness.run_ok();
        assert!(!harness.state().cfg.notifications.discord_enabled);
        assert!(harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.error && toast.text.contains("Discord webhook")));

        // A loopback webhook is typed in, saved and enabled through the UI.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 1024];
            loop {
                let read = stream.read(&mut buffer).unwrap_or(0);
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                let Some(head) = request.windows(4).position(|window| window == b"\r\n\r\n") else {
                    continue;
                };
                let headers = String::from_utf8_lossy(&request[..head]).to_ascii_lowercase();
                let length = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .and_then(|value| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if request.len() >= head + 4 + length {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&request).to_string();
            assert!(text.contains("Crafthost test notification"), "{text}");
            write!(
                stream,
                "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
        });
        let url = format!("http://{address}/api/webhooks/1/token");
        replace_text(&mut harness, "Discord webhook URL", &url);
        harness.get_by_label("Save webhook").click();
        harness.run_ok();
        assert!(harness
            .state()
            .toasts
            .iter()
            .any(|toast| !toast.error && toast.text == "Notification webhook saved."));
        harness.get_by_label("Discord webhook").click();
        harness.run_ok();
        assert!(harness.state().cfg.notifications.discord_ready());
        let saved = std::fs::read_to_string(crate::model::config_path()).unwrap();
        assert!(saved.contains(&url));
        assert!(saved.contains("\"discord_enabled\": true"));
        harness.get_by_label("Send test message").click();
        harness.run_ok();
        assert!(harness
            .state()
            .toasts
            .iter()
            .any(|toast| !toast.error && toast.text == "Test message sent to Discord."));
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
