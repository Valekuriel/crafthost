use egui::{Align2, RichText, Stroke, StrokeKind};

use crate::app::App;
use crate::player_skin;
use crate::runtime::{targetable_player_name, Status};
use crate::theme;

enum PlayersAction {
    Command(String),
    WhitelistAdd(String),
    WhitelistRemove(String),
}

fn action_button(label: &str, color: egui::Color32) -> egui::Button<'static> {
    egui::Button::new(RichText::new(label).size(11.5).color(color))
        .fill(egui::Color32::TRANSPARENT)
        .corner_radius(egui::CornerRadius::ZERO)
}

const HEAD_SIZE: f32 = 24.0;

fn player_head(ui: &mut egui::Ui, texture: Option<egui::TextureHandle>, name: &str) {
    let label = format!("{name} head");
    match texture {
        Some(texture) => {
            let response = ui.add(
                egui::Image::new(&texture).fit_to_exact_size(egui::vec2(HEAD_SIZE, HEAD_SIZE)),
            );
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Image, true, &label));
        }
        None => {
            // A flat initials tile, in the app's own colours. It is deliberately
            // square and border-only, not a rounded avatar card.
            let (rect, response) =
                ui.allocate_exact_size(egui::vec2(HEAD_SIZE, HEAD_SIZE), egui::Sense::hover());
            let painter = ui.painter();
            painter.rect_filled(rect, 0.0, theme::card_color());
            painter.rect_stroke(
                rect,
                0.0,
                Stroke::new(1.0_f32, theme::line()),
                StrokeKind::Inside,
            );
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                player_skin::initials(name),
                egui::FontId::proportional(10.0),
                theme::text(),
            );
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Image, true, &label));
        }
    }
}

fn attempts_label(attempts: u32) -> String {
    if attempts == 1 {
        "1 attempt".to_string()
    } else {
        format!("{attempts} attempts")
    }
}

impl App {
    pub fn players_tab(&mut self, ui: &mut egui::Ui, id: &str) {
        // The moderation card is longer than a 640 px window. Keep every row
        // and action reachable instead of clipping them below the fold.
        theme::scroll_area(
            ui,
            egui::ScrollArea::vertical().auto_shrink([false, false]),
            |ui| self.players_content(ui, id),
        );
    }

