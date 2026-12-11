//! The per-server "Mods & Plugins" tab.
//!
//! Search, one chosen file and its required dependencies all use the existing
//! Modrinth catalog and the existing guarded install job. Nothing here writes
//! into the server folder itself.

use std::path::Path;
use std::time::Duration;

use egui::{Align2, RichText};

use crate::app::{App, Async, CatalogUi};
use crate::catalog::{self, CatalogMode};
use crate::files::{self, InstallDestination};
use crate::icons::IconCache;
use crate::join;
use crate::minecraft::human_bytes;
use crate::mods::{self, InstalledFile, LoadFilter, Provider};
use crate::runtime::Status;
use crate::theme;

const CHANGE_RUNNING: &str = "Stop the server before changing plugins or mods.";
const CHANGE_BUSY: &str = "Wait for the background job to finish before changing files.";
const RESTART_WARNING: &str = "The server must restart before this mod loads.";

enum ModsAction {
    SetProvider(Provider),
    Search,
    Select(catalog::Project),
    ClearSelection,
    Install { overwrite: bool },
    Toggle { file: InstalledFile, enabled: bool },
    ConfirmEnable,
    CancelEnable,
    AskDelete(InstalledFile),
    ConfirmDelete,
    CancelDelete,
    OpenKeyPage,
}

impl App {
    pub fn mods_tab(&mut self, ui: &mut egui::Ui, id: &str) {
        let Some(cfg) = self.cfg.find(id).cloned() else {
            return;
        };
        let version = cfg.version.trim().to_string();
        let status = self.live_status_of(id);
        let busy = self.job_in_flight(id);
        let base = self.catalog_base.clone();
        let key = self.cfg.curseforge_api_key.clone();
        let root = cfg.dir.clone();
        let mut cat =
            std::mem::take(&mut self.server_ui.entry(id.to_string()).or_default().catalog);

        if version.is_empty() || CatalogMode::for_software(&cfg.software).is_none() {
            explain_unavailable(ui, &cfg.software, &version);
            self.server_ui.entry(id.to_string()).or_default().catalog = cat;
            return;
        }
        let mode = CatalogMode::for_software(&cfg.software).expect("checked above");
        let destination = mode.destination();
        cat.reset_for(mode, &version);

        poll_search(&mut cat, &base);
        launch_pending_search(&mut cat, &base);
        let row_activity = poll_row_requests(&mut cat);
        poll_candidate(&mut cat);
        poll_dependencies(&mut cat);
        ensure_candidate(&mut cat, mode, &version, &base);
        ensure_dependencies(&mut cat, &base);
        if !cat.installed_scanned {
            refresh_installed(&mut cat, &root, destination);
        }
        if cat.search.running()
            || !cat.row_requests.is_empty()
            || row_activity
            || cat.versions.running()
            || cat.dependencies_request.running()
        {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }

        let mut actions = Vec::new();
        let icons = &mut self.icons;
        render(
            ui,
            &mut cat,
            icons,
            mode,
            &version,
            destination,
            &root,
            status,
            busy,
            &key,
            &mut actions,
        );

        for action in actions {
            match action {
                ModsAction::SetProvider(provider) => cat.set_provider(provider),
                ModsAction::Search => start_search(&mut cat, mode, &version, &base),
                ModsAction::Select(project) => {
                    start_candidate(&mut cat, mode, &version, &base, project)
                }
                ModsAction::ClearSelection => clear_selection(&mut cat),
                ModsAction::Install { overwrite } => {
                    if let Some(request) = install_request(&cat, destination, overwrite) {
                        self.handle_catalog_install(id, request);
                        cat.installed_scanned = false;
                    }
                }
                ModsAction::Toggle { file, enabled } => {
                    if enabled && status.is_active() {
                        cat.pending_enable = Some(file.name);
                        ui.ctx().request_repaint();
                    } else if guard_change(self, ui, status, busy) {
                        match mods::set_enabled(&root, destination, &file, enabled) {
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
                        refresh_installed(&mut cat, &root, destination);
                    }
                }
                ModsAction::ConfirmEnable => {
                    let file = cat
                        .pending_enable
                        .as_deref()
                        .and_then(|name| cat.installed.iter().find(|file| file.name == name))
                        .cloned();
                    cat.pending_enable = None;
                    if let Some(file) = file {
                        if busy {
                            self.toast(CHANGE_BUSY, true);
                            ui.ctx().request_repaint();
                        } else {
                            match mods::set_enabled(&root, destination, &file, true) {
                                Ok(()) => {
                                    self.toast(format!("Enabled {}.", file.display_name()), false)
                                }
                                Err(error) => self.toast(error, true),
                            }
                            refresh_installed(&mut cat, &root, destination);
                        }
                    }
                }
                ModsAction::CancelEnable => cat.pending_enable = None,
                ModsAction::AskDelete(file) => cat.pending_delete = Some(file.name),
                ModsAction::CancelDelete => cat.pending_delete = None,
                ModsAction::ConfirmDelete => {
                    if guard_change(self, ui, status, busy) {
                        if let Some(file) = cat
                            .pending_delete
                            .as_deref()
                            .and_then(|name| cat.installed.iter().find(|file| file.name == name))
                        {
                            match mods::delete(&root, destination, file) {
                                Ok(()) => {
                                    self.toast(format!("Deleted {}.", file.display_name()), false)
                                }
                                Err(error) => self.toast(error, true),
                            }
                        }
                        cat.pending_delete = None;
                        refresh_installed(&mut cat, &root, destination);
                    }
                }
                ModsAction::OpenKeyPage => {
                    if let Err(error) = join::open_url(Provider::CurseForge.key_url()) {
                        self.toast(error, true);
                    }
                }
            }
        }
        self.server_ui.entry(id.to_string()).or_default().catalog = cat;
    }
}

fn guard_change(app: &mut App, ui: &egui::Ui, status: Status, busy: bool) -> bool {
    if status.is_active() {
        app.toast(CHANGE_RUNNING, true);
        ui.ctx().request_repaint();
        return false;
    }
    if busy {
        app.toast(CHANGE_BUSY, true);
        ui.ctx().request_repaint();
        return false;
    }
    true
}

fn explain_unavailable(ui: &mut egui::Ui, software: &str, version: &str) {
    ui.label(RichText::new("Mods & Plugins").size(15.0).strong());
    ui.add_space(4.0);
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        if version.is_empty() {
            ui.label(
                RichText::new(
                    "Set this server's Minecraft version in Settings before browsing plugins or mods. Crafthost will not offer a file that may not load.",
                )
                .size(12.0)
                .color(theme::TEXT),
            );
        } else {
            ui.label(
                RichText::new(format!(
                    "Crafthost manages plugins for Paper, Purpur, Pufferfish, Leaf and Spigot, and mods for Fabric, Quilt, Forge and NeoForge. This server is {software}. Folia needs Folia-only plugins and is not managed here yet."
                ))
                .size(12.0)
                .color(theme::TEXT),
            );
        }
    });
}

