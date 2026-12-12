use egui::RichText;

use crate::app::App;
use crate::resources::{ResourceView, REFRESH};
use crate::theme;

impl App {
    /// Draw the compact monitor in the server sidebar. All numbers come from
    /// `ResourceMonitor`; this function only formats and paints.
    pub fn resource_panel(&mut self, ui: &mut egui::Ui) {
        self.resources.poll();
        let Some(id) = self.selected.clone() else {
            self.resources.watch(None, None);
            return;
        };
        let status = self.status_of(&id);
        let dir = self.cfg.find(&id).map(|server| server.dir.clone());
        let pid = if status.is_active() {
            self.runtimes.get(&id).and_then(|runtime| runtime.pid())
        } else {
            None
        };
        self.resources.watch(pid, dir.as_deref());

        let view = ResourceView::from_sample(self.resources.last(), status.is_active());
        ui.add_space(8.0);
        let response = egui::Frame::new()
            .fill(egui::Color32::TRANSPARENT)
            .inner_margin(egui::Margin::symmetric(0, 7))
            .show(ui, |ui| {
                let rect = ui.max_rect();
                ui.painter().hline(
                    rect.x_range(),
                    rect.top(),
                    egui::Stroke::new(1.0_f32, theme::LINE),
                );
                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("RESOURCES")
                                .size(9.5)
                                .strong()
                                .color(theme::RESOURCE_AMBER),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(RichText::new("2 s").size(9.0).color(theme::MUTED));
                        });
                    });
                    ui.add_space(3.0);
                    ui.columns(2, |columns| {
                        column(
                            &mut columns[0],
                            "SERVER",
                            theme::RESOURCE_AMBER,
                            &view,
                            true,
                        );
                        column(&mut columns[1], "SYSTEM", theme::MUTED, &view, false);
                    });
                });
            })
            .response;
        response.on_hover_text(
            "CPU and RAM cover this server's process tree. DISK is the server folder size. \
             SYSTEM is the whole PC, and FREE is free space on the server's drive. \
             CPU and RAM refresh about every 2 seconds; the folder size refreshes every 30 seconds.",
        );
        ui.ctx().request_repaint_after(REFRESH);
    }
}

fn column(
    ui: &mut egui::Ui,
    title: &str,
    title_color: egui::Color32,
    view: &ResourceView,
    server: bool,
) {
    ui.label(RichText::new(title).size(9.0).strong().color(title_color));
    let (cpu, ram, disk) = if server {
        (&view.server_cpu, &view.server_ram, &view.server_disk)
    } else {
        (&view.system_cpu, &view.system_ram, &view.system_free_disk)
    };
    cell(ui, "CPU", cpu);
    cell(ui, "RAM", ram);
    cell(ui, if server { "DISK" } else { "FREE" }, disk);
}

fn cell(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.label(
        RichText::new(format!("{label} {value}"))
            .monospace()
            .size(9.0)
            .color(theme::TEXT),
    );
}
