//! The per-server Modrinth browse tab.
//!
//! The left column chooses a content type from the server software. The middle
//! is a dense result grid with a debounced text search, sorting and endless
//! scrolling. The right column is filled only from Modrinth's live tag lists.
//! Selecting a result opens its real version list and the nearest-build choice.

use std::path::Path;
use std::time::Duration;

use egui::{Align, Color32, Layout, RichText, Sense, Stroke};

use crate::app::{
    App, Async, BrowseDetail, BrowseUi, ContentInstallFile, ContentInstallPlan, InstalledRow,
    ServePack, Tab,
};
use crate::content_install::{self, InstallContentKind, InstallRecord};
use crate::content_source::{
    self, ContentKind, ProjectHit, ResolvedDependency, SearchRequest, Sort, VersionChoice,
    VersionRelation,
};
use crate::files::InstallDestination;
use crate::icons::IconCache;
use crate::minecraft::{human_bytes, Properties};
use crate::mods::{self, InstalledFile};
use crate::packs;
use crate::runtime::Status;
use crate::theme;

const PAGE_SIZE: usize = 20;
const DEBOUNCE_SECONDS: f64 = 0.35;

enum Action {
    SelectKind(ContentKind),
    ShowInstalled(bool),
    OpenDetail(ProjectHit),
    Back,
    Settings,
    Install {
        project: ProjectHit,
        choice: Box<VersionChoice>,
        source_kind: ContentKind,
        kind: InstallContentKind,
        overwrite: bool,
        include_dependencies: bool,
        dependencies: Vec<ResolvedDependency>,
    },
    Toggle {
        file: InstalledFile,
        enabled: bool,
        kind: ContentKind,
    },
    AskDelete(String),
    CancelDelete,
    Delete {
        file: InstalledFile,
        kind: ContentKind,
    },
    AskRename {
        file: InstalledFile,
    },
    CancelRename,
    Rename {
        file: InstalledFile,
        kind: ContentKind,
        new_name: String,
    },
    Serve(String),
    ServeSelected,
    TogglePack(String, bool),
    ShowDataPack(String),
    SaveServe,
    CancelServe,
    SetPackLan(bool),
    RefreshInstalled,
    RetryTags,
    RetrySearch,
    OpenOnModrinth(String),
}

impl App {
    pub fn mods_tab(&mut self, ui: &mut egui::Ui, id: &str) {
        let Some(cfg) = self.cfg.find(id).cloned() else {
            return;
        };
        let remote = self.server_is_remote(id);
        if remote {
            let node_name = self
                .nodes
                .find(cfg.node_id.trim())
                .map(|node| node.name.clone())
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| cfg.node_id.trim().to_string());
            ui.add(
                egui::Label::new(
                    RichText::new(format!(
                        "Mods & Plugins for a server on another node ({node_name}). Crafthost searches Modrinth and changes content on that node while it is reachable."
                    ))
                    .size(11.5)
                    .color(theme::text()),
                )
                .wrap(),
            );
            if !cfg!(target_os = "android") {
                ui.add_space(4.0);
                if theme::ghost_button(ui, "Open Mods & Plugins in the web panel").clicked() {
                    self.open_panel(&format!("/?server={}&tab=mods", id));
                }
            }
            ui.add_space(6.0);
        }
        let available = ContentKind::available_for(&cfg.software);
        if available.is_empty() {
            unavailable(ui, &cfg.software, &cfg.version);
            return;
        }
        let now = self.now;
        let mut cat =
            std::mem::take(&mut self.server_ui.entry(id.to_string()).or_default().catalog);
        cat.browse.pack_lan = self.pack_lan;
        cat.browse.prepare(id, &cfg.software, &cfg.version, now);
        if !available.contains(&cat.browse.kind) {
            cat.browse.kind = available[0];
            cat.browse.loader = cat.browse.kind.default_loader(&cfg.software);
            cat.browse.dirty = true;
        }
        let base = self.catalog_base.clone();
        ensure_tags(&mut cat.browse, &base);
        poll_tags(&mut cat.browse);
        poll_page(&mut cat.browse);
        poll_detail(&mut cat.browse);
        ensure_dependencies(&mut cat.browse, &base, &cfg.software, &cfg.version);
        ensure_update_hints(&mut cat.browse, &base, id, &cfg.software, &cfg.version);
        if !cat.browse.records_loaded {
            let path = content_install::metadata_path(&crate::model::data_dir(), id);
            cat.browse.records = content_install::load_records(&path);
            cat.browse.records_error = None;
            cat.browse.records_loaded = true;
        }
        if !cat.browse.packs_loaded {
            if remote {
                // Resource-pack serving builds and checks files on the local
                // computer, so a remote server keeps the list empty.
                cat.browse.selected_packs.clear();
                cat.browse.pack_checks.clear();
            } else {
                let path = packs::selection_path(&crate::model::data_dir(), id);
                cat.browse.selected_packs = packs::load_selection(&path);
                cat.browse.pack_checks = packs::check_installed_packs(&cfg.dir);
                let checks = &cat.browse.pack_checks;
                cat.browse
                    .selected_packs
                    .retain(|name| !matches!(checks.get(&name.to_ascii_lowercase()), Some(Err(_))));
            }
            cat.browse.packs_loaded = true;
        }
        if remote && cat.browse.show_installed && !cat.browse.installed_rows_loaded {
            let listed = self.node_for_server(id).and_then(|node| {
                remote_installed_rows(node.as_ref(), &cfg.dir, &available, &cat.browse.records)
            });
            match listed {
                Ok(rows) => {
                    cat.browse.installed_rows = rows;
                    cat.browse.records_error = None;
                }
                Err(error) => {
                    cat.browse.installed_rows.clear();
                    cat.browse.records_error = Some(error);
                }
            }
            cat.browse.installed_rows_loaded = true;
        }
        ensure_search(&mut cat.browse, &base, &cfg.version, now);
        if cat.browse.dirty {
            let delay = (cat.browse.debounce_until - now).max(0.0);
            ui.ctx()
                .request_repaint_after(Duration::from_secs_f64(delay.min(0.35)));
        }
        if cat.browse.page.running()
            || cat.browse.tags.running()
            || cat.browse.update_check.running()
            || cat
                .browse
                .detail
                .as_ref()
                .is_some_and(|detail| detail.versions.running() || detail.dependencies.running())
        {
            ui.ctx().request_repaint_after(Duration::from_millis(80));
        }