fn search_key(mode: CatalogMode, version: &str, query: &str) -> String {
    format!(
        "{}|{}|{}",
        mode.loader_label(),
        version,
        query.trim().to_ascii_lowercase()
    )
}

fn candidate_key(mode: CatalogMode, version: &str, slug: &str) -> (CatalogMode, String, String) {
    (mode, version.to_string(), slug.to_string())
}

fn row_key(mode: CatalogMode, version: &str, slug: &str) -> String {
    format!("{}|{}|{}", mode.loader_label(), version, slug)
}

/// Throws away a response that belongs to an older query. The owner may have
/// pressed Enter for a newer query while this one was still in flight.
fn poll_search(cat: &mut CatalogUi, base: &str) {
    let Some(result) = cat.search.take() else {
        return;
    };
    let Some((mode, version, query)) = cat.search_for.take() else {
        return;
    };
    if cat.search_pending.is_some() || query != cat.query.trim() {
        return;
    }
    match result {
        Ok(projects) => {
            if cat.search_cache.len() > 40 {
                cat.search_cache.clear();
            }
            cat.search_cache
                .insert(search_key(mode, &version, &query), projects.clone());
            cat.results = projects;
            cat.error = None;
            cat.searched = true;
            let projects = cat.results.clone();
            start_row_lookup(cat, base, mode, &version, &projects);
        }
        Err(error) => {
            cat.results.clear();
            cat.error = Some(error);
            cat.searched = true;
        }
    }
}

/// Starts the newest pending query, but only when no older request is still in
/// flight. A cached query is shown without a request.
fn launch_pending_search(cat: &mut CatalogUi, base: &str) {
    if cat.search.running() {
        return;
    }
    let Some((mode, version, query)) = cat.search_pending.take() else {
        return;
    };
    if let Some(cached) = cat.search_cache.get(&search_key(mode, &version, &query)) {
        cat.results = cached.clone();
        cat.error = None;
        cat.searched = true;
        cat.search_for = None;
        let projects = cat.results.clone();
        start_row_lookup(cat, base, mode, &version, &projects);
        return;
    }
    cat.search_for = Some((mode, version.clone(), query.clone()));
    let base = base.to_string();
    cat.search.spawn(move || {
        catalog::search(&base, &query, mode, &version).map_err(|error| format!("{error:#}"))
    });
}

