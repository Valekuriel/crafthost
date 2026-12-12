use egui::{Align, Layout, RichText};

use crate::app::App;
use crate::runtime::Status;
use crate::theme;

impl App {
    pub fn sidebar(&mut self, ui: &mut egui::Ui) {
        let show_list = self.show_server_list;
        self.resources.poll();
        if show_list {
            // Keep the worker measuring the PC, but not a server that is no
            // longer on screen.
            self.resources.watch(None, None);
        }
        let mut go_list = false;
        let all = egui::Frame::new()
            .fill(if show_list {
                theme::CARD_SELECTED
            } else {
                theme::CARD
            })
            .stroke(egui::Stroke::new(
                1.0_f32,
                if show_list {
                    theme::ACCENT.gamma_multiply(0.6)
                } else {
                    theme::LINE
                },
            ))
            .corner_radius(9)
            .inner_margin(egui::Margin::symmetric(11, 9))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    // A real button owns the accessible name, so the row can be
                    // reached with the keyboard and by label-driven tests.
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("All servers")
                                    .size(13.0)
                                    .strong()
                                    .color(theme::TEXT),
                            )
                            .frame(false),
                        )
                        .clicked()
                    {
                        go_list = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(self.cfg.servers.len().to_string())
                                .size(11.0)
                                .color(theme::MUTED),
                        );
                    });
                });
            })
            .response
            .interact(egui::Sense::click());
        if all.clicked() || go_list {
            self.show_server_list = true;
        }
        ui.add_space(8.0);

        ui.horizontal(|ui| {
            ui.label(
                RichText::new("SERVERS")
                    .size(11.0)
                    .strong()
                    .color(theme::MUTED),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(self.cfg.servers.len().to_string())
                        .size(11.0)
                        .color(theme::MUTED),
                );
            });
        });
        ui.add_space(6.0);

        let rows: Vec<(String, String, Status, String, Option<u32>)> = self
            .cfg
            .servers
            .iter()
            .map(|server| {
                let status = self.status_of(&server.id);
                let players = self.runtimes.get(&server.id).and_then(|runtime| {
                    runtime.cache.online_count.or_else(|| {
                        (!runtime.cache.players.is_empty())
                            .then_some(runtime.cache.players.len() as u32)
                    })
                });
                let meta = if server.software.is_empty() || server.version.is_empty() {
                    status.label().to_string()
                } else {
                    format!("{} · {}", server.software, server.version)
                };
                (
                    server.id.clone(),
                    server.name.clone(),
                    status,
                    meta,
                    players,
                )
            })
            .collect();

        let mut pick: Option<String> = None;
        let reserve = if show_list { 104.0 } else { 235.0 };

        theme::scroll_area(
            ui,
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .max_height((ui.available_height() - reserve).max(90.0)),
            |ui| {
                if rows.is_empty() {
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("No servers yet.\nCreate one below.")
                            .size(12.5)
                            .color(theme::MUTED),
                    );
                }
                for (id, name, status, meta, players) in &rows {
                    let selected =
                        !self.show_server_list && self.selected.as_deref() == Some(id.as_str());
                    let fill = if selected {
                        theme::CARD_SELECTED
                    } else {
                        theme::CARD
                    };
                    let frame = egui::Frame::new()
                        .fill(fill)
                        .stroke(egui::Stroke::new(
                            1.0_f32,
                            if selected {
                                theme::ACCENT.gamma_multiply(0.6)
                            } else {
                                theme::LINE
                            },
                        ))
                        .corner_radius(9)
                        .inner_margin(egui::Margin::symmetric(11, 9));

                    let response = frame
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let color = status.color();
                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(10.0, 10.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter().circle_filled(rect.center(), 4.5, color);
                                ui.add_space(2.0);
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new(name).size(13.5).strong().color(theme::TEXT),
                                    );
                                    ui.label(RichText::new(meta).size(10.5).color(theme::MUTED));
                                });
                                if let Some(players) = players.filter(|players| *players > 0) {
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        theme::chip(ui, &players.to_string(), theme::ACCENT);
                                    });
                                }
                            });
                        })
                        .response;

                    let response = response.interact(egui::Sense::click());
                    if response.hovered() && !selected {
                        ui.painter().rect_filled(
                            response.rect,
                            9,
                            theme::CARD_HOVER.gamma_multiply(0.35),
                        );
                    }
                    if response.clicked() {
                        pick = Some(id.clone());
                    }
                    ui.add_space(6.0);
                }
            },
        );

        if let Some(id) = pick {
            self.open_server(&id);
        }

        if !show_list {
            self.resource_panel(ui);
            ui.add_space(6.0);
            if theme::primary_button(ui, "+ New server").clicked() {
                self.open_new_server();
            }
            ui.add_space(4.0);
            if theme::ghost_button(ui, "Import Minecraft world").clicked() {
                self.open_import_menu();
            }
        } else {
            // Keep the existing server-list footer pinned to the bottom.
            ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                ui.add_space(2.0);
                if theme::ghost_button(ui, "Import Minecraft world").clicked() {
                    self.open_import_menu();
                }
                ui.add_space(4.0);
                if theme::primary_button(ui, "+ New server").clicked() {
                    self.open_new_server();
                }
            });
        }
    }
}