    fn players_content(&mut self, ui: &mut egui::Ui, id: &str) {
        // A duplicate config for an already-running folder has no process of
        // its own; show and command the runtime that owns the folder.
        let runtime_id = self.players_runtime_id(id);
        if let Some(error) = self.runtime(&runtime_id).take_whitelist_error() {
            self.toast(error, true);
        }
        let offline = self.server_node_offline(&runtime_id);
        let remote = self.server_is_remote(&runtime_id);
        let port = self
            .server_ui
            .get(&runtime_id)
            .and_then(|ui| ui.started_port)
            .or_else(|| {
                if remote {
                    None
                } else {
                    let cfg = self.cfg.find(&runtime_id).cloned();
                    cfg.map(|cfg| self.cached_properties(&cfg).port())
                }
            })
            .unwrap_or(25565);
        let (players, status, refused, whitelisted, adding, online_count, online_count_at) = {
            let runtime = self.runtime(&runtime_id);
            runtime.refresh();
            if !remote && !offline {
                runtime.probe_players(port);
            }
            runtime.refresh();
            (
                runtime.cache.players.clone(),
                runtime.cache.status,
                runtime.cache.refused.clone(),
                runtime.cache.whitelisted.clone(),
                runtime.cache.whitelist_add.clone(),
                runtime.cache.online_count,
                runtime.cache.online_count_at,
            )
        };
        // A count older than 15 seconds is not evidence that nobody is online.
        let fresh_count = online_count.filter(|_| {
            online_count_at.is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(15))
        });
        let known_count = if players.is_empty() {
            fresh_count
        } else {
            Some(
                fresh_count
                    .unwrap_or(players.len() as u32)
                    .max(players.len() as u32),
            )
        };
        // A refused player can still be let in another way (OP, or the
        // whitelist turned off). Never label a name "not on the server" while
        // it is online; the stored row returns if the player leaves.
        let refused: Vec<_> = refused
            .into_iter()
            .filter(|entry| {
                !players
                    .iter()
                    .any(|player| player.name.eq_ignore_ascii_case(&entry.name))
            })
            .collect();
        // The add has a runtime-owned deadline; keep repainting so it can
        // expire even when the server is silent.
        if adding.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs(1));
        }

        let mut action: Option<PlayersAction> = None;
        let mut refresh_faces = false;
        let mut moderation_name = self
            .server_ui
            .get(id)
            .map(|state| state.moderation_name.clone())
            .unwrap_or_default();

        if offline {
            theme::inset().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(format!(
                        "Node offline - last contact {}. Showing the last known players and state.",
                        self.server_last_contact_label(&runtime_id)
                    ))
                    .size(11.0)
                    .color(theme::red()),
                );
            });
            ui.add_space(4.0);
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new("Online players").size(14.0).strong());
            match known_count {
                Some(count) => {
                    theme::chip(ui, &format!("{count} online"), theme::accent());
                }
                None => {
                    theme::chip(ui, "online count unknown", theme::muted());
                }
            }
            if !status.is_active() {
                theme::chip(ui, "server offline", theme::muted());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("Refresh").size(12.0).color(theme::muted()),
                        )
                        .fill(egui::Color32::TRANSPARENT),
                    )
                    .clicked()
                {
                    if !offline {
                        if remote {
                            self.refresh_remote_server(&runtime_id);
                        } else {
                            self.runtime(&runtime_id).request_player_probe();
                        }
                        if self.runtime(&runtime_id).can_accept_commands() {
                            action = Some(PlayersAction::Command("list".to_string()));
                        }
                    }
                    refresh_faces = true;
                }
            });
        });
        if let Some(peak) = self.saved_player_peak(&id) {
            ui.label(
                RichText::new(format!(
                    "Most players online: {}",
                    crate::player_peaks::format_peak(peak.players, peak.at)
                ))
                .size(10.5)
                .color(theme::muted()),
            );
        }
        if refresh_faces {
            self.player_faces.retry_failed();
        }
        if let Some(count) = known_count {
            if !players.is_empty() && count as usize > players.len() {
                ui.label(
                    RichText::new(format!(
                        "The server says {count} players are online; names are known for {} of them.",
                        players.len()
                    ))
                    .size(10.5)
                    .color(theme::muted()),
                );
            }
        }
        ui.add_space(4.0);

        theme::inset().show(ui, |ui| {
            ui.set_width(ui.available_width());
            if players.is_empty() {
                let message = if !status.is_active() {
                    "Start the server to see who connects.".to_string()
                } else {
                    match known_count {
                        Some(0) => {
                            "Nobody is connected right now. The server's own status ping says 0 players."
                                .to_string()
                        }
                        Some(count) => format!(
                            "The server says {count} player{} are online, but it did not give their names. A reattached server has no console input; the count still comes from the server itself.",
                            if count == 1 { "" } else { "s" }
                        ),
                        None => {
                            "Online count unknown. Crafthost could not query the server, so this does not mean nobody is connected."
                                .to_string()
                        }
                    }
                };
                ui.label(RichText::new(message).size(12.5).color(theme::muted()));
            } else {
                egui::Grid::new("players_grid")
                    .num_columns(4)
                    .spacing([24.0, 8.0])
                    .show(ui, |ui| {
                        for header in ["", "Player", "Joined", "Actions"] {
                            ui.label(
                                RichText::new(header).size(11.0).color(theme::muted()).strong(),
                            );
                        }
                        ui.end_row();
                        for player in &players {
                            let actionable = targetable_player_name(&player.name) && !offline;
                            let hint = "This name cannot be sent as one player command.";
                            let texture = self.player_faces.texture(ui.ctx(), &player.name);
                            player_head(ui, texture, &player.name);
                            ui.label(RichText::new(&player.name).size(13.0).color(theme::text()));
                            ui.label(
                                RichText::new(&player.joined).size(12.0).color(theme::muted()),
                            );
                            ui.horizontal(|ui| {
                                if ui
                                    .add_enabled(actionable, action_button("Op", theme::muted()))
                                    .on_disabled_hover_text(hint)
                                    .clicked()
                                {
                                    action =
                                        Some(PlayersAction::Command(format!("op {}", player.name)));
                                }
                                if ui
                                    .add_enabled(actionable, action_button("Kick", theme::red()))
                                    .on_disabled_hover_text(hint)
                                    .clicked()
                                {
                                    action = Some(PlayersAction::Command(format!(
                                        "kick {}",
                                        player.name
                                    )));
                                }
                            });
                            ui.end_row();
                        }
                    });
            }
        });

        if !refused.is_empty() {
            ui.add_space(10.0);
            theme::card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Refused joins").size(13.0).strong());
                    theme::chip(ui, &refused.len().to_string(), theme::accent());
                    ui.label(
                        RichText::new("not on the server")
                            .size(10.5)
                            .color(theme::muted()),
                    );
                    if let Some(name) = &adding {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!("Adding {name}..."))
                                    .size(10.5)
                                    .color(theme::muted()),
                            );
                        });
                    }
                });
                ui.label(
                    RichText::new(
                        "These players tried to join but are not whitelisted. Nothing is \
                         whitelisted automatically.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
                ui.add_space(4.0);
                egui::Grid::new("refused_joins_grid")
                    .num_columns(4)
                    .spacing([24.0, 8.0])
                    .show(ui, |ui| {
                        for header in ["Player", "Tried", "Attempts", "Actions"] {
                            ui.label(
                                RichText::new(header)
                                    .size(11.0)
                                    .color(theme::muted())
                                    .strong(),
                            );
                        }
                        ui.end_row();
                        for entry in &refused {
                            let actionable = targetable_player_name(&entry.name) && !offline;
                            let running = status == Status::Running && !offline;
                            let can_whitelist = actionable && running && adding.is_none();
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(&entry.name).size(13.0).color(theme::text()),
                                );
                                if let Some(error) = &entry.error {
                                    ui.label(RichText::new(error).size(10.5).color(theme::red()));
                                }
                            });
                            let mut hover = entry.reason.clone();
                            if let Some(uuid) = &entry.uuid {
                                hover.push_str(&format!("\nUUID: {uuid}"));
                            }
                            ui.label(RichText::new(&entry.at).size(12.0).color(theme::muted()))
                                .on_hover_text(hover);
                            ui.label(
                                RichText::new(attempts_label(entry.attempts))
                                    .size(12.0)
                                    .color(theme::muted()),
                            );
                            ui.horizontal(|ui| {
                                let whitelist_hint = if !actionable {
                                    "This name cannot be sent as one player command."
                                } else if !running {
                                    "Start the server before changing players."
                                } else {
                                    "Wait for the previous whitelist add to finish."
                                };
                                let mut response = ui.add_enabled(
                                    can_whitelist,
                                    action_button("Add to whitelist", theme::accent()),
                                );
                                if !can_whitelist {
                                    response = response.on_disabled_hover_text(whitelist_hint);
                                }
                                if response.clicked() {
                                    action = Some(PlayersAction::WhitelistAdd(entry.name.clone()));
                                }
                                let can_op = actionable && running;
                                let mut response =
                                    ui.add_enabled(can_op, action_button("OP", theme::muted()));
                                if !can_op {
                                    response = response.on_disabled_hover_text(if !actionable {
                                        "This name cannot be sent as one player command."
                                    } else {
                                        "Start the server before changing players."
                                    });
                                }
                                if response.clicked() {
                                    action =
                                        Some(PlayersAction::Command(format!("op {}", entry.name)));
                                }
                            });
                            ui.end_row();
                        }
                    });
                ui.label(
                    RichText::new(
                        "Whitelisting here adds only that name; it never turns the whitelist on.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
            });
        }

        if !whitelisted.is_empty() {
            ui.add_space(10.0);
            theme::card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Whitelisted").size(13.0).strong());
                    theme::chip(ui, &whitelisted.len().to_string(), theme::accent());
                    ui.label(
                        RichText::new("on the server's whitelist")
                            .size(10.5)
                            .color(theme::muted()),
                    );
                });
                ui.add_space(3.0);
                ui.horizontal_wrapped(|ui| {
                    for name in &whitelisted {
                        theme::chip(ui, name, theme::muted());
                    }
                });
            });
        }

        ui.add_space(10.0);
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Player moderation").size(13.0).strong());
            ui.label(
                RichText::new(
                    "Whitelist add also works for offline-mode names; the other actions run a live server command.",
                )
                .size(11.0)
                .color(theme::muted()),
            );
            ui.add_space(4.0);
            theme::field(ui, "Player name", "Steve", &mut moderation_name);
            ui.add_space(4.0);

            let name = moderation_name.trim();
            // Minecraft names are one token. Do not build a command from a
            // multi-word value that the server would parse as extra arguments.
            let one_name = targetable_player_name(name);
            let online = status == Status::Running && !offline;
            let enabled = online && one_name;
            let hint = if !one_name {
                "That name cannot be sent as one player command."
            } else {
                match status {
                    Status::Starting | Status::Stopping => "Wait until the server is Running.",
                    Status::Running => "Enter one player name first.",
                    _ => "Start the server before changing players.",
                }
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
                    let color = if danger { theme::red() } else { theme::text() };
                    let response = ui.add_enabled(
                        enabled,
                        egui::Button::new(RichText::new(label).size(11.5).color(color))
                            .fill(theme::card_color())
                            .corner_radius(egui::CornerRadius::ZERO),
                    );
                    if response.on_disabled_hover_text(hint).clicked() {
                        action = Some(match verb {
                            "whitelist add" => PlayersAction::WhitelistAdd(name.to_string()),
                            "whitelist remove" => PlayersAction::WhitelistRemove(name.to_string()),
                            _ => PlayersAction::Command(format!("{verb} {name}")),
                        });
                    }
                }
            });
            ui.add_space(3.0);
            ui.label(
                RichText::new(
                    "The online list above is read from the server log. In offline mode, Whitelist \
                     add writes the offline UUID to whitelist.json and reloads it; the other actions \
                     are sent to the running server.",
                )
                .size(10.5)
                .color(theme::muted()),
            );
        });

        if let Some(state) = self.server_ui.get_mut(id) {
            state.moderation_name = moderation_name;
        }
        if let Some(action) = action {
            match action {
                PlayersAction::Command(command) => {
                    self.send_players_command(id, &command);
                }
                PlayersAction::WhitelistAdd(name) => self.whitelist_player(id, &name),
                PlayersAction::WhitelistRemove(name) => self.whitelist_remove_player(id, &name),
            }
        }
    }
}
