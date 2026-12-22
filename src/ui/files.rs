use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use chrono::{DateTime, Local};
use egui::{Align2, Color32, FontId, Rect, RichText, Sense, Stroke, Vec2};

use crate::app::{App, Tab};
use crate::backup::human_size;
use crate::catalog::CatalogMode;
use crate::files::{self, EntryKind, FileEditor, FilesState, InstallDestination};
use crate::minecraft::Properties;
use crate::node::{Node, NodeReply, NodeRequest};
use crate::runtime::Status;
use crate::theme;

const PROPS_CONFLICT: &str = "server.properties differs from the copy Settings is holding. Save or reload it in Settings, then use Reload file here.";
const PROPS_DELETE_CONFLICT: &str = "server.properties differs from the copy Settings is holding. Save or reload it in Settings before deleting this file.";
const INSTALL_RUNNING: &str = "Stop the server before installing plugins or mods.";
const INSTALL_BUSY: &str = "Wait for the background job to finish before installing files.";
const INSTALL_BUSY_WARNING: &str =
    "A background job is using this folder. Wait for it to finish before installing.";

enum FilesMutation {
    Saved(PathBuf),
    Deleted(PathBuf),
    Renamed { from: PathBuf, to: PathBuf },
}

struct InstallIntent {
    source: PathBuf,
    destination: InstallDestination,
    overwrite: bool,
}

const ROW_HEIGHT: f32 = 27.0;
const HEADER_HEIGHT: f32 = 22.0;
const ICON_COLUMN: f32 = 22.0;
const SIZE_COLUMN: f32 = 78.0;
const MODIFIED_COLUMN: f32 = 138.0;
const MODIFIED_COLUMN_COMPACT: f32 = 104.0;

/// Actions offered by the toolbar above the table. They all act on the current
/// folder or the selected file, never on a row's own button.
enum FilesToolbarAction {
    Open,
    Rename,
    Delete,
    Refresh,
    Install,
    NewFolder,
}

enum FileRowAction {
    Navigate(PathBuf),
    Select(PathBuf),
    Open(PathBuf),
    Rename(PathBuf),
    Delete(PathBuf),
}

#[derive(Clone, Copy)]
struct FileColumns {
    width: f32,
    gap: f32,
    name: f32,
    size: f32,
    modified: f32,
    compact_modified: bool,
}

impl FileColumns {
    fn size_right(self, left: f32) -> f32 {
        left + self.name + self.gap + self.size
    }

    fn modified_right(self, left: f32) -> f32 {
        left + self.width - 4.0
    }
}

impl App {
    pub fn files_tab(&mut self, ui: &mut egui::Ui, id: &str) {
        let Some(cfg) = self.cfg.find(id).cloned() else {
            return;
        };
        let root = cfg.dir.clone();
        // Include an unsaved Pro toggle in the warning state, not just the
        // persisted config: the user may open this editor from the Pro card
        // before saving.
        let pro_mode = self.pro_mode_in_effect(id);
        // Without a known Minecraft version the catalog cannot honestly filter
        // compatibility; the user can set it in Settings and browse then.
        let catalog_mode = if cfg.version.trim().is_empty() {
            None
        } else {
            CatalogMode::for_software(&cfg.software)
        };

        // Install, edit and delete warnings must see a JVM belonging to any
        // config for this exact folder, not only the selected config's cached
        // status.
        let status = self.live_status_of(id);
        let busy = self.job_in_flight(id);
        let node_offline = self.server_node_offline(id);
        let remote = self.server_is_remote(id);
        let can_control = self.can_control_server(id) && !node_offline;
        let node_result = self.node_for_server(id);
        let node: Arc<dyn Node> = match &node_result {
            Ok(node) => Arc::clone(node),
            Err(error) => Arc::new(UnavailableNode(error.clone())),
        };
        let mut state =
            std::mem::take(&mut self.server_ui.entry(id.to_string()).or_default().files);
        state.ensure_root(&root);
        let reload = !state.loaded || state.reload_requested || (!busy && state.was_busy);
        state.reload_requested = false;
        state.was_busy = busy;
        if reload {
            match node_result {
                Ok(_) => reload_with_node(&mut state, node.as_ref()),
                Err(error) => state.apply_listing(Err(error)),
            }
        }
        if node_offline && state.entries.is_empty() {
            if let Some(reason) = self.server_offline_reason(id) {
                state.error = Some(reason);
            }
        }
        if !can_control {
            state.new_folder_open = false;
            state.folder_name.clear();
            state.rename = None;
            state.pending_delete = None;
            state.install_replace = None;
        }
        if busy {
            // A job may be mid-swap. Do not leave a delete confirmation, an
            // install replacement, or the new-folder form armed; mutations
            // resume when the job finishes. The install source text is kept
            // so a refusal does not make the user retype the path.
            state.new_folder_open = false;
            state.folder_name.clear();
            state.rename = None;
            state.pending_delete = None;
            state.install_replace = None;
        }

        let tracking_props = state
            .editor
            .as_ref()
            .is_some_and(|editor| files::is_server_properties(&editor.relative))
            || state
                .pending_delete
                .as_deref()
                .is_some_and(files::is_server_properties);
        let props_dirty = !remote
            && !node_offline
            && tracking_props
            && self
                .server_ui
                .get(id)
                .filter(|ui| ui.props_loaded)
                .is_some_and(|ui| ui.props != Properties::load(&root));

        let mut notice: Option<(String, bool)> = None;
        let mut install_request = None;
        let mut browse_catalog = false;
        let mutation = render(
            ui,
            &mut state,
            node.as_ref(),
            catalog_mode,
            status,
            busy,
            props_dirty,
            pro_mode,
            can_control,
            node_offline,
            &mut install_request,
            &mut browse_catalog,
            &mut notice,
        );

        self.server_ui.entry(id.to_string()).or_default().files = state;
        if let Some(request) = install_request {
            self.handle_install_request(id, request);
        }
        if browse_catalog {
            self.tab = Tab::Mods;
        }
        if let Some(mutation) = mutation {
            let (before, after) = match &mutation {
                FilesMutation::Saved(path) | FilesMutation::Deleted(path) => {
                    (path.clone(), path.clone())
                }
                FilesMutation::Renamed { from, to } => (from.clone(), to.clone()),
            };
            let target = cfg.name.clone();
            match &mutation {
                FilesMutation::Saved(path) => self.log_audit(
                    crate::audit::action::FILE_EDIT,
                    target,
                    format!("Saved {}", files::display_relative(path)),
                ),
                FilesMutation::Deleted(path) => self.log_audit(
                    crate::audit::action::FILE_DELETE,
                    target,
                    format!("Deleted {}", files::display_relative(path)),
                ),
                FilesMutation::Renamed { from, to } => self.log_audit(
                    crate::audit::action::FILE_RENAME,
                    target,
                    format!(
                        "Renamed {} to {}",
                        files::display_relative(from),
                        files::display_relative(to)
                    ),
                ),
            }
            if files::is_server_properties(&before) || files::is_server_properties(&after) {
                // Settings, the stopped header and Test join cache the parsed
                // properties and port. A raw save or delete must refresh them.
                // An explicit file edit is a newer owner of the file than a
                // pending settings repair.
                self.discard_pending_properties(id);
                self.load_server(id);
            }
        }
        if let Some((text, error)) = notice {
            self.toast(text, error);
        }
    }