/// Starts one request per search row that has no known file yet. Each row
/// finishes on its own, so a slow project cannot hide the versions of the
/// other rows. Results are cached by mode/version/slug, so a late response
/// can only fill the row it actually belongs to.
fn start_row_lookup(
    cat: &mut CatalogUi,
    base: &str,
    mode: CatalogMode,
    version: &str,
    projects: &[catalog::Project],
) {
    for project in projects {
        let key = row_key(mode, version, &project.slug);
        // A known file is reused. A previous failure is retried on a new search.
        if matches!(cat.row_cache.get(&key), Some(Ok(_))) {
            continue;
        }
        if cat.row_requests.contains_key(&key) {
            continue;
        }
        let base = base.to_string();
        let game_version = version.to_string();
        let project = project.clone();
        let request = Async::new();
        request.spawn(move || {
            let result = catalog::latest_candidate(&base, &project, mode, &game_version)
                .map_err(|error| format!("{error:#}"));
            Ok(catalog::RowCandidate {
                mode,
                game_version,
                slug: project.slug,
                result,
            })
        });
        cat.row_requests.insert(key, request);
    }
}

/// Applies every finished row request. Returns true when this frame changed
/// something, so the UI asks for another frame after the last thread finishes.
fn poll_row_requests(cat: &mut CatalogUi) -> bool {
    let finished: Vec<(String, Result<catalog::RowCandidate, String>)> = cat
        .row_requests
        .iter()
        .filter_map(|(key, request)| request.take().map(|result| (key.clone(), result)))
        .collect();
    if finished.is_empty() {
        return false;
    }
    for (key, result) in finished {
        cat.row_requests.remove(&key);
        match result {
            Ok(row) => apply_row(cat, row),
            Err(error) => {
                if cat.row_cache.len() > 240 {
                    cat.row_cache.clear();
                }
                cat.row_cache.insert(key.clone(), Err(error.clone()));
                let selected_key = cat.selected.as_ref().map(|project| {
                    row_key(
                        cat.mode.unwrap_or(CatalogMode::Plugins),
                        &cat.version,
                        &project.slug,
                    )
                });
                if selected_key.as_deref() == Some(key.as_str()) && cat.candidate.is_none() {
                    cat.version_error = Some(error);
                }
            }
        }
    }
    true
}

fn apply_row(cat: &mut CatalogUi, row: catalog::RowCandidate) {
    if cat.row_cache.len() > 240 {
        cat.row_cache.clear();
    }
    let key = row_key(row.mode, &row.game_version, &row.slug);
    cat.row_cache.insert(key, row.result.clone());
    let selected = cat
        .selected
        .as_ref()
        .is_some_and(|project| project.slug == row.slug);
    let same_server = cat.mode == Some(row.mode) && cat.version == row.game_version;
    if selected && same_server && cat.candidate.is_none() {
        match row.result {
            Ok(candidate) => {
                cat.candidate = Some(candidate);
                cat.version_error = None;
            }
            Err(error) => cat.version_error = Some(error),
        }
    }
}

fn poll_candidate(cat: &mut CatalogUi) {
    let Some(result) = cat.versions.take() else {
        return;
    };
    let expected = cat.selected.as_ref().map(|project| {
        candidate_key(
            cat.mode.unwrap_or(CatalogMode::Plugins),
            &cat.version,
            &project.slug,
        )
    });
    let Some(requested) = cat.candidate_for.take() else {
        return;
    };
    if Some(requested.clone()) != expected {
        return;
    }
    match result {
        Ok(candidate) if requested.2 == candidate.slug => {
            cat.candidate = Some(candidate);
            cat.version_error = None;
        }
        Ok(_) => {}
        Err(error) => {
            cat.candidate = None;
            cat.version_error = Some(error);
        }
    }
}

/// Keeps trying until the selected file's required dependencies are known.
/// A selection can change while an older lookup is still running; the older
/// result is thrown away and this starts the lookup for the new file.
fn ensure_dependencies(cat: &mut CatalogUi, base: &str) {
    let Some(candidate) = &cat.candidate else {
        return;
    };
    let mode = cat.mode.unwrap_or(CatalogMode::Plugins);
    let key = candidate_key(mode, &cat.version, &candidate.slug);
    if cat.dependencies_loaded_for.as_ref() == Some(&key) || cat.dependencies_request.running() {
        return;
    }
    if cat.dependencies_for.as_ref() == Some(&key) {
        // Our current lookup already ended without a usable result.
        return;
    }
    let base = base.to_string();
    let candidate = candidate.clone();
    let version = cat.version.clone();
    cat.dependencies.clear();
    cat.dependencies_error = None;
    cat.dependencies_for = Some(key);
    cat.dependencies_request
        .spawn(move || Ok(catalog::resolve_required(&base, &candidate, mode, &version)));
}

