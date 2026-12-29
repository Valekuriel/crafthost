use std::path::Path;
use std::time::{Duration, Instant};

use egui::RichText;

use crate::app::{App, Tab};
use crate::java_runtime;
use crate::minecraft::{self, JavaInstall, Properties};
use crate::pro;
use crate::runtime;
use crate::schedule::{self, CommandMode, RestartMode, ServerSchedules};
use crate::theme;

const GAMEMODES: [&str; 4] = ["survival", "creative", "adventure", "spectator"];
const DIFFICULTIES: [&str; 4] = ["peaceful", "easy", "normal", "hard"];
const COMMAND_INTERVALS: [u32; 7] = [15, 30, 60, 120, 360, 720, 1440];

fn command_interval_label(minutes: u32) -> String {
    match minutes {
        60 => "Every hour".to_string(),
        120 => "Every 2 hours".to_string(),
        360 => "Every 6 hours".to_string(),
        720 => "Every 12 hours".to_string(),
        1440 => "Every day".to_string(),
        other if other % 60 == 0 => format!("Every {} hours", other / 60),
        other => format!("Every {other} minutes"),
    }
}

fn command_mode_label(mode: &CommandMode) -> String {
    match mode {
        CommandMode::EveryMinutes { minutes } => command_interval_label(*minutes),
        CommandMode::Daily { hour, minute } => format!("Daily at {hour:02}:{minute:02}"),
    }
}

use super::common::{card_header, help_text};

impl App {
    /// Reads the disk and node values the Settings tab needs. Called from the
    /// frame tick, never from the draw path.
    pub fn refresh_settings_cache(&mut self, id: &str) {
        let Some(stored) = self.cfg.find(id).cloned() else {
            return;
        };
        let cfg = self
            .server_ui
            .get(id)
            .and_then(|ui| ui.draft.clone())
            .unwrap_or_else(|| stored.clone());
        let remote = self.server_is_remote(id);
        let runtime_info = self.node.server_java_runtime(&cfg);
        let all_runtimes = self.node.all_server_java_runtimes(&self.cfg.servers);
        let shared_runtimes = self.node.shared_java_runtimes();
        let unverified_cache = self.node.shared_unverified_java();
        let eula_ok = !remote && minecraft::eula_accepted(&cfg.dir);
        let pro_configs = pro::config_files(&cfg.dir);
        let java_auto_download = self.java_auto_download;
        let state = self.server_ui.entry(id.to_string()).or_default();
        state.settings_cache = crate::app::SettingsCache {
            dir: Some(cfg.dir.clone()),
            jar: cfg.jar.clone(),
            java_path: cfg.java_path.clone(),
            version: cfg.version.clone(),
            software: cfg.software.clone(),
            java_auto_download: Some(java_auto_download),
            refreshed_at: Some(Instant::now()),
            runtime_info,
            eula_ok,
            pro_configs,
            all_runtimes,
            shared_runtimes,
            unverified_cache,
        };
    }

    /// Refreshes the Settings cache when it is missing, belongs to another
    /// draft or is older than the refresh interval.
    pub fn poll_settings_cache(&mut self) {
        if self.tab != Tab::Settings {
            return;
        }
        let Some(id) = self.selected.clone() else {
            return;
        };
        let Some(stored) = self.cfg.find(&id) else {
            return;
        };
        let cfg = self
            .server_ui
            .get(&id)
            .and_then(|ui| ui.draft.clone())
            .unwrap_or_else(|| stored.clone());
        let java_auto_download = self.java_auto_download;
        let stale = self.server_ui.get(&id).is_none_or(|ui| {
            let cache = &ui.settings_cache;
            cache.dir.as_deref() != Some(cfg.dir.as_path())
                || cache.jar != cfg.jar
                || cache.java_path != cfg.java_path
                || cache.version != cfg.version
                || cache.software != cfg.software
                || cache.java_auto_download != Some(java_auto_download)
                || cache
                    .refreshed_at
                    .is_none_or(|at| at.elapsed() >= Duration::from_secs(5))
        });
        if stale {
            self.refresh_settings_cache(&id);
        }
    }

    /// Drops the Settings cache after an action changed its inputs.
    fn invalidate_settings_cache(&mut self, id: &str) {
        if let Some(ui) = self.server_ui.get_mut(id) {
            ui.settings_cache.refreshed_at = None;
        }
    }

    /// The restart policy is stored outside the Settings draft. These controls
    /// therefore call the same schedule setter as the Backups tab instead of
    /// being merged back into a later runtime save.
    fn restart_schedule_card(&mut self, ui: &mut egui::Ui, id: &str) {
        let schedules = self.cfg.schedules(id);
        let can_control = self.can_control_server(id);
        let mut restart = schedules.restart.clone();
        let mut changed = false;

        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "Scheduled restart",
                "Warns players, then stops and starts the server",
                |_| {},
            );
            ui.horizontal_wrapped(|ui| {
                let choice = match &restart.mode {
                    RestartMode::Off => 0,
                    RestartMode::EveryHours { .. } => 1,
                    RestartMode::Daily { .. } => 2,
                };
                let mut selected = choice;
                let selected_mode = match &restart.mode {
                    RestartMode::Off => "Off",
                    RestartMode::EveryHours { .. } => "Every N hours",
                    RestartMode::Daily { .. } => "Daily at a local time",
                };
                theme::combo_box(ui, egui::ComboBox::from_label("Restart schedule")
                    .selected_text(selected_mode)
                    .width(150.0)
                    ,
        |ui| {
                        ui.selectable_value(&mut selected, 0, "Off");
                        ui.selectable_value(&mut selected, 1, "Every N hours");
                        ui.selectable_value(&mut selected, 2, "Daily at a local time");
                    });
                if selected != choice {
                    restart.mode = match selected {
                        1 => RestartMode::EveryHours { hours: 12 },
                        2 => RestartMode::Daily { hour: 4, minute: 0 },
                        _ => RestartMode::Off,
                    };
                    changed = true;
                }
                match &mut restart.mode {
                    RestartMode::EveryHours { hours } => {
                        if ui
                            .add(egui::DragValue::new(hours).range(1..=168).suffix(" h"))
                            .changed()
                        {
                            changed = true;
                        }
                    }
                    RestartMode::Daily { hour, minute } => {
                        ui.label("at");
                        if ui
                            .add(
                                egui::DragValue::new(hour)
                                    .range(0..=23)
                                    .prefix("hour "),
                            )
                            .changed()
                        {
                            changed = true;
                        }
                        if ui
                            .add(
                                egui::DragValue::new(minute)
                                    .range(0..=59)
                                    .prefix("minute "),
                            )
                            .changed()
                        {
                            changed = true;
                        }
                    }
                    RestartMode::Off => {}
                }
            });
            help_text(
                ui,
                "Restart schedule: Off turns timed restarts off. Every N hours restarts on a timer. Daily restarts at a local time each day.",
            );

