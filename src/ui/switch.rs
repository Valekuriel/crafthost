use std::sync::atomic::Ordering;

use egui::{Align2, RichText};

use crate::app::{App, JobKind};
use crate::migration::{self, ContentAction, Report};
use crate::theme;

use super::common::dialog_auto_focus;

impl App {
    /// Shows the running switch with its backup/download/check progress and a
    /// safe Cancel action until the short final apply step begins.
    pub fn switch_progress_dialog(&mut self, ctx: &egui::Context) {
        let Some((label, fraction, message, cancel)) = self.jobs.iter().find_map(|job| {
            if job.finished {
                return None;
            }
            let JobKind::Migration { cancel, .. } = &job.kind else {
                return None;
            };
            let guard = job.progress.lock().ok()?;
            Some((
                job.label.clone(),
                guard.fraction,
                guard.message.clone(),
                cancel.clone(),
            ))
        }) else {
            return;
        };
        let mut clicked_cancel = false;
        egui::Window::new("Switching server")
            .collapsible(false)
            .resizable(false)
            .default_width(theme::dialog_width(ctx, 540.0))
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 520.0));
                ui.label(RichText::new(&label).size(13.0).strong());
                ui.add_space(4.0);
                ui.label(
                    RichText::new(if message.is_empty() {
                        "Preparing the switch..."
                    } else {
                        &message
                    })
                    .size(11.0)
                    .color(theme::muted()),
                );
                ui.add_space(4.0);
                ui.add(
                    egui::ProgressBar::new(fraction.clamp(0.0, 1.0))
                        .desired_height(8.0)
                        .fill(theme::accent()),
                );
                ui.add_space(6.0);
                let cancelling = cancel.load(Ordering::SeqCst);
                if fraction < migration::COMMIT_FRACTION && !cancelling {
                    ui.label(
                        RichText::new(
                            "Cancel is safe while checking and downloading: the server files stay \
                             unchanged, and the safety backup stays. The last short apply step cannot \
                             be cancelled.",
                        )
                        .size(10.5)
                        .color(theme::muted()),
                    );
                    let response = theme::ghost_button(ui, "Cancel switch");
                    dialog_auto_focus(ctx, "switch-progress-cancel", &response);
                    if response.clicked() {
                        clicked_cancel = true;
                    }
                } else if cancelling {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new("Cancelling the switch without changing the server...")
                                .size(10.5)
                                .color(theme::accent()),
                        );
                    });
                } else {
                    ui.label(
                        RichText::new("Applying the prepared files. This last step finishes the switch.")
                            .size(10.5)
                            .color(theme::muted()),
                    );
                }
            });
        if clicked_cancel {
            cancel.store(true, Ordering::SeqCst);
            self.toast(
                "Cancelling the switch; the server files stay unchanged.",
                false,
            );
            ctx.request_repaint();
        }
    }

    /// The saved switch report. It is opened after a switch and from the Setup
    /// card later, so the owner can read what happened after the moment passes.
    pub fn switch_report_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_switch_report {
            return;
        }
        let mut open = true;
        let mut close = false;
        let report = self.switch_report.clone();
        let error = self.switch_report_error.clone();
        egui::Window::new("Switch report")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(theme::dialog_width(ctx, 700.0))
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 680.0));
                if let Some(error) = &error {
                    ui.label(RichText::new(error).size(11.5).color(theme::red()));
                }
                if let Some(report) = &report {
                    report_body(ui, report);
                } else if error.is_none() {
                    ui.label(
                        RichText::new("No saved switch report exists for this server yet.")
                            .size(11.5)
                            .color(theme::muted()),
                    );
                }
                ui.add_space(8.0);
                ui.separator();
                let response = theme::ghost_button(ui, "Close");
                dialog_auto_focus(ctx, "switch-report-close", &response);
                if response.clicked() {
                    close = true;
                }
            });
        if close || !open {
            self.show_switch_report = false;
        }
    }
}