fn poll_dependencies(cat: &mut CatalogUi) {
    let Some(result) = cat.dependencies_request.take() else {
        return;
    };
    let Some(requested) = cat.dependencies_for.take() else {
        return;
    };
    let Some(selected) = &cat.selected else {
        return;
    };
    if requested.1 != cat.version || requested.2 != selected.slug {
        return;
    }
    match result {
        Ok(dependencies) => {
            cat.dependencies = dependencies;
            cat.dependencies_error = None;
            cat.dependencies_loaded_for = Some(requested);
        }
        Err(error) => {
            cat.dependencies.clear();
            cat.dependencies_error = Some(error);
            cat.dependencies_for = Some(requested);
        }
    }
}

fn start_search(cat: &mut CatalogUi, mode: CatalogMode, version: &str, base: &str) {
    let query = cat.query.trim().to_string();
    if query.is_empty() {
        cat.results.clear();
        cat.error = None;
        cat.searched = false;
        cat.search_pending = None;
        return;
    }
    let key = (mode, version.to_string(), query);
    if cat.search_pending.as_ref() == Some(&key)
        || (cat.search.running() && cat.search_for.as_ref() == Some(&key))
    {
        return;
    }
    // The old rows belong to the old query. Do not show them under the new
    // query while its request is in flight.
    cat.results.clear();
    cat.error = None;
    cat.searched = false;
    // This key supersedes any older in-flight search. The older response is
    // thrown away by poll_search, then this key starts.
    cat.search_pending = Some(key);
    launch_pending_search(cat, base);
}

fn start_candidate(
    cat: &mut CatalogUi,
    mode: CatalogMode,
    version: &str,
    base: &str,
    project: catalog::Project,
) {
    clear_selection(cat);
    cat.selected = Some(project.clone());
    if let Some(cached) = cat
        .row_cache
        .get(&row_key(mode, version, &project.slug))
        .cloned()
    {
        match cached {
            Ok(candidate) => cat.candidate = Some(candidate),
            Err(error) => cat.version_error = Some(error),
        }
        return;
    }
    ensure_candidate(cat, mode, version, base);
}

/// Starts the version lookup for the selected project when none is in flight.
/// A second Select can arrive while an older lookup is running: that result is
/// thrown away, and the next frame starts the lookup for the new project.
fn ensure_candidate(cat: &mut CatalogUi, mode: CatalogMode, version: &str, base: &str) {
    let Some(project) = cat.selected.clone() else {
        return;
    };
    if cat.candidate.is_some()
        || cat.version_error.is_some()
        || cat.candidate_for.is_some()
        || cat.versions.running()
        || cat
            .row_requests
            .contains_key(&row_key(mode, version, &project.slug))
    {
        return;
    }
    cat.candidate_for = Some(candidate_key(mode, version, &project.slug));
    let base = base.to_string();
    let version = version.to_string();
    cat.versions.spawn(move || {
        catalog::latest_candidate(&base, &project, mode, &version)
            .map_err(|error| format!("{error:#}"))
    });
}

fn clear_selection(cat: &mut CatalogUi) {
    cat.selected = None;
    cat.candidate = None;
    cat.version_error = None;
    cat.candidate_for = None;
    cat.dependencies.clear();
    cat.dependencies_error = None;
    cat.dependencies_for = None;
    cat.dependencies_loaded_for = None;
}

fn refresh_installed(cat: &mut CatalogUi, root: &Path, destination: InstallDestination) {
    match mods::scan(root, destination) {
        Ok(files) => {
            cat.installed = files;
            cat.installed_error = None;
        }
        Err(error) => {
            cat.installed.clear();
            cat.installed_error = Some(error);
        }
    }
    cat.installed_scanned = true;
    cat.pending_delete = None;
    cat.pending_enable = None;
}

fn install_request(
    cat: &CatalogUi,
    destination: InstallDestination,
    overwrite: bool,
) -> Option<catalog::InstallRequest> {
    let candidate = cat.candidate.as_ref()?;
    Some(
        candidate
            .request(destination, overwrite)
            .with_required(&cat.dependencies),
    )
}