            let presets: [(&str, Vec<u32>); 4] = [
                ("5 min, 1 min, 10 sec", vec![300, 60, 10]),
                ("1 min, 10 sec", vec![60, 10]),
                ("10 seconds", vec![10]),
                ("No warning", Vec::new()),
            ];
            let selected_warning = presets
                .iter()
                .position(|(_, seconds)| *seconds == restart.warn_seconds);
            let custom_warning = selected_warning.is_none();
            let warning_text = selected_warning
                .map(|index| presets[index].0.to_string())
                .unwrap_or_else(|| {
                    let seconds = restart
                        .warn_seconds
                        .iter()
                        .map(u32::to_string)
                        .collect::<Vec<_>>()
                        .join(", ");
                    if seconds.is_empty() {
                        "Custom (none)".to_string()
                    } else {
                        format!("Custom ({seconds} s)")
                    }
                });
            let mut warning_choice = selected_warning;
            theme::combo_box(ui, egui::ComboBox::from_label("Warn players at")
                .selected_text(warning_text.clone())
                .width(150.0)
                ,
        |ui| {
                    for (index, (label, _)) in presets.iter().enumerate() {
                        if ui
                            .selectable_label(warning_choice == Some(index), *label)
                            .clicked()
                        {
                            warning_choice = Some(index);
                        }
                    }
                    if custom_warning {
                        let _ = ui.selectable_label(true, warning_text);
                    }
                });
            if warning_choice != selected_warning {
                if let Some(index) = warning_choice {
                    restart.warn_seconds = presets[index].1.clone();
                    changed = true;
                }
            }
            help_text(
                ui,
                "Warn players at sends in-game warning messages before the restart. No warning restarts without messages.",
            );

