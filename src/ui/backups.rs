use egui::RichText;

use crate::app::App;
use crate::backup::{self, human_size};
use crate::minecraft;
use crate::runtime::Status;
use crate::schedule::{self, ServerSchedules};
use crate::theme;

const BACKUP_INTERVALS: [(u32, &str); 8] = [
    (0, "Off"),
    (15, "Every 15 minutes"),
    (30, "Every 30 minutes"),
    (60, "Every hour"),
    (120, "Every 2 hours"),
    (360, "Every 6 hours"),
    (720, "Every 12 hours"),
    (1440, "Every day"),
];
const BACKUP_KEEP_CHOICES: [u32; 7] = [1, 2, 3, 5, 10, 20, 50];

fn interval_label(minutes: u32) -> String {
    BACKUP_INTERVALS
        .iter()
        .find(|(value, _)| *value == minutes)
        .map(|(_, label)| label.to_string())
        .unwrap_or_else(|| format!("Every {minutes} minutes"))
}

impl App {
    pub fn backups_tab(&mut self, ui: &mut egui::Ui, id: &str) {
        if self.server_ui.get(id).and_then(|u| u.backups_at).is_none() {
            self.refresh_backups(id);
        }

        let status = self.status_of(id);
        let backups = self
            .server_ui
            .get(id)
            .map(|u| {
                u.backups
                    .iter()
                    .map(|b| {
                        (
                            b.name.clone(),
                            b.created.clone(),
                            b.size,
                            b.path.clone(),
                            b.automatic,
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let busy = self.job_in_flight(id);
        let schedules = self.cfg.schedules(id);
        let mut backup_policy = schedules.backup.clone();
        let mut interval = backup_policy.interval_minutes;
        let mut retention = backup_policy.retention.max(1);
        let mut policy_changed = false;

        let mut create = false;
        let mut refresh = false;
        let mut open_folder = false;
        let mut restore: Option<std::path::PathBuf> = None;
        let mut delete: Option<std::path::PathBuf> = None;

        ui.horizontal(|ui| {
            ui.label(RichText::new("World backups").size(14.0).strong());
            theme::chip(ui, &format!("{} saved", backups.len()), theme::muted());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::ghost_button(ui, "Refresh").clicked() {
                    refresh = true;
                }
                if theme::ghost_button(ui, "Open folder").clicked() {
                    open_folder = true;
                }
                if busy {
                    ui.spinner();
                } else if theme::primary_button(ui, "Create backup").clicked() {
                    create = true;
                }
            });
        });

        // Automatic policy lives beside the archive list so a server's whole
        // backup story is in one tab. Changes are applied immediately; there is
        // no separate draft that could hide what the scheduler will use.
        theme::inset().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                theme::combo_box(
                    ui,
                    egui::ComboBox::from_label("Automatic backups")
                        .selected_text(interval_label(interval))
                        .width(150.0),
                    |ui| {
                        for (minutes, label) in BACKUP_INTERVALS {
                            if ui.selectable_label(interval == minutes, label).clicked() {
                                interval = minutes;
                                policy_changed = true;
                            }
                        }
                    },
                );
                if interval > 0 {
                    let selected = if retention == 1 {
                        "1 backup".to_string()
                    } else {
                        format!("{retention} backups")
                    };
                    theme::combo_box(
                        ui,
                        egui::ComboBox::from_label("Keep automatic backups")
                            .selected_text(selected)
                            .width(130.0),
                        |ui| {
                            for keep in BACKUP_KEEP_CHOICES {
                                let label = if keep == 1 {
                                    "1 backup".to_string()
                                } else {
                                    format!("{keep} backups")
                                };
                                if ui.selectable_label(retention == keep, label).clicked() {
                                    retention = keep;
                                    policy_changed = true;
                                }
                            }
                        },
                    );
                }
            });
            if interval == 0 {
                ui.label(
                    RichText::new(
                        "Off. Manual backups still work; turn this on to save the world on a timer \
                         while the server is Running.",
                    )
                    .size(11.0)
                    .color(theme::muted()),
                );
            } else {
                let next = backup_policy.next_run.filter(|_| status == Status::Running);
                let when = match next {
                    Some(at) => format!(
                        "next backup {} (in {})",
                        schedule::format_time(at),
                        schedule::format_countdown(self.schedule_now, at)
                    ),
                    None => "waiting for the server to be Running".to_string(),
                };
                ui.label(
                    RichText::new(format!(
                        "{when}. Manual and pre-migration archives are never removed."
                    ))
                    .size(11.0)
                    .color(theme::muted()),
                );
            }
            if let Some(last) = &backup_policy.last_run {
                ui.label(
                    RichText::new(format!(
                        "Last automatic run: {} - {} - {}",
                        schedule::format_time(last.at),
                        last.outcome.label(),
                        last.detail
                    ))
                    .size(10.5)
                    .color(theme::muted()),
                );
            }
        });