#[allow(clippy::too_many_arguments)]
fn render(
    ui: &mut egui::Ui,
    cat: &mut CatalogUi,
    icons: &mut IconCache,
    mode: CatalogMode,
    version: &str,
    destination: InstallDestination,
    root: &Path,
    status: Status,
    busy: bool,
    curseforge_key: &str,
    actions: &mut Vec<ModsAction>,
) {
    ui.label(RichText::new("Mods & Plugins").size(15.0).strong());
    ui.horizontal_wrapped(|ui| {
        theme::chip(ui, &format!("Minecraft {version}"), theme::MUTED);
        theme::chip(ui, mode.loader_title(), theme::MUTED);
        theme::chip(ui, destination.folder(), theme::MUTED);
        if status.is_active() {
            theme::chip(ui, "server running", theme::AMBER);
        }
        if busy {
            theme::chip(ui, "folder busy", theme::AMBER);
        }
    });
    ui.label(
        RichText::new(format!(
            "Search {}s that match this server, then install the file Crafthost chooses. Only files for Minecraft {version} on {} are offered.",
            mode.noun(),
            mode.loader_title()
        ))
        .size(10.5)
        .color(theme::MUTED),
    );
    ui.add_space(4.0);

    ui.horizontal(|ui| {
        for provider in [Provider::Modrinth, Provider::CurseForge] {
            let selected = cat.provider == provider;
            if ui.selectable_label(selected, provider.label()).clicked() && !selected {
                actions.push(ModsAction::SetProvider(provider));
            }
        }
    });
    ui.add_space(2.0);
    if render_filter(ui, cat) {
        cat.pending_enable = None;
    }

    if cat.provider == Provider::CurseForge {
        render_curseforge(ui, curseforge_key, actions);
    } else {
        render_search(ui, cat, icons, mode, version, actions);
        render_selection(ui, cat, destination, root, status, busy, actions);
    }
    render_installed(ui, cat, status, busy, actions);
}

/// The live text filter for both current catalog results and installed files.
/// It starts no request; the Search Modrinth button still starts one.
fn render_filter(ui: &mut egui::Ui, cat: &mut CatalogUi) -> bool {
    let changed = theme::field(
        ui,
        "Filter mods",
        "Filter by name, slug or author",
        &mut cat.filter,
    )
    .changed();
    ui.add_space(2.0);
    changed
}

fn render_curseforge(ui: &mut egui::Ui, key: &str, actions: &mut Vec<ModsAction>) {
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new("CurseForge needs your own API key").size(13.0).strong());
        ui.label(
            RichText::new(
                "CurseForge does not allow an app to download its files with the app's own key. Each user must get a free key from their own CurseForge account. The key stays on this computer and is sent only to the CurseForge API.",
            )
            .size(11.0)
            .color(theme::TEXT),
        );
        ui.add_space(4.0);
        if key.trim().is_empty() {
            ui.label(
                RichText::new("Add the key in Crafthost settings, in the CurseForge card.")
                    .size(10.5)
                    .color(theme::MUTED),
            );
            if theme::primary_button(ui, "Get a free key").clicked() {
                actions.push(ModsAction::OpenKeyPage);
            }
        } else {
            ui.label(
                RichText::new(
                    "A key is saved on this computer. CurseForge search and install are not available in this build yet; Modrinth is ready now.",
                )
                .size(10.5)
                .color(theme::AMBER),
            );
            if theme::ghost_button(ui, "Open the CurseForge key page").clicked() {
                actions.push(ModsAction::OpenKeyPage);
            }
        }
    });
}