    fn handle_install_request(&mut self, id: &str, request: InstallIntent) {
        // These are the same guards used by the rest of the file and server
        // actions: no parallel install-specific busy state.
        if let Some(reason) = self.server_offline_reason(id) {
            self.toast(reason, true);
            return;
        }
        if self.server_is_remote(id) {
            self.toast(
                "Copying a local file into a remote server folder is not available yet. Upload it with the remote files client.",
                true,
            );
            return;
        }
        if self.live_status_of(id).is_active() {
            self.toast(INSTALL_RUNNING, true);
            return;
        }
        if self.job_in_flight(id) {
            self.toast(INSTALL_BUSY, true);
            return;
        }
        let source = PathBuf::from(request.source.to_string_lossy().trim().trim_matches('"'));
        if source.as_os_str().is_empty() {
            self.toast("Enter the path to a .jar (or .zip for mods).", true);
            return;
        }
        let Some(cfg) = self.cfg.find(id).cloned() else {
            return;
        };
        match files::plan_install(&cfg.dir, &source, request.destination, request.overwrite) {
            Ok(plan) => {
                self.start_file_install(id, plan);
                if let Some(state) = self.server_ui.get_mut(id) {
                    state.files.close_install();
                }
            }
            Err(files::InstallError::Exists(relative)) if !request.overwrite => {
                if let Some(state) = self.server_ui.get_mut(id) {
                    state.files.install_replace = Some(relative);
                }
            }
            Err(error) => self.toast(error.to_string(), true),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn reload_with_node(state: &mut FilesState, node: &dyn Node) {
    let listing = node.list_files(&state.root, &state.relative);
    state.apply_listing(listing);
}

fn navigate_with_node(state: &mut FilesState, node: &dyn Node, relative: PathBuf) {
    state.begin_navigate(relative);
    reload_with_node(state, node);
}

#[allow(clippy::too_many_arguments)]
fn render(
    ui: &mut egui::Ui,
    state: &mut FilesState,
    node: &dyn Node,
    catalog_mode: Option<CatalogMode>,
    status: Status,
    busy: bool,
    props_dirty: bool,
    pro_mode: bool,
    can_control: bool,
    node_offline: bool,
    install_request: &mut Option<InstallIntent>,
    browse_catalog: &mut bool,
    notice: &mut Option<(String, bool)>,
) -> Option<FilesMutation> {
    header(ui, state, status, busy, can_control, node_offline);
    if state.editor.is_some() {
        return editor_panel(
            ui,
            state,
            node,
            status,
            busy,
            props_dirty,
            pro_mode,
            can_control,
            notice,
        );
    }
    breadcrumbs(ui, state, node);
    if let Some(mode) = catalog_mode {
        // Catalog browsing lives in the Mods & Plugins tab now, where required
        // dependencies are reviewed before a file is written.
        if theme::ghost_button(ui, mode.browse_label()).clicked() {
            *browse_catalog = true;
        }
    }
    install_panel(ui, state, status, busy, install_request);
    new_folder_panel(ui, state, node, notice);
    let renamed = rename_panel(ui, state, node, status, notice);
    let deleted = delete_panel(ui, state, node, status, props_dirty, notice);
    listing(ui, state, node, busy, can_control, notice);
    renamed.or(deleted)
}

fn header(
    ui: &mut egui::Ui,
    state: &FilesState,
    status: Status,
    busy: bool,
    can_control: bool,
    node_offline: bool,
) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Server files").size(14.0).strong());
        theme::chip(
            ui,
            &format!("{} items", state.entries.len()),
            theme::muted(),
        );
        if status.is_active() {
            theme::chip(ui, "server running", theme::accent());
        }
        if busy {
            theme::chip(ui, "folder busy", theme::accent());
        }
        if node_offline {
            theme::chip(ui, "Node offline", theme::red());
        } else if !can_control {
            theme::chip(ui, "View only", theme::blue());
        }
    });
    ui.add_space(4.0);
}

