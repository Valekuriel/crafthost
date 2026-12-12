//! The separate server-list screen. It shows every configured server as a
//! card, with the same status and actions the server view uses.

use egui::RichText;

use crate::app::{format_duration, App};
use crate::java_runtime;
use crate::minecraft::{JavaInstall, Properties};
use crate::model::ServerConfig;
use crate::runtime::Status;
use crate::theme;

enum ListAction {
    Open,
    Start,
    Stop,
}

fn stat(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.vertical(|ui| {
        ui.label(RichText::new(label).size(9.5).strong().color(theme::MUTED));
        ui.label(RichText::new(value).size(12.5).color(theme::TEXT));
    });
    ui.add_space(18.0);
}

fn server_card(
    ui: &mut egui::Ui,
    app: &App,
    cfg: &ServerConfig,
    action: &mut Option<(String, ListAction)>,
) {
    let status = app.status_of(&cfg.id);
    let players = app.runtimes.get(&cfg.id).and_then(|runtime| {
        runtime.cache.online_count.or_else(|| {
            (!runtime.cache.players.is_empty()).then_some(runtime.cache.players.len() as u32)
        })
    });
    let uptime = app
        .runtimes
        .get(&cfg.id)
        .and_then(|runtime| runtime.uptime_secs());
    let props = Properties::load(&cfg.dir);
    let port = props.port();
    let max_players = props.get_u32("max-players", 20);
    let java = java_runtime::server_runtime(cfg)
        .map(|info| info.manifest.major)
        .or_else(|| app.java_list.first().and_then(JavaInstall::major));

    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new(&cfg.name).size(18.0).strong());
            theme::chip(ui, status.label(), status.color());
            if matches!(status, Status::Starting | Status::Stopping) {
                ui.add(egui::Spinner::new().size(12.0));
            }
        });
        ui.label(
            RichText::new(cfg.dir.to_string_lossy().to_string())
                .size(10.0)
                .color(theme::MUTED),
        );
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if !cfg.software.is_empty() {
                theme::chip(ui, &cfg.software, theme::BLUE);
            }
            if !cfg.version.is_empty() {
                theme::chip(ui, &format!("MC {}", cfg.version), theme::MUTED);
            }
            theme::chip(ui, &format!("port {port}"), theme::MUTED);
            if let Some(java) = java {
                theme::chip(ui, &format!("Java {java}"), theme::MUTED);
            }
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            stat(
                ui,
                "Players",
                &match players {
                    Some(players) => format!("{players} / {max_players}"),
                    None if status.is_active() => "unknown".to_string(),
                    None => "—".to_string(),
                },
            );
            stat(
                ui,
                "Uptime",
                &uptime
                    .map(format_duration)
                    .unwrap_or_else(|| "—".to_string()),
            );
            stat(ui, "Memory", &format!("{} MB", cfg.memory_max_mb));
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if status.is_active() {
                if theme::primary_button(ui, "Open console").clicked() {
                    *action = Some((cfg.id.clone(), ListAction::Open));
                }
                if theme::ghost_button(ui, "Stop").clicked() {
                    *action = Some((cfg.id.clone(), ListAction::Stop));
                }
            } else {
                if theme::primary_button(ui, "Start").clicked() {
                    *action = Some((cfg.id.clone(), ListAction::Start));
                }
                if theme::ghost_button(ui, "Open console").clicked() {
                    *action = Some((cfg.id.clone(), ListAction::Open));
                }
            }
        });
    });
    ui.add_space(10.0);
}

impl App {
    pub fn server_list(&mut self, ui: &mut egui::Ui) {
        let mut open_new = false;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("YOUR LIBRARY")
                        .size(10.0)
                        .strong()
                        .color(theme::ACCENT),
                );
                ui.label(RichText::new("Servers").size(26.0).strong());
                let count = self.cfg.servers.len();
                ui.label(
                    RichText::new(format!(
                        "{} server{} on this computer. Open one to see its console, players, files and backups.",
                        count,
                        if count == 1 { "" } else { "s" }
                    ))
                    .size(12.0)
                    .color(theme::MUTED),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::primary_button(ui, "New server").clicked() {
                    open_new = true;
                }
            });
        });
        ui.add_space(12.0);

        let servers = self.cfg.servers.clone();
        let mut action: Option<(String, ListAction)> = None;
        theme::scroll_area(
            ui,
            egui::ScrollArea::vertical().auto_shrink([false, false]),
            |ui| {
                if ui.available_width() >= 900.0 && servers.len() > 1 {
                    let half = servers.len().div_ceil(2);
                    ui.columns(2, |cols| {
                        for (index, cfg) in servers.iter().enumerate() {
                            let column = if index < half {
                                &mut cols[0]
                            } else {
                                &mut cols[1]
                            };
                            server_card(column, self, cfg, &mut action);
                        }
                    });
                } else {
                    for cfg in &servers {
                        server_card(ui, self, cfg, &mut action);
                    }
                }

                ui.add_space(4.0);
                let response = egui::Frame::new()
                    .fill(theme::CARD)
                    .stroke(egui::Stroke::new(1.0_f32, theme::LINE))
                    .corner_radius(10)
                    .inner_margin(egui::Margin::symmetric(14, 12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("+").size(22.0).color(theme::ACCENT));
                            ui.vertical(|ui| {
                                ui.label(RichText::new("Create a server").size(13.0).strong());
                                ui.label(
                                    RichText::new(
                                        "Vanilla, Paper, Fabric, Forge and more. Crafthost downloads and verifies the jar.",
                                    )
                                    .size(10.5)
                                    .color(theme::MUTED),
                                );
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
        if let Some((id, action)) = action {
            match action {
                ListAction::Open => self.open_server(&id),
                ListAction::Start => self.start_server(&id),
                ListAction::Stop => self.stop_server(&id),
            }
        }
    }
}