        // Use the already cached properties instead of parsing the file on
        // every frame. The cache re-reads only when the file stamp changes.
        let world = self.cached_properties(&cfg).level_name();
        let status = self.live_status_of(id);
        let busy = self.job_in_flight(id);
        let can_control = self.can_control_server(id);
        let mut actions = Vec::new();
        let at_end = if theme::is_mobile(ui.ctx()) && cat.browse.show_installed {
            // The installed list is one page on phones so the whole view can
            // scroll and the rename field can move above the keyboard.
            theme::scroll_area(ui, egui::ScrollArea::vertical(), |ui| {
                render(
                    ui,
                    &mut cat.browse,
                    &mut self.icons,
                    &available,
                    &cfg.software,
                    &cfg.version,
                    &cfg.dir,
                    &world,
                    status,
                    busy,
                    remote,
                    &mut actions,
                )
            })
            .inner
        } else {
            render(
                ui,
                &mut cat.browse,
                &mut self.icons,
                &available,
                &cfg.software,
                &cfg.version,
                &cfg.dir,
                &world,
                status,
                busy,
                remote,
                &mut actions,
            )
        };
        for action in actions {
            if !can_control
                && !matches!(
                    action,
                    Action::SelectKind(_)
                        | Action::ShowInstalled(_)
                        | Action::OpenDetail(_)
                        | Action::Back
                        | Action::Settings
                        | Action::CancelServe
                        | Action::RefreshInstalled
                        | Action::RetryTags
                        | Action::RetrySearch
                        | Action::OpenOnModrinth(_)
                        | Action::ShowDataPack(_)
                        | Action::AskDelete(_)
                        | Action::CancelDelete
                        | Action::AskRename { .. }
                        | Action::CancelRename
                )
            {
                self.toast("You have view-only access to this server.", true);
                continue;
            }
            match action {
                Action::SelectKind(kind) => {
                    cat.browse.select_kind(kind, &cfg.software, &cfg.version);
                    cat.browse.debounce_until = self.now;
                }
                Action::ShowInstalled(show) => {
                    cat.browse.show_installed = show;
                    cat.browse.detail = None;
                    cat.browse.serve = None;
                }
                Action::OpenDetail(project) => {
                    let detail = BrowseDetail {
                        project,
                        versions: Async::new(),
                        versions_data: Vec::new(),
                        error: None,
                        loaded: false,
                        dependencies: Async::new(),
                        dependencies_data: Vec::new(),
                        dependencies_for: None,
                        dependencies_loaded_for: None,
                        dependencies_error: None,
                        include_dependencies: true,
                    };
                    let slug = detail.project.slug.clone();
                    let base = base.clone();
                    detail.versions.spawn(move || {
                        content_source::project_versions(&base, &slug)
                            .map_err(|error| format!("{error:#}"))
                    });
                    cat.browse.detail = Some(detail);
                    cat.browse.show_installed = false;
                }
                Action::Back => cat.browse.detail = None,
                Action::Settings => {
                    self.tab = Tab::Settings;
                    cat.browse.detail = None;
                }
                Action::Install {
                    project,
                    choice,
                    source_kind,
                    kind,
                    overwrite,
                    include_dependencies,
                    dependencies,
                } => {
                    let choice = *choice;
                    if let Some(reason) = content_source::compatibility_error(
                        source_kind,
                        &cfg.software,
                        &cfg.version,
                        &choice.version,
                    ) {
                        self.toast(
                            format!("Cannot install: {reason} No file was placed."),
                            true,
                        );
                        continue;
                    }
                    let required_dependencies: Vec<content_install::RequiredDependency> =
                        dependencies
                            .iter()
                            .map(|dependency| content_install::RequiredDependency {
                                project_id: dependency.project_id.clone(),
                                version_id: dependency.version_id.clone(),
                                slug: dependency.slug.clone(),
                                title: dependency.title.clone(),
                            })
                            .collect();
                    let record = InstallRecord {
                        project_id: project.project_id.clone(),
                        slug: project.slug.clone(),
                        title: project.title.clone(),
                        version_id: choice.version.id.clone(),
                        version_number: choice.version.version_number.clone(),
                        game_version: choice.game_version.clone(),
                        loader: choice.version.loaders.join("/"),
                        kind,
                        file_name: choice.file.filename.clone(),
                        installed_at_unix: content_install::now_unix(),
                        required_dependencies,
                    };
                    let mut extra_files = Vec::new();
                    let mut dependency_error = None;
                    if include_dependencies {
                        for dependency in &dependencies {
                            let Some(dep_choice) = dependency.choice.as_ref() else {
                                continue;
                            };
                            if let Some(reason) = content_source::compatibility_error(
                                source_kind,
                                &cfg.software,
                                &cfg.version,
                                &dep_choice.version,
                            ) {
                                dependency_error = Some(format!(
                                    "required dependency {} cannot be installed: {reason}",
                                    dependency.title
                                ));
                                break;
                            }
                            extra_files.push(ContentInstallFile {
                                url: dep_choice.file.url.clone(),
                                record: InstallRecord {
                                    project_id: dependency.project_id.clone(),
                                    slug: dependency.slug.clone(),
                                    title: dependency.title.clone(),
                                    version_id: dep_choice.version.id.clone(),
                                    version_number: dep_choice.version.version_number.clone(),
                                    game_version: dep_choice.game_version.clone(),
                                    loader: dep_choice.version.loaders.join("/"),
                                    kind,
                                    file_name: dep_choice.file.filename.clone(),
                                    installed_at_unix: content_install::now_unix(),
                                    required_dependencies: Vec::new(),
                                },
                            });
                        }
                    }
                    if let Some(error) = dependency_error {
                        self.toast(format!("Cannot install: {error} No file was placed."), true);
                        continue;
                    }
                    let plan = ContentInstallPlan {
                        url: choice.file.url.clone(),
                        kind,
                        world: world.clone(),
                        overwrite,
                        record,
                        extra_files,
                    };
                    self.start_content_install(id, plan);
                    cat.browse.records_loaded = false;
                    cat.browse.invalidate_installed_rows();
                    if kind == InstallContentKind::ResourcePacks {
                        cat.browse.packs_loaded = false;
                    }
                }
                Action::Toggle {
                    file,
                    enabled,
                    kind,
                } => {
                    if status.is_active() {
                        self.toast("Stop the server before changing content files.", true);
                    } else if busy {
                        self.toast(
                            "Wait for the background job to finish before changing files.",
                            true,
                        );
                    } else {
                        let destination = destination_for(kind);
                        match self.set_content_enabled(id, destination, &file, enabled) {
                            Ok(()) => self.toast(
                                format!(
                                    "{} {}.",
                                    if enabled { "Enabled" } else { "Disabled" },
                                    file.display_name()
                                ),
                                false,
                            ),
                            Err(error) => self.toast(error, true),
                        }
                        cat.browse.records_loaded = false;
                        cat.browse.records_error = None;
                        cat.browse.invalidate_installed_rows();
                    }
                }
                Action::AskDelete(name) => {
                    cat.browse.pending_delete = Some(name);
                    cat.browse.pending_rename = None;
                    cat.browse.rename_error = None;
                }
                Action::CancelDelete => {
                    cat.browse.pending_delete = None;
                }
                Action::AskRename { file } => {
                    cat.browse.pending_delete = None;
                    cat.browse.pending_rename = Some(file.name.clone());
                    cat.browse.rename_value = file.base_name.clone();
                    cat.browse.rename_error = None;
                    cat.browse.rename_focus = true;
                }
                Action::CancelRename => {
                    cat.browse.pending_rename = None;
                    cat.browse.rename_value.clear();
                    cat.browse.rename_error = None;
                    cat.browse.rename_focus = false;
                }
                Action::Rename {
                    file,
                    kind,
                    new_name,
                } => {
                    if status.is_active() {
                        cat.browse.rename_error =
                            Some("Stop the server before changing content files.".to_string());
                    } else if busy {
                        cat.browse.rename_error = Some(
                            "Wait for the background job to finish before changing files."
                                .to_string(),
                        );
                    } else {
                        let destination = destination_for(kind);
                        match self.rename_content_file(id, destination, &file, &new_name) {
                            Ok(target) => {
                                self.toast(format!("Renamed {} to {}.", file.name, target), false);
                                cat.browse.pending_rename = None;
                                cat.browse.rename_value.clear();
                                cat.browse.rename_error = None;
                                cat.browse.rename_focus = false;
                                cat.browse.records_loaded = false;
                                cat.browse.records_error = None;
                                cat.browse.invalidate_installed_rows();
                            }
                            Err(error) => {
                                self.toast(error.clone(), true);
                                cat.browse.rename_error = Some(error);
                            }
                        }
                    }
                }
                Action::Delete { file, kind } => {
                    if status.is_active() {
                        self.toast("Stop the server before changing content files.", true);
                    } else if busy {
                        self.toast(
                            "Wait for the background job to finish before changing files.",
                            true,
                        );
                    } else {
                        let destination = destination_for(kind);
                        match self.delete_content_file(id, destination, &file) {
                            Ok(()) => {
                                self.toast(format!("Deleted {}.", file.display_name()), false)
                            }
                            Err(error) => self.toast(error, true),
                        }
                        cat.browse.pending_delete = None;
                        cat.browse.records_loaded = false;
                        cat.browse.records_error = None;
                        cat.browse.invalidate_installed_rows();
                    }
                }
                Action::Serve(file_name) => {
                    if let Some(Err(reason)) =
                        cat.browse.pack_checks.get(&file_name.to_ascii_lowercase())
                    {
                        self.toast(format!("{file_name} cannot be served: {reason}."), true);
                    } else {
                        let selected = vec![file_name];
                        match self.build_serve_pack(&cfg.dir, id, &selected) {
                            Ok(pack) => cat.browse.serve = Some(pack),
                            Err(error) => self.toast(error, true),
                        }
                    }
                }
                Action::ServeSelected => {
                    let selected: Vec<String> = cat
                        .browse
                        .selected_packs
                        .iter()
                        .filter(|name| {
                            !matches!(
                                cat.browse.pack_checks.get(&name.to_ascii_lowercase()),
                                Some(Err(_))
                            )
                        })
                        .cloned()
                        .collect();
                    if selected.is_empty() {
                        self.toast("Choose at least one resource pack first.", true);
                    } else {
                        match self.build_serve_pack(&cfg.dir, id, &selected) {
                            Ok(pack) => cat.browse.serve = Some(pack),
                            Err(error) => self.toast(error, true),
                        }
                    }
                }
                Action::TogglePack(file_name, selected) => {
                    if selected {
                        if let Some(Err(reason)) =
                            cat.browse.pack_checks.get(&file_name.to_ascii_lowercase())
                        {
                            self.toast(format!("{file_name} cannot be served: {reason}."), true);
                        } else if !cat
                            .browse
                            .selected_packs
                            .iter()
                            .any(|name| name.eq_ignore_ascii_case(&file_name))
                        {
                            cat.browse.selected_packs.push(file_name);
                        }
                    } else {
                        cat.browse
                            .selected_packs
                            .retain(|name| !name.eq_ignore_ascii_case(&file_name));
                    }
                    cat.browse
                        .selected_packs
                        .sort_by_key(|name| name.to_ascii_lowercase());
                    let path = packs::selection_path(&crate::model::data_dir(), id);
                    if let Err(error) = packs::save_selection(&path, &cat.browse.selected_packs) {
                        self.toast(error, true);
                    }
                }
                Action::ShowDataPack(file_name) => {
                    cat.browse.serve = Some(ServePack {
                        kind: ContentKind::DataPacks,
                        file_name,
                        path: None,
                        url: String::new(),
                        require: false,
                        sha1: String::new(),
                        reason: String::new(),
                        files: Vec::new(),
                        error: None,
                    });
                }
                Action::CancelServe => cat.browse.serve = None,
                Action::SetPackLan(enabled) => {
                    self.pack_lan = enabled;
                    // Drop the old listener before the new bind, so the mode
                    // cannot be half changed. A false value binds loopback and
                    // cannot make Windows Firewall ask about Crafthost.
                    self.pack_host = None;
                    cat.browse.serve = None;
                    match self.ensure_pack_host() {
                        Ok(_) if enabled => self.toast(
                            "Network sharing is on. Windows may ask for network access once.",
                            false,
                        ),
                        Ok(_) => self.toast(
                            "Network sharing is off. The pack link stays on this computer.",
                            false,
                        ),
                        Err(error) => self.toast(error, true),
                    }
                }
                Action::SaveServe => {
                    if let Some(serve) = cat.browse.serve.clone() {
                        match self.save_serve_pack(id, &serve) {
                            Ok(()) => {
                                cat.browse.serve = None;
                                self.toast(
                                    format!(
                                        "Serving {} to players. Restart the server to apply it.",
                                        serve.file_name
                                    ),
                                    false,
                                );
                            }
                            Err(error) => {
                                if let Some(open) = cat.browse.serve.as_mut() {
                                    open.error = Some(error);
                                }
                            }
                        }
                    }
                }
                Action::RefreshInstalled => {
                    cat.browse.records_loaded = false;
                    cat.browse.packs_loaded = false;
                    cat.browse.records_error = None;
                    cat.browse.invalidate_installed_rows();
                    cat.browse.serve = None;
                }
                Action::RetryTags => {
                    cat.browse.tags_key = None;
                    cat.browse.tags = Async::new();
                    cat.browse.tags_error = None;
                }
                Action::RetrySearch => {
                    cat.browse.dirty = true;
                    cat.browse.debounce_until = self.now;
                    cat.browse.fallback = false;
                }
                Action::OpenOnModrinth(url) => {
                    if let Err(error) = crate::join::open_url(&url) {
                        self.toast(error, true);
                    }
                }
            }
        }
        if at_end
            && !cat.browse.dirty
            && !cat.browse.page.running()
            && cat.browse.error.is_none()
            && cat.browse.next_offset < cat.browse.total as usize
        {
            let offset = cat.browse.next_offset;
            begin_search(&mut cat.browse, &base, offset);
        }
        self.server_ui.entry(id.to_string()).or_default().catalog = cat;
    }

    fn build_serve_pack(
        &mut self,
        dir: &Path,
        id: &str,
        files: &[String],
    ) -> Result<ServePack, String> {
        if !self.can_control_server(id) {
            return Err("You have view-only access to this server.".to_string());
        }
        let built = packs::build_required(dir, &crate::model::data_dir(), id, files)?;
        let (url, reason) = self.pack_url(id)?;
        let file_name = if built.count == 1 {
            files[0].clone()
        } else {
            format!("{} required packs", built.count)
        };
        Ok(ServePack {
            kind: ContentKind::ResourcePacks,
            file_name,
            path: Some(built.path),
            url,
            require: false,
            sha1: built.sha1,
            reason,
            files: files.to_vec(),
            error: None,
        })
    }

    fn save_serve_pack(&mut self, id: &str, serve: &ServePack) -> Result<(), String> {
        if !self.can_control_server(id) {
            return Err("You have view-only access to this server.".to_string());
        }
        if serve.kind != ContentKind::ResourcePacks {
            return Err("A data pack is used by the world and has no download link.".to_string());
        }
        let path = serve
            .path
            .as_ref()
            .ok_or_else(|| "Build the required pack first.".to_string())?;
        // A loopback link is honest for a local-only pack: the panel told the
        // owner the link stays on this computer. A LAN or tunnel link still goes
        // through the full public-URL check.
        let url = match content_install::validate_public_url(&serve.url) {
            Ok(url) => url,
            Err(_) if content_install::is_loopback_url(&serve.url) => serve.url.trim().to_string(),
            Err(error) => return Err(error),
        };
        let sha1 = content_install::sha1_file(path)?;
        let mut props = Properties::load(
            &self
                .cfg
                .find(id)
                .ok_or_else(|| "That server is no longer in the list.".to_string())?
                .dir,
        );
        props.set("resource-pack", url);
        props.set("resource-pack-sha1", sha1);
        props.set_bool("require-resource-pack", serve.require);
        self.save_server_properties(id, &props)
    }
}

