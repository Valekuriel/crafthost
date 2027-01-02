use egui::RichText;

use crate::app::App;
use crate::theme;

use super::common::{card_header, help_text};

impl App {
    /// Settings card for the Discord bot: target computer or paired node,
    /// token storage, Gateway status and the commands from the content package.
    pub fn discord_bot_card(&mut self, ui: &mut egui::Ui) {
        let content = self
            .discord_bot
            .content_override
            .clone()
            .unwrap_or_else(crate::discord::active_content);
        let from_package = self.discord_bot.content_override.is_some()
            || crate::content_packages::active_discord_bot().is_some();
        let commands = content
            .commands
            .iter()
            .map(|command| format!("/{}", command.name))
            .collect::<Vec<_>>()
            .join(", ");
        let target = self.cfg.discord_bot.target_node_id.clone();
        let nodes: Vec<(String, String)> = self
            .nodes
            .nodes
            .iter()
            .filter(|record| !record.is_disabled())
            .map(|record| (record.id.clone(), record.name.clone()))
            .collect();
        let target_name = nodes
            .iter()
            .find(|(id, _)| id == &target)
            .map(|(_, name)| name.clone());
        let mut select_target: Option<String> = None;
        let mut save_token = false;
        let mut remove_token = false;
        let mut open_url: Option<String> = None;

        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "Discord bot",
                "Show server status and control servers from Discord",
                |_| {},
            );
            ui.label(
                RichText::new(format!(
                    "Commands from {}: {}",
                    if from_package {
                        "the content package"
                    } else {
                        "the built-in list"
                    },
                    commands
                ))
                .size(10.5)
                .color(theme::muted()),
            );
            if !from_package {
                help_text(
                    ui,
                    "The installed content package has no Discord bot manifest yet. Update the content package to change commands and switches.",
                );
            }
            ui.add_space(4.0);
            ui.label(
                RichText::new("Run bot on")
                    .size(11.0)
                    .color(theme::muted()),
            );
            ui.horizontal_wrapped(|ui| {
                if target.is_empty() {
                    theme::chip(ui, "This computer", theme::accent());
                } else if theme::ghost_button(ui, "This computer").clicked() {
                    select_target = Some(String::new());
                }
                for (id, name) in &nodes {
                    if &target == id {
                        theme::chip(ui, name, theme::accent());
                    } else if theme::ghost_button(ui, name).clicked() {
                        select_target = Some(id.clone());
                    }
                }
                if !target.is_empty() && target_name.is_none() {
                    theme::chip(ui, &format!("Missing node: {target}"), theme::red());
                }
            });
            if !target.is_empty() {
                ui.label(
                    RichText::new(
                        "A paired node runs its own bot for its servers. The token travels over the authenticated node connection with the pinned certificate and is stored in that node's secret store.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
            }
            ui.add_space(4.0);
            if self.discord_bot.token_present {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!("Saved token: {}", self.discord_bot.token_hint))
                            .size(11.0)
                            .color(theme::text()),
                    );
                    if theme::ghost_button(ui, "Remove token").clicked() {
                        remove_token = true;
                    }
                });
            } else {
                ui.label(
                    RichText::new("No bot token saved.")
                        .size(11.0)
                        .color(theme::muted()),
                );
            }
            ui.add(
                egui::TextEdit::singleline(&mut self.discord_bot.token_input)
                    .hint_text(if self.discord_bot.token_present {
                        "Paste a new token to replace the saved token"
                    } else {
                        "Discord bot token"
                    })
                    .password(true)
                    .desired_width(f32::INFINITY),
            );
            ui.horizontal_wrapped(|ui| {
                if theme::primary_button_enabled(
                    ui,
                    if self.discord_bot.token_present {
                        "Replace token"
                    } else {
                        "Save token"
                    },
                    !self.discord_bot.token_input.trim().is_empty(),
                )
                .clicked()
                {
                    save_token = true;
                }
                if let Some(url) = crate::discord::invite_url(&content.application_id) {
                    if theme::ghost_button(ui, "Add bot to Discord").clicked() {
                        open_url = Some(url);
                    }
                }
            });
            if crate::discord::invite_url(&content.application_id).is_none() {
                help_text(
                    ui,
                    "No invite button: the content package does not set an application id. Add the bot with its invite link from the Discord Developer Portal.",
                );
            }
            let storage_label = match self.discord_bot.storage {
                Some(crate::secret_store::SecretLocation::Keyring) => {
                    "the system keyring (Linux Secret Service)"
                }
                Some(crate::secret_store::SecretLocation::FileFallback) => {
                    "a private file that only this user can read, because the Linux Secret Service is not available"
                }
                _ => crate::platform::secret_storage_label(),
            };
            help_text(
                ui,
                &format!(
                    "The token is a password. Crafthost keeps it in {storage_label}. It is never in the content package, the config file or logs. Only Discord users with Manage Server can start or stop a server."
                ),
            );
            ui.add_space(4.0);
            if target.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("Status")
                            .size(11.0)
                            .color(theme::muted()),
                    );
                    let status = &self.discord_bot.status;
                    let color = match status {
                        crate::discord::BotStatus::Online { .. } => theme::accent(),
                        crate::discord::BotStatus::Error { .. } => theme::red(),
                        _ => theme::muted(),
                    };
                    theme::chip(ui, &status.label(), color);
                });
                if let Some(detail) = self.discord_bot.status.detail() {
                    ui.label(
                        RichText::new(detail)
                            .size(10.5)
                            .color(theme::muted()),
                    );
                }
            } else {
                ui.label(
                    RichText::new(match &self.discord_bot.node_message {
                        Some(message) => message.clone(),
                        None => "No token handed to this node yet. Save a token to send it.".to_string(),
                    })
                    .size(10.5)
                    .color(theme::muted()),
                );
            }
            if let Some(error) = &self.discord_bot.error {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(error)
                        .size(10.5)
                        .color(theme::red()),
                );
            }
        });

        if let Some(node_id) = select_target {
            self.discord_select_target(&node_id);
        }
        if save_token {
            self.discord_save_token();
        }
        if remove_token {
            self.discord_remove_token();
        }
        if let Some(url) = open_url {
            if let Err(error) = (self.panel_url_opener)(&url) {
                self.discord_bot.error = Some(error);
            }
        }
    }
}
