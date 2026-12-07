use egui::{Align, Layout, RichText};

use crate::app::{App, Tab};
use crate::runtime::Status;
use crate::theme;

impl App {
    pub fn sidebar(&mut self, ui: &mut egui::Ui) {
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

        let rows: Vec<(String, String, Status)> = self
            .cfg
            .servers
            .iter()
            .map(|s| (s.id.clone(), s.name.clone(), self.status_of(&s.id)))
            .collect();

        let mut pick: Option<String> = None;

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .max_height(ui.available_height() - 104.0)
            .show(ui, |ui| {
                if rows.is_empty() {
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("No servers yet.\nCreate one below.")
                            .size(12.5)
                            .color(theme::MUTED),
                    );
                }
                for (id, name, status) in &rows {
                    let selected = self.selected.as_deref() == Some(id.as_str());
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
                                    ui.label(RichText::new(status.label()).size(11.0).color(color));
                                });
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
            });

        if let Some(id) = pick {
            self.selected = Some(id.clone());
            if !self.server_ui.contains_key(&id) {
                self.load_server(&id);
            }
            self.tab = Tab::Console;
        }

        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.add_space(2.0);
            if theme::ghost_button(ui, "Import existing folder").clicked() {
                self.import_folder();
            }
            ui.add_space(4.0);
            if theme::primary_button(ui, "+ New server").clicked() {
                self.open_new_server();
            }
        });
    }
}