fn unavailable(ui: &mut egui::Ui, software: &str, version: &str) {
    ui.label(RichText::new("Browse content").size(16.0).strong());
    ui.add_space(5.0);
    ui.label(
        RichText::new(if version.trim().is_empty() {
            "Set this server's Minecraft version in Settings before browsing content.".to_string()
        } else {
            format!(
                "Crafthost browses server content for Paper, Spigot, Bukkit, Purpur, Pufferfish, Leaf, Fabric, Forge, NeoForge and Quilt. This server is {software}."
            )
        })
        .size(12.0)
        .color(theme::text()),
    );
}

fn ensure_tags(browse: &mut BrowseUi, base: &str) {
    if browse.tags_key.as_deref() == Some(base) || browse.tags.running() {
        return;
    }
    browse.tags_key = Some(base.to_string());
    let base = base.to_string();
    browse
        .tags
        .spawn(move || content_source::load_tags(&base).map_err(|error| format!("{error:#}")));
}

fn poll_tags(browse: &mut BrowseUi) {
    let Some(result) = browse.tags.take() else {
        return;
    };
    match result {
        Ok(tags) => {
            browse.tags_data = Some(tags);
            browse.tags_error = None;
        }
        Err(error) => {
            browse.tags_error = Some(error);
        }
    }
}

fn current_request(browse: &BrowseUi, offset: usize) -> SearchRequest {
    SearchRequest {
        kind: browse.kind,
        query: browse.query.clone(),
        game_version: browse.game_version.clone(),
        loader: browse.loader.clone(),
        category: browse.category.clone(),
        sort: browse.sort,
        offset,
        limit: PAGE_SIZE,
    }
}

fn request_is_current(browse: &BrowseUi, request: &SearchRequest) -> bool {
    request.kind == browse.kind
        && request.query == browse.query
        && request.game_version == browse.game_version
        && request.loader == browse.loader
        && request.category == browse.category
        && request.sort == browse.sort
}

fn ensure_search(browse: &mut BrowseUi, base: &str, _server_version: &str, now: f64) {
    if !browse.dirty || browse.page.running() || browse.show_installed {
        return;
    }
    if now < browse.debounce_until {
        return;
    }
    begin_search(browse, base, 0);
}

fn begin_search(browse: &mut BrowseUi, base: &str, offset: usize) {
    let request = current_request(browse, offset);
    if offset == 0 {
        browse.results.clear();
        browse.total = 0;
    }
    browse.error = None;
    browse.fallback = false;
    browse.page_request = Some(request.clone());
    browse.dirty = false;
    let base = base.to_string();
    browse.page.spawn(move || {
        content_source::search_with_fallback(&base, &request).map_err(|error| format!("{error:#}"))
    });
}

fn poll_page(browse: &mut BrowseUi) {
    let Some(result) = browse.page.take() else {
        return;
    };
    let Some(request) = browse.page_request.take() else {
        return;
    };
    if !request_is_current(browse, &request) {
        browse.dirty = true;
        return;
    }
    match result {
        Ok(page) => {
            let mut hits = page.hits;
            hits.retain(|hit| hit_matches_filters(hit, &browse.game_version, &browse.loader));
            if request.offset == 0 {
                browse.results = hits;
            } else {
                let mut seen: std::collections::HashSet<String> = browse
                    .results
                    .iter()
                    .map(|hit| hit.project_id.clone())
                    .collect();
                for hit in hits {
                    if seen.insert(hit.project_id.clone()) {
                        browse.results.push(hit);
                    }
                }
            }
            browse.total = page.total_hits;
            browse.next_offset = request.offset.saturating_add(request.limit);
            browse.searched = true;
            browse.fallback = page.fallback;
            browse.error = None;
        }
        Err(error) => {
            if request.offset == 0 {
                browse.results.clear();
            }
            browse.fallback = false;
            browse.error = Some(error);
            browse.searched = true;
        }
    }
}

fn ensure_dependencies(browse: &mut BrowseUi, base: &str, software: &str, server_version: &str) {
    let kind = browse.kind;
    let loader = browse
        .loader
        .clone()
        .unwrap_or_else(|| kind.default_loader(software).unwrap_or_default());
    let Some(detail) = browse.detail.as_mut() else {
        return;
    };
    if !detail.loaded || detail.versions_data.is_empty() {
        return;
    }
    let nearest =
        content_source::nearest_versions_for(kind, &detail.versions_data, &loader, server_version);
    let Some(choice) = nearest.chosen else {
        return;
    };
    let key = choice.version.id.clone();
    if detail.dependencies_for.as_deref() != Some(key.as_str()) {
        detail.dependencies_for = Some(key);
        detail.dependencies_loaded_for = None;
        detail.dependencies = Async::new();
        detail.dependencies_data.clear();
        detail.dependencies_error = None;
        detail.include_dependencies = true;
        let base = base.to_string();
        let version = choice.version;
        let software = software.to_string();
        let server_version = server_version.to_string();
        detail.dependencies.spawn(move || {
            Ok(content_source::resolve_required(
                &base,
                kind,
                &version,
                &software,
                &server_version,
            ))
        });
    }
    if let Some(result) = detail.dependencies.take() {
        match result {
            Ok(dependencies) => {
                detail.dependencies_data = dependencies;
                detail.dependencies_loaded_for = detail.dependencies_for.clone();
                detail.dependencies_error = None;
            }
            Err(error) => {
                detail.dependencies_error = Some(error);
            }
        }
    }
}

fn ensure_update_hints(browse: &mut BrowseUi, base: &str, id: &str, software: &str, version: &str) {
    if !browse.show_installed || !browse.records_loaded {
        return;
    }
    let mut key = format!("{id}|{software}|{version}");
    for record in &browse.records {
        key.push('|');
        key.push_str(&record.file_name);
        key.push(':');
        key.push_str(&record.version_id);
    }
    if browse.update_check_key.as_deref() != Some(key.as_str()) {
        browse.update_check_key = Some(key);
        browse.update_hints.clear();
        browse.update_choices.clear();
        browse.update_check = Async::new();
        let base = base.to_string();
        let software = software.to_string();
        let version = version.to_string();
        let records = browse.records.clone();
        browse.update_check.spawn(move || {
            let mut hints = Vec::new();
            for record in records {
                let kind = match record.kind {
                    InstallContentKind::Mods => ContentKind::Mods,
                    InstallContentKind::Plugins => ContentKind::Plugins,
                    _ => continue,
                };
                let loader = kind.default_loader(&software).unwrap_or_default();
                let mut update_choice = None;
                let hint = match content_source::project_versions(&base, &record.slug) {
                    Ok(versions) => {
                        let nearest = content_source::nearest_versions_for(
                            kind, &versions, &loader, &version,
                        );
                        match nearest.chosen {
                            Some(choice)
                                if choice.exact
                                    && content_source::compatibility_error(
                                        kind,
                                        &software,
                                        &version,
                                        &choice.version,
                                    )
                                    .is_none() =>
                            {
                                if choice.version.id == record.version_id {
                                    "Up to date".to_string()
                                } else {
                                    let text = format!(
                                        "Update available: {}",
                                        choice.version.version_number
                                    );
                                    update_choice = Some(choice);
                                    text
                                }
                            }
                            _ => "No compatible version found".to_string(),
                        }
                    }
                    Err(_) => "Update check unavailable".to_string(),
                };
                hints.push((record.file_name, hint, update_choice));
            }
            Ok(hints)
        });
    }
    if let Some(Ok(hints)) = browse.update_check.take() {
        for (file_name, hint, choice) in hints {
            if let Some(choice) = choice {
                browse.update_choices.insert(file_name.clone(), choice);
            }
            browse.update_hints.insert(file_name, hint);
        }
    }
}

fn poll_detail(browse: &mut BrowseUi) {
    let Some(detail) = browse.detail.as_mut() else {
        return;
    };
    let Some(result) = detail.versions.take() else {
        return;
    };
    match result {
        Ok(versions) => {
            detail.versions_data = versions;
            detail.loaded = true;
            detail.error = None;
        }
        Err(error) => {
            detail.error = Some(error);
            detail.loaded = true;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render(
    ui: &mut egui::Ui,
    browse: &mut BrowseUi,
    icons: &mut IconCache,
    available: &[ContentKind],
    software: &str,
    server_version: &str,
    root: &Path,
    world: &str,
    status: Status,
    busy: bool,
    remote: bool,
    actions: &mut Vec<Action>,
) -> bool {
    if theme::is_mobile(ui.ctx()) && browse.show_installed {
        // Phones show the open rename panel at the top of the tab so the
        // keyboard cannot cover the name field and its buttons.
        let pending = browse.pending_rename.clone();
        let row = pending
            .as_deref()
            .and_then(|name| {
                browse
                    .installed_rows
                    .iter()
                    .find(|row| row.file_name == name)
            })
            .filter(|row| row.jar)
            .cloned();
        if let Some(row) = row {
            let focus = browse.rename_focus;
            let rect = rename_panel(ui, browse, &row, actions);
            if focus {
                // The list may be scrolled down from an earlier swipe. Bring
                // the top rename panel back into view as soon as it opens.
                ui.scroll_to_rect(rect, Some(egui::Align::TOP));
            }
            ui.add_space(8.0);
        }
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Browse").size(17.0).strong());
        theme::chip(ui, "Modrinth", theme::accent());
        theme::chip(ui, &format!("Minecraft {server_version}"), theme::muted());
        theme::chip(ui, loader_label(software), theme::muted());
        if status.is_active() {
            theme::chip(ui, "server running", theme::accent());
        }
        if busy {
            theme::chip(ui, "folder busy", theme::accent());
        }
    });
    ui.add_space(2.0);
    if theme::is_mobile(ui.ctx()) {
        // Phones have no room for the three desktop columns. Put the
        // categories in one wrapping row, tuck the filters into a collapsed
        // section, and give the Modrinth list the full screen width.
        categories_inline(ui, browse, available, actions);
        ui.add_space(2.0);
        egui::CollapsingHeader::new(RichText::new("Filters").size(11.0).color(theme::muted()))
            .default_open(false)
            .show(ui, |ui| filters(ui, browse, actions));
        ui.add_space(2.0);
        return middle(
            ui,
            browse,
            icons,
            available,
            software,
            server_version,
            root,
            world,
            status,
            busy,
            remote,
            actions,
        );
    }
    let body_height = (ui.available_height() - 8.0).max(180.0);
    let mut at_end = false;
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(152.0, body_height),
            Layout::top_down(Align::Min),
            |ui| categories(ui, browse, available, actions),
        );
        ui.add(egui::Separator::default().vertical());
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width() - 198.0, body_height),
            Layout::top_down(Align::Min),
            |ui| {
                at_end = middle(
                    ui,
                    browse,
                    icons,
                    available,
                    software,
                    server_version,
                    root,
                    world,
                    status,
                    busy,
                    remote,
                    actions,
                );
            },
        );
        ui.add(egui::Separator::default().vertical());
        ui.allocate_ui_with_layout(
            egui::vec2(184.0, body_height),
            Layout::top_down(Align::Min),
            |ui| filters(ui, browse, actions),
        );
    });
    at_end
}