fn install_panel(
    ui: &mut egui::Ui,
    state: &mut FilesState,
    status: Status,
    busy: bool,
    request: &mut Option<InstallIntent>,
) {
    if !state.install_open {
        return;
    }
    let mut install = false;
    let mut replace = false;
    let mut cancel = false;
    theme::inset().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new("Install plugin or mod").size(13.0).strong());
            if status.is_active() {
                theme::chip(ui, "server running", theme::accent());
            }
            if busy {
                theme::chip(ui, "folder busy", theme::accent());
            }
        });
        ui.horizontal(|ui| {
            let label = ui.label(
                RichText::new("Source path")
                    .size(12.0)
                    .color(theme::muted()),
            );
            let changed = ui
                .add(
                    egui::TextEdit::singleline(&mut state.install_source)
                        .hint_text("C:\\Downloads\\Plugin.jar")
                        .desired_width(360.0),
                )
                .labelled_by(label.id)
                .changed();
            if changed {
                state.install_replace = None;
            }
        });
        let previous_destination = state.install_destination;
        theme::combo_box(
            ui,
            egui::ComboBox::from_label("Install into")
                .selected_text(state.install_destination.label()),
            |ui| {
                ui.selectable_value(
                    &mut state.install_destination,
                    InstallDestination::Plugins,
                    "Plugins (plugins/)",
                );
                ui.selectable_value(
                    &mut state.install_destination,
                    InstallDestination::Mods,
                    "Mods (mods/)",
                );
            },
        );
        if previous_destination != state.install_destination {
            state.install_replace = None;
        }
        ui.label(
            RichText::new(format!(
                "Accepts .jar for plugins; .jar or .zip for mods. The copy is limited to \
                 {} MiB and runs in the background.",
                files::MAX_INSTALL_BYTES / (1024 * 1024)
            ))
            .size(10.5)
            .color(theme::muted()),
        );
        if status.is_active() {
            ui.label(
                RichText::new(INSTALL_RUNNING)
                    .size(10.5)
                    .color(theme::accent()),
            );
        }
        if busy {
            ui.label(
                RichText::new(INSTALL_BUSY_WARNING)
                    .size(10.5)
                    .color(theme::accent()),
            );
        }
        if let Some(relative) = state.install_replace.clone() {
            ui.label(
                RichText::new(format!(
                    "{} already exists. Replace it?",
                    files::display_relative(&relative)
                ))
                .size(11.0)
                .color(theme::accent()),
            );
            let name = relative
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            ui.horizontal(|ui| {
                if theme::danger_button(ui, &format!("Replace {name}")).clicked() {
                    replace = true;
                }
                if theme::ghost_button(ui, "Cancel install").clicked() {
                    cancel = true;
                }
            });
        } else {
            ui.horizontal(|ui| {
                if theme::primary_button(ui, "Install file").clicked() {
                    install = true;
                }
                if theme::ghost_button(ui, "Cancel install").clicked() {
                    cancel = true;
                }
            });
        }
    });
    if install || replace {
        *request = Some(InstallIntent {
            source: PathBuf::from(&state.install_source),
            destination: state.install_destination,
            overwrite: replace,
        });
    } else if cancel {
        state.close_install();
    }
}

fn breadcrumbs(ui: &mut egui::Ui, state: &mut FilesState, node: &dyn Node) {
    let crumbs = files::breadcrumbs(&state.relative);
    ui.horizontal_wrapped(|ui| {
        if !state.relative.as_os_str().is_empty() && theme::ghost_button(ui, "Up").clicked() {
            let parent = state
                .relative
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default();
            navigate_with_node(state, node, parent);
        }
        if ui
            .selectable_label(state.relative.as_os_str().is_empty(), "Root")
            .clicked()
        {
            navigate_with_node(state, node, PathBuf::new());
        }
        for (label, path) in crumbs {
            ui.label(RichText::new("/").size(12.0).color(theme::muted()));
            let selected = state.relative == path;
            if ui.selectable_label(selected, label).clicked() {
                navigate_with_node(state, node, path);
            }
        }
    });
    ui.add_space(2.0);
}

fn new_folder_panel(
    ui: &mut egui::Ui,
    state: &mut FilesState,
    node: &dyn Node,
    notice: &mut Option<(String, bool)>,
) {
    if !state.new_folder_open {
        return;
    }
    let mut create = false;
    let mut cancel = false;
    theme::inset().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let label = ui.label(
                RichText::new("Folder name")
                    .size(12.0)
                    .color(theme::muted()),
            );
            ui.add(
                egui::TextEdit::singleline(&mut state.folder_name)
                    .hint_text("new-folder")
                    .desired_width(220.0),
            )
            .labelled_by(label.id);
            if theme::primary_button(ui, "Create folder").clicked() {
                create = true;
            }
            if theme::ghost_button(ui, "Cancel folder").clicked() {
                cancel = true;
            }
        });
        ui.label(
            RichText::new(format!(
                "Creates one folder directly inside {}.",
                files::display_relative(&state.relative)
            ))
            .size(10.5)
            .color(theme::muted()),
        );
    });
    if create {
        let name = state.folder_name.trim().to_string();
        match node.create_folder(&state.root, &state.relative, &name) {
            Ok(created) => {
                *notice = Some((
                    format!("Created folder {}.", files::display_relative(&created)),
                    false,
                ));
                state.new_folder_open = false;
                state.folder_name.clear();
                reload_with_node(state, node);
            }
            Err(error) => *notice = Some((error, true)),
        }
    } else if cancel {
        state.new_folder_open = false;
        state.folder_name.clear();
    }
}