fn render_search(
    ui: &mut egui::Ui,
    cat: &mut CatalogUi,
    icons: &mut IconCache,
    mode: CatalogMode,
    version: &str,
    actions: &mut Vec<ModsAction>,
) {
    let field = theme::field(
        ui,
        "Modrinth search",
        &format!("Search {} by name", mode.heading()),
        &mut cat.query,
    );
    if field.changed() {
        cat.results.clear();
        cat.error = None;
        cat.searched = false;
        // A query typed after Enter was pressed replaces that pending search.
        cat.search_pending = None;
        clear_selection(cat);
    }
    ui.horizontal(|ui| {
        if !cat.search.running() && theme::primary_button(ui, "Search Modrinth").clicked() {
            actions.push(ModsAction::Search);
        }
        if (field.has_focus() || field.lost_focus())
            && ui.input(|input| input.key_pressed(egui::Key::Enter))
        {
            // This also works while an older search is still in flight. The
            // older response is discarded and this query starts next.
            actions.push(ModsAction::Search);
        }
        ui.label(
            RichText::new(
                "Results are cached in memory. Only this server's version and loader are searched.",
            )
            .size(10.5)
            .color(theme::MUTED),
        );
    });

    if cat.search.running() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(
                RichText::new("Searching Modrinth…")
                    .size(11.0)
                    .color(theme::MUTED),
            );
        });
    }
    if let Some(error) = &cat.error {
        ui.label(RichText::new(error).size(11.0).color(theme::RED));
    }
    let visible: Vec<&catalog::Project> = cat
        .results
        .iter()
        .filter(|project| {
            mods::matches_filter(
                &cat.filter,
                &project.title,
                &project.slug,
                &project.author,
                LoadFilter::All,
                true,
            )
        })
        .collect();
    if cat.searched && !cat.search.running() && cat.error.is_none() {
        if cat.results.is_empty() {
            ui.label(
                RichText::new("No projects matched that search for this server.")
                    .size(11.0)
                    .color(theme::MUTED),
            );
        } else if visible.is_empty() {
            ui.label(RichText::new("no matches").size(11.0).color(theme::MUTED));
        }
    }

    for project in visible {
        ui.add_space(3.0);
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let texture = icons.texture(ui.ctx(), &project.icon_url);
                match texture {
                    Some(texture) => {
                        ui.add(
                            egui::Image::new(&texture).fit_to_exact_size(egui::vec2(38.0, 38.0)),
                        );
                    }
                    None => {
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(38.0, 38.0), egui::Sense::hover());
                        ui.painter().rect_filled(rect, 8.0, theme::CARD_HOVER);
                        let initial = project
                            .title
                            .chars()
                            .next()
                            .unwrap_or('?')
                            .to_uppercase()
                            .to_string();
                        ui.painter().text(
                            rect.center(),
                            Align2::CENTER_CENTER,
                            initial,
                            egui::FontId::proportional(18.0),
                            theme::ACCENT,
                        );
                    }
                }
                ui.vertical(|ui| {
                    ui.label(RichText::new(&project.title).size(13.0).strong());
                    let author = if project.author.trim().is_empty() {
                        "unknown author".to_string()
                    } else {
                        project.author.clone()
                    };
                    ui.label(
                        RichText::new(format!(
                            "{author} · {} downloads",
                            project.downloads_label()
                        ))
                        .size(10.5)
                        .color(theme::MUTED),
                    );
                    if !project.description.is_empty() {
                        ui.label(
                            RichText::new(&project.description)
                                .size(10.5)
                                .color(theme::MUTED),
                        );
                    }
                    ui.horizontal(|ui| {
                        theme::chip(ui, &format!("Minecraft {version}"), theme::MUTED);
                        theme::chip(ui, mode.loader_title(), theme::MUTED);
                        match cat.row_cache.get(&row_key(mode, version, &project.slug)) {
                            Some(Ok(candidate)) => {
                                theme::chip(ui, &candidate.version, theme::BLUE);
                            }
                            Some(Err(_)) => {
                                theme::chip(ui, "file unavailable", theme::AMBER);
                            }
                            None => {
                                ui.label(
                                    RichText::new("file version…")
                                        .size(10.0)
                                        .color(theme::MUTED),
                                );
                            }
                        }
                    });
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::ghost_button(ui, &format!("Select {}", project.title)).clicked() {
                        actions.push(ModsAction::Select(project.clone()));
                    }
                });
            });
        });
    }
}