fn categories_inline(
    ui: &mut egui::Ui,
    browse: &mut BrowseUi,
    available: &[ContentKind],
    actions: &mut Vec<Action>,
) {
    ui.horizontal_wrapped(|ui| {
        for kind in available {
            let active = browse.kind == *kind && !browse.show_installed;
            let color = if active {
                theme::accent()
            } else {
                theme::text()
            };
            if ui
                .selectable_label(active, RichText::new(kind.label()).size(12.0).color(color))
                .clicked()
            {
                actions.push(Action::SelectKind(*kind));
            }
        }
        let installed = browse.show_installed;
        if ui
            .selectable_label(
                installed,
                RichText::new("Installed").size(12.0).color(if installed {
                    theme::accent()
                } else {
                    theme::text()
                }),
            )
            .clicked()
        {
            actions.push(Action::ShowInstalled(!installed));
        }
        if theme::ghost_button(ui, "Refresh folder").clicked() {
            actions.push(Action::RefreshInstalled);
        }
    });
}

fn categories(
    ui: &mut egui::Ui,
    browse: &mut BrowseUi,
    available: &[ContentKind],
    actions: &mut Vec<Action>,
) {
    ui.add_space(4.0);
    ui.label(RichText::new("CATEGORIES").size(9.5).color(theme::muted()));
    ui.add_space(3.0);
    for kind in available {
        let active = browse.kind == *kind && !browse.show_installed;
        let color = if active {
            theme::accent()
        } else {
            theme::text()
        };
        let response =
            ui.selectable_label(active, RichText::new(kind.label()).size(12.0).color(color));
        if active {
            let rect = response.rect;
            ui.painter().rect_filled(
                egui::Rect::from_min_size(
                    egui::pos2(rect.left() - 7.0, rect.top() + 2.0),
                    egui::vec2(2.0, rect.height() - 4.0),
                ),
                0.0,
                theme::accent(),
            );
        }
        if response.clicked() {
            actions.push(Action::SelectKind(*kind));
        }
    }
    ui.add_space(10.0);
    ui.separator();
    ui.add_space(6.0);
    let installed = browse.show_installed;
    if ui
        .selectable_label(
            installed,
            RichText::new("Installed").size(12.0).color(if installed {
                theme::accent()
            } else {
                theme::text()
            }),
        )
        .clicked()
    {
        actions.push(Action::ShowInstalled(!installed));
    }
    ui.add_space(4.0);
    if theme::ghost_button(ui, "Refresh folder").clicked() {
        actions.push(Action::RefreshInstalled);
    }
}

#[allow(clippy::too_many_arguments)]
fn middle(
    ui: &mut egui::Ui,
    browse: &mut BrowseUi,
    icons: &mut IconCache,
    available: &[ContentKind],
    software: &str,
    server_version: &str,
    root: &Path,
    world: &str,
    status: Status,
    busy: bool,
    remote: bool,
    actions: &mut Vec<Action>,
) -> bool {
    if browse.show_installed {
        installed(
            ui, browse, root, world, status, busy, available, remote, actions,
        );
        return false;
    }
    let field = theme::field(
        ui,
        "Search Modrinth",
        "Search projects by name, author or what they do",
        &mut browse.query,
    );
    if field.changed() {
        browse.dirty = true;
        browse.debounce_until = ui.input(|input| input.time) + DEBOUNCE_SECONDS;
        browse.detail = None;
    }
    ui.add_space(2.0);
    let mut sort = browse.sort;
    ui.horizontal(|ui| {
        let count = if browse.searched {
            format!("{} shown", browse.results.len())
        } else if browse.page.running() {
            "loading...".to_string()
        } else {
            "browse".to_string()
        };
        ui.label(RichText::new(count).size(11.0).color(theme::muted()));
        if browse.page.running() {
            ui.spinner();
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            theme::combo_box(
                ui,
                egui::ComboBox::from_id_salt("browse-sort")
                    .selected_text(sort.label())
                    .width(120.0),
                |ui| {
                    for option in Sort::ALL {
                        if ui
                            .selectable_label(sort == option, option.label())
                            .clicked()
                        {
                            sort = option;
                        }
                    }
                },
            );
            ui.label(RichText::new("Sort").size(10.5).color(theme::muted()));
        });
    });
    if sort != browse.sort {
        browse.sort = sort;
        browse.dirty = true;
        browse.debounce_until = 0.0;
    }
    if let Some(error) = &browse.error {
        ui.label(RichText::new(error).size(11.0).color(theme::red()));
    }
    if browse.fallback {
        // Wrap the explanation on narrow phone screens and keep the Retry
        // button on its own line so neither is clipped at the right edge.
        ui.add(
            egui::Label::new(
                RichText::new(
                    "Modrinth is unreachable. Showing the built-in curated list for this server; \
                     project details, installs and update checks need the Modrinth API.",
                )
                .size(10.5)
                .color(theme::accent()),
            )
            .wrap(),
        );
        if theme::ghost_button(ui, "Retry Modrinth").clicked() {
            actions.push(Action::RetrySearch);
        }
    }
    if browse.detail.is_some() {
        detail(
            ui,
            browse,
            root,
            world,
            software,
            server_version,
            status,
            busy,
            actions,
        );
        return false;
    }
    if browse.results.is_empty() {
        if !browse.page.running() && browse.error.is_none() {
            ui.add_space(24.0);
            ui.label(
                RichText::new(if browse.searched {
                    "No projects matched this search."
                } else {
                    "Type to browse Modrinth."
                })
                .size(12.0)
                .color(theme::muted()),
            );
        }
        return !browse.page.running() && browse.next_offset < browse.total as usize;
    }
    let scroll_height = (ui.available_height() - 6.0).max(160.0);
    let output = theme::scroll_area(
        ui,
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .max_height(scroll_height),
        |ui| {
            // Move the result list out for the loop instead of cloning every
            // hit and its strings each frame. It is restored right after.
            let hits = std::mem::take(&mut browse.results);
            for hit in &hits {
                browse_row(ui, browse, icons, hit, server_version, root, world, actions);
            }
            browse.results = hits;
        },
    );
    output.state.offset.y + output.inner_rect.height() >= output.content_size.y - 16.0
}

#[allow(clippy::too_many_arguments)]
fn browse_row(
    ui: &mut egui::Ui,
    browse: &BrowseUi,
    icons: &mut IconCache,
    hit: &ProjectHit,
    server_version: &str,
    root: &Path,
    world: &str,
    actions: &mut Vec<Action>,
) {
    let frame = egui::Frame::new()
        .fill(egui::Color32::TRANSPARENT)
        .inner_margin(egui::Margin::symmetric(4, 7));
    let response = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        let rect = ui.max_rect();
        ui.painter().hline(
            rect.x_range(),
            rect.bottom() - 0.5,
            Stroke::new(1.0_f32, theme::line()),
        );
        let mobile = theme::is_mobile(ui.ctx());
        ui.horizontal(|ui| {
            if !hit.icon_url.trim().is_empty() {
                if let Some(texture) = icons.texture(ui.ctx(), &hit.icon_url) {
                    ui.add(egui::Image::new(&texture).fit_to_exact_size(egui::vec2(26.0, 26.0)));
                }
            }
            ui.vertical(|ui| {
                let title_limit = if mobile { 38 } else { 88 };
                let title = ui.add(
                    egui::Button::new(
                        RichText::new(shorten(&hit.title, title_limit))
                            .size(12.5)
                            .strong(),
                    )
                    .frame(false),
                );
                if hit.title.chars().count() > title_limit {
                    title.clone().on_hover_text(&hit.title);
                }
                if title.clicked() {
                    actions.push(Action::OpenDetail(hit.clone()));
                }
                let author = if hit.author.trim().is_empty() {
                    "unknown author"
                } else {
                    hit.author.as_str()
                };
                ui.label(
                    RichText::new(format!("{author} - {} downloads", hit.downloads_label()))
                        .size(10.0)
                        .color(theme::muted()),
                );
                if mobile {
                    let (label, color) = hit_state(browse, hit, server_version, root, world);
                    ui.label(RichText::new(label).size(9.5).color(color));
                }
                if !hit.description.is_empty() {
                    if mobile {
                        ui.add(
                            egui::Label::new(
                                RichText::new(shorten(&hit.description, 150))
                                    .size(10.0)
                                    .color(theme::muted()),
                            )
                            .wrap(),
                        );
                    } else {
                        ui.add(
                            egui::Label::new(
                                RichText::new(shorten(&hit.description, 150))
                                    .size(10.0)
                                    .color(theme::muted()),
                            )
                            .truncate(),
                        );
                    }
                }
            });
            if !mobile {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (label, color) = hit_state(browse, hit, server_version, root, world);
                    ui.label(RichText::new(label).size(9.5).color(color));
                });
            }
        });
    });
    let click = ui.interact(
        response.response.rect,
        ui.make_persistent_id(("browse-hit", &hit.slug)),
        Sense::click(),
    );
    if click.clicked() {
        actions.push(Action::OpenDetail(hit.clone()));
    }
    if click.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
}

fn hit_matches_filters(
    hit: &ProjectHit,
    game_version: &Option<String>,
    loader: &Option<String>,
) -> bool {
    if let Some(version) = game_version
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        if !hit.versions.is_empty() && !hit.has_game_version(version) {
            return false;
        }
    }
    if let Some(loader) = loader.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        if !hit.categories.is_empty()
            && !hit
                .categories
                .iter()
                .any(|name| name.eq_ignore_ascii_case(loader))
        {
            return false;
        }
    }
    true
}

fn hit_state(
    browse: &BrowseUi,
    hit: &ProjectHit,
    server_version: &str,
    root: &Path,
    world: &str,
) -> (&'static str, Color32) {
    let expected_kind = install_kind(browse.kind);
    let record = browse
        .records
        .iter()
        .find(|record| record.kind == expected_kind && record.slug.eq_ignore_ascii_case(&hit.slug));
    if let Some(record) = record {
        if record_file_exists(root, record, world) {
            if !hit.latest_version.is_empty() && record.version_id != hit.latest_version {
                return ("Update available", theme::accent());
            }
            return ("Installed", theme::accent());
        }
    }
    if !hit.versions.is_empty() && !hit.has_game_version(server_version) {
        return ("Not for this server version", theme::accent());
    }
    ("Available", theme::muted())
}

fn record_file_exists(root: &Path, record: &InstallRecord, world: &str) -> bool {
    record
        .kind
        .server_folder(root, world)
        .ok()
        .is_some_and(|folder| folder.join(&record.file_name).is_file())
}

