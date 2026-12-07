use egui::RichText;

use crate::app::App;
use crate::theme;

/// A live player name is one token. This also keeps a rendered chat-style line
/// from becoming the target of an Op or Kick command.
fn single_player_name(name: &str) -> bool {
    !name.is_empty() && !name.chars().any(char::is_whitespace)
}

impl App {
    pub fn players_tab(&mut self, ui: &mut egui::Ui, id: &str) {
        let (players, status) = {
            let runtime = self.runtime(id);
            runtime.refresh();
            (runtime.cache.players.clone(), runtime.cache.status)
        };

        let mut command: Option<String> = None;
        let mut moderation_name = self
            .server_ui
            .get(id)
            .map(|state| state.moderation_name.clone())
            .unwrap_or_default();

        ui.horizontal(|ui| {
            ui.label(RichText::new("Online players").size(14.0).strong());
            theme::chip(ui, &format!("{} online", players.len()), theme::ACCENT);
            if !status.is_active() {
                theme::chip(ui, "server offline", theme::MUTED);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(RichText::new("Refresh").size(12.0).color(theme::MUTED))
                            .fill(egui::Color32::TRANSPARENT),
                    )
                    .clicked()
                {
                    command = Some("list".to_string());
                }
            });
        });
        ui.add_space(4.0);

        theme::inset().show(ui, |ui| {
            ui.set_width(ui.available_width());
            if players.is_empty() {
                ui.label(
                    RichText::new(if status.is_active() {
                        "Nobody is connected right now. Player joins and leaves show up here instantly."
                    } else {
                        "Start the server to see who connects."
                    })
                    .size(12.5)
                    .color(theme::MUTED),
                );
            } else {
                egui::Grid::new("players_grid")
                    .num_columns(3)
                    .spacing([24.0, 8.0])
                    .show(ui, |ui| {
                        for header in ["Player", "Joined", "Actions"] {
                            ui.label(
                                RichText::new(header).size(11.0).color(theme::MUTED).strong(),
                            );
                        }
                        ui.end_row();
                        for player in &players {
                            let actionable = single_player_name(&player.name);
                            let hint = "This log line is not a single player name; use Player moderation below.";
                            ui.label(RichText::new(&player.name).size(13.0).color(theme::TEXT));
                            ui.label(
                                RichText::new(&player.joined).size(12.0).color(theme::MUTED),
                            );
                            ui.horizontal(|ui| {
                                if ui
                                    .add_enabled(
                                        actionable,
                                        egui::Button::new(
                                            RichText::new("Op").size(11.5).color(theme::MUTED),
                                        )
                                        .fill(egui::Color32::TRANSPARENT)
                                        .corner_radius(5),
                                    )
                                    .on_disabled_hover_text(hint)
                                    .clicked()
                                {
                                    command = Some(format!("op {}", player.name));
                                }
                                if ui
                                    .add_enabled(
                                        actionable,
                                        egui::Button::new(
                                            RichText::new("Kick").size(11.5).color(theme::RED),
                                        )
                                        .fill(egui::Color32::TRANSPARENT)
                                        .corner_radius(5),
                                    )
                                    .on_disabled_hover_text(hint)
                                    .clicked()
                                {
                                    command = Some(format!("kick {}", player.name));
                                }
                            });
                            ui.end_row();
                        }
                    });
            }
        });

        ui.add_space(10.0);
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Player moderation").size(13.0).strong());
            ui.label(
                RichText::new("Runs a live server command; no files are edited directly.")
                    .size(11.0)
                    .color(theme::MUTED),
            );
            ui.add_space(4.0);
            theme::field(ui, "Player name", "Steve", &mut moderation_name);
            ui.add_space(4.0);

            let name = moderation_name.trim();
            // Minecraft names are one token. Do not build a command from a
            // multi-word value that the server would parse as extra arguments.
            let one_name = single_player_name(name);
            let online = status == crate::runtime::Status::Running;
            let enabled = online && one_name;
            let hint = match status {
                crate::runtime::Status::Starting | crate::runtime::Status::Stopping => {
                    "Wait until the server is Running."
                }
                crate::runtime::Status::Running => "Enter one player name first.",
                _ => "Start the server before changing players.",
            };
            ui.horizontal(|ui| {
                for (label, verb, danger) in [
                    ("Whitelist add", "whitelist add", false),
                    ("Whitelist remove", "whitelist remove", false),
                    ("Make op", "op", false),
                    ("Remove op", "deop", false),
                    ("Ban", "ban", true),
                    ("Pardon", "pardon", false),
                ] {
                    let color = if danger { theme::RED } else { theme::TEXT };
                    let response = ui.add_enabled(
                        enabled,
                        egui::Button::new(RichText::new(label).size(11.5).color(color))
                            .fill(egui::Color32::from_rgb(42, 48, 55))
                            .corner_radius(6),
                    );
                    if response.on_disabled_hover_text(hint).clicked() {
                        command = Some(format!("{verb} {name}"));
                    }
                }
            });
            ui.add_space(3.0);
            ui.label(
                RichText::new(
                    "The online list above is read from the server log; these actions are sent \
                     to the running server so Mojang UUIDs, ops.json and whitelist.json stay consistent.",
                )
                .size(10.5)
                .color(theme::MUTED),
            );
        });

        if let Some(state) = self.server_ui.get_mut(id) {
            state.moderation_name = moderation_name;
        }
        if let Some(command) = command {
            self.send_command(id, &command);
        }
    }
}
