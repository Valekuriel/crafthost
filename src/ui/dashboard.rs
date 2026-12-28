//! The Dashboard tab: one row for every server, with current CPU, RAM and disk
//! and the peaks since the app started. It is an overview, not the live console.

use egui::{RichText, Stroke};

use crate::app::App;
use crate::dashboard::{dashboard_row, DashboardRow};
use crate::theme;

impl App {
    pub fn dashboard_tab(&mut self, ui: &mut egui::Ui, id: &str) {
        self.dashboard.poll();
        let mut rows: Vec<(String, DashboardRow, String)> = Vec::new();
        for server in self
            .cfg
            .servers
            .iter()
            .filter(|server| self.can_view_server(&server.id))
        {
            let status = self.status_of(&server.id);
            let running = status.is_active();
            let view = self.dashboard.view(&server.id, running);
            let peaks = self
                .dashboard_peaks
                .get(&server.id)
                .cloned()
                .unwrap_or_default();
            rows.push((
                server.name.clone(),
                dashboard_row(
                    status.label(),
                    running,
                    &view,
                    server.memory_max_mb,
                    server.disk_limit_mb,
                    &peaks,
                ),
                server.dir.to_string_lossy().to_string(),
            ));
        }

        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("Dashboard").size(15.0).strong());
                theme::chip(ui, "All servers", theme::muted());
                theme::chip(ui, "1 s", theme::muted());
            });
            ui.label(
                RichText::new(
                    "CPU and RAM update every second. Folder size updates every 30 seconds. \
                     Peaks last until the app closes.",
                )
                .size(10.5)
                .color(theme::muted()),
            );
            if let Some(info) = self
                .server_updates
                .get(id)
                .cloned()
                .filter(|info| info.available)
            {
                ui.add_space(8.0);
                ui.label(
                    RichText::new(info.summary.clone())
                        .size(11.5)
                        .color(theme::accent()),
                );
                if info.kind == "build" && info.software.eq_ignore_ascii_case("Paper") {
                    let clicked = theme::ghost_button(
                        ui,
                        &format!("Update to build {}", info.latest_build.unwrap_or_default()),
                    )
                    .on_hover_text(
                        "Stop the server first. Crafthost writes a safety backup and keeps plugins and worlds.",
                    )
                    .clicked();
                    if clicked {
                        if let Some(server) = self.cfg.find(id).cloned() {
                            self.migrate_server(
                                id,
                                server.version.clone(),
                                crate::migration::Software::Paper,
                            );
                        }
                    }
                }
            }
            ui.add_space(8.0);

            if rows.is_empty() {
                ui.label(
                    RichText::new("No servers yet. Create one to see it here.")
                        .size(12.0)
                        .color(theme::muted()),
                );
                return;
            }

            ui.columns(4, |columns| {
                header(&mut columns[0], "SERVER");
                header(&mut columns[1], "CPU");
                header(&mut columns[2], "RAM");
                header(&mut columns[3], "DISK");
            });
            ui.add_space(2.0);

            for (name, row, dir) in rows {
                egui::Frame::new()
                    .fill(egui::Color32::TRANSPARENT)
                    .inner_margin(egui::Margin::symmetric(0, 7))
                    .show(ui, |ui| {
                        let rect = ui.max_rect();
                        ui.painter().hline(
                            rect.x_range(),
                            rect.bottom() - 0.5,
                            Stroke::new(1.0_f32, theme::line()),
                        );
                        ui.columns(4, |columns| {
                            columns[0].label(
                                RichText::new(&name)
                                    .size(12.0)
                                    .strong()
                                    .color(theme::text_strong()),
                            );
                            columns[0].label(RichText::new(&row.status).size(9.5).color(
                                if row.running {
                                    theme::accent()
                                } else {
                                    theme::muted()
                                },
                            ));
                            columns[1].label(
                                RichText::new(&row.cpu)
                                    .monospace()
                                    .size(12.0)
                                    .color(theme::text()),
                            );
                            peak(&mut columns[1], &row.cpu_peak);
                            columns[2].label(RichText::new(&row.ram).monospace().size(12.0).color(
                                if row.ram_warning {
                                    theme::red()
                                } else {
                                    theme::text()
                                },
                            ));
                            peak(&mut columns[2], &row.ram_peak);
                            columns[3].label(
                                RichText::new(&row.disk).monospace().size(11.0).color(
                                    if row.disk_warning {
                                        theme::red()
                                    } else {
                                        theme::text()
                                    },
                                ),
                            );
                            if !row.disk_note.is_empty() {
                                columns[3].label(
                                    RichText::new(&row.disk_note).size(9.5).color(theme::red()),
                                );
                            }
                        });
                        ui.response().on_hover_text(format!(
                            "{dir}\nMemory limit is shown as a percent of the server's own limit."
                        ));
                    });
            }
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "A stopped server shows dashes for CPU and RAM. Its folder size stays visible.",
                )
                .size(10.0)
                .color(theme::muted()),
            );
        });
        self.partner_promo(ui);
        ui.ctx()
            .request_repaint_after(crate::dashboard::SAMPLE_INTERVAL);
    }

    /// A compact, clearly marked partner ad. It sits below the server table,
    /// never blocks the Dashboard, and only opens its link when clicked.
    pub(crate) fn partner_promo(&mut self, ui: &mut egui::Ui) {
        let Some(promo) = crate::partners::active_promo() else {
            return;
        };
        ui.add_space(8.0);
        let mut open_link = false;
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                theme::chip(ui, promo.ad_label, theme::accent());
                ui.label(
                    RichText::new(promo.sponsor)
                        .size(13.0)
                        .strong()
                        .color(theme::text_strong()),
                );
                ui.label(
                    RichText::new(promo.headline)
                        .size(12.0)
                        .color(theme::text()),
                );
            });
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(promo.price)
                        .size(12.0)
                        .strong()
                        .color(theme::accent()),
                );
                for fact in promo.facts {
                    ui.label(
                        RichText::new(format!("· {fact}"))
                            .size(10.5)
                            .color(theme::muted()),
                    );
                }
            });
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if theme::primary_button(ui, promo.cta).clicked() {
                    open_link = true;
                }
                ui.label(
                    RichText::new(promo.disclosure)
                        .size(10.0)
                        .color(theme::muted()),
                );
            });
        });
        if open_link {
            if let Err(error) = crate::partners::open_link(promo) {
                self.toast(error, true);
            }
        }
    }
}

fn header(ui: &mut egui::Ui, label: &str) {
    ui.label(
        RichText::new(label)
            .size(9.0)
            .strong()
            .color(theme::muted()),
    );
}

fn peak(ui: &mut egui::Ui, text: &str) {
    let empty = text == "-";
    ui.label(
        RichText::new(if empty {
            text.to_string()
        } else {
            format!("peak {text}")
        })
        .size(9.5)
        .color(if empty {
            theme::muted()
        } else {
            theme::accent()
        }),
    );
}