fn report_body(ui: &mut egui::Ui, report: &Report) {
    let heading = match &report.source_software {
        Some(source) if *source != report.software => format!(
            "{} {} to {} {}",
            source.label(),
            report.source_version,
            report.software.label(),
            report.target_version
        ),
        _ => format!(
            "{} to Minecraft {} ({})",
            report.source_version,
            report.target_version,
            report.software.label()
        ),
    };
    ui.label(RichText::new(heading).size(15.0).strong());
    ui.label(
        RichText::new(format!(
            "{} - {} - {} checked",
            count_label(report.assets.worlds.len(), "world", "worlds"),
            count_label(report.assets.players, "player", "players"),
            count_label(report.content.len(), "content file", "content files")
        ))
        .size(11.0)
        .color(theme::muted()),
    );
    ui.add_space(4.0);
    ui.label(
        RichText::new(format!("Safety backup: {}", report.backup.display()))
            .size(10.5)
            .color(theme::muted()),
    );
    if let Some(build) = &report.loader_build {
        ui.label(
            RichText::new(format!("Loader build: {build}"))
                .size(10.5)
                .color(theme::muted()),
        );
    }
    if let Some(world) = &report.world_version {
        ui.label(
            RichText::new(format!("World version: {world}"))
                .size(10.5)
                .color(theme::muted()),
        );
    }
    if let Some(warning) = &report.downgrade_warning {
        ui.add_space(4.0);
        ui.label(RichText::new(warning).size(10.5).color(theme::accent()));
    }

    let moved = report
        .content
        .iter()
        .filter(|outcome| outcome.action == ContentAction::Moved)
        .count();
    let kept = report
        .content
        .iter()
        .filter(|outcome| outcome.action == ContentAction::Kept)
        .count();
    let disabled = report
        .content
        .iter()
        .filter(|outcome| outcome.action == ContentAction::Disabled)
        .count();
    let skipped = report
        .content
        .iter()
        .filter(|outcome| outcome.action == ContentAction::Skipped)
        .count();
    ui.add_space(4.0);
    ui.label(
        RichText::new(format!(
            "Content: {moved} replaced with a matching build - {kept} kept - {disabled} moved to the disabled folder - {skipped} skipped"
        ))
        .size(11.5)
        .color(theme::accent()),
    );
    if disabled > 0 {
        ui.label(
            RichText::new(
                "Disabled files are kept in plugins-disabled/ or mods-disabled/ and are not deleted. The safety backup above has the original state.",
            )
            .size(10.5)
            .color(theme::muted()),
        );
    }

    ui.add_space(6.0);
    ui.separator();
    ui.label(RichText::new("Per file").size(12.0).strong());
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .max_height(360.0)
        .show(ui, |ui| {
            if report.content.is_empty() {
                ui.label(
                    RichText::new("No active plugins or mods were found.")
                        .size(11.0)
                        .color(theme::muted()),
                );
            }
            for outcome in &report.content {
                let color = match outcome.action {
                    ContentAction::Moved => theme::accent(),
                    ContentAction::Kept => theme::muted(),
                    ContentAction::Disabled => theme::accent(),
                    ContentAction::Skipped => theme::red(),
                };
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(outcome.action.label().to_uppercase())
                            .size(9.5)
                            .strong()
                            .color(color),
                    );
                    ui.label(RichText::new(&outcome.file).size(11.5).strong());
                    if outcome.project != outcome.file {
                        ui.label(
                            RichText::new(format!("- {}", outcome.project))
                                .size(10.5)
                                .color(theme::muted()),
                        );
                    }
                });
                ui.label(
                    RichText::new(&outcome.reason)
                        .size(10.5)
                        .color(theme::muted()),
                );
                if let Some(new_file) = &outcome.new_file {
                    ui.label(
                        RichText::new(format!("New file: {new_file}"))
                            .size(10.0)
                            .color(theme::muted()),
                    );
                }
            }
        });

    if !report.notes.is_empty() {
        ui.add_space(6.0);
        ui.separator();
        for note in &report.notes {
            ui.label(RichText::new(note).size(10.5).color(theme::muted()));
        }
    }
}

fn count_label(count: usize, singular: &str, plural: &str) -> String {
    format!("{count} {}", if count == 1 { singular } else { plural })
}