fn rename_panel(
    ui: &mut egui::Ui,
    state: &mut FilesState,
    node: &dyn Node,
    status: Status,
    notice: &mut Option<(String, bool)>,
) -> Option<FilesMutation> {
    let mut draft = state.rename.take()?;
    let mut commit = false;
    let mut cancel = false;
    theme::inset().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new("Renaming").size(13.0).strong());
            theme::chip(ui, &files::display_relative(&draft.relative), theme::muted());
        });
        ui.horizontal(|ui| {
            let label = ui.label(RichText::new("New name").size(12.0).color(theme::muted()));
            let mut output = egui::TextEdit::singleline(&mut draft.name)
                .hint_text("new name")
                .desired_width(260.0)
                .show(ui);
            let response = output.response.labelled_by(label.id);
            if draft.focus {
                // Start with the whole name selected, so typing replaces it
                // instead of appending to the old name.
                response.request_focus();
                output.state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(draft.name.chars().count()),
                )));
                output.state.store(ui.ctx(), response.id);
                draft.focus = false;
            }
            // Enter and Escape are read only while this field owns the
            // keyboard, so a key meant for another widget cannot rename here.
            let submitted = (response.has_focus() || response.lost_focus())
                && ui.input(|input| input.key_pressed(egui::Key::Enter));
            let escaped = (response.has_focus() || response.lost_focus())
                && ui.input(|input| input.key_pressed(egui::Key::Escape));
            if submitted {
                commit = true;
            }
            if escaped || theme::ghost_button(ui, "Cancel rename").clicked() {
                cancel = true;
            }
        });
        ui.label(
            RichText::new(
                "Only this name changes. The entry stays in this folder. Press Enter to rename it, or Escape to cancel.",
            )
            .size(10.5)
            .color(theme::muted()),
        );
        if status.is_active() {
            ui.label(
                RichText::new(
                    "The server is running. Renaming a file it is using can break the \
                     running server.",
                )
                .size(10.5)
                .color(theme::accent()),
            );
        }
    });
    if commit {
        let current = draft
            .relative
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if draft.name.trim() == current {
            *notice = Some(("The name did not change.".to_string(), false));
            return None;
        }
        match node.rename_entry(&state.root, &draft.relative, &draft.name) {
            Ok(to) => {
                let from = draft.relative.clone();
                let label = files::display_relative(&to);
                let previous = files::display_relative(&from);
                state.apply_rename(&from, to.clone());
                *notice = Some((format!("Renamed {previous} to {label}."), false));
                Some(FilesMutation::Renamed { from, to })
            }
            Err(error) => {
                // Keep the field open with the refused text, so the user can
                // correct it instead of starting over, and give it the keyboard
                // back after Enter took focus away.
                *notice = Some((error, true));
                draft.focus = true;
                state.rename = Some(draft);
                None
            }
        }
    } else {
        if !cancel {
            state.rename = Some(draft);
        }
        None
    }
}

fn delete_panel(
    ui: &mut egui::Ui,
    state: &mut FilesState,
    node: &dyn Node,
    status: Status,
    props_dirty: bool,
    notice: &mut Option<(String, bool)>,
) -> Option<FilesMutation> {
    let relative = state.pending_delete.clone()?;
    let blocked = props_dirty && files::is_server_properties(&relative);
    let mut confirm = false;
    let mut cancel = false;
    theme::inset().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new(format!(
                "Delete {}? This cannot be undone.",
                files::display_relative(&relative)
            ))
            .size(12.0)
            .color(theme::red()),
        );
        ui.label(
            RichText::new("Only files can be deleted here; folders are left alone.")
                .size(10.5)
                .color(theme::muted()),
        );
        if status.is_active() {
            ui.label(
                RichText::new(
                    "The server is running. Deleting a file it is using can break the \
                     running server.",
                )
                .size(10.5)
                .color(theme::accent()),
            );
        }
        if blocked {
            ui.label(
                RichText::new(PROPS_DELETE_CONFLICT)
                    .size(10.5)
                    .color(theme::accent()),
            );
        }
        ui.horizontal(|ui| {
            if !blocked && theme::danger_button(ui, "Delete").clicked() {
                confirm = true;
            }
            if theme::ghost_button(ui, "Cancel delete").clicked() {
                cancel = true;
            }
        });
    });
    let mut mutation = None;
    if confirm {
        match node.delete_file(&state.root, &relative) {
            Ok(()) => {
                *notice = Some((
                    format!("Deleted {}.", files::display_relative(&relative)),
                    false,
                ));
                state.pending_delete = None;
                reload_with_node(state, node);
                mutation = Some(FilesMutation::Deleted(relative));
            }
            Err(error) => *notice = Some((error, true)),
        }
    } else if cancel {
        state.pending_delete = None;
    }
    mutation
}

fn listing(
    ui: &mut egui::Ui,
    state: &mut FilesState,
    node: &dyn Node,
    busy: bool,
    can_control: bool,
    notice: &mut Option<(String, bool)>,
) {
    if let Some(error) = &state.error {
        theme::inset().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(error).size(12.0).color(theme::red()));
            ui.label(
                RichText::new("Use Root or Up to leave this folder, or Refresh to try again.")
                    .size(10.5)
                    .color(theme::muted()),
            );
        });
        ui.add_space(4.0);
    }

    let toolbar = files_toolbar(ui, state, busy, can_control);
    ui.add_space(4.0);
    let row = if state.error.is_none() {
        file_table(ui, state, busy, can_control)
    } else {
        None
    };

    if let Some(action) = toolbar {
        if can_control
            || matches!(
                action,
                FilesToolbarAction::Open | FilesToolbarAction::Refresh
            )
        {
            apply_toolbar_action(state, node, notice, action);
        }
    } else if let Some(action) = row {
        apply_row_action(state, node, notice, action, can_control);
    }
}