fn render_selection(
    ui: &mut egui::Ui,
    cat: &mut CatalogUi,
    destination: InstallDestination,
    root: &Path,
    status: Status,
    busy: bool,
    actions: &mut Vec<ModsAction>,
) {
    let Some(selected) = cat.selected.clone() else {
        return;
    };
    ui.add_space(6.0);
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Selected: {}", selected.title)).size(13.0).strong());
            if theme::ghost_button(ui, "Cancel selection").clicked() {
                actions.push(ModsAction::ClearSelection);
            }
        });
        let still_looking = (cat.versions.running()
            || cat.selected.as_ref().is_some_and(|project| {
                cat.row_requests.contains_key(&row_key(
                    cat.mode.unwrap_or(CatalogMode::Plugins),
                    &cat.version,
                    &project.slug,
                ))
            }))
            && cat.candidate.is_none()
            && cat.version_error.is_none();
        if still_looking {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new("Finding a compatible file…")
                        .size(11.0)
                        .color(theme::MUTED),
                );
            });
        }
        if let Some(error) = &cat.version_error {
            ui.label(RichText::new(error).size(11.0).color(theme::RED));
        }
        let Some(candidate) = cat.candidate.clone() else {
            return;
        };
        ui.label(
            RichText::new(format!(
                "File: {} · version {} · {}",
                candidate.file_name,
                candidate.version,
                human_bytes(candidate.size)
            ))
            .size(11.5)
            .color(theme::TEXT),
        );
        ui.label(
            RichText::new(format!(
                "Installs into {}/ with the file name Modrinth gives.",
                destination.folder()
            ))
            .size(10.5)
            .color(theme::MUTED),
        );

        let key = candidate_key(
            cat.mode.unwrap_or(CatalogMode::Plugins),
            &cat.version,
            &candidate.slug,
        );
        let deps_ready = cat.dependencies_loaded_for.as_ref() == Some(&key);
        let deps_failed = cat.dependencies_error.is_some();
        ui.add_space(4.0);
        if deps_failed {
            if let Some(error) = &cat.dependencies_error {
                ui.label(RichText::new(error).size(11.0).color(theme::RED));
            }
        } else if !deps_ready {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new("Checking required dependencies…")
                        .size(11.0)
                        .color(theme::MUTED),
                );
            });
        } else {
            if cat.dependencies.is_empty() {
                ui.label(
                    RichText::new("No required dependencies.")
                        .size(11.0)
                        .color(theme::MUTED),
                );
            } else {
                ui.label(RichText::new("Required dependencies").size(11.5).strong());
                for dependency in &cat.dependencies {
                    match &dependency.candidate {
                        Some(file) => {
                            ui.label(
                                RichText::new(format!(
                                    "• {} · {} ({})",
                                    dependency.title, file.version, file.file_name
                                ))
                                .size(10.5)
                                .color(theme::TEXT),
                            );
                        }
                        None => {
                            ui.label(
                                RichText::new(format!(
                                    "• {}: {}",
                                    dependency.title,
                                    dependency
                                        .error
                                        .clone()
                                        .unwrap_or_else(|| "no compatible file".to_string())
                                ))
                                .size(10.5)
                                .color(theme::RED),
                            );
                        }
                    }
                }
                ui.label(
                    RichText::new(
                        "Required dependencies are installed with this file. Optional dependencies are not installed automatically.",
                    )
                    .size(10.5)
                    .color(theme::MUTED),
                );
            }
        }

        if status.is_active() {
            ui.label(RichText::new(CHANGE_RUNNING).size(10.5).color(theme::AMBER));
        }
        if busy {
            ui.label(RichText::new(CHANGE_BUSY).size(10.5).color(theme::AMBER));
        }

        if deps_ready && !status.is_active() && !busy {
            let mut names = vec![candidate.file_name.clone()];
            names.extend(
                cat.dependencies
                    .iter()
                    .filter_map(|dependency| dependency.candidate.as_ref())
                    .map(|file| file.file_name.clone()),
            );
            let mut exists = false;
            let mut bad_target = None;
            for name in &names {
                match files::destination_relative(destination, name) {
                    Ok(relative) => {
                        let target = root.join(relative);
                        if target.exists() {
                            exists = true;
                            if !target.is_file() {
                                bad_target = Some(name.clone());
                            }
                        }
                    }
                    Err(error) => bad_target = Some(format!("{name}: {error}")),
                }
            }
            let missing: Vec<&str> = cat
                .dependencies
                .iter()
                .filter(|dependency| dependency.candidate.is_none())
                .map(|dependency| dependency.title.as_str())
                .collect();
            if !missing.is_empty() {
                ui.label(
                    RichText::new(format!(
                        "Install cannot continue until these required dependencies have a compatible file: {}.",
                        missing.join(", ")
                    ))
                    .size(11.0)
                    .color(theme::RED),
                );
            } else if let Some(name) = bad_target {
                ui.label(
                    RichText::new(format!("Cannot install {name} into this folder."))
                        .size(11.0)
                        .color(theme::RED),
                );
            } else {
                let extra = names.len().saturating_sub(1);
                let label = if exists {
                    if extra == 0 {
                        format!("Replace {}", candidate.file_name)
                    } else {
                        format!("Replace {} + {extra} required", candidate.file_name)
                    }
                } else if extra == 0 {
                    format!("Install {}", candidate.file_name)
                } else {
                    format!("Install {} + {extra} required", candidate.file_name)
                };
                if exists {
                    ui.label(
                        RichText::new("A file with this name already exists. Replace it?")
                            .size(10.5)
                            .color(theme::AMBER),
                    );
                }
                let clicked = if exists {
                    theme::danger_button(ui, &label)
                } else {
                    theme::primary_button(ui, &label)
                };
                if clicked.clicked() {
                    actions.push(ModsAction::Install { overwrite: exists });
                }
            }
        }
    });
}

