use egui::RichText;

use crate::app::App;
use crate::java_cleanup::{self, CopyAction};
use crate::theme;

use super::common::{card_header, help_text};

impl App {
    /// App-level card. It stays reachable even after cleanup removed every Java
    /// folder, which the top-bar runtime count does not.
    pub(crate) fn java_cleanup_card(&mut self, ui: &mut egui::Ui) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "Java cleanup",
                "Remove only Crafthost's own unused Java copies",
                |ui| {
                    if let Some(report) = &self.java_cleanup.report {
                        theme::chip(
                            ui,
                            if report.automatic {
                                "Automatic"
                            } else {
                                "Manual"
                            },
                            theme::muted(),
                        );
                    }
                },
            );
            help_text(
                ui,
                "Clean up now removes only unused Crafthost Java copies and cache entries. Worlds, configs, jars, mods, logs and backups are never touched.",
            );
            self.java_cleanup_body(ui);
        });
    }

    /// The same controls inside the top-bar Java runtimes panel.
    pub(crate) fn java_cleanup_section(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Java cleanup").size(13.5).strong());
        ui.label(
            RichText::new(
                "Removes unused shared cache entries and server Java copies. Worlds, configs, \
                 jars, mods, logs and backups are never touched.",
            )
            .size(10.5)
            .color(theme::muted()),
        );
        ui.add_space(4.0);
        self.java_cleanup_body(ui);
    }

    fn java_cleanup_body(&mut self, ui: &mut egui::Ui) {
        let running = self.java_cleanup.is_running();
        let pending = self.java_cleanup.is_pending();
        let report = self.java_cleanup.report.clone();
        let mut start = false;
        help_text(
            ui,
            "Automatic runs once after a Crafthost update. Clean up now checks again; the report lists every removed, kept and skipped copy.",
        );
        ui.horizontal(|ui| {
            if theme::primary_button_enabled(ui, "Clean up now", !running && !pending).clicked() {
                start = true;
            }
            if pending {
                ui.spinner();
                ui.label(
                    RichText::new("Loading the latest Minecraft version...")
                        .size(11.0)
                        .color(theme::muted()),
                );
            } else if running {
                ui.spinner();
                ui.label(
                    RichText::new("Checking Java copies...")
                        .size(11.0)
                        .color(theme::muted()),
                );
            } else if report.is_none() {
                ui.label(
                    RichText::new("No cleanup has run yet.")
                        .size(11.0)
                        .color(theme::muted()),
                );
            }
        });
        if start {
            self.start_manual_java_cleanup();
        }

        let Some(report) = report else {
            return;
        };
        ui.add_space(4.0);
        let removed = report.removed_count();
        let kept = report.kept_count();
        let skipped = report.skipped_count();
        if removed == 0 && skipped == 0 {
            ui.label(
                RichText::new("Nothing was removed.")
                    .size(12.0)
                    .strong()
                    .color(theme::text()),
            );
        } else if removed == 0 {
            ui.label(
                RichText::new("Nothing was removed; some copies were skipped.")
                    .size(12.0)
                    .strong()
                    .color(theme::accent()),
            );
        } else {
            ui.label(
                RichText::new(format!(
                    "Freed {} by removing {} cop{}.",
                    java_cleanup::human_bytes(report.freed_bytes),
                    removed,
                    if removed == 1 { "y" } else { "ies" }
                ))
                .size(12.5)
                .strong()
                .color(theme::text()),
            );
        }
        ui.label(
            RichText::new(format!(
                "{} cop{} found ({}), {} kept, {} skipped.",
                report.entries.len(),
                if report.entries.len() == 1 {
                    "y"
                } else {
                    "ies"
                },
                java_cleanup::human_bytes(report.total_bytes()),
                kept,
                skipped
            ))
            .size(10.5)
            .color(theme::muted()),
        );
        for note in &report.notes {
            ui.label(RichText::new(note).size(10.5).color(theme::muted()));
        }

        if report.entries.is_empty() {
            return;
        }
        // Keep a short log visible, so the answers to "what was kept and why"
        // are visible even when nothing was removed.
        let open = removed > 0 || skipped > 0 || report.entries.len() <= 5;
        egui::CollapsingHeader::new(format!("Cleanup log ({} copies)", report.entries.len()))
            .id_salt("java-cleanup-log")
            .default_open(open)
            .show(ui, |ui| {
                theme::scroll_area(
                    ui,
                    egui::ScrollArea::vertical()
                        .max_height(200.0)
                        .auto_shrink([false, true]),
                    |ui| {
                        for action in [CopyAction::Removed, CopyAction::Skipped, CopyAction::Kept] {
                            let rows: Vec<_> = report
                                .entries
                                .iter()
                                .filter(|entry| entry.action == action)
                                .collect();
                            if rows.is_empty() {
                                continue;
                            }
                            ui.label(
                                RichText::new(format!("{} ({})", action.label(), rows.len()))
                                    .size(11.0)
                                    .strong()
                                    .color(match action {
                                        CopyAction::Removed => theme::accent(),
                                        CopyAction::Skipped => theme::accent(),
                                        CopyAction::Kept => theme::muted(),
                                    }),
                            );
                            for row in rows {
                                let major = row
                                    .copy
                                    .major
                                    .map(|major| format!("Java {major}"))
                                    .unwrap_or_else(|| "Java (unknown)".to_string());
                                let release = if row.copy.release.trim().is_empty() {
                                    String::new()
                                } else {
                                    format!(" ({})", row.copy.release.trim())
                                };
                                let owner = if row.copy.owners.is_empty() {
                                    String::new()
                                } else {
                                    format!(" - {}", row.copy.owners.join(", "))
                                };
                                ui.label(
                                    RichText::new(format!(
                                        "{major}{release} - {} - {}{} - {}",
                                        row.copy.kind.label(),
                                        java_cleanup::human_bytes(row.copy.bytes),
                                        owner,
                                        row.reason
                                    ))
                                    .size(10.5)
                                    .color(theme::text()),
                                );
                                ui.label(
                                    RichText::new(row.copy.path.display().to_string())
                                        .size(9.5)
                                        .color(theme::muted()),
                                );
                            }
                            ui.add_space(3.0);
                        }
                    },
                );
            });
    }
}