/// The one place actions live. A toolbar button that needs a file is disabled
/// until a row is selected, with a hover explaining why.
fn files_toolbar(
    ui: &mut egui::Ui,
    state: &FilesState,
    busy: bool,
    can_control: bool,
) -> Option<FilesToolbarAction> {
    let has_selection = selected_file(state).is_some();
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        let open = ui
            .add_enabled_ui(has_selection, |ui| theme::ghost_button(ui, "Open"))
            .inner;
        if open.clicked() {
            action = Some(FilesToolbarAction::Open);
        }
        open.on_disabled_hover_text("Select a file first.");

        let rename = ui
            .add_enabled_ui(
                can_control && has_selection && !busy && state.rename.is_none(),
                |ui| theme::ghost_button(ui, "Rename..."),
            )
            .inner;
        if rename.clicked() {
            action = Some(FilesToolbarAction::Rename);
        }
        rename.on_disabled_hover_text(if !can_control {
            "View only: ask the server owner for control to rename files."
        } else if busy {
            "Wait for the background job to finish."
        } else if state.rename.is_some() {
            "Finish the current rename first."
        } else {
            "Select a file first."
        });

        let delete = ui
            .add_enabled_ui(can_control && has_selection && !busy, |ui| {
                theme::danger_button(ui, "Delete...")
            })
            .inner;
        if delete.clicked() {
            action = Some(FilesToolbarAction::Delete);
        }
        delete.on_disabled_hover_text(if !can_control {
            "View only: ask the server owner for control to delete files."
        } else if busy {
            "Wait for the background job to finish."
        } else {
            "Select a file first."
        });

        if theme::ghost_button(ui, "Refresh").clicked() {
            action = Some(FilesToolbarAction::Refresh);
        }

        // Opening the form while a folder job runs is allowed, exactly like
        // before: the panel shows the warning and the submit is refused with a
        // specific reason.
        let install = ui
            .add_enabled_ui(can_control && !state.install_open, |ui| {
                theme::ghost_button(ui, "Install file...")
            })
            .inner;
        if install.clicked() {
            action = Some(FilesToolbarAction::Install);
        }
        install.on_disabled_hover_text(if !can_control {
            "View only: ask the server owner for control to install files."
        } else {
            "Close the install form first."
        });

        let new_folder = ui
            .add_enabled_ui(can_control && !busy && !state.install_open, |ui| {
                theme::ghost_button(ui, "New folder")
            })
            .inner;
        if new_folder.clicked() {
            action = Some(FilesToolbarAction::NewFolder);
        }
        new_folder.on_disabled_hover_text(if !can_control {
            "View only: ask the server owner for control to add folders."
        } else if busy {
            "Wait for the background job to finish."
        } else {
            "Close the install form first."
        });
    });
    action
}

fn selected_file(state: &FilesState) -> Option<&files::FileEntry> {
    let selected = state.selected.as_ref()?;
    state
        .entries
        .iter()
        .find(|entry| entry.kind == EntryKind::File && &entry.relative == selected)
}

fn apply_toolbar_action(
    state: &mut FilesState,
    node: &dyn Node,
    notice: &mut Option<(String, bool)>,
    action: FilesToolbarAction,
) {
    match action {
        FilesToolbarAction::Open => {
            if let Some(relative) = selected_file(state).map(|entry| entry.relative.clone()) {
                open_editor(state, node, relative, notice);
            }
        }
        FilesToolbarAction::Rename => {
            if let Some(relative) = selected_file(state).map(|entry| entry.relative.clone()) {
                state.begin_rename(relative);
            }
        }
        FilesToolbarAction::Delete => {
            if let Some(relative) = selected_file(state).map(|entry| entry.relative.clone()) {
                request_delete(state, relative);
            }
        }
        FilesToolbarAction::Refresh => reload_with_node(state, node),
        FilesToolbarAction::Install => {
            state.install_open = true;
            state.install_replace = None;
            state.new_folder_open = false;
            state.folder_name.clear();
            state.rename = None;
            state.pending_delete = None;
        }
        FilesToolbarAction::NewFolder => {
            state.new_folder_open = !state.new_folder_open;
            state.folder_name.clear();
            state.rename = None;
            if state.new_folder_open {
                state.close_install();
                state.pending_delete = None;
            }
        }
    }
}

fn apply_row_action(
    state: &mut FilesState,
    node: &dyn Node,
    notice: &mut Option<(String, bool)>,
    action: FileRowAction,
    can_control: bool,
) {
    match action {
        FileRowAction::Navigate(path) => navigate_with_node(state, node, path),
        FileRowAction::Select(path) => state.selected = Some(path),
        FileRowAction::Open(path) => open_editor(state, node, path, notice),
        FileRowAction::Rename(path) if can_control => state.begin_rename(path),
        FileRowAction::Delete(path) if can_control => request_delete(state, path),
        FileRowAction::Rename(_) | FileRowAction::Delete(_) => {}
    }
}

fn request_delete(state: &mut FilesState, relative: PathBuf) {
    state.pending_delete = Some(relative);
    state.new_folder_open = false;
    state.folder_name.clear();
    state.rename = None;
    state.close_install();
}

fn file_table(
    ui: &mut egui::Ui,
    state: &FilesState,
    busy: bool,
    can_control: bool,
) -> Option<FileRowAction> {
    let guard_id = folder_click_guard_id(&state.root);
    let mut action = None;
    theme::inset().show(ui, |ui| {
        ui.set_width(ui.available_width());
        // One width and one column layout for the heading and every row. The
        // scrollbar is reserved even before it appears, so rows cannot become
        // narrower than their headings once the list starts scrolling.
        let scroll = ui.spacing().scroll;
        let reserved = scroll.bar_width + scroll.bar_inner_margin + scroll.bar_outer_margin;
        let table_width = (ui.available_width() - reserved).max(320.0);
        let columns = file_columns(table_width, ui.spacing().item_spacing.x);
        table_header(ui, columns);
        ui.add_space(3.0);
        let separator = ui.cursor().top();
        let range = ui.available_rect_before_wrap().x_range();
        ui.painter()
            .hline(range, separator, Stroke::new(1.0_f32, theme::line()));
        ui.add_space(4.0);
        let max_height = (ui.available_height() - 6.0).max(120.0);
        theme::scroll_area(
            ui,
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .max_height(max_height),
            |ui| {
                ui.set_width(columns.width);
                if state.entries.is_empty() {
                    empty_folder(ui);
                    return;
                }
                // Rows draw their own separator; remove the layout gap so the
                // table reads as one block instead of a stack of cards.
                ui.scope(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for entry in &state.entries {
                        let selected = state.selected.as_deref() == Some(entry.relative.as_path());
                        if let Some(next) = file_row(
                            ui,
                            entry,
                            columns,
                            selected,
                            busy,
                            can_control,
                            guard_id,
                            &state.relative,
                        ) {
                            action = Some(next);
                        }
                    }
                });
            },
        );
    });
    action
}