fn render_installed(
    ui: &mut egui::Ui,
    cat: &mut CatalogUi,
    status: Status,
    busy: bool,
    actions: &mut Vec<ModsAction>,
) {
    // A warning belongs only to a live server. If it stopped while the row was
    // waiting, the next Enable can happen without asking again.
    if !status.is_active() || busy {
        cat.pending_enable = None;
    }
    let visible: Vec<InstalledFile> = cat
        .installed
        .iter()
        .filter(|file| {
            mods::matches_filter(
                &cat.filter,
                file.display_name(),
                &file.base_name,
                "",
                cat.load_filter,
                !file.disabled,
            )
        })
        .cloned()
        .collect();

    ui.add_space(10.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Installed").size(13.0).strong());
        let count = if visible.len() == 1 {
            "1 file".to_string()
        } else {
            format!("{} files", visible.len())
        };
        theme::chip(ui, &count, theme::MUTED);
        for filter in LoadFilter::ALL {
            if ui
                .selectable_label(cat.load_filter == filter, filter.label())
                .clicked()
                && cat.load_filter != filter
            {
                cat.load_filter = filter;
                cat.pending_enable = None;
            }
        }
    });
    if let Some(error) = &cat.installed_error {
        ui.label(RichText::new(error).size(11.0).color(theme::RED));
    }
    if let Some(name) = cat.pending_enable.as_deref() {
        let display = cat
            .installed
            .iter()
            .find(|file| file.name == name)
            .map(InstalledFile::display_name)
            .unwrap_or(name)
            .to_string();
        theme::inset().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(format!("Enable {display}?"))
                    .size(11.0)
                    .color(theme::TEXT),
            );
            ui.label(
                RichText::new(RESTART_WARNING)
                    .size(11.0)
                    .color(theme::AMBER),
            );
            ui.horizontal(|ui| {
                if theme::primary_button(ui, "Enable mod").clicked() {
                    actions.push(ModsAction::ConfirmEnable);
                }
                if theme::ghost_button(ui, "Cancel").clicked() {
                    actions.push(ModsAction::CancelEnable);
                }
            });
        });
    }
    if let Some(name) = &cat.pending_delete {
        let display = cat
            .installed
            .iter()
            .find(|file| &file.name == name)
            .map(InstalledFile::display_name)
            .unwrap_or(name);
        theme::inset().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(format!(
                    "Delete {display}? This removes the file from the server folder and cannot be undone."
                ))
                .size(11.0)
                .color(theme::AMBER),
            );
            ui.horizontal(|ui| {
                if theme::danger_button(ui, "Delete file").clicked() {
                    actions.push(ModsAction::ConfirmDelete);
                }
                if theme::ghost_button(ui, "Cancel").clicked() {
                    actions.push(ModsAction::CancelDelete);
                }
            });
        });
    }
    if cat.installed.is_empty() && cat.installed_error.is_none() {
        ui.label(
            RichText::new("No plugin or mod JARs in this folder yet.")
                .size(11.0)
                .color(theme::MUTED),
        );
        return;
    }
    if visible.is_empty() {
        if cat.installed_error.is_none() {
            ui.label(RichText::new("no matches").size(11.0).color(theme::MUTED));
        }
        return;
    }
    for file in &visible {
        theme::inset().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(file.display_name()).size(12.0).strong());
                installed_state(ui, file);
                ui.label(
                    RichText::new(human_bytes(file.size))
                        .size(10.5)
                        .color(theme::MUTED),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if busy {
                        ui.label(RichText::new("folder busy").size(10.0).color(theme::AMBER));
                    } else if status.is_active() {
                        if file.disabled {
                            if theme::ghost_button(ui, "Enable").clicked() {
                                actions.push(ModsAction::Toggle {
                                    file: file.clone(),
                                    enabled: true,
                                });
                            }
                        } else {
                            ui.label(
                                RichText::new("stop the server first")
                                    .size(10.0)
                                    .color(theme::AMBER),
                            );
                        }
                    } else {
                        if theme::ghost_button(ui, "Delete").clicked() {
                            actions.push(ModsAction::AskDelete(file.clone()));
                        }
                        let label = if file.disabled { "Enable" } else { "Disable" };
                        if theme::ghost_button(ui, label).clicked() {
                            actions.push(ModsAction::Toggle {
                                file: file.clone(),
                                enabled: file.disabled,
                            });
                        }
                    }
                });
            });
        });
    }
}

/// The one row-state treatment. A disabled file is present on disk but will
/// not load; it gets a quiet label instead of the enabled chip.
fn installed_state(ui: &mut egui::Ui, file: &InstalledFile) {
    if file.disabled {
        ui.label(
            RichText::new(file.state_label())
                .size(10.5)
                .color(theme::LABEL_MUTED),
        );
    } else {
        theme::chip(ui, file.state_label(), theme::ACCENT);
    }
}
