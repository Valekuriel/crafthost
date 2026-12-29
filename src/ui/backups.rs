use egui::RichText;

use crate::app::App;
use crate::backup::{self, human_size, Reason};
use crate::minecraft;
use crate::runtime::Status;
use crate::schedule::{self, DailyAt, ServerSchedules};
use crate::theme;

use super::common::help_text;

const BACKUP_INTERVALS: [(u32, &str); 5] = [
    (60, "Every 1 hour"),
    (120, "Every 2 hours"),
    (360, "Every 6 hours"),
    (720, "Every 12 hours"),
    (1440, "Every day"),
];
const BACKUP_KEEP_CHOICES: [u32; 7] = [1, 2, 3, 5, 10, 20, 50];
const BACKUP_DAYS_CHOICES: [u32; 5] = [0, 7, 14, 30, 90];

/// One scheduling choice for the single backup timer.
#[derive(Clone, Copy, PartialEq, Eq)]
enum When {
    Off,
    Hours(u32),
    Daily,
}

fn interval_label(minutes: u32) -> String {
    BACKUP_INTERVALS
        .iter()
        .find(|(value, _)| *value == minutes)
        .map(|(_, label)| label.to_string())
        .unwrap_or_else(|| format!("Every {minutes} minutes"))
}

fn days_label(days: u32) -> String {
    if days == 0 {
        "Off".to_string()
    } else if days == 1 {
        "1 day".to_string()
    } else {
        format!("{days} days")
    }
}

