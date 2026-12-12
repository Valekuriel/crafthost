//! Compact server navigation. Rows are flat and table-like; the selected row
//! gets an amber edge and a quiet fill, not a card.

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
        let all = nav_row(ui, "All servers", show_list, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(self.cfg.servers.len().to_string())
                        .size(10.5)
                        .color(theme::MUTED),
                );
            });
        });
        if all.clicked() {
            go_list = true;
        }
        if go_list {
            self.show_server_list = true;
        }

        ui.add_space(theme::GROUP_GAP);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("SERVERS")
                    .size(9.0)
                    .strong()
                    .color(theme::MUTED),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(self.cfg.servers.len().to_string())
                        .size(9.5)
                        .color(theme::MUTED),
                );
            });
        });
        ui.add_space(2.0);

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
        let reserve = if show_list { 92.0 } else { 248.0 };
        theme::scroll_area(
            ui,
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .max_height((ui.available_height() - reserve).max(80.0)),
            |ui| {
                if rows.is_empty() {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("No servers yet.\nCreate one below.")
                            .size(11.0)
                            .color(theme::MUTED),
                    );
                }
                for (id, name, status, meta, players) in &rows {
                    let selected =
                        !self.show_server_list && self.selected.as_deref() == Some(id.as_str());
                    let response = server_row(ui, name, meta, *status, *players, selected);
                    if response.clicked() {
                        pick = Some(id.clone());
                    }
                }
            },
        );

        if let Some(id) = pick {
            self.open_server(&id);
        }

        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            if theme::ghost_button(ui, "Import Minecraft world")
                .on_hover_text("Import a world folder or server folder")
                .clicked()
            {
                self.open_import_menu();
            }
            ui.add_space(4.0);
            if theme::primary_button(ui, "+ New server").clicked() {
                self.open_new_server();
            }
            ui.add_space(8.0);
            if !show_list {
                self.resource_panel(ui);
            }
        });
    }
}

fn nav_row(
    ui: &mut egui::Ui,
    label: &str,
    selected: bool,
    right: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    let frame = egui::Frame::new()
        .fill(if selected {
            theme::CARD_SELECTED
        } else {
            egui::Color32::TRANSPARENT
        })
        .inner_margin(egui::Margin::symmetric(9, 6));
    let response = frame
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let text = ui.add(
                    egui::Button::new(RichText::new(label).size(12.0).strong().color(
                        if selected {
                            theme::TEXT_STRONG
                        } else {
                            theme::TEXT
                        },
                    ))
                    .frame(false),
                );
                right(ui);
                text
            })
            .inner
        })
        .inner;
    if selected {
        let rect = response.rect;
        ui.painter().rect_filled(
            egui::Rect::from_min_size(rect.min, egui::vec2(2.0, rect.height())),
            0,
            theme::ACCENT,
        );
    }
    response.interact(egui::Sense::click())
}

fn server_row(
    ui: &mut egui::Ui,
    name: &str,
    meta: &str,
    status: Status,
    players: Option<u32>,
    selected: bool,
) -> egui::Response {
    let frame = egui::Frame::new()
        .fill(if selected {
            theme::CARD_SELECTED
        } else {
            egui::Color32::TRANSPARENT
        })
        .inner_margin(egui::Margin::symmetric(9, 6));
    let response = frame
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (dot, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                ui.painter()
                    .circle_filled(dot.center(), 3.0, status.color());
                ui.vertical(|ui| {
                    ui.label(RichText::new(name).size(12.0).strong().color(if selected {
                        theme::TEXT_STRONG
                    } else {
                        theme::TEXT
                    }));
                    ui.label(RichText::new(meta).size(9.5).color(theme::MUTED));
                });
                if let Some(players) = players.filter(|players| *players > 0) {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(players.to_string())
                                .size(10.5)
                                .strong()
                                .color(theme::ACCENT),
                        );
                    });
                }
            });
            ui.add_space(1.0);
        })
        .response;
    if selected {
        let rect = response.rect;
        ui.painter().rect_filled(
            egui::Rect::from_min_size(rect.min, egui::vec2(2.0, rect.height())),
            0,
            theme::ACCENT,
        );
    }
    let response = response.interact(egui::Sense::click());
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}