#[allow(clippy::too_many_arguments)]
fn detail(
    ui: &mut egui::Ui,
    browse: &mut BrowseUi,
    root: &Path,
    world: &str,
    software: &str,
    server_version: &str,
    status: Status,
    busy: bool,
    actions: &mut Vec<Action>,
) {
    let kind = browse.kind;
    let Some(detail) = browse.detail.as_mut() else {
        return;
    };
    ui.horizontal_wrapped(|ui| {
        if theme::ghost_button(ui, "Back to results").clicked() {
            actions.push(Action::Back);
        }
        let title_limit = if theme::is_mobile(ui.ctx()) { 44 } else { 90 };
        let title = ui.label(
            RichText::new(shorten(&detail.project.title, title_limit))
                .size(15.0)
                .strong(),
        );
        if detail.project.title.chars().count() > title_limit {
            title.on_hover_text(&detail.project.title);
        }
        if !detail.project.slug.trim().is_empty()
            && theme::ghost_button(ui, "Open on Modrinth").clicked()
        {
            actions.push(Action::OpenOnModrinth(format!(
                "https://modrinth.com/{}/{}",
                kind.project_type(),
                detail.project.slug.trim()
            )));
        }
    });
    if let Some(error) = &detail.error {
        ui.add(egui::Label::new(RichText::new(error).size(11.0).color(theme::red())).wrap());
        if theme::ghost_button(ui, "Retry details").clicked() {
            actions.push(Action::OpenDetail(detail.project.clone()));
        }
        return;
    }
    if !detail.loaded {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new("Reading live versions from Modrinth...").size(11.0));
        });
        return;
    }
    ui.label(
        RichText::new(&detail.project.description)
            .size(11.5)
            .color(theme::text()),
    );
    if let Some(record) = browse.records.iter().find(|record| {
        record.slug.eq_ignore_ascii_case(&detail.project.slug) && record.kind == install_kind(kind)
    }) {
        ui.label(
            RichText::new(format!(
                "Installed build {} for Minecraft {}.",
                record.version_number, record.game_version
            ))
            .size(10.0)
            .color(theme::accent()),
        );
    }
    ui.label(
        RichText::new(format!(
            "by {} - {} downloads - {} versions",
            if detail.project.author.is_empty() {
                "unknown author"
            } else {
                &detail.project.author
            },
            detail.project.downloads_label(),
            detail.versions_data.len()
        ))
        .size(10.5)
        .color(theme::muted()),
    );
    ui.add_space(5.0);
    let part = content_source::server_part(kind, &detail.project, &detail.versions_data);
    let modpack_server_install =
        kind == ContentKind::Modpacks && part == content_source::ServerPart::HasServerPart;
    if !kind.server_installable() && !modpack_server_install {
        let (title, body) = selection_notice(kind, part).unwrap_or((
            "Not installed on this server",
            "Crafthost does not install this content into a server folder.",
        ));
        egui::Frame::new()
            .fill(theme::accent().gamma_multiply(0.10))
            .stroke(egui::Stroke::new(
                1.0_f32,
                theme::accent().gamma_multiply(0.55),
            ))
            .corner_radius(egui::CornerRadius::ZERO)
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(title)
                        .size(11.5)
                        .strong()
                        .color(theme::accent()),
                );
                ui.label(RichText::new(body).size(11.0).color(theme::text()));
            });
        version_list(ui, &detail.versions_data);
        return;
    }
    if modpack_server_install {
        egui::Frame::new()
            .fill(theme::accent().gamma_multiply(0.10))
            .stroke(egui::Stroke::new(
                1.0_f32,
                theme::accent().gamma_multiply(0.55),
            ))
            .corner_radius(egui::CornerRadius::ZERO)
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Modpack with a server part")
                        .size(11.5)
                        .strong()
                        .color(theme::accent()),
                );
                ui.label(
                    RichText::new(
                        "Crafthost downloads the files the server needs and checks every hash. Client-only files are skipped and are not installed on this server; every player gets them from the modpack in their own client.",
                    )
                    .size(11.0)
                    .color(theme::text()),
                );
            });
    }
    let loader = browse.loader.as_deref().unwrap_or("");
    let nearest =
        content_source::nearest_versions_for(kind, &detail.versions_data, loader, server_version);
    let Some(choice) = nearest.chosen else {
        ui.label(
            RichText::new(format!(
                "{} has no {} build for any Minecraft version. Change the filters or open the project on Modrinth.",
                detail.project.title,
                loader_label_for(loader)
            ))
            .size(11.0)
            .color(theme::red()),
        );
        version_list(ui, &detail.versions_data);
        return;
    };
    let compat_reason =
        content_source::compatibility_error(kind, software, server_version, &choice.version);
    if let Some(reason) = &compat_reason {
        ui.label(
            RichText::new(format!(
                "Cannot install this build: {reason} No file will be placed."
            ))
            .size(11.0)
            .color(theme::red()),
        );
        ui.horizontal_wrapped(|ui| {
            if let Some(older) = &nearest.older {
                ui.label(
                    RichText::new(format!(
                        "Nearest older: {} (build {})",
                        older.game_version, older.version.version_number
                    ))
                    .size(10.0)
                    .color(theme::muted()),
                );
            }
            if let Some(newer) = &nearest.newer {
                ui.label(
                    RichText::new(format!(
                        "Nearest newer: {} (build {})",
                        newer.game_version, newer.version.version_number
                    ))
                    .size(10.0)
                    .color(theme::muted()),
                );
            }
        });
    } else if choice.exact {
        ui.label(
            RichText::new(format!(
                "Build {} is for Minecraft {} and {}.",
                choice.version.version_number,
                choice.game_version,
                loader_label_for(loader)
            ))
            .size(11.0)
            .color(theme::text()),
        );
    } else {
        ui.label(
            RichText::new(format!(
                "{} has no build for Minecraft {server_version} - the nearest is {} (build {}). It is {}.",
                detail.project.title,
                choice.game_version,
                choice.version.version_number,
                match choice.relation {
                    VersionRelation::Older => "older than this server",
                    VersionRelation::Newer => "newer than this server",
                    VersionRelation::Exact => "the same version",
                }
            ))
            .size(11.0)
            .color(theme::accent()),
        );
    }
    let install_kind = install_kind(kind);
    let is_modpack = kind == ContentKind::Modpacks;
    let dependencies_applicable = matches!(kind, ContentKind::Mods | ContentKind::Plugins);
    let dependencies_ready =
        detail.dependencies_loaded_for.as_deref() == Some(choice.version.id.as_str());
    let mut dependency_problem: Option<String> = None;
    if dependencies_applicable {
        if let Some(error) = &detail.dependencies_error {
            dependency_problem = Some(format!("Could not check required dependencies: {error}"));
        } else if !dependencies_ready {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new("Checking required dependencies...")
                        .size(10.5)
                        .color(theme::muted()),
                );
            });
        } else if let Some(failed) = detail
            .dependencies_data
            .iter()
            .find(|dependency| dependency.choice.is_none())
        {
            dependency_problem = Some(format!(
                "Required dependency {} cannot be installed: {}",
                failed.title,
                failed.error.clone().unwrap_or_default()
            ));
        } else if !detail.dependencies_data.is_empty() {
            let names = detail
                .dependencies_data
                .iter()
                .filter_map(|dependency| {
                    dependency.choice.as_ref().map(|choice| {
                        format!(
                            "{} {} ({})",
                            dependency.title, choice.version.version_number, choice.file.filename
                        )
                    })
                })
                .collect::<Vec<_>>()
                .join(", ");
            ui.checkbox(
                &mut detail.include_dependencies,
                format!(
                    "Install {} required dependencies: {names}",
                    detail.dependencies_data.len()
                ),
            );
        }
    }
    if let Some(problem) = &dependency_problem {
        ui.label(
            RichText::new(format!(
                "Cannot install: {problem}. No file will be placed."
            ))
            .size(10.5)
            .color(theme::red()),
        );
    }
    let dependencies_blocked = dependencies_applicable
        && (!dependencies_ready
            || detail.dependencies_error.is_some()
            || dependency_problem.is_some());
    let target_folder = install_kind.server_folder(root, world);
    let target = target_folder
        .as_ref()
        .ok()
        .map(|folder| folder.join(&choice.file.filename));
    let overwrite = target.as_ref().is_some_and(|path| path.exists());
    ui.label(
        RichText::new(if is_modpack {
            format!(
                "File: {} - {} - installs the server part into the server folder",
                choice.file.filename,
                human_bytes(choice.file.size)
            )
        } else {
            format!(
                "File: {} - {} - installs into {}",
                choice.file.filename,
                human_bytes(choice.file.size),
                install_kind.folder_label(world)
            )
        })
        .size(10.0)
        .color(theme::muted()),
    );
    ui.label(
        RichText::new(
            "An automatic before-install backup is written before any file is downloaded.",
        )
        .size(9.5)
        .color(theme::muted()),
    );
    if status.is_active() {
        ui.label(
            RichText::new("Stop the server before installing this content.")
                .size(10.0)
                .color(theme::accent()),
        );
    }
    if busy {
        ui.label(
            RichText::new("Wait for the current background job to finish.")
                .size(10.0)
                .color(theme::accent()),
        );
    }
    ui.horizontal(|ui| {
        let label = if is_modpack {
            "Install server part".to_string()
        } else if overwrite {
            format!("Replace {}", choice.file.filename)
        } else {
            format!("Install {}", choice.file.filename)
        };
        let can_install =
            !status.is_active() && !busy && compat_reason.is_none() && !dependencies_blocked;
        if theme::primary_button_enabled(ui, &label, can_install).clicked() {
            actions.push(Action::Install {
                project: detail.project.clone(),
                choice: Box::new(choice.clone()),
                source_kind: kind,
                kind: install_kind,
                overwrite,
                include_dependencies: detail.include_dependencies,
                dependencies: detail.dependencies_data.clone(),
            });
        }
        if compat_reason.is_some()
            && theme::ghost_button(ui, "Change the server version in Settings").clicked()
        {
            actions.push(Action::Settings);
        }
    });
    version_list(ui, &detail.versions_data);
}

fn version_list(ui: &mut egui::Ui, versions: &[crate::content_source::ProjectVersion]) {
    ui.add_space(8.0);
    ui.label(RichText::new("Versions").size(11.5).strong());
    theme::scroll_area(
        ui,
        egui::ScrollArea::vertical()
            .max_height(170.0)
            .auto_shrink([false, true]),
        |ui| {
            for version in versions.iter().take(40) {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(&version.version_number)
                            .size(10.5)
                            .color(theme::text()),
                    );
                    ui.label(
                        RichText::new(shorten(
                            &format!(
                                "{} - {}",
                                version.version_type,
                                game_versions_summary(&version.game_versions)
                            ),
                            90,
                        ))
                        .size(9.5)
                        .color(theme::muted()),
                    );
                });
            }
        },
    );
}

fn game_versions_summary(versions: &[String]) -> String {
    let shown = versions
        .iter()
        .take(4)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if versions.len() > 4 {
        format!("{shown} +{}", versions.len() - 4)
    } else {
        shown
    }
}

