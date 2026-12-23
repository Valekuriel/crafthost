use egui::RichText;

use crate::app::App;
use crate::schedule::{self, ScheduledTask, TaskKind, TaskSchedule};
use crate::theme;

use super::common::{card_header, help_text};

fn schedule_label(schedule: &TaskSchedule) -> String {
    match schedule {
        TaskSchedule::EveryMinutes { minutes } => match minutes {
            60 => "Every hour".to_string(),
            1440 => "Every day".to_string(),
            other => format!("Every {other} minutes"),
        },
        TaskSchedule::Daily { hour, minute } => format!("Daily at {hour:02}:{minute:02}"),
    }
}

impl App {
    /// Per-server task list: timed commands, restarts and backups with
    /// enable switches, last and next run, manual Run now and Delete with
    /// confirmation, plus the short recent-runs result list.
    pub fn tasks_tab(&mut self, ui: &mut egui::Ui, id: &str) {
        let schedules = self.cfg.schedules(id);
        let node_offline = self.server_node_offline(id);
        let can_edit = self.can_settings_server(id) && !node_offline;
        let can_run = self.can_control_server(id) && !node_offline;
        let running = self.status_of(id) == crate::runtime::Status::Running;
        let now = self.schedule_now;
        let mut tasks = schedules.tasks.clone();
        let mut changed = false;
        let mut add = false;
        let mut remove: Option<u64> = None;
        let mut run_now: Option<u64> = None;
        let state = self.server_ui.entry(id.to_string()).or_default();
        let mut confirm_delete = state.confirm_task_delete;
        let mut confirm_run = state.confirm_task_run;

        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "Tasks",
                "run a command, restart or backup on a timer",
                |_| {},
            );
            help_text(
                ui,
                "Each task runs while the server is Running. Every N minutes counts from when the task is armed; daily tasks use the local clock. A run that was due while the server was stopped is not caught up. Changes save immediately.",
            );
            if tasks.is_empty() {
                ui.label(
                    RichText::new(
                        "No tasks yet. Add one for a timed command, a restart or a backup.",
                    )
                    .size(11.0)
                    .color(theme::muted()),
                );
            }
            for (index, task) in tasks.iter_mut().enumerate() {
                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!(
                        "Task {} - {}",
                        index + 1,
                        schedule_label(&task.schedule)
                    ))
                    .size(11.0)
                    .color(theme::muted()),
                );
                ui.horizontal_wrapped(|ui| {
                    if ui.checkbox(&mut task.enabled, "Enabled").changed() {
                        changed = true;
                    }
                    theme::combo_box(
                        ui,
                        egui::ComboBox::from_id_salt(format!("task-kind-{}", index))
                            .selected_text(task.kind.label())
                            .width(110.0),
                        |ui| {
                            for kind in [TaskKind::Command, TaskKind::Restart, TaskKind::Backup] {
                                if ui
                                    .selectable_label(task.kind == kind, kind.label())
                                    .clicked()
                                    && task.kind != kind
                                {
                                    task.kind = kind;
                                    if kind != TaskKind::Command {
                                        task.command.clear();
                                    }
                                    changed = true;
                                }
                            }
                        },
                    );
                    let daily = matches!(task.schedule, TaskSchedule::Daily { .. });
                    theme::combo_box(
                        ui,
                        egui::ComboBox::from_id_salt(format!("task-mode-{}", index))
                            .selected_text(if daily {
                                "Daily at a time"
                            } else {
                                "Every N minutes"
                            })
                            .width(150.0),
                        |ui| {
                            if ui
                                .selectable_label(!daily, "Every N minutes")
                                .clicked()
                                && daily
                            {
                                task.schedule = TaskSchedule::EveryMinutes { minutes: 60 };
                                changed = true;
                            }
                            if ui
                                .selectable_label(daily, "Daily at a time")
                                .clicked()
                                && !daily
                            {
                                task.schedule = TaskSchedule::Daily { hour: 4, minute: 0 };
                                changed = true;
                            }
                        },
                    );
                    match &mut task.schedule {
                        TaskSchedule::EveryMinutes { minutes } => {
                            if ui
                                .add(
                                    egui::DragValue::new(minutes)
                                        .range(1..=10_080)
                                        .suffix(" minutes"),
                                )
                                .changed()
                            {
                                changed = true;
                            }
                        }
                        TaskSchedule::Daily { hour, minute } => {
                            if ui
                                .add(egui::DragValue::new(hour).range(0..=23).prefix("hour "))
                                .changed()
                            {
                                changed = true;
                            }
                            if ui
                                .add(egui::DragValue::new(minute).range(0..=59).prefix("minute "))
                                .changed()
                            {
                                changed = true;
                            }
                        }
                    }
                });
                if task.kind == TaskKind::Command {
                    let mut command = task.command.clone();
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut command)
                                .hint_text("say hello - save-all - weather clear")
                                .desired_width(f32::INFINITY),
                        )
                        .changed()
                    {
                        task.command = command;
                        changed = true;
                    }
                    if task.command.trim().is_empty() {
                        ui.label(
                            RichText::new("No command yet; this task will not run.")
                                .size(10.5)
                                .color(theme::muted()),
                        );
                    }
                }
                let next = if !task.enabled {
                    "Disabled".to_string()
                } else {
                    match task.next_run {
                        Some(at) => format!(
                            "{} (in {})",
                            schedule::format_time(at),
                            schedule::format_countdown(now, at)
                        ),
                        None if running => "Armed on the next scheduler tick".to_string(),
                        None => "Armed when the server is running".to_string(),
                    }
                };
                let last = match &task.last_run {
                    Some(run) => format!(
                        "{} - {}: {}",
                        schedule::format_time(run.at),
                        run.outcome.label(),
                        run.detail
                    ),
                    None => "No runs yet".to_string(),
                };
                ui.label(
                    RichText::new(format!("Next run: {next}"))
                        .size(10.5)
                        .color(theme::muted()),
                );
                ui.label(
                    RichText::new(format!("Last run: {last}"))
                        .size(10.5)
                        .color(theme::muted()),
                );
                ui.horizontal_wrapped(|ui| {
                    if confirm_run == Some(task.id) {
                        if ui
                            .add_enabled(
                                can_run,
                                egui::Button::new(RichText::new("Confirm run now").size(11.0)),
                            )
                            .clicked()
                        {
                            run_now = Some(task.id);
                            confirm_run = None;
                        }
                        if ui.button(RichText::new("Cancel").size(11.0)).clicked() {
                            confirm_run = None;
                        }
                    } else if ui
                        .add_enabled(
                            can_run,
                            egui::Button::new(RichText::new("Run now").size(11.0)),
                        )
                        .clicked()
                    {
                        confirm_run = Some(task.id);
                    }
                    if confirm_delete == Some(task.id) {
                        if ui
                            .add_enabled(
                                can_edit,
                                egui::Button::new(
                                    RichText::new("Confirm delete").size(11.0).color(theme::red()),
                                ),
                            )
                            .clicked()
                        {
                            remove = Some(task.id);
                            confirm_delete = None;
                        }
                        if ui.button(RichText::new("Cancel").size(11.0)).clicked() {
                            confirm_delete = None;
                        }
                    } else if ui
                        .add_enabled(
                            can_edit,
                            egui::Button::new(RichText::new("Delete").size(11.0)),
                        )
                        .clicked()
                    {
                        confirm_delete = Some(task.id);
                    }
                });
            }
            ui.add_space(8.0);
            if confirm_run.is_some() || confirm_delete.is_some() {
                ui.label(
                    RichText::new(
                        "Confirm run now or delete before the action runs. A manual run does not change the timer.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
            }
            if !can_edit {
                let message = if node_offline {
                    "Node offline - tasks cannot be changed until the node reconnects."
                } else if self.can_view_server(id) {
                    "Your role can run tasks but cannot change them."
                } else {
                    "View only - tasks cannot be changed."
                };
                ui.label(RichText::new(message).size(10.5).color(theme::blue()));
            }
            if tasks.len() < schedule::MAX_TASKS {
                if ui
                    .add_enabled_ui(can_edit, |ui| theme::ghost_button(ui, "Add task"))
                    .inner
                    .clicked()
                {
                    add = true;
                }
            } else {
                ui.label(
                    RichText::new(format!("{} tasks is the limit.", schedule::MAX_TASKS))
                        .size(10.5)
                        .color(theme::muted()),
                );
            }
            ui.label(
                RichText::new(
                    "Every execution is audited and appears in the recent runs list with its result.",
                )
                .size(10.0)
                .color(theme::muted()),
            );
        });

        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(ui, "Recent task runs", "the last results", |_| {});
            if schedules.task_runs.is_empty() {
                ui.label(
                    RichText::new("No task runs yet.")
                        .size(11.0)
                        .color(theme::muted()),
                );
            } else {
                for run in schedules.task_runs.iter().rev() {
                    ui.label(
                        RichText::new(format!(
                            "{} - {}{} - {}: {}",
                            schedule::format_time(run.at),
                            run.label,
                            if run.manual { " (manual)" } else { "" },
                            run.outcome.label(),
                            run.detail
                        ))
                        .size(11.0)
                        .color(theme::text()),
                    );
                }
            }
        });

        if add {
            let next_id = tasks.iter().map(|task| task.id).max().unwrap_or(0) + 1;
            tasks.push(ScheduledTask {
                id: next_id,
                ..Default::default()
            });
            changed = true;
        }
        if let Some(task_id) = remove {
            tasks.retain(|task| task.id != task_id);
            changed = true;
        }
        if changed && can_edit {
            let mut next = schedules.clone();
            next.tasks = tasks;
            self.set_schedules(id, next);
        }
        if let Some(ui) = self.server_ui.get_mut(id) {
            ui.confirm_task_delete = confirm_delete;
            ui.confirm_task_run = confirm_run;
        }
        if let Some(task_id) = run_now {
            let id = id.to_string();
            match self.run_task_now(&id, task_id) {
                Ok(message) => self.toast(message, false),
                Err(error) => self.toast(error, true),
            }
        }
    }
}
