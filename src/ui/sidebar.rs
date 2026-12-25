//! Compact server navigation. Rows are flat and table-like; the selected row
//! gets an amber edge and a quiet fill, not a card.

use egui::{Align, Layout, RichText, Sense, Vec2, WidgetInfo, WidgetType};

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

        let visible_count = self
            .cfg
            .servers
            .iter()
            .filter(|server| self.can_view_server(&server.id))
            .count();
        let mut go_list = false;
        let all = nav_row(ui, "All servers", show_list, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(visible_count.to_string())
                        .size(10.5)
                        .color(theme::muted()),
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
                    .color(theme::muted()),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(visible_count.to_string())
                        .size(9.5)
                        .color(theme::muted()),
                );
            });
        });
        ui.add_space(2.0);

        let rows: Vec<(String, String, Status, String, Option<u32>)> = self
            .cfg
            .servers
            .iter()
            .filter(|server| self.can_view_server(&server.id))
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
                    format!("{} - {}", server.software, server.version)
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
                            .color(theme::muted()),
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

/// One full-width navigable row. The click target is the whole painted row,
/// including its padding; child labels are hover-only and cannot steal it.
fn row_shell(
    ui: &mut egui::Ui,
    label: &str,
    selected: bool,
    height: f32,
    add: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(width, height.max(theme::MIN_HIT_SIZE)),
        Sense::hover(),
    );
    let hovered = ui
        .ctx()
        .pointer_hover_pos()
        .is_some_and(|pointer| rect.contains(pointer));
    let pressed = hovered && ui.input(|input| input.pointer.primary_down());

    let fill = if pressed {
        theme::accent_dim()
    } else if selected {
        theme::card_selected()
    } else if hovered {
        theme::card_hover()
    } else {
        egui::Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 0, fill);
    if selected {
        ui.painter().rect_filled(
            egui::Rect::from_min_size(rect.min, egui::vec2(2.0, rect.height())),
            0,
            theme::accent(),
        );
    }

    let mut row = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(egui::vec2(9.0, 4.0)))
            .layout(Layout::left_to_right(Align::Center)),
    );
    add(&mut row);
    // Register the row after its child labels. Labels keep their hover sense,
    // so a click on the text would otherwise land on a widget with no click
    // handler. This late interaction covers the whole painted row.
    let response = ui.interact(rect, ui.id().with(("sidebar-row", label)), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, label));
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn nav_row(
    ui: &mut egui::Ui,
    label: &str,
    selected: bool,
    right: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    row_shell(ui, &format!("Open {label}"), selected, 32.0, |ui| {
        ui.label(RichText::new(label).size(12.0).strong().color(if selected {
            theme::text_strong()
        } else {
            theme::text()
        }));
        right(ui);
    })
}

fn server_row(
    ui: &mut egui::Ui,
    name: &str,
    meta: &str,
    status: Status,
    players: Option<u32>,
    selected: bool,
) -> egui::Response {
    row_shell(ui, &format!("Open {name}"), selected, 40.0, |ui| {
        let (dot, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
        ui.painter()
            .circle_filled(dot.center(), 3.0, status.color());
        let text_width = (ui.available_width() - 26.0).max(40.0);
        ui.vertical(|ui| {
            ui.set_max_width(text_width);
            ui.add(
                egui::Label::new(RichText::new(name).size(12.0).strong().color(if selected {
                    theme::text_strong()
                } else {
                    theme::text()
                }))
                .truncate(),
            )
            .on_hover_text(name);
            ui.add(
                egui::Label::new(RichText::new(meta).size(9.5).color(theme::muted())).truncate(),
            )
            .on_hover_text(meta);
        });
        if let Some(players) = players.filter(|players| *players > 0) {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(players.to_string())
                        .size(10.5)
                        .strong()
                        .color(theme::accent()),
                );
            });
        }
    })
}
