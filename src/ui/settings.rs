use std::path::Path;

use egui::{Align, Layout, RichText};

use crate::app::{App, Tab};
use crate::java_runtime;
use crate::minecraft::{self, JavaInstall, Properties};
use crate::pro;
use crate::runtime;
use crate::schedule::{self, RestartMode, ServerSchedules};
use crate::theme;

const GAMEMODES: [&str; 4] = ["survival", "creative", "adventure", "spectator"];
const DIFFICULTIES: [&str; 4] = ["peaceful", "easy", "normal", "hard"];

fn shorten_update_notes(notes: &str) -> String {
    let cleaned = notes.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.chars().count() <= 220 {
        cleaned
    } else {
        format!("{}…", cleaned.chars().take(219).collect::<String>())
    }
}

fn card_header(ui: &mut egui::Ui, title: &str, note: &str, buttons: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).size(15.0).strong());
        // The note is decorative: drop it before the buttons can overlap it.
        if !note.is_empty() && ui.available_width() > 300.0 {
            ui.label(RichText::new(note).size(11.5).color(theme::MUTED));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), buttons);
    });
    ui.add_space(6.0);
}

impl App {
    /// The restart policy is stored outside the Settings draft. These controls
    /// therefore call the same schedule setter as the Backups tab instead of
    /// being merged back into a later runtime save.
    fn restart_schedule_card(&mut self, ui: &mut egui::Ui, id: &str) {
        let schedules = self.cfg.schedules(id);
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
                egui::ComboBox::from_label("Restart schedule")
                    .selected_text(selected_mode)
                    .width(150.0)
                    .show_ui(ui, |ui| {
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
            egui::ComboBox::from_label("Warn players at")
                .selected_text(warning_text.clone())
                .width(150.0)
                .show_ui(ui, |ui| {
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

            ui.add_space(4.0);
            if restart.mode == RestartMode::Off {
                ui.label(
                    RichText::new("Off. Turn the schedule on before saving a runtime or properties change; the server itself is not restarted while Stopped.")
                        .size(11.0)
                        .color(theme::MUTED),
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
                        "next restart {} — will fire when the server is Running",
                        schedule::format_time(at)
                    ),
                    None => "waiting for the server to be Running".to_string(),
                };
                ui.label(RichText::new(when).size(11.0).color(theme::MUTED));
            }
            // The outcome belongs to the last executed action, not to the
            // current mode. Turning the schedule Off must not hide it.
            if let Some(last) = &restart.last_run {
                ui.label(
                    RichText::new(format!(
                        "Last restart: {} · {} · {}",
                        schedule::format_time(last.at),
                        last.outcome.restart_label(),
                        last.detail
                    ))
                    .size(10.5)
                    .color(theme::MUTED),
                );
            }
            if restart.mode != RestartMode::Off {
                ui.label(
                    RichText::new(
                        "The warning is a real say command; the stop path writes stop to the server console. \
                         A restart that was due while the app or server was stopped is not caught up.",
                    )
                    .size(10.5)
                    .color(theme::MUTED),
                );
            }
            ui.label(
                RichText::new("Changes save immediately; Backups and Settings use the same schedule owner.")
                    .size(10.0)
                    .color(theme::MUTED),
            );
        });

        if changed {
            self.set_schedules(
                id,
                ServerSchedules {
                    backup: schedules.backup,
                    restart,
                },
            );
        }
    }

    /// App-wide update status lives here so the per-server Settings tab is the
    /// one manual check point and there is no second update backend.
    pub fn update_card(&mut self, ui: &mut egui::Ui) {
        let current = crate::update::current_version().to_string();
        let checking = self.update.check.running();
        let found = self.update.found.clone();
        let ready = self.update.ready.is_some();
        let skipped = found
            .as_ref()
            .is_some_and(|manifest| manifest.version == self.update.skipped);
        let blockers = self.update_blockers();
        let running = self.update_running_server_names();
        let mut check = false;
        let mut download = false;
        let mut install = false;
        let mut defer = false;
        let mut skip: Option<bool> = None;
        let mut cancel_download = false;
        let mut cancel_stop = false;

        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            card_header(
                ui,
                "Crafthost updates",
                "checked from the Crafthost site, never installed silently",
                |ui| {
                    if theme::ghost_button(ui, "Check for updates").clicked() {
                        check = true;
                    }
                },
            );
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new("Current version")
                        .size(11.0)
                        .color(theme::MUTED),
                );
                theme::chip(ui, &current, theme::ACCENT);
                if !self.update.last_success.is_empty() {
                    ui.label(
                        RichText::new(format!("Updated to {}", self.update.last_success))
                            .size(11.0)
                            .color(theme::ACCENT),
                    );
                }
            });

            if self.update.stop_deadline.is_some() {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "Waiting for the affected servers to finish stopping before installing the update. The app stays open until they exit.",
                    )
                    .size(11.0)
                    .color(theme::ACCENT),
                );
                if theme::ghost_button(ui, "Cancel update").clicked() {
                    cancel_stop = true;
                }
            }

            ui.add_space(4.0);
            if checking {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new("Checking the Crafthost site…")
                            .size(11.5)
                            .color(theme::MUTED),
                    );
                });
            } else if let Some(error) = &self.update.error {
                let title = if self.update.error_title.is_empty() {
                    "Update failed"
                } else {
                    &self.update.error_title
                };
                ui.label(
                    RichText::new(format!("{title}: {error}"))
                        .size(11.0)
                        .color(theme::RED),
                );
                ui.label(
                    RichText::new(
                        "Crafthost keeps working offline. You can try the check again at any time.",
                    )
                    .size(10.5)
                    .color(theme::MUTED),
                );
            } else if let Some(manifest) = &found {
                ui.label(
                    RichText::new(if ready {
                        format!(
                            "Version {} is downloaded and SHA-256 verified. It is ready to install.",
                            manifest.version
                        )
                    } else {
                        format!(
                            "Version {} is available from the Crafthost site.",
                            manifest.version
                        )
                    })
                    .size(12.0)
                    .color(theme::TEXT),
                );
                if !manifest.notes.trim().is_empty() {
                    ui.label(
                        RichText::new(shorten_update_notes(&manifest.notes))
                            .size(10.5)
                            .color(theme::MUTED),
                    );
                }
                if skipped {
                    ui.label(
                        RichText::new(
                            "This version is skipped for automatic offers. Manual checks still show it.",
                        )
                        .size(10.5)
                        .color(theme::MUTED),
                    );
                }
            } else if self.update.checked {
                ui.label(
                    RichText::new("You're up to date.")
                        .size(11.5)
                        .color(theme::MUTED),
                );
            } else {
                ui.label(
                    RichText::new("Not checked yet. Crafthost checks once on startup when online.")
                        .size(11.0)
                        .color(theme::MUTED),
                );
            }

            if let Some(download) = &self.update.download {
                if let Ok(progress) = download.progress.lock() {
                    ui.add_space(4.0);
                    ui.add(
                        egui::ProgressBar::new(progress.fraction)
                            .desired_height(7.0)
                            .fill(theme::ACCENT),
                    );
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(&progress.message)
                                .size(10.5)
                                .color(theme::MUTED),
                        );
                        if theme::ghost_button(ui, "Cancel download").clicked() {
                            cancel_download = true;
                        }
                    });
                }
            }

            if !blockers.is_empty() {
                ui.label(
                    RichText::new(format!(
                        "An update must wait for {} to finish.",
                        blockers.join(", ")
                    ))
                    .size(10.5)
                    .color(theme::MUTED),
                );
            } else if !running.is_empty() {
                ui.label(
                    RichText::new(format!(
                        "Running servers will be named before Crafthost restarts: {}.",
                        running.join(", ")
                    ))
                    .size(10.5)
                    .color(theme::MUTED),
                );
            }

            if found.is_some() {
                ui.add_space(2.0);
                ui.horizontal_wrapped(|ui| {
                    if ready {
                        if theme::primary_button(ui, "Install and restart").clicked() {
                            install = true;
                        }
                        if theme::ghost_button(ui, "Update on exit").clicked() {
                            defer = true;
                        }
                    } else if self.update.download.is_none()
                        && theme::primary_button(ui, "Download update").clicked()
                    {
                        download = true;
                    }
                    if skipped {
                        if theme::ghost_button(ui, "Don't skip this version").clicked() {
                            skip = Some(false);
                        }
                    } else if theme::ghost_button(ui, "Skip this version").clicked() {
                        skip = Some(true);
                    }
                });
            }
            ui.label(
                RichText::new(
                    "The update comes from the Crafthost site. Crafthost verifies the download's SHA-256 before offering it and never replaces this executable while it is running.",
                )
                .size(10.0)
                .color(theme::MUTED),
            );
        });

        if check {
            self.check_for_updates(true);
        }
        if download {
            self.begin_update_download();
        }
        if cancel_download {
            self.cancel_update_download();
        }
        if cancel_stop {
            self.cancel_update_stop();
        }
        if install {
            self.request_update_install();
        }
        if defer {
            self.request_update_on_exit();
        }
        if let Some(skipped) = skip {
            self.set_update_skipped(skipped);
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
        let eula_ok = minecraft::eula_accepted(&cfg.dir);
        let required_java = self.required_java_for(id, &cfg.jar_path());
        // A job that started before a Pro toggle may already be replacing files.
        // Do not let the visible Pro state change underneath it.
        let job_busy = self.job_in_flight(id);
        let installing_java = self
            .jobs
            .iter()
            .any(|job| matches!(&job.kind, crate::app::JobKind::Java { .. }) && !job.finished);
        let runtime_info = java_runtime::server_runtime(&cfg);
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
        let all_runtimes = java_runtime::all_server_runtimes(&self.cfg.servers);
        let runtime_total: u64 = all_runtimes
            .iter()
            .map(|(_, info)| info.manifest.disk_bytes)
            .sum();
        let shared_runtimes = java_runtime::shared_runtimes();
        let unverified_cache = java_runtime::shared_unverified();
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
        let pro_configs = pro::config_files(&cfg.dir);

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.update_card(ui);
                ui.add_space(10.0);
                self.setup_card(ui, id);
                ui.add_space(10.0);
                ui.columns(2, |cols| {
                    // ------------------------------------------------- runtime
                    theme::card().show(&mut cols[0], |ui| {
                        ui.set_width(ui.available_width());
                        card_header(ui, "Runtime", "how Java is launched", |ui| {
                            let pro_tip = if job_busy {
                                "Pro mode can be changed after the current background job finishes."
                            } else {
                                "Manual server setup; Java stays managed and hash-verified. The full Pro settings and raw config editor are at the bottom of this tab."
                            };
                            ui.add_enabled_ui(!job_busy, |ui| {
                                ui.checkbox(&mut cfg.pro_mode, "Pro mode")
                                    .on_hover_text(pro_tip);
                            });
                            if theme::primary_button(ui, "Save runtime").clicked() {
                                save_runtime = true;
                            }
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
                            if theme::ghost_button(ui, "Download").clicked() {
                                // Never pick a release behind the user's back: the
                                // version combo right below is the choice.
                                if cfg.version.is_empty() {
                                    version_missing = true;
                                } else {
                                    download = Some(cfg.version.clone());
                                }
                            }
                        });
                        let jar_help = if cfg.pro_mode {
                            "Server jar file, or empty when the loader's generated args file is the launch target"
                        } else {
                            "Server jar file inside the server folder"
                        };
                        ui.label(RichText::new(jar_help).size(11.0).color(theme::MUTED));

                        ui.add_space(2.0);
                        let current = if cfg.version.is_empty() {
                            "Not set".to_string()
                        } else {
                            cfg.version.clone()
                        };
                        ui.horizontal(|ui| {
                            let label =
                                ui.label(RichText::new("Version").size(12.0).color(theme::MUTED));
                            if releases.is_empty() {
                                if self.versions.running() {
                                    ui.spinner();
                                    ui.label(
                                        RichText::new("Fetching versions from Mojang…")
                                            .size(11.5)
                                            .color(theme::MUTED),
                                    );
                                } else {
                                    ui.label(
                                        RichText::new("No version list loaded.")
                                            .size(11.0)
                                            .color(theme::MUTED),
                                    );
                                    if theme::ghost_button(ui, "Load versions").clicked() {
                                        load_versions = true;
                                    }
                                }
                            } else {
                                egui::ComboBox::from_id_salt("mc_version")
                                    .selected_text(current)
                                    .width(ui.available_width() - 10.0)
                                    .show_ui(ui, |ui| {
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

                        ui.add_space(4.0);
                        ui.add(
                            egui::Slider::new(&mut cfg.memory_max_mb, 512..=16384)
                                .step_by(256.0)
                                .text("Maximum memory"),
                        );
                        if cfg.memory_min_mb > cfg.memory_max_mb {
                            cfg.memory_min_mb = cfg.memory_max_mb;
                        }
                        ui.add(
                            egui::Slider::new(&mut cfg.memory_min_mb, 256..=cfg.memory_max_mb)
                                .step_by(256.0)
                                .text("Initial memory"),
                        );

                        ui.add_space(4.0);
                        let java_label = ui
                            .label(RichText::new("Java runtime").size(12.0).color(theme::MUTED))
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
                        egui::ComboBox::from_id_salt("java_pick")
                            .selected_text(selected_java)
                            .width(ui.available_width())
                            .show_ui(ui, |ui| {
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
                                Some(true) => theme::ACCENT,
                                Some(false) => theme::AMBER,
                                // A custom path is checked by Start (which can ask
                                // `java -version`); do not claim it is too old here.
                                None => theme::MUTED,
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
                                            .color(theme::ACCENT),
                                    );
                                } else if compatible == Some(false) {
                                    ui.label(
                                        RichText::new("No installed Java meets this")
                                            .size(10.5)
                                            .color(theme::RED),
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
                                    RichText::new("Installing Java…")
                                        .size(10.5)
                                        .color(theme::MUTED),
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

                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new("Java stored in this server folder")
                                .size(12.0)
                                .color(theme::MUTED),
                        );
                        if let Some(info) = &runtime_info {
                            ui.horizontal(|ui| {
                                theme::chip(
                                    ui,
                                    &format!("Java {}", info.manifest.major),
                                    theme::ACCENT,
                                );
                                theme::chip(
                                    ui,
                                    &disk_label(info.manifest.disk_bytes),
                                    theme::MUTED,
                                );
                                ui.label(
                                    RichText::new(info.origin_label())
                                        .size(10.5)
                                        .color(theme::MUTED),
                                );
                            });
                            ui.label(
                                RichText::new(info.root.to_string_lossy())
                                    .size(10.0)
                                    .color(theme::MUTED),
                            );
                            if !remove_confirming {
                                if theme::ghost_button(ui, "Remove Java runtime…").clicked() {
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
                                    .color(theme::AMBER),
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
                                .color(theme::MUTED),
                            );
                            if !cfg.java_path.trim().is_empty() {
                                ui.label(
                                    RichText::new(format!(
                                        "Configured executable: {}",
                                        cfg.java_path
                                    ))
                                    .size(10.0)
                                    .color(theme::MUTED),
                                );
                            }
                        }
                        if !all_runtimes.is_empty() {
                            ui.label(
                                RichText::new(format!(
                                    "{} server-folder runtime{} · {} total. Each server's Settings page can remove its own copy.",
                                    all_runtimes.len(),
                                    if all_runtimes.len() == 1 { "" } else { "s" },
                                    disk_label(runtime_total)
                                ))
                                .size(10.0)
                                .color(theme::MUTED),
                            );
                        }
                        if !shared_runtimes.is_empty() || !unverified_cache.is_empty() {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!(
                                    "Shared download cache · {} · never launched. Servers copy from it; removing it only forces a fresh download.",
                                    disk_label(shared_total)
                                ))
                                .size(10.0)
                                .color(theme::MUTED),
                            );
                            for info in &shared_runtimes {
                                let major = info.manifest.major;
                                let cache_confirming = self.java_remove_cache_confirm == Some(major);
                                ui.horizontal(|ui| {
                                    theme::chip(
                                        ui,
                                        &format!("Java {major} cache"),
                                        theme::ACCENT,
                                    );
                                    theme::chip(
                                        ui,
                                        &disk_label(info.manifest.disk_bytes),
                                        theme::MUTED,
                                    );
                                    if !cache_confirming
                                        && theme::ghost_button(ui, "Remove cache…").clicked()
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
                                        .color(theme::AMBER),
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
                                        theme::AMBER,
                                    );
                                    theme::chip(ui, &disk_label(entry.disk_bytes), theme::MUTED);
                                    if !cache_confirming
                                        && theme::ghost_button(ui, "Remove cache…").clicked()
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
                                        .color(theme::AMBER),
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
                        theme::field(ui, "Server arguments", "--nogui", &mut cfg.server_args);
                        ui.checkbox(&mut cfg.auto_restart, "Restart automatically after a crash");

                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if eula_ok {
                                theme::chip(ui, "EULA accepted", theme::ACCENT);
                            } else {
                                theme::chip(ui, "EULA not accepted", theme::AMBER);
                                if theme::ghost_button(ui, "Accept EULA").clicked() {
                                    accept_eula = true;
                                }
                            }
                        });

                        ui.add_space(8.0);
                        ui.separator();
                        ui.horizontal(|ui| {
                            if theme::ghost_button(ui, "Open folder").clicked() {
                                open_folder = true;
                            }
                            if theme::danger_button(ui, "Delete or remove server…")
                                .on_hover_text(
                                    "Delete the server and its files, or only forget it here and keep the folder.",
                                )
                                .clicked()
                            {
                                remove = true;
                            }
                        });
                    });

                    // ---------------------------------------------- properties
                    theme::card().show(&mut cols[1], |ui| {
                        ui.set_width(ui.available_width());
                        card_header(ui, "Server properties", "server.properties", |ui| {
                            if theme::primary_button(ui, "Save properties").clicked() {
                                save_props = true;
                            }
                            if theme::ghost_button(ui, "Reload").clicked() {
                                reload_props = true;
                            }
                        });

                        let mut port = props.port();
                        let motd_label = ui
                            .horizontal(|ui| {
                                ui.label(RichText::new("Port").size(12.0).color(theme::MUTED));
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
                                ui.add_space(12.0);
                                ui.label(RichText::new("MOTD").size(12.0).color(theme::MUTED))
                                    .id
                            })
                            .inner;

                        ui.add_space(2.0);
                        let mut motd = props.get_or("motd", "A Minecraft server");
                        if ui
                            .add(
                                egui::TextEdit::singleline(&mut motd)
                                    .hint_text("Message of the day")
                                    .desired_width(f32::INFINITY),
                            )
                            .labelled_by(motd_label)
                            .changed()
                        {
                            props.set("motd", motd);
                        }

                        ui.add_space(4.0);
                        // Only write when the user picks a value: drawing the combo must
                        // not add keys to server.properties on its own.
                        let stored_mode = props.get_or("gamemode", "survival");
                        let mut gamemode = stored_mode.clone();
                        ui.horizontal(|ui| {
                            let label =
                                ui.label(RichText::new("Game mode").size(12.0).color(theme::MUTED));
                            egui::ComboBox::from_id_salt("gamemode")
                                .selected_text(gamemode.clone())
                                .show_ui(ui, |ui| {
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

                        let stored_difficulty = props.get_or("difficulty", "easy");
                        let mut difficulty = stored_difficulty.clone();
                        ui.horizontal(|ui| {
                            let label = ui
                                .label(RichText::new("Difficulty").size(12.0).color(theme::MUTED));
                            egui::ComboBox::from_id_salt("difficulty")
                                .selected_text(difficulty.clone())
                                .show_ui(ui, |ui| {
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

                        ui.add_space(4.0);
                        let mut max_players = props.get_u32("max-players", 20);
                        if ui
                            .add(egui::Slider::new(&mut max_players, 1..=200).text("Max players"))
                            .changed()
                        {
                            props.set("max-players", max_players.to_string());
                        }

                        let mut view_distance = props.get_u32("view-distance", 10);
                        if ui
                            .add(
                                egui::Slider::new(&mut view_distance, 3..=32).text("View distance"),
                            )
                            .changed()
                        {
                            props.set("view-distance", view_distance.to_string());
                        }

                        let mut sim_distance = props.get_u32("simulation-distance", 10);
                        if ui
                            .add(
                                egui::Slider::new(&mut sim_distance, 3..=32)
                                    .text("Simulation distance"),
                            )
                            .changed()
                        {
                            props.set("simulation-distance", sim_distance.to_string());
                        }

                        let mut spawn_protection = props.get_u32("spawn-protection", 16);
                        if ui
                            .add(
                                egui::Slider::new(&mut spawn_protection, 0..=64)
                                    .text("Spawn protection"),
                            )
                            .changed()
                        {
                            props.set("spawn-protection", spawn_protection.to_string());
                        }

                        ui.add_space(4.0);
                        let mut online_mode = props.get_bool("online-mode", true);
                        if ui
                            .checkbox(&mut online_mode, "Online mode (Mojang auth)")
                            .changed()
                        {
                            props.set_bool("online-mode", online_mode);
                        }
                        let mut pvp = props.get_bool("pvp", true);
                        if ui.checkbox(&mut pvp, "PvP enabled").changed() {
                            props.set_bool("pvp", pvp);
                        }
                        let mut whitelist = props.get_bool("white-list", false);
                        if ui.checkbox(&mut whitelist, "Whitelist enabled").changed() {
                            props.set_bool("white-list", whitelist);
                        }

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
                        let mut idle_timeout = props.get_u32("player-idle-timeout", 0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Idle kick (minutes, 0 = off)")
                                    .size(11.0)
                                    .color(theme::MUTED),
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

                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(
                                "Most properties apply after Save properties and a restart. \
                                 The server rewrites this file while running.",
                            )
                            .size(10.5)
                            .color(theme::MUTED),
                        );
                    });
                });
                ui.add_space(10.0);
                theme::card().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    card_header(ui, "Pro mode", "manual setup; Java stays managed", |ui| {
                        if theme::primary_button(ui, "Save Pro & runtime").clicked() {
                            save_runtime = true;
                        }
                    });
                    ui.add_enabled_ui(!job_busy, |ui| {
                        ui.checkbox(&mut cfg.pro_mode, "Enable Pro manual server setup");
                    });
                    if job_busy {
                        ui.label(
                            RichText::new(
                                "Pro mode can be changed after the current background job finishes.",
                            )
                            .size(10.5)
                            .color(theme::MUTED),
                        );
                    }
                    ui.label(
                        RichText::new(
                            "Pro mode stops Crafthost from choosing or replacing this server's jar, folder or launch command, and from making config edits on its own. Start, stop, files, logs and the tunnel keep working. One-click mode stays the default for every other server.",
                        )
                        .size(11.0)
                        .color(theme::MUTED),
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
                        .color(theme::AMBER),
                    );

                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(format!("Server folder: {}", cfg.dir.display()))
                            .size(11.5)
                            .color(theme::TEXT),
                    );
                    ui.horizontal(|ui| {
                        if theme::ghost_button(ui, "Choose existing folder…").clicked() {
                            pro_pick_folder = true;
                        }
                        if theme::ghost_button(ui, "Choose custom jar…").clicked() {
                            pro_pick_jar = true;
                        }
                    });
                    ui.label(
                        RichText::new(
                            "A folder may launch from a root server jar or from the platform's generated libraries/.../win_args.txt (Windows) or unix_args.txt (other platforms) file with no root jar.",
                        )
                        .size(10.5)
                        .color(theme::MUTED),
                    );
                    let launch_label = if cfg.jar.trim().is_empty()
                        && cfg.launch_args.trim().is_empty()
                    {
                        "Launch target: none yet — choose a jar/folder or set a loader args file"
                            .to_string()
                    } else if cfg.jar.trim().is_empty() {
                        format!(
                            "Launch target: loader args file (no root jar) · detected: {}",
                            cfg.software
                        )
                    } else {
                        format!("Launch target: {} · detected: {}", cfg.jar, cfg.software)
                    };
                    ui.label(RichText::new(launch_label).size(11.0).color(theme::MUTED));
                    if !cfg.launch_args.trim().is_empty() {
                        ui.label(
                            RichText::new(format!("Loader args file: @{}", cfg.launch_args))
                                .size(11.0)
                                .color(theme::MUTED),
                        );
                    }

                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Full custom launch (advanced)")
                            .size(12.0)
                            .color(theme::TEXT),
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
                        .color(theme::MUTED),
                    );

                    let preview_java = if !cfg.java_path.trim().is_empty() {
                        cfg.java_path.clone()
                    } else if let Some(info) = &runtime_info {
                        info.java.to_string_lossy().into_owned()
                    } else {
                        "java (unresolved until a runtime is installed)".to_string()
                    };
                    ui.add_space(6.0);
                    match runtime::command_preview(&preview_java, &cfg) {
                        Ok(preview) => {
                            theme::inset().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new("Command preview (display only; quoting is approximate)")
                                        .size(10.5)
                                        .color(theme::MUTED),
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
                                    .color(theme::MUTED),
                                );
                            });
                        }
                        Err(error) => {
                            ui.label(RichText::new(error).size(11.0).color(theme::RED));
                        }
                    }
                    for warning in pro::warnings(&cfg) {
                        ui.label(
                            RichText::new(format!("Warning: {warning}"))
                                .size(10.5)
                                .color(theme::AMBER),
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
                        .color(theme::MUTED),
                    );

                    ui.add_space(8.0);
                    ui.separator();
                    ui.label(
                        RichText::new("Raw config editor")
                            .size(12.0)
                            .color(theme::TEXT),
                    );
                    ui.label(
                        RichText::new(
                            "Files are saved exactly as typed and Crafthost does not validate their syntax. Saving a config never runs its contents as a command. The server may read these files on its next start.",
                        )
                        .size(10.5)
                        .color(theme::AMBER),
                    );
                    if pro_folder_unsaved {
                        ui.label(
                            RichText::new(
                                "Save Pro & runtime before opening config files for the new folder.",
                            )
                            .size(10.5)
                            .color(theme::AMBER),
                        );
                    } else {
                        ui.horizontal_wrapped(|ui| {
                            for (path, label) in pro_configs.iter().take(12) {
                                if theme::ghost_button(ui, label).clicked() {
                                    pro_open_config = Some(path.clone());
                                }
                            }
                            if theme::ghost_button(ui, "Browse all files…").clicked() {
                                self.tab = Tab::Files;
                            }
                        });
                    }
                });
                ui.add_space(10.0);
                self.restart_schedule_card(ui, id);
            });

        // Pro pickers change only the draft. Nothing is copied over an existing
        // folder or jar: the picked files are validated and recorded.
        if pro_pick_folder {
            if let Some(folder) = rfd::FileDialog::new()
                .set_title("Choose an existing Minecraft server folder")
                .pick_folder()
            {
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
            if let Some(jar) = rfd::FileDialog::new()
                .set_title("Choose a Minecraft server jar")
                .add_filter("Java server jar", &["jar"])
                .pick_file()
            {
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
            // `props` may hold edits that are not on disk yet. Keep `port` —
            // what the stopped header reports and Start will bind — at its last
            // saved value; Save properties updates it.
            state.props = props.clone();
        }

        if load_versions {
            self.retry_versions();
        }
        if accept_eula {
            match minecraft::accept_eula(&cfg.dir) {
                Ok(()) => self.toast("EULA accepted — the server can start now.", false),
                Err(err) => self.toast(format!("Could not write eula.txt: {err}"), true),
            }
        }
        if save_runtime {
            // A migration/Multiverse/restore job captured this server's jar or
            // version. Saving a new path underneath it would make the completed
            // job and the next Start disagree.
            if self.job_in_flight(id) {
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
            if self.job_in_flight(id) {
                self.toast(
                    "Wait for the background job to finish before saving server.properties.",
                    true,
                );
            } else {
                match props.save(&cfg.dir) {
                    Ok(()) => {
                        let port = props.port();
                        if let Some(state) = self.server_ui.get_mut(id) {
                            state.props = props.clone();
                            state.port = port;
                        }
                        self.toast("server.properties saved.", false);
                    }
                    Err(err) => self.toast(format!("Could not save properties: {err}"), true),
                }
            }
        }
        if reload_props {
            self.load_server(id);
            self.toast("Properties reloaded from disk.", false);
        }
        if open_folder {
            minecraft::reveal_dir(&cfg.dir);
        }
        if remove {
            self.show_remove = Some(id.to_string());
        }
        if let Some(major) = install_java {
            self.install_java(major);
        }
        if let Some(major) = ask_remove_cache {
            self.java_remove_cache_confirm = Some(major);
        }
        if cancel_remove_cache {
            self.java_remove_cache_confirm = None;
        }
        if confirm_remove_cache {
            if let Some(major) = self.java_remove_cache_confirm {
                self.remove_java_cache(major);
            }
        }
        if cancel_remove_java {
            self.java_remove_confirm = None;
        }
        if ask_remove_java {
            self.java_remove_confirm = Some(id.to_string());
        }
        if confirm_remove_java {
            self.remove_java_runtime(id);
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
