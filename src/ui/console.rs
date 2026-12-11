use egui::{Color32, RichText};

use crate::app::App;
use crate::runtime::{LogKind, Status};
use crate::theme;

fn line_color(kind: LogKind) -> Color32 {
    match kind {
        LogKind::Info => Color32::from_rgb(190, 200, 210),
        LogKind::Warn => theme::AMBER,
        LogKind::Error => theme::RED,
        LogKind::System => theme::ACCENT,
        LogKind::Command => theme::BLUE,
    }
}

impl App {
    pub fn console_tab(&mut self, ui: &mut egui::Ui, id: &str) {
        self.runtime(id).refresh();

        let (status, logs, crashed_note) = {
            let runtime = self.runtime(id);
            (
                runtime.cache.status,
                runtime.cache.logs.clone(),
                if runtime.cache.crashed {
                    runtime.cache.exit_note.clone()
                } else {
                    None
                },
            )
        };

        let mut send: Option<String> = None;
        let mut clear = false;
        let mut load_history = false;

        let console_label = ui
            .horizontal(|ui| {
                let heading = ui.label(
                    RichText::new("Live console")
                        .size(13.0)
                        .strong()
                        .color(theme::TEXT),
                );
                ui.label(
                    RichText::new(format!("{} lines", logs.len()))
                        .size(11.0)
                        .color(theme::MUTED),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::ghost_button(ui, "Clear").clicked() {
                        clear = true;
                    }
                    if theme::ghost_button(ui, "Copy").clicked() {
                        let text = logs
                            .iter()
                            .map(|l| l.text.as_str())
                            .collect::<Vec<_>>()
                            .join("\n");
                        ui.ctx().copy_text(text);
                    }
                    if theme::ghost_button(ui, "Load latest.log").clicked() {
                        load_history = true;
                    }
                    ui.checkbox(&mut self.autoscroll, "Follow output");
                });
                heading.id
            })
            .inner;

        // The tab input follows the runtime's real status. Only a Running
        // server has a console that accepts typed commands.
        let can_send = status == Status::Running;
        let status_line = match status {
            Status::Stopped => "Server is stopped. Input is unavailable until you start it.",
            Status::Starting => {
                "Server is starting. Input is unavailable until the console is ready."
            }
            Status::Running => "Server is online. Commands are sent to its console.",
            Status::Stopping => "Server is stopping. Input is unavailable.",
        };
        ui.label(RichText::new(status_line).size(11.5).color(match status {
            Status::Starting | Status::Stopping => theme::AMBER,
            _ => theme::MUTED,
        }));
        if let Some(note) = crashed_note {
            ui.label(
                RichText::new(format!("Last run ended unexpectedly: {note}"))
                    .size(11.5)
                    .color(theme::RED),
            );
        }

        // Space kept for the input row, its spacing and the quick-command row.
        let footer_height = 96.0;
        let log_height = (ui.available_height() - footer_height).max(140.0);

        egui::Frame::new()
            .fill(theme::INPUT)
            .stroke(egui::Stroke::new(1.0_f32, theme::LINE))
            .corner_radius(10)
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_height(log_height);
                ui.spacing_mut().item_spacing.y = 1.0;
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .stick_to_bottom(self.autoscroll)
                    .show(ui, |ui| {
                        if logs.is_empty() {
                            ui.label(
                                RichText::new(match status {
                                    Status::Stopped => {
                                        "Server is stopped. Start it to see output here."
                                    }
                                    Status::Starting => {
                                        "Server is starting. Output appears here as it attaches."
                                    }
                                    Status::Running => "Waiting for output…",
                                    Status::Stopping => "Server is stopping…",
                                })
                                .size(12.5)
                                .color(theme::MUTED),
                            );
                        }
                        for line in &logs {
                            let color = line_color(line.kind);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&line.text)
                                        .monospace()
                                        .size(12.0)
                                        .color(color),
                                )
                                .wrap(),
                            );
                        }
                    });
            });

        ui.add_space(8.0);

        let input_hint = match status {
            Status::Stopped => "Start the server to send a command",
            Status::Starting => "Waiting for the server to become ready",
            Status::Running => "Command, e.g. say hello · list · op Notch",
            Status::Stopping => "The server is stopping",
        };

        ui.add_enabled_ui(can_send, |ui| {
            ui.horizontal(|ui| {
                let input_width = (ui.available_width() - 120.0).max(160.0);
                let input = ui
                    .add_sized(
                        [input_width, 32.0],
                        egui::TextEdit::singleline(&mut self.console_input)
                            .hint_text(input_hint)
                            .font(egui::TextStyle::Monospace),
                    )
                    .labelled_by(console_label);
                let entered =
                    can_send && input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                // Render Send even when disabled; it must be visible and
                // clearly unavailable, not absent. The outer enabled scope
                // blocks its click, and `can_send` guards the action.
                let clicked = theme::primary_button(ui, "Send").clicked();
                if can_send && (entered || clicked) && !self.console_input.trim().is_empty() {
                    send = Some(std::mem::take(&mut self.console_input));
                    input.request_focus();
                }
            });

            ui.horizontal(|ui| {
                ui.label(RichText::new("Quick:").size(11.0).color(theme::MUTED));
                for quick in ["list", "save-all", "time set day"] {
                    if ui
                        .add(
                            egui::Button::new(RichText::new(quick).size(11.0).color(theme::MUTED))
                                .fill(Color32::TRANSPARENT)
                                .corner_radius(5),
                        )
                        .clicked()
                        && can_send
                    {
                        send = Some(quick.to_string());
                    }
                }
            });
        });

        if clear {
            self.runtime(id).clear_logs();
            self.reset_loaded_history(id);
            self.toast("Console cleared.", false);
        }
        if load_history {
            self.load_console_history(id);
        }
        if let Some(command) = send {
            if can_send {
                self.send_command(id, &command);
            }
        }
    }
}