            ui.add_space(4.0);
            if restart.mode == RestartMode::Off {
                ui.label(
                    RichText::new("Off. Turn the schedule on before saving a runtime or properties change; the server itself is not restarted while Stopped.")
                        .size(11.0)
                        .color(theme::muted()),
                );
            } else {
                let running = self.status_of(id) == crate::runtime::Status::Running;
                let when = match restart.next_run {
                    Some(at) if running => format!(
                        "next restart {} (in {})",
                        schedule::format_time(at),
                        schedule::format_countdown(self.schedule_now, at)
                    ),
                    Some(at) => format!(
                        "next restart {} - will fire when the server is Running",
                        schedule::format_time(at)
                    ),
                    None => "waiting for the server to be Running".to_string(),
                };
                ui.label(RichText::new(when).size(11.0).color(theme::muted()));
            }
            // The outcome belongs to the last executed action, not to the
            // current mode. Turning the schedule Off must not hide it.
            if let Some(last) = &restart.last_run {
                ui.label(
                    RichText::new(format!(
                        "Last restart: {} - {} - {}",
                        schedule::format_time(last.at),
                        last.outcome.restart_label(),
                        last.detail
                    ))
                    .size(10.5)
                    .color(theme::muted()),
                );
            }
            if restart.mode != RestartMode::Off {
                ui.label(
                    RichText::new(
                        "The warning is a real say command; the stop path writes stop to the server console. \
                         A restart that was due while the app or server was stopped is not caught up.",
                    )
                    .size(10.5)
                    .color(theme::muted()),
                );
            }
            ui.label(
                RichText::new("Changes save immediately; Backups and Settings use the same schedule owner.")
                    .size(10.0)
                    .color(theme::muted()),
            );
        });

        if changed && can_control {
            self.set_schedules(
                id,
                ServerSchedules {
                    backup: schedules.backup,
                    restart,
                    commands: schedules.commands,
                    tasks: schedules.tasks,
                    task_runs: schedules.task_runs,
                },
            );
        }
    }

    /// Timed console commands share the schedule owner with backups and
    /// restarts. Edits save immediately and never enter the runtime draft.
    fn command_schedule_card(&mut self, ui: &mut egui::Ui, id: &str) {
        let schedules = self.cfg.schedules(id);
        let node_offline = self.server_node_offline(id);
        let can_control = self.can_control_server(id) && !node_offline;
        let mut tasks = schedules.commands.clone();
        let mut changed = false;
        let mut add = false;
        let mut remove: Option<usize> = None;
        let running = self.status_of(id) == crate::runtime::Status::Running;
        let now = self.schedule_now;
        let count = tasks.len();

        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "Scheduled commands",
                "send a console command while the server runs",
                |_| {},
            );
            help_text(
                ui,
                "Each command runs in the server console on its timer while the server is Running. Type commands without a leading slash.",
            );
            if tasks.is_empty() {
                ui.label(
                    RichText::new(
                        "No timed commands yet. Add one to run save-all, an announcement or another console command on a timer.",
                    )
                    .size(11.0)
                    .color(theme::muted()),
                );
            }
            for (index, task) in tasks.iter_mut().enumerate() {
                ui.add_space(6.0);
                let label = ui.label(
                    RichText::new(format!("Scheduled command {}", index + 1))
                        .size(11.0)
                        .color(theme::muted()),
                );
                let field = ui
                    .add(
                        egui::TextEdit::singleline(&mut task.command)
                            .hint_text("say hello - save-all - weather clear")
                            .desired_width(f32::INFINITY),
                    )
                    .labelled_by(label.id);
                if field.changed() {
                    changed = true;
                }
                ui.horizontal_wrapped(|ui| {
                    theme::combo_box(ui, egui::ComboBox::from_id_salt(format!("command-mode-{}", task.id))
                        .selected_text(command_mode_label(&task.mode))
                        .width(150.0)
                        ,
        |ui| {
                            for minutes in COMMAND_INTERVALS {
                                if ui
                                    .selectable_label(
                                        matches!(
                                            task.mode,
                                            CommandMode::EveryMinutes { minutes: current }
                                                if current == minutes
                                        ),
                                        command_interval_label(minutes),
                                    )
                                    .clicked()
                                {
                                    task.mode = CommandMode::EveryMinutes { minutes };
                                    changed = true;
                                }
                            }
                            if ui
                                .selectable_label(
                                    matches!(task.mode, CommandMode::Daily { .. }),
                                    "Daily at a time",
                                )
                                .clicked()
                            {
                                task.mode = CommandMode::Daily { hour: 4, minute: 0 };
                                changed = true;
                            }
                        });
                    if let CommandMode::Daily { hour, minute } = &mut task.mode {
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
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(format!("Remove command {}", index + 1))
                                    .size(11.0)
                                    .color(theme::muted()),
                            )
                            .fill(egui::Color32::TRANSPARENT),
                        )
                        .clicked()
                    {
                        remove = Some(index);
                    }
                });
                if task.command.trim().is_empty() {
                    ui.label(
                        RichText::new("No command yet; this row will not run.")
                            .size(10.5)
                            .color(theme::muted()),
                    );
                } else {
                    let when = match task.next_run {
                        Some(at) if running => format!(
                            "next run {} (in {})",
                            schedule::format_time(at),
                            schedule::format_countdown(now, at)
                        ),
                        Some(at) => format!(
                            "next run {} - will fire when the server is Running",
                            schedule::format_time(at)
                        ),
                        None => "waiting for the server to be Running".to_string(),
                    };
                    ui.label(RichText::new(when).size(10.5).color(theme::muted()));
                }
                if let Some(last) = &task.last_run {
                    ui.label(
                        RichText::new(format!(
                            "Last run: {} - {} - {}",
                            schedule::format_time(last.at),
                            last.outcome.label(),
                            last.detail
                        ))
                        .size(10.5)
                        .color(theme::muted()),
                    );
                }
            }
            ui.add_space(6.0);
            if !can_control {
                let message = if node_offline {
                    "Node offline - scheduled commands cannot be changed until the node reconnects."
                } else {
                    "View only - scheduled commands cannot be changed."
                };
                ui.label(RichText::new(message).size(10.5).color(theme::blue()));
            }
            if count < schedule::MAX_COMMAND_TASKS {
                if ui
                    .add_enabled_ui(can_control, |ui| theme::ghost_button(ui, "Add command"))
                    .inner
                    .clicked()
                {
                    add = true;
                }
            } else {
                ui.label(
                    RichText::new(format!(
                        "{} timed commands is the limit.",
                        schedule::MAX_COMMAND_TASKS
                    ))
                    .size(10.5)
                    .color(theme::muted()),
                );
            }
            ui.label(
                RichText::new(
                    "Only runs while the server is Running. A run that was due while it was stopped is not caught up. Changes save immediately.",
                )
                .size(10.0)
                .color(theme::muted()),
            );
        });

        if add {
            let next_id = tasks.iter().map(|task| task.id).max().unwrap_or(0) + 1;
            tasks.push(schedule::CommandTask {
                id: next_id,
                mode: CommandMode::EveryMinutes { minutes: 60 },
                ..Default::default()
            });
            changed = true;
        }
        if let Some(index) = remove {
            tasks.remove(index);
            changed = true;
        }
        if changed && can_control {
            self.set_schedules(
                id,
                ServerSchedules {
                    backup: schedules.backup,
                    restart: schedules.restart,
                    commands: tasks,
                    tasks: schedules.tasks,
                    task_runs: schedules.task_runs,
                },
            );
        }
    }

    pub fn settings_tab(&mut self, ui: &mut egui::Ui, id: &str) {
        let Some(stored) = self.cfg.find(id).cloned() else {
            return;
        };
        // Settings owns the version picker, so it must be able to fill it even
        // when the New-server dialog was never opened.
        self.ensure_versions();
        let needs_load = self
            .server_ui
            .get(id)
            .map(|u| !u.props_loaded)
            .unwrap_or(true);
        if needs_load {
            self.load_server(id);
        }

        // Edits live in a per-server draft, never in the persisted config, until
        // Save runtime commits them.
        let mut cfg = self
            .server_ui
            .get(id)
            .and_then(|u| u.draft.clone())
            .unwrap_or_else(|| stored.clone());
        let pro_folder_unsaved = cfg.dir != stored.dir;
        let mut props: Properties = self
            .server_ui
            .get(id)
            .map(|u| u.props.clone())
            .unwrap_or_default();
        let own_runtime_root = java_runtime::runtime_root(&cfg.dir);
        // Production Settings only offers this server's own runtime. The
        // shared cache is a download source and another server's folder is a
        // copy source, not a selectable launch path. The headless tests inject
        // external fake runtimes and keep the old list.
        let java_options: Vec<JavaInstall> = if self.java_auto_download {
            self.java_list
                .iter()
                .filter(|install| Path::new(&install.path).starts_with(&own_runtime_root))
                .cloned()
                .collect()
        } else {
            self.java_list.clone()
        };
        let releases: Vec<String> = self.releases.clone();
        let (runtime_info, eula_ok, all_runtimes, shared_runtimes, unverified_cache, pro_configs) = {
            let cache = self.server_ui.get(id).map(|ui| &ui.settings_cache);
            (
                cache.and_then(|cache| cache.runtime_info.clone()),
                cache.is_some_and(|cache| cache.eula_ok),
                cache
                    .map(|cache| cache.all_runtimes.clone())
                    .unwrap_or_default(),
                cache
                    .map(|cache| cache.shared_runtimes.clone())
                    .unwrap_or_default(),
                cache
                    .map(|cache| cache.unverified_cache.clone())
                    .unwrap_or_default(),
                cache
                    .map(|cache| cache.pro_configs.clone())
                    .unwrap_or_default(),
            )
        };
        let required_java = self.required_java_for(id, &cfg.jar_path());
        // A job that started before a Pro toggle may already be replacing files.
        // Do not let the visible Pro state change underneath it.
        let job_busy = self.job_in_flight(id);
        let installing_java = self
            .jobs
            .iter()
            .any(|job| matches!(&job.kind, crate::app::JobKind::Java { .. }) && !job.finished);
        let selected_java_major = if cfg.java_path.is_empty() {
            runtime_info
                .as_ref()
                .map(|info| info.manifest.major)
                .or_else(|| java_options.first().and_then(JavaInstall::major))
        } else {
            java_options
                .iter()
                .find(|install| install.path.eq_ignore_ascii_case(&cfg.java_path))
                .and_then(JavaInstall::major)
        };
        let custom_java = !cfg.java_path.is_empty() && selected_java_major.is_none();
        let runtime_total: u64 = all_runtimes
            .iter()
            .map(|(_, info)| info.manifest.disk_bytes)
            .sum();
        let shared_total: u64 = shared_runtimes
            .iter()
            .map(|info| info.manifest.disk_bytes)
            .sum::<u64>()
            + unverified_cache
                .iter()
                .map(|entry| entry.disk_bytes)
                .sum::<u64>();
        let remove_confirming = self.java_remove_confirm.as_deref() == Some(id);
        let disk_label = |bytes: u64| {
            if bytes >= 1024 * 1024 * 1024 {
                format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
            } else {
                format!("{:.0} MB", bytes as f64 / (1024.0 * 1024.0))
            }
        };

        let node_offline = self.server_node_offline(id);
        let can_control = self.can_control_server(id) && !node_offline;
        let can_settings = self.can_settings_server(id) && !node_offline;
        let mut save_runtime = false;
        let mut save_props = false;
        let mut accept_eula = false;
        let mut remove = false;
        let mut open_folder = false;
        let mut reload_props = false;
        let mut download: Option<String> = None;
        let mut version_missing = false;
        let mut load_versions = false;
        let mut install_java: Option<u32> = None;
        let mut ask_remove_java = false;
        let mut confirm_remove_java = false;
        let mut cancel_remove_java = false;
        let mut ask_remove_cache: Option<u32> = None;
        let mut confirm_remove_cache = false;
        let mut cancel_remove_cache = false;
        let mut pro_pick_folder = false;
        let mut pro_pick_jar = false;
        let mut pro_reset = false;
        let mut pro_open_config: Option<String> = None;

        theme::scroll_area(
            ui,
            egui::ScrollArea::vertical().auto_shrink([false, false]),
            |ui| {
                if !can_control {
                    theme::inset().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let message = if node_offline {
                            "Node offline - settings are read-only until the node reconnects."
                        } else {
                            "View only - settings are read-only. Ask the server owner for control to make changes."
                        };
                        ui.label(RichText::new(message).size(11.5).color(theme::muted()));
                    });
                    ui.add_space(8.0);
                }
                self.setup_card(ui, id);
                ui.add_space(10.0);
                // Keep the runtime and server-properties cards side by side on
                // wide screens. At phone width one column avoids clipped text
                // and controls that extended past the right edge.
                let settings_narrow = ui.available_width() < 560.0;
                macro_rules! settings_columns {
                    ($left:expr, $right:expr) => {{
                    // ------------------------------------------------- runtime
                    theme::card().show($left, |ui| {
                        ui.set_width(ui.available_width());
                        card_header(ui, "Runtime", "how Java is launched", |ui| {
                            let save = ui.add_enabled_ui(can_settings, |ui| {
                                theme::primary_button(ui, "Save runtime").clicked()
                            });
                            if save.inner {
                                save_runtime = true;
                            }
                            save.response.on_disabled_hover_text(
                                "Your role cannot change settings or resource limits. Ask an owner or admin.",
                            );
                        });

                        ui.horizontal(|ui| {
                            let width = ui.available_width() - 96.0;
                            let jar_hint = if cfg.pro_mode {
                                "server.jar (or empty for loader args)"
                            } else {
                                "server.jar"
                            };
                            ui.add_sized(
                                [width.max(120.0), 26.0],
                                egui::TextEdit::singleline(&mut cfg.jar).hint_text(jar_hint),
                            );
                            let download_button = ui.add_enabled_ui(can_control, |ui| {
                                theme::ghost_button(ui, "Download")
                            });
                            if download_button.inner.clicked() {
                                // Never pick a release behind the user's back: the
                                // version combo right below is the choice.
                                if cfg.version.is_empty() {
                                    version_missing = true;
                                } else {
                                    download = Some(cfg.version.clone());
                                }
                            }
                            download_button.response.on_disabled_hover_text(
                                "View only: ask the server owner for control to download a jar.",
                            );
                        });
                        let jar_help = if cfg.pro_mode {
                            "Server jar file, or empty when the loader's generated args file is the launch target"
                        } else {
                            "Server jar file inside the server folder"
                        };
                        ui.label(RichText::new(jar_help).size(11.0).color(theme::muted()));
                        help_text(
                            ui,
                            "Download fetches the selected Minecraft version's server jar into this folder.",
                        );

                        ui.add_space(2.0);
                        let current = if cfg.version.is_empty() {
                            "Not set".to_string()
                        } else {
                            cfg.version.clone()
                        };
                        ui.horizontal(|ui| {
                            let label =
                                ui.label(RichText::new("Version").size(12.0).color(theme::muted()));
                            if releases.is_empty() {
                                if self.versions.running() {
                                    ui.spinner();
                                    ui.label(
                                        RichText::new("Fetching versions from Mojang...")
                                            .size(11.5)
                                            .color(theme::muted()),
                                    );
                                } else {
                                    ui.label(
                                        RichText::new("No version list loaded.")
                                            .size(11.0)
                                            .color(theme::muted()),
                                    );
                                    if theme::ghost_button(ui, "Load versions").clicked() {
                                        load_versions = true;
                                    }
                                }
                            } else {
                                theme::combo_box(ui, egui::ComboBox::from_id_salt("mc_version")
                                    .selected_text(current)
                                    .width(ui.available_width() - 10.0)
                                    ,
        |ui| {
                                        for version in releases.iter() {
                                            let selected = cfg.version == *version;
                                            if ui.selectable_label(selected, version).clicked() {
                                                cfg.version = version.clone();
                                            }
                                        }
                                    })
                                    .response
                                    .labelled_by(label.id);
                            }
                        });
                        help_text(
                            ui,
                            "Minecraft version Crafthost downloads and launches for this server.",
                        );

                        ui.add_space(4.0);
                        theme::slider_scope(ui, |ui| {
                            ui.add(
                                egui::Slider::new(&mut cfg.memory_max_mb, 512..=16384)
                                    .step_by(256.0)
                                    .text("Maximum memory"),
                            )
                        });
                        if cfg.memory_min_mb > cfg.memory_max_mb {
                            cfg.memory_min_mb = cfg.memory_max_mb;
                        }
                        theme::slider_scope(ui, |ui| {
                            ui.add(
                                egui::Slider::new(&mut cfg.memory_min_mb, 256..=cfg.memory_max_mb)
                                    .step_by(256.0)
                                    .text("Initial memory"),
                            )
                        });
                        help_text(
                            ui,
                            "Maximum memory: most RAM the server may use. Initial memory: RAM reserved when it starts; keep it at or below the maximum.",
                        );

                        ui.add_space(4.0);
                        ui.add_enabled_ui(can_settings, |ui| {
                            theme::slider_scope(ui, |ui| {
                                ui.add(
                                    egui::Slider::new(&mut cfg.cpu_cores, 0..=64)
                                        .text("CPU cores (0 = all)"),
                                )
                            });
                            theme::slider_scope(ui, |ui| {
                                ui.add(
                                    egui::Slider::new(&mut cfg.disk_limit_mb, 0..=4_194_304)
                                        .step_by(1024.0)
                                        .text("Disk limit MB (0 = none)"),
                                )
                            });
                        });
                        let limit_host = crate::limits::HostResources::local_for(&cfg.dir);
                        match crate::limits::validate_limits(
                            cfg.memory_min_mb,
                            cfg.memory_max_mb,
                            cfg.cpu_cores,
                            cfg.disk_limit_mb,
                            &limit_host,
                        ) {
                            Ok(warnings) => {
                                for warning in warnings {
                                    ui.label(
                                        RichText::new(warning)
                                            .size(10.5)
                                            .color(theme::accent()),
                                    );
                                }
                            }
                            Err(error) => {
                                ui.label(
                                    RichText::new(error).size(10.5).color(theme::red()),
                                );
                            }
                        }
                        help_text(
                            ui,
                            "CPU cores limit Java with -XX:ActiveProcessorCount; 0 uses all cores. Disk limit watches this server folder; 0 means no limit. Values above 85% of a limit turn red on the Dashboard and in the web panel.",
                        );

                        ui.add_space(4.0);
                        let java_label = ui
                            .label(RichText::new("Java runtime").size(12.0).color(theme::muted()))
                            .id;
                        let selected_java = java_options
                            .iter()
                            .find(|j| j.path.eq_ignore_ascii_case(&cfg.java_path))
                            .map(|j| j.label())
                            .unwrap_or_else(|| {
                                if custom_java {
                                    "Custom Java".to_string()
                                } else {
                                    "Automatic".to_string()
                                }
                            });
                        theme::combo_box(ui, egui::ComboBox::from_id_salt("java_pick")
                            .selected_text(selected_java)
                            .width(ui.available_width())
                            ,
        |ui| {
                                if ui
                                    .selectable_label(cfg.java_path.is_empty(), "Automatic")
                                    .clicked()
                                {
                                    cfg.java_path.clear();
                                }
                                for java in &java_options {
                                    let selected = cfg.java_path == java.path;
                                    if ui.selectable_label(selected, java.label()).clicked() {
                                        cfg.java_path = java.path.clone();
                                    }
                                }
                            })
                            .response
                            .labelled_by(java_label);
                        help_text(
                            ui,
                            "Automatic picks a compatible Java for this server. A manual choice always launches this server with that runtime.",
                        );

                        if let Some(required) = required_java {
                            let compatible = selected_java_major.map(|major| major >= required);
                            let switch_to = if compatible == Some(false) {
                                java_options
                                    .iter()
                                    .filter(|java| {
                                        java.major().map(|major| major >= required).unwrap_or(false)
                                    })
                                    .min_by_key(|java| java.major().unwrap_or(u32::MAX))
                                    .and_then(JavaInstall::major)
                            } else {
                                None
                            };
                            let color = match compatible {
                                Some(true) => theme::accent(),
                                Some(false) => theme::accent(),
                                // A custom path is checked by Start (which can ask
                                // `java -version`); do not claim it is too old here.
                                None => theme::muted(),
                            };
                            ui.horizontal(|ui| {
                                theme::chip(
                                    ui,
                                    &format!("Server jar needs Java {required}"),
                                    color,
                                );
                                if let Some(major) = switch_to {
                                    ui.label(
                                        RichText::new(format!("Start will use Java {major}"))
                                            .size(10.5)
                                            .color(theme::accent()),
                                    );
                                } else if compatible == Some(false) {
                                    ui.label(
                                        RichText::new("No installed Java meets this")
                                            .size(10.5)
                                            .color(theme::red()),
                                    );
                                }
                            });
                        }

                        // Offer exactly the release the jar needs when none of
                        // the installed runtimes is new enough (also covers
                        // future class versions instead of hardcoding 25).
                        let needed = required_java.filter(|required| {
                            !java_options.iter().any(|java| {
                                java.major()
                                    .map(|major| major >= *required)
                                    .unwrap_or(false)
                            })
                        });
                        ui.horizontal(|ui| {
                            if installing_java {
                                ui.spinner();
                                ui.label(
                                    RichText::new("Installing Java...")
                                        .size(10.5)
                                        .color(theme::muted()),
                                );
                            } else if let Some(required) = needed {
                                if theme::ghost_button(ui, &format!("Install Java {required}"))
                                    .clicked()
                                {
                                    install_java = Some(required);
                                }
                            } else if required_java.is_none() {
                                let has_21 =
                                    java_options.iter().any(|java| java.major() == Some(21));
                                let has_25 =
                                    java_options.iter().any(|java| java.major() == Some(25));
                                if !has_21 && theme::ghost_button(ui, "Install Java 21").clicked() {
                                    install_java = Some(21);
                                }
                                if !has_25 && theme::ghost_button(ui, "Install Java 25").clicked() {
                                    install_java = Some(25);
                                }
                            }
                        });
                        help_text(
                            ui,
                            "Install Java adds a verified runtime here without a separate system setup.",
                        );

                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new("Java stored in this server folder")
                                .size(12.0)
                                .color(theme::muted()),
                        );
                        if let Some(info) = &runtime_info {
                            ui.horizontal(|ui| {
                                theme::chip(
                                    ui,
                                    &format!("Java {}", info.manifest.major),
                                    theme::accent(),
                                );
                                theme::chip(
                                    ui,
                                    &disk_label(info.manifest.disk_bytes),
                                    theme::muted(),
                                );
                                ui.label(
                                    RichText::new(info.origin_label())
                                        .size(10.5)
                                        .color(theme::muted()),
                                );
                            });
                            ui.label(
                                RichText::new(info.root.to_string_lossy())
                                    .size(10.0)
                                    .color(theme::muted()),
                            );
                            if !remove_confirming {
                                if theme::ghost_button(ui, "Remove Java runtime...").clicked() {
                                    ask_remove_java = true;
                                }
                            } else {
                                ui.label(
                                    RichText::new(format!(
                                        "This runtime belongs to {}. Removing it frees {}; the next start will reuse another Crafthost copy or download Java {} again.",
                                        cfg.name,
                                        disk_label(info.manifest.disk_bytes),
                                        info.manifest.major
                                    ))
                                    .size(10.5)
                                    .color(theme::accent()),
                                );
                                ui.horizontal(|ui| {
                                    if theme::danger_button(ui, "Remove runtime").clicked() {
                                        confirm_remove_java = true;
                                    }
                                    if theme::ghost_button(ui, "Cancel").clicked() {
                                        cancel_remove_java = true;
                                    }
                                });
                            }
                        } else {
                            ui.label(
                                RichText::new(format!(
                                    "Not placed yet. Start reuses a verified Java {} from another Crafthost server or the shared cache; if none exists, it downloads that major once, then places a verified copy here.",
                                    required_java.unwrap_or(25)
                                ))
                                .size(10.5)
                                .color(theme::muted()),
                            );
                            if !cfg.java_path.trim().is_empty() {
                                ui.label(
                                    RichText::new(format!(
                                        "Configured executable: {}",
                                        cfg.java_path
                                    ))
                                    .size(10.0)
                                    .color(theme::muted()),
                                );
                            }
                        }
                        if !all_runtimes.is_empty() {
                            ui.label(
                                RichText::new(format!(
                                    "{} server-folder runtime{} - {} total. Each server's Settings page can remove its own copy.",
                                    all_runtimes.len(),
                                    if all_runtimes.len() == 1 { "" } else { "s" },
                                    disk_label(runtime_total)
                                ))
                                .size(10.0)
                                .color(theme::muted()),
                            );
                        }
                        if !shared_runtimes.is_empty() || !unverified_cache.is_empty() {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!(
                                    "Shared download cache - {} - never launched. Servers copy from it; removing it only forces a fresh download.",
                                    disk_label(shared_total)
                                ))
                                .size(10.0)
                                .color(theme::muted()),
                            );
                            for info in &shared_runtimes {
                                let major = info.manifest.major;
                                let cache_confirming = self.java_remove_cache_confirm == Some(major);
                                ui.horizontal(|ui| {
                                    theme::chip(
                                        ui,
                                        &format!("Java {major} cache"),
                                        theme::accent(),
                                    );
                                    theme::chip(
                                        ui,
                                        &disk_label(info.manifest.disk_bytes),
                                        theme::muted(),
                                    );
                                    if !cache_confirming
                                        && theme::ghost_button(ui, "Remove cache...").clicked()
                                    {
                                        ask_remove_cache = Some(major);
                                    }
                                });
                                if cache_confirming {
                                    ui.label(
                                        RichText::new(format!(
                                            "Removing the shared Java {major} cache frees {}. Servers keep their own copies; the next install downloads this major once again.",
                                            disk_label(info.manifest.disk_bytes)
                                        ))
                                        .size(10.5)
                                        .color(theme::accent()),
                                    );
                                    ui.horizontal(|ui| {
                                        if theme::danger_button(ui, "Remove cache").clicked() {
                                            confirm_remove_cache = true;
                                        }
                                        if theme::ghost_button(ui, "Cancel").clicked() {
                                            cancel_remove_cache = true;
                                        }
                                    });
                                }
                            }
                            for entry in &unverified_cache {
                                let major = entry.major;
                                let cache_confirming = self.java_remove_cache_confirm == Some(major);
                                ui.horizontal(|ui| {
                                    theme::chip(
                                        ui,
                                        &format!("Java {major} legacy cache"),
                                        theme::accent(),
                                    );
                                    theme::chip(ui, &disk_label(entry.disk_bytes), theme::muted());
                                    if !cache_confirming
                                        && theme::ghost_button(ui, "Remove cache...").clicked()
                                    {
                                        ask_remove_cache = Some(major);
                                    }
                                });
                                if cache_confirming {
                                    ui.label(
                                        RichText::new(format!(
                                            "This pre-manifest cache is not used by Crafthost. Removing it frees {}.",
                                            disk_label(entry.disk_bytes)
                                        ))
                                        .size(10.5)
                                        .color(theme::accent()),
                                    );
                                    ui.horizontal(|ui| {
                                        if theme::danger_button(ui, "Remove cache").clicked() {
                                            confirm_remove_cache = true;
                                        }
                                        if theme::ghost_button(ui, "Cancel").clicked() {
                                            cancel_remove_cache = true;
                                        }
                                    });
                                }
                            }
                        }

                        ui.add_space(4.0);
                        theme::field(ui, "JVM arguments", "-XX:+UseG1GC", &mut cfg.jvm_args);
                        help_text(
                            ui,
                            "Extra flags passed to Java before the server starts. Leave empty for Crafthost's standard flags.",
                        );
                        theme::field(ui, "Server arguments", "--nogui", &mut cfg.server_args);
                        help_text(
                            ui,
                            "Extra arguments passed to the server jar. Leave empty for Crafthost's normal launch arguments.",
                        );
                        ui.checkbox(&mut cfg.auto_restart, "Restart automatically after a crash");
                        help_text(
                            ui,
                            "When on, Crafthost tries one automatic restart after a crash. Manual stops are not restarted.",
                        );

                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if eula_ok {
                                theme::chip(ui, "EULA accepted", theme::accent());
                            } else {
                                theme::chip(ui, "EULA not accepted", theme::accent());
                                let accept = ui.add_enabled_ui(can_control, |ui| {
                                    theme::ghost_button(ui, "Accept EULA")
                                });
                                if accept.inner.clicked() {
                                    accept_eula = true;
                                }
                                accept.response.on_disabled_hover_text(
                                    "View only: ask the server owner for control to accept the EULA.",
                                );
                            }
                        });
                        help_text(
                            ui,
                            "The Minecraft EULA must be accepted in eula.txt before the server can start.",
                        );

                        ui.add_space(8.0);
                        ui.separator();
                        ui.horizontal(|ui| {
                            if crate::platform::open_folder_supported()
                                && theme::ghost_button(ui, "Open folder").clicked()
                            {
                                open_folder = true;
                            }
                            let delete_button = ui.add_enabled_ui(can_control, |ui| {
                                theme::danger_button(ui, "Delete or remove server...")
                            });
                            if delete_button.inner.clicked() {
                                remove = true;
                            }
                            delete_button
                                .inner
                                .on_hover_text(
                                    "Delete the server and its files, or only forget it here and keep the folder.",
                                );
                            delete_button.response.on_disabled_hover_text(
                                "View only: ask the server owner to delete or remove this server.",
                            );
                        });
                        help_text(
                            ui,
                            if crate::platform::open_folder_supported() {
                                "Open folder shows the server files. Delete or remove asks whether to delete the files or only forget the server here."
                            } else {
                                "The Files tab shows the server files on this device. Delete or remove asks whether to delete the files or only forget the server here."
                            },
                        );
                    });

                    // ---------------------------------------------- properties
                    theme::card().show($right, |ui| {
                        ui.set_width(ui.available_width());
                        card_header(ui, "Server properties", "server.properties", |ui| {
                            let save = ui.add_enabled_ui(can_control, |ui| {
                                theme::primary_button(ui, "Save properties").clicked()
                            });
                            if save.inner {
                                save_props = true;
                            }
                            save.response.on_disabled_hover_text(
                                "View only: ask the server owner for control to save properties.",
                            );
                            if theme::ghost_button(ui, "Reload").clicked() {
                                reload_props = true;
                            }
                        });

                        let mut port = props.port();
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Port").size(12.0).color(theme::muted()));
                            if ui
                                .add(
                                    egui::DragValue::new(&mut port)
                                        .range(1024..=65535)
                                        .speed(1.0),
                                )
                                .changed()
                            {
                                props.set("server-port", port.to_string());
                            }
                        });
                        help_text(
                            ui,
                            "Network port players use to connect. The default is 25565.",
                        );

                        ui.add_space(4.0);
                        // Only write when the user picks a value: drawing the combo must
                        // not add keys to server.properties on its own.
                        let stored_mode = props.get_or("gamemode", "survival");
                        let mut gamemode = stored_mode.clone();
                        ui.horizontal(|ui| {
                            let label =
                                ui.label(RichText::new("Game mode").size(12.0).color(theme::muted()));
                            theme::combo_box(ui, egui::ComboBox::from_id_salt("gamemode")
                                .selected_text(gamemode.clone())
                                ,
        |ui| {
                                    for mode in GAMEMODES {
                                        if ui.selectable_label(gamemode == mode, mode).clicked() {
                                            gamemode = mode.to_string();
                                        }
                                    }
                                })
                                .response
                                .labelled_by(label.id);
                        });
                        if gamemode != stored_mode {
                            props.set("gamemode", gamemode);
                        }
                        help_text(ui, "Default game mode for players who join.");

                        let stored_difficulty = props.get_or("difficulty", "easy");
                        let mut difficulty = stored_difficulty.clone();
                        ui.horizontal(|ui| {
                            let label = ui
                                .label(RichText::new("Difficulty").size(12.0).color(theme::muted()));
                            theme::combo_box(ui, egui::ComboBox::from_id_salt("difficulty")
                                .selected_text(difficulty.clone())
                                ,
        |ui| {
                                    for level in DIFFICULTIES {
                                        if ui.selectable_label(difficulty == level, level).clicked()
                                        {
                                            difficulty = level.to_string();
                                        }
                                    }
                                })
                                .response
                                .labelled_by(label.id);
                        });
                        if difficulty != stored_difficulty {
                            props.set("difficulty", difficulty);
                        }
                        help_text(ui, "How hard the world is: mob damage and hunger.");

                        ui.add_space(4.0);
                        let mut max_players = props.get_u32("max-players", 20);
                        if theme::slider_scope(ui, |ui| {
                            ui.add(egui::Slider::new(&mut max_players, 1..=200).text("Max players"))
                        })
                        .changed()
                        {
                            props.set("max-players", max_players.to_string());
                        }
                        help_text(ui, "Most players allowed online at the same time.");

                        let mut view_distance = props.get_u32("view-distance", 10);
                        if theme::slider_scope(ui, |ui| {
                            ui.add(
                                egui::Slider::new(&mut view_distance, 3..=32).text("View distance"),
                            )
                        })
                        .changed()
                        {
                            props.set("view-distance", view_distance.to_string());
                        }
                        help_text(
                            ui,
                            "How far the server sends chunks to players. Higher values use more network and memory.",
                        );

                        let mut sim_distance = props.get_u32("simulation-distance", 10);
                        if theme::slider_scope(ui, |ui| {
                            ui.add(
                                egui::Slider::new(&mut sim_distance, 3..=32)
                                    .text("Simulation distance"),
                            )
                        })
                        .changed()
                        {
                            props.set("simulation-distance", sim_distance.to_string());
                        }
                        help_text(
                            ui,
                            "How far from players the world keeps ticking. Higher values use more CPU.",
                        );

                        let mut spawn_protection = props.get_u32("spawn-protection", 16);
                        if theme::slider_scope(ui, |ui| {
                            ui.add(
                                egui::Slider::new(&mut spawn_protection, 0..=64)
                                    .text("Spawn protection"),
                            )
                        })
                        .changed()
                        {
                            props.set("spawn-protection", spawn_protection.to_string());
                        }
                        help_text(
                            ui,
                            "Radius around spawn where non-operators cannot build. 0 turns it off.",
                        );

                        ui.add_space(4.0);
                        let mut online_mode = props.get_bool("online-mode", true);
                        if ui
                            .checkbox(&mut online_mode, "Online mode (Mojang auth)")
                            .changed()
                        {
                            props.set_bool("online-mode", online_mode);
                        }
                        help_text(
                            ui,
                            "When on, players must sign in with a real Minecraft account. When off, anyone can join with a matching name.",
                        );
                        let mut pvp = props.get_bool("pvp", true);
                        if ui.checkbox(&mut pvp, "PvP enabled").changed() {
                            props.set_bool("pvp", pvp);
                        }
                        help_text(ui, "When on, players can damage each other.");
                        let mut whitelist =
                            props.get_bool("white-list", minecraft::whitelist_default(&cfg.version));
                        if ui.checkbox(&mut whitelist, "Whitelist enabled").changed() {
                            props.set_bool("white-list", whitelist);
                        }
                        help_text(ui, "When on, only players on the whitelist can join.");

                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let mut allow_flight = props.get_bool("allow-flight", false);
                            if ui.checkbox(&mut allow_flight, "Allow flight").changed() {
                                props.set_bool("allow-flight", allow_flight);
                            }
                            let mut hardcore = props.get_bool("hardcore", false);
                            if ui.checkbox(&mut hardcore, "Hardcore").changed() {
                                props.set_bool("hardcore", hardcore);
                            }
                        });
                        help_text(
                            ui,
                            "Allow flight: lets players fly in survival. Hardcore: after death, the player becomes a spectator.",
                        );
                        ui.horizontal(|ui| {
                            let mut command_blocks = props.get_bool("enable-command-block", false);
                            if ui.checkbox(&mut command_blocks, "Command blocks").changed() {
                                props.set_bool("enable-command-block", command_blocks);
                            }
                            let mut force_gamemode = props.get_bool("force-gamemode", false);
                            if ui
                                .checkbox(&mut force_gamemode, "Force game mode")
                                .changed()
                            {
                                props.set_bool("force-gamemode", force_gamemode);
                            }
                        });
                        help_text(
                            ui,
                            "Command blocks: lets command blocks run redstone commands. Force game mode: sets players to the default game mode each time they join.",
                        );
                        ui.horizontal(|ui| {
                            let mut spawn_monsters = props.get_bool("spawn-monsters", true);
                            if ui.checkbox(&mut spawn_monsters, "Spawn monsters").changed() {
                                props.set_bool("spawn-monsters", spawn_monsters);
                            }
                            let mut structures = props.get_bool("generate-structures", true);
                            if ui
                                .checkbox(&mut structures, "Generate structures")
                                .changed()
                            {
                                props.set_bool("generate-structures", structures);
                            }
                        });
                        help_text(
                            ui,
                            "Spawn monsters: lets hostile mobs spawn. Generate structures: creates villages, temples and other structures in new chunks.",
                        );
                        let mut idle_timeout = props.get_u32("player-idle-timeout", 0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Idle kick (minutes, 0 = off)")
                                    .size(11.0)
                                    .color(theme::muted()),
                            );
                            if ui
                                .add(
                                    egui::DragValue::new(&mut idle_timeout)
                                        .range(0..=1440)
                                        .speed(1.0),
                                )
                                .changed()
                            {
                                props.set("player-idle-timeout", idle_timeout.to_string());
                            }
                        });
                        help_text(
                            ui,
                            "Kicks players who stand idle for this many minutes. 0 turns the idle kick off.",
                        );

                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(
                                "Most properties apply after Save properties and a restart. \
                                 The server rewrites this file while running.",
                            )
                            .size(10.5)
                            .color(theme::muted()),
                        );
                    });
                    }};
                }
                if settings_narrow {
                    settings_columns!(ui, ui);
                } else {
                    ui.columns(2, |cols| {
                        settings_columns!(&mut cols[0], &mut cols[1]);
                    });
                }
                ui.add_space(10.0);
                // MOTD and icon are stored in the server folder, not in the app
                // config. The card writes only when its own Save buttons click.
                self.server_identity_card(ui, id, &stored.dir, &mut props);
                ui.add_space(10.0);
                self.server_node_card(ui, id);
                ui.add_space(10.0);
                egui::Frame::new()
                    .fill(theme::panel())
                    .stroke(egui::Stroke::new(1.0_f32, theme::line()))
                    .inner_margin(egui::Margin::symmetric(14, 12))
                    .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    // A flat amber rule marks this as its own server-level
                    // section; it does not belong to the Java runtime.
                    let (rule, _) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), 1.0),
                        egui::Sense::hover(),
                    );
                    ui.painter().rect_filled(rule, 0.0, theme::accent());
                    ui.add_space(8.0);
                    card_header(ui, "Pro mode", "manual setup; Java stays managed", |ui| {
                        let save = ui.add_enabled_ui(can_settings, |ui| {
                            theme::primary_button(ui, "Save Pro & runtime").clicked()
                        });
                        if save.inner {
                            save_runtime = true;
                        }
                        save.response.on_disabled_hover_text(
                            "Your role cannot change settings or resource limits. Ask an owner or admin.",
                        );
                    });
                    ui.add_enabled_ui(can_control && !job_busy, |ui| {
                        ui.checkbox(&mut cfg.pro_mode, "Enable Pro manual server setup");
                    });
                    if job_busy {
                        ui.label(
                            RichText::new(
                                "Pro mode can be changed after the current background job finishes.",
                            )
                            .size(10.5)
                            .color(theme::muted()),
                        );
                    }
                    ui.label(
                        RichText::new(
                            "Pro mode stops Crafthost from choosing or replacing this server's jar, folder or launch command, and from making config edits on its own. Start, stop, files, logs and the tunnel keep working. One-click mode stays the default for every other server.",
                        )
                        .size(11.0)
                        .color(theme::muted()),
                    );
                    if !cfg.pro_mode {
                        return;
                    }
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "On Start, Crafthost checks this Pro setup (and an unsaved draft before saving it). A missing or invalid folder, jar or launch target is reported here instead of downloading or repairing over it. Download and Migrate refuse in Pro mode, including an unsaved Pro selection. Java stays Crafthost-managed and hash-verified: Pro does not bypass the per-server runtime, so Start may still resolve or install Java.",
                        )
                        .size(11.0)
                        .color(theme::accent()),
                    );

                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(format!("Server folder: {}", cfg.dir.display()))
                            .size(11.5)
                            .color(theme::text()),
                    );
                    ui.horizontal(|ui| {
                        if theme::ghost_button(ui, "Choose existing folder...").clicked() {
                            pro_pick_folder = true;
                        }
                        if theme::ghost_button(ui, "Choose custom jar...").clicked() {
                            pro_pick_jar = true;
                        }
                    });
                    ui.label(
                        RichText::new(
                            "A folder may launch from a root server jar or from the platform's generated libraries/.../win_args.txt (Windows) or unix_args.txt (other platforms) file with no root jar.",
                        )
                        .size(10.5)
                        .color(theme::muted()),
                    );
                    let launch_label = if cfg.jar.trim().is_empty()
                        && cfg.launch_args.trim().is_empty()
                    {
                        "Launch target: none yet - choose a jar/folder or set a loader args file"
                            .to_string()
                    } else if cfg.jar.trim().is_empty() {
                        format!(
                            "Launch target: loader args file (no root jar) - detected: {}",
                            cfg.software
                        )
                    } else {
                        format!("Launch target: {} - detected: {}", cfg.jar, cfg.software)
                    };
                    ui.label(RichText::new(launch_label).size(11.0).color(theme::muted()));
                    if !cfg.launch_args.trim().is_empty() {
                        ui.label(
                            RichText::new(format!("Loader args file: @{}", cfg.launch_args))
                                .size(11.0)
                                .color(theme::muted()),
                        );
                    }

                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Full custom launch (advanced)")
                            .size(12.0)
                            .color(theme::text()),
                    );
                    ui.add(
                        egui::TextEdit::multiline(&mut cfg.pro_launch_override)
                            .hint_text("Leave empty for the normal launch, or e.g. -Xmx4G -jar my-server.jar nogui")
                            .desired_rows(3)
                            .desired_width(f32::INFINITY),
                    );
                    ui.label(
                        RichText::new(
                            "Arguments after the Java executable. Crafthost splits this into an argument list; it never builds or runs a shell command. Normal JVM/server arguments and memory are ignored while this is set.",
                        )
                        .size(10.5)
                        .color(theme::muted()),
                    );

                    let preview_java = if !cfg.java_path.trim().is_empty() {
                        cfg.java_path.clone()
                    } else if let Some(info) = &runtime_info {
                        info.java.to_string_lossy().into_owned()
                    } else {
                        "java (unresolved until a runtime is installed)".to_string()
                    };
                    ui.add_space(6.0);
                    let preview_major = self.java_major_for(&cfg, &preview_java);
                    match runtime::command_preview(&preview_java, &cfg, preview_major) {
                        Ok(preview) => {
                            theme::inset().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new("Command preview (display only; quoting is approximate)")
                                        .size(10.5)
                                        .color(theme::muted()),
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(preview).monospace().size(10.5),
                                    )
                                    .wrap(),
                                );
                                ui.label(
                                    RichText::new(
                                        "The real launch passes each parsed argument separately to the Java executable. No shell string is built or run.",
                                    )
                                    .size(10.5)
                                    .color(theme::muted()),
                                );
                            });
                        }
                        Err(error) => {
                            ui.label(RichText::new(error).size(11.0).color(theme::red()));
                        }
                    }
                    for warning in pro::warnings(&cfg) {
                        ui.label(
                            RichText::new(format!("Warning: {warning}"))
                                .size(10.5)
                                .color(theme::accent()),
                        );
                    }

                    ui.add_space(6.0);
                    if theme::ghost_button(ui, "Reset launch to Crafthost defaults").clicked() {
                        pro_reset = true;
                    }
                    ui.label(
                        RichText::new(
                            "Clears the full custom launch and restores fixed defaults: 1024 MB initial / 4096 MB maximum memory, Crafthost's standard JVM flags and --nogui. It does not compute a recommendation from player count, version or software. Your chosen jar or folder and any loader args file are kept.",
                        )
                        .size(10.5)
                        .color(theme::muted()),
                    );

                    ui.add_space(8.0);
                    ui.separator();
                    ui.label(
                        RichText::new("Raw config editor")
                            .size(12.0)
                            .color(theme::text()),
                    );
                    ui.label(
                        RichText::new(
                            "Files are saved exactly as typed and Crafthost does not validate their syntax. Saving a config never runs its contents as a command. The server may read these files on its next start.",
                        )
                        .size(10.5)
                        .color(theme::accent()),
                    );
                    if pro_folder_unsaved {
                        ui.label(
                            RichText::new(
                                "Save Pro & runtime before opening config files for the new folder.",
                            )
                            .size(10.5)
                            .color(theme::accent()),
                        );
                    } else {
                        ui.horizontal_wrapped(|ui| {
                            for (path, label) in pro_configs.iter().take(12) {
                                if theme::ghost_button(ui, label).clicked() {
                                    pro_open_config = Some(path.clone());
                                }
                            }
                            if theme::ghost_button(ui, "Browse all files...").clicked() {
                                self.tab = Tab::Files;
                            }
                        });
                    }
                });
                ui.add_space(10.0);
                self.restart_schedule_card(ui, id);
                ui.add_space(10.0);
                self.command_schedule_card(ui, id);
            },
        );

        // Pro pickers change only the draft. Nothing is copied over an existing
        // folder or jar: the picked files are validated and recorded.
        if pro_pick_folder {
            if let Some(folder) = self.pick_folder_for(
                crate::rfd::FileDialog::new()
                    .set_title("Choose an existing Minecraft server folder"),
                false,
                crate::rfd::PickAction::ProFolder(id.to_string()),
            ) {
                match pro::apply_custom_folder(&mut cfg, &folder) {
                    Ok(detected) => {
                        props = Properties::load(&cfg.dir);
                        self.toast(
                            format!(
                                "Pro folder recorded: {} (detected {}). Press Save Pro & runtime to keep it.",
                                cfg.dir.display(),
                                detected.software
                            ),
                            false,
                        );
                    }
                    Err(error) => self.toast(error, true),
                }
            }
        }
        if pro_pick_jar {
            if let Some(jar) = self.pick_file_for(
                crate::rfd::FileDialog::new()
                    .set_title("Choose a Minecraft server jar")
                    .add_filter("Java server jar", &["jar"]),
                crate::rfd::PickAction::CustomJar(id.to_string()),
            ) {
                match pro::apply_custom_jar(&mut cfg, &jar) {
                    Ok(detected) => self.toast(
                        format!(
                            "Pro jar recorded: {} (detected {}). Press Save Pro & runtime to keep it.",
                            cfg.jar, detected.software
                        ),
                        false,
                    ),
                    Err(error) => self.toast(error, true),
                }
            }
        }
        if pro_reset {
            pro::reset_to_defaults(&mut cfg);
            self.toast(
                "Launch settings reset to Crafthost's fixed defaults (1024/4096 MB, standard JVM flags, --nogui). Your jar or folder and loader args were kept.",
                false,
            );
        }

        // Keep the draft alive between frames (widgets edit clones and Save is
        // pressed later) but out of `self.cfg`, so unrelated saves cannot flush it.
        if let Some(state) = self.server_ui.get_mut(id) {
            state.draft = Some(cfg.clone());
            // `props` may hold edits that are not on disk yet. Keep `port` -
            // what the stopped header reports and Start will bind - at its last
            // saved value; Save properties updates it.
            state.props = props.clone();
        }

        if load_versions {
            self.retry_versions();
        }
        if accept_eula {
            if !can_control {
                self.toast("You have view-only access to this server.", true);
            } else if self.server_is_remote(id) {
                self.toast(
                    "Edit eula.txt in this server's remote Files tab to accept the EULA.",
                    true,
                );
            } else {
                match minecraft::accept_eula(&cfg.dir) {
                    Ok(()) => {
                        self.invalidate_settings_cache(id);
                        self.toast("EULA accepted - the server can start now.", false)
                    }
                    Err(err) => self.toast(format!("Could not write eula.txt: {err}"), true),
                }
            }
        }
        if save_runtime {
            // A migration/Multiverse/restore job captured this server's jar or
            // version. Saving a new path underneath it would make the completed
            // job and the next Start disagree.
            if !can_settings {
                self.toast("Your role cannot change settings on this server.", true);
            } else if self.job_in_flight(id) {
                self.toast(
                    "Wait for the background job to finish before saving runtime settings.",
                    true,
                );
            } else {
                self.save_runtime_config(id, &cfg);
                if let Some(state) = self.server_ui.get_mut(id) {
                    state.draft = None;
                }
                self.toast("Runtime settings saved.", false);
            }
        }
        if save_props {
            if !can_control {
                self.toast("You have view-only access to this server.", true);
            } else if self.job_in_flight(id) {
                self.toast(
                    "Wait for the background job to finish before saving server.properties.",
                    true,
                );
            } else if let Err(err) = self.save_server_properties(id, &props) {
                self.toast(format!("Could not save properties: {err}"), true);
            }
        }
        if reload_props {
            self.load_server(id);
            self.invalidate_settings_cache(id);
            self.toast("Properties reloaded from disk.", false);
        }
        if open_folder {
            if self.server_is_remote(id) {
                self.toast(
                    "This server's folder is on its remote node. Open it from the Files tab.",
                    true,
                );
            } else {
                minecraft::reveal_dir(&cfg.dir);
            }
        }
        if remove {
            if can_control {
                self.show_remove = Some(id.to_string());
            } else {
                self.toast("You have view-only access to this server.", true);
            }
        }
        if let Some(major) = install_java {
            if can_control {
                self.install_java(major);
            } else {
                self.toast("You have view-only access to this server.", true);
            }
        }
        if let Some(major) = ask_remove_cache {
            if can_control {
                self.java_remove_cache_confirm = Some(major);
            } else {
                self.toast("You have view-only access to this server.", true);
            }
        }
        if cancel_remove_cache {
            self.java_remove_cache_confirm = None;
        }
        if confirm_remove_cache {
            if let Some(major) = self.java_remove_cache_confirm {
                if can_control {
                    self.remove_java_cache(major);
                } else {
                    self.toast("You have view-only access to this server.", true);
                }
            }
        }
        if cancel_remove_java {
            self.java_remove_confirm = None;
        }
        if ask_remove_java {
            if can_control {
                self.java_remove_confirm = Some(id.to_string());
            } else {
                self.toast("You have view-only access to this server.", true);
            }
        }
        if confirm_remove_java {
            if can_control {
                self.remove_java_runtime(id);
            } else {
                self.toast("You have view-only access to this server.", true);
            }
        }
        if let Some(path) = pro_open_config {
            self.open_pro_config(id, &path);
        }
        if let Some(version) = download {
            self.download_version(id, version);
        }
        if version_missing {
            self.toast("Choose a Minecraft version first.", true);
        }
    }
}