fn filters(ui: &mut egui::Ui, browse: &mut BrowseUi, actions: &mut Vec<Action>) {
    ui.add_space(4.0);
    ui.label(RichText::new("FILTERS").size(9.5).color(theme::muted()));
    ui.add_space(3.0);
    let tags = browse.tags_data.clone();
    let mut game_version = browse.game_version.clone().unwrap_or_default();
    let mut loader = browse.loader.clone().unwrap_or_default();
    let mut category = browse.category.clone().unwrap_or_default();
    let mut changed = false;

    let versions = tags
        .as_ref()
        .map(|tags| tags.game_versions.clone())
        .unwrap_or_default();
    ui.label(
        RichText::new("Game version")
            .size(10.5)
            .color(theme::muted()),
    );
    theme::combo_box(
        ui,
        egui::ComboBox::from_id_salt("browse-version")
            .selected_text(if game_version.is_empty() {
                "Any version".to_string()
            } else {
                game_version.clone()
            })
            .width(160.0),
        |ui| {
            if ui
                .selectable_label(game_version.is_empty(), "Any version")
                .clicked()
            {
                game_version.clear();
                changed = true;
            }
            for version in &versions {
                if ui
                    .selectable_label(&game_version == version, version)
                    .clicked()
                {
                    game_version = version.clone();
                    changed = true;
                }
            }
        },
    );

    let loaders: Vec<String> = tags
        .as_ref()
        .map(|tags| {
            let mut names: Vec<String> = tags
                .loaders
                .iter()
                .filter(|loader| {
                    loader
                        .supported_project_types
                        .iter()
                        .any(|kind| kind == browse.kind.project_type())
                })
                .map(|loader| loader.name.clone())
                .collect();
            names.sort();
            names.dedup();
            names
        })
        .unwrap_or_default();
    ui.add_space(4.0);
    ui.label(RichText::new("Loader").size(10.5).color(theme::muted()));
    theme::combo_box(
        ui,
        egui::ComboBox::from_id_salt("browse-loader")
            .selected_text(if loader.is_empty() {
                "Any loader".to_string()
            } else {
                loader.clone()
            })
            .width(160.0),
        |ui| {
            if ui
                .selectable_label(loader.is_empty(), "Any loader")
                .clicked()
            {
                loader.clear();
                changed = true;
            }
            for name in &loaders {
                if ui.selectable_label(&loader == name, name).clicked() {
                    loader = name.clone();
                    changed = true;
                }
            }
        },
    );

    let categories: Vec<String> = tags
        .as_ref()
        .map(|tags| {
            let mut names: Vec<String> = tags
                .categories
                .iter()
                .filter(|category| category.project_type == browse.kind.project_type())
                .map(|category| category.name.clone())
                .collect();
            names.sort();
            names.dedup();
            names
        })
        .unwrap_or_default();
    ui.add_space(4.0);
    ui.label(RichText::new("Category").size(10.5).color(theme::muted()));
    theme::combo_box(
        ui,
        egui::ComboBox::from_id_salt("browse-category")
            .selected_text(if category.is_empty() {
                "Any category".to_string()
            } else {
                category.clone()
            })
            .width(160.0),
        |ui| {
            if ui
                .selectable_label(category.is_empty(), "Any category")
                .clicked()
            {
                category.clear();
                changed = true;
            }
            for name in &categories {
                if ui.selectable_label(&category == name, name).clicked() {
                    category = name.clone();
                    changed = true;
                }
            }
        },
    );
    if let Some(error) = &browse.tags_error {
        ui.add_space(5.0);
        ui.label(
            RichText::new("Filters unavailable")
                .size(10.0)
                .color(theme::red()),
        );
        ui.label(RichText::new(error).size(9.5).color(theme::muted()));
        if theme::ghost_button(ui, "Retry filters").clicked() {
            actions.push(Action::RetryTags);
        }
    }
    if changed {
        browse.game_version = (!game_version.is_empty()).then_some(game_version);
        browse.loader = (!loader.is_empty()).then_some(loader);
        browse.category = (!category.is_empty()).then_some(category);
        browse.dirty = true;
        browse.debounce_until = 0.0;
        browse.detail = None;
    }
}

#[allow(clippy::too_many_arguments)]
fn installed(
    ui: &mut egui::Ui,
    browse: &mut BrowseUi,
    root: &Path,
    world: &str,
    status: Status,
    busy: bool,
    available: &[ContentKind],
    remote: bool,
    actions: &mut Vec<Action>,
) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Installed").size(15.0).strong());
        theme::chip(ui, "All categories", theme::muted());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if theme::ghost_button(ui, "Close").clicked() {
                actions.push(Action::ShowInstalled(false));
            }
        });
    });
    ui.label(
        RichText::new(
            "Every installed mod, plugin and pack is listed with the folder it landed in. \
             A restart keeps the real file and the saved source record.",
        )
        .size(10.0)
        .color(theme::muted()),
    );
    if available.contains(&ContentKind::ResourcePacks) {
        ui.horizontal_wrapped(|ui| {
            let count = browse.selected_packs.len();
            if theme::primary_button_enabled(
                ui,
                &format!("Serve required pack ({count})"),
                count > 0,
            )
            .clicked()
            {
                actions.push(Action::ServeSelected);
            }
            ui.label(
                RichText::new("Top row wins when packs share a file.")
                    .size(9.5)
                    .color(theme::muted()),
            );
        });
    }
    if let Some(error) = &browse.records_error {
        ui.add(
            egui::Label::new(
                RichText::new(format!("Could not read the installed content: {error}"))
                    .size(10.5)
                    .color(theme::red()),
            )
            .wrap(),
        );
    }
    if !browse.installed_rows_loaded {
        if !remote {
            browse.installed_rows = installed_rows(root, available, world, &browse.records);
        }
        browse.installed_rows_loaded = true;
    }
    if browse.installed_rows.is_empty() {
        ui.label(
            RichText::new("Nothing installed in this server's content folders yet.")
                .size(11.0)
                .color(theme::muted()),
        );
        return;
    }
    if available.contains(&ContentKind::ResourcePacks) {
        let pack_rows: Vec<&InstalledRow> = browse
            .installed_rows
            .iter()
            .filter(|row| row.kind == ContentKind::ResourcePacks)
            .collect();
        if !pack_rows.is_empty() {
            let failed = pack_rows
                .iter()
                .filter(|row| {
                    matches!(
                        browse.pack_checks.get(&row.file_name.to_ascii_lowercase()),
                        Some(Err(_))
                    )
                })
                .count();
            egui::Frame::new()
                .fill(theme::input())
                .inner_margin(egui::Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new("Why some resource packs cannot be served")
                            .size(10.5)
                            .strong(),
                    );
                    ui.label(
                        RichText::new(
                            "Crafthost can serve a resource pack only when its ZIP has pack.mcmeta at \
                             the top level with valid JSON and a pack format: pack_format or \
                             supported_formats, or min_format and max_format on Minecraft 1.21.9 and \
                             newer. A pack without these stays installed but cannot be sent to players, \
                             because Minecraft would reject it for every player. Fix the ZIP, then \
                             press Refresh folder.",
                        )
                        .size(9.5)
                        .color(theme::muted()),
                    );
                    if failed > 0 {
                        ui.label(
                            RichText::new(format!(
                                "{failed} installed resource pack{} cannot be served; the reason is \
                                 shown on its row.",
                                if failed == 1 { "" } else { "s" }
                            ))
                            .size(9.5)
                            .color(theme::red()),
                        );
                    }
                });
            ui.add_space(4.0);
        }
    }
    let rows = browse.installed_rows.clone();
    let mut render_installed = |ui: &mut egui::Ui| {
        for row in &rows {
            egui::Frame::new()
                    .fill(egui::Color32::TRANSPARENT)
                    .inner_margin(egui::Margin::symmetric(4, 5))
                    .show(ui, |ui| {
                        let rect = ui.max_rect();
                        ui.painter().hline(
                            rect.x_range(),
                            rect.bottom() - 0.5,
                            Stroke::new(1.0_f32, theme::line()),
                        );
                        let pack_error = if row.kind == ContentKind::ResourcePacks {
                            match browse.pack_checks.get(&row.file_name.to_ascii_lowercase()) {
                                Some(Ok(())) => None,
                                Some(Err(error)) => Some(error.clone()),
                                None => Some("not checked yet; press Refresh folder".to_string()),
                            }
                        } else {
                            None
                        };
                        let mobile = theme::is_mobile(ui.ctx());
                        let row_layout = if mobile {
                            Layout::top_down(Align::Min)
                        } else {
                            Layout::left_to_right(Align::Center)
                        };
                        ui.with_layout(row_layout, |ui| {
                            if row.kind == ContentKind::ResourcePacks {
                                let mut selected = browse
                                    .selected_packs
                                    .iter()
                                    .any(|name| name.eq_ignore_ascii_case(&row.file_name));
                                let response = ui.add_enabled(
                                    pack_error.is_none(),
                                    egui::Checkbox::new(&mut selected, "Use"),
                                );
                                let response = match &pack_error {
                                    Some(error) => response
                                        .on_disabled_hover_text(format!("Cannot serve: {error}.")),
                                    None => response,
                                };
                                if response.changed() {
                                    actions
                                        .push(Action::TogglePack(row.file_name.clone(), selected));
                                }
                            }
                            ui.vertical(|ui| {
                                if mobile {
                                    ui.set_width(ui.available_width());
                                }
                                ui.horizontal_wrapped(|ui| {
                                    // Singular chip text keeps each row clear without
                                    // duplicating the category buttons beside the list.
                                    let chip = match row.kind {
                                        ContentKind::Mods => "Mod",
                                        ContentKind::Plugins => "Plugin",
                                        ContentKind::DataPacks => "Data pack",
                                        ContentKind::ResourcePacks => "Resource pack",
                                        ContentKind::Modpacks => "Modpack",
                                        ContentKind::Shaders => "Shader",
                                    };
                                    theme::chip(ui, chip, theme::muted());
                                    let title_limit = if mobile { 38 } else { 88 };
                                    let title = ui.label(
                                        RichText::new(shorten(&row.title, title_limit))
                                            .size(12.0)
                                            .strong(),
                                    );
                                    if row.title.chars().count() > title_limit {
                                        title.on_hover_text(&row.title);
                                    }
                                });
                                let state = if row.disabled {
                                    "not loaded"
                                } else {
                                    "installed"
                                };
                                let build = row
                                    .record
                                    .as_ref()
                                    .map(|record| format!(" - build {}", record.version_number))
                                    .unwrap_or_default();
                                let update_hint = row
                                    .record
                                    .as_ref()
                                    .map(|record| {
                                        browse
                                            .update_hints
                                            .get(&record.file_name)
                                            .cloned()
                                            .unwrap_or_else(|| {
                                                "Checking for updates...".to_string()
                                            })
                                    })
                                    .map(|hint| format!(" - {hint}"))
                                    .unwrap_or_default();
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!(
                                            "{} - {} - {} - {state}{build}{update_hint}",
                                            row.folder,
                                            row.file_name,
                                            human_bytes(row.size)
                                        ))
                                        .size(9.5)
                                        .color(if row.disabled {
                                            theme::accent()
                                        } else {
                                            theme::muted()
                                        }),
                                    )
                                    .wrap(),
                                );
                                if let Some(error) = &pack_error {
                                    ui.label(
                                        RichText::new(format!("Cannot serve: {error}."))
                                            .size(9.5)
                                            .color(theme::red()),
                                    );
                                }
                            });
                            let action_layout = if mobile {
                                // Align::Min keeps the buttons directly under the
                                // metadata instead of centring them in the tall
                                // remaining scroll area.
                                Layout::left_to_right(Align::Min)
                            } else {
                                Layout::right_to_left(Align::Center)
                            };
                            ui.with_layout(action_layout, |ui| {
                                if row.kind == ContentKind::ResourcePacks {
                                    let serve = theme::ghost_button_enabled(
                                        ui,
                                        "Serve this pack",
                                        pack_error.is_none(),
                                    );
                                    let serve = match &pack_error {
                                        Some(error) => serve.on_disabled_hover_text(format!(
                                            "Cannot serve: {error}."
                                        )),
                                        None => serve,
                                    };
                                    if serve.clicked() {
                                        actions.push(Action::Serve(row.file_name.clone()));
                                    }
                                }
                                if row.kind == ContentKind::DataPacks
                                    && theme::ghost_button(ui, "Data pack details").clicked()
                                {
                                    actions.push(Action::ShowDataPack(row.file_name.clone()));
                                }
                                let touch_size = if mobile {
                                    egui::vec2(48.0, 36.0)
                                } else {
                                    egui::vec2(0.0, 0.0)
                                };
                                if let (Some(record), Some(choice)) = (
                                    row.record.as_ref(),
                                    browse.update_choices.get(&row.file_name),
                                ) {
                                    if matches!(row.kind, ContentKind::Mods | ContentKind::Plugins) {
                                        let editable = !status.is_active() && !busy;
                                        if ui
                                            .add_enabled(
                                                editable,
                                                egui::Button::new("Update")
                                                    .frame(false)
                                                    .min_size(touch_size),
                                            )
                                            .on_disabled_hover_text(if status.is_active() {
                                                "Stop the server before updating content files."
                                            } else {
                                                "Wait for the background job to finish before updating files."
                                            })
                                            .clicked()
                                        {
                                            actions.push(Action::Install {
                                                project: ProjectHit {
                                                    project_id: record.project_id.clone(),
                                                    slug: record.slug.clone(),
                                                    title: record.title.clone(),
                                                    description: String::new(),
                                                    author: String::new(),
                                                    downloads: 0,
                                                    icon_url: String::new(),
                                                    latest_version: choice.version.id.clone(),
                                                    date_updated: String::new(),
                                                    versions: Vec::new(),
                                                    categories: Vec::new(),
                                                    project_type: String::new(),
                                                    server_side: None,
                                                },
                                                choice: Box::new(choice.clone()),
                                                source_kind: row.kind,
                                                kind: install_kind(row.kind),
                                                overwrite: true,
                                                include_dependencies: false,
                                                dependencies: Vec::new(),
                                            });
                                        }
                                    }
                                }
                                if row.jar {
                                    let label = if row.disabled { "Enable" } else { "Disable" };
                                    let file = InstalledFile {
                                        name: row.file_name.clone(),
                                        base_name: row
                                            .file_name
                                            .trim_end_matches(".disabled")
                                            .to_string(),
                                        disabled: row.disabled,
                                        size: row.size,
                                    };
                                    let editable = !status.is_active() && !busy;
                                    let renaming = browse.pending_rename.as_deref()
                                        == Some(row.file_name.as_str());
                                    if ui
                                        .add_enabled(
                                            editable,
                                            egui::Button::new(label)
                                                .frame(false)
                                                .min_size(touch_size),
                                        )
                                        .clicked()
                                    {
                                        actions.push(Action::Toggle {
                                            file: file.clone(),
                                            enabled: row.disabled,
                                            kind: row.kind,
                                        });
                                    }
                                    if !renaming {
                                        if browse.pending_delete.as_deref()
                                            == Some(row.file_name.as_str())
                                        {
                                            if ui
                                                .add_enabled(
                                                    editable,
                                                    egui::Button::new("Confirm delete")
                                                        .frame(false)
                                                        .min_size(touch_size),
                                                )
                                                .clicked()
                                            {
                                                actions.push(Action::Delete {
                                                    file: file.clone(),
                                                    kind: row.kind,
                                                });
                                            }
                                            if ui
                                                .add_enabled(
                                                    editable,
                                                    egui::Button::new("Cancel")
                                                        .frame(false)
                                                        .min_size(touch_size),
                                                )
                                                .clicked()
                                            {
                                                actions.push(Action::CancelDelete);
                                            }
                                        } else if ui
                                            .add_enabled(
                                                editable,
                                                egui::Button::new("Delete")
                                                    .frame(false)
                                                    .min_size(touch_size),
                                            )
                                            .clicked()
                                        {
                                            actions.push(Action::AskDelete(row.file_name.clone()));
                                        }
                                        if ui
                                            .add_enabled(
                                                editable,
                                                egui::Button::new("Rename")
                                                    .frame(false)
                                                    .min_size(touch_size),
                                            )
                                            .on_disabled_hover_text(if status.is_active() {
                                                "Stop the server before renaming content files."
                                            } else {
                                                "Wait for the background job to finish before renaming files."
                                            })
                                            .clicked()
                                        {
                                            actions.push(Action::AskRename { file: file.clone() });
                                        }
                                    }
                                }
                            });
                        });
                        if !mobile
                            && row.jar
                            && browse.pending_rename.as_deref()
                                == Some(row.file_name.as_str())
                        {
                            let _ = rename_panel(ui, browse, row, actions);
                        }
                    });
            ui.add_space(2.0);
        }
        if let Some(serve) = browse.serve.clone() {
            serve_panel(ui, browse, world, &serve, actions);
        }
    };
    if theme::is_mobile(ui.ctx()) {
        // One scroll area on phones: the page itself scrolls, so opening Rename
        // can bring the name field above the keyboard without a nested list
        // viewport hiding it.
        render_installed(ui);
    } else {
        let height = ui.available_height().max(120.0);
        theme::scroll_area(
            ui,
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .max_height(height),
            |ui| render_installed(ui),
        );
    }
}