fn file_columns(width: f32, gap: f32) -> FileColumns {
    let compact_modified = width < 620.0;
    let modified = if compact_modified {
        MODIFIED_COLUMN_COMPACT
    } else {
        MODIFIED_COLUMN
    };
    FileColumns {
        width,
        gap,
        name: (width - SIZE_COLUMN - modified - gap * 2.0).max(96.0),
        size: SIZE_COLUMN,
        modified,
        compact_modified,
    }
}

/// Painted at the same x positions as the row cells, so the headings stay
/// above their columns instead of collapsing into a left-packed text row. The
/// hover-only cells keep the headings in the accessibility tree for tests and
/// screen readers.
fn table_header(ui: &mut egui::Ui, columns: FileColumns) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(columns.width, HEADER_HEIGHT), Sense::hover());
    let size_right = columns.size_right(rect.left());
    let font = FontId::proportional(10.5);
    let painter = ui.painter();
    painter.text(
        egui::pos2(rect.left() + ICON_COLUMN, rect.center().y),
        Align2::LEFT_CENTER,
        "Name",
        font.clone(),
        theme::muted(),
    );
    painter.text(
        egui::pos2(size_right, rect.center().y),
        Align2::RIGHT_CENTER,
        "Size",
        font.clone(),
        theme::muted(),
    );
    painter.text(
        egui::pos2(columns.modified_right(rect.left()), rect.center().y),
        Align2::RIGHT_CENTER,
        "Last modified",
        font,
        theme::muted(),
    );

    let cells = [
        (
            Rect::from_min_max(
                rect.min,
                egui::pos2(rect.left() + columns.name, rect.bottom()),
            ),
            "Name",
        ),
        (
            Rect::from_min_max(
                egui::pos2(size_right - columns.size, rect.top()),
                egui::pos2(size_right, rect.bottom()),
            ),
            "Size",
        ),
        (
            Rect::from_min_max(
                egui::pos2(
                    columns.modified_right(rect.left()) - columns.modified,
                    rect.top(),
                ),
                rect.max,
            ),
            "Last modified",
        ),
    ];
    for (cell, text) in cells {
        let id = ui.make_persistent_id(("files-header", text));
        let response = ui.interact(cell, id, Sense::hover());
        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, text));
    }
}

/// How long after a folder-opening click another click at the same spot is
/// treated as part of that gesture. Covers common OS double-click settings and
/// the extra frames a slow click can take.
const FOLDER_CLICK_GUARD_SECS: f64 = 0.6;
const FOLDER_CLICK_GUARD_SLOP: f32 = 8.0;

#[derive(Clone)]
struct FolderClickGuard {
    at: egui::Pos2,
    time: f64,
    folder: PathBuf,
}

fn folder_click_guard_id(root: &Path) -> egui::Id {
    egui::Id::new(("crafthost-files-folder-click-guard", root))
}

fn read_folder_click_guard(ui: &egui::Ui, id: egui::Id) -> Option<FolderClickGuard> {
    ui.data(|data| data.get_temp::<Option<FolderClickGuard>>(id))
        .flatten()
}

/// A folder opens on the first click. Without a guard, the remaining clicks of
/// a double- or triple-click land on the *new* folder's first row and select,
/// open, or navigate it. This consumes every matching click until the gesture
/// window closes; it stays armed after blocking so a triple-click cannot leak
/// through.
fn folder_click_is_blocked(
    ui: &egui::Ui,
    response: &egui::Response,
    id: egui::Id,
    current: &Path,
) -> bool {
    if !(response.clicked() || response.double_clicked()) {
        return false;
    }
    let Some(guard) = read_folder_click_guard(ui, id) else {
        return false;
    };
    let fresh = ui.input(|input| input.time) - guard.time <= FOLDER_CLICK_GUARD_SECS;
    let near = response
        .interact_pointer_pos()
        .is_some_and(|pos| pos.distance(guard.at) <= FOLDER_CLICK_GUARD_SLOP);
    // Only the folder the click opened may inherit the guard. Navigating away
    // with Root, Up, or a toolbar action ends the gesture.
    let same_folder = guard.folder == current;
    if fresh && near && same_folder {
        return true;
    }
    if !fresh || !near || !same_folder {
        clear_folder_click_guard(ui, id);
    }
    false
}

fn arm_folder_click_guard(
    ui: &egui::Ui,
    response: &egui::Response,
    id: egui::Id,
    destination: &Path,
) {
    let Some(at) = response.interact_pointer_pos() else {
        return;
    };
    let time = ui.input(|input| input.time);
    ui.data_mut(|data| {
        data.insert_temp(
            id,
            Some(FolderClickGuard {
                at,
                time,
                folder: destination.to_path_buf(),
            }),
        );
    });
}

fn clear_folder_click_guard(ui: &egui::Ui, id: egui::Id) {
    ui.data_mut(|data| data.insert_temp(id, None::<FolderClickGuard>));
}

