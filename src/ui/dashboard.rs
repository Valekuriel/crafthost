//! The Dashboard tab: one card for every server with live CPU, RAM, folder
//! size, players, uptime, peaks since the app started and a short history.
//! It is an overview, not the live console.

use egui::{Color32, Pos2, RichText, Sense, Stroke};

use crate::app::App;
use crate::dashboard::{dashboard_row_with_history, DashboardRow};
use crate::theme;

struct Metric {
    label: &'static str,
    value: String,
    peak: String,
    warning: bool,
    note: String,
}

impl App {
    pub fn dashboard_tab(&mut self, ui: &mut egui::Ui, id: &str) {
        self.dashboard.poll();
        let mut cards: Vec<(
            String,
            DashboardRow,
            String,
            Option<crate::player_peaks::PlayerLog>,
        )> = Vec::new();
        for server in self
            .cfg
            .servers
            .iter()
            .filter(|server| self.can_view_server(&server.id))
        {
            let status = self.status_of(&server.id);
            let running = status.is_active();
            let view = self.dashboard_view(&server.id, running);
            let peaks = self
                .dashboard_peaks
                .get(&server.id)
                .cloned()
                .unwrap_or_default();
            let history = self
                .dashboard_history
                .get(&server.id)
                .cloned()
                .unwrap_or_default();
            // Player peaks with date and time are shown only when the signed
            // feature flag allows them.
            let peak_log = if self.feature_enabled("player_peaks_history") {
                self.player_peaks.get(&server.id).cloned()
            } else {
                None
            };
            let mut row = dashboard_row_with_history(
                status.label(),
                running,
                &view,
                server.memory_max_mb,
                server.disk_limit_mb,
                &peaks,
                &history,
            );
            // Put the saved all-time high with its weekday, date and time
            // right at the player number. Without a saved peak the row keeps
            // the peak of this app session.
            if let Some(best) = peak_log.as_ref().and_then(|log| log.best.as_ref()) {
                row.players_peak = crate::player_peaks::format_peak(best.players, best.at);
            }
            cards.push((
                server.name.clone(),
                row,
                server.dir.to_string_lossy().to_string(),
                peak_log,
            ));
        }

        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Dashboard").size(15.0).strong());
                theme::chip(ui, "All servers", theme::muted());
                theme::chip(ui, "1 s", theme::muted());
            });
            ui.label(
                RichText::new(
                    "CPU, RAM, players and uptime update every second. Folder size updates every \
                     30 seconds. History covers the last 2 minutes; hardware peaks last until the \
                     app closes. Saved player peaks stay across restarts.",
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

            if cards.is_empty() {
                ui.label(
                    RichText::new("No servers yet. Create one to see it here.")
                        .size(12.0)
                        .color(theme::muted()),
                );
                return;
            }

            for (name, row, dir, peaks) in cards {
                ui.add_space(4.0);
                server_card(ui, &name, &row, &dir, peaks.as_ref());
                ui.add_space(4.0);
            }
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "A stopped server keeps its folder size and saved peaks; live values stay \
                     empty until it runs again.",
                )
                .size(10.0)
                .color(theme::muted()),
            );
        });
        self.partner_promo(ui);
        ui.ctx()
            .request_repaint_after(crate::dashboard::SAMPLE_INTERVAL);
    }

    /// A compact, clearly marked partner ad. It sits below the server cards,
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

