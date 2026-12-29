use egui::{Color32, RichText};

use crate::app::App;
use crate::runtime::{LogKind, Status};
use crate::theme;

fn line_color(kind: LogKind) -> Color32 {
    match kind {
        LogKind::Info => theme::text(),
        LogKind::Warn => theme::accent(),
        LogKind::Error => theme::red(),
        LogKind::System => theme::accent(),
        LogKind::Command => theme::blue(),
    }
}

impl App {
    pub fn console_tab(&mut self, ui: &mut egui::Ui, id: &str) {
        // Configs can share a folder. Show the runtime that owns the live JVM,
        // not a duplicate entry with no process of its own.
        let runtime_id = self.runtime_id_for_live_server(id);
        self.runtime(&runtime_id).refresh();

        let (status, logs, crashed_note) = {
            let runtime = self.runtime(&runtime_id);
            (
                runtime.cache.status,
                std::mem::take(&mut runtime.cache.logs),
                if runtime.cache.crashed {
                    runtime.cache.exit_note.clone()
                } else {
                    None
                },
            )
        };

        let crash = if crashed_note.is_some() {
            self.cfg
                .find(id)
                .or_else(|| self.cfg.find(&runtime_id))
                .and_then(|cfg| crate::crash::explain(&cfg.dir))
        } else {
            None
        };

        let mut send: Option<String> = None;
        let mut clear = false;
        let mut load_history = false;

        // A reattached JVM has no stdin, so its console is read-only until the
        // user restarts it from Crafthost. Saying that plainly is better than
        // accepting a command that can never reach the server. Shared
        // view-only accounts can read output but never type a command.
        let offline = self.server_node_offline(&runtime_id);
        let last_contact = self.server_last_contact_label(&runtime_id);
        let can_control = self.can_control_server(id) && !offline;
        let can_type = self.runtime(&runtime_id).can_accept_commands() && can_control;
        // The header carries the real state, so the console does not need a
        // second line that would clip the footer at the minimum window height.
        let can_send = status == Status::Running && can_type;
        let offline_line = format!(
            "Node offline - last contact {last_contact} (last known state: {})",
            status.label()
        );
        let (status_line, empty_text, input_hint) = if offline {
            (
                offline_line.as_str(),
                "The node is offline. Last known console lines stay visible until it reconnects.",
                "Node offline",
            )
        } else if !can_control {
            (
                "View only - commands are disabled",
                "Server output is visible. Ask the owner for control to send commands.",
                "View only",
            )
        } else {
            match status {
                Status::Stopped => (
                    "Stopped - input disabled; start the server",
                    "Server is stopped. Start it to see output here.",
                    "Start the server to send a command",
                ),
                Status::StoppedUnexpectedly => (
                    "Stopped unexpectedly - check the last lines",
                    "The server stopped while Crafthost was not attached.",
                    "Start the server to send a command",
                ),
                Status::Starting => (
                    "Starting - input disabled until ready",
                    "Server is starting. Output appears here as it attaches.",
                    "Waiting for the server to become ready",
                ),
                Status::Running if !can_type => (
                    "Online (reattached) - input disabled until a restart from Crafthost",
                    "Following the server's latest.log...",
                    "Restart the server from Crafthost to type commands",
                ),
                Status::RunningUntracked => (
                    "running (untracked) - input disabled; stop or restart it from Crafthost",
                    "A server process is already running without an attached console.",
                    "Stop or restart the server from Crafthost to type commands",
                ),
                Status::Running => (
                    "Online - commands go to the console",
                    "Waiting for output...",
                    "Command, e.g. say hello - list - op Notch",
                ),
                Status::Stopping => (
                    "Stopping - input disabled",
                    "Server is stopping...",
                    "The server is stopping",
                ),
            }
        };

        let mobile = theme::is_mobile(ui.ctx());
        // The narrow phone input is only about 160 points wide, so keep its
        // hint short enough to read completely instead of ending mid-word.
        let input_hint = if mobile && can_control && !offline {
            match status {
                Status::Stopped | Status::StoppedUnexpectedly => "Start the server first",
                Status::Starting => "Waiting for server",
                Status::Running if !can_type => "Restart to type",
                Status::RunningUntracked => "Restart to type",
                Status::Running => "Command, e.g. say hi",
                Status::Stopping => "Stopping",
            }
        } else {
            input_hint
        };
        let mut console_label = None;
        let status_color = if offline {
            theme::red()
        } else {
            match status {
                Status::Starting | Status::Stopping => theme::accent(),
                Status::StoppedUnexpectedly => theme::red(),
                _ => theme::muted(),
            }
        };
        let heading_text = |ui: &mut egui::Ui| {
            ui.label(
                RichText::new("Live console")
                    .size(if mobile { 12.5 } else { 13.0 })
                    .strong()
                    .color(theme::text()),
            )
        };
        let mut buttons = |ui: &mut egui::Ui| {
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
        };
        if mobile {
            // On a narrow phone the status and controls get their own rows.
            // In one wrapped row the last button sat past the right edge.
            ui.horizontal(|ui| {
                let heading = heading_text(ui);
                console_label = Some(heading.id);
                ui.label(
                    RichText::new(format!("{} lines", logs.len()))
                        .size(11.0)
                        .color(theme::muted()),
                );
            });
            ui.label(RichText::new(status_line).size(11.0).color(status_color));
            ui.horizontal_wrapped(|ui| buttons(ui));
            ui.checkbox(&mut self.autoscroll, "Follow output");
        } else {
            ui.horizontal_wrapped(|ui| {
                let heading = heading_text(ui);
                ui.label(
                    RichText::new(format!("{} lines", logs.len()))
                        .size(11.0)
                        .color(theme::muted()),
                );
                ui.add_space(6.0);
                ui.label(RichText::new(status_line).size(11.0).color(status_color));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    buttons(ui);
                    ui.checkbox(&mut self.autoscroll, "Follow output");
                });
                console_label = Some(heading.id);
            });
        }
        let console_label = console_label.unwrap_or_else(|| ui.id().with("live-console"));

        if let Some(note) = crashed_note {
            if let Some(crash) = &crash {
                egui::Frame::new()
                    .fill(theme::panel())
                    .stroke(egui::Stroke::new(1.0_f32, theme::red()))
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(&crash.title)
                                .size(12.5)
                                .strong()
                                .color(theme::red()),
                        );
                        ui.label(
                            RichText::new(&crash.what_happened)
                                .size(11.5)
                                .color(theme::text()),
                        );
                        ui.label(
                            RichText::new(format!("What to do: {}", crash.what_to_do))
                                .size(11.5)
                                .color(theme::accent()),
                        );
                        ui.label(
                            RichText::new(format!("Last run ended unexpectedly: {note}"))
                                .size(10.5)
                                .color(theme::muted()),
                        );
                    });
            } else {
                ui.label(
                    RichText::new(format!("Last run ended unexpectedly: {note}"))
                        .size(11.5)
                        .color(theme::red()),
                );
            }
        }

        // Space kept for the input row, its spacing and the quick-command row.
        let footer_height = if mobile { 116.0 } else { 96.0 };
        let log_height = (ui.available_height() - footer_height).max(140.0);

        egui::Frame::new()
            .fill(theme::input())
            .stroke(egui::Stroke::new(1.0_f32, theme::line()))
            .corner_radius(egui::CornerRadius::ZERO)
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_height(log_height);
                ui.spacing_mut().item_spacing.y = 1.0;
                if logs.is_empty() {
                    theme::scroll_area(
                        ui,
                        egui::ScrollArea::both()
                            .auto_shrink([false, false])
                            .stick_to_bottom(self.autoscroll),
                        |ui| {
                            ui.label(RichText::new(empty_text).size(12.5).color(theme::muted()));
                        },
                    );
                } else {
                    // Render only the rows inside the viewport. Long lines stay
                    // on one row and can be scrolled sideways, so a 1,200-line
                    // console does not lay out every line on each frame.
                    let label_height = ui.fonts(|fonts| {
                        fonts
                            .layout_no_wrap(
                                "Ag".to_string(),
                                egui::FontId::monospace(12.0),
                                theme::text(),
                            )
                            .size()
                            .y
                    });
                    theme::scroll_area_rows(
                        ui,
                        egui::ScrollArea::both()
                            .auto_shrink([false, false])
                            .stick_to_bottom(self.autoscroll),
                        label_height,
                        logs.len(),
                        |ui, row_range| {
                            for line in &logs[row_range] {
                                let color = line_color(line.kind);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&line.text)
                                            .monospace()
                                            .size(12.0)
                                            .color(color),
                                    )
                                    .wrap_mode(egui::TextWrapMode::Extend),
                                );
                            }
                        },
                    );
                }
            });

        // Put the log cache back before any action uses the runtime again.
        self.runtime(&runtime_id).cache.logs = logs;

        ui.add_space(8.0);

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
                ui.label(RichText::new("Quick:").size(11.0).color(theme::muted()));
                for quick in ["list", "save-all", "time set day"] {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(quick).size(11.0).color(theme::muted()),
                            )
                            .fill(Color32::TRANSPARENT)
                            .corner_radius(egui::CornerRadius::ZERO),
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
            self.runtime(&runtime_id).clear_logs();
            self.reset_loaded_history(id);
            self.toast("Console cleared.", false);
        }
        if load_history {
            self.load_console_history(id);
        }
        if let Some(command) = send {
            self.send_command(id, &command);
        }
    }
}
