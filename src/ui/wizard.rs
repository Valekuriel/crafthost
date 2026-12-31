//! The Server Assistant: Quick setup and a guided creation flow.
//!
//! The rules live in `crate::wizard`; this file only draws them and collects
//! one action per frame. Nothing here waits on the network or joins a worker.

use egui::{Align, Layout, RichText};

use crate::app::{App, NewServerForm};
use crate::loader::ServerFlavor;
use crate::minecraft;
use crate::node;
use crate::preflight;
use crate::theme;
use crate::ui::nodes::stats_line;
use crate::wizard::{self, Purpose, Step, WorldChoice};

use super::common::dialog_auto_focus;

enum Action {
    Close,
    Manual,
    Quick,
    Next,
    Back,
    Edit(Step),
    Create,
    DownloadJava(u32),
    PickServerFolder,
    PickWorldFolder,
    PickWorldZip,
    FindPort,
    UseRam(u32),
    AcceptEula,
    SetupPlayit,
    ReloadLoader,
    UseLoader(ServerFlavor),
}

fn note(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(10.5).color(theme::muted()));
}

fn warning(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(10.5).color(theme::red()));
}

fn good(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(10.5).color(theme::accent()));
}

fn choice(ui: &mut egui::Ui, selected: bool, label: &str) -> bool {
    if selected {
        theme::primary_button(ui, label).clicked()
    } else {
        theme::ghost_button(ui, label).clicked()
    }
}

fn field_label(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(10.5).color(theme::muted()));
}

impl App {
    /// Open the Assistant from the server list. The detailed New Server form
    /// stays available beside it.
    pub fn open_server_assistant(&mut self) {
        let reserved: Vec<u16> = self
            .cfg
            .servers
            .iter()
            .map(|server| minecraft::Properties::load(&server.dir).port())
            .collect();
        let latest = self.releases.first().cloned();
        self.wizard
            .open_chooser(&wizard::default_base(), latest.as_deref(), &reserved);
        self.ensure_versions();
        if self.can_manage_nodes() {
            self.refresh_node_stats();
        }
    }