/// One row is one target: the whole width is clickable, hovered and selected
/// as a unit, and exposed to assistive technology as a button named after the
/// entry. The cells are painted so the name can be elided before it reaches the
/// size column.
#[allow(clippy::too_many_arguments)]
fn file_row(
    ui: &mut egui::Ui,
    entry: &files::FileEntry,
    columns: FileColumns,
    selected: bool,
    busy: bool,
    can_control: bool,
    guard_id: egui::Id,
    current_folder: &Path,
) -> Option<FileRowAction> {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(columns.width, ROW_HEIGHT), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &entry.name)
    });
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hovered = response.hovered();

    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, 0.0, theme::card_selected());
        painter.rect_filled(
            Rect::from_min_size(rect.min, Vec2::new(3.0, rect.height())),
            0.0,
            theme::accent(),
        );
    } else if hovered {
        painter.rect_filled(rect, 0.0, theme::card_hover());
    }
    painter.hline(
        rect.x_range(),
        rect.bottom(),
        Stroke::new(1.0_f32, theme::line().gamma_multiply(0.45)),
    );

    let icon = Rect::from_center_size(
        egui::pos2(rect.left() + 12.0, rect.center().y),
        Vec2::splat(14.0),
    );
    match entry.kind {
        EntryKind::Directory => paint_folder_icon(painter, icon, theme::blue()),
        EntryKind::File => paint_file_icon(painter, icon, theme::muted()),
    }

    let name_font = FontId::monospace(12.0);
    let name_color = if selected {
        theme::text_strong()
    } else if entry.kind == EntryKind::Directory {
        theme::blue()
    } else {
        theme::text()
    };
    let name = elide_text(
        ui,
        &entry.name,
        &name_font,
        (columns.name - ICON_COLUMN).max(24.0),
    );
    painter.text(
        egui::pos2(rect.left() + ICON_COLUMN, rect.center().y),
        Align2::LEFT_CENTER,
        name,
        name_font,
        name_color,
    );

    let size_right = columns.size_right(rect.left());
    let size = if entry.kind == EntryKind::Directory {
        "-".to_string()
    } else {
        human_size(entry.size)
    };
    painter.text(
        egui::pos2(size_right, rect.center().y),
        Align2::RIGHT_CENTER,
        size,
        FontId::proportional(11.0),
        theme::muted(),
    );
    painter.text(
        egui::pos2(columns.modified_right(rect.left()), rect.center().y),
        Align2::RIGHT_CENTER,
        modified_label(entry.modified, columns.compact_modified),
        FontId::proportional(11.0),
        theme::muted(),
    );

    let blocked = folder_click_is_blocked(ui, &response, guard_id, current_folder);
    let mut action = None;
    if response.clicked() && !blocked {
        action = Some(match entry.kind {
            EntryKind::Directory => {
                arm_folder_click_guard(ui, &response, guard_id, &entry.relative);
                FileRowAction::Navigate(entry.relative.clone())
            }
            EntryKind::File => FileRowAction::Select(entry.relative.clone()),
        });
    }
    if response.double_clicked() && !blocked && entry.kind == EntryKind::File {
        action = Some(FileRowAction::Open(entry.relative.clone()));
    }
    if response.secondary_clicked() && entry.kind == EntryKind::File {
        action = Some(FileRowAction::Select(entry.relative.clone()));
    }

    let response = response.on_hover_text(&entry.name);
    response.context_menu(|ui| {
        ui.set_min_width(150.0);
        match entry.kind {
            EntryKind::Directory => {
                if ui.button("Open folder").clicked() {
                    action = Some(FileRowAction::Navigate(entry.relative.clone()));
                    ui.close_menu();
                }
                if ui
                    .add_enabled(can_control && !busy, egui::Button::new("Rename..."))
                    .clicked()
                {
                    action = Some(FileRowAction::Rename(entry.relative.clone()));
                    ui.close_menu();
                }
            }
            EntryKind::File => {
                if ui.button("Open").clicked() {
                    action = Some(FileRowAction::Open(entry.relative.clone()));
                    ui.close_menu();
                }
                if ui
                    .add_enabled(can_control && !busy, egui::Button::new("Rename..."))
                    .clicked()
                {
                    action = Some(FileRowAction::Rename(entry.relative.clone()));
                    ui.close_menu();
                }
                if ui
                    .add_enabled(can_control && !busy, egui::Button::new("Delete..."))
                    .clicked()
                {
                    action = Some(FileRowAction::Delete(entry.relative.clone()));
                    ui.close_menu();
                }
            }
        }
    });
    action
}

fn empty_folder(ui: &mut egui::Ui) {
    ui.add_space(14.0);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new("This folder is empty.").size(13.0).strong());
        ui.label(
            RichText::new("Use New folder or Install file... above to add something.")
                .size(10.5)
                .color(theme::muted()),
        );
    });
    ui.add_space(14.0);
}

fn elide_text(ui: &egui::Ui, text: &str, font: &FontId, width: f32) -> String {
    let measured = |candidate: &str| {
        ui.fonts(|fonts| {
            fonts
                .layout_no_wrap(candidate.to_owned(), font.clone(), theme::text())
                .size()
                .x
        })
    };
    if measured(text) <= width {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut keep = chars.len();
    while keep > 0 {
        let candidate = format!("{}...", chars[..keep].iter().collect::<String>());
        if measured(&candidate) <= width {
            return candidate;
        }
        keep -= 1;
    }
    "...".to_string()
}

fn paint_folder_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let tab = Rect::from_min_size(rect.min, Vec2::new(rect.width() * 0.48, 3.5));
    let body = Rect::from_min_max(egui::pos2(rect.left(), rect.top() + 3.0), rect.max);
    painter.rect_filled(tab, 1.5, color.gamma_multiply(0.8));
    painter.rect_filled(body, 2.0, color);
}

fn paint_file_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    painter.rect_filled(rect.shrink(1.0), 2.0, color.gamma_multiply(0.35));
    let line = Stroke::new(1.0_f32, color);
    for index in 0..3 {
        let y = rect.top() + 5.0 + index as f32 * 3.0;
        painter.hline((rect.left() + 4.0)..=(rect.right() - 4.0), y, line);
    }
}