        if status.is_active() {
            ui.label(
                RichText::new(
                    "The server is running - a backup copies the world while it changes. \
                     Stop the server first for a guaranteed clean snapshot.",
                )
                .size(11.0)
                .color(theme::accent()),
            );
        }
        ui.add_space(4.0);

        theme::scroll_area(
            ui,
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .max_height(ui.available_height() - 10.0),
            |ui| {
                if backups.is_empty() {
                    theme::inset().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(
                                "No backups yet. A backup stores the world folders in a zip \
                                 inside the server's backups folder.",
                            )
                            .size(12.5)
                            .color(theme::muted()),
                        );
                    });
                }
                for (name, created, size, path, automatic) in &backups {
                    egui::Frame::new()
                        .fill(theme::card_color())
                        .stroke(egui::Stroke::new(1.0_f32, theme::line()))
                        .corner_radius(egui::CornerRadius::ZERO)
                        .inner_margin(egui::Margin::symmetric(12, 9))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(name)
                                                .size(12.5)
                                                .monospace()
                                                .color(theme::text()),
                                        );
                                        if *automatic {
                                            theme::chip(ui, "auto", theme::blue());
                                        }
                                    });
                                    ui.label(
                                        RichText::new(format!("{created} - {}", human_size(*size)))
                                            .size(11.0)
                                            .color(theme::muted()),
                                    );
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if !busy && theme::danger_button(ui, "Delete").clicked() {
                                            delete = Some(path.clone());
                                        }
                                        let can_restore = status == Status::Stopped && !busy;
                                        if ui
                                            .add_enabled(
                                                can_restore,
                                                egui::Button::new(
                                                    RichText::new("Restore").size(12.0).color(
                                                        if can_restore {
                                                            theme::text()
                                                        } else {
                                                            theme::muted()
                                                        },
                                                    ),
                                                )
                                                .fill(theme::card_color())
                                                .stroke(egui::Stroke::new(1.0_f32, theme::line()))
                                                .corner_radius(egui::CornerRadius::ZERO),
                                            )
                                            .on_disabled_hover_text(if busy {
                                                "Wait for the background job to finish before restoring."
                                            } else {
                                                "Stop the server before restoring a world."
                                            })
                                            .clicked()
                                        {
                                            restore = Some(path.clone());
                                        }
                                    },
                                );
                            });
                        });
                    ui.add_space(6.0);
                }
            },
        );

        if policy_changed {
            backup_policy.interval_minutes = interval;
            backup_policy.retention = retention.max(1);
            self.set_schedules(
                id,
                ServerSchedules {
                    backup: backup_policy,
                    restart: schedules.restart,
                    commands: schedules.commands,
                },
            );
        }
        if refresh {
            self.refresh_backups(id);
        }
        if open_folder {
            if let Some(cfg) = self.cfg.find(id) {
                minecraft::reveal_dir(&backup::backups_dir(&cfg.dir));
            }
        }
        if create {
            self.create_backup(id);
        }
        if let Some(path) = restore {
            if let Some(state) = self.server_ui.get_mut(id) {
                state.confirm_restore = Some(path);
            }
        }
        if let Some(path) = delete {
            if let Some(state) = self.server_ui.get_mut(id) {
                state.confirm_backup_delete = Some(path);
            }
        }
    }
}