fn reason_color(reason: Reason) -> egui::Color32 {
    match reason {
        Reason::Manual => theme::muted(),
        Reason::Scheduled => theme::blue(),
        Reason::BeforeRestore => theme::accent(),
        Reason::BeforeInstall => theme::accent(),
        Reason::Download => theme::muted(),
    }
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
                            b.reason,
                            b.sha256.clone(),
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let busy = self.job_in_flight(id);
        let node_offline = self.server_node_offline(id);
        let can_control = self.can_control_server(id) && !node_offline;
        let schedules = self.cfg.schedules(id);
        let mut backup_policy = schedules.backup.clone();
        let mut when = if backup_policy.daily.is_some() {
            When::Daily
        } else if backup_policy.interval_minutes == 0 {
            When::Off
        } else {
            When::Hours(backup_policy.interval_minutes)
        };
        let mut daily = backup_policy.daily.unwrap_or_default();
        let mut retention = backup_policy.retention.max(1);
        let mut retention_days = backup_policy.retention_days;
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
                if crate::platform::open_folder_supported()
                    && !self.server_is_remote(id)
                    && theme::ghost_button(ui, "Open folder").clicked()
                {
                    open_folder = true;
                }
                if busy {
                    ui.spinner();
                } else if can_control {
                    if theme::primary_button(ui, "Create backup").clicked() {
                        create = true;
                    }
                } else if node_offline {
                    theme::chip(ui, "Node offline", theme::red());
                } else {
                    theme::chip(ui, "View only", theme::blue());
                }
            });
        });

        // The schedule and retention live beside the archive list so a
        // server's whole backup story is in one place. Changes apply at once;
        // there is no draft that could hide what the scheduler will use.
        ui.add_enabled_ui(can_control, |ui| {
            theme::inset().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let selected = match when {
                        When::Off => "Off".to_string(),
                        When::Hours(hours) => interval_label(hours),
                        When::Daily => format!("Daily at {:02}:{:02}", daily.hour, daily.minute),
                    };
                    theme::combo_box(
                        ui,
                        egui::ComboBox::from_label("Automatic backups")
                            .selected_text(selected)
                            .width(150.0),
                        |ui| {
                            if ui.selectable_label(when == When::Off, "Off").clicked() {
                                when = When::Off;
                                policy_changed = true;
                            }
                            for (minutes, label) in BACKUP_INTERVALS {
                                if ui
                                    .selectable_label(when == When::Hours(minutes), label)
                                    .clicked()
                                {
                                    when = When::Hours(minutes);
                                    policy_changed = true;
                                }
                            }
                            if ui
                                .selectable_label(when == When::Daily, "Daily at a time")
                                .clicked()
                            {
                                when = When::Daily;
                                policy_changed = true;
                            }
                        },
                    );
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
                    theme::combo_box(
                        ui,
                        egui::ComboBox::from_label("Keep for at least")
                            .selected_text(days_label(retention_days))
                            .width(110.0),
                        |ui| {
                            for days in BACKUP_DAYS_CHOICES {
                                if ui
                                    .selectable_label(retention_days == days, days_label(days))
                                    .clicked()
                                {
                                    retention_days = days;
                                    policy_changed = true;
                                }
                            }
                        },
                    );
                });
                help_text(
                    ui,
                    "Automatic backups: Off skips the timer. Every N hours saves at a fixed interval. Daily saves at the chosen local time while the server is Running.",
                );
                help_text(
                    ui,
                    "Keep automatic backups: how many scheduled archives stay. Older scheduled archives are removed after a new one runs. Manual and before-restore backups are never removed.",
                );
                help_text(
                    ui,
                    "Keep for at least: keeps scheduled archives newer than this many days, even above the count. Off uses only the count.",
                );
                if when == When::Daily {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Backup at").size(11.5));
                        let hour = ui
                            .add(
                                egui::DragValue::new(&mut daily.hour)
                                    .range(0..=23)
                                    .speed(0.2)
                                    .custom_formatter(|value, _| format!("{value:02}")),
                            )
                            .on_hover_text("Hour of the local day (0-23)");
                        ui.label(RichText::new(":").size(11.5));
                        let minute = ui
                            .add(
                                egui::DragValue::new(&mut daily.minute)
                                    .range(0..=59)
                                    .speed(0.2)
                                    .custom_formatter(|value, _| format!("{value:02}")),
                            )
                            .on_hover_text("Minute of the hour (0-59)");
                        if hour.changed() || minute.changed() {
                            policy_changed = true;
                        }
                    });
                    help_text(ui, "Backup at uses this computer's local time.");
                }
                if when == When::Off {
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
                    let when_text = match next {
                        Some(at) => format!(
                            "next backup {} (in {})",
                            schedule::format_time(at),
                            schedule::format_countdown(self.schedule_now, at)
                        ),
                        None => "waiting for the server to be Running".to_string(),
                    };
                    ui.label(
                        RichText::new(format!(
                            "{when_text}. Manual and before-restore archives are never removed."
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
        });

        if status.is_active() {
            ui.label(
                RichText::new(
                    "The server is running - a backup pauses world saving with save-off and \
                     save-all flush, then turns it back on. The world stays clean.",
                )
                .size(11.0)
                .color(theme::accent()),
            );
        }
        if backups
            .iter()
            .any(|(_, _, _, _, reason, _)| *reason == Reason::BeforeRestore)
        {
            ui.label(
                RichText::new(
                    "Restore a before-restore backup to undo the last restore. Each restore \
                     saves one.",
                )
                .size(11.0)
                .color(theme::muted()),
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
                                "No backups yet. A backup stores the world folders in a zip inside \
                                 the server's backups folder, with a JSON manifest beside it.",
                            )
                            .size(12.5)
                            .color(theme::muted()),
                        );
                    });
                }
                for (name, created, size, path, reason, sha256) in &backups {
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
                                        theme::chip(ui, reason.label(), reason_color(*reason));
                                        ui.label(
                                            RichText::new(name)
                                                .size(12.5)
                                                .monospace()
                                                .color(theme::text()),
                                        );
                                    });
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "{created} - {}",
                                                human_size(*size)
                                            ))
                                            .size(11.0)
                                            .color(theme::muted()),
                                        );
                                        if !sha256.is_empty() {
                                            let short = &sha256[..sha256.len().min(12)];
                                            ui.label(
                                                RichText::new(format!("sha256 {short}"))
                                                    .size(10.0)
                                                    .color(theme::muted()),
                                            )
                                            .on_hover_text(format!(
                                                "SHA-256 of the archive:\n{sha256}"
                                            ));
                                        }
                                    });
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        // A delete while a job owns the folder has no safe
                                        // meaning, so the button is absent rather than a
                                        // control that would refuse the click.
                                        if can_control
                                            && !busy
                                            && theme::danger_button(ui, "Delete").clicked()
                                        {
                                            delete = Some(path.clone());
                                        }
                                        let can_restore =
                                            can_control && status == Status::Stopped && !busy;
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
                                            .on_disabled_hover_text(if node_offline {
                                                "Node offline: reconnect the node before \
                                                 restoring a backup."
                                            } else if !can_control {
                                                "View only: ask the server owner for control \
                                                 to restore a backup."
                                            } else if busy {
                                                "Wait for the background job to finish before \
                                                 restoring."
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

        if policy_changed && can_control {
            backup_policy.interval_minutes = match when {
                When::Hours(hours) => hours,
                _ => 0,
            };
            backup_policy.daily = match when {
                When::Daily => Some(DailyAt {
                    hour: daily.hour.min(23),
                    minute: daily.minute.min(59),
                }),
                _ => None,
            };
            backup_policy.retention = retention.max(1);
            backup_policy.retention_days = retention_days;
            self.set_schedules(
                id,
                ServerSchedules {
                    backup: backup_policy,
                    restart: schedules.restart,
                    commands: schedules.commands,
                    tasks: schedules.tasks,
                    task_runs: schedules.task_runs,
                },
            );
        }
        if refresh {
            self.refresh_backups(id);
        }
        if open_folder && !self.server_is_remote(id) {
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
