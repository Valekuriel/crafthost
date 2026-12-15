//! Dense server library. One row per server, table columns instead of cards.

use egui::{Align, Layout, RichText};

use crate::app::{format_duration, App};
use crate::minecraft::{JavaInstall, Properties};
use crate::model::ServerConfig;
use crate::theme;

enum ListAction {
    Open,
    Start,
    Stop,
}

const STATUS_W: f32 = 82.0;
const PLAYERS_W: f32 = 64.0;
const UPTIME_W: f32 = 70.0;
const MEMORY_W: f32 = 82.0;
const ACTIONS_W: f32 = 164.0;
const ROW_H: f32 = 46.0;

fn col(ui: &mut egui::Ui, width: f32, add: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, ROW_H),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_height(ROW_H);
            ui.set_min_width(width);
            ui.set_max_width(width);
            add(ui);
        },
    );
}

fn header_cell(ui: &mut egui::Ui, width: f32, text: &str) {
    col(ui, width, |ui| {
        ui.label(RichText::new(text).size(9.0).strong().color(theme::muted()));
    });
}

fn server_row(
    ui: &mut egui::Ui,
    app: &App,
    cfg: &ServerConfig,
    action: &mut Option<(String, ListAction)>,
) {
    let status = app.status_of(&cfg.id);
    let offline = app.server_node_offline(&cfg.id);
    let remote = app.server_is_remote(&cfg.id);
    let players = app.runtimes.get(&cfg.id).and_then(|runtime| {
        runtime.cache.online_count.or_else(|| {
            (!runtime.cache.players.is_empty()).then_some(runtime.cache.players.len() as u32)
        })
    });
    let uptime = app
        .runtimes
        .get(&cfg.id)
        .and_then(|runtime| runtime.uptime_secs());
    let props = if remote {
        app.server_ui
            .get(&cfg.id)
            .filter(|ui| ui.props_loaded)
            .map(|ui| ui.props.clone())
            .unwrap_or_else(|| Properties::from_text(""))
    } else {
        Properties::load(&cfg.dir)
    };
    let port = props.port();
    let max_players = props.get_u32("max-players", 20);
    let java = app
        .node
        .server_java_runtime(cfg)
        .map(|info| info.manifest.major)
        .or_else(|| app.java_list.first().and_then(JavaInstall::major));

    egui::Frame::new()
        .fill(egui::Color32::TRANSPARENT)
        .inner_margin(egui::Margin::symmetric(0, 0))
        .show(ui, |ui| {
            let rect = ui.max_rect();
            ui.painter().hline(
                rect.x_range(),
                rect.bottom() - 0.5,
                egui::Stroke::new(1.0_f32, theme::line()),
            );
            ui.horizontal(|ui| {
                let fixed = STATUS_W + PLAYERS_W + UPTIME_W + MEMORY_W + ACTIONS_W + 5.0 * 6.0;
                let name_w = (ui.available_width() - fixed).max(150.0);
                col(ui, name_w, |ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new(&cfg.name).size(13.0).strong());
                        let meta = if offline {
                            format!(
                                "Node offline - last contact {} - last state {}",
                                app.server_last_contact_label(&cfg.id),
                                status.label()
                            )
                        } else if cfg.software.is_empty() || cfg.version.is_empty() {
                            cfg.dir.to_string_lossy().to_string()
                        } else {
                            format!("{} - Minecraft {} - port {port}", cfg.software, cfg.version)
                        };
                        ui.add(
                            egui::Label::new(RichText::new(meta).size(9.5).color(theme::muted()))
                                .truncate(),
                        );
                    });
                });
                col(ui, STATUS_W, |ui| {
                    ui.horizontal(|ui| {
                        let (dot, _) =
                            ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                        ui.painter().circle_filled(
                            dot.center(),
                            3.0,
                            if offline {
                                theme::red()
                            } else {
                                status.color()
                            },
                        );
                        ui.label(
                            RichText::new(if offline {
                                "Node offline"
                            } else {
                                status.label()
                            })
                            .size(10.5)
                            .color(if offline {
                                theme::red()
                            } else {
                                status.color()
                            }),
                        );
                    });
                });
                col(ui, PLAYERS_W, |ui| {
                    let text = match players {
                        Some(players) => format!("{players} / {max_players}"),
                        None if status.is_active() => "-".to_string(),
                        None => "0 / ".to_string() + &max_players.to_string(),
                    };
                    ui.label(RichText::new(text).size(10.5).color(theme::text()));
                });
                col(ui, UPTIME_W, |ui| {
                    ui.label(
                        RichText::new(
                            uptime
                                .map(format_duration)
                                .unwrap_or_else(|| "-".to_string()),
                        )
                        .size(10.5)
                        .color(theme::muted()),
                    );
                });
                col(ui, MEMORY_W, |ui| {
                    ui.label(
                        RichText::new(format!("{} MB", cfg.memory_max_mb))
                            .size(10.5)
                            .color(theme::muted()),
                    )
                    .on_hover_text(format!(
                        "Java {}",
                        java.map(|j| j.to_string())
                            .unwrap_or_else(|| "unknown".to_string())
                    ));
                });
                ui.allocate_ui_with_layout(
                    egui::vec2(ACTIONS_W, ROW_H),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        if offline {
                            if theme::ghost_button(ui, "Open console").clicked() {
                                *action = Some((cfg.id.clone(), ListAction::Open));
                            }
                            ui.label(RichText::new("Offline").size(10.0).color(theme::red()));
                        } else if status.is_active() {
                            if theme::ghost_button(ui, "Stop").clicked() {
                                *action = Some((cfg.id.clone(), ListAction::Stop));
                            }
                            if theme::ghost_button(ui, "Open console").clicked() {
                                *action = Some((cfg.id.clone(), ListAction::Open));
                            }
                        } else {
                            if theme::ghost_button(ui, "Open console").clicked() {
                                *action = Some((cfg.id.clone(), ListAction::Open));
                            }
                            if theme::primary_button(ui, "Start").clicked() {
                                *action = Some((cfg.id.clone(), ListAction::Start));
                            }
                        }
                    },
                );
            });
        });
}