    pub fn wizard_dialog(&mut self, ctx: &egui::Context) {
        if !self.wizard.open {
            return;
        }
        if self.wizard.version.is_empty() {
            if let Some(latest) = self.releases.first() {
                self.wizard.version = latest.clone();
            }
        }
        self.wizard.sync_folder(&wizard::default_base());
        let total_mb = self
            .resources
            .last()
            .and_then(|sample| sample.system.ram_total_bytes)
            .map(|bytes| bytes / (1024 * 1024))
            .filter(|mb| *mb > 0)
            .unwrap_or(8192);
        if self.wizard.ram_auto {
            self.wizard.ram_mb =
                wizard::recommend_ram(total_mb, self.wizard.players, self.wizard.purpose.modded());
        }
        // The existing creation engine reads these two fields for loader
        // metadata. Keep them in step with the flow even before Create.
        self.new.server_type = self.wizard.software;
        self.new.version = self.wizard.version.clone();
        if self.wizard.software.needs_loader() {
            // Use the loader's own supported game list, like the New Server
            // dialog, so the default Minecraft version is one the loader
            // actually publishes builds for.
            self.ensure_source_versions();
            if self.source_versions_key == Some(self.wizard.software)
                && !self.source_versions_list.is_empty()
                && !self
                    .source_versions_list
                    .iter()
                    .any(|version| version == &self.wizard.version)
            {
                if let Some(first) = self.source_versions_list.first().cloned() {
                    self.wizard.version = first;
                    self.new.version = self.wizard.version.clone();
                    self.reset_loader_choice();
                }
            }
            self.new.version = self.wizard.version.clone();
            self.ensure_loader_versions();
        }

        let versions = if self.wizard.software.needs_loader()
            && self.source_versions_key == Some(self.wizard.software)
            && !self.source_versions_list.is_empty()
        {
            self.source_versions_list.clone()
        } else {
            self.releases.clone()
        };
        let servers = self.cfg.servers.clone();
        let server_ports: Vec<(u16, String)> = servers
            .iter()
            .map(|server| {
                (
                    minecraft::Properties::load(&server.dir).port(),
                    server.name.clone(),
                )
            })
            .collect();
        let required = wizard::required_java(&self.wizard.version);
        let java_majors: Vec<u32> = self
            .java_list
            .iter()
            .filter_map(crate::minecraft::JavaInstall::major)
            .collect();
        let java_ready = java_majors.iter().any(|major| *major >= required)
            || crate::java_runtime::shared_runtime_root(required).is_dir();
        let java_busy = self.java_setup.open && self.java_setup.major == required;
        let java_error = self
            .java_setup
            .error
            .clone()
            .map(|error| crate::redact::text(&error));
        let loader_ready =
            !self.wizard.software.needs_loader() || !self.loader_catalog.versions.is_empty();
        let loader_loading = self.loader_async.running();
        let loader_error = self
            .loader_error
            .clone()
            .map(|error| crate::redact::text(&error));
        let can_pick_node = self.can_manage_nodes();
        let node_stats = self.nodes_ui.stats.clone();
        let node_options: Vec<(String, String, Option<node::NodeStats>, String)> = {
            let local_name = if self.node_identity.name.trim().is_empty() {
                "Local node".to_string()
            } else {
                self.node_identity.name.clone()
            };
            let ram_needed = u64::from(self.wizard.ram_mb);
            let min_disk = crate::preflight::MIN_FREE_DISK_MB;
            let local_stats = node_stats.get(node::LOCAL_NODE_ID).cloned();
            let local_used_ram: u64 = self
                .cfg
                .servers
                .iter()
                .filter(|server| server.is_local_node(&self.node_identity.id))
                .map(|server| u64::from(server.memory_max_mb))
                .sum();
            let local_total_ram = local_stats
                .as_ref()
                .and_then(|stats| stats.memory_total_bytes)
                .map(|bytes| bytes / (1024 * 1024));
            let local_free_ram = local_total_ram.map(|total| total.saturating_sub(local_used_ram));
            let local_free_disk = local_stats
                .as_ref()
                .and_then(|stats| stats.disk_free_bytes)
                .map(|bytes| bytes / (1024 * 1024));
            let local_fits = local_free_ram.is_none_or(|free| ram_needed <= free)
                && local_free_disk.is_none_or(|free| free >= min_disk);
            let local_detail = format!(
                "{} | Free RAM {} | Free disk {}",
                stats_line(local_stats.as_ref()),
                local_free_ram
                    .map(|free| format!("{free} MB"))
                    .unwrap_or_else(|| "n/a".to_string()),
                local_free_disk
                    .map(|free| format!("{free} MB"))
                    .unwrap_or_else(|| "n/a".to_string())
            );
            let mut options = Vec::new();
            if local_fits {
                options.push((
                    String::new(),
                    format!("{local_name} (local)"),
                    local_stats,
                    local_detail,
                ));
            }
            for record in &self.nodes.nodes {
                if record.is_disabled() {
                    continue;
                }
                let assigned: Vec<&crate::model::ServerConfig> = self
                    .cfg
                    .servers
                    .iter()
                    .filter(|server| server.node_id.trim() == record.id)
                    .collect();
                if record.max_servers > 0 && assigned.len() >= record.max_servers as usize {
                    continue;
                }
                let used_ram: u64 = assigned
                    .iter()
                    .map(|server| u64::from(server.memory_max_mb))
                    .sum();
                let used_disk: u64 = assigned.iter().map(|server| server.disk_limit_mb).sum();
                let stats = node_stats.get(&record.id).cloned();
                let total_ram = if record.total_ram_mb > 0 {
                    record.total_ram_mb
                } else {
                    stats
                        .as_ref()
                        .and_then(|stats| stats.memory_total_bytes)
                        .map(|bytes| bytes / (1024 * 1024))
                        .unwrap_or(0)
                };
                let free_ram = (total_ram > 0).then(|| total_ram.saturating_sub(used_ram));
                if free_ram.is_some_and(|free| ram_needed > free) {
                    continue;
                }
                let free_disk = if record.total_disk_mb > 0 {
                    Some(record.total_disk_mb.saturating_sub(used_disk))
                } else {
                    stats
                        .as_ref()
                        .and_then(|stats| stats.disk_free_bytes)
                        .map(|bytes| bytes / (1024 * 1024))
                };
                if free_disk.is_some_and(|free| free < min_disk) {
                    continue;
                }
                let detail = format!(
                    "{} | Free RAM {} | Free disk {}",
                    stats_line(stats.as_ref()),
                    free_ram
                        .map(|free| format!("{free} MB"))
                        .unwrap_or_else(|| "n/a".to_string()),
                    free_disk
                        .map(|free| format!("{free} MB"))
                        .unwrap_or_else(|| "n/a".to_string())
                );
                options.push((record.id.clone(), record.name.clone(), stats, detail));
            }
            options
        };
        let remote_node = {
            let id = self.wizard.node_id.trim();
            !id.is_empty() && id != node::LOCAL_NODE_ID && id != self.node_identity.id
        };
        let port_other = server_ports
            .iter()
            .find(|(port, _)| *port == self.wizard.port)
            .map(|(_, name)| name.clone());
        let port_free = if remote_node {
            true
        } else {
            minecraft::port_is_available(self.wizard.port)
        };
        let folder_path = std::path::PathBuf::from(self.wizard.folder.trim());
        let folder_error = if remote_node {
            wizard::node_folder_problem(&folder_path)
        } else {
            wizard::folder_problem(&folder_path, &servers)
        };
        let disk_free = if remote_node {
            None
        } else {
            preflight::disk_free_bytes(&folder_path)
        };
        let preflight_version = self.wizard.version.clone();
        let preflight_input = preflight::Input {
            version: &preflight_version,
            software: self.wizard.software,
            required_java: Some(required),
            java_ready,
            java_busy,
            java_error: java_error.as_deref(),
            ram_mb: self.wizard.ram_mb,
            total_ram_mb: total_mb,
            players: self.wizard.players,
            modded: self.wizard.purpose.modded(),
            port: self.wizard.port,
            port_owner: port_other.as_deref(),
            port_free,
            folder_error: folder_error.as_deref(),
            folder: Some(folder_path.as_path()),
            disk_free_bytes: disk_free,
            eula_accepted: self.wizard.accept_eula,
            existing_tunnels: servers
                .iter()
                .filter(|server| server.tunnel_enabled)
                .count(),
            playit_linked: self.playit.linked(),
            playit_agent_installed: self.playit.agent_installed(),
            loader_ready,
            loader_busy: loader_loading,
            loader_error: loader_error.as_deref(),
            remote: remote_node,
            node_capacity_error: None,
        };
        let findings = preflight::evaluate(&preflight_input);

        let mut action: Option<Action> = None;
        let mut open = self.wizard.open;
        egui::Window::new("Server Assistant")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(theme::dialog_width(ctx, 720.0))
            .show(ctx, |ui| {
                ui.set_width(theme::dialog_content_width(ui, 700.0));
                let w = &mut self.wizard;
                if w.step != Step::Start {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "Step {} of 9 - {}",
                                w.step.number(),
                                w.step.label()
                            ))
                            .size(10.0)
                            .strong()
                            .color(theme::accent()),
                        );
                        ui.label(
                            RichText::new("Every answer has a safe default.")
                                .size(10.0)
                                .color(theme::muted()),
                        );
                    });
                    ui.add_space(4.0);
                }

                match w.step {
                    Step::Start => {
                        ui.label(
                            RichText::new("Create a server without learning every option.")
                                .size(18.0)
                                .strong(),
                        );
                        note(
                            ui,
                            "Answer one question if you want, or use all recommended values.",
                        );
                        if can_pick_node {
                            ui.add_space(8.0);
                            field_label(ui, "Node");
                            for (id, name, _stats, detail) in &node_options {
                                ui.horizontal(|ui| {
                                    if choice(ui, w.node_id == *id, name) {
                                        w.node_id = id.clone();
                                    }
                                    note(ui, detail);
                                });
                            }
                            if node_options.is_empty() {
                                note(
                                    ui,
                                    "No node has enough free capacity for this server. Lower the memory or free capacity on a node.",
                                );
                            }
                        }
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            let response = theme::primary_button(ui, "Quick setup");
                            dialog_auto_focus(ctx, "wizard-quick", &response);
                            if response.clicked() {
                                action = Some(Action::Quick);
                            }
                            if theme::ghost_button(ui, "Guided setup").clicked() {
                                action = Some(Action::Next);
                            }
                        });
                        ui.add_space(6.0);
                        note(
                            ui,
                            "Quick setup: Paper, the latest stable Minecraft version, a free port, \
                             recommended memory and online mode. The server is ready to start.",
                        );
                        note(
                            ui,
                            "Guided setup asks what the server is for, then recommends software, \
                             memory, world and access. You can change every answer.",
                        );
                        ui.add_space(6.0);
                        if theme::text_button(ui, "Manual setup").clicked() {
                            action = Some(Action::Manual);
                        }
                        if versions.is_empty() {
                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                ui.spinner();
                                note(ui, "Loading the Minecraft version list...");
                            });
                        }
                    }
                    Step::Purpose => {
                        ui.label(RichText::new("What is this server for?").size(16.0).strong());
                        note(ui, "This picks safe defaults. You can change them later.");
                        ui.add_space(8.0);
                        for purpose in Purpose::ALL {
                            ui.horizontal(|ui| {
                                if choice(ui, w.purpose == purpose, purpose.label()) {
                                    w.choose_purpose(purpose);
                                }
                                note(ui, purpose.description());
                            });
                        }
                        ui.add_space(4.0);
                        note(
                            ui,
                            if w.purpose.modded() {
                                "Fabric is recommended for modded servers because most mods support it."
                            } else {
                                "Paper is recommended for a normal server: it is fast and supports plugins."
                            },
                        );
                    }
                    Step::Software => {
                        ui.label(RichText::new("Software and version").size(16.0).strong());
                        note(ui, "Paper is recommended unless you need mods or a plain Vanilla server.");
                        ui.add_space(8.0);
                        ui.horizontal_top(|ui| {
                            ui.vertical(|ui| {
                                field_label(ui, "Software");
                                let choices = [
                                    ServerFlavor::Paper,
                                    ServerFlavor::Vanilla,
                                    ServerFlavor::Fabric,
                                    ServerFlavor::Forge,
                                    ServerFlavor::NeoForge,
                                    ServerFlavor::Quilt,
                                ];
                                theme::combo_box(
                                    ui,
                                    egui::ComboBox::from_id_salt("wizard_software")
                                        .selected_text(w.software.label())
                                        .width(170.0),
                                    |ui| {
                                        for software in choices {
                                            if ui
                                                .selectable_label(
                                                    w.software == software,
                                                    software.label(),
                                                )
                                                .clicked()
                                            {
                                                w.software = software;
                                                w.error = None;
                                            }
                                        }
                                    },
                                );
                            });
                            ui.add_space(20.0);
                            ui.vertical(|ui| {
                                field_label(ui, "Minecraft version");
                                if versions.is_empty() {
                                    ui.horizontal(|ui| {
                                        ui.spinner();
                                        note(ui, "Loading versions...");
                                    });
                                } else {
                                    theme::combo_box(
                                        ui,
                                        egui::ComboBox::from_id_salt("wizard_version")
                                            .selected_text(if w.version.is_empty() {
                                                "Choose a version".to_string()
                                            } else {
                                                w.version.clone()
                                            })
                                            .width(170.0),
                                        |ui| {
                                            for version in versions.iter().take(400) {
                                                if ui
                                                    .selectable_label(
                                                        w.version == *version,
                                                        version,
                                                    )
                                                    .clicked()
                                                {
                                                    w.version = version.clone();
                                                    w.error = None;
                                                }
                                            }
                                        },
                                    );
                                }
                            });
                        });
                        ui.add_space(8.0);
                        if let Some((label, text)) = recommendation(w.purpose) {
                            good(ui, label);
                            note(ui, text);
                        }
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(format!(
                                "Java {required} is needed for Minecraft {}. Crafthost can download it once.",
                                if w.version.is_empty() {
                                    "this version"
                                } else {
                                    &w.version
                                }
                            ))
                            .size(10.5),
                        );
                        if java_ready {
                            good(ui, &format!("Java {required} or newer is ready."));
                        } else if java_busy {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                note(
                                    ui,
                                    &format!(
                                        "Downloading Java {required}... This is about 200 MB and can take a few minutes."
                                    ),
                                );
                            });
                        } else if theme::ghost_button(ui, &format!("Download Java {required}")).clicked()
                        {
                            action = Some(Action::DownloadJava(required));
                        }
                        if let Some(error) = &java_error {
                            warning(ui, error);
                        }
                        if w.software.needs_loader() {
                            ui.add_space(6.0);
                            if loader_ready {
                                good(
                                    ui,
                                    &format!(
                                        "The latest {} build is ready to install.",
                                        w.software.label()
                                    ),
                                );
                            } else if loader_loading {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    note(ui, "Loading loader builds...");
                                });
                            } else if let Some(error) = &loader_error {
                                warning(ui, error);
                                if theme::ghost_button(ui, "Retry loader list").clicked() {
                                    action = Some(Action::ReloadLoader);
                                }
                            } else {
                                warning(
                                    ui,
                                    &crate::loader::missing_build_detail(
                                        w.software,
                                        &w.version,
                                    ),
                                );
                                if let Some(alternative) = w.software.alternative_loader() {
                                    if theme::ghost_button(
                                        ui,
                                        &format!("Use {}", alternative.label()),
                                    )
                                    .clicked()
                                    {
                                        action = Some(Action::UseLoader(alternative));
                                    }
                                }
                                if theme::ghost_button(ui, "Retry loader list").clicked() {
                                    action = Some(Action::ReloadLoader);
                                }
                            }
                        }
                    }
                    Step::Identity => {
                        ui.label(RichText::new("Name and folder").size(16.0).strong());
                        note(
                            ui,
                            "The name appears in the app. Crafthost creates the folder for you.",
                        );
                        ui.add_space(8.0);
                        field_label(ui, "Server name");
                        theme::field(ui, "", "My Minecraft server", &mut w.name);
                        if let Some(problem) = wizard::name_problem(&w.name) {
                            warning(ui, &problem);
                        }
                        ui.add_space(6.0);
                        field_label(ui, "Server folder");
                        if theme::field(ui, "", "Choose a new or empty folder", &mut w.folder).changed()
                        {
                            w.folder_auto = false;
                        }
                        if let Some(problem) =
                            wizard::folder_problem(std::path::Path::new(&w.folder), &servers)
                        {
                            warning(ui, &problem);
                        } else {
                            good(ui, "This folder is new or empty.");
                        }
                        ui.horizontal(|ui| {
                            if theme::ghost_button(ui, "Choose folder").clicked() {
                                action = Some(Action::PickServerFolder);
                            }
                            if !w.folder_auto
                                && theme::text_button(ui, "Use the recommended folder").clicked()
                            {
                                w.folder_auto = true;
                            }
                        });
                    }
                    Step::Port => {
                        ui.label(RichText::new("Server port").size(16.0).strong());
                        note(
                            ui,
                            "Players connect through this number. A free port is already chosen.",
                        );
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::DragValue::new(&mut w.port)
                                    .range(1024..=65535)
                                    .speed(1.0),
                            );
                            if theme::ghost_button(ui, "Find a free port").clicked() {
                                action = Some(Action::FindPort);
                            }
                        });
                        let other = server_ports
                            .iter()
                            .find(|(port, _)| *port == w.port)
                            .map(|(_, name)| name.as_str());
                        if let Some(problem) = wizard::port_problem(w.port, other) {
                            warning(ui, &problem);
                            note(
                                ui,
                                "Choose another port or press Find a free port. Two servers cannot share one port.",
                            );
                        } else {
                            good(ui, &format!("Port {} is free.", w.port));
                        }
                        note(
                            ui,
                            "If your router or firewall forwards a port, keep that number consistent.",
                        );
                    }
                    Step::Memory => {
                        ui.label(RichText::new("Memory").size(16.0).strong());
                        note(
                            ui,
                            "More memory helps a big modpack, but Windows and other apps still need some.",
                        );
                        ui.add_space(8.0);
                        let max = u32::try_from(total_mb)
                            .unwrap_or(wizard::MAX_RAM_MB)
                            .max(2048);
                        let response = ui.add(
                            egui::Slider::new(
                                &mut w.ram_mb,
                                wizard::MIN_RAM_MB..=max.min(wizard::MAX_RAM_MB),
                            )
                            .suffix(" MB"),
                        );
                        if response.changed() {
                            w.ram_auto = false;
                        }
                        let recommended = wizard::recommend_ram(
                            total_mb,
                            w.players,
                            w.purpose.modded(),
                        );
                        ui.horizontal(|ui| {
                            note(
                                ui,
                                &format!(
                                    "Recommended for {} players: {recommended} MB. This computer has {} MB.",
                                    w.players, total_mb
                                ),
                            );
                            if theme::text_button(ui, "Use recommended").clicked() {
                                w.ram_mb = recommended;
                                w.ram_auto = false;
                            }
                        });
                        if let Some(problem) = wizard::ram_problem(
                            w.ram_mb,
                            total_mb,
                            w.players,
                            w.purpose.modded(),
                        ) {
                            warning(ui, &problem);
                        } else {
                            good(ui, "This value is within the safe range.");
                        }
                    }
                    Step::World => {
                        ui.label(RichText::new("World").size(16.0).strong());
                        note(
                            ui,
                            "A new world is generated on first start. An imported world is copied, never moved.",
                        );
                        ui.add_space(8.0);
                        ui.radio_value(&mut w.world, WorldChoice::New, "Create a new world");
                        ui.radio_value(
                            &mut w.world,
                            WorldChoice::Import,
                            "Import an existing world folder or .zip",
                        );
                        if w.world == WorldChoice::Import {
                            ui.horizontal(|ui| {
                                if theme::ghost_button(ui, "Choose folder").clicked() {
                                    action = Some(Action::PickWorldFolder);
                                }
                                if theme::ghost_button(ui, "Choose .zip").clicked() {
                                    action = Some(Action::PickWorldZip);
                                }
                            });
                            if w.import_options.len() > 1 {
                                let selected = w
                                    .import_world
                                    .as_ref()
                                    .map(|world| world.folder_name.clone())
                                    .unwrap_or_default();
                                theme::combo_box(
                                    ui,
                                    egui::ComboBox::from_id_salt("wizard_world")
                                        .selected_text(selected)
                                        .width(300.0),
                                    |ui| {
                                        for (index, world) in w.import_options.iter().enumerate() {
                                            if ui
                                                .selectable_label(
                                                    w.import_index == index,
                                                    &world.folder_name,
                                                )
                                                .clicked()
                                            {
                                                w.import_index = index;
                                                w.import_world = Some(world.clone());
                                            }
                                        }
                                    },
                                );
                            }
                            if let Some(world) = &w.import_world {
                                good(
                                    ui,
                                    &format!(
                                        "Will copy {} from {}.",
                                        world.folder_name,
                                        world.source_text()
                                    ),
                                );
                            } else {
                                warning(ui, "Choose a world before continuing.");
                            }
                        }
                    }
                    Step::Access => {
                        ui.label(RichText::new("Access").size(16.0).strong());
                        note(ui, "These settings keep strangers out and protect player accounts.");
                        ui.add_space(8.0);
                        ui.checkbox(
                            &mut w.online_mode,
                            "Mojang accounts only (online mode)",
                        );
                        note(
                            ui,
                            "Online mode checks each player with Mojang. Keep it on for a public server.",
                        );
                        ui.add_space(4.0);
                        ui.checkbox(&mut w.whitelist, "Whitelist: only listed players can join");
                        note(
                            ui,
                            "You can add player names in the Players tab after the server starts.",
                        );
                        ui.add_space(8.0);
                        ui.checkbox(
                            &mut w.invite_friends,
                            if crate::tunnel::playit_supported() {
                                "Invite friends outside your network (playit.gg tunnel)"
                            } else {
                                "Invite friends outside your network (Pinggy quick tunnel, 60 minutes)"
                            },
                        );
                        note(
                            ui,
                            if crate::tunnel::playit_supported() {
                                "Optional. Only needed when players join from another network."
                            } else {
                                "Optional. Pinggy works on this device without an account; the address changes after about 60 minutes."
                            },
                        );
                        ui.add_space(8.0);
                        ui.checkbox(&mut w.accept_eula, "I accept the Minecraft EULA");
                        ui.hyperlink_to(
                            RichText::new("Read the Minecraft EULA")
                                .color(theme::accent())
                                .underline(),
                            "https://aka.ms/MinecraftEULA",
                        );
                    }
                    Step::Pro => {
                        ui.label(RichText::new("Pro Mode").size(16.0).strong());
                        note(
                            ui,
                            "Pro Mode leaves the jar and the launch command to you. Crafthost still creates the folder and settings.",
                        );
                        ui.add_space(8.0);
                        ui.checkbox(&mut w.pro_mode, "Use Pro Mode for this server");
                        if w.pro_mode {
                            warning(
                                ui,
                                "Crafthost will not replace the jar or update the loader while Pro Mode is on.",
                            );
                        } else {
                            good(
                                ui,
                                "Crafthost manages the jar and checks the launch for you.",
                            );
                        }
                    }
                    Step::Review => {
                        ui.label(RichText::new("Review").size(16.0).strong());
                        note(
                            ui,
                            "Check the choices. Use Edit to change one, or create the server now.",
                        );
                        ui.add_space(6.0);
                        for row in wizard::review_rows(w) {
                            egui::Frame::new()
                                .fill(theme::panel())
                                .stroke(egui::Stroke::new(1.0_f32, theme::line()))
                                .inner_margin(egui::Margin::symmetric(8, 5))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(row.label)
                                                .size(10.0)
                                                .color(theme::muted()),
                                        );
                                        ui.label(RichText::new(&row.value).size(11.0));
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if theme::text_button(ui, "Edit").clicked() {
                                                    action = Some(Action::Edit(row.step));
                                                }
                                            },
                                        );
                                    });
                                });
                        }
                        ui.add_space(8.0);
                        ui.label(RichText::new("Checks").size(12.0).strong());
                        note(
                            ui,
                            "Crafthost checked these points before creating the server.",
                        );
                        ui.add_space(4.0);
                        for finding in &findings {
                            let color = match finding.severity {
                                preflight::Severity::Ok => theme::accent(),
                                preflight::Severity::Warning => theme::accent(),
                                preflight::Severity::Problem => theme::red(),
                            };
                            egui::Frame::new()
                                .fill(theme::panel())
                                .stroke(egui::Stroke::new(1.0_f32, theme::line()))
                                .inner_margin(egui::Margin::symmetric(8, 5))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(finding.title)
                                                .size(10.0)
                                                .strong()
                                                .color(theme::muted()),
                                        );
                                        ui.label(
                                            RichText::new(&finding.detail)
                                                .size(10.5)
                                                .color(color),
                                        );
                                        if let Some(fix) = &finding.fix {
                                            if theme::ghost_button(ui, &fix.label()).clicked() {
                                                action = Some(match fix {
                                                    preflight::Fix::DownloadJava(major) => {
                                                        Action::DownloadJava(*major)
                                                    }
                                                    preflight::Fix::UseRecommendedRam(mb) => {
                                                        Action::UseRam(*mb)
                                                    }
                                                    preflight::Fix::FindFreePort => Action::FindPort,
                                                    preflight::Fix::ChooseFolder => {
                                                        Action::PickServerFolder
                                                    }
                                                    preflight::Fix::AcceptEula => Action::AcceptEula,
                                                    preflight::Fix::SetUpTunnel => {
                                                        Action::SetupPlayit
                                                    }
                                                    preflight::Fix::ReloadLoader => {
                                                        Action::ReloadLoader
                                                    }
                                                    preflight::Fix::UseLoader(flavor) => {
                                                        Action::UseLoader(*flavor)
                                                    }
                                                });
                                            }
                                        }
                                    });
                                });
                        }
                        ui.add_space(6.0);
                        let name_ok = wizard::name_problem(&w.name).is_none();
                        let folder_ok = folder_error.is_none();
                        let other = server_ports
                            .iter()
                            .find(|(port, _)| *port == w.port)
                            .map(|(_, name)| name.as_str());
                        let port_ok = if remote_node {
                            (1024..=65535).contains(&w.port)
                        } else {
                            wizard::port_problem(w.port, other).is_none()
                        };
                        let remote_software_ok = !remote_node
                            || crate::node::provision::supported_software(w.software);
                        let preflight_ok = !findings.iter().any(|finding| finding.is_problem());
                        let can_create = !w.version.is_empty()
                            && name_ok
                            && folder_ok
                            && port_ok
                            && loader_ready
                            && remote_software_ok
                            && preflight_ok;
                        let response = theme::primary_button_enabled(ui, "Create server", can_create);
                        if can_create {
                            dialog_auto_focus(ctx, "wizard-create", &response);
                        }
                        if response.clicked() {
                            action = Some(Action::Create);
                        }
                        if !loader_ready {
                            note(ui, "The loader build list is still loading.");
                        }
                        if !remote_software_ok {
                            warning(
                                ui,
                                "Choose Vanilla or Paper for a server created on a node.",
                            );
                        }
                        if !preflight_ok {
                            note(
                                ui,
                                "Use the fixes above to clear the red checks, then create the server.",
                            );
                        }
                    }
                }

                if w.step != Step::Start {
                    ui.add_space(10.0);
                    ui.separator();
                    ui.horizontal(|ui| {
                        if theme::ghost_button(ui, "Back").clicked() {
                            action = Some(Action::Back);
                        }
                        if w.step != Step::Review {
                            let response = theme::primary_button(ui, "Next");
                            dialog_auto_focus(
                                ctx,
                                match w.step {
                                    Step::Purpose => "wizard-next-purpose",
                                    Step::Software => "wizard-next-software",
                                    Step::Identity => "wizard-next-identity",
                                    Step::World => "wizard-next-world",
                                    Step::Memory => "wizard-next-memory",
                                    Step::Port => "wizard-next-port",
                                    Step::Access => "wizard-next-access",
                                    Step::Pro => "wizard-next-pro",
                                    _ => "wizard-next-other",
                                },
                                &response,
                            );
                            if response.clicked() {
                                action = Some(Action::Next);
                            }
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let response = theme::ghost_button(ui, "Cancel");
                            if w.step == Step::Review {
                                dialog_auto_focus(ctx, "wizard-cancel-review", &response);
                            }
                            if response.clicked() {
                                action = Some(Action::Close);
                            }
                        });
                    });
                }
                if let Some(error) = w.error.as_deref().map(crate::redact::text) {
                    let error = &error;
                    ui.add_space(4.0);
                    warning(ui, error);
                }
            });
        self.wizard.open = open;
        if !open {
            self.open_settings_after_create = false;
        }

        match action {
            None => {}
            Some(Action::Close) => {
                self.wizard.open = false;
                self.open_settings_after_create = false;
            }
            Some(Action::Manual) => {
                self.wizard.open = false;
                self.open_new_server();
            }
            Some(Action::Quick) => {
                let reserved: Vec<u16> = server_ports.iter().map(|(port, _)| *port).collect();
                self.wizard.apply_quick_defaults(total_mb, &reserved);
                self.wizard.sync_folder(&wizard::default_base());
                self.wizard.step = Step::Review;
                self.wizard.error = None;
            }
            Some(Action::Next) => {
                self.wizard.step = self.wizard.step.next();
                self.wizard.error = None;
            }
            Some(Action::Back) => {
                self.wizard.step = self.wizard.step.back();
                self.wizard.error = None;
            }
            Some(Action::Edit(step)) => self.wizard.step = step,
            Some(Action::Create) => self.finish_wizard(),
            Some(Action::DownloadJava(major)) => self.install_java_shared(major),
            Some(Action::UseRam(mb)) => {
                self.wizard.ram_mb = mb;
                self.wizard.ram_auto = false;
            }
            Some(Action::AcceptEula) => self.wizard.accept_eula = true,
            Some(Action::SetupPlayit) => self.playit.begin_setup(),
            Some(Action::ReloadLoader) => self.retry_loader_versions(),
            Some(Action::UseLoader(flavor)) => {
                self.wizard.software = flavor;
                self.wizard.error = None;
                self.new.server_type = flavor;
                self.reset_loader_choice();
                self.ensure_source_versions();
                self.ensure_loader_versions();
            }
            Some(Action::FindPort) => {
                let reserved: Vec<u16> = server_ports.iter().map(|(port, _)| *port).collect();
                self.wizard.port = wizard::suggest_port(
                    self.wizard.port.saturating_add(1),
                    &reserved,
                    minecraft::port_is_available,
                );
                self.wizard.port_auto = true;
            }
            Some(Action::PickServerFolder) => {
                if let Some(dir) = self.pick_folder_for(
                    crate::rfd::FileDialog::new().set_title("Choose a folder for the server"),
                    true,
                    crate::rfd::PickAction::WizardServerFolder,
                ) {
                    self.wizard.folder = dir.to_string_lossy().to_string();
                    self.wizard.folder_auto = false;
                }
            }
            Some(Action::PickWorldFolder) => {
                if let Some(dir) = self.pick_folder_for(
                    crate::rfd::FileDialog::new()
                        .set_title("Choose a Minecraft world or saves folder"),
                    false,
                    crate::rfd::PickAction::WizardWorldFolder,
                ) {
                    self.scan_wizard_world(dir);
                }
            }
            Some(Action::PickWorldZip) => {
                if let Some(file) = self.pick_file_for(
                    crate::rfd::FileDialog::new()
                        .set_title("Choose a Minecraft world .zip")
                        .add_filter("Minecraft world zip", &["zip"]),
                    crate::rfd::PickAction::WizardWorldZip,
                ) {
                    self.scan_wizard_world(file);
                }
            }
        }
    }

    pub(crate) fn scan_wizard_world(&mut self, path: std::path::PathBuf) {
        match crate::world_import::scan(&path) {
            Ok(worlds) if !worlds.is_empty() => self.wizard.set_import_options(worlds),
            Ok(_) => {
                self.wizard.error = Some(
                    "No Minecraft world was found in that folder or .zip. Choose a world folder \
                     with a level.dat file."
                        .to_string(),
                );
            }
            Err(error) => self.wizard.error = Some(error),
        }
    }

    fn finish_wizard(&mut self) {
        let total_mb = self
            .resources
            .last()
            .and_then(|sample| sample.system.ram_total_bytes)
            .map(|bytes| bytes / (1024 * 1024))
            .filter(|mb| *mb > 0)
            .unwrap_or(8192);
        let servers = self.cfg.servers.clone();
        let plan = self.wizard.plan();
        let remote = !plan.node_id.is_empty()
            && plan.node_id != node::LOCAL_NODE_ID
            && plan.node_id != self.node_identity.id;
        if let Some(problem) = wizard::name_problem(&plan.name) {
            self.wizard.step = Step::Identity;
            self.wizard.error = Some(problem);
            return;
        }
        if plan.version.is_empty() {
            self.wizard.step = Step::Software;
            self.wizard.error = Some("Choose a Minecraft version.".to_string());
            return;
        }
        let folder_problem = if remote {
            wizard::node_folder_problem(&plan.dir)
        } else {
            wizard::folder_problem(&plan.dir, &servers)
        };
        if let Some(problem) = folder_problem {
            self.wizard.step = Step::Identity;
            self.wizard.error = Some(problem);
            return;
        }
        if remote {
            if !crate::node::provision::supported_software(plan.software) {
                self.wizard.step = Step::Software;
                self.wizard.error = Some(format!(
                    "{} is not supported for node creation yet. Choose Vanilla or Paper.",
                    plan.software.label()
                ));
                return;
            }
            if plan.import_world.is_some() {
                self.wizard.step = Step::World;
                self.wizard.error = Some(
                    "World import is not available for node creation yet. Choose a new world."
                        .to_string(),
                );
                return;
            }
            if plan.pro_mode {
                self.wizard.step = Step::Pro;
                self.wizard.error =
                    Some("Pro Mode is not available for node creation yet.".to_string());
                return;
            }
            if plan.invite_friends {
                self.wizard.step = Step::Access;
                self.wizard.error = Some(
                    "Invite friends is not available for node creation yet. Turn it off."
                        .to_string(),
                );
                return;
            }
            if !plan.online_mode || plan.whitelist {
                self.wizard.step = Step::Access;
                self.wizard.error = Some(
                    "Offline mode and whitelist are not available for node creation yet. Keep \
                     online mode on and whitelist off."
                        .to_string(),
                );
                return;
            }
            if !(1024..=65535).contains(&plan.port) {
                self.wizard.step = Step::Port;
                self.wizard.error = Some("Use a port between 1024 and 65535.".to_string());
                return;
            }
            let node_total_mb = self
                .nodes_ui
                .stats
                .get(&plan.node_id)
                .and_then(|stats| stats.memory_total_bytes)
                .map(|bytes| bytes / (1024 * 1024))
                .unwrap_or(0);
            if let Some(problem) = wizard::ram_problem(
                plan.ram_mb,
                node_total_mb,
                plan.players,
                self.wizard.purpose.modded(),
            ) {
                let unsafe_value = plan.ram_mb < wizard::MIN_RAM_MB
                    || (node_total_mb > 0
                        && u64::from(plan.ram_mb) > node_total_mb.saturating_sub(1024));
                if unsafe_value {
                    self.wizard.step = Step::Memory;
                    self.wizard.error = Some(problem);
                    return;
                }
            }
            self.start_remote_provision(plan);
            if self.new.pending.is_some() {
                self.wizard.open = false;
            } else {
                self.wizard.open = true;
                self.wizard.step = Step::Review;
                self.wizard.error = self
                    .new
                    .error
                    .clone()
                    .or_else(|| self.action_error.clone())
                    .or_else(|| Some("The server could not be created on the node.".to_string()));
            }
            return;
        }
        let other = servers
            .iter()
            .find(|server| minecraft::Properties::load(&server.dir).port() == plan.port);
        if let Some(problem) = wizard::port_problem(plan.port, other.map(|s| s.name.as_str())) {
            self.wizard.step = Step::Port;
            self.wizard.error = Some(problem);
            return;
        }
        if let Some(problem) = wizard::ram_problem(
            plan.ram_mb,
            total_mb,
            plan.players,
            self.wizard.purpose.modded(),
        ) {
            let unsafe_value = plan.ram_mb < wizard::MIN_RAM_MB
                || (total_mb > 0 && u64::from(plan.ram_mb) > total_mb.saturating_sub(1024));
            if unsafe_value {
                self.wizard.step = Step::Memory;
                self.wizard.error = Some(problem);
                return;
            }
        }
        if plan.software.needs_loader() && self.loader_catalog.versions.is_empty() {
            self.wizard.step = Step::Software;
            self.wizard.error = Some(if self.loader_async.running() {
                "The loader build list is still loading. Try again in a moment.".to_string()
            } else {
                crate::loader::missing_build_detail(plan.software, &plan.version)
            });
            return;
        }
        let required = wizard::required_java(&plan.version);
        let java_majors: Vec<u32> = self
            .java_list
            .iter()
            .filter_map(minecraft::JavaInstall::major)
            .collect();
        let java_busy = self.java_setup.open && self.java_setup.major == required;
        if !preflight::java_ready(&java_majors, required) && !java_busy {
            self.wizard.step = Step::Review;
            self.wizard.error = Some(if let Some(error) = &self.java_setup.error {
                format!("Java {required} could not be downloaded: {error}")
            } else {
                format!("Java {required} is not ready yet. Use the Download Java {required} button, then try again.")
            });
            return;
        }
        if let Some(free) = preflight::disk_free_bytes(&plan.dir) {
            let needed = preflight::MIN_FREE_DISK_MB * 1024 * 1024;
            if free < needed {
                self.wizard.step = Step::Review;
                self.wizard.error = Some(format!(
                    "Only {} are free on this drive. A new server needs at least {}. Choose another folder.",
                    minecraft::human_bytes(free),
                    minecraft::human_bytes(needed)
                ));
                return;
            }
        }

        let mut form = NewServerForm {
            name: plan.name,
            dir: plan.dir.to_string_lossy().to_string(),
            server_type: plan.software,
            version: plan.version,
            players: plan.players,
            ram: plan.ram_mb,
            ram_auto: false,
            port: plan.port,
            port_auto: false,
            port_checked: None,
            accept_eula: plan.accept_eula,
            invite_friends: plan.invite_friends,
            start_after_create: false,
            import_world: plan.import_world,
            whitelist: false,
            apply_whitelist: plan.whitelist,
            online_mode: Some(plan.online_mode),
            apply_pro_mode: plan.pro_mode,
            open: false,
            ..NewServerForm::default()
        };
        if plan.software.needs_loader() {
            form.loader_version = self
                .loader_catalog
                .versions
                .first()
                .map(|version| version.id.clone())
                .unwrap_or_default();
        }
        self.new = form;
        self.open_settings_after_create = true;
        self.create_server();
        if self.new.pending.is_some() {
            self.wizard.open = false;
        } else {
            self.open_settings_after_create = false;
            self.wizard.open = true;
            self.wizard.step = Step::Review;
            self.wizard.error = self
                .new
                .error
                .clone()
                .or_else(|| self.action_error.clone())
                .or_else(|| {
                    Some(
                        "The server could not be started. Check the message and try again."
                            .to_string(),
                    )
                });
        }
    }
}

fn recommendation(purpose: Purpose) -> Option<(&'static str, &'static str)> {
    match purpose {
        Purpose::Modded => Some((
            "Fabric is recommended for modded servers.",
            "It supports most mods and needs no separate installer step.",
        )),
        Purpose::Test => Some((
            "Paper is recommended for a test server.",
            "It starts quickly and supports plugins for testing.",
        )),
        _ => Some((
            "Paper is recommended for a normal server.",
            "It is fast, supports plugins and receives security fixes.",
        )),
    }
}