fn open_editor(
    state: &mut FilesState,
    node: &dyn Node,
    relative: PathBuf,
    notice: &mut Option<(String, bool)>,
) {
    match node.read_file(&state.root, &relative) {
        Ok(text) => {
            state.editor = Some(FileEditor::new(relative, text));
            state.pending_delete = None;
            state.rename = None;
            state.new_folder_open = false;
            state.folder_name.clear();
            state.close_install();
        }
        Err(error) => *notice = Some((error, true)),
    }
}

#[allow(clippy::too_many_arguments)]
fn editor_panel(
    ui: &mut egui::Ui,
    state: &mut FilesState,
    node: &dyn Node,
    status: Status,
    busy: bool,
    props_dirty: bool,
    pro_mode: bool,
    can_control: bool,
    notice: &mut Option<(String, bool)>,
) -> Option<FilesMutation> {
    let mut editor = state.editor.take()?;
    let mut close = false;
    let mut reload = false;
    let mut mutation = None;
    let is_props = files::is_server_properties(&editor.relative);
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!(
                "Editing {}",
                files::display_relative(&editor.relative)
            ))
            .size(14.0)
            .strong(),
        );
        if editor.is_dirty() {
            theme::chip(ui, "unsaved changes", theme::accent());
        } else {
            theme::chip(ui, "saved", theme::accent());
        }
        if !can_control {
            theme::chip(ui, "View only", theme::blue());
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if theme::ghost_button(ui, "Close editor").clicked() {
                close = true;
            }
            if theme::ghost_button(ui, "Reload file").clicked() {
                reload = true;
            }
            if theme::ghost_button(ui, "Revert").clicked() {
                editor.text = editor.original.clone();
            }
            let mut save = false;
            ui.add_enabled_ui(can_control && !busy, |ui| {
                save = theme::primary_button(ui, "Save file").clicked();
            });
            if save && can_control {
                if is_props && props_dirty {
                    *notice = Some((PROPS_CONFLICT.to_string(), true));
                } else {
                    match node.write_file(
                        &state.root,
                        &editor.relative,
                        &editor.original,
                        &editor.text,
                    ) {
                        Ok(()) => {
                            editor.original = editor.text.clone();
                            *notice = Some((
                                format!("Saved {}.", files::display_relative(&editor.relative)),
                                false,
                            ));
                            mutation = Some(FilesMutation::Saved(editor.relative.clone()));
                        }
                        Err(error) => *notice = Some((error, true)),
                    }
                }
            }
        });
    });
    if reload {
        match node.read_file(&state.root, &editor.relative) {
            Ok(text) => {
                editor.text = text.clone();
                editor.original = text;
                *notice = Some((
                    format!(
                        "Reloaded {} from disk.",
                        files::display_relative(&editor.relative)
                    ),
                    false,
                ));
            }
            Err(error) => *notice = Some((error, true)),
        }
    }
    ui.label(
        RichText::new(
            "Raw text editor for UTF-8 files up to 1 MiB. Settings has the structured \
             server.properties form.",
        )
        .size(10.5)
        .color(theme::muted()),
    );
    if pro_mode {
        ui.label(
            RichText::new(
                "Pro raw config: saved exactly as typed. Crafthost does not validate this file, and it never runs its contents as a command.",
            )
            .size(10.5)
            .color(theme::accent()),
        );
    }
    if editor.is_dirty() {
        ui.label(
            RichText::new("Unsaved changes are discarded when you close or reload the editor.")
                .size(10.5)
                .color(theme::accent()),
        );
    }
    if status.is_active() {
        ui.label(
            RichText::new(
                "The server is running. It or a plugin may overwrite this file when it saves \
                 or stops.",
            )
            .size(10.5)
            .color(theme::accent()),
        );
    }
    if busy {
        ui.label(
            RichText::new(
                "A background job is using this folder. Saving is disabled until it \
                 finishes.",
            )
            .size(10.5)
            .color(theme::accent()),
        );
    }
    if is_props && props_dirty {
        ui.label(
            RichText::new(PROPS_CONFLICT)
                .size(10.5)
                .color(theme::accent()),
        );
    }
    ui.add_space(4.0);

    let label = ui.label(
        RichText::new("File contents")
            .size(12.0)
            .color(theme::muted()),
    );
    // Size the editor to the space actually left in the panel. A fixed row
    // count would either overflow a 640 px window or leave a large gap at 820.
    let row_height = ui.text_style_height(&egui::TextStyle::Monospace).max(8.0);
    let rows = ((ui.available_height() - 12.0) / row_height)
        .floor()
        .max(6.0) as usize;
    ui.add(
        egui::TextEdit::multiline(&mut editor.text)
            .code_editor()
            .interactive(can_control)
            .desired_width(f32::INFINITY)
            .desired_rows(rows),
    )
    .labelled_by(label.id);

    if close {
        state.editor = None;
    } else {
        state.editor = Some(editor);
    }
    mutation
}

fn modified_label(modified: Option<SystemTime>, compact: bool) -> String {
    let Some(modified) = modified else {
        return "-".to_string();
    };
    let format = if compact {
        "%m-%d %H:%M"
    } else {
        "%Y-%m-%d %H:%M"
    };
    let utc = DateTime::<chrono::Utc>::from(modified);
    utc.with_timezone(&Local).format(format).to_string()
}

/// Node stand-in used when a remote server's node is offline. Every file action
/// fails with the offline reason instead of falling back to a local folder.
struct UnavailableNode(String);

impl Node for UnavailableNode {
    fn execute(&self, _request: NodeRequest) -> Result<NodeReply, String> {
        Err(self.0.clone())
    }
}