fn server_card(
    ui: &mut egui::Ui,
    name: &str,
    row: &DashboardRow,
    dir: &str,
    peaks: Option<&crate::player_peaks::PlayerLog>,
) {
    let mobile = theme::is_mobile(ui.ctx());
    egui::Frame::new()
        .fill(theme::panel())
        .stroke(Stroke::new(1.0_f32, theme::line()))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let limit = if mobile { 36 } else { 90 };
            let shown = if name.chars().count() > limit {
                let mut short: String = name.chars().take(limit - 3).collect();
                short.push_str("...");
                short
            } else {
                name.to_string()
            };
            ui.horizontal_wrapped(|ui| {
                let title = ui.label(
                    RichText::new(&shown)
                        .size(13.5)
                        .strong()
                        .color(theme::text_strong()),
                );
                if shown != name {
                    title.on_hover_text(name);
                }
                theme::chip(
                    ui,
                    &row.status,
                    if row.running {
                        theme::accent()
                    } else {
                        theme::muted()
                    },
                );
                if row.remote {
                    theme::chip(ui, "Remote node", theme::muted());
                }
            });
            if !row.availability.is_empty() {
                ui.add(
                    egui::Label::new(RichText::new(&row.availability).size(10.5).color(
                        if row.running {
                            theme::accent()
                        } else {
                            theme::muted()
                        },
                    ))
                    .wrap(),
                );
            }
            ui.add_space(5.0);

            let metrics = [
                Metric {
                    label: "CPU",
                    value: row.cpu.clone(),
                    peak: row.cpu_peak.clone(),
                    warning: false,
                    note: String::new(),
                },
                Metric {
                    label: "RAM",
                    value: row.ram.clone(),
                    peak: row.ram_peak.clone(),
                    warning: row.ram_warning,
                    note: String::new(),
                },
                Metric {
                    label: "DISK",
                    value: row.disk.clone(),
                    peak: row.disk_peak.clone(),
                    warning: row.disk_warning,
                    note: row.disk_note.clone(),
                },
                Metric {
                    label: "PLAYERS",
                    value: row.players.clone(),
                    peak: row.players_peak.clone(),
                    warning: false,
                    note: String::new(),
                },
                Metric {
                    label: "UPTIME",
                    value: row.uptime.clone(),
                    peak: String::new(),
                    warning: false,
                    note: String::new(),
                },
            ];
            let columns = if mobile { 2 } else { 5 };
            for chunk in metrics.chunks(columns) {
                ui.columns(columns, |cols| {
                    for (column, metric) in cols.iter_mut().zip(chunk) {
                        metric_cell(column, metric);
                    }
                });
                ui.add_space(4.0);
            }

            if row.history_cpu.len() >= 2 || row.history_ram.len() >= 2 {
                ui.add_space(1.0);
                history_graph(ui, &row.history_cpu, &row.history_ram, row.running);
            } else if row.running {
                ui.label(
                    RichText::new("Collecting live history...")
                        .size(10.0)
                        .color(theme::muted()),
                );
            }
            if let Some(peaks) = peaks.filter(|peaks| !peaks.is_empty()) {
                ui.add_space(3.0);
                ui.label(
                    RichText::new("Player peaks")
                        .size(9.5)
                        .strong()
                        .color(theme::accent()),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(crate::player_peaks::summary_line(peaks))
                            .size(10.0)
                            .color(theme::text()),
                    )
                    .wrap(),
                );
            }
            ui.response().on_hover_text(format!(
                "{dir}\nMemory limit is a percent of this server's own limit."
            ));
        });
}

fn metric_cell(ui: &mut egui::Ui, metric: &Metric) {
    ui.label(
        RichText::new(metric.label)
            .size(9.0)
            .strong()
            .color(theme::muted()),
    );
    let value_color = if metric.warning {
        theme::red()
    } else if metric.value == "No data" || metric.value == "n/a" || metric.value == "-" {
        theme::muted()
    } else {
        theme::text()
    };
    ui.add(
        egui::Label::new(
            RichText::new(&metric.value)
                .monospace()
                .size(11.5)
                .color(value_color),
        )
        .wrap(),
    );
    if !metric.peak.is_empty() {
        let peak = if metric.peak == "-" {
            "No peak yet".to_string()
        } else {
            format!("peak {}", metric.peak)
        };
        ui.add(
            egui::Label::new(RichText::new(peak).size(9.5).color(if metric.peak == "-" {
                theme::muted()
            } else {
                theme::accent()
            }))
            .wrap(),
        );
    }
    if !metric.note.is_empty() {
        ui.add(egui::Label::new(RichText::new(&metric.note).size(9.5).color(theme::red())).wrap());
    }
}

fn history_graph(ui: &mut egui::Ui, cpu: &[f32], ram: &[f32], running: bool) {
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new("Last 2 minutes")
                .size(9.5)
                .strong()
                .color(theme::muted()),
        );
        ui.label(RichText::new("CPU").size(9.5).color(theme::accent()));
        ui.label(
            RichText::new("RAM % of limit")
                .size(9.5)
                .color(theme::blue()),
        );
        if !running {
            ui.label(
                RichText::new("shown until the server stopped")
                    .size(9.5)
                    .color(theme::muted()),
            );
        }
    });
    let height = 52.0;
    let (response, painter) =
        ui.allocate_painter(egui::vec2(ui.available_width(), height), Sense::hover());
    let rect = response.rect;
    painter.rect_filled(rect, 0.0, theme::input());
    painter.hline(
        rect.x_range(),
        rect.center().y,
        Stroke::new(1.0_f32, theme::line()),
    );
    plot_series(&painter, rect, cpu, theme::accent());
    plot_series(&painter, rect, ram, theme::blue());
}

fn plot_series(painter: &egui::Painter, rect: egui::Rect, values: &[f32], color: Color32) {
    if values.len() < 2 || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let step = rect.width() / (values.len() - 1) as f32;
    let points: Vec<Pos2> = values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let fraction = value.clamp(0.0, 100.0) / 100.0;
            Pos2::new(
                rect.left() + index as f32 * step,
                rect.bottom() - fraction * (rect.height() - 2.0) - 1.0,
            )
        })
        .collect();
    painter.add(egui::Shape::line(points, Stroke::new(1.5_f32, color)));
}