fn rename_panel(
    ui: &mut egui::Ui,
    browse: &mut BrowseUi,
    row: &InstalledRow,
    actions: &mut Vec<Action>,
) -> egui::Rect {
    let file = InstalledFile {
        name: row.file_name.clone(),
        base_name: row.file_name.trim_end_matches(".disabled").to_string(),
        disabled: row.disabled,
        size: row.size,
    };
    let panel = theme::inset().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            let label = ui.label(
                RichText::new("New file name")
                    .size(11.5)
                    .color(theme::muted()),
            );
            let mut output = egui::TextEdit::singleline(&mut browse.rename_value)
                .hint_text("new-name.jar")
                .desired_width(240.0)
                .show(ui);
            let response = output.response.labelled_by(label.id);
            if browse.rename_focus {
                response.request_focus();
                output
                    .state
                    .cursor
                    .set_char_range(Some(egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(browse.rename_value.chars().count()),
                    )));
                output.state.store(ui.ctx(), response.id);
                browse.rename_focus = false;
            }
            if response.changed() {
                browse.rename_error = None;
            }
            let entered =
                response.has_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if theme::primary_button(ui, "Confirm rename").clicked() || entered {
                actions.push(Action::Rename {
                    file: file.clone(),
                    kind: row.kind,
                    new_name: browse.rename_value.clone(),
                });
            }
            if theme::ghost_button(ui, "Cancel rename").clicked() {
                actions.push(Action::CancelRename);
            }
        });
        if let Some(error) = &browse.rename_error {
            ui.add(egui::Label::new(RichText::new(error).size(10.5).color(theme::red())).wrap());
        }
        ui.add(
            egui::Label::new(
                RichText::new(if row.disabled {
                    "Only this name changes. The file stays disabled (.disabled)."
                } else {
                    "Only this name changes. The file stays in this folder."
                })
                .size(10.0)
                .color(theme::muted()),
            )
            .wrap(),
        );
    });
    panel.response.rect
}

fn serve_panel(
    ui: &mut egui::Ui,
    browse: &mut BrowseUi,
    world: &str,
    serve: &ServePack,
    actions: &mut Vec<Action>,
) {
    ui.add_space(8.0);
    egui::Frame::new()
        .fill(theme::input())
        .stroke(Stroke::new(1.0_f32, theme::accent().gamma_multiply(0.5)))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            if serve.kind == ContentKind::DataPacks {
                ui.label(RichText::new("Data pack installed").size(12.0).strong());
                ui.label(
                    RichText::new(format!(
                        "{} is active in {world}. Minecraft loads it when the world starts.",
                        serve.file_name
                    ))
                    .size(10.0)
                    .color(theme::muted()),
                );
                if theme::ghost_button(ui, "Close").clicked() {
                    actions.push(Action::CancelServe);
                }
                return;
            }
            let title = if serve.files.len() > 1 {
                format!("Serve {} as one pack", serve.file_name)
            } else {
                format!("Serve {} to players", serve.file_name)
            };
            ui.label(RichText::new(title).size(12.0).strong());
            ui.label(
                RichText::new("Players get this pack when they join.")
                    .size(10.0)
                    .color(theme::muted()),
            );
            ui.label(
                RichText::new(&serve.reason)
                    .size(10.0)
                    .color(theme::muted()),
            );
            let mut url = serve.url.clone();
            let field = theme::field(
                ui,
                "Pack link",
                "http://host:port/packs/.../required.zip",
                &mut url,
            );
            if field.changed() {
                if let Some(open) = browse.serve.as_mut() {
                    open.url = url;
                    open.error = None;
                }
            }
            ui.label(
                RichText::new(format!("SHA-1: {}", serve.sha1))
                    .size(9.5)
                    .color(theme::muted()),
            );
            let mut require = serve.require;
            if ui.checkbox(&mut require, "Require it").changed() {
                if let Some(open) = browse.serve.as_mut() {
                    open.require = require;
                }
            }
            let mut lan = browse.pack_lan;
            if ui
                .checkbox(&mut lan, "Let players on this network download this pack")
                .changed()
            {
                actions.push(Action::SetPackLan(lan));
            }
            ui.label(
                RichText::new(
                    "Off by default: the link stays on this computer and Windows does not ask \
                     for network access. Turning this on can make Windows show a firewall \
                     prompt for Crafthost.",
                )
                .size(9.5)
                .color(theme::muted()),
            );
            if let Some(error) = &serve.error {
                ui.label(RichText::new(error).size(10.0).color(theme::red()));
            }
            ui.horizontal(|ui| {
                if theme::primary_button(ui, "Save and serve").clicked() {
                    actions.push(Action::SaveServe);
                }
                if theme::ghost_button(ui, "Cancel").clicked() {
                    actions.push(Action::CancelServe);
                }
            });
        });
}