impl App {
    pub fn server_list(&mut self, ui: &mut egui::Ui) {
        let mut open_new = false;
        let mut open_assistant = false;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("YOUR LIBRARY")
                        .size(9.0)
                        .strong()
                        .color(theme::accent()),
                );
                theme::heading(ui, "Servers");
                let count = self
                    .cfg
                    .servers
                    .iter()
                    .filter(|server| self.can_view_server(&server.id))
                    .count();
                ui.label(
                    RichText::new(format!(
                        "{} server{} on this computer. Select one to open its console, players, files and backups.",
                        count,
                        if count == 1 { "" } else { "s" }
                    ))
                    .size(10.5)
                    .color(theme::muted()),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::primary_button(ui, "Server Assistant").clicked() {
                    open_assistant = true;
                }
                if theme::ghost_button(ui, "New server").clicked() {
                    open_new = true;
                }
            });
        });
        ui.add_space(theme::GROUP_GAP);

        let servers: Vec<ServerConfig> = self
            .cfg
            .servers
            .iter()
            .filter(|server| self.can_view_server(&server.id))
            .cloned()
            .collect();
        let mut action: Option<(String, ListAction)> = None;
        theme::scroll_area(
            ui,
            egui::ScrollArea::vertical().auto_shrink([false, false]),
            |ui| {
                ui.horizontal(|ui| {
                    let fixed = STATUS_W + PLAYERS_W + UPTIME_W + MEMORY_W + ACTIONS_W + 5.0 * 6.0;
                    let name_w = (ui.available_width() - fixed).max(150.0);
                    header_cell(ui, name_w, "SERVER");
                    header_cell(ui, STATUS_W, "STATUS");
                    header_cell(ui, PLAYERS_W, "PLAYERS");
                    header_cell(ui, UPTIME_W, "UPTIME");
                    header_cell(ui, MEMORY_W, "MEMORY");
                    header_cell(ui, ACTIONS_W, "ACTIONS");
                });
                for cfg in &servers {
                    server_row(ui, self, cfg, &mut action);
                }

                ui.add_space(theme::GROUP_GAP);
                let response = egui::Frame::new()
                    .fill(egui::Color32::TRANSPARENT)
                    .stroke(egui::Stroke::new(1.0_f32, theme::line()))
                    .inner_margin(egui::Margin::symmetric(10, 9))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("+").size(18.0).color(theme::accent()));
                            ui.vertical(|ui| {
                                ui.label(RichText::new("Create a server").size(12.0).strong());
                                ui.label(
                                    RichText::new(
                                        "Vanilla, Paper, Fabric, Forge and more. Crafthost downloads and verifies the jar.",
                                    )
                                    .size(10.0)
                                    .color(theme::muted()),
                                );
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(RichText::new("Open").size(10.5).color(theme::muted()));
                            });
                        });
                    })
                    .response
                    .interact(egui::Sense::click());
                if response.clicked() {
                    open_new = true;
                }
            },
        );

        if open_new {
            self.open_new_server();
        }
        if open_assistant {
            self.open_server_assistant();
        }
        if let Some((id, action)) = action {
            match action {
                ListAction::Open => self.open_server(&id),
                ListAction::Start => self.start_server(&id),
                ListAction::Stop => self.stop_server(&id),
            }
        }
    }
}
