use egui::{Align2, RichText};

use crate::app::{App, WorldCommandState};
use crate::migration;
use crate::minecraft;
use crate::multiworld::{self, WorldEnvironment, WorldSpec};
use crate::presets::ServerPreset;
use crate::theme;
use crate::world_import;

impl App {
    /// Entry point at the top of Settings. The detailed flows live in dialogs
    /// so version migration, presets and multiworld stay discoverable without
    /// making an already dense settings page harder to scan.
    pub fn setup_card(&mut self, ui: &mut egui::Ui, id: &str) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("Setup").size(15.0).strong());
                ui.label(
                    RichText::new("migration, presets and multiworld")
                        .size(11.5)
                        .color(theme::MUTED),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::ghost_button(ui, "Multiworld").clicked() {
                        self.open_multiworld(id);
                    }
                    if theme::ghost_button(ui, "Server presets").clicked() {
                        self.open_presets(id);
                    }
                    if theme::ghost_button(ui, "Migrate version").clicked() {
                        self.open_migration(id);
                    }
                });
            });
            ui.add_space(4.0);
            let commands = self
                .server_ui
                .get(id)
                .map(|state| state.world_commands.clone())
                .unwrap_or_default();
            let queued = commands
                .iter()
                .filter(|command| command.state == WorldCommandState::Queued)
                .count();
            let sent: Vec<&str> = commands
                .iter()
                .filter(|command| command.state == WorldCommandState::Sent)
                .map(|command| command.world.as_str())
                .collect();
            let created: Vec<&str> = commands
                .iter()
                .filter(|command| command.state == WorldCommandState::Created)
                .map(|command| command.world.as_str())
                .collect();
            let present: Vec<&str> = commands
                .iter()
                .filter(|command| command.state == WorldCommandState::AlreadyPresent)
                .map(|command| command.world.as_str())
                .collect();
            let failed: Vec<String> = commands
                .iter()
                .filter_map(|command| match &command.state {
                    WorldCommandState::Failed(reason) => {
                        Some(format!("{} ({reason})", command.world))
                    }
                    _ => None,
                })
                .collect();
            if queued + sent.len() + created.len() + present.len() > 0 {
                let mut status = String::new();
                if queued > 0 {
                    status.push_str(&format!("{queued} queued"));
                }
                if !sent.is_empty() {
                    if !status.is_empty() {
                        status.push_str(" · ");
                    }
                    status.push_str(&format!("waiting for Multiverse: {}", sent.join(", ")));
                }
                if !created.is_empty() {
                    if !status.is_empty() {
                        status.push_str(" · ");
                    }
                    status.push_str(&format!("created: {}", created.join(", ")));
                }
                if !present.is_empty() {
                    if !status.is_empty() {
                        status.push_str(" · ");
                    }
                    status.push_str(&format!("already present: {}", present.join(", ")));
                }
                ui.label(
                    RichText::new(format!(
                        "Multiworld: {status}. Commands run after the server reports ready."
                    ))
                    .size(10.5)
                    .color(theme::ACCENT),
                );
            }
            if !failed.is_empty() {
                for failure in &failed {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("Multiworld failed: {failure}."))
                                .size(10.5)
                                .color(theme::RED),
                        )
                        .wrap(),
                    );
                }
                ui.horizontal(|ui| {
                    if theme::ghost_button(ui, "Retry failed").clicked() {
                        self.retry_failed_worlds(id);
                    }
                });
            }
            if !created.is_empty() || !present.is_empty() || !failed.is_empty() {
                ui.horizontal(|ui| {
                    if theme::ghost_button(ui, "Clear results").clicked() {
                        self.clear_world_results(id);
                    }
                });
            }
            if let Some(cfg) = self.cfg.find(id) {
                ui.label(
                    RichText::new(format!(
                        "{} · Minecraft {}",
                        if cfg.software.is_empty() {
                            "Unknown software"
                        } else {
                            &cfg.software
                        },
                        if cfg.version.is_empty() {
                            "version unknown"
                        } else {
                            &cfg.version
                        }
                    ))
                    .size(11.0)
                    .color(theme::MUTED),
                );
            }
            ui.label(
                RichText::new(
                    "Migration keeps worlds, player data, plugins, mods and packs, \
                     makes a safety backup first, and can switch Vanilla ↔ Paper.",
                )
                .size(10.5)
                .color(theme::MUTED),
            );
        });
    }

    pub fn setup_dialogs(&mut self, ctx: &egui::Context) {
        self.migration_dialog(ctx);
        self.presets_dialog(ctx);
        self.multiworld_dialog(ctx);
    }

    fn migration_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_migration {
            return;
        }
        let Some(id) = self.migration_server.clone() else {
            self.show_migration = false;
            return;
        };
        let Some(cfg) = self.cfg.find(&id).cloned() else {
            self.show_migration = false;
            return;
        };
        let assets = self.migration.assets.clone().unwrap_or_default();
        let running = self.live_status_of(&id).is_active();
        let busy = self.job_in_flight(&id);
        let source_supported = migration::Software::is_supported_software(&cfg.software);
        let world_version = world_import::world_version(&cfg.dir);
        let mut open = true;
        let mut migrate = false;
        let mut cancel = false;
        let mut retry = false;

        egui::Window::new("Migrate server")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(640.0)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(620.0);
                ui.label(
                    RichText::new(format!(
                        "{} is on Minecraft {} ({})",
                        cfg.name,
                        if cfg.version.is_empty() {
                            "unknown version"
                        } else {
                            &cfg.version
                        },
                        if cfg.software.is_empty() {
                            "unknown software"
                        } else {
                            &cfg.software
                        }
                    ))
                    .size(13.0)
                    .strong(),
                );
                ui.add_space(3.0);
                ui.label(
                    RichText::new(
                        "Everything in the server folder is kept: worlds and player data, plugins, \
                         mods, resource packs, whitelist/ops and configuration. A safety backup \
                         of the folder is written before the jar changes.",
                    )
                    .size(11.5)
                    .color(theme::MUTED),
                );

                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!(
                        "Carried across: {} worlds · {} players · {} plugins · {} mods · {} resource packs · {} configs",
                        assets.worlds.len(),
                        assets.players,
                        assets.plugins,
                        assets.mods,
                        assets.resource_packs,
                        assets.config_files
                    ))
                    .size(11.5)
                    .color(theme::ACCENT),
                );

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Target Minecraft version")
                                .size(12.0)
                                .color(theme::MUTED),
                        );
                        if self.releases.is_empty() {
                            if self.versions.running() {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(
                                        RichText::new("Loading releases…")
                                            .size(11.5)
                                            .color(theme::MUTED),
                                    );
                                });
                            } else {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("Could not load the release list.")
                                            .size(11.5)
                                            .color(theme::RED),
                                    );
                                    if theme::ghost_button(ui, "Retry").clicked() {
                                        retry = true;
                                    }
                                });
                            }
                        } else {
                            theme::combo_box(ui, egui::ComboBox::from_id_salt("migration_version")
                                .selected_text(if self.migration.target_version.is_empty() {
                                    "Choose a version".to_string()
                                } else {
                                    self.migration.target_version.clone()
                                })
                                .width(230.0)
                                ,
        |ui| {
                                    for version in &self.releases {
                                        let selected =
                                            self.migration.target_version == *version;
                                        if ui.selectable_label(selected, version).clicked() {
                                            self.migration.target_version = version.clone();
                                        }
                                    }
                                });
                        }
                    });
                    ui.add_space(30.0);
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Server software")
                                .size(12.0)
                                .color(theme::MUTED),
                        );
                        theme::combo_box(ui, egui::ComboBox::from_id_salt("migration_software")
                            .selected_text(self.migration.software.label())
                            .width(150.0)
                            ,
        |ui| {
                                for software in migration::Software::ALL {
                                    if ui
                                        .selectable_label(
                                            self.migration.software == software,
                                            software.label(),
                                        )
                                        .clicked()
                                    {
                                        self.migration.software = software;
                                    }
                                }
                            });
                    });
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new(self.migration.software.description())
                        .size(10.5)
                        .color(theme::MUTED),
                );
                ui.label(
                    RichText::new(
                        "Vanilla and Paper are installed automatically. Forge, Fabric and Quilt \
                         folders keep their mods and config, but this dialog does not install a \
                         loader jar.",
                    )
                    .size(10.0)
                    .color(theme::MUTED),
                );
                if !source_supported {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!(
                            "This server is labelled {} — not Vanilla or Paper. Its current \
                             loader jar will be replaced; mods stay on disk but will not load \
                             until you install that loader for the target version.",
                            if cfg.software.is_empty() {
                                "Unknown"
                            } else {
                                &cfg.software
                            }
                        ))
                        .size(10.5)
                        .color(theme::AMBER),
                    );
                    ui.checkbox(
                        &mut self.migration.acknowledge_loader,
                        "I understand and want to replace the loader jar",
                    );
                }

                if running {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Stop the server before migrating.")
                            .size(11.0)
                            .color(theme::RED),
                    );
                } else if busy {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Wait for the running background job to finish.")
                            .size(11.0)
                            .color(theme::AMBER),
                    );
                }
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "Downgrades are not guaranteed by Minecraft: old servers can open newer \
                         worlds, but may lose newer blocks/entities. The pre-migration backup is \
                         your rollback. Plugins that do not support the target version can fail; \
                         they are copied unchanged for you to update.",
                    )
                    .size(10.5)
                    .color(theme::AMBER),
                );
                if let Some(world_version) = &world_version {
                    if world_import::version_is_newer(world_version, &self.migration.target_version) {
                        ui.label(
                            RichText::new(format!(
                                "This server's world was saved by Minecraft {world_version}, but the target is {}. An older server cannot read newer chunks: they are dropped and regenerated, and the log says 'chunk data will be lost'. Safe path: keep the server on {world_version} and keep the original world untouched.",
                                self.migration.target_version
                            ))
                            .size(10.5)
                            .color(theme::AMBER),
                        );
                    }
                }

                ui.add_space(10.0);
                ui.separator();
                ui.horizontal(|ui| {
                    let ready = !running
                        && !busy
                        && (source_supported || self.migration.acknowledge_loader)
                        && !self.migration.target_version.is_empty()
                        && !self.jobs.iter().any(|job| {
                            !job.finished
                                && matches!(
                                    &job.kind,
                                    crate::app::JobKind::Migration { .. }
                                )
                        });
                    if ui
                        .add_enabled(
                            ready,
                            egui::Button::new(
                                RichText::new("Migrate now")
                                    .color(if ready {
                                        egui::Color32::from_rgb(12, 22, 12)
                                    } else {
                                        theme::MUTED
                                    })
                                    .strong(),
                            )
                            .fill(if ready {
                                theme::ACCENT
                            } else {
                                theme::ACCENT_DIM
                            })
                            .corner_radius(7)
                            .min_size(egui::vec2(0.0, 30.0)),
                        )
                        .clicked()
                    {
                        migrate = true;
                    }
                    if theme::ghost_button(ui, "Cancel").clicked() {
                        cancel = true;
                    }
                });
            });

        if retry {
            self.retry_versions();
        }
        if migrate {
            self.show_migration = false;
            let target = self.migration.target_version.clone();
            self.migrate_server(&id, target, self.migration.software);
        } else if cancel || !open {
            self.show_migration = false;
        }
    }

    fn presets_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_presets {
            return;
        }
        let Some(id) = self.preset_server.clone() else {
            self.show_presets = false;
            return;
        };
        let running = self.live_status_of(&id).is_active();
        let busy = self.job_in_flight(&id);
        let mut open = true;
        let mut apply: Option<ServerPreset> = None;
        let mut cancel = false;

        egui::Window::new("Server presets")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(600.0)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(580.0);
                ui.label(
                    RichText::new(
                        "One click writes a known-good gameplay profile to server.properties. \
                         Port, MOTD, world name/seed and whitelist are preserved.",
                    )
                    .size(11.5)
                    .color(theme::MUTED),
                );
                if running {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Stop the server before applying a preset.")
                            .size(11.0)
                            .color(theme::RED),
                    );
                } else if busy {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Wait for the running background job to finish.")
                            .size(11.0)
                            .color(theme::AMBER),
                    );
                }
                ui.add_space(8.0);
                for preset in ServerPreset::ALL {
                    theme::inset().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(RichText::new(preset.label()).size(14.0).strong());
                                ui.label(
                                    RichText::new(preset.tagline())
                                        .size(11.0)
                                        .color(theme::ACCENT),
                                );
                                ui.label(
                                    RichText::new(preset.description())
                                        .size(11.0)
                                        .color(theme::MUTED),
                                );
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add_enabled(
                                            !running && !busy,
                                            egui::Button::new(format!("Apply {}", preset.label()))
                                                .min_size(egui::vec2(90.0, 28.0)),
                                        )
                                        .clicked()
                                    {
                                        apply = Some(preset);
                                    }
                                },
                            );
                        });
                    });
                    ui.add_space(5.0);
                }
                ui.horizontal(|ui| {
                    if theme::ghost_button(ui, "Close").clicked() {
                        cancel = true;
                    }
                    ui.label(
                        RichText::new(
                            "A preset only changes server.properties; it does not delete worlds.",
                        )
                        .size(10.5)
                        .color(theme::MUTED),
                    );
                });
            });

        if let Some(preset) = apply {
            if self.apply_preset(&id, preset) {
                self.show_presets = false;
            }
        } else if cancel || !open {
            self.show_presets = false;
        }
    }

    fn multiworld_dialog(&mut self, ctx: &egui::Context) {
        if !self.show_multiworld {
            return;
        }
        let Some(id) = self.multiworld_server.clone() else {
            self.show_multiworld = false;
            return;
        };
        let Some(cfg) = self.cfg.find(&id).cloned() else {
            self.show_multiworld = false;
            return;
        };
        let existing = multiworld::existing_worlds(&cfg.dir);
        let plugin = multiworld::find_multiverse(&cfg.dir);
        let paper = cfg.software.eq_ignore_ascii_case(minecraft::SOFTWARE_PAPER);
        let running = self.live_status_of(&id).is_active();
        let busy = self.job_in_flight(&id);
        let mut open = true;
        let mut add = false;
        let mut setup = false;
        let mut cancel = false;
        let mut remove: Option<usize> = None;
        let mut open_migration = false;

        egui::Window::new("Multiworld setup")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(620.0)
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(600.0);
                ui.label(
                    RichText::new(
                        "Run several independent worlds in one server with Multiverse-Core. \
                         Crafthost installs the plugin from Modrinth, queues the world \
                         creation commands after the server is ready, and reports each result.",
                    )
                    .size(11.5)
                    .color(theme::MUTED),
                );
                ui.add_space(4.0);
                if !existing.is_empty() {
                    ui.label(
                        RichText::new(format!("Already on disk: {}", existing.join(", ")))
                            .size(11.0)
                            .color(theme::MUTED),
                    );
                }
                ui.label(
                    RichText::new(if paper {
                        if plugin.is_some() {
                            "Multiverse-Core detected in plugins/."
                        } else {
                            "Paper detected. Multiverse-Core will be downloaded when you set up."
                        }
                    } else {
                        "Multiworld requires Paper so plugins can load. Switch the server with \
                         Version migration first."
                    })
                    .size(11.0)
                    .color(if paper { theme::ACCENT } else { theme::AMBER }),
                );
                if !paper {
                    ui.add_space(4.0);
                    if theme::ghost_button(ui, "Open version migration").clicked() {
                        open_migration = true;
                    }
                }

                ui.add_space(8.0);
                ui.label(RichText::new("Worlds to create").size(12.5).strong());
                if self.multiworld.worlds.is_empty() {
                    ui.label(
                        RichText::new("No new worlds queued yet.")
                            .size(11.0)
                            .color(theme::MUTED),
                    );
                }
                for (index, world) in self.multiworld.worlds.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "{}  ·  {}",
                                world.name,
                                world.environment.label()
                            ))
                            .size(12.0),
                        );
                        if ui.small_button("Remove").clicked() {
                            remove = Some(index);
                        }
                    });
                }
                if let Some(index) = remove {
                    if index < self.multiworld.worlds.len() {
                        self.multiworld.worlds.remove(index);
                    }
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let label = ui
                        .label(
                            RichText::new("New world name")
                                .size(12.0)
                                .color(theme::MUTED),
                        )
                        .id;
                    ui.add_sized(
                        [180.0, 26.0],
                        egui::TextEdit::singleline(&mut self.multiworld.name)
                            .hint_text("e.g. pvp_arena"),
                    )
                    .labelled_by(label);
                    theme::combo_box(
                        ui,
                        egui::ComboBox::from_id_salt("multiworld_env")
                            .selected_text(self.multiworld.environment.label())
                            .width(120.0),
                        |ui| {
                            for env in WorldEnvironment::ALL {
                                if ui
                                    .selectable_label(
                                        self.multiworld.environment == env,
                                        env.label(),
                                    )
                                    .clicked()
                                {
                                    self.multiworld.environment = env;
                                }
                            }
                        },
                    );
                    if theme::ghost_button(ui, "Add world").clicked() {
                        add = true;
                    }
                });
                if add {
                    if self.multiworld.worlds.len() >= 8 {
                        self.toast("Create up to 8 worlds at a time.", true);
                    } else if let Some(world) =
                        WorldSpec::new(&self.multiworld.name, self.multiworld.environment)
                    {
                        if self
                            .multiworld
                            .worlds
                            .iter()
                            .any(|queued| queued.name == world.name)
                        {
                            self.toast("That world is already in the queue.", true);
                        } else {
                            self.multiworld.worlds.push(world);
                            self.multiworld.name.clear();
                        }
                    } else {
                        self.toast("Use 1–32 letters, numbers, _ or - for a world name.", true);
                    }
                }

                ui.add_space(8.0);
                ui.separator();
                ui.horizontal(|ui| {
                    let ready = paper && !running && !busy && !self.multiworld.worlds.is_empty();
                    if ui
                        .add_enabled(
                            ready,
                            egui::Button::new(RichText::new("Set up worlds").strong())
                                .fill(if ready {
                                    theme::ACCENT
                                } else {
                                    theme::ACCENT_DIM
                                })
                                .corner_radius(7)
                                .min_size(egui::vec2(0.0, 30.0)),
                        )
                        .clicked()
                    {
                        setup = true;
                    }
                    if theme::ghost_button(ui, "Cancel").clicked() {
                        cancel = true;
                    }
                    if running {
                        ui.label(
                            RichText::new("Stop the server before setup.")
                                .size(10.5)
                                .color(theme::MUTED),
                        );
                    } else if busy {
                        ui.label(
                            RichText::new("Wait for the background job to finish.")
                                .size(10.5)
                                .color(theme::MUTED),
                        );
                    }
                });
                ui.label(
                    RichText::new(
                        "Worlds are created after you press Start. The server must be Paper; \
                         the plugin and worlds are not installed into Vanilla servers.",
                    )
                    .size(10.5)
                    .color(theme::MUTED),
                );
            });

        if open_migration {
            self.show_multiworld = false;
            self.open_migration(&id);
        } else if setup {
            self.show_multiworld = false;
            let worlds = self.multiworld.worlds.clone();
            self.start_multiworld_setup(&id, worlds);
        } else if cancel || !open {
            self.show_multiworld = false;
        }
    }
}