/// Read every installable category in one pass. Each row carries the category
/// and the real folder, so the Installed view needs no category choice and no
/// file can hide which folder it landed in.
fn installed_rows(
    root: &Path,
    available: &[ContentKind],
    world: &str,
    records: &[InstallRecord],
) -> Vec<InstalledRow> {
    let mut rows = Vec::new();
    for kind in available
        .iter()
        .copied()
        .filter(|kind| kind.server_installable())
    {
        let install = install_kind(kind);
        let Ok(folder) = install.server_folder(root, world) else {
            continue;
        };
        let folder_label = folder
            .strip_prefix(root)
            .unwrap_or(&folder)
            .to_string_lossy()
            .replace('\\', "/");
        if kind == ContentKind::Plugins || kind == ContentKind::Mods {
            let files = mods::scan(root, destination_for(kind)).unwrap_or_default();
            for file in files {
                let record = records.iter().find(|record| {
                    record.kind == install
                        && (record.file_name.eq_ignore_ascii_case(&file.name)
                            || record.file_name.eq_ignore_ascii_case(&file.base_name))
                });
                rows.push(InstalledRow {
                    title: record
                        .map(|record| record.title.clone())
                        .unwrap_or_else(|| file.display_name().to_string()),
                    file_name: file.name.clone(),
                    folder: folder_label.clone(),
                    kind,
                    size: file.size,
                    disabled: file.disabled,
                    jar: true,
                    record: record.cloned(),
                });
            }
        } else {
            let mut files: Vec<(String, u64)> = std::fs::read_dir(&folder)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .filter(|entry| entry.file_type().is_ok_and(|file| file.is_file()))
                .filter_map(|entry| {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let lower = name.to_ascii_lowercase();
                    if lower.ends_with(".zip") {
                        let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
                        Some((name, size))
                    } else {
                        None
                    }
                })
                .collect();
            files.sort_by_key(|(name, _)| name.to_ascii_lowercase());
            for (name, size) in files {
                let record = records.iter().find(|record| {
                    record.kind == install && record.file_name.eq_ignore_ascii_case(&name)
                });
                rows.push(InstalledRow {
                    title: record
                        .map(|record| record.title.clone())
                        .unwrap_or_else(|| name.clone()),
                    file_name: name,
                    folder: folder_label.clone(),
                    kind,
                    size,
                    disabled: false,
                    jar: false,
                    record: record.cloned(),
                });
            }
        }
    }
    rows
}

/// Reads the mods and plugins of a server on another node through its node
/// connection. Missing content folders count as empty, like on a local server.
fn remote_installed_rows(
    node: &dyn crate::node::Node,
    root: &Path,
    available: &[ContentKind],
    records: &[InstallRecord],
) -> Result<Vec<InstalledRow>, String> {
    let mut rows = Vec::new();
    for kind in available
        .iter()
        .copied()
        .filter(|kind| matches!(kind, ContentKind::Mods | ContentKind::Plugins))
    {
        let install = install_kind(kind);
        let folder_label = if kind == ContentKind::Mods {
            "mods"
        } else {
            "plugins"
        };
        let entries = match node.list_files(root, Path::new(folder_label)) {
            Ok(entries) => entries,
            Err(error) => {
                let lower = error.to_ascii_lowercase();
                if lower.contains("os error 2")
                    || lower.contains("no such file")
                    || lower.contains("cannot find the file")
                {
                    Vec::new()
                } else {
                    return Err(error);
                }
            }
        };
        let mut files: Vec<(String, String, bool, u64)> = entries
            .into_iter()
            .filter(|entry| matches!(entry.kind, crate::files::EntryKind::File))
            .filter_map(|entry| {
                let name = entry.name;
                let lower = name.to_ascii_lowercase();
                if lower.ends_with(".jar") {
                    Some((name.clone(), name, false, entry.size))
                } else if let Some(base) = name.strip_suffix(".disabled") {
                    base.to_ascii_lowercase()
                        .ends_with(".jar")
                        .then(|| (name.clone(), base.to_string(), true, entry.size))
                } else {
                    None
                }
            })
            .collect();
        files.sort_by_key(|(_, base, _, _)| base.to_ascii_lowercase());
        for (name, base_name, disabled, size) in files {
            let record = records.iter().find(|record| {
                record.kind == install
                    && (record.file_name.eq_ignore_ascii_case(&name)
                        || record.file_name.eq_ignore_ascii_case(&base_name))
            });
            rows.push(InstalledRow {
                title: record
                    .map(|record| record.title.clone())
                    .unwrap_or_else(|| base_name.clone()),
                file_name: name,
                folder: folder_label.to_string(),
                kind,
                size,
                disabled,
                jar: true,
                record: record.cloned(),
            });
        }
    }
    Ok(rows)
}

/// The server folder for a mod or plugin. Other content kinds use their own
/// paths and never reach this helper.
fn destination_for(kind: ContentKind) -> InstallDestination {
    if kind == ContentKind::Mods {
        InstallDestination::Mods
    } else {
        InstallDestination::Plugins
    }
}

fn shorten(text: &str, max_chars: usize) -> String {
    let mut shortened: String = text.chars().take(max_chars.saturating_sub(3)).collect();
    if text.chars().count() > max_chars {
        shortened.push_str("...");
    }
    shortened
}

fn install_kind(kind: ContentKind) -> InstallContentKind {
    match kind {
        ContentKind::Mods => InstallContentKind::Mods,
        ContentKind::Plugins => InstallContentKind::Plugins,
        ContentKind::DataPacks => InstallContentKind::DataPacks,
        ContentKind::ResourcePacks => InstallContentKind::ResourcePacks,
        ContentKind::Modpacks => InstallContentKind::Modpacks,
        ContentKind::Shaders => InstallContentKind::Shaders,
    }
}

/// Clear notice shown before an install could start. Client-side selections
/// explain that nothing is installed on the server and every player needs it
/// in their own client. A modpack with a server part is named separately so it
/// is not called client-side.
fn selection_notice(
    kind: ContentKind,
    server_part: content_source::ServerPart,
) -> Option<(&'static str, &'static str)> {
    if kind == ContentKind::Shaders {
        return Some((
            "Client-side shader - not installed on this server",
            "Shaders only run in the game client. Crafthost does not install this shader on this server. Every player must install it in their own client.",
        ));
    }
    if kind == ContentKind::Modpacks {
        if server_part == content_source::ServerPart::ClientOnly {
            return Some((
                "Client-side modpack - not installed on this server",
                "This modpack only runs in the game client. Crafthost does not install it on this server. Every player must install it in their own client.",
            ));
        }
        return None;
    }
    None
}

fn loader_label(software: &str) -> &'static str {
    match software.trim().to_ascii_lowercase().as_str() {
        "paper" => "Paper",
        "spigot" => "Spigot",
        "bukkit" => "Bukkit",
        "purpur" => "Purpur",
        "pufferfish" => "Pufferfish",
        "leaf" => "Leaf",
        "fabric" => "Fabric",
        "forge" => "Forge",
        "neoforge" => "NeoForge",
        "quilt" => "Quilt",
        _ => "Server",
    }
}

fn loader_label_for(loader: &str) -> String {
    if loader.trim().is_empty() {
        "this server".to_string()
    } else {
        loader.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "crafthost-installed-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn installed_rows_name_every_category_and_its_folder() {
        let root = scratch("all-kinds");
        fs::create_dir_all(root.join("mods")).unwrap();
        fs::create_dir_all(root.join("plugins")).unwrap();
        fs::create_dir_all(root.join("resourcepacks")).unwrap();
        fs::create_dir_all(root.join("world/datapacks")).unwrap();
        fs::write(root.join("mods/Alpha.jar"), b"a").unwrap();
        fs::write(root.join("plugins/Beta.jar"), b"bb").unwrap();
        fs::write(root.join("resourcepacks/Pack.zip"), b"ccc").unwrap();
        fs::write(root.join("world/datapacks/Data.zip"), b"dddd").unwrap();

        let kinds = [
            ContentKind::Mods,
            ContentKind::Plugins,
            ContentKind::DataPacks,
            ContentKind::ResourcePacks,
        ];
        let rows = installed_rows(&root, &kinds, "world", &[]);
        assert_eq!(rows.len(), 4, "every category is listed without a choice");

        let alpha = rows
            .iter()
            .find(|row| row.file_name == "Alpha.jar")
            .unwrap();
        assert_eq!(alpha.kind, ContentKind::Mods);
        assert_eq!(alpha.folder, "mods");
        let beta = rows.iter().find(|row| row.file_name == "Beta.jar").unwrap();
        assert_eq!(beta.kind, ContentKind::Plugins);
        assert_eq!(beta.folder, "plugins");
        let pack = rows.iter().find(|row| row.file_name == "Pack.zip").unwrap();
        assert_eq!(pack.kind, ContentKind::ResourcePacks);
        assert_eq!(pack.folder, "resourcepacks");
        let data = rows.iter().find(|row| row.file_name == "Data.zip").unwrap();
        assert_eq!(data.kind, ContentKind::DataPacks);
        assert_eq!(data.folder, "world/datapacks");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_server_category_list_shows_only_what_that_server_can_load() {
        let root = scratch("paper-kinds");
        fs::create_dir_all(root.join("plugins")).unwrap();
        fs::create_dir_all(root.join("resourcepacks")).unwrap();
        fs::create_dir_all(root.join("mods")).unwrap();
        fs::write(root.join("mods/NotForPaper.jar"), b"x").unwrap();
        fs::write(root.join("plugins/PaperPlugin.jar"), b"y").unwrap();

        let available = ContentKind::available_for("Paper");
        let rows = installed_rows(&root, &available, "world", &[]);
        assert!(
            rows.iter().any(|row| row.kind == ContentKind::Plugins),
            "a Paper server lists its plugins"
        );
        assert!(
            !rows.iter().any(|row| row.file_name == "NotForPaper.jar"),
            "a Paper server does not offer a mods folder it cannot load"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn browsing_starts_on_the_server_own_category() {
        assert_eq!(ContentKind::default_for("Paper"), ContentKind::Plugins);
        assert_eq!(ContentKind::default_for("Fabric"), ContentKind::Mods);
        assert_eq!(ContentKind::default_for("Vanilla"), ContentKind::DataPacks);
    }

    #[test]
    fn client_only_notices_say_nothing_is_installed_and_every_player_needs_it() {
        for kind in [ContentKind::Modpacks, ContentKind::Shaders] {
            let (title, body) = selection_notice(kind, content_source::ServerPart::ClientOnly)
                .expect("client-only notice");
            assert!(title.contains("not installed on this server"), "{title}");
            assert!(!body.contains("modpack has a server part"));
            assert!(
                body.contains("does not install")
                    && body.contains("Every player must install it in their own client."),
                "{body}"
            );
        }
        assert!(
            selection_notice(
                ContentKind::Modpacks,
                content_source::ServerPart::HasServerPart
            )
            .is_none(),
            "a modpack with a server part offers the install button instead of a notice"
        );
        assert!(
            selection_notice(ContentKind::Mods, content_source::ServerPart::HasServerPart)
                .is_none()
        );
    }
}
