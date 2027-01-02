use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use egui::{Align, Layout, RichText};

use crate::audit::{self, AuditEntry};
use crate::backup::{self, ArchiveContext, BackupInfo, BackupRunOutcome, Reason, Retention};
use crate::catalog;
use crate::client_provision;
use crate::content_install::{self, InstallContentKind, InstallRecord};
use crate::content_source::{
    ContentKind, ProjectHit, ProjectVersion, ResolvedDependency, SearchPage, SearchRequest, Sort,
    TagData, VersionChoice,
};
use crate::files::{self, FilesState};
use crate::firewall;
use crate::installed;
use crate::java_cleanup;
use crate::java_runtime;
use crate::join;
use crate::loader::{self, LoaderCatalog, LoaderKey, ServerFlavor};
use crate::migration::{self, Assets, Software};
use crate::minecraft::{self, JavaInstall, Properties, VersionEntry};
use crate::model::{AppConfig, PlayitTunnel, ServerConfig, TunnelProvider};
use crate::multiworld::{self, WorldEnvironment, WorldSpec};
use crate::node::{
    self, BackupCreateRequest, BackupPruneRequest, BackupRestoreRequest, CleanupJavaRequest,
    InstallFileRequest, InstallJavaRequest, Node, NodeIdentity, StartRequest,
};
use crate::pack_host;
use crate::playit;
use crate::presets::{self, ServerPreset};
use crate::process_state;
use crate::runtime::{self, LogKind, Runtime, Status, StopOutcome};
use crate::schedule::{self, ServerSchedules};
use crate::software;
use crate::status::StatusError;

/// True when server.properties binds only a loopback address. Such a server
/// cannot be reached from another computer, so it needs no Windows Firewall
/// approval before Java starts.
fn server_binds_loopback(dir: &Path) -> bool {
    let bound = Properties::load(dir).get_or("server-ip", "");
    let bound = bound.trim().trim_matches(['[', ']']).to_ascii_lowercase();
    bound == "localhost" || bound == "::1" || bound.starts_with("127.")
}
use crate::test_join::JoinCheck;
use crate::theme;
use crate::tunnel;
use crate::update;
use crate::users::{self, Role, ServerAccess, ServerRole, ShareLevel, UserAccount, UserStore};
use crate::world_import::{self, WorldSource};

type JobWork = Box<dyn FnOnce(&mut dyn FnMut(f32, &str)) -> Result<(), String> + Send>;
type FirewallRemover = Arc<dyn Fn(&Path) -> Result<(), String> + Send + Sync>;
type DefenderChecker = Arc<dyn Fn(&Path) -> Result<bool, String> + Send + Sync>;
type DefenderAdder = Arc<dyn Fn(&Path) -> Result<(), String> + Send + Sync>;
type JoinOpener = Arc<dyn Fn(&join::LaunchPlan) -> Result<(), String> + Send + Sync>;
type JoinChildOpener = Arc<
    dyn Fn(&join::LaunchPlan, &Path) -> Result<(std::process::Child, PathBuf), String>
        + Send
        + Sync,
>;
type OfficialOpener = Arc<dyn Fn(&Path) -> Result<(), String> + Send + Sync>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Dashboard,
    Console,
    Players,
    Mods,
    Files,
    Backups,
    Tasks,
    Settings,
    Join,
}

#[derive(Clone)]
pub struct RestoreFailure {
    pub archive: String,
    pub detail: String,
}

#[derive(Clone)]
pub struct FirewallPrompt {
    pub server_id: String,
    pub java: String,
}

/// Non-fatal cleanup problems after a hard delete. Folder and config removal
/// are fatal and returned as `Err`; a firewall rule that could not be removed
/// is reported here because the files and app entry are already gone.
#[derive(Debug, Default)]
pub struct DeleteOutcome {
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorldCommandState {
    Queued,
    Sent,
    Created,
    /// The world was already on disk, so the setup goal is met without creating
    /// it again (and retrying it would only fail again).
    AlreadyPresent,
    Failed(String),
}

/// One `/mv create` request, tracked until Multiverse reports its outcome.
#[derive(Clone, Debug)]
pub struct WorldCommand {
    pub world: String,
    pub command: String,
    pub state: WorldCommandState,
    pub send_at: f64,
    pub sent_at: Option<f64>,
    /// Newest log sequence when the command was sent; only newer lines are read
    /// for this command's result.
    pub after_seq: u64,
    /// Command-scoped runtime buffer. `None` only for manually restored state.
    pub capture_id: Option<u64>,
}

const WORLD_CONFIRM_TIMEOUT: f64 = 300.0;
const WORLD_COMMAND_GAP: f64 = 1.5;

impl WorldCommand {
    fn queued(world: &str, command: String) -> Self {
        Self {
            world: world.to_string(),
            command,
            state: WorldCommandState::Queued,
            send_at: 0.0,
            sent_at: None,
            after_seq: 0,
            capture_id: None,
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(
            self.state,
            WorldCommandState::Queued | WorldCommandState::Sent
        )
    }
}

pub struct ServerUi {
    pub props: Properties,
    pub props_loaded: bool,
    pub port: u16,
    pub backups: Vec<BackupInfo>,
    pub backups_at: Option<Instant>,
    /// Set while a backup paused world saving on a running server. A watchdog
    /// resumes saving even if the completion is lost.
    pub saves_paused: Option<Instant>,
    pub restart_at: Option<f64>,
    pub confirm_restore: Option<PathBuf>,
    pub confirm_backup_delete: Option<PathBuf>,
    /// Settings being edited; committed to `AppConfig` only by Save runtime.
    pub draft: Option<ServerConfig>,
    /// Port the running process was launched with (from server.properties).
    pub started_port: Option<u16>,
    /// An automatic relaunch was already attempted for the current crash.
    pub auto_restarted: bool,
    /// One crash notification was already recorded for the current crash.
    pub crash_notified: bool,
    /// Cached jar metadata (path, modified, size, required Java) so neither
    /// Settings nor the header reopens the server zip every frame. A changed
    /// or newly dropped jar no longer matches and is re-read.
    pub required_java: Option<(PathBuf, Option<SystemTime>, u64, Option<u32>)>,
    /// Multiverse world requests, including their confirmed result.
    pub world_commands: Vec<WorldCommand>,
    /// Name typed into the Players-tab moderation actions.
    pub moderation_name: String,
    /// Safe prefix of the file tail already handled by "Load latest.log". The
    /// matcher scans the whole current tail for anchors, and a later load
    /// imports only lines the console does not already show (and, while live,
    /// only lines older than the live frontier). This is not simply the newest
    /// line seen: it stops before ambiguous repeated or in-flight lines so a
    /// line left to the live reader can still be recovered after a stop.
    /// Cleared only by the console's Clear action.
    pub loaded_log_tail: Vec<String>,
    /// Console sequence at the last "Load latest.log" click. When the current
    /// tail no longer overlaps the consumed prefix, live lines delivered up to
    /// this point may belong to the file that was rotated away, so they cannot
    /// anchor the new one. Also cleared by the console's Clear action.
    pub loaded_log_seq: Option<u64>,
    /// Last console replay sequence received from a remote node.
    pub remote_console_cursor: u64,
    /// Files-tab view state: current folder, cached listing and editor.
    pub files: FilesState,
    /// Modrinth discovery state for this server. Kept per server so switching
    /// tabs or servers does not throw away a search or a chosen file.
    pub catalog: CatalogUi,
    /// Disk and node values shown by the Settings tab. Refreshed outside the
    /// draw path, so the tab does not scan folders or query the node per frame.
    pub settings_cache: SettingsCache,
    /// Task waiting for a delete confirmation in the Tasks tab.
    pub confirm_task_delete: Option<u64>,
    /// Task waiting for a manual-run confirmation in the Tasks tab.
    pub confirm_task_run: Option<u64>,
}

/// Snapshot of the Settings tab inputs that need disk or node access.
#[derive(Default)]
pub struct SettingsCache {
    pub dir: Option<PathBuf>,
    pub jar: String,
    pub java_path: String,
    pub version: String,
    pub software: String,
    pub java_auto_download: Option<bool>,
    pub refreshed_at: Option<Instant>,
    pub runtime_info: Option<java_runtime::RuntimeInfo>,
    pub eula_ok: bool,
    pub pro_configs: Vec<(String, String)>,
    pub all_runtimes: Vec<(String, java_runtime::RuntimeInfo)>,
    pub shared_runtimes: Vec<java_runtime::RuntimeInfo>,
    pub unverified_cache: Vec<java_runtime::UnverifiedCache>,
}

impl Default for ServerUi {
    fn default() -> Self {
        Self {
            props: Properties::default(),
            props_loaded: false,
            port: 25565,
            backups: Vec::new(),
            backups_at: None,
            saves_paused: None,
            restart_at: None,
            confirm_restore: None,
            confirm_backup_delete: None,
            draft: None,
            started_port: None,
            auto_restarted: false,
            crash_notified: false,
            required_java: None,
            world_commands: Vec::new(),
            moderation_name: String::new(),
            loaded_log_tail: Vec::new(),
            loaded_log_seq: None,
            remote_console_cursor: 0,
            files: FilesState::default(),
            catalog: CatalogUi::default(),
            settings_cache: SettingsCache::default(),
            confirm_task_delete: None,
            confirm_task_run: None,
        }
    }
}

/// Per-server Modrinth catalog state. Network work runs on `Async` threads so
/// the frame loop never waits for Modrinth.
pub struct CatalogUi {
    pub provider: crate::mods::Provider,
    pub query: String,
    /// Text typed into the Mods tab filter. It narrows both the current catalog
    /// results and the installed list without starting a network search.
    pub filter: String,
    /// The installed-list load filter, combined with `filter`.
    pub load_filter: crate::mods::LoadFilter,
    /// File name whose Enable action is waiting for the restart warning.
    pub pending_enable: Option<String>,
    /// Search results already fetched for this exact server and query. The
    /// Modrinth rules ask clients to cache; repeated searches do not request
    /// the API again.
    pub search_cache: HashMap<String, Vec<catalog::Project>>,
    /// Required dependencies of the selected project, looked up before install.
    pub dependencies: Vec<catalog::ResolvedDependency>,
    pub dependencies_error: Option<String>,
    pub dependencies_request: Async<Vec<catalog::ResolvedDependency>>,
    pub dependencies_for: Option<(catalog::CatalogMode, String, String)>,
    pub dependencies_loaded_for: Option<(catalog::CatalogMode, String, String)>,
    /// The server software/version this state was last prepared for. Results
    /// are cleared when either changes.
    pub mode: Option<catalog::CatalogMode>,
    pub version: String,
    pub results: Vec<catalog::Project>,
    pub error: Option<String>,
    pub searched: bool,
    pub search: Async<Vec<catalog::Project>>,
    /// The mode/version/query a search belongs to, so a late result cannot
    /// appear under a different loader, Minecraft version or search text.
    pub search_for: Option<(catalog::CatalogMode, String, String)>,
    /// The newest query the owner asked for while an older search was still in
    /// flight. It starts when the older response is thrown away.
    pub search_pending: Option<(catalog::CatalogMode, String, String)>,
    /// Per-row file versions. The key is mode/version/slug, so an old lookup
    /// can only fill a row it actually belongs to.
    pub row_cache: HashMap<String, Result<catalog::Candidate, String>>,
    /// One request per row, keyed by mode/version/slug. A slow project cannot
    /// hold back the file version of the other rows.
    pub row_requests: HashMap<String, Async<catalog::RowCandidate>>,
    pub selected: Option<catalog::Project>,
    pub candidate: Option<catalog::Candidate>,
    pub version_error: Option<String>,
    pub candidate_for: Option<(catalog::CatalogMode, String, String)>,
    pub versions: Async<catalog::Candidate>,
    /// Direct children of mods/ or plugins/ as last scanned.
    pub installed: Vec<crate::mods::InstalledFile>,
    pub installed_error: Option<String>,
    pub installed_scanned: bool,
    /// File name waiting for the delete confirmation.
    pub pending_delete: Option<String>,
    /// The Modrinth browse tab. It is separate from the older one-shot search
    /// state above so a page can be browsed without starting the old flow.
    pub browse: BrowseUi,
}

/// Per-server browse state. Network work and the selected project's version
/// list live on `Async` threads; the frame never waits for Modrinth.
pub struct BrowseUi {
    /// `(server id, software, version)` this state was last prepared for.
    pub prepared_for: Option<(String, String, String)>,
    pub kind: ContentKind,
    pub query: String,
    pub sort: Sort,
    /// Empty means any game version. The server's own version is still shown
    /// and used for the nearest-build decision.
    pub game_version: Option<String>,
    pub loader: Option<String>,
    pub category: Option<String>,
    pub results: Vec<ProjectHit>,
    pub total: u64,
    /// Raw source offset for the next page. It advances by the requested
    /// limit, not by visible hits, so client-side filtering cannot make the
    /// same page load again forever.
    pub next_offset: usize,
    pub page: Async<SearchPage>,
    pub page_request: Option<SearchRequest>,
    pub error: Option<String>,
    /// The current results are the built-in curated list, not live Modrinth
    /// data, because the API could not be reached.
    pub fallback: bool,
    pub searched: bool,
    /// A query or filter changed and the debounced reload is due.
    pub dirty: bool,
    pub debounce_until: f64,
    pub tags: Async<TagData>,
    pub tags_data: Option<TagData>,
    pub tags_error: Option<String>,
    pub tags_key: Option<String>,
    pub detail: Option<BrowseDetail>,
    pub records: Vec<InstallRecord>,
    pub records_loaded: bool,
    pub records_error: Option<String>,
    pub show_installed: bool,
    pub serve: Option<ServePack>,
    /// Mirrors the app's LAN-sharing choice so the serve panel can show it.
    pub pack_lan: bool,
    /// Resource-pack ZIP names selected for the merged required pack, in the
    /// order shown in the installed list. The first name wins.
    pub selected_packs: Vec<String>,
    pub packs_loaded: bool,
    /// Result of checking each installed resource-pack ZIP, keyed by lower-case
    /// file name. Filled when the Installed list loads so bad packs are marked
    /// before the user clicks Serve.
    pub pack_checks: HashMap<String, Result<(), String>>,
    /// Installed-view rows, read from the content folders once and reused
    /// until an install, toggle, refresh or server change invalidates them.
    pub installed_rows: Vec<InstalledRow>,
    pub installed_rows_loaded: bool,
    /// Update hints for installed Modrinth content, keyed by file name.
    pub update_hints: HashMap<String, String>,
    /// Newest compatible build for an installed file when an update exists.
    pub update_choices: HashMap<String, VersionChoice>,
    pub update_check: Async<Vec<(String, String, Option<VersionChoice>)>>,
    pub update_check_key: Option<String>,
    /// File name whose delete confirmation is open in the Installed view.
    pub pending_delete: Option<String>,
    /// File name whose rename field is open in the Installed view.
    pub pending_rename: Option<String>,
    /// Text in the open rename field. It holds the base name without `.disabled`.
    pub rename_value: String,
    /// Error from the last rename attempt; the field stays open until fixed.
    pub rename_error: Option<String>,
    /// Give the rename field focus once when it opens.
    pub rename_focus: bool,
}

/// One row of the Mods-tab Installed view.
#[derive(Clone)]
pub struct InstalledRow {
    pub title: String,
    pub file_name: String,
    /// The real server-relative folder the file was read from.
    pub folder: String,
    /// The category that owns the folder. It is shown on every row.
    pub kind: ContentKind,
    pub size: u64,
    pub disabled: bool,
    pub jar: bool,
    pub record: Option<InstallRecord>,
}

pub struct BrowseDetail {
    pub project: ProjectHit,
    pub versions: Async<Vec<ProjectVersion>>,
    pub versions_data: Vec<ProjectVersion>,
    pub error: Option<String>,
    pub loaded: bool,
    /// Required dependencies resolved for the selected build.
    pub dependencies: Async<Vec<ResolvedDependency>>,
    pub dependencies_data: Vec<ResolvedDependency>,
    pub dependencies_for: Option<String>,
    pub dependencies_loaded_for: Option<String>,
    pub dependencies_error: Option<String>,
    pub include_dependencies: bool,
}

#[derive(Clone)]
pub struct ServePack {
    pub kind: ContentKind,
    pub file_name: String,
    /// The merged ZIP that the host serves. `None` for a data-pack details panel.
    pub path: Option<std::path::PathBuf>,
    pub url: String,
    pub require: bool,
    pub sha1: String,
    pub reason: String,
    pub files: Vec<String>,
    pub error: Option<String>,
}

impl Default for BrowseUi {
    fn default() -> Self {
        Self {
            prepared_for: None,
            kind: ContentKind::Mods,
            query: String::new(),
            sort: Sort::Relevance,
            game_version: None,
            loader: None,
            category: None,
            results: Vec::new(),
            total: 0,
            next_offset: 0,
            page: Async::new(),
            page_request: None,
            error: None,
            fallback: false,
            searched: false,
            dirty: true,
            debounce_until: 0.0,
            tags: Async::new(),
            tags_data: None,
            tags_error: None,
            tags_key: None,
            detail: None,
            records: Vec::new(),
            records_loaded: false,
            records_error: None,
            installed_rows: Vec::new(),
            installed_rows_loaded: false,
            show_installed: false,
            serve: None,
            pack_lan: false,
            selected_packs: Vec::new(),
            packs_loaded: false,
            pack_checks: HashMap::new(),
            update_hints: HashMap::new(),
            update_choices: HashMap::new(),
            update_check: Async::new(),
            update_check_key: None,
            pending_delete: None,
            pending_rename: None,
            rename_value: String::new(),
            rename_error: None,
            rename_focus: false,
        }
    }
}

impl BrowseUi {
    /// Resets only when the server software or version changed. A tab switch
    /// keeps the page, query and filters.
    pub fn prepare(&mut self, id: &str, software: &str, version: &str, now: f64) {
        let key = (id.to_string(), software.to_string(), version.to_string());
        if self.prepared_for.as_ref() == Some(&key) {
            return;
        }
        let available = ContentKind::available_for(software);
        // Start on the server's own content type. The owner never has to pick
        // a category before seeing the Installed list.
        self.kind = ContentKind::default_for(software);
        if !available.contains(&self.kind) {
            self.kind = available
                .first()
                .copied()
                .unwrap_or(ContentKind::ResourcePacks);
        }
        self.prepared_for = Some(key);
        self.game_version = self.server_version(version);
        self.loader = self.kind.default_loader(software);
        self.category = None;
        self.query.clear();
        self.sort = Sort::Relevance;
        self.results.clear();
        self.total = 0;
        self.next_offset = 0;
        self.error = None;
        self.fallback = false;
        self.searched = false;
        self.dirty = true;
        self.debounce_until = now;
        self.detail = None;
        self.show_installed = false;
        self.serve = None;
        self.selected_packs.clear();
        self.packs_loaded = false;
        self.pack_checks.clear();
        self.records_loaded = false;
        self.installed_rows.clear();
        self.installed_rows_loaded = false;
        self.update_hints.clear();
        self.update_choices.clear();
        self.update_check_key = None;
        self.update_check = Async::new();
        self.pending_delete = None;
        self.pending_rename = None;
        self.rename_value.clear();
        self.rename_error = None;
        self.rename_focus = false;
    }

    /// Drops the cached Installed-view rows after the content folders or the
    /// source records changed. The next Installed view reads the folders once.
    pub fn invalidate_installed_rows(&mut self) {
        self.installed_rows.clear();
        self.installed_rows_loaded = false;
    }

    /// Starts a new content category on the server's own version and loader.
    pub fn select_kind(&mut self, kind: ContentKind, software: &str, version: &str) {
        self.kind = kind;
        self.game_version = self.server_version(version);
        self.loader = kind.default_loader(software);
        self.category = None;
        self.detail = None;
        self.show_installed = false;
        self.serve = None;
        self.results.clear();
        self.total = 0;
        self.next_offset = 0;
        self.searched = false;
        self.fallback = false;
        self.error = None;
        self.dirty = true;
    }

    fn server_version(&self, version: &str) -> Option<String> {
        let version = version.trim();
        (!version.is_empty()).then(|| version.to_string())
    }
}

impl Default for CatalogUi {
    fn default() -> Self {
        Self {
            provider: crate::mods::Provider::Modrinth,
            query: String::new(),
            filter: String::new(),
            load_filter: crate::mods::LoadFilter::All,
            pending_enable: None,
            search_cache: HashMap::new(),
            dependencies: Vec::new(),
            dependencies_error: None,
            dependencies_request: Async::new(),
            dependencies_for: None,
            dependencies_loaded_for: None,
            mode: None,
            version: String::new(),
            results: Vec::new(),
            error: None,
            searched: false,
            search: Async::new(),
            search_for: None,
            search_pending: None,
            row_cache: HashMap::new(),
            row_requests: HashMap::new(),
            selected: None,
            candidate: None,
            version_error: None,
            candidate_for: None,
            versions: Async::new(),
            installed: Vec::new(),
            installed_error: None,
            installed_scanned: false,
            pending_delete: None,
            browse: BrowseUi::default(),
        }
    }
}

impl CatalogUi {
    /// Switches catalogs. Results from the other provider must never appear
    /// under the new name, so they are cleared.
    pub fn set_provider(&mut self, provider: crate::mods::Provider) {
        if self.provider == provider {
            return;
        }
        self.provider = provider;
        self.load_filter = crate::mods::LoadFilter::All;
        self.pending_enable = None;
        self.results.clear();
        self.error = None;
        self.searched = false;
        self.search_for = None;
        self.search_pending = None;
        self.selected = None;
        self.candidate = None;
        self.version_error = None;
        self.candidate_for = None;
        self.dependencies.clear();
        self.dependencies_error = None;
        self.dependencies_for = None;
        self.dependencies_loaded_for = None;
    }

    /// Resets the catalog when the server's loader/version changed. Keeping a
    /// stale Fabric result under a newly selected Forge server would be worse
    /// than losing the search.
    pub fn reset_for(&mut self, mode: catalog::CatalogMode, version: &str) {
        if self.mode == Some(mode) && self.version == version {
            return;
        }
        self.mode = Some(mode);
        self.version = version.to_string();
        self.filter.clear();
        self.load_filter = crate::mods::LoadFilter::All;
        self.pending_enable = None;
        self.results.clear();
        self.error = None;
        self.searched = false;
        self.search_for = None;
        self.search_pending = None;
        self.selected = None;
        self.candidate = None;
        self.version_error = None;
        self.candidate_for = None;
        self.dependencies.clear();
        self.dependencies_error = None;
        self.dependencies_for = None;
        self.dependencies_loaded_for = None;
        self.installed_scanned = false;
        self.pending_delete = None;
    }
}

#[derive(Clone)]
pub struct MigrationForm {
    pub target_version: String,
    pub software: Software,
    /// An imported Forge/Fabric/Quilt or unknown jar needs an explicit warning
    /// acknowledgement before its loader jar is replaced.
    pub acknowledge_loader: bool,
    /// A world saved by a newer Minecraft version needs an explicit warning
    /// acknowledgement before the switch can start.
    pub acknowledge_downgrade: bool,
    /// Scanned when the dialog opens, so rendering the dialog does not walk
    /// every playerdata folder on each frame.
    pub assets: Option<Assets>,
    /// Target versions that the chosen software officially publishes.
    /// Vanilla uses the Mojang release list; the other targets use their
    /// official loader/Fill catalogs. Empty while the list is loading.
    pub versions: Vec<String>,
    pub versions_error: Option<String>,
}

impl Default for MigrationForm {
    fn default() -> Self {
        Self {
            target_version: String::new(),
            software: Software::Vanilla,
            acknowledge_loader: false,
            acknowledge_downgrade: false,
            assets: None,
            versions: Vec::new(),
            versions_error: None,
        }
    }
}

#[derive(Clone)]
pub struct MultiworldForm {
    pub name: String,
    pub environment: WorldEnvironment,
    pub worlds: Vec<WorldSpec>,
}

impl Default for MultiworldForm {
    fn default() -> Self {
        Self {
            name: String::new(),
            environment: WorldEnvironment::Normal,
            worlds: Vec::new(),
        }
    }
}

/// Where the test client comes from. Crafthost's own provisioned client is
/// the default so Test join does not depend on another launcher's setup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JoinSource {
    #[default]
    Crafthost,
    Custom,
    Launcher,
    /// A launcher found on this computer (Lunar, NoRisk, OneClient, ...). Its
    /// own executable owns the account and the Minecraft version.
    Installed,
}

#[derive(Debug)]
pub enum ProvisionEvent {
    Progress {
        fraction: f32,
        step: String,
    },
    /// The instance folder travels with the finished download so the launch
    /// uses the exact folder provisioning wrote, not a second path resolution.
    Ready {
        provisioned: Box<client_provision::Provisioned>,
        dir: PathBuf,
    },
    Failed(String),
}

/// Progress and errors for the download/provision steps shown in the join
/// dialog. The same card keeps the last error until a retry starts.
pub struct ProvisionJob {
    pub running: bool,
    pub version: String,
    pub step: String,
    pub fraction: f32,
    pub error: Option<String>,
    pub cancel: Arc<AtomicBool>,
    pub receiver: Option<std::sync::mpsc::Receiver<ProvisionEvent>>,
    /// Test join asked for this download, so a successful provision launches
    /// the client immediately instead of asking for a second click.
    pub launch_when_ready: bool,
}

impl Default for ProvisionJob {
    fn default() -> Self {
        Self {
            running: false,
            version: String::new(),
            step: String::new(),
            fraction: 0.0,
            error: None,
            cancel: Arc::new(AtomicBool::new(false)),
            receiver: None,
            launch_when_ready: false,
        }
    }
}

impl ProvisionJob {
    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

/// A client process Crafthost started for a test. Keeping the handle lets the
/// app reap it, stop it on cancel, and kill it when Crafthost closes.
pub struct TestClient {
    pub child: std::process::Child,
    pub log: PathBuf,
    pub label: String,
    pub version: String,
}

pub struct JoinForm {
    pub open: bool,
    pub server: Option<String>,
    pub detection: join::Detection,
    /// Launchers found on this computer. Loaded from the cache at startup, then
    /// refreshed on a background thread when Test join opens.
    pub installed: Vec<installed::InstalledClient>,
    pub installed_scan: Async<Vec<installed::InstalledClient>>,
    pub installed_error: Option<String>,
    pub selected_installed: Option<String>,
    /// A link launch has no child handle. This short-lived marker still makes a
    /// second click say that the client was just started.
    pub installed_launch: Option<(String, f64)>,
    pub installed_icons: crate::icons::IconCache,
    pub selected_client: usize,
    pub selected_instance: String,
    /// Which client Test join uses. `Launcher` keeps the existing Prism/MultiMC
    /// flow; `Custom` is the executable configured in Crafthost settings.
    pub source: JoinSource,
    /// True while the source was chosen by Crafthost from the server and
    /// detected clients. A manual choice clears it, so a later scan for another
    /// online-mode server does not override what the owner picked.
    pub source_auto: bool,
    /// Minecraft version for Crafthost's provisioned client. Chosen from the
    /// server's own version catalog, never from another launcher's installs.
    pub version: String,
    /// The version the server itself runs. It is kept in the picker even when
    /// the catalog filters snapshots or pre-releases out.
    pub pinned_version: String,
    pub versions: Vec<String>,
    pub job: ProvisionJob,
    /// Persistent description of the last launch: what was actually tested.
    pub launched: Option<String>,
    pub client: Option<TestClient>,
    /// A started server is still coming online; open the client once it is
    /// actually accepting connections.
    pub pending: bool,
    pub pending_since: f64,
    pub pending_until: f64,
    pub error: Option<String>,
    /// One owner for the status-check target, in-flight request and result.
    pub check: JoinCheck,
}

impl Default for JoinForm {
    fn default() -> Self {
        Self {
            open: false,
            server: None,
            detection: join::Detection::default(),
            installed: Vec::new(),
            installed_scan: Async::new(),
            installed_error: None,
            selected_installed: None,
            installed_launch: None,
            installed_icons: crate::icons::IconCache::default(),
            selected_client: 0,
            selected_instance: String::new(),
            source: JoinSource::Crafthost,
            source_auto: false,
            version: String::new(),
            pinned_version: String::new(),
            versions: Vec::new(),
            job: ProvisionJob::default(),
            launched: None,
            client: None,
            pending: false,
            pending_since: 0.0,
            pending_until: 0.0,
            error: None,
            check: JoinCheck::default(),
        }
    }
}

/// What a successful direct creation produced. `created_dir` is measured by
/// the worker itself, immediately before it creates the folder, so rollback
/// knows whether the folder belonged to the user or to this attempt.
#[derive(Clone)]
pub struct CreatedServer {
    pub config: ServerConfig,
    pub created_dir: bool,
}

#[derive(Clone)]
pub struct PendingNewServer {
    pub label: String,
    pub flavor: ServerFlavor,
    pub progress: Arc<Mutex<JobProgress>>,
    pub cancel: Arc<AtomicBool>,
    /// Loaders/proxies are assembled in a sibling staging folder and renamed
    /// into place; direct Vanilla/Paper creation writes into the chosen folder.
    pub staged: bool,
}

/// Everything the direct (Vanilla/Paper) creation worker needs. The form owns
/// the values, so the worker can keep preparing after the dialog has been
/// redrawn, without borrowing `self`.
pub(crate) struct DirectCreateRequest {
    pub config: ServerConfig,
    /// Mojang metadata for Vanilla; `None` for Paper.
    pub entry: Option<VersionEntry>,
    pub paper: bool,
    pub geyser_port: Option<u16>,
    pub experimental: bool,
    pub accept_eula: bool,
    pub preset: Option<ServerPreset>,
    pub port: u16,
    pub players: u32,
    pub motd: String,
    pub world: String,
    pub import_world: Option<WorldSource>,
    pub whitelist_player: Option<String>,
    pub auto_start: bool,
}

/// State for the managed-Java download dialog. The token is shared with the
/// background job so Cancel is effective while the archive is downloading or
/// being unpacked; no half-written runtime is ever registered.
pub struct JavaSetupState {
    pub open: bool,
    pub major: u32,
    /// The server this download will be copied into. `None` downloads only to
    /// the shared cache, used while preparing a server that does not exist yet.
    pub server_id: Option<String>,
    pub cancel: Arc<AtomicBool>,
    pub error: Option<String>,
    pub done: bool,
    pub installed: Option<PathBuf>,
}

/// A picked server icon that is cropped but not written yet. It belongs to one
/// server, so switching servers cannot save it into the wrong folder.
pub struct ServerIconDraft {
    pub server_id: String,
    pub png: Vec<u8>,
    pub texture: egui::TextureHandle,
}

/// One in-flight app update download. The thread owns the HTTP request; the
/// UI only reads progress and can set the shared cancellation bit.
pub struct UpdateDownload {
    pub manifest: update::UpdateManifest,
    pub progress: Arc<Mutex<JobProgress>>,
    pub cancel: Arc<AtomicBool>,
}

/// Session state for the once-per-version Java cleanup and its last visible
/// report. The report is saved beside the config so it survives a restart.
#[derive(Default)]
pub struct JavaCleanupUi {
    pub pending_auto: bool,
    /// The user pressed Clean up now while the Minecraft catalog was still
    /// loading. The cleanup starts as manual after the catalog resolves.
    pub pending_manual: bool,
    pub running: Async<crate::java_cleanup::CleanupReport>,
    pub report: Option<crate::java_cleanup::CleanupReport>,
}

impl JavaCleanupUi {
    pub fn is_running(&self) -> bool {
        self.running.running()
    }

    pub fn is_pending(&self) -> bool {
        self.pending_auto || self.pending_manual
    }
}

/// The startup windows. They are armed only by `App::new`, so an explicit
/// config (the UI tests) starts without them unless a test asks for them.
#[derive(Default)]
pub struct StartupUi {
    pub terms_open: bool,
    /// True when the running version differs from the stored one, so this run
    /// shows the compiled release notes once.
    pub whats_new_open: bool,
    /// Test seam: the next startup dialog panics before it draws. The caller
    /// catches that panic and continues with the server UI. Release builds do
    /// not contain this field.
    #[cfg(debug_assertions)]
    pub fail_build: bool,
}

/// Window state for local accounts, server sharing, sign-in and the audit
/// table. Forms stay in memory until their action succeeds.
#[derive(Default)]
pub struct UsersUi {
    pub open: bool,
    pub audit_open: bool,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub new_username: String,
    pub new_password: String,
    pub new_role: Role,
    pub confirm_delete: Option<String>,
    pub rename_for: Option<String>,
    pub rename_value: String,
    pub password_for: Option<String>,
    pub password_value: String,
    pub own_password: String,
    pub own_password_confirm: String,
    pub share_server: Option<String>,
    pub share_user: Option<String>,
    pub share_level: ShareLevel,
    pub transfer_user: Option<String>,
    pub confirm_transfer: Option<String>,
    pub member_server: Option<String>,
    pub member_invite_name: String,
    pub member_invite_role: ServerRole,
    pub member_invite_minutes: i64,
    pub member_invite_result: Option<String>,
    pub confirm_member_role: Option<(String, String, ServerRole)>,
    pub confirm_member_remove: Option<(String, String)>,
    pub accept_code: String,
    pub login_username: String,
    pub login_password: String,
    pub login_error: Option<String>,
    pub lock_password: String,
    pub lock_error: Option<String>,
    pub audit_entries: Vec<AuditEntry>,
    pub audit_loaded: bool,
    /// Bumped whenever the loaded entries change, so the audit view cache can
    /// be reused across frames.
    pub audit_revision: u64,
    pub audit_user: String,
    pub audit_action: String,
    pub audit_range: audit::TimeRange,
    pub audit_cache: AuditViewCache,
}

/// One audit row with its display strings built once instead of once per frame.
#[derive(Clone)]
pub struct AuditRowView {
    pub entry: AuditEntry,
    pub time_label: String,
    pub action_label: String,
}

/// Derived audit dialog data: the filter choices and the filtered, formatted
/// rows. It is rebuilt only when the entries, a filter, the minute bucket or
/// the log revision changes.
#[derive(Default)]
pub struct AuditViewCache {
    pub revision: u64,
    pub minute: i64,
    pub filter_user: String,
    pub filter_action: String,
    pub range: audit::TimeRange,
    pub users: Vec<String>,
    pub actions: Vec<String>,
    pub rows: Vec<AuditRowView>,
    /// Counts cache builds; used by the cache test.
    pub builds: u64,
}

impl AuditViewCache {
    pub fn refresh(
        &mut self,
        entries: &[AuditEntry],
        revision: u64,
        filter_user: &str,
        filter_action: &str,
        range: audit::TimeRange,
        now: i64,
    ) {
        let minute = now.div_euclid(60);
        if self.builds > 0
            && self.revision == revision
            && self.minute == minute
            && self.filter_user == filter_user
            && self.filter_action == filter_action
            && self.range == range
        {
            return;
        }
        self.revision = revision;
        self.minute = minute;
        self.filter_user = filter_user.to_string();
        self.filter_action = filter_action.to_string();
        self.range = range;
        self.users = entries
            .iter()
            .map(|entry| entry.actor.clone())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        self.actions = entries
            .iter()
            .map(|entry| entry.action.clone())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        self.actions.sort_by(|left, right| {
            audit::action_label(left)
                .cmp(audit::action_label(right))
                .then_with(|| left.cmp(right))
        });
        self.rows = audit::filter_entries(entries, filter_user, filter_action, range, now)
            .into_iter()
            .map(|entry| AuditRowView {
                time_label: entry.time_label(),
                action_label: audit::action_label(&entry.action).to_string(),
                entry,
            })
            .collect();
        self.builds = self.builds.saturating_add(1);
    }
}

/// Session state for the updater. Persisted user intent (skip/last success)
/// lives in update-state.json, not in the server config.
pub struct UpdateUi {
    pub check: Async<update::UpdateCheck>,
    pub check_was_manual: bool,
    /// Channel of the running check. A result from another channel is dropped
    /// and checked again, so a channel switch never shows a stale offer.
    pub check_channel: Option<update::Channel>,
    /// Selected update channel, saved in update-state.json.
    pub channel: update::Channel,
    pub checked: bool,
    pub auto_check_pending: bool,
    pub found: Option<update::UpdateManifest>,
    /// Newest manifest from the last successful check, even when this install
    /// is already current. The settings read version and download links for
    /// the other systems from it.
    pub latest_manifest: Option<update::UpdateManifest>,
    pub ready: Option<PathBuf>,
    pub ready_manifest: Option<update::UpdateManifest>,
    pub download: Option<UpdateDownload>,
    pub error: Option<String>,
    pub error_title: String,
    pub skipped: String,
    pub last_success: String,
    pub notice: Option<String>,
    pub notified_version: String,
    pub pending_on_exit: bool,
    /// Set only after a mandatory download failed and the user chose to keep
    /// working. It lasts for this session; the next launch blocks again.
    pub mandatory_continue: bool,
    /// True while a mandatory update is being downloaded and installed without
    /// blocking the rest of the window. The app blocks only after a failure.
    pub mandatory_auto: bool,
    /// Set before one automatic mandatory install attempt, so a failed helper
    /// does not launch again on every frame.
    pub mandatory_install_attempted: bool,
    /// Version whose verified file a portable copy has downloaded and marked
    /// done. A portable copy never replaces itself.
    pub portable_done: String,
    /// Next automatic background check. Startup runs its own check first.
    pub background_check_at: Option<Instant>,
    /// Android package installer progress while an APK install is running.
    pub install_progress: Option<UpdateInstallUi>,
    /// Last Android install state and message already handled, so a failure
    /// message is processed once instead of on every frame.
    pub install_status_key: String,
    /// Test seam for installed versus portable. Production reads the running
    /// executable and PATH.
    pub install_method_override: Option<update::InstallMethod>,
    /// Last error from moving the installation between installed and portable.
    pub install_move_error: Option<String>,
    /// The app-level settings window owns Crafthost's own updates. The global
    /// top bar opens it on every screen, never a server's Settings tab.
    pub settings_open: bool,
}

/// Minimum gap between automatic checks while the app stays open. Startup
/// always checks once before this timer starts.
const BACKGROUND_UPDATE_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

impl Default for UpdateUi {
    fn default() -> Self {
        let preferences = update::load_preferences();
        Self {
            check: Async::new(),
            check_was_manual: false,
            check_channel: None,
            channel: preferences.channel,
            checked: false,
            auto_check_pending: false,
            found: None,
            latest_manifest: None,
            ready: None,
            ready_manifest: None,
            download: None,
            error: None,
            error_title: String::new(),
            skipped: preferences.skipped_version,
            last_success: preferences.last_success_version,
            notice: None,
            notified_version: String::new(),
            pending_on_exit: false,
            mandatory_continue: false,
            mandatory_auto: false,
            mandatory_install_attempted: false,
            portable_done: preferences.portable_done_version,
            background_check_at: None,
            install_progress: None,
            install_status_key: String::new(),
            install_method_override: None,
            install_move_error: None,
            settings_open: false,
        }
    }
}

/// Progress shown while Android prepares and installs an update APK.
#[derive(Clone, Debug, PartialEq)]
pub struct UpdateInstallUi {
    pub fraction: f32,
    pub message: String,
}

/// A tunnel SSH launch running off the UI thread. Keeping the
/// cancellation bit here means Disable/Stop can drop a relay that finishes its
/// launch later, instead of leaking a public child process.
pub struct PendingTunnel {
    pub result: Arc<Mutex<Option<Result<tunnel::Tunnel, String>>>>,
    pub cancelled: Arc<AtomicBool>,
}

/// A playit tunnel creation running off the UI thread. It uses the shared
/// playit agent but owns its own cancellation because a server can be stopped
/// while playit is still creating the tunnel or waiting for an address.
pub struct PendingPlayit {
    pub result: Arc<Mutex<Option<Result<playit::ServerTunnels, String>>>>,
    pub cancelled: Arc<AtomicBool>,
}

impl Default for JavaSetupState {
    fn default() -> Self {
        Self {
            open: false,
            major: 25,
            server_id: None,
            cancel: Arc::new(AtomicBool::new(false)),
            error: None,
            done: false,
            installed: None,
        }
    }
}

#[derive(Clone)]
pub struct NewServerForm {
    pub open: bool,
    pub name: String,
    pub dir: String,
    pub version: String,
    pub server_type: ServerFlavor,
    /// Proxy releases are not Minecraft versions. Velocity/BungeeCord use this
    /// separate selection so the Minecraft catalog stays untouched.
    pub proxy_version: String,
    /// Show Mojang snapshots and pre-releases in the version picker. Off by
    /// default; stable releases remain the recommended path.
    pub experimental: bool,
    /// Install Geyser so Bedrock clients can join. Only offered for platforms
    /// that can load a plugin from `plugins/`.
    pub geyser: bool,
    pub bedrock_port: u16,
    /// Selected build from the live Fabric/Quilt/Forge/NeoForge metadata.
    pub loader_version: String,
    /// A loader creation job is running. The form stays open and cannot be
    /// submitted again until the staged install succeeds or fails.
    pub pending: Option<PendingNewServer>,
    /// Persistent, plain-English reason the last Create click could not
    /// proceed or the creation failed. Shown inside the dialog (not only as a
    /// transient toast) until the next attempt or Dismiss.
    pub error: Option<String>,
    /// Chosen in the New Server dialog and written to server.properties when
    /// the folder is created. None means Minecraft defaults; no file is written.
    pub preset: Option<ServerPreset>,
    pub ram: u32,
    pub ram_auto: bool,
    /// Player count drives the recommended memory and max-players default.
    pub players: u32,
    /// Empty means derive the MOTD and world name from the server name.
    pub motd: String,
    pub world: String,
    pub port: u16,
    /// Cached preflight for the port as `(port, busy, owner)`; checked again
    /// when Create is pressed so a port that becomes busy while the dialog is
    /// open is still refused.
    pub port_checked: Option<(u16, bool, Option<String>)>,
    /// False once the user types a port; auto mode may pick a different free
    /// port at creation instead of failing on the next example server.
    pub port_auto: bool,
    /// Explains a port that automatic selection replaced because it was busy.
    pub port_note: Option<String>,
    pub invite_friends: bool,
    pub invite_provider: TunnelProvider,
    pub invite_playit_tunnel: PlayitTunnel,
    pub invite_fallback: bool,
    /// Keep the free Java/raw primary and add a plan-checked raw UDP tunnel for
    /// Geyser's Bedrock listener.
    pub invite_playit_bedrock: bool,
    pub start_after_create: bool,
    pub accept_eula: bool,
    /// Guide-selected access. `None` leaves `server.properties` untouched.
    pub online_mode: Option<bool>,
    /// Guide-selected whitelist. It is written without requiring player names.
    pub apply_whitelist: bool,
    /// Guide-selected Pro Mode, applied after the server is registered.
    pub apply_pro_mode: bool,
    /// A single-player world that will be copied into the new server.
    pub import_world: Option<WorldSource>,
    /// Loader and version detected from a picked `.mrpack` file. This is the
    /// import preparation: Create server sets up this loader and version.
    pub mrpack_preview: Option<crate::mrpack::PackPreview>,
    /// The picked `.mrpack` path that Create server installs after the server
    /// and its loader are ready.
    pub mrpack_path: Option<PathBuf>,
    /// Turn the whitelist on for this imported world.
    pub whitelist: bool,
    /// One player name to add when the whitelist is on.
    pub whitelist_player: String,
}

impl Default for NewServerForm {
    fn default() -> Self {
        Self {
            open: false,
            name: "My Minecraft server".to_string(),
            dir: String::new(),
            version: String::new(),
            server_type: ServerFlavor::Vanilla,
            proxy_version: String::new(),
            experimental: false,
            geyser: false,
            bedrock_port: 19132,
            loader_version: String::new(),
            pending: None,
            error: None,
            preset: None,
            ram: 4096,
            ram_auto: true,
            players: 20,
            motd: String::new(),
            world: String::new(),
            port: 25565,
            port_checked: None,
            port_auto: true,
            port_note: None,
            invite_friends: false,
            invite_provider: if tunnel::playit_supported() {
                TunnelProvider::Playit
            } else {
                TunnelProvider::Pinggy
            },
            invite_playit_tunnel: PlayitTunnel::Auto,
            invite_fallback: false,
            invite_playit_bedrock: false,
            start_after_create: true,
            accept_eula: true,
            online_mode: None,
            apply_whitelist: false,
            apply_pro_mode: false,
            import_world: None,
            mrpack_preview: None,
            mrpack_path: None,
            whitelist: false,
            whitelist_player: String::new(),
        }
    }
}

/// Worlds found in one picked folder or zip, waiting for a plain choice.
pub struct ImportPickUi {
    pub path: PathBuf,
    pub worlds: Vec<WorldSource>,
    pub selected: usize,
}

pub struct Toast {
    pub text: String,
    pub error: bool,
    pub until: f64,
}

/// One background result slot, polled from the UI thread.
pub struct Async<T> {
    slot: Arc<Mutex<Option<Result<T, String>>>>,
    running: Arc<AtomicBool>,
}

impl<T> Clone for Async<T> {
    fn clone(&self) -> Self {
        Self {
            slot: self.slot.clone(),
            running: self.running.clone(),
        }
    }
}

impl<T: Send + 'static> Async<T> {
    pub fn new() -> Self {
        Self {
            slot: Arc::new(Mutex::new(None)),
            running: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn spawn(&self, task: impl FnOnce() -> Result<T, String> + Send + 'static) {
        if self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        // Starting a new request must invalidate a completed-but-unconsumed
        // result from the previous one. Otherwise a result arriving between
        // the frame's poll and a new Search click could be applied under the
        // new query.
        if let Ok(mut guard) = self.slot.lock() {
            *guard = None;
        }
        let slot = self.slot.clone();
        let running = self.running.clone();
        std::thread::spawn(move || {
            // A panic in a request thread used to skip the `running` reset, so
            // the dialog waited on a spinner forever with Create disabled and
            // no error or retry. Convert it into a normal, visible failure.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(task))
                .unwrap_or_else(|payload| {
                    Err(format!(
                        "the request stopped unexpectedly: {}",
                        panic_detail(payload)
                    ))
                });
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(result);
            }
            running.store(false, Ordering::SeqCst);
        });
    }

    pub fn running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn take(&self) -> Option<Result<T, String>> {
        self.slot.lock().ok().and_then(|mut g| g.take())
    }
}

impl<T: Send + 'static> Default for Async<T> {
    fn default() -> Self {
        Self::new()
    }
}

pub struct JobProgress {
    pub fraction: f32,
    pub message: String,
    pub done: bool,
    pub error: Option<String>,
}

#[derive(Clone)]
pub enum JobKind {
    ServerDownload {
        server_id: String,
        version: String,
        /// `Vanilla` or `Paper`; chooses the download source and the saved jar
        /// launch kind.
        software: String,
        /// True only for the download that finishes creating a new server. A
        /// failure removes that half-created server instead of leaving an empty
        /// folder and config behind.
        initial: bool,
        /// Present for an initial creation download so the UI can cancel it and
        /// remove the half-created folder.
        cancel: Option<Arc<AtomicBool>>,
        /// True when this initial attempt created the server folder. False for
        /// a user-chosen pre-existing empty folder, which must survive cleanup.
        created_dir: bool,
        /// Install Geyser into plugins/ after the primary jar is verified.
        geyser_port: Option<u16>,
    },
    InstallFile {
        server_id: String,
        relative: PathBuf,
        source: PathBuf,
    },
    /// A downloaded Modrinth project and its required files. The source is
    /// temporary and is removed by the job; `relatives` are the final
    /// server-relative destinations, one per installed file.
    CatalogInstall {
        server_id: String,
        relatives: Vec<PathBuf>,
        project: String,
        /// Cancels the bounded catalog downloads before they can touch the folder.
        cancel: Arc<AtomicBool>,
    },
    /// One browsed resource, data pack, plugin or mod. The record is written
    /// only after the file has landed in its final folder.
    ContentInstall {
        server_id: String,
        relative: PathBuf,
        record: Box<InstallRecord>,
        record_path: PathBuf,
        cancel: Arc<AtomicBool>,
    },
    /// A staged Fabric/Quilt/Forge/NeoForge creation. The config slot is filled
    /// only after every artifact is in place and the staging folder has been
    /// renamed into the target, so a failed job registers nothing.
    LoaderCreate {
        flavor: ServerFlavor,
        config: Arc<Mutex<Option<ServerConfig>>>,
        /// Shared with the staging/installer work so deletion can stop a
        /// creation that has not committed a server config yet.
        cancel: Arc<AtomicBool>,
        /// See `SoftwareCreate::created_dir`.
        created_dir: bool,
    },
    /// A staged direct fork, proxy, or BuildTools creation.
    SoftwareCreate {
        flavor: ServerFlavor,
        config: Arc<Mutex<Option<ServerConfig>>>,
        cancel: Arc<AtomicBool>,
        /// True when the attempt created the target folder. A save failure
        /// removes it; a user-chosen empty folder is emptied instead.
        created_dir: bool,
    },
    /// A one-click Vanilla/Paper creation. Folder, settings and jar are all
    /// prepared off the UI thread and only committed together, so the server
    /// appears in the list only when every step succeeded.
    DirectCreate {
        config: Arc<Mutex<Option<CreatedServer>>>,
        cancel: Arc<AtomicBool>,
        /// Filled by the folder guard when this attempt's cleanup could not
        /// remove everything; surfaced instead of claiming the folder is gone.
        cleanup_error: Arc<Mutex<Option<String>>>,
    },
    /// Installs a picked local `.mrpack` into a newly created server. It
    /// checks existing files first, writes a backup, then downloads and
    /// applies the pack.
    LocalModpack {
        server_id: String,
        archive: PathBuf,
        result: Arc<Mutex<Option<crate::mrpack::InstalledModpack>>>,
        cancel: Arc<AtomicBool>,
    },
    /// A server created on a chosen node. The node does the folder setup and
    /// jar download; the config is registered only after it succeeds.
    Provision {
        config: Arc<Mutex<Option<ServerConfig>>>,
        cancel: Arc<AtomicBool>,
    },
    /// Downloads and verifies one shared Temurin JDK, then (when a server was
    /// targeted) copies it into that server's folder. The result is the launch
    /// path placed in the shared slot so the UI can adopt it without re-scanning
    /// on a race.
    Java {
        cancel: Arc<AtomicBool>,
        result: Arc<Mutex<Option<PathBuf>>>,
    },
    Migration {
        server_id: String,
        version: String,
        software: String,
        /// The exact jar file the job replaced, so a late settings edit cannot
        /// leave the saved config pointing at a different file.
        jar: String,
        /// Cancels the backup, lookup, download or installer stage safely.
        cancel: Arc<AtomicBool>,
        /// The finished report, kept in memory so a disk-write failure cannot
        /// make the UI adopt a stale report from an earlier switch.
        report: Arc<Mutex<Option<migration::Report>>>,
    },
    Multiworld {
        server_id: String,
        worlds: Vec<WorldSpec>,
        /// Cancels the Multiverse-Core lookup/download before it writes.
        cancel: Arc<AtomicBool>,
    },
    Backup {
        server_id: String,
        automatic: bool,
        /// The backup paused world saving on a running server.
        resume_saves: bool,
        outcome: Arc<Mutex<Option<BackupRunOutcome>>>,
    },
    Restore {
        server_id: String,
        archive_name: String,
    },
}

pub struct Job {
    pub label: String,
    pub server: Option<String>,
    /// Canonical server folder this job touches, captured when it starts. Guards
    /// keep working even if the config that started the job is removed.
    pub dir: Option<PathBuf>,
    pub progress: Arc<Mutex<JobProgress>>,
    pub kind: JobKind,
    pub finished: bool,
    /// Cancellation request for workers that honour it. Deletion sets this and
    /// then joins the worker; workers without a cancel-aware path are simply
    /// awaited so they cannot write after the folder is removed.
    pub cancel: Arc<AtomicBool>,
    /// Joined by deletion before any file is removed. `None` is used by
    /// synthetic jobs in tests that have no worker behind them.
    pub worker: Option<JoinHandle<()>>,
}

impl Job {
    fn request_cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        match &self.kind {
            JobKind::ServerDownload {
                cancel: Some(cancel),
                ..
            } => cancel.store(true, Ordering::SeqCst),
            JobKind::Java { cancel, .. }
            | JobKind::LoaderCreate { cancel, .. }
            | JobKind::SoftwareCreate { cancel, .. }
            | JobKind::DirectCreate { cancel, .. }
            | JobKind::Provision { cancel, .. }
            | JobKind::LocalModpack { cancel, .. }
            | JobKind::CatalogInstall { cancel, .. }
            | JobKind::ContentInstall { cancel, .. }
            | JobKind::Multiworld { cancel, .. } => {
                cancel.store(true, Ordering::SeqCst);
            }
            _ => {}
        }
    }
}

pub(crate) struct ContentInstallFile {
    pub url: String,
    pub record: InstallRecord,
}

pub(crate) struct ContentInstallPlan {
    pub url: String,
    pub kind: InstallContentKind,
    pub world: String,
    pub overwrite: bool,
    pub record: InstallRecord,
    /// Required dependencies selected for install. They are downloaded and
    /// placed after the main file, in the same install job and backup.
    pub extra_files: Vec<ContentInstallFile>,
}

/// Builds a running panel service for the desktop app.
pub type PanelLauncher =
    Arc<dyn Fn() -> Result<Box<dyn crate::panel_web::RunningPanel>, String> + Send + Sync>;
/// Issues a one-time panel auto-login token for one account id.
pub type PanelTokenIssuer = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;
/// Opens a URL in the system browser.
pub type PanelUrlOpener = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;
/// Opens the CLI terminal.
pub type CliOpener = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

/// Cached per-server card data. Reading `server.properties` and probing the
/// server-local Java runtime on every frame caused visible stutter on the
/// server list and header. The cache refreshes when the properties file
/// changes and at most every two seconds for the runtime.
#[derive(Clone, Default)]
pub struct ServerCardCache {
    pub props: Properties,
    pub props_loaded: bool,
    pub props_stamp: Option<(Option<SystemTime>, u64)>,
    pub runtime: Option<java_runtime::RuntimeInfo>,
    pub runtime_at: Option<Instant>,
}

pub struct App {
    pub ctx: egui::Context,
    pub cfg: AppConfig,
    /// Every server control action goes through this interface. Local mode uses
    /// the in-process node; the desktop constructor uses an embedded loopback
    /// node connection.
    pub node: Arc<dyn Node>,
    /// Stable node id and name shown small in the top bar.
    pub node_identity: NodeIdentity,
    /// Keeps the embedded loopback node listener alive for this app session.
    _node_server: Option<node::NodeServer>,
    /// Notices servers created or removed by the CLI while the window is open.
    config_watch: crate::config_watch::ConfigWatch,
    pub runtimes: HashMap<String, Runtime>,
    /// CLI sessions use the detached console bridge so a later `stop` sends
    /// the normal save-and-exit command instead of terminating the JVM.
    console_helper: Option<std::path::PathBuf>,
    pub server_ui: HashMap<String, ServerUi>,
    pub card_cache: HashMap<String, ServerCardCache>,
    pending_properties: HashMap<String, PendingPropertiesSave>,
    pub selected: Option<String>,
    pub tab: Tab,
    /// True while the separate server-list screen is shown. The server view is
    /// shown when a server is opened from the list or the sidebar.
    pub show_server_list: bool,
    /// Launch chooser shown by the real desktop constructor until the user
    /// picks a mode or turns the question off.
    pub start_chooser_open: bool,
    /// True while the "Don't ask again" checkbox on the start chooser is set.
    pub start_remember: bool,
    /// Persistent hub window opened from the top bar.
    pub hub_open: bool,
    /// Notification list opened from the top-bar bell.
    pub notifications_open: bool,
    /// Running local web panel, if the desktop app started it. Dropping it
    /// stops the loopback listener.
    pub panel_server: Option<Box<dyn crate::panel_web::RunningPanel>>,
    /// Overrides the parent folder for new servers. Tests point this into
    /// their scratch folder so they never write into the real Documents folder.
    pub default_servers_dir_override: Option<std::path::PathBuf>,
    /// Builds a running panel service. Production starts the real loopback
    /// panel; tests replace it with a small fake.
    pub panel_launcher: PanelLauncher,
    /// Issues a one-time auto-login token for the given account id.
    pub panel_token_issuer: PanelTokenIssuer,
    /// Opens the system browser at a panel URL.
    pub panel_url_opener: PanelUrlOpener,
    /// Opens the CLI terminal. Tests replace this so no terminal window opens.
    pub cli_opener: CliOpener,
    /// Last panel start or open error, shown in the hub.
    pub panel_error: Option<String>,
    /// Local accounts and the signed-in account. The session is only a local
    /// user id in the central panel store; no network session exists.
    pub users: UserStore,
    pub session: Option<String>,
    /// True after the idle timer locked the local session. The signed-in
    /// account is kept for background work, but the UI shows only the lock
    /// dialog until the password is entered again.
    pub session_locked: bool,
    /// App clock value of the last activity or unlock. Zero is the startup
    /// sentinel and is replaced by the current clock on the first tick.
    pub last_activity_at: f64,
    /// False in headless tests and the CLI, so they never touch a real user
    /// folder. The desktop constructor turns this on through load_identity.
    pub identity_persisted: bool,
    pub users_ui: UsersUi,
    /// Enrolled node records and one-time join tokens. Node management is
    /// limited to owners and admins; the local node stays separate.
    pub nodes: node::NodeRegistry,
    pub join_tokens: node::JoinTokens,
    pub nodes_ui: crate::ui::nodes::NodesUi,
    pub move_server_ui: crate::ui::nodes::MoveServerUi,
    /// Pairing gateway while this main computer shows a node pairing code.
    /// Dropping it stops the HTTPS listeners and the discovery responder.
    pub node_gateway: Option<node::PairingGateway>,
    /// In-process outbound agent after this device paired as a node.
    pub node_agent: Option<node::RunningPairingAgent>,
    pub node_connect: crate::ui::node_connect::NodeConnectUi,
    pub node_transport: Arc<dyn node::NodeTransport>,
    /// Last contact health for remote nodes, shared with every remote client.
    pub node_health: Arc<node::NodeHealth>,
    pub node_health_job: Async<Vec<(String, Result<node::NodeHealthInfo, String>)>>,
    /// Background server software update check for local and remote servers.
    pub server_update_check: Async<
        Vec<(
            String,
            Result<crate::server_update::ServerUpdateInfo, String>,
        )>,
    >,
    /// Newest check result per server, shown on the Dashboard.
    pub server_updates: HashMap<String, crate::server_update::ServerUpdateInfo>,
    pub last_server_update_check: i64,
    pub node_probe_at: HashMap<String, Instant>,
    pub remote_poll_at: Option<Instant>,

    pub new: NewServerForm,
    /// True while the small "server folder or Minecraft world?" chooser is open.
    pub import_menu: bool,
    /// Several worlds were found in the pick; the user must choose one.
    pub import_pick: Option<ImportPickUi>,
    /// Worlds found on this PC for the import list. The scan runs off the UI
    /// thread because launcher folders can be large.
    pub world_scan: Async<Vec<WorldSource>>,
    pub world_scan_result: Vec<WorldSource>,
    pub world_scan_error: Option<String>,
    pub versions: Async<Vec<VersionEntry>>,
    pub version_list: Vec<VersionEntry>,
    /// Versions the *selected software source* actually publishes. The dialog
    /// intersects this with Mojang's release/snapshot catalog before rendering
    /// a picker, so a reachable choice cannot resolve to a 404 after Create.
    pub source_versions: Async<software::SourceCatalog>,
    pub source_versions_key: Option<ServerFlavor>,
    pub source_versions_request: Option<ServerFlavor>,
    pub source_versions_list: Vec<String>,
    /// Versions with any downloadable build. This is a superset of
    /// `source_versions_list` and is used only while Paper's experimental
    /// toggle is on; it keeps pre-release-only versions out of the stable
    /// picker while still allowing them when explicitly requested.
    pub source_experimental_list: Vec<String>,
    pub source_versions_error: Option<String>,
    pub source_versions_cache: HashMap<ServerFlavor, software::SourceCatalog>,
    /// Official target versions for the Switch server software dialog. Kept
    /// separate from the New Server dialog so both can load without racing.
    pub migration_versions: Async<Vec<String>>,
    pub migration_versions_key: Option<Software>,
    pub migration_versions_request: Option<Software>,
    pub migration_versions_cache: HashMap<Software, Vec<String>>,
    /// One automatic catalog load was attempted; until it succeeds the UI
    /// offers an explicit retry instead of hammering Mojang every frame.
    pub versions_attempted: bool,
    /// Live loader metadata for the New Server dialog. `loader_key` identifies
    /// which software/version the current list belongs to; late results for a
    /// previous choice are discarded.
    pub loader_async: Async<LoaderCatalog>,
    pub loader_catalog: LoaderCatalog,
    pub loader_key: Option<LoaderKey>,
    pub loader_request: Option<LoaderKey>,
    pub loader_attempted: Option<LoaderKey>,
    pub loader_error: Option<String>,
    pub loader_sources: loader::Sources,
    /// Official download roots for Paper forks, proxies, BuildTools and Geyser.
    pub software_sources: software::Sources,
    pub buildtools_runner: Arc<dyn software::BuildToolsRunner>,
    pub buildtools_cache: PathBuf,
    /// Production launches Java; the widget tests replace this boundary with
    /// a local installer double while still driving the real install flow.
    pub installer_runner: loader::InstallerRunner,
    pub releases: Vec<String>,
    pub java: Async<Vec<JavaInstall>>,
    pub java_list: Vec<JavaInstall>,
    /// Every usable runtime on disk, with its users. This is the truth behind
    /// the top-bar count; `java_list` may also contain a just-downloaded path.
    pub java_runtimes: Vec<java_runtime::RuntimeEntry>,
    /// The non-modal panel opened from the top-bar runtime count.
    pub java_runtimes_open: bool,
    /// Shared-cache major awaiting the panel's inline delete warning.
    pub java_runtimes_remove_confirm: Option<u32>,
    pub java_setup: JavaSetupState,
    /// Once-per-version cleanup of Crafthost's own Java copies.
    pub java_cleanup: JavaCleanupUi,
    /// Start asked for Java and should retry once the background install/copy
    /// has placed the verified runtime in this server's folder.
    pub pending_java_start: Option<String>,
    /// Whether the retry after `pending_java_start` should ask the desktop
    /// firewall question. The CLI starts with ask_firewall=false and must keep
    /// that choice after Java is ready.
    pub pending_java_start_ask_firewall: bool,
    /// Set after the user asks to remove a server-folder runtime; the Settings
    /// card shows the warning inline before anything is deleted.
    pub java_remove_confirm: Option<String>,
    /// Shared-cache major awaiting the inline Settings warning.
    pub java_remove_cache_confirm: Option<u32>,
    /// Adoptium API root; tests point this at a loopback server.
    pub java_api_base: String,
    /// Start may begin the one managed JDK download when no runtime exists.
    /// Production leaves this on; the headless UI tests turn it off so a test
    /// that exercises the missing-Java message never touches the network.
    pub java_auto_download: bool,
    /// Modrinth API root. Tests point this at a loopback server; production
    /// uses the public v2 API.
    pub catalog_base: String,
    /// The Crafthost-site release manifest. Tests replace this with a loopback
    /// URL; production always uses the HTTPS constant in `update`.
    pub update_manifest_url: String,
    pub update: UpdateUi,
    /// Signed feature flags for this build's update channel, verified with the
    /// embedded key and cached for offline use. Empty means every flag is off.
    pub features: crate::feature_flags::Features,
    pub features_check: Async<crate::feature_flags::Features>,
    pub features_check_channel: Option<update::Channel>,
    pub features_refresh_pending: bool,
    /// Fast UI tests turn the automatic network refreshes off so a single-shot
    /// loopback server only sees the request under test. Production is on.
    pub features_auto_refresh: bool,
    pub features_error: Option<String>,
    /// Signed content package (themes, guides, translations, loader lists and
    /// flag definitions) installed for this channel. None means built-in
    /// content is in use.
    pub content: Option<crate::content_packages::ContentInfo>,
    pub content_check: Async<crate::content_packages::RefreshOutcome>,
    pub content_check_channel: Option<update::Channel>,
    pub content_refresh_pending: bool,
    pub content_auto_refresh: bool,
    pub content_error: Option<String>,
    pub content_progress: Arc<Mutex<crate::content_packages::ContentProgress>>,
    /// Player peaks with full local date and time, kept only when the signed
    /// flag player_peaks_history is enabled.
    pub player_peaks: HashMap<String, crate::player_peaks::PlayerLog>,
    /// Guided server creation. Quick setup and the step-by-step flow share it.
    pub wizard: crate::wizard::Wizard,
    /// The next created server opens Settings instead of the console. Set by
    /// the guided flow and cleared when that creation finishes.
    pub open_settings_after_create: bool,
    /// Last PATH state shown in App settings. `None` asks for a fresh read.
    pub cli_path: Option<crate::cli::CliPathStatus>,
    /// Terms/Privacy and What's new, armed once per version at startup.
    pub startup: StartupUi,
    /// In-app feedback shares the website's one form, route and inbox.
    pub feedback: crate::feedback::FeedbackUi,
    /// Project icons already downloaded for the Mods & Plugins tab.
    pub icons: crate::icons::IconCache,
    /// Minecraft player faces for the Players tab: disk cache plus background
    /// fetches. A miss draws initials until the face is ready.
    pub player_faces: crate::player_skin::PlayerFaceCache,
    /// Background CPU, RAM and disk samples for the selected server and PC.
    pub resources: crate::resources::ResourceMonitor,
    /// Per-server samples for the Dashboard tab. It runs on its own workers and
    /// never blocks a frame.
    pub dashboard: crate::dashboard::DashboardMonitor,
    /// Highest CPU, RAM, folder size and player count since the app started,
    /// kept in memory only.
    pub dashboard_peaks: HashMap<String, crate::dashboard::ServerPeaks>,
    /// Last two minutes of live CPU and RAM samples per server, in memory only.
    pub dashboard_history: HashMap<String, crate::dashboard::ServerHistory>,
    pub jobs: Vec<Job>,
    /// Grace period after the console accepts `stop` before deletion kills the
    /// process. Injectable so tests can exercise the graceful path quickly.
    pub delete_grace: Duration,
    /// Restore failures waiting to be shown in full, oldest first. A later
    /// failure or a later successful restore never erases an unread one.
    pub restore_failures: Vec<RestoreFailure>,

    pub firewall: Async<u32>,
    pub defender_check: Async<bool>,
    pub defender_add: Async<Result<(), String>>,
    pub defender_checked: bool,
    pub defender_exclusion: Option<bool>,
    pub defender_check_error: Option<String>,
    pub defender_confirm_open: bool,
    pub defender_error: Option<String>,
    pub defender_checker: DefenderChecker,
    pub defender_adder: DefenderAdder,
    pub firewall_prompt: Option<FirewallPrompt>,
    pub firewall_pending_start: Option<String>,
    /// Java path for the in-flight Allow Java request; persisted into the
    /// server's rule history only after the helper reports success.
    pub firewall_pending_java: Option<String>,
    /// Helper exit code from the last successful Allow Java run (0), for the
    /// live proof and diagnostics.
    pub firewall_helper_exit: Option<u32>,
    /// Public relays currently attached to running servers. Each process is
    /// killed on Stop/Kill, server removal and app shutdown.
    pub tunnels: HashMap<String, tunnel::Tunnel>,
    pub tunnel_errors: HashMap<String, String>,
    /// Servers whose Pinggy "about to expire" toast has been shown for the
    /// current relay. Cleared when the relay is replaced.
    pub pinggy_warned: HashSet<String>,
    pub tunnel_pending: HashMap<String, PendingTunnel>,
    /// Discord bot settings, secret-store state and Gateway worker.
    pub discord_bot: crate::discord::DiscordBotUi,
    /// The install-wide playit.gg account, agent and claim dialog.
    pub playit: playit::Playit,
    pub playit_pending: HashMap<String, PendingPlayit>,
    pub playit_servers: HashMap<String, playit::ServerTunnels>,
    /// The HTTP host that serves merged required resource packs on the local
    /// network. Started on demand; the port stays stable for this app run.
    pub pack_host: Option<pack_host::PackHost>,
    pub pack_host_error: Option<String>,
    /// LAN sharing for the resource-pack host. False keeps every listener on
    /// loopback, so Windows Firewall never asks about Crafthost. Only the
    /// explicit network-sharing checkbox in the serve panel turns it on.
    pub pack_lan: bool,
    /// The MOTD caret as `(server id, character index)`. Code buttons insert
    /// there instead of guessing where the owner wanted the colour to start.
    pub motd_cursor: Option<(String, usize)>,
    /// Picked server icon, already cropped to 64×64 PNG, waiting for Save.
    pub icon_draft: Option<ServerIconDraft>,
    /// Tests inject a local fake child; production uses the embedded SSH client.
    pub tunnel_launcher: tunnel::Launcher,
    /// Production uses the embedded SSH client on every platform so Windows,
    /// Linux and Android run the same Pinggy code. Fast tests replace it with
    /// a fake child process through `tunnel_launcher`.
    pub tunnel_use_embedded: bool,
    /// Java paths the user chose to start without a rule for this session; do
    /// not open the same question again until the app restarts.
    pub firewall_skipped: Vec<String>,
    /// Tests set `Some(true)` to assume a rule or `Some(false)` to force the
    /// prompt. Production leaves this `None` and asks Windows.
    pub firewall_override: Option<bool>,
    /// Removes only the path-specific rule Crafthost added. Production uses
    /// the elevated firewall helper; tests replace this boundary so a delete
    /// test never opens UAC.
    pub firewall_remover: FirewallRemover,

    pub toasts: Vec<Toast>,
    /// The newest error, kept in a full-width banner until dismissed. Toasts
    /// fade after five seconds; an error that leaves a click looking dead must
    /// not fade before the user can read it.
    pub action_error: Option<String>,
    /// One-time notice about the Linux Secret Service fallback file. Shown
    /// once until dismissed; later starts skip it.
    pub secret_notice: Option<String>,
    pub versions_error: Option<String>,
    pub console_input: String,
    pub autoscroll: bool,
    pub eula_prompt: Option<String>,
    /// Created server that should start once its jar/loader is ready. Cleared
    /// on failure or cancellation so a later background result cannot start an
    /// unrelated server.
    pub pending_auto_start: Option<String>,
    /// The form that started a first Vanilla/Paper download. It is restored if
    /// that download fails, so the user can retry without retyping the name,
    /// folder, version and game settings.
    pub initial_retry: Option<NewServerForm>,
    pub eula_agree: bool,
    pub show_remove: Option<String>,
    pub show_migration: bool,
    /// Server the migration dialog was opened for. Sidebar selection changes
    /// must never retarget an open dialog to another server.
    pub migration_server: Option<String>,
    pub migration: MigrationForm,
    /// The saved switch report, shown after a switch and from Setup later.
    pub show_switch_report: bool,
    pub switch_report_server: Option<String>,
    pub switch_report: Option<migration::Report>,
    pub switch_report_error: Option<String>,
    pub show_presets: bool,
    pub preset_server: Option<String>,
    pub show_multiworld: bool,
    pub multiworld: MultiworldForm,
    pub multiworld_server: Option<String>,
    pub join: JoinForm,
    /// Production turns this on; headless tests keep it off so opening Test
    /// join never scans the test computer's real Program Files and registry.
    pub installed_scan_enabled: bool,
    /// Versions Test join can provision for the current server software. The
    /// keys are server flavors, so switching servers never shows another
    /// loader's catalog.
    pub join_versions: Async<Vec<String>>,
    pub join_versions_key: Option<ServerFlavor>,
    pub join_versions_request: Option<ServerFlavor>,
    pub join_versions_cache: HashMap<ServerFlavor, Vec<String>>,
    pub join_versions_error: Option<String>,
    /// Indirection for tests; production spawns the launcher process.
    pub join_opener: JoinOpener,
    /// Indirection for tests; production spawns and logs Crafthost's own test
    /// client or the owner's custom client, returning the live child.
    pub join_child_opener: JoinChildOpener,
    /// Indirection for tests; production opens the official launcher.
    pub official_opener: OfficialOpener,
    pub now: f64,
    /// Unix-second clock used by the schedulers. Production advances it from
    /// the wall clock; fake-clock tests set `schedule_clock_fixed`.
    pub schedule_now: i64,
    pub schedule_clock_fixed: bool,
    /// Backup jobs started by a timed task, waiting for their result.
    pub pending_task_backups: HashMap<String, Vec<(u64, bool)>>,
    /// Anonymous instance heartbeat. Only `App::new` starts its worker; the CLI,
    /// the terminal UI and headless tests keep the idle controller.
    pub heartbeat: crate::heartbeat::Heartbeat,
    theme_applied: bool,
}

const WAITING_FOR_LIVE_LOG: &str = "Waiting for live output before loading the log tail.";

/// What one "Load latest.log" click should append, and how much of the file
/// tail it has consumed. While streaming, consumed stops at the live frontier
/// so lines left for the live reader can still be recovered after a stop.
/// `waiting` says the live console had no line from the current tail, so the
/// click imported nothing rather than guess at lines that may be in flight.
struct HistoryLoad {
    lines: Vec<String>,
    consumed: Vec<String>,
    waiting: bool,
}

/// A save that must survive a later full-file rewrite by the server. A live
/// command, a transitional save, and a shutdown can all rewrite the file after
/// the save returns, so the saved values stay authoritative until stop.
struct PendingPropertiesSave {
    props: Properties,
    next_check: f64,
    /// A failed final write is retried on the normal interval, not every
    /// frame while the file is locked or read-only.
    stop_attempted: bool,
}

/// The live command a running server needs for this save. The JVM can hold an
/// old value even when the file already matches, in either direction, so every
/// running save reconciles the whitelist instead of trusting the file.
/// Local timestamp used in node health notices and the Nodes list.
fn format_node_time(seconds: i64) -> String {
    if seconds <= 0 {
        return "an unknown time".to_string();
    }
    chrono::DateTime::from_timestamp(seconds, 0)
        .map(|utc| {
            utc.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| format!("{seconds}"))
}

fn whitelist_reconcile_command(status: Status, after: bool) -> Option<&'static str> {
    if status != Status::Running {
        return None;
    }
    Some(if after {
        "whitelist on"
    } else {
        "whitelist off"
    })
}

/// Settings edits that change the jar or software also change the launch
/// shape; a Forge/NeoForge args file must not survive a switch to a normal jar.
/// Pro owns its launch shape explicitly: choosing a loader folder sets both the
/// empty `-jar` marker and the args file, and an unrelated save must not erase
/// that pair. A Pro jar picker clears the args file in `apply_custom_jar`.
/// Field names that changed between two runtime settings snapshots. Used only
/// for the audit detail, so no sensitive value is copied into the log.
fn changed_server_fields(stored: &ServerConfig, edited: &ServerConfig) -> String {
    let mut changed: Vec<&'static str> = Vec::new();
    macro_rules! check {
        ($($field:ident),* $(,)?) => {
            $(
                if stored.$field != edited.$field {
                    changed.push(stringify!($field));
                }
            )*
        };
    }
    check!(
        name,
        jar,
        launch_args,
        version,
        software,
        memory_min_mb,
        memory_max_mb,
        java_path,
        jvm_args,
        server_args,
        pro_mode,
        pro_launch_override,
        auto_restart,
        geyser,
        bedrock_port,
        join_launcher,
        join_instance
    );
    if changed.is_empty() {
        "settings".to_string()
    } else {
        changed.join(", ")
    }
}

fn normalized_runtime_edit(stored: &ServerConfig, mut edited: ServerConfig) -> ServerConfig {
    // Ownership and shares have their own guarded setters. A Settings draft can
    // never change who owns the server.
    edited.owner = stored.owner.clone();
    // The node assignment has its own routing data and is not part of the
    // Settings draft; a stale draft must never move a server between nodes.
    edited.node_id = stored.node_id.clone();
    if !edited.pro_mode && (edited.jar != stored.jar || edited.software != stored.software) {
        edited.launch_args.clear();
    }
    // Invite settings belong to Test join, which writes them through their own
    // setters and saves immediately. A Settings draft copied before that write
    // is stale; committing Start/Restart must never roll the tunnel back to an
    // old default or untick it.
    edited.tunnel_enabled = stored.tunnel_enabled;
    edited.tunnel_provider = stored.tunnel_provider;
    edited.tunnel_fallback = stored.tunnel_fallback;
    edited.playit_tunnel = stored.playit_tunnel;
    edited.playit_bedrock = stored.playit_bedrock;
    edited.bedrock_port = stored.bedrock_port;
    edited
}

impl App {
    /// The desktop constructor. The heartbeat worker only waits and sends off
    /// the UI thread, and its first request is due a few seconds later, so the
    /// window paints first.
    pub fn new(ctx: &egui::Context) -> Self {
        let mut app = Self::construct(ctx);
        app.heartbeat = crate::heartbeat::Heartbeat::start(app.cfg.share_anonymous_usage.0);
        // Android has no desktop servers, web panel or CLI terminal to choose
        // between; it always opens the server list. The desktop start chooser
        // only offered desktop-only modes there and swallowed the first launch.
        #[cfg(not(target_os = "android"))]
        {
            app.start_chooser_open = app.cfg.ask_on_start.0;
            if !app.cfg.ask_on_start.0 {
                app.apply_remembered_start_mode();
            }
        }
        #[cfg(target_os = "android")]
        {
            app.start_chooser_open = false;
        }
        app
    }

    /// The same app without the heartbeat worker. Headless tests use this so a
    /// test run never sends an instance heartbeat to the real site.
    pub fn new_without_heartbeat(ctx: &egui::Context) -> Self {
        Self::construct(ctx)
    }

    fn construct(ctx: &egui::Context) -> Self {
        update::cleanup_stale();
        #[cfg(target_os = "android")]
        if let Ok(top) = crate::android::safe_top_points() {
            ctx.data_mut(|data| {
                data.insert_temp(egui::Id::new("ch-safe-top-points"), top);
            });
        }
        let dir = crate::model::data_dir();
        let identity =
            node::ensure_identity(&dir).unwrap_or_else(|_| NodeIdentity::local_default());
        let local = Arc::new(node::LocalNode::new(
            ctx,
            identity.clone(),
            process_state::state_dir(),
        ));
        let (node, node_server) = match node::NodeToken::load_or_create(&dir).and_then(|token| {
            let server = node::NodeServer::start(Arc::clone(&local), token.clone(), 0)?;
            let client =
                node::LoopbackClient::embedded(server.local_addr(), token, Arc::clone(&local))?;
            Ok((server, client))
        }) {
            Ok((server, client)) => (Arc::new(client) as Arc<dyn Node>, Some(server)),
            Err(_) => (local as Arc<dyn Node>, None),
        };
        let mut app = Self::with_node(ctx, AppConfig::load(), node, identity, node_server);
        app.load_identity();
        app.resume_node_agent();
        let updated = update::updated_notice();
        // Read the stored version before the running one replaces it, so the
        // first start after an update can show the new release notes.
        app.arm_startup_windows();
        app.note_run_version();
        app.java_cleanup.report = crate::java_cleanup::load_report();
        app.java_cleanup.pending_auto =
            app.cfg.java_cleanup_version.trim() != crate::version::VERSION;
        if app.java_cleanup.pending_auto {
            // The newest Minecraft release decides which shared cache entry
            // must survive. Fetch the catalog in the background; cleanup waits
            // for it and falls back to keeping every cache entry if offline.
            app.ensure_versions();
        }
        app.update.auto_check_pending = true;
        if let Some(version) = updated {
            app.record_update_success(&version);
        }
        if let Some(error) = update::take_helper_error() {
            // Keep this visible for the whole session. A successful automatic
            // check must not overwrite the one failure the user needs to see.
            app.update.auto_check_pending = false;
            app.update.error = Some(error.clone());
            app.update.error_title = "The previous update could not be installed".to_string();
            app.update.notice = Some(format!(
                "The previous Crafthost update could not be installed: {error}"
            ));
        }
        let servers = app.cfg.servers.clone();
        let node = Arc::clone(&app.node);
        app.java.spawn(move || Ok(node.scan_java(&servers)));
        // Find installed clients at startup. The cached list is already on
        // screen; this refresh runs in the background and never blocks a frame.
        app.installed_scan_enabled = true;
        app.start_installed_scan();
        app
    }

    /// Builds the app for an explicit server list; used by the UI tests.
    /// Local mode uses the in-process node interface directly.
    pub fn with_config(ctx: &egui::Context, cfg: AppConfig) -> Self {
        let identity = NodeIdentity::local_default();
        let local = Arc::new(node::LocalNode::new(
            ctx,
            identity.clone(),
            process_state::state_dir(),
        ));
        Self::with_node(ctx, cfg, local, identity, None)
    }

    fn with_node(
        ctx: &egui::Context,
        mut cfg: AppConfig,
        node: Arc<dyn Node>,
        node_identity: NodeIdentity,
        node_server: Option<node::NodeServer>,
    ) -> Self {
        theme::set_scheme(theme::effective_theme(
            cfg.color_scheme,
            cfg.auto_themes.0,
            &cfg.disabled_auto_themes,
        ));
        theme::install(ctx);
        minecraft::cleanup_stale_java_staging();

        let now = schedule::unix_now();
        // The schedule owner normalizes timers loaded from disk and persists
        // any cleared state, so the load path shares the exact rule used by
        // automatic-backup and restart advancement.
        let installed_cache = installed::load_cache();
        let (schedules, schedule_changed) = node.normalize_schedules(cfg.schedules.clone(), now);
        if schedule_changed {
            cfg.schedules = schedules;
            cfg.save();
        }

        // Tests and the CLI start in the same local single-user mode as an
        // existing install: one owner in memory and every existing server
        // assigned to that owner. The desktop constructor later loads or
        // creates the on-disk accounts and session through load_identity.
        let users = UserStore::bootstrap_local();
        let owner_id = users.first_owner().map(|owner| owner.id.clone());
        for server in &mut cfg.servers {
            if server.owner.trim().is_empty() {
                if let Some(owner) = &owner_id {
                    server.owner = owner.clone();
                }
            }
        }

        let data_dir = crate::model::data_dir();
        let panel_data = crate::panel::load_from(&data_dir).unwrap_or_default();
        let nodes = panel_data.node_registry();
        let join_tokens = panel_data.join_tokens();
        let saved_backups = panel_data.backups;

        let mut app = Self {
            ctx: ctx.clone(),
            selected: cfg.servers.first().map(|s| s.id.clone()),
            cfg,
            node,
            node_identity,
            _node_server: node_server,
            config_watch: crate::config_watch::ConfigWatch::new(
                crate::model::config_path(),
                ctx.clone(),
            ),
            runtimes: HashMap::new(),
            console_helper: None,
            server_ui: HashMap::new(),
            card_cache: HashMap::new(),
            pending_properties: HashMap::new(),
            tab: Tab::Console,
            show_server_list: true,
            start_chooser_open: false,
            start_remember: false,
            hub_open: false,
            notifications_open: false,
            panel_server: None,
            default_servers_dir_override: None,
            panel_launcher: {
                let dir = data_dir.clone();
                Arc::new(move || {
                    let server = crate::panel_web::start_panel_auto(dir.clone())?;
                    server.wait_ready(Duration::from_secs(5))?;
                    Ok(Box::new(server) as Box<dyn crate::panel_web::RunningPanel>)
                })
            },
            panel_token_issuer: {
                let dir = data_dir.clone();
                Arc::new(move |user_id: &str| {
                    crate::panel_web::issue_auto_login_token(
                        &dir,
                        user_id,
                        crate::schedule::unix_now(),
                        crate::panel_web::AUTO_LOGIN_TTL_SECS,
                    )
                })
            },
            panel_url_opener: Arc::new(|url: &str| crate::join::open_url(url)),
            cli_opener: Arc::new(crate::cli::open_cli_terminal),
            panel_error: None,
            users,
            session: owner_id,
            session_locked: false,
            last_activity_at: 0.0,
            identity_persisted: false,
            users_ui: UsersUi::default(),
            nodes,
            join_tokens,
            nodes_ui: crate::ui::nodes::NodesUi::default(),
            move_server_ui: crate::ui::nodes::MoveServerUi::default(),
            node_gateway: None,
            node_agent: None,
            node_connect: crate::ui::node_connect::NodeConnectUi::default(),
            node_transport: Arc::new(node::TlsNodeTransport),
            node_health: Arc::new(node::NodeHealth::default()),
            node_health_job: Async::new(),
            server_update_check: Async::new(),
            server_updates: HashMap::new(),
            last_server_update_check: 0,
            node_probe_at: HashMap::new(),
            remote_poll_at: None,
            new: NewServerForm::default(),
            import_menu: false,
            import_pick: None,
            world_scan: Async::new(),
            world_scan_result: Vec::new(),
            world_scan_error: None,
            versions: Async::new(),
            version_list: Vec::new(),
            source_versions: Async::new(),
            source_versions_key: None,
            source_versions_request: None,
            source_versions_list: Vec::new(),
            source_experimental_list: Vec::new(),
            source_versions_error: None,
            source_versions_cache: HashMap::new(),
            migration_versions: Async::new(),
            migration_versions_key: None,
            migration_versions_request: None,
            migration_versions_cache: HashMap::new(),
            versions_attempted: false,
            loader_async: Async::new(),
            loader_catalog: LoaderCatalog::default(),
            loader_key: None,
            loader_request: None,
            loader_attempted: None,
            loader_error: None,
            loader_sources: loader::Sources::default(),
            software_sources: software::Sources::default(),
            buildtools_runner: Arc::new(software::ProcessBuildToolsRunner),
            buildtools_cache: crate::model::data_dir().join("buildtools"),
            installer_runner: Arc::new(loader::run_installer),
            releases: Vec::new(),
            java: Async::new(),
            java_list: Vec::new(),
            java_runtimes: Vec::new(),
            java_runtimes_open: false,
            java_runtimes_remove_confirm: None,
            java_setup: JavaSetupState::default(),
            java_cleanup: JavaCleanupUi::default(),
            pending_java_start: None,
            pending_java_start_ask_firewall: false,
            java_remove_confirm: None,
            java_remove_cache_confirm: None,
            java_api_base: "https://api.adoptium.net/v3".to_string(),
            java_auto_download: true,
            catalog_base: "https://api.modrinth.com/v2".to_string(),
            update_manifest_url: update::default_manifest_url(),
            update: UpdateUi::default(),
            features: crate::feature_flags::Features::default(),
            features_check: Async::new(),
            features_check_channel: None,
            features_refresh_pending: false,
            features_auto_refresh: true,
            features_error: None,
            content: None,
            content_check: Async::new(),
            content_check_channel: None,
            content_refresh_pending: false,
            content_auto_refresh: true,
            content_error: None,
            content_progress: Arc::new(Mutex::new(
                crate::content_packages::ContentProgress::default(),
            )),
            player_peaks: crate::player_peaks::load(&crate::model::data_dir()),
            wizard: crate::wizard::Wizard::default(),
            open_settings_after_create: false,
            cli_path: None,
            startup: StartupUi::default(),
            feedback: crate::feedback::FeedbackUi::default(),
            icons: crate::icons::IconCache::default(),
            player_faces: crate::player_skin::PlayerFaceCache::new(crate::model::player_faces_dir()),
            resources: crate::resources::ResourceMonitor::new(),
            dashboard: crate::dashboard::DashboardMonitor::new(),
            dashboard_peaks: HashMap::new(),
            dashboard_history: HashMap::new(),
            jobs: Vec::new(),
            delete_grace: Duration::from_secs(10),
            restore_failures: Vec::new(),
            firewall: Async::new(),
            defender_check: Async::new(),
            defender_add: Async::new(),
            defender_checked: false,
            defender_exclusion: None,
            defender_check_error: None,
            defender_confirm_open: false,
            defender_error: None,
            defender_checker: Arc::new(firewall::defender_exclusion_status),
            defender_adder: Arc::new(firewall::add_defender_exclusion),
            firewall_prompt: None,
            firewall_pending_start: None,
            firewall_pending_java: None,
            firewall_helper_exit: None,
            tunnels: HashMap::new(),
            tunnel_errors: HashMap::new(),
            pinggy_warned: HashSet::new(),
            tunnel_pending: HashMap::new(),
            discord_bot: crate::discord::DiscordBotUi::default(),
            playit: playit::Playit::default(),
            playit_pending: HashMap::new(),
            playit_servers: HashMap::new(),
            pack_host: None,
            pack_host_error: None,
            pack_lan: false,
            motd_cursor: None,
            icon_draft: None,
            tunnel_launcher: tunnel::production_launcher(),
            tunnel_use_embedded: true,
            firewall_skipped: Vec::new(),
            firewall_override: None,
            firewall_remover: Arc::new(firewall::remove_java_rule),
            toasts: Vec::new(),
            action_error: None,
            secret_notice: None,
            versions_error: None,
            console_input: String::new(),
            autoscroll: true,
            eula_prompt: None,
            pending_auto_start: None,
            initial_retry: None,
            eula_agree: false,
            show_remove: None,
            show_migration: false,
            migration_server: None,
            migration: MigrationForm::default(),
            show_switch_report: false,
            switch_report_server: None,
            switch_report: None,
            switch_report_error: None,
            show_presets: false,
            preset_server: None,
            show_multiworld: false,
            multiworld: MultiworldForm::default(),
            multiworld_server: None,
            join: JoinForm {
                installed: installed_cache,
                ..JoinForm::default()
            },
            installed_scan_enabled: false,
            join_versions: Async::new(),
            join_versions_key: None,
            join_versions_request: None,
            join_versions_cache: HashMap::new(),
            join_versions_error: None,
            join_opener: Arc::new(join::open),
            join_child_opener: Arc::new(client_provision::spawn_client),
            official_opener: Arc::new(join::open_official),
            now: 0.0,
            schedule_now: now,
            schedule_clock_fixed: false,
            pending_task_backups: HashMap::new(),
            heartbeat: crate::heartbeat::Heartbeat::idle(),
            theme_applied: false,
        };

        for (id, backups) in saved_backups {
            if app.cfg.find(&id).is_some() && !backups.is_empty() {
                let ui = app.server_ui.entry(id).or_default();
                ui.backups = backups;
                ui.backups_at = Some(Instant::now());
            }
        }
        let ids: Vec<String> = app.cfg.servers.iter().map(|s| s.id.clone()).collect();
        for id in ids {
            app.load_server(&id);
        }
        app.reattach_saved_servers();
        // The update channel lives in the shared panel settings, so the choice
        // made in the web panel or on another start counts here too. Files from
        // 0.4.8-beta.1 only have it in update-state.json; adopt that once.
        if app.cfg.update_channel.is_none() && app.update.channel != update::Channel::Stable {
            app.cfg.update_channel = Some(app.update.channel);
            if let Err(error) = app.cfg.try_save() {
                crate::applog::info(&format!("Could not save the update channel: {error}"));
            }
        } else if let Some(channel) = app.cfg.update_channel {
            app.update.channel = channel;
        }
        // Cached signed flags are on screen at once; the network refresh runs in
        // the background on the first frame and never blocks the window.
        app.features =
            crate::feature_flags::load_cache(&crate::model::data_dir(), app.update.channel);
        app.features_refresh_pending = true;
        if !app.features.flags.is_empty() {
            crate::applog::info(&format!(
                "feature flags loaded from saved signed copy for {}: {} allowed",
                app.update.channel.as_str(),
                app.features.flags.len()
            ));
        }
        // The saved content package is verified (signature, channel, app
        // version, every file SHA-256) before any built-in value is replaced.
        // A damaged package falls back to the last valid one or the built-ins.
        app.content =
            crate::content_packages::load_installed(&crate::model::data_dir(), app.update.channel);
        if let Some(info) = &app.content {
            crate::applog::info(&format!(
                "content package loaded for {}: {} ({} files, {}, source: {})",
                app.update.channel.as_str(),
                info.version,
                info.files_count,
                crate::content_packages::format_size(info.size),
                info.source
            ));
        }
        app.content_refresh_pending = true;
        app.load_discord_bot_state();
        app
    }

    // ------------------------------------------------------- local accounts

    /// Loads local accounts and the local session from the app data folder.
    /// First run creates the owner account from the local OS user and assigns
    /// existing servers with no owner to that account. The CLI and most
    /// headless tests never call this, so they stay in memory and cannot touch
    /// a real account folder.
    pub fn load_identity(&mut self) {
        let dir = crate::model::data_dir();
        self.identity_persisted = true;
        if let Ok(identity) = node::ensure_identity(&dir) {
            self.node.set_identity(identity.clone());
            self.node_identity = identity;
        }
        let mut bootstrapped = false;
        let mut read_error: Option<String> = None;
        match UserStore::load_from(&dir) {
            Ok(Some(store)) => self.users = store,
            Ok(None) => {
                self.users = UserStore::bootstrap_local();
                bootstrapped = true;
            }
            Err(error) => {
                // Never overwrite an accounts file that could not be parsed.
                // Use a local owner for this run and show the reason.
                read_error = Some(error);
                self.users = UserStore::bootstrap_local();
                self.identity_persisted = false;
            }
        }
        let owner_id = self.users.first_owner().map(|user| user.id.clone());
        let owner_name = self
            .users
            .first_owner()
            .map(|user| user.username.clone())
            .unwrap_or_else(|| "owner".to_string());
        let mut assigned = 0usize;
        for server in &mut self.cfg.servers {
            let known = !server.owner.trim().is_empty() && self.users.find(&server.owner).is_some();
            if !known {
                if let Some(owner) = &owner_id {
                    server.owner = owner.clone();
                    assigned += 1;
                }
            }
        }
        let server_ids: Vec<String> = self.cfg.servers.iter().map(|s| s.id.clone()).collect();
        let before_access = (
            self.cfg.shares.len(),
            self.cfg.members.len(),
            self.cfg.invites.len(),
        );
        users::prune_access(
            &mut self.cfg.shares,
            &mut self.cfg.members,
            &mut self.cfg.invites,
            &self.users,
            &server_ids,
        );
        let shares_pruned = before_access
            != (
                self.cfg.shares.len(),
                self.cfg.members.len(),
                self.cfg.invites.len(),
            );

        // Save ownership changes first so the panel document never contains a
        // temporary account or session state without the matching servers.
        if self.identity_persisted
            && (assigned > 0 || shares_pruned || (bootstrapped && !self.cfg.servers.is_empty()))
        {
            if let Err(error) = self.cfg.try_save() {
                crate::applog::info(&format!("Could not save server ownership: {error}"));
                self.toast(
                    format!("Server ownership could not be saved: {error}"),
                    true,
                );
            }
        }

        if self.identity_persisted && bootstrapped {
            if let Err(error) = self.users.save_to(&dir) {
                crate::applog::info(&format!("Could not save local accounts: {error}"));
                self.toast(format!("Local accounts could not be saved: {error}"), true);
            }
            self.session = owner_id.clone();
            if let Some(session) = &self.session {
                if let Err(error) = users::save_session(&dir, session) {
                    crate::applog::info(&format!("Could not save the local session: {error}"));
                }
            }
            let noun = if assigned == 1 { "server" } else { "servers" };
            self.log_audit_as(
                "Local setup",
                "system",
                audit::action::OWNER_BOOTSTRAP,
                &owner_name,
                format!("First owner account created; {assigned} {noun} assigned."),
            );
        } else if self.identity_persisted {
            self.session = users::load_session(&dir)
                .filter(|id| self.users.find(id).is_some_and(|user| user.is_enabled()));
            if self.session.is_none() {
                // The auto-created local owner without a password keeps the
                // single-user start working even if the saved session is missing.
                if let Some(passwordless) = self.users.passwordless_account() {
                    self.session = Some(passwordless.id.clone());
                    let _ = users::save_session(&dir, &passwordless.id);
                }
            }
        } else {
            self.session = owner_id.clone();
            if let Some(error) = read_error {
                crate::applog::info(&format!("Local accounts could not be read: {error}"));
                self.toast(format!("Local accounts could not be read: {error}"), true);
            }
        }
    }

    pub fn current_user(&self) -> Option<&UserAccount> {
        self.session
            .as_deref()
            .and_then(|id| self.users.find(id))
            .filter(|user| user.is_enabled())
    }

    pub fn current_user_id(&self) -> String {
        self.current_user()
            .map(|user| user.id.clone())
            .unwrap_or_default()
    }

    pub fn current_username(&self) -> String {
        self.current_user()
            .map(|user| user.username.clone())
            .unwrap_or_else(|| "Not signed in".to_string())
    }

    /// Name of the account that owns a server, for headers and share tables.
    pub fn server_owner_name(&self, id: &str) -> String {
        self.cfg
            .find(id)
            .and_then(|server| self.users.find(&server.owner))
            .map(|user| user.username.clone())
            .unwrap_or_else(|| "Unassigned".to_string())
    }

    pub fn server_access(&self, id: &str) -> ServerAccess {
        let (Some(user), Some(server)) = (self.current_user(), self.cfg.find(id)) else {
            return ServerAccess::None;
        };
        users::server_access(
            user,
            &server.id,
            &server.owner,
            &self.cfg.shares,
            &self.cfg.members,
        )
    }

    pub fn can_view_server(&self, id: &str) -> bool {
        self.server_access(id).can_view()
    }

    pub fn can_control_server(&self, id: &str) -> bool {
        self.server_access(id).can_control()
    }

    pub fn can_settings_server(&self, id: &str) -> bool {
        self.server_access(id).can_settings()
    }

    pub fn can_manage_users_server(&self, id: &str) -> bool {
        self.server_access(id).can_manage_users()
    }

    pub fn can_manage_server(&self, id: &str) -> bool {
        self.server_access(id).can_manage()
    }

    /// Appends one audit entry for the signed-in account. Disk writes are off
    /// in the CLI and headless paths that never loaded local accounts.
    pub fn log_audit(
        &mut self,
        action: &str,
        target: impl Into<String>,
        detail: impl Into<String>,
    ) {
        let (name, id) = self
            .current_user()
            .map(|user| (user.username.clone(), user.id.clone()))
            .unwrap_or_else(|| ("Local user".to_string(), "local".to_string()));
        self.log_audit_as(&name, &id, action, target, detail);
    }

    pub fn log_audit_as(
        &mut self,
        actor: &str,
        actor_id: &str,
        action: &str,
        target: impl Into<String>,
        detail: impl Into<String>,
    ) {
        let entry = AuditEntry::new(actor, actor_id, action, target, detail);
        if self.identity_persisted {
            if let Err(error) = audit::append_in(&crate::model::data_dir(), &entry) {
                crate::applog::info(&format!("Audit log write failed: {error}"));
            }
        }
        self.users_ui.audit_entries.insert(0, entry);
        self.users_ui.audit_entries.truncate(audit::VIEW_LIMIT);
        self.users_ui.audit_loaded = true;
        self.users_ui.audit_revision = self.users_ui.audit_revision.wrapping_add(1);
    }

    pub fn refresh_audit(&mut self) {
        if self.identity_persisted {
            self.users_ui.audit_entries =
                audit::recent_in(&crate::model::data_dir(), audit::VIEW_LIMIT);
        }
        self.users_ui.audit_loaded = true;
        self.users_ui.audit_revision = self.users_ui.audit_revision.wrapping_add(1);
    }

    pub fn open_users(&mut self) {
        if self.current_user().is_none() {
            return;
        }
        self.users_ui.open = true;
        self.users_ui.error = None;
        self.users_ui.notice = None;
        self.users_ui.confirm_delete = None;
        self.users_ui.rename_for = None;
        self.users_ui.rename_value.clear();
        self.users_ui.password_for = None;
        self.users_ui.password_value.clear();
    }

    pub fn open_audit(&mut self) {
        if self.current_user().is_none() {
            return;
        }
        self.users_ui.audit_open = true;
        self.refresh_audit();
    }

    fn save_users(&mut self) -> Result<(), String> {
        if self.identity_persisted {
            self.users.save_to(&crate::model::data_dir())
        } else {
            Ok(())
        }
    }

    pub fn create_user_account(
        &mut self,
        username: &str,
        role: Role,
        password: &str,
    ) -> Result<(), String> {
        let actor = self
            .current_user()
            .cloned()
            .ok_or_else(|| "Sign in first.".to_string())?;
        if !users::can_create_role(&actor, role) {
            return Err("Your role cannot create that account type.".to_string());
        }
        if !actor.has_password() {
            return Err("Set your own password before adding another user.".to_string());
        }
        let previous = self.users.clone();
        let user = self.users.add_user(username, role, password)?;
        if let Err(error) = self.save_users() {
            self.users = previous;
            return Err(error);
        }
        self.log_audit(
            audit::action::USER_CREATE,
            &user.username,
            format!("Role: {}", role.label()),
        );
        Ok(())
    }

    pub fn change_user_role(&mut self, user_id: &str, role: Role) -> Result<(), String> {
        let actor = self
            .current_user()
            .cloned()
            .ok_or_else(|| "Sign in first.".to_string())?;
        let target = self
            .users
            .find(user_id)
            .cloned()
            .ok_or_else(|| "That account no longer exists.".to_string())?;
        let previous = self.users.clone();
        let old = self.users.set_role(&actor.id, user_id, role)?;
        if old == role {
            return Ok(());
        }
        if let Err(error) = self.save_users() {
            self.users = previous;
            return Err(error);
        }
        self.log_audit(
            audit::action::ROLE_CHANGE,
            &target.username,
            format!("{} -> {}", old.label(), role.label()),
        );
        Ok(())
    }

    pub fn rename_user_account(&mut self, user_id: &str, new_username: &str) -> Result<(), String> {
        let actor = self
            .current_user()
            .cloned()
            .ok_or_else(|| "Sign in first.".to_string())?;
        let target = self
            .users
            .find(user_id)
            .cloned()
            .ok_or_else(|| "That account no longer exists.".to_string())?;
        let previous = self.users.clone();
        let username = self.users.rename_user(&actor.id, user_id, new_username)?;
        if username == target.username {
            return Ok(());
        }
        if let Err(error) = self.save_users() {
            self.users = previous;
            return Err(error);
        }
        self.log_audit(
            audit::action::USER_RENAME,
            &username,
            format!("{} -> {}", target.username, username),
        );
        Ok(())
    }

    pub fn delete_user_account(&mut self, user_id: &str) -> Result<(), String> {
        let actor = self
            .current_user()
            .cloned()
            .ok_or_else(|| "Sign in first.".to_string())?;
        let previous_users = self.users.clone();
        let previous_shares = self.cfg.shares.clone();
        let previous_members = self.cfg.members.clone();
        let previous_invites = self.cfg.invites.clone();
        let removed = self.users.remove_user(&actor.id, user_id)?;
        let server_ids: Vec<String> = self.cfg.servers.iter().map(|s| s.id.clone()).collect();
        users::prune_access(
            &mut self.cfg.shares,
            &mut self.cfg.members,
            &mut self.cfg.invites,
            &self.users,
            &server_ids,
        );
        let shares_changed = self.cfg.shares != previous_shares
            || self.cfg.members != previous_members
            || self.cfg.invites != previous_invites;
        if let Err(error) = self.save_users() {
            self.users = previous_users;
            self.cfg.shares = previous_shares;
            self.cfg.members = previous_members;
            self.cfg.invites = previous_invites;
            return Err(error);
        }
        if shares_changed {
            if let Err(error) = self.cfg.try_save() {
                self.users = previous_users;
                self.cfg.shares = previous_shares;
                self.cfg.members = previous_members;
                self.cfg.invites = previous_invites;
                let _ = self.save_users();
                return Err(format!("could not save sharing: {error}"));
            }
        }
        self.log_audit(
            audit::action::USER_DELETE,
            &removed.username,
            format!("Role: {}", removed.role.label()),
        );
        Ok(())
    }

    pub fn reset_user_password(&mut self, user_id: &str, password: &str) -> Result<(), String> {
        let actor = self
            .current_user()
            .cloned()
            .ok_or_else(|| "Sign in first.".to_string())?;
        let target = self
            .users
            .find(user_id)
            .cloned()
            .ok_or_else(|| "That account no longer exists.".to_string())?;
        if !users::can_manage_user(&actor, &target) {
            return Err("You cannot change that account's password.".to_string());
        }
        let previous = self.users.clone();
        self.users.reset_password(&actor.id, user_id, password)?;
        if let Err(error) = self.save_users() {
            self.users = previous;
            return Err(error);
        }
        self.log_audit(
            audit::action::PASSWORD_SET,
            &target.username,
            "Password reset by another user; change required at next sign-in",
        );
        Ok(())
    }

    pub fn set_user_disabled(&mut self, user_id: &str, disabled: bool) -> Result<(), String> {
        let actor = self
            .current_user()
            .cloned()
            .ok_or_else(|| "Sign in first.".to_string())?;
        let target = self
            .users
            .find(user_id)
            .cloned()
            .ok_or_else(|| "That account no longer exists.".to_string())?;
        let previous = self.users.clone();
        self.users.set_disabled(&actor.id, user_id, disabled)?;
        if let Err(error) = self.save_users() {
            self.users = previous;
            return Err(error);
        }
        if disabled && self.identity_persisted {
            users::clear_account_sessions(&crate::model::data_dir(), user_id);
        }
        self.log_audit(
            if disabled {
                audit::action::USER_DISABLE
            } else {
                audit::action::USER_ENABLE
            },
            &target.username,
            if disabled {
                "Account disabled"
            } else {
                "Account enabled"
            },
        );
        Ok(())
    }

    pub fn change_own_password(&mut self, password: &str) -> Result<(), String> {
        let actor = self
            .current_user()
            .cloned()
            .ok_or_else(|| "Sign in first.".to_string())?;
        let previous = self.users.clone();
        self.users.set_password(&actor.id, password)?;
        if let Err(error) = self.save_users() {
            self.users = previous;
            return Err(error);
        }
        self.log_audit(
            audit::action::PASSWORD_SET,
            &actor.username,
            "Own password set",
        );
        Ok(())
    }

    pub fn sign_out(&mut self) -> Result<(), String> {
        let actor = self
            .current_user()
            .cloned()
            .ok_or_else(|| "No account is signed in.".to_string())?;
        if !actor.has_password() {
            return Err("Set a password for this account before signing out.".to_string());
        }
        self.log_audit(audit::action::SIGN_OUT, &actor.username, "Local session");
        if self.identity_persisted {
            users::clear_session(&crate::model::data_dir());
        }
        self.session = None;
        self.session_locked = false;
        self.users_ui.lock_password.clear();
        self.users_ui.lock_error = None;
        self.users_ui.open = false;
        self.users_ui.audit_open = false;
        self.update.settings_open = false;
        self.show_server_list = true;
        self.selected = None;
        self.tab = Tab::Console;
        self.console_input.clear();
        self.users_ui.login_username = actor.username.clone();
        self.users_ui.login_password.clear();
        self.users_ui.login_error = None;
        Ok(())
    }

    pub fn sign_in(&mut self, username: &str, password: &str) -> Result<(), String> {
        let user = self
            .users
            .authenticate(username, password)
            .ok_or_else(|| "Wrong user name or password.".to_string())?;
        self.session = Some(user.id.clone());
        self.session_locked = false;
        self.last_activity_at = self.now;
        self.users_ui.lock_password.clear();
        self.users_ui.lock_error = None;
        if self.identity_persisted {
            if let Err(error) = users::save_session(&crate::model::data_dir(), &user.id) {
                crate::applog::info(&format!("Could not save the local session: {error}"));
            }
        }
        self.log_audit(audit::action::SIGN_IN, &user.username, "Local session");
        self.users_ui.login_username.clear();
        self.users_ui.login_password.clear();
        self.users_ui.login_error = None;
        self.show_server_list = true;
        self.selected = None;
        self.tab = Tab::Console;
        Ok(())
    }

    /// Adds or changes a share. Only the server's owner or an Owner-role
    /// account can do this.
    pub fn set_server_share(
        &mut self,
        server_id: &str,
        user_id: &str,
        access: ShareLevel,
    ) -> Result<(), String> {
        let actor = self
            .current_user()
            .cloned()
            .ok_or_else(|| "Sign in first.".to_string())?;
        let server = self
            .cfg
            .find(server_id)
            .cloned()
            .ok_or_else(|| "That server no longer exists.".to_string())?;
        if !self.can_manage_server(server_id) {
            return Err(
                "Only the server owner or an owner-role account can share this server.".to_string(),
            );
        }
        let target = self
            .users
            .find(user_id)
            .cloned()
            .ok_or_else(|| "That account no longer exists.".to_string())?;
        if target.id == actor.id {
            return Err("You already have access to this server.".to_string());
        }
        if target.id == server.owner {
            return Err("That account already owns this server.".to_string());
        }
        if target.role == Role::Owner {
            return Err(
                "Accounts with the Owner role already have access to every server.".to_string(),
            );
        }
        if users::share_for(&self.cfg.shares, server_id, user_id)
            .is_some_and(|share| share.access == access)
        {
            return Ok(());
        }
        let previous_shares = self.cfg.shares.clone();
        let previous = users::set_share(&mut self.cfg.shares, server_id, user_id, access);
        if let Err(error) = self.cfg.try_save() {
            self.cfg.shares = previous_shares;
            return Err(format!("could not save sharing: {error}"));
        }
        let detail = match previous {
            Some(old) => format!("{}: {} -> {}", target.username, old.label(), access.label()),
            None => format!("Shared with {}: {}", target.username, access.label()),
        };
        self.log_audit(audit::action::SHARE_CHANGE, &server.name, detail);
        Ok(())
    }

    /// Creates a one-time expiring invite for an existing account and server
    /// role. The raw code is returned once and must be handed to that account.
    pub fn invite_server_member(
        &mut self,
        server_id: &str,
        username: &str,
        role: ServerRole,
        ttl_secs: i64,
    ) -> Result<String, String> {
        let actor = self
            .current_user()
            .cloned()
            .ok_or_else(|| "Sign in first.".to_string())?;
        let server = self
            .cfg
            .find(server_id)
            .cloned()
            .ok_or_else(|| "That server no longer exists.".to_string())?;
        let access = self.server_access(server_id);
        users::can_assign_role(access, role)?;
        if !(users::INVITE_MIN_TTL_SECS..=users::INVITE_MAX_TTL_SECS).contains(&ttl_secs) {
            return Err("Invite expiry must be 5 to 10080 minutes.".to_string());
        }
        let name = username.trim();
        if name.is_empty() || name.len() > 64 {
            return Err("Enter the name of an existing account to invite.".to_string());
        }
        let target = self
            .users
            .users
            .iter()
            .find(|user| user.is_enabled() && user.username.eq_ignore_ascii_case(name))
            .cloned()
            .ok_or_else(|| "No enabled account has that name.".to_string())?;
        if target.id == actor.id {
            return Err("You already have access to this server.".to_string());
        }
        if target.id == server.owner {
            return Err("That account already owns this server.".to_string());
        }
        if target.role == Role::Owner {
            return Err(
                "Accounts with the Owner role already have access to every server.".to_string(),
            );
        }
        if users::effective_role(
            &target.id,
            &server.owner,
            &self.cfg.shares,
            &self.cfg.members,
            server_id,
        )
        .is_some()
        {
            return Err("That account already has access. Change the role instead.".to_string());
        }
        let previous = self.cfg.invites.clone();
        let (_, code) = users::create_invite(
            &mut self.cfg.invites,
            server_id,
            &target,
            role,
            &actor.username,
            crate::schedule::unix_now(),
            ttl_secs,
        )?;
        if let Err(error) = self.cfg.try_save() {
            self.cfg.invites = previous;
            return Err(format!("could not save the invite: {error}"));
        }
        self.log_audit(
            audit::action::MEMBER_INVITE,
            &server.name,
            format!(
                "Invited {} as {} (one-time code, expires in {} minutes)",
                target.username,
                role.label(),
                ttl_secs / 60
            ),
        );
        Ok(code)
    }

    /// Accepts a one-time invite code for the signed-in account.
    pub fn accept_server_invite(&mut self, code: &str) -> Result<(String, ServerRole), String> {
        let actor = self
            .current_user()
            .cloned()
            .ok_or_else(|| "Sign in first.".to_string())?;
        let trimmed = code.trim();
        if trimmed.is_empty() || trimmed.len() > 128 {
            return Err("Enter an invite code.".to_string());
        }
        let Some(index) = self
            .cfg
            .invites
            .iter()
            .position(|invite| crate::node::token::hash_matches(&invite.code_hash, trimmed))
        else {
            return Err("That invite code is not valid or has expired.".to_string());
        };
        let invite = self.cfg.invites[index].clone();
        let Some(server) = self.cfg.find(&invite.server_id).cloned() else {
            self.cfg.invites.remove(index);
            let _ = self.cfg.try_save();
            return Err("That server no longer exists.".to_string());
        };
        let previous_invites = self.cfg.invites.clone();
        let previous_members = self.cfg.members.clone();
        let previous_shares = self.cfg.shares.clone();
        users::accept_invite(
            &mut self.cfg.invites,
            &mut self.cfg.members,
            &actor,
            &server.id,
            &server.owner,
            trimmed,
            crate::schedule::unix_now(),
        )?;
        users::remove_share(&mut self.cfg.shares, &server.id, &actor.id);
        if let Err(error) = self.cfg.try_save() {
            self.cfg.invites = previous_invites;
            self.cfg.members = previous_members;
            self.cfg.shares = previous_shares;
            return Err(format!("could not save the invite: {error}"));
        }
        self.log_audit(
            audit::action::MEMBER_ACCEPT,
            &server.name,
            format!("Joined with the {} role", invite.role.label()),
        );
        Ok((server.name, invite.role))
    }

    /// Changes one account's server role with the same hierarchy and last-owner
    /// rules as the web panel. The change is saved and audited.
    pub fn change_server_member_role(
        &mut self,
        server_id: &str,
        target_id: &str,
        role: ServerRole,
    ) -> Result<(), String> {
        let actor = self
            .current_user()
            .cloned()
            .ok_or_else(|| "Sign in first.".to_string())?;
        let server = self
            .cfg
            .find(server_id)
            .cloned()
            .ok_or_else(|| "That server no longer exists.".to_string())?;
        let target = self
            .users
            .find(target_id)
            .cloned()
            .ok_or_else(|| "That account no longer exists.".to_string())?;
        let access = self.server_access(server_id);
        let previous = users::effective_role(
            target_id,
            &server.owner,
            &self.cfg.shares,
            &self.cfg.members,
            server_id,
        );
        let owners = users::owner_count(&server.owner, &self.cfg.members, server_id);
        users::can_change_member(
            &actor.id,
            access,
            target_id,
            previous,
            Some(role),
            server.owner == target_id,
            owners,
        )?;
        if previous == Some(role) {
            return Ok(());
        }
        let previous_shares = self.cfg.shares.clone();
        let previous_members = self.cfg.members.clone();
        users::remove_share(&mut self.cfg.shares, server_id, target_id);
        users::set_member_role(
            &mut self.cfg.members,
            server_id,
            target_id,
            role,
            &actor.username,
            crate::schedule::unix_now(),
        );
        if let Err(error) = self.cfg.try_save() {
            self.cfg.shares = previous_shares;
            self.cfg.members = previous_members;
            return Err(format!("could not save the role change: {error}"));
        }
        self.log_audit(
            audit::action::MEMBER_ROLE,
            &server.name,
            format!(
                "{}: {} -> {}",
                target.username,
                previous.map(|role| role.label()).unwrap_or("none"),
                role.label()
            ),
        );
        Ok(())
    }

    /// Removes one account's access to a server. The last owner cannot be
    /// removed and every removal is audited.
    pub fn remove_server_member(&mut self, server_id: &str, target_id: &str) -> Result<(), String> {
        let actor = self
            .current_user()
            .cloned()
            .ok_or_else(|| "Sign in first.".to_string())?;
        let server = self
            .cfg
            .find(server_id)
            .cloned()
            .ok_or_else(|| "That server no longer exists.".to_string())?;
        let target = self
            .users
            .find(target_id)
            .cloned()
            .ok_or_else(|| "That account no longer exists.".to_string())?;
        let access = self.server_access(server_id);
        let previous = users::effective_role(
            target_id,
            &server.owner,
            &self.cfg.shares,
            &self.cfg.members,
            server_id,
        );
        let owners = users::owner_count(&server.owner, &self.cfg.members, server_id);
        users::can_change_member(
            &actor.id,
            access,
            target_id,
            previous,
            None,
            server.owner == target_id,
            owners,
        )?;
        let previous_shares = self.cfg.shares.clone();
        let previous_members = self.cfg.members.clone();
        users::remove_share(&mut self.cfg.shares, server_id, target_id);
        users::remove_member(&mut self.cfg.members, server_id, target_id);
        if let Err(error) = self.cfg.try_save() {
            self.cfg.shares = previous_shares;
            self.cfg.members = previous_members;
            return Err(format!("could not save the removal: {error}"));
        }
        self.log_audit(
            audit::action::MEMBER_REMOVE,
            &server.name,
            format!(
                "Removed {} ({})",
                target.username,
                previous.map(|role| role.label()).unwrap_or("no access")
            ),
        );
        Ok(())
    }

    pub fn remove_server_share(&mut self, server_id: &str, user_id: &str) -> Result<(), String> {
        let server = self
            .cfg
            .find(server_id)
            .cloned()
            .ok_or_else(|| "That server no longer exists.".to_string())?;
        if !self.can_manage_server(server_id) {
            return Err(
                "Only the server owner or an owner-role account can change sharing on this server."
                    .to_string(),
            );
        }
        let username = self
            .users
            .find(user_id)
            .map(|user| user.username.clone())
            .unwrap_or_else(|| "user".to_string());
        let previous_shares = self.cfg.shares.clone();
        if !users::remove_share(&mut self.cfg.shares, server_id, user_id) {
            return Err("That account has no share on this server.".to_string());
        }
        if let Err(error) = self.cfg.try_save() {
            self.cfg.shares = previous_shares;
            return Err(format!("could not save sharing: {error}"));
        }
        self.log_audit(
            audit::action::SHARE_CHANGE,
            &server.name,
            format!("Removed share for {username}"),
        );
        Ok(())
    }

    /// Records activity on the app clock. The idle timer counts from here.
    pub fn note_activity(&mut self) {
        self.last_activity_at = self.now;
    }

    /// Locks the signed-in session now. Accounts without a password are not
    /// locked because there is no password to ask for.
    pub fn lock_session(&mut self) {
        if self.session_locked {
            return;
        }
        let Some(user) = self.current_user().cloned() else {
            return;
        };
        if !user.has_password() {
            return;
        }
        self.session_locked = true;
        self.users_ui.lock_password.clear();
        self.users_ui.lock_error = None;
        self.log_audit(audit::action::SESSION_LOCK, &user.username, "Idle timeout");
        self.ctx.request_repaint();
    }

    /// Locks the session when the configured idle time has passed. Called on
    /// every tick, so background jobs keep running while the screen is locked.
    pub fn check_idle_lock(&mut self) {
        if self.session_locked {
            return;
        }
        let minutes = self.cfg.idle_lock_minutes;
        if minutes == 0 {
            return;
        }
        let Some(user) = self.current_user() else {
            return;
        };
        if !user.has_password() {
            return;
        }
        if self.last_activity_at <= 0.0 || self.last_activity_at > self.now {
            self.last_activity_at = self.now;
            return;
        }
        if self.now - self.last_activity_at >= f64::from(minutes) * 60.0 {
            self.lock_session();
        }
    }

    /// Checks the current account's password to unlock an idle session.
    pub fn unlock_session(&mut self, password: &str) -> Result<(), String> {
        if !self.session_locked {
            return Ok(());
        }
        let user = self
            .current_user()
            .cloned()
            .ok_or_else(|| "No account is signed in.".to_string())?;
        if !user.has_password() || !users::verify_password(&user.password_hash, password) {
            self.users_ui.lock_error = Some("Wrong password.".to_string());
            return Err("Wrong password.".to_string());
        }
        self.session_locked = false;
        self.last_activity_at = self.now;
        self.users_ui.lock_password.clear();
        self.users_ui.lock_error = None;
        self.log_audit(
            audit::action::SESSION_UNLOCK,
            &user.username,
            "Idle lock unlocked",
        );
        Ok(())
    }

    /// Moves one server to another local account. Only an Owner-role account
    /// may do this; the new owner's old share is dropped because ownership
    /// already grants full access. The change is audited with both names.
    pub fn transfer_server_ownership(
        &mut self,
        server_id: &str,
        user_id: &str,
    ) -> Result<(), String> {
        let actor = self
            .current_user()
            .cloned()
            .ok_or_else(|| "Sign in first.".to_string())?;
        if actor.role != Role::Owner {
            return Err("Only an owner-role account can transfer server ownership.".to_string());
        }
        let server = self
            .cfg
            .find(server_id)
            .cloned()
            .ok_or_else(|| "That server no longer exists.".to_string())?;
        let target = self
            .users
            .find(user_id)
            .cloned()
            .ok_or_else(|| "That account no longer exists.".to_string())?;
        if target.id == server.owner {
            return Err("That account already owns this server.".to_string());
        }
        let previous_owner = self
            .users
            .find(&server.owner)
            .map(|user| user.username.clone())
            .unwrap_or_else(|| "Unassigned".to_string());
        let previous_shares = self.cfg.shares.clone();
        if let Some(cfg) = self.cfg.find_mut(server_id) {
            cfg.owner = target.id.clone();
        }
        users::remove_share(&mut self.cfg.shares, server_id, &target.id);
        if let Err(error) = self.cfg.try_save() {
            if let Some(cfg) = self.cfg.find_mut(server_id) {
                cfg.owner = server.owner.clone();
            }
            self.cfg.shares = previous_shares;
            return Err(format!("could not save ownership: {error}"));
        }
        self.log_audit(
            audit::action::OWNER_TRANSFER,
            &server.name,
            format!("{} -> {}", previous_owner, target.username),
        );
        Ok(())
    }

    /// Checks and saves one file edit from the Files editor. View-only users
    /// get the same refusal as the UI, and a successful save enters the audit
    /// log with the file path.
    pub fn write_server_file(
        &mut self,
        id: &str,
        relative: &Path,
        original: &str,
        text: &str,
    ) -> Result<(), String> {
        if !self.can_control_server(id) {
            return Err("You have view-only access to this server.".to_string());
        }
        let cfg = self
            .cfg
            .find(id)
            .cloned()
            .ok_or_else(|| "That server is no longer in the list.".to_string())?;
        let node = self.node_for_server(id)?;
        node.write_file(&cfg.dir, relative, original, text)?;
        self.log_audit(
            audit::action::FILE_EDIT,
            &cfg.name,
            format!("Saved {}", crate::files::display_relative(relative)),
        );
        Ok(())
    }

    /// Adopts every server that kept running after the last Crafthost session.
    /// A saved PID is trusted only when its process creation time also matches;
    /// anything else is reported as an unexpected stop with the log tail.
    fn reattach_saved_servers(&mut self) {
        for cfg in self.cfg.servers.clone() {
            let state = match process_state::load(&cfg.id) {
                Ok(Some(state)) => state,
                Ok(None) => continue,
                Err(error) => {
                    process_state::discard(&cfg.id);
                    self.toast(
                        format!("A saved server state was unreadable and was removed: {error}"),
                        true,
                    );
                    continue;
                }
            };
            if state.id != cfg.id || state.dir != cfg.dir {
                // The entry no longer describes the saved process.
                process_state::discard(&cfg.id);
                continue;
            }
            // This runtime owns the same folder the state was loaded from, so
            // stopping a reattached server removes the real state file.
            let mut runtime = Runtime::with_state_dir(&self.ctx, process_state::state_dir());
            runtime.set_console_helper(self.console_helper.clone());
            match process_state::check(&state) {
                process_state::ProcessCheck::Alive => {
                    runtime.reattach(&cfg, &state);
                    let mirror = runtime.mirror();
                    self.runtimes.insert(cfg.id.clone(), runtime);
                    self.node.attach_runtime(&cfg.id, mirror);
                    if let Some(ui) = self.server_ui.get_mut(&cfg.id) {
                        ui.started_port = Some(state.port);
                    }
                    self.toast(
                        format!(
                            "Reattached to {} (PID {}). Servers keep running when Crafthost closes.",
                            cfg.name, state.pid
                        ),
                        false,
                    );
                }
                check => {
                    let reason = match check {
                        process_state::ProcessCheck::Missing => "the process is gone",
                        process_state::ProcessCheck::StartTimeChanged => {
                            "the PID now belongs to a different process"
                        }
                        process_state::ProcessCheck::Alive => unreachable!(),
                    };
                    runtime.recover_stopped(&cfg, &state, reason);
                    let mirror = runtime.mirror();
                    self.runtimes.insert(cfg.id.clone(), runtime);
                    self.node.attach_runtime(&cfg.id, mirror);
                    process_state::discard(&cfg.id);
                    self.toast(
                        format!(
                            "{} stopped unexpectedly while Crafthost was closed. Its last log lines are in the console.",
                            cfg.name
                        ),
                        true,
                    );
                }
            }
        }
    }

    pub(crate) fn set_console_helper(&mut self, helper: Option<std::path::PathBuf>) {
        self.console_helper = helper.clone();
        for runtime in self.runtimes.values_mut() {
            runtime.set_console_helper(helper.clone());
        }
    }

    pub fn runtime(&mut self, id: &str) -> &mut Runtime {
        let ctx = self.ctx.clone();
        let node = Arc::clone(&self.node);
        let remote = self.server_is_remote(id);
        let helper = self.console_helper.clone();
        let runtime = self.runtimes.entry(id.to_string()).or_insert_with(|| {
            let mut runtime = Runtime::new(&ctx);
            runtime.set_console_helper(helper);
            runtime
        });
        if remote {
            runtime.set_remote(true);
        } else {
            node.attach_runtime(id, runtime.mirror());
        }
        runtime
    }

    /// Makes sure the node holds a handle on an app-owned runtime, including
    /// runtimes inserted directly by tests. Remote servers have no local node
    /// runtime to attach; the panel keeps their mirror only.
    fn sync_node_runtime(&self, id: &str) {
        if self.server_is_remote(id) {
            return;
        }
        if let Some(runtime) = self.runtimes.get(id) {
            self.node.attach_runtime(id, runtime.mirror());
        }
    }

    /// True when this server record points at an enrolled remote node.
    /// Moves one stopped server to another node from the desktop Settings
    /// card, using the same chunked copy and target folder checks as the web
    /// panel.
    pub fn move_server_to_node(
        &mut self,
        id: &str,
        target_node_id: &str,
        folder: &str,
    ) -> Result<String, String> {
        let can_manage = self
            .current_user()
            .is_some_and(crate::users::can_manage_nodes);
        if !can_manage {
            return Err("Only an owner or admin can move a server to another node.".to_string());
        }
        let server = self
            .cfg
            .find(id)
            .cloned()
            .ok_or_else(|| "That server is no longer in the list.".to_string())?;
        let local_id = self.node_identity.id.clone();
        let target_id = {
            let raw = target_node_id.trim();
            if raw.is_empty() || raw == node::LOCAL_NODE_ID || raw == local_id {
                local_id.clone()
            } else {
                raw.to_string()
            }
        };
        let current_id = server.routing_node_id(&local_id);
        if target_id == current_id {
            return Err("That server already runs on this node.".to_string());
        }
        let folder = folder.trim().to_string();
        let target_dir = std::path::PathBuf::from(&folder);
        if let Some(problem) = crate::wizard::node_folder_problem(&target_dir) {
            return Err(problem);
        }
        let source = self.node_for_server(id)?;
        let target: Arc<dyn node::Node> = if target_id == local_id {
            Arc::clone(&self.node)
        } else {
            self.node_client_for_id(&target_id)?
        };
        source
            .health()
            .map_err(|error| format!("The current node is offline: {error}"))?;
        target
            .health()
            .map_err(|error| format!("The target node is offline: {error}"))?;
        if source.status(id).is_active() {
            return Err(format!(
                "Stop {} before moving it to another node.",
                server.name
            ));
        }

        let mut dirs: Vec<std::path::PathBuf> = Vec::new();
        let mut files: Vec<(std::path::PathBuf, u64)> = Vec::new();
        crate::panel_service::PanelService::collect_move_tree(
            source.as_ref(),
            &server.dir,
            std::path::Path::new(""),
            &mut dirs,
            &mut files,
        )?;
        if let Some((relative, _)) = files
            .iter()
            .find(|(_, size)| *size > crate::files::MAX_TRANSFER_BYTES)
        {
            return Err(format!(
                "{} is larger than the {} MiB move limit. Move that file by hand.",
                relative.display(),
                crate::files::MAX_TRANSFER_BYTES / (1024 * 1024)
            ));
        }
        target.ensure_server_folder(&target_dir)?;
        for dir in &dirs {
            let parent = dir.parent().unwrap_or_else(|| std::path::Path::new(""));
            let name = dir
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            target.create_folder(&target_dir, parent, &name)?;
        }
        for (index, (relative, _)) in files.iter().enumerate() {
            let upload_id =
                crate::panel_service::PanelService::move_upload_id(index as u64, relative);
            let mut offset = 0u64;
            loop {
                let chunk = source.download_file_chunk(
                    &server.dir,
                    relative,
                    offset,
                    crate::files::TRANSFER_CHUNK_BYTES as u32,
                )?;
                let last = chunk.eof;
                let next = target.upload_file_chunk(node::FileUploadRequest {
                    root: target_dir.clone(),
                    relative: relative.clone(),
                    upload_id: upload_id.clone(),
                    offset: chunk.offset,
                    total: chunk.total,
                    data: chunk.data,
                    last,
                })?;
                if last {
                    break;
                }
                if next <= offset {
                    return Err(format!(
                        "The copy of {} stopped before the end.",
                        relative.display()
                    ));
                }
                offset = next;
            }
        }
        let node_label = if target_id == local_id {
            "This computer".to_string()
        } else {
            self.nodes
                .find(&target_id)
                .map(|record| record.name.clone())
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| target_id.clone())
        };
        let Some(target_server) = self.cfg.find_mut(id) else {
            return Err("That server is no longer in the list.".to_string());
        };
        target_server.node_id = if target_id == local_id {
            String::new()
        } else {
            target_id
        };
        target_server.dir = target_dir;
        target_server.java_path.clear();
        self.cfg.save();
        Ok(format!(
            "{} moved to {}. Start it there when you are ready.",
            server.name, node_label
        ))
    }

    pub fn server_is_remote(&self, id: &str) -> bool {
        self.cfg
            .find(id)
            .is_some_and(|cfg| !cfg.is_local_node(&self.node_identity.id))
    }

    pub fn server_node_id(&self, id: &str) -> String {
        self.cfg
            .find(id)
            .map(|cfg| cfg.routing_node_id(&self.node_identity.id))
            .unwrap_or_else(|| node::LOCAL_NODE_ID.to_string())
    }

    fn remote_record_for(&self, id: &str) -> Option<&node::NodeRecord> {
        let cfg = self.cfg.find(id)?;
        if cfg.is_local_node(&self.node_identity.id) {
            return None;
        }
        self.nodes.find(cfg.node_id.trim())
    }

    pub fn server_last_contact(&self, id: &str) -> Option<i64> {
        let record = self.remote_record_for(id)?;
        let health = self
            .node_health
            .contact(record.id.trim())
            .map(|contact| contact.last_contact)
            .unwrap_or(0);
        Some(record.last_seen.max(health))
    }

    pub fn server_last_contact_label(&self, id: &str) -> String {
        match self.server_last_contact(id) {
            Some(seconds) if seconds > 0 => chrono::DateTime::from_timestamp(seconds, 0)
                .map(|utc| {
                    utc.with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M")
                        .to_string()
                })
                .unwrap_or_else(|| format!("{seconds}")),
            _ => "never".to_string(),
        }
    }

    /// True when a remote server's node is missing, disabled or offline. Local
    /// servers are always available.
    pub fn server_node_offline(&self, id: &str) -> bool {
        let Some(cfg) = self.cfg.find(id) else {
            return false;
        };
        if cfg.is_local_node(&self.node_identity.id) {
            return false;
        }
        let node_id = cfg.node_id.trim();
        let Some(record) = self.nodes.find(node_id) else {
            return true;
        };
        if record.is_disabled() {
            return true;
        }
        if let Some(contact) = self.node_health.contact(node_id) {
            if contact.online == Some(false) {
                return true;
            }
            if contact.online == Some(true) {
                return false;
            }
        }
        matches!(
            record.status,
            node::NodeStatus::Offline | node::NodeStatus::Unknown
        )
    }

    /// A user-facing reason when a remote server cannot be used right now.
    pub fn server_offline_reason(&self, id: &str) -> Option<String> {
        if !self.server_node_offline(id) {
            return None;
        }
        let name = self
            .cfg
            .find(id)
            .map(|cfg| cfg.name.clone())
            .unwrap_or_else(|| id.to_string());
        let cfg = self.cfg.find(id)?;
        let node_id = cfg.node_id.trim();
        let last = self.server_last_contact_label(id);
        if let Some(record) = self.nodes.find(node_id) {
            if record.is_disabled() {
                return Some(format!(
                    "The node for {name} is disabled. Last contact: {last}."
                ));
            }
            Some(format!(
                "The node for {name} is offline ({}, last contact: {last}).",
                record.name
            ))
        } else {
            Some(format!(
                "The node for {name} is not enrolled. Last contact: {last}."
            ))
        }
    }

    /// Returns the node client for one node id. The local id and an empty id
    /// address the local node; remote ids use the enrolled record and are
    /// refused while the node is disabled or offline.
    pub fn node_client_for_id(&self, node_id: &str) -> Result<Arc<dyn Node>, String> {
        let node_id = node_id.trim();
        if node_id.is_empty() || node_id == node::LOCAL_NODE_ID || node_id == self.node_identity.id
        {
            return Ok(Arc::clone(&self.node));
        }
        let record = self
            .nodes
            .find(node_id)
            .ok_or_else(|| format!("The node {node_id} is not enrolled."))?
            .clone();
        if record.is_disabled() {
            return Err(format!("The node {} is disabled.", record.name));
        }
        if record.status == node::NodeStatus::Offline {
            return Err(format!("The node {} is offline.", record.name));
        }
        if let Some(contact) = self.node_health.contact(node_id) {
            if contact.online == Some(false) {
                return Err(format!(
                    "The node {} is offline: {}",
                    record.name,
                    contact
                        .last_error
                        .unwrap_or_else(|| format!("{} did not answer", record.name))
                ));
            }
        }
        let panel_token = self.panel_token()?;
        let target = node::NodeTarget {
            address: record.address,
            certificate_fingerprint: record.certificate_fingerprint,
        };
        Ok(Arc::new(node::RemoteNode::new(
            node_id.to_string(),
            Arc::clone(&self.node_health),
            Arc::clone(&self.node_transport),
            target,
            record.token_hash,
            panel_token.as_str().to_string(),
        )))
    }

    /// Returns the node client for this server. Local servers get the existing
    /// local node. Remote servers get an authenticated remote client pinned to
    /// the enrolled record, and are refused while their node is offline.
    pub fn node_for_server(&self, id: &str) -> Result<Arc<dyn Node>, String> {
        let Some(cfg) = self.cfg.find(id) else {
            return Err("That server is no longer in the list.".to_string());
        };
        if cfg.is_local_node(&self.node_identity.id) {
            return Ok(Arc::clone(&self.node));
        }
        if let Some(reason) = self.server_offline_reason(id) {
            return Err(reason);
        }
        let node_id = cfg.node_id.trim().to_string();
        let record = self
            .nodes
            .find(&node_id)
            .ok_or_else(|| format!("The node for {} is not enrolled.", cfg.name))?
            .clone();
        let panel_token = self.panel_token()?;
        let target = node::NodeTarget {
            address: record.address,
            certificate_fingerprint: record.certificate_fingerprint,
        };
        Ok(Arc::new(node::RemoteNode::new(
            node_id,
            Arc::clone(&self.node_health),
            Arc::clone(&self.node_transport),
            target,
            record.token_hash,
            panel_token.as_str().to_string(),
        )))
    }

    fn read_server_properties(
        &self,
        id: &str,
        cfg: &crate::model::ServerConfig,
    ) -> Result<Properties, String> {
        if !self.server_is_remote(id) {
            return Ok(Properties::load(&cfg.dir));
        }
        let node = self.node_for_server(id)?;
        match node.read_file(&cfg.dir, Path::new("server.properties")) {
            Ok(text) => Ok(Properties::from_text(&text)),
            Err(error)
                if error.to_lowercase().contains("no such file")
                    || error.to_lowercase().contains("not found")
                    || error.to_lowercase().contains("could not read") =>
            {
                Ok(Properties::default())
            }
            Err(error) => Err(error),
        }
    }

    fn sync_node_health(&mut self) {
        let snapshot = self.node_health.snapshot();
        let mut changed = false;
        let mut went_offline: Vec<(String, String, i64, String)> = Vec::new();
        let mut came_online: Vec<(String, String)> = Vec::new();
        for record in &mut self.nodes.nodes {
            if record.is_disabled() {
                continue;
            }
            let Some(contact) = snapshot.get(&record.id) else {
                continue;
            };
            match contact.online {
                Some(true) => {
                    let status_changed = record.status != node::NodeStatus::Online;
                    if status_changed {
                        record.status = node::NodeStatus::Online;
                        came_online.push((record.id.clone(), record.name.clone()));
                    }
                    let seen_changed = contact.last_contact > record.last_seen;
                    if seen_changed {
                        record.last_seen = contact.last_contact;
                    }
                    let version_changed = contact.agent_version != record.agent_version
                        || (contact.protocol_version != 0
                            && contact.protocol_version != record.protocol_version);
                    if !contact.agent_version.is_empty() {
                        record.agent_version = contact.agent_version.clone();
                    }
                    if contact.protocol_version != 0 {
                        record.protocol_version = contact.protocol_version;
                    }
                    changed |= status_changed || seen_changed || version_changed;
                }
                Some(false) if record.status != node::NodeStatus::Offline => {
                    record.status = node::NodeStatus::Offline;
                    changed = true;
                    let since = if contact.offline_since > 0 {
                        contact.offline_since
                    } else {
                        contact.last_attempt
                    };
                    went_offline.push((
                        record.id.clone(),
                        record.name.clone(),
                        since,
                        contact
                            .last_error
                            .clone()
                            .unwrap_or_else(|| "the node did not answer".to_string()),
                    ));
                }
                Some(false) | None => {}
            }
        }
        if changed && self.identity_persisted {
            let _ = self.nodes.save(&crate::model::data_dir());
        }
        for (id, name, since, error) in went_offline {
            let since = format_node_time(since);
            self.toast(
                format!(
                    "Node {name} is offline since {since}: {error}. Its servers keep their last known state until the node returns."
                ),
                true,
            );
            crate::notify::push_config(
                &mut self.cfg,
                self.schedule_now,
                crate::notify::NotificationKind::Node,
                "",
                &name,
                &format!("Node offline: {name}"),
                &format!("Offline since {since}: {error}"),
                &format!("node-{id}-offline-{}", self.schedule_now / 60),
            );
            self.log_audit(
                audit::action::NODE_OFFLINE,
                name,
                format!("Offline since {since}: {error}"),
            );
        }
        for (id, name) in came_online {
            crate::notify::push_config(
                &mut self.cfg,
                self.schedule_now,
                crate::notify::NotificationKind::Node,
                "",
                &name,
                &format!("Node online: {name}"),
                "The node answers again. Its servers can be controlled.",
                &format!("node-{id}-online-{}", self.schedule_now),
            );
            self.log_audit(audit::action::NODE_ONLINE, name, "Node is online");
        }
    }

    /// Writes the currently filtered audit entries to a CSV or JSON file in
    /// the app data folder and keeps the reason in the audit log. Filters apply
    /// to the newest 500 loaded entries; `audit.jsonl` keeps the full log.
    pub fn export_audit(&mut self, json: bool) {
        let now = audit::unix_now();
        let entries = audit::filter_entries(
            &self.users_ui.audit_entries,
            &self.users_ui.audit_user,
            &self.users_ui.audit_action,
            self.users_ui.audit_range,
            now,
        );
        let extension = if json { "json" } else { "csv" };
        let filtering = !self.users_ui.audit_user.is_empty()
            || !self.users_ui.audit_action.is_empty()
            || self.users_ui.audit_range != audit::TimeRange::All;
        let path = crate::model::data_dir()
            .join(format!("audit-export-{}.{extension}", audit::unix_now()));
        let text = if json {
            match audit::export_json(&entries) {
                Ok(text) => text,
                Err(error) => {
                    self.toast(error, true);
                    return;
                }
            }
        } else {
            audit::export_csv(&entries)
        };
        if let Some(parent) = path.parent() {
            if let Err(error) = fs::create_dir_all(parent) {
                self.toast(format!("Could not create the export folder: {error}"), true);
                return;
            }
        }
        match fs::write(&path, text) {
            Ok(()) => {
                self.log_audit(
                    audit::action::AUDIT_EXPORT,
                    path.display().to_string(),
                    format!(
                        "Exported {} {}entries as {extension}",
                        entries.len(),
                        if filtering { "filtered " } else { "" }
                    ),
                );
                self.toast(format!("Audit log exported to {}", path.display()), false);
            }
            Err(error) => self.toast(format!("Could not export the audit log: {error}"), true),
        }
    }

    /// Saves the retention setting and removes entries older than that window.
    pub fn apply_audit_retention(&mut self, days: u32) {
        self.cfg.audit_retention_days = days;
        self.cfg.save();
        let mut removed = 0usize;
        if self.identity_persisted {
            let now = audit::unix_now();
            let result = crate::panel::update(&crate::model::data_dir(), |data| {
                removed = audit::prune_entries(&mut data.audit, days, now);
                Ok(())
            });
            if let Err(error) = result {
                self.toast(format!("Could not prune the audit log: {error}"), true);
                return;
            }
        }
        self.refresh_audit();
        self.log_audit(
            audit::action::AUDIT_PRUNE,
            if days == 0 {
                "Keep all entries".to_string()
            } else {
                format!("Keep {days} days")
            },
            format!("Removed {removed} old entries"),
        );
        self.toast(
            if days == 0 {
                "Audit retention is off; every entry is kept.".to_string()
            } else {
                format!("Audit retention set to {days} days; removed {removed} old entries.")
            },
            false,
        );
    }

    fn probe_node_transport(&self, node_id: &str) -> Result<(), String> {
        let Some(record) = self.nodes.find(node_id).cloned() else {
            return Err("That node is not enrolled.".to_string());
        };
        if record.is_disabled() {
            return Err("This node is disabled.".to_string());
        }
        let panel_token = self.panel_token()?;
        let target = node::NodeTarget {
            address: record.endpoint(),
            certificate_fingerprint: record.certificate_fingerprint.clone(),
        };
        let result = self.node_transport.call(
            &target,
            &record.token_hash,
            panel_token.as_str(),
            &node::health_request(),
        );
        match result {
            Ok(response) => match node::reply_from_wire(response) {
                Ok(node::NodeReply::Health(info)) => {
                    let now = schedule::unix_now();
                    self.node_health.record_health_success(node_id, now, &info);
                    Ok(())
                }
                Ok(_) => {
                    let error = "the node returned an unexpected health reply".to_string();
                    self.node_health.record_failure(node_id, &error);
                    Err(error)
                }
                Err(error) => {
                    self.node_health.record_failure(node_id, &error);
                    Err(error)
                }
            },
            Err(error) => {
                self.node_health.record_failure(node_id, &error);
                Err(error)
            }
        }
    }

    pub(crate) fn probe_node_internal(&mut self, node_id: &str) -> Result<(), String> {
        self.node_probe_at
            .insert(node_id.to_string(), Instant::now());
        let result = self.probe_node_transport(node_id);
        self.sync_node_health();
        result
    }

    /// Probes one remote node and brings it back online without a restart.
    pub fn reconnect_node(&mut self, node_id: &str) -> Result<(), String> {
        self.require_node_manager()?;
        let result = self.probe_node_internal(node_id);
        match &result {
            Ok(()) => {
                let name = self
                    .nodes
                    .find(node_id)
                    .map(|record| record.name.clone())
                    .unwrap_or_else(|| node_id.to_string());
                self.nodes_ui.notice = Some(format!("Node {name} is online again."));
                self.log_audit(audit::action::NODE_TEST, name, "Reconnected to the node");
                self.poll_remote_nodes();
            }
            Err(error) => {
                self.nodes_ui.error = Some(error.clone());
            }
        }
        result
    }

    fn refresh_remote_server_internal(&mut self, id: &str) {
        if !self.server_is_remote(id) || self.server_node_offline(id) {
            return;
        }
        let node = match self.node_for_server(id) {
            Ok(node) => node,
            Err(_) => return,
        };
        let status_reply = node.execute(node::NodeRequest::Status {
            server_id: id.to_string(),
        });
        match status_reply {
            Ok(node::NodeReply::Status(status)) => {
                let runtime = self.runtime(id);
                runtime.set_remote(true);
                runtime.apply_remote_status(status);
            }
            Ok(_) => {}
            Err(_) => {
                self.sync_node_health();
                return;
            }
        }
        let cursor = self
            .server_ui
            .get(id)
            .map(|state| state.remote_console_cursor)
            .unwrap_or(0);
        if let Ok(node::NodeReply::Console {
            lines,
            cursor: next,
            reset,
        }) = node.execute(node::NodeRequest::Console {
            server_id: id.to_string(),
            after_seq: cursor,
        }) {
            let runtime = self.runtime(id);
            runtime.set_remote(true);
            runtime.apply_remote_console(&lines, reset);
            let state = self.server_ui.entry(id.to_string()).or_default();
            state.remote_console_cursor = next;
        }
        if let Ok(node::NodeReply::Players {
            players,
            online_count,
            ..
        }) = node.execute(node::NodeRequest::Players {
            server_id: id.to_string(),
        }) {
            let runtime = self.runtime(id);
            runtime.set_remote(true);
            runtime.apply_remote_players(players, online_count);
        }
        let server_dir = self
            .cfg
            .find(id)
            .map(|server| server.dir.clone())
            .unwrap_or_default();
        if let Ok(node::NodeReply::ServerUsage(usage)) =
            node.execute(node::NodeRequest::ServerUsage {
                server_id: id.to_string(),
                server_dir,
            })
        {
            self.dashboard.record_remote(id, &usage);
        }
        self.sync_node_health();
    }

    /// Polls remote node status, console replay and players for one server.
    pub fn refresh_remote_server(&mut self, id: &str) {
        self.refresh_remote_server_internal(id);
    }

    /// Refreshes every reachable remote server once. Used by the TUI loop so
    /// remote status and console lines stay current without the desktop frame.
    pub fn refresh_remote_servers(&mut self) {
        self.refresh_remote_servers_only();
    }

    fn node_probe_interval(&self, node_id: &str, now: Instant) -> Duration {
        let _ = now;
        let offline = self
            .node_health
            .contact(node_id)
            .is_some_and(|c| c.online == Some(false))
            || self.nodes.find(node_id).is_some_and(|record| {
                matches!(
                    record.status,
                    node::NodeStatus::Offline | node::NodeStatus::Unknown
                )
            });
        if offline {
            self.node_health.probe_backoff(node_id)
        } else {
            Duration::from_secs(5)
        }
    }

    /// Applies completed background health probes. Runs once per frame and
    /// never blocks the UI thread on a remote connection.
    fn poll_node_health_results(&mut self) {
        let Some(result) = self.node_health_job.take() else {
            return;
        };
        let Ok(results) = result else {
            return;
        };
        let now = schedule::unix_now();
        for (node_id, outcome) in results {
            match outcome {
                Ok(info) => self.node_health.record_health_success(&node_id, now, &info),
                Err(error) => self.node_health.record_failure_at(&node_id, &error, now),
            }
        }
        self.sync_node_health();
    }

    /// Local servers are checked from their folder; remote servers carry their
    /// online node client. A server on an offline or missing node is skipped
    /// quietly until the node is back.
    fn server_update_targets(
        &self,
    ) -> Vec<(
        crate::model::ServerConfig,
        Option<Arc<dyn crate::node::Node>>,
    )> {
        let local_id = self.node_identity.id.clone();
        let mut servers = Vec::new();
        for server in &self.cfg.servers {
            if server.is_local_node(&local_id) {
                servers.push((server.clone(), None));
                continue;
            }
            if let Ok(node) = self.node_client_for_id(&server.node_id) {
                servers.push((server.clone(), Some(node)));
            }
        }
        servers
    }

    /// Runs the server software update check at app start and then every six
    /// hours. Local servers are read directly, remote servers through their
    /// node. Results feed the Dashboard notice and one in-app notification per
    /// available update. Headless tests skip the network pass.
    fn tick_server_updates(&mut self) {
        if let Some(Ok(list)) = self.server_update_check.take() {
            {
                for (id, outcome) in list {
                    let Ok(info) = outcome else {
                        continue;
                    };
                    if info.available {
                        let name = self
                            .cfg
                            .find(&id)
                            .map(|server| server.name.clone())
                            .unwrap_or_else(|| id.clone());
                        let key = format!(
                            "update-{}-{}-{}-{}",
                            id,
                            info.software,
                            info.latest_version,
                            info.latest_build.unwrap_or(0)
                        );
                        let title = format!("Server update available: {name}");
                        crate::notify::push_config(
                            &mut self.cfg,
                            self.schedule_now,
                            crate::notify::NotificationKind::ServerUpdate,
                            &id,
                            &name,
                            &title,
                            &info.summary,
                            &key,
                        );
                    }
                    self.server_updates.insert(id, info);
                }
            }
        }
        if !self.identity_persisted || self.server_update_check.running() {
            return;
        }
        if self.schedule_now - self.last_server_update_check < 6 * 60 * 60 {
            return;
        }
        self.last_server_update_check = self.schedule_now;
        let servers = self.server_update_targets();
        if servers.is_empty() {
            return;
        }
        let now = self.schedule_now;
        self.server_update_check.spawn(move || {
            let sources = crate::software::Sources::default();
            Ok(servers
                .into_iter()
                .map(|(server, node)| {
                    let info = match node {
                        Some(node) => {
                            crate::server_update::check(&server, node.as_ref(), &sources, now)
                        }
                        None => crate::server_update::check_local(&server, &sources, now),
                    };
                    (server.id.clone(), info)
                })
                .collect())
        });
    }

    /// Starts one background probe for every node whose next check is due.
    /// Healthy nodes are checked every five seconds, failed nodes use the
    /// reconnect backoff.
    fn schedule_node_health_probes(&mut self) {
        if self.node_health_job.running() {
            return;
        }
        let now = Instant::now();
        let mut due_records = Vec::new();
        for record in &self.nodes.nodes {
            if record.is_disabled() {
                continue;
            }
            let interval = self.node_probe_interval(&record.id, now);
            let due = self
                .node_probe_at
                .get(&record.id)
                .is_none_or(|at| now.duration_since(*at) >= interval);
            if due {
                due_records.push(record.clone());
            }
        }
        if due_records.is_empty() {
            return;
        }
        let Ok(panel_token) = self.panel_token() else {
            return;
        };
        for record in &due_records {
            self.node_probe_at.insert(record.id.clone(), now);
        }
        let transport = Arc::clone(&self.node_transport);
        self.node_health_job.spawn(move || {
            let mut results = Vec::with_capacity(due_records.len());
            for record in due_records {
                let target = node::NodeTarget {
                    address: record.endpoint(),
                    certificate_fingerprint: record.certificate_fingerprint.clone(),
                };
                let outcome = transport
                    .call(
                        &target,
                        &record.token_hash,
                        panel_token.as_str(),
                        &node::health_request(),
                    )
                    .and_then(node::reply_from_wire)
                    .and_then(|reply| match reply {
                        node::NodeReply::Health(info) => Ok(info),
                        _ => Err("the node returned an unexpected health reply".to_string()),
                    });
                results.push((record.id.clone(), outcome));
            }
            Ok(results)
        });
    }

    fn refresh_remote_servers_only(&mut self) {
        let server_ids: Vec<String> = self
            .cfg
            .servers
            .iter()
            .filter(|cfg| !cfg.is_local_node(&self.node_identity.id))
            .map(|cfg| cfg.id.clone())
            .collect();
        for id in server_ids {
            if !self.server_node_offline(&id) {
                self.refresh_remote_server_internal(&id);
            }
        }
    }

    /// Polls enrolled nodes and every remote server synchronously. Kept for
    /// manual reconnect actions and headless tests; the frame tick uses the
    /// background health job instead so an unreachable node never blocks a
    /// frame.
    pub fn poll_remote_nodes(&mut self) {
        let node_ids: Vec<String> = self
            .nodes
            .nodes
            .iter()
            .filter(|record| !record.is_disabled())
            .map(|record| record.id.clone())
            .collect();
        let now = Instant::now();
        for node_id in node_ids {
            let interval = self.node_probe_interval(&node_id, now);
            let due = self
                .node_probe_at
                .get(&node_id)
                .is_none_or(|at| now.duration_since(*at) >= interval);
            if due {
                let _ = self.probe_node_internal(&node_id);
            }
        }
        self.sync_node_health();
        self.refresh_remote_servers_only();
    }

    pub fn status_of(&self, id: &str) -> Status {
        self.runtimes
            .get(id)
            .map(|r| r.status())
            .unwrap_or(Status::Stopped)
    }

    /// The runtime's own status, not the snapshot refreshed at the top of a
    /// frame. Confirmation must see a JVM that started after that refresh,
    /// including a JVM belonging to another config for the same folder.
    pub fn live_status_of(&self, id: &str) -> Status {
        let Some(dir) = self.dir_key(id) else {
            return Status::Stopped;
        };
        for cfg in &self.cfg.servers {
            if self.dir_key(&cfg.id).as_ref() != Some(&dir) {
                continue;
            }
            if let Some(runtime) = self.runtimes.get(&cfg.id) {
                let status = runtime.live_status();
                if status.is_active() {
                    return status;
                }
            }
        }
        Status::Stopped
    }

    /// The scheduler's snapshot status. A duplicate config points at a folder
    /// whose JVM can run under another config id, so it follows that entry's
    /// snapshot. The frame snapshot is kept (not the live child status) because
    /// a due restart must be executed and then aborted honestly when the JVM
    /// stopped after the snapshot.
    fn schedule_status_of(&self, id: &str) -> Status {
        let own = self.status_of(id);
        if own == Status::Running {
            return own;
        }
        let Some(dir) = self.dir_key(id) else {
            return own;
        };
        for cfg in &self.cfg.servers {
            if cfg.id != id
                && self.dir_key(&cfg.id).as_ref() == Some(&dir)
                && self.status_of(&cfg.id) == Status::Running
            {
                return Status::Running;
            }
        }
        own
    }

    fn dir_key(&self, id: &str) -> Option<PathBuf> {
        self.cfg.find(id).map(|cfg| canonical_dir(&cfg.dir))
    }

    /// Picks the runtime that actually owns this folder. Configs can point at
    /// the same directory, and a save must reach the live JVM even when it was
    /// started from the other config.
    pub(crate) fn runtime_id_for_live_server(&self, id: &str) -> String {
        let Some(dir) = self.dir_key(id) else {
            return id.to_string();
        };
        for cfg in &self.cfg.servers {
            if self.dir_key(&cfg.id).as_ref() != Some(&dir) {
                continue;
            }
            if let Some(runtime) = self.runtimes.get(&cfg.id) {
                if runtime.live_status().is_active() {
                    return cfg.id.clone();
                }
            }
        }
        id.to_string()
    }

    pub fn load_server(&mut self, id: &str) {
        let Some(cfg) = self.cfg.find(id).cloned() else {
            return;
        };
        let remote = self.server_is_remote(id);
        let cached_props = || {
            self.server_ui
                .get(id)
                .filter(|ui| ui.props_loaded)
                .map(|ui| ui.props.clone())
        };
        let offline = remote && self.server_node_offline(id);
        let props = if offline {
            cached_props().unwrap_or_default()
        } else if remote {
            self.read_server_properties(id, &cfg)
                .unwrap_or_else(|_| cached_props().unwrap_or_default())
        } else {
            Properties::load(&cfg.dir)
        };
        let port = props.port();
        let ui = self.server_ui.entry(id.to_string()).or_default();
        ui.props = props;
        ui.props_loaded = true;
        ui.port = port;
        // Session state starts from the server's own whitelist file, not from
        // a second copy in config.json.
        let whitelisted = if remote {
            if offline {
                None
            } else {
                self.node_for_server(id).ok().and_then(|node| {
                    node.read_file(&cfg.dir, Path::new("whitelist.json"))
                        .ok()
                        .and_then(|text| minecraft::parse_whitelist_names(&text))
                })
            }
        } else {
            minecraft::whitelist_names(&cfg.dir)
        };
        let runtime = self.runtime(id);
        if let Some(whitelisted) = whitelisted {
            runtime.observe_whitelist(whitelisted);
        }
    }

    /// Opens a raw Pro config file in the existing Files editor. The editor
    /// saves UTF-8 text exactly as typed (with its normal size limit); the app
    /// neither validates config syntax nor executes the file as a command.
    pub fn open_pro_config(&mut self, id: &str, relative: &str) {
        let Some(cfg) = self.cfg.find(id).cloned() else {
            return;
        };
        let relative = PathBuf::from(relative);
        let path = cfg.dir.join(&relative);
        let node = match self.node_for_server(id) {
            Ok(node) => node,
            Err(error) => {
                self.toast(error, true);
                return;
            }
        };
        let text = match node.read_file(&cfg.dir, &relative) {
            Ok(text) => text,
            Err(_) if !path.exists() => String::new(),
            Err(error) => {
                self.toast(error, true);
                return;
            }
        };
        let parent = relative.parent().unwrap_or(Path::new("")).to_path_buf();
        let state = self.server_ui.entry(id.to_string()).or_default();
        state.files.ensure_root(&cfg.dir);
        state.files.begin_navigate(parent.clone());
        state
            .files
            .apply_listing(node.list_files(&cfg.dir, &parent));
        state.files.editor = Some(crate::files::FileEditor::new(relative, text));
        self.tab = Tab::Files;
    }

    // ------------------------------------------------------------- app updates

    /// Records the running version in the app settings once. The startup
    /// windows are armed before this call, because the notes compare the
    /// running version against this stored value.
    pub fn note_run_version(&mut self) {
        if self.cfg.last_version.trim() != crate::version::VERSION {
            self.cfg.last_version = crate::version::VERSION.to_string();
            self.cfg.save();
        }
    }

    /// Applies the anonymous-usage switch at once: the config stores it, and
    /// the worker stops or resumes before its next tick.
    pub fn set_anonymous_usage(&mut self, enabled: bool) {
        if self.cfg.share_anonymous_usage.0 == enabled {
            return;
        }
        self.cfg.share_anonymous_usage = crate::model::AnonymousUsage(enabled);
        self.cfg.save();
        self.heartbeat.set_enabled(enabled);
    }

    /// Arms the two startup windows for the running version. A stored value
    /// equal to this version means the user already accepted or closed it.
    fn arm_startup_windows(&mut self) {
        let version = crate::version::VERSION;
        let terms_hash = crate::legal::terms_hash();
        let privacy_hash = crate::legal::privacy_hash();
        // Older configs only stored the app version. If that version is the
        // current one, treat the current text as accepted and store its hashes
        // now; this is what stops the window from returning after acceptance.
        if self.cfg.accepted_terms_version.trim() == version
            && (self.cfg.accepted_terms_hash.trim().is_empty()
                || self.cfg.accepted_privacy_hash.trim().is_empty())
        {
            self.cfg.accepted_terms_hash = terms_hash.clone();
            self.cfg.accepted_privacy_hash = privacy_hash.clone();
            self.cfg.save();
        }
        self.startup.terms_open = self.cfg.accepted_terms_hash.trim() != terms_hash
            || self.cfg.accepted_privacy_hash.trim() != privacy_hash;
        // A fresh install stores no version and sees no notes. After an update
        // the stored version differs, so this run owes the notes once. The
        // running version is written right after this call, which stops the
        // panel from returning on the next start.
        let stored = self.cfg.last_version.trim();
        self.startup.whats_new_open = !stored.is_empty()
            && stored != version
            && crate::changelog::notes_for(version).is_some();
    }

    /// False while work the user already started is still running. The notes
    /// panel waits for an app update download or a server that is starting.
    pub fn startup_panel_ready(&self) -> bool {
        self.update.download.is_none()
            && self.pending_java_start.is_none()
            && !self
                .runtimes
                .values()
                .any(|runtime| runtime.live_status() == crate::runtime::Status::Starting)
    }

    pub fn accept_terms(&mut self) {
        self.cfg.accepted_terms_version = crate::version::VERSION.to_string();
        self.cfg.accepted_terms_hash = crate::legal::terms_hash();
        self.cfg.accepted_privacy_hash = crate::legal::privacy_hash();
        self.cfg.save();
        self.startup.terms_open = false;
        self.ctx.request_repaint();
    }

    pub fn dismiss_terms(&mut self) {
        self.startup.terms_open = false;
        self.ctx.request_repaint();
    }

    pub fn close_whats_new(&mut self) {
        self.startup.whats_new_open = false;
        self.ctx.request_repaint();
    }

    /// Opens the notes again from About. The panel appears once no update
    /// download or server start is running.
    pub fn open_whats_new(&mut self) {
        self.startup.whats_new_open = true;
        self.ctx.request_repaint();
    }

    /// Installed versus portable for this process. Tests can inject it so no
    /// test depends on where the test executable happens to live.
    pub fn update_install_method(&self) -> update::InstallMethod {
        self.update
            .install_method_override
            .unwrap_or_else(update::install_method)
    }

    pub fn update_strategy(&self) -> update::InstallStrategy {
        update::install_strategy(update::current_kind(), self.update_install_method())
    }

    /// Moves this installation to the other type (installed or portable) and
    /// starts the new copy. The current process closes after the new copy
    /// started; the new copy removes the retired old executable at its start.
    pub fn finish_install_move(&mut self, destination: Option<PathBuf>) {
        self.update.install_move_error = None;
        let exe = match std::env::current_exe() {
            Ok(exe) => exe,
            Err(error) => {
                let message = format!("could not find the running program: {error}");
                self.update.install_move_error = Some(message.clone());
                self.toast(format!("The installation was not moved: {message}"), true);
                return;
            }
        };
        let kind = update::current_kind();
        let method = self.update_install_method();
        match crate::install_move::execute_move(kind, method, &exe, destination.as_deref()) {
            Ok(crate::install_move::MoveOutcome::Restarted(target)) => {
                self.toast(
                    format!(
                        "Moved Crafthost to {}. The new copy starts now.",
                        target.display()
                    ),
                    false,
                );
                self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Ok(crate::install_move::MoveOutcome::InPlace(target)) => {
                // The file already sat at the target path, so only PATH and the
                // portable marker changed. Keep the window open.
                let label = match method {
                    update::InstallMethod::Portable => "installed",
                    update::InstallMethod::Installed => "portable",
                };
                self.toast(
                    format!(
                        "Crafthost now runs as {label} from {}. No restart is needed.",
                        target.display()
                    ),
                    false,
                );
            }
            Err(error) => {
                self.update.install_move_error = Some(error.clone());
                self.toast(format!("The installation was not moved: {error}"), true);
            }
        }
    }

    /// Portable update downloaded: record the version as done and tell the
    /// user the exact file path. The portable program itself stays untouched.
    fn mark_portable_update_done(&mut self, manifest: &update::UpdateManifest, path: &Path) {
        let version = manifest.version.clone();
        self.update.portable_done = version.clone();
        self.update.ready = Some(path.to_path_buf());
        self.update.ready_manifest = Some(manifest.clone());
        self.update.mandatory_auto = false;
        self.update.mandatory_install_attempted = false;
        self.update.error = None;
        self.update.error_title.clear();
        let preferences = update::Preferences {
            skipped_version: self.update.skipped.clone(),
            last_success_version: self.update.last_success.clone(),
            portable_done_version: self.update.portable_done.clone(),
            channel: self.update.channel,
        };
        let message = format!(
            "Update {version} downloaded to {}. Crafthost marked it as done. Replace your portable copy with this file when convenient.",
            path.display()
        );
        self.update.notice = Some(match update::save_preferences(&preferences) {
            Ok(()) => message,
            Err(error) => format!("{message} The done marker could not be saved: {error}"),
        });
        self.ctx.request_repaint();
    }

    pub fn record_update_success(&mut self, version: &str) {
        self.update.last_success = version.to_string();
        self.update.pending_on_exit = false;
        let preferences = update::Preferences {
            skipped_version: self.update.skipped.clone(),
            last_success_version: version.to_string(),
            portable_done_version: self.update.portable_done.clone(),
            channel: self.update.channel,
        };
        self.update.notice = Some(if let Err(error) = update::save_preferences(&preferences) {
            format!("Crafthost updated to {version}, but the notice could not be saved: {error}")
        } else {
            format!("Crafthost updated to {version}.")
        });
        self.ctx.request_repaint();
    }

    /// Manual checks always run, even for a skipped version. Auto checks run at
    /// most once per launch and only after the app is constructed.
    pub fn check_for_updates(&mut self, manual: bool) {
        if !crate::platform::app_updates_supported() {
            self.update.auto_check_pending = false;
            return;
        }
        if self.update.check.running() {
            return;
        }
        self.update.check_was_manual = manual;
        self.update.checked = true;
        self.update.auto_check_pending = false;
        self.update.background_check_at = None;
        self.update.error = None;
        self.update.error_title.clear();
        crate::applog::info(&format!("update check started (manual={manual})"));
        let url = self.update_manifest_url.clone();
        let channel = self.update.channel;
        self.update.check_channel = Some(channel);
        self.update
            .check
            .spawn(move || update::check_for_channel(&url, channel));
        self.ctx.request_repaint();
    }

    /// Starts a background refresh of the signed feature flags for the current
    /// channel. A running check is not restarted.
    pub fn refresh_features(&mut self) {
        if self.features_check.running() {
            return;
        }
        let url = self.update_manifest_url.clone();
        let channel = self.update.channel;
        let dir = crate::model::data_dir();
        self.features_check_channel = Some(channel);
        self.features_error = None;
        self.features_check
            .spawn(move || crate::feature_flags::refresh(&dir, &url, channel));
        self.ctx.request_repaint();
    }

    /// Applies a finished feature refresh. A result for another channel is
    /// dropped. On failure the verified cache already loaded stays in place;
    /// without a cache every flag stays off.
    pub fn poll_features(&mut self) {
        if let Some(result) = self.features_check.take() {
            if self.features_check_channel == Some(self.update.channel) {
                match result {
                    Ok(features) => {
                        crate::applog::info(&format!(
                            "feature flags refreshed for {}: {} allowed",
                            self.update.channel.as_str(),
                            features.flags.len()
                        ));
                        self.features = features;
                        self.features_error = None;
                    }
                    Err(error) => {
                        crate::applog::info(&format!("feature flags refresh failed: {error}"));
                        self.features_error = Some(error);
                    }
                }
            }
        }
        if self.features_refresh_pending {
            self.features_refresh_pending = false;
            if self.features_auto_refresh {
                self.refresh_features();
            }
        }
    }

    /// True only when the verified signed answer names this feature flag.
    pub fn feature_enabled(&self, key: &str) -> bool {
        self.features.enabled(key)
    }

    /// Starts a background check and download of the signed content package
    /// for the current channel. A running check is not restarted.
    pub fn refresh_content(&mut self) {
        if self.content_check.running() {
            return;
        }
        let url = self.update_manifest_url.clone();
        let channel = self.update.channel;
        let dir = crate::model::data_dir();
        let progress = self.content_progress.clone();
        if let Ok(mut guard) = progress.lock() {
            *guard = crate::content_packages::ContentProgress::default();
        }
        self.content_check_channel = Some(channel);
        self.content_error = None;
        self.content_check
            .spawn(move || crate::content_packages::refresh(&dir, &url, channel, &progress));
        self.ctx.request_repaint();
    }

    /// Applies a finished content package check. Results for another channel
    /// are dropped. On failure the verified installed package stays in place;
    /// without one the built-in content stays active.
    pub fn poll_content(&mut self) {
        if self.content_check.running() {
            self.ctx.request_repaint();
        }
        if let Some(result) = self.content_check.take() {
            if self.content_check_channel == Some(self.update.channel) {
                match result {
                    Ok(crate::content_packages::RefreshOutcome::Installed(info)) => {
                        crate::applog::info(&format!(
                            "content package installed for {}: {} ({} files, {})",
                            self.update.channel.as_str(),
                            info.version,
                            info.files_count,
                            crate::content_packages::format_size(info.size)
                        ));
                        self.content = Some(info);
                        self.content_error = None;
                    }
                    Ok(crate::content_packages::RefreshOutcome::Unchanged(info)) => {
                        crate::applog::info(&format!(
                            "content package up to date for {}: {}",
                            self.update.channel.as_str(),
                            info.version
                        ));
                        self.content = Some(info);
                        self.content_error = None;
                    }
                    Ok(crate::content_packages::RefreshOutcome::NoPackage) => {
                        crate::applog::info(&format!(
                            "no compatible content package for {}; saved or built-in content stays in use",
                            self.update.channel.as_str()
                        ));
                        if let Some(info) = &mut self.content {
                            info.source = "saved copy".to_string();
                        }
                        self.content_error = None;
                    }
                    Err(error) => {
                        crate::applog::info(&format!("content package refresh failed: {error}"));
                        self.content_error = Some(error);
                    }
                }
            }
        }
        if self.content_refresh_pending {
            self.content_refresh_pending = false;
            if self.content_auto_refresh {
                self.refresh_content();
            }
        }
    }

    /// Removes the installed content package; built-in content applies again.
    pub fn remove_content_package(&mut self) {
        if self.content_check.running() {
            self.toast("Wait for the content check to finish.", true);
            return;
        }
        let channel = self.update.channel;
        let dir = crate::model::data_dir();
        match crate::content_packages::remove_installed(&dir, channel) {
            Ok(()) => {
                crate::applog::info(&format!(
                    "content package removed for {}; built-in content in use",
                    channel.as_str()
                ));
                self.content = None;
                self.content_error = None;
                if let Ok(mut guard) = self.content_progress.lock() {
                    *guard = crate::content_packages::ContentProgress::default();
                }
                self.toast(
                    "Content package removed. Built-in content is in use.",
                    false,
                );
            }
            Err(error) => {
                self.content_error = Some(error.clone());
                self.toast(format!("Could not remove content package: {error}"), true);
            }
        }
    }

    /// Switches between the Stable and Beta channels, saves the choice and
    /// checks the selected feed at once. The stable release stays untouched;
    /// the channel is only client-side preference.
    pub fn set_update_channel(&mut self, channel: update::Channel) {
        if self.update.channel == channel {
            return;
        }
        self.update.channel = channel;
        self.update.found = None;
        self.update.latest_manifest = None;
        self.update.ready = None;
        self.update.ready_manifest = None;
        self.update.error = None;
        self.update.error_title.clear();
        self.update.checked = false;
        self.update.notified_version.clear();
        self.cfg.update_channel = Some(channel);
        if let Err(error) = self.cfg.try_save() {
            self.toast(format!("Could not save the update channel: {error}"), true);
        }
        let preferences = update::Preferences {
            skipped_version: self.update.skipped.clone(),
            last_success_version: self.update.last_success.clone(),
            portable_done_version: self.update.portable_done.clone(),
            channel,
        };
        if let Err(error) = update::save_preferences(&preferences) {
            self.toast(format!("Could not save the update channel: {error}"), true);
        }
        crate::applog::info(&format!("update channel set to {}", channel.as_str()));
        if !self.update.check.running() {
            self.check_for_updates(false);
        }
        // Flags are bound to the channel: drop the old channel's flags, load a
        // matching signed cache if one exists and ask the server again.
        self.features = crate::feature_flags::load_cache(&crate::model::data_dir(), channel);
        self.features_error = None;
        if self.features_auto_refresh {
            self.refresh_features();
        }
        // Content packages are bound to the channel too: apply that channel's
        // verified saved package (or built-ins) and ask the server again.
        self.content = crate::content_packages::load_installed(&crate::model::data_dir(), channel);
        if let Some(info) = &self.content {
            crate::applog::info(&format!(
                "content package loaded for {}: {} (source: {})",
                channel.as_str(),
                info.version,
                info.source
            ));
        }
        self.content_error = None;
        if !self.content_auto_refresh {
            self.content_refresh_pending = false;
        } else if self.content_check.running() {
            self.content_refresh_pending = true;
        } else {
            self.refresh_content();
        }
        self.ctx.request_repaint();
    }

    pub fn begin_update_download(&mut self) {
        if self.update.download.is_some() {
            return;
        }
        let Some(manifest) = self.update.found.clone() else {
            return;
        };
        self.update.error = None;
        self.update.error_title.clear();
        let progress = Arc::new(Mutex::new(JobProgress {
            fraction: 0.0,
            message: "Preparing the update download...".to_string(),
            done: false,
            error: None,
        }));
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_progress = progress.clone();
        let worker_cancel = cancel.clone();
        let worker_manifest = manifest.clone();
        std::thread::spawn(move || {
            let mut callback = |fraction: f32, message: &str| {
                if let Ok(mut guard) = worker_progress.lock() {
                    guard.fraction = fraction;
                    guard.message = message.to_string();
                }
            };
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                update::download_update(&worker_manifest, &worker_cancel, &mut callback)
            }))
            .unwrap_or_else(|_| Err("the update downloader stopped unexpectedly".to_string()));
            if let Ok(mut guard) = worker_progress.lock() {
                guard.done = true;
                match outcome {
                    Ok(_) => {
                        guard.fraction = 1.0;
                        guard.message = "Update downloaded and verified".to_string();
                        guard.error = None;
                    }
                    Err(error) => {
                        guard.message = "Download failed".to_string();
                        guard.error = Some(error);
                    }
                }
            }
        });
        self.update.download = Some(UpdateDownload {
            manifest,
            progress,
            cancel,
        });
    }

    pub fn cancel_update_download(&mut self) {
        if let Some(download) = &self.update.download {
            download.cancel.store(true, Ordering::SeqCst);
        }
    }

    pub fn set_update_skipped(&mut self, skipped: bool) {
        let Some(manifest) = self.update.found.clone() else {
            return;
        };
        if manifest.mandatory {
            return;
        }
        self.update.skipped = if skipped {
            manifest.version.clone()
        } else {
            String::new()
        };
        let preferences = update::Preferences {
            skipped_version: self.update.skipped.clone(),
            last_success_version: self.update.last_success.clone(),
            portable_done_version: self.update.portable_done.clone(),
            channel: self.update.channel,
        };
        if let Err(error) = update::save_preferences(&preferences) {
            self.toast(
                format!("Could not save the update preference: {error}"),
                true,
            );
        } else if skipped {
            self.toast(
                format!(
                    "Crafthost {} will not be offered automatically again. Manual checks still show it.",
                    manifest.version
                ),
                false,
            );
        } else {
            self.toast(
                format!("Crafthost {} is no longer skipped.", manifest.version),
                false,
            );
        }
    }

    /// Reasons an app update must wait. Runtime/software installs and tunnel
    /// claims are the hard requirements; waiting for other active jobs is a
    /// conservative extra safety margin around backups and file installs.
    pub fn update_blockers(&self) -> Vec<String> {
        let mut blockers = Vec::new();
        for job in self.jobs.iter().filter(|job| !job.finished) {
            let label = match &job.kind {
                JobKind::Java { .. } => "a Java runtime install",
                JobKind::LoaderCreate { .. }
                | JobKind::SoftwareCreate { .. }
                | JobKind::DirectCreate { .. }
                | JobKind::Provision { .. } => "a server software install",
                JobKind::Restore { .. } => "a restore",
                JobKind::Migration { .. } => "a migration",
                JobKind::ServerDownload { .. } => "a server download",
                JobKind::CatalogInstall { .. }
                | JobKind::ContentInstall { .. }
                | JobKind::LocalModpack { .. } => "a content install",
                JobKind::InstallFile { .. } => "a file install",
                JobKind::Backup { .. } => "a backup",
                JobKind::Multiworld { .. } => "a Multiverse install",
            };
            if !blockers.iter().any(|existing| existing == label) {
                blockers.push(label.to_string());
            }
        }
        if self.playit.setup.active {
            blockers.push("a playit.gg claim".to_string());
        }
        if !self.tunnel_pending.is_empty() || !self.playit_pending.is_empty() {
            blockers.push("a tunnel connection".to_string());
        }
        blockers
    }

    /// Installing an update never stops a server. Installed copies use the
    /// helper or system installer; portable copies only mark the downloaded
    /// file as done. Detached servers keep running and reattach on next start.
    pub fn request_update_install(&mut self) {
        if self.update.ready.is_none() || self.update.install_progress.is_some() {
            return;
        }
        let strategy = self.update_strategy();
        if strategy == update::InstallStrategy::SelfReplace && !self.update_blockers().is_empty() {
            self.toast(
                format!(
                    "Wait for {} to finish before installing the app update.",
                    self.update_blockers().join(", ")
                ),
                true,
            );
            return;
        }
        self.perform_update();
    }

    pub fn request_update_on_exit(&mut self) {
        if self.update.ready.is_none() {
            return;
        }
        match self.update_strategy() {
            update::InstallStrategy::SystemInstaller => {
                self.toast(
                    "Open the verified package with the system installer; it cannot be applied on exit.",
                    false,
                );
                return;
            }
            update::InstallStrategy::DownloadOnly => {
                self.toast(
                    "This portable copy does not replace itself. The downloaded update file is marked as done in Crafthost settings.",
                    false,
                );
                return;
            }
            update::InstallStrategy::SelfReplace => {}
        }
        if !self.update_blockers().is_empty() {
            self.toast(
                format!(
                    "Wait for {} to finish before scheduling the app update.",
                    self.update_blockers().join(", ")
                ),
                true,
            );
            return;
        }
        self.defer_update_to_exit();
    }

    pub fn defer_update_to_exit(&mut self) {
        if self.update.ready.is_none() {
            return;
        }
        if !self.update_blockers().is_empty() {
            self.toast(
                format!(
                    "Wait for {} to finish before scheduling the app update.",
                    self.update_blockers().join(", ")
                ),
                true,
            );
            return;
        }
        self.update.pending_on_exit = true;
        self.toast(
            "The verified update will install when Crafthost closes. Running servers keep running.",
            false,
        );
    }

    fn perform_update(&mut self) -> bool {
        if self.update.download.is_some() {
            self.toast(
                "Wait for the update download to finish or cancel it before installing.",
                true,
            );
            return false;
        }
        let strategy = self.update_strategy();
        let system_installer = strategy == update::InstallStrategy::SystemInstaller;
        if strategy == update::InstallStrategy::SelfReplace {
            if !self.can_close() {
                self.toast(
                    "A background job is still running; Crafthost will update only after it can close safely.",
                    true,
                );
                return false;
            }
            let blockers = self.update_blockers();
            if !blockers.is_empty() {
                self.toast(
                    format!(
                        "Crafthost cannot update while {} is running.",
                        blockers.join(", ")
                    ),
                    true,
                );
                return false;
            }
        }
        let (Some(manifest), Some(staged)) = (
            self.update.ready_manifest.clone(),
            self.update.ready.clone(),
        ) else {
            self.toast("Download a verified update before installing it.", true);
            return false;
        };
        if strategy == update::InstallStrategy::DownloadOnly {
            self.mark_portable_update_done(&manifest, &staged);
            return false;
        }
        if let Err(error) = update::verify_staged(&manifest) {
            self.update.ready = None;
            self.update.ready_manifest = None;
            self.update.error = Some(error.clone());
            self.update.error_title = "The downloaded update is not usable".to_string();
            self.toast(
                format!("The downloaded update is not usable: {error}"),
                true,
            );
            return false;
        }
        if system_installer {
            let kind = update::current_kind();
            let android_apk = kind == Some(update::UpdateKind::Apk);
            if android_apk {
                // Starting a new attempt clears the previous install error; the
                // PackageInstaller result arrives later through poll_update.
                self.update.error = None;
                self.update.error_title.clear();
                self.update.install_status_key.clear();
                self.update.install_progress = Some(UpdateInstallUi {
                    fraction: 0.0,
                    message: "Starting the Android update...".to_string(),
                });
            }
            return match update::open_package_installer(&staged) {
                Ok(()) => {
                    crate::applog::info(&format!(
                        "update install: handed {} to the {}",
                        staged.display(),
                        if android_apk {
                            "Android package installer"
                        } else {
                            "system installer"
                        }
                    ));
                    if android_apk {
                        self.toast(
                            "Android is installing the verified update now. If Android asks, confirm the update once.",
                            false,
                        );
                    } else {
                        let next = kind
                            .map(update::install_next_step)
                            .unwrap_or("Then open Crafthost again to run the new version.");
                        self.toast(format!("The system installer is opening. {next}"), false);
                    }
                    false
                }
                Err(error) => {
                    crate::applog::info(&format!("update install failed: {error}"));
                    self.update.install_progress = None;
                    let hint = kind
                        .and_then(|kind| update::install_command(kind, &staged))
                        .map(|command| format!(" Run: {command}"))
                        .unwrap_or_default();
                    let message = format!("{error}{hint}");
                    self.update.error = Some(message.clone());
                    self.update.error_title = "Update install failed".to_string();
                    self.toast(message, true);
                    false
                }
            };
        }
        let target = match update::self_update_target() {
            Ok(path) => path,
            Err(error) => {
                self.update.error = Some(error.clone());
                self.update.error_title = "Update install failed".to_string();
                self.toast(error, true);
                return false;
            }
        };
        if let Err(error) = update::launch_helper(
            &staged,
            &target,
            &manifest.version,
            &manifest.sha256,
            manifest.size,
            std::process::id(),
        ) {
            crate::applog::info(&format!("update install failed: {error}"));
            self.update.error = Some(error.clone());
            self.update.error_title = "Update install failed".to_string();
            self.toast(error, true);
            return false;
        }
        crate::applog::info(&format!(
            "update install: started the restart helper for {}",
            manifest.version
        ));
        self.update.pending_on_exit = false;
        self.toast(
            "Crafthost is restarting to finish the verified update. Running servers keep running.",
            false,
        );
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        true
    }

    fn maybe_update_on_exit(&mut self, ctx: &egui::Context) -> bool {
        if !self.update.pending_on_exit || !ctx.input(|input| input.viewport().close_requested()) {
            return false;
        }
        if !self.can_close() || !self.update_blockers().is_empty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.toast(
                "Crafthost is still busy; the pending update will install when it can close safely.",
                false,
            );
            return false;
        }
        self.perform_update()
    }

    /// Poll the Android PackageInstaller session. Other platforms have no
    /// asynchronous install state to poll.
    #[cfg(target_os = "android")]
    fn poll_android_install(&mut self) {
        let Ok(Some(status)) = crate::android::install_status() else {
            return;
        };
        let key = format!("{}|{}", status.state, status.message);
        let fraction = f32::from(status.progress) / 100.0;
        match status.state.as_str() {
            "preparing" | "installing" | "confirming" => {
                self.update.install_progress = Some(UpdateInstallUi {
                    fraction,
                    message: status.message,
                });
                self.ctx
                    .request_repaint_after(std::time::Duration::from_millis(150));
            }
            "success" => {
                self.update.install_progress = Some(UpdateInstallUi {
                    fraction: 1.0,
                    message: status.message.clone(),
                });
                if self.update.install_status_key != key {
                    self.update.install_status_key = key;
                    crate::applog::info(&format!("update install finished: {}", status.message));
                    if let Some(manifest) = self.update.ready_manifest.clone() {
                        self.record_update_success(&manifest.version);
                    }
                }
            }
            "failed" => {
                self.update.install_progress = None;
                if self.update.install_status_key != key {
                    self.update.install_status_key = key;
                    crate::applog::info(&format!("update install failed: {}", status.message));
                    self.update.error = Some(status.message.clone());
                    self.update.error_title = "Update install failed".to_string();
                    self.update.mandatory_auto = false;
                    self.toast(status.message, true);
                }
            }
            _ => {
                self.update.install_progress = None;
            }
        }
    }

    #[cfg(not(target_os = "android"))]
    fn poll_android_install(&mut self) {}

    fn poll_update(&mut self) {
        self.poll_android_install();
        if !self.update.check.running() {
            if let Some(result) = self.update.check.take() {
                let manual = self.update.check_was_manual;
                let checked_channel = self.update.check_channel.take();
                if checked_channel != Some(self.update.channel) {
                    // The user switched channels while this check was running.
                    // Drop the old result and ask the newly selected feed.
                    self.update.checked = false;
                    self.check_for_updates(false);
                    return;
                }
                self.update.checked = true;
                self.update.background_check_at = Some(Instant::now() + BACKGROUND_UPDATE_INTERVAL);
                match result {
                    Ok(check) => {
                        crate::applog::info(&update::describe_check(
                            &check.manifest,
                            check.newer,
                            update::current_kind(),
                        ));
                        self.update.error = None;
                        self.update.error_title.clear();
                        self.update.latest_manifest = Some(check.manifest.clone());
                        if check.newer {
                            let version = check.manifest.version.clone();
                            let portable_done = self.update.portable_done == version
                                && self.update_strategy() == update::InstallStrategy::DownloadOnly;
                            if self.update.ready_manifest.as_ref() != Some(&check.manifest) {
                                self.update.ready = None;
                                self.update.ready_manifest = None;
                            }
                            if self.update.ready.is_none() {
                                if let Ok(path) = update::verify_staged(&check.manifest) {
                                    self.update.ready = Some(path);
                                    self.update.ready_manifest = Some(check.manifest.clone());
                                }
                            }
                            self.update.found = Some(check.manifest.clone());
                            if check.manifest.mandatory
                                && !portable_done
                                && !self.update.mandatory_continue
                            {
                                // A mandatory update first installs itself. The
                                // blocking screen appears only when that fails.
                                self.update.mandatory_auto = true;
                                self.update.mandatory_install_attempted = false;
                                if self.update.ready.is_none() && self.update.download.is_none() {
                                    self.begin_update_download();
                                }
                                if self.update.notified_version != version {
                                    self.update.notified_version = version.clone();
                                    self.toast(
                                        format!(
                                            "Crafthost {version} is a mandatory update. Crafthost is installing it now."
                                        ),
                                        false,
                                    );
                                }
                            } else if !portable_done
                                && (manual || self.update.skipped != version)
                                && self.update.notified_version != version
                            {
                                self.update.notified_version = version.clone();
                                self.toast(
                                    format!(
                                        "Crafthost {version} is available from the Crafthost site. Open Crafthost settings in the top bar to install it."
                                    ),
                                    false,
                                );
                            }
                        } else {
                            self.update.found = None;
                            self.update.ready = None;
                            self.update.ready_manifest = None;
                            if manual {
                                // A beta build is newer than the stable release
                                // it came from. The next stable still replaces it
                                // through the normal update flow.
                                let message = if crate::version::is_prerelease()
                                    && self.update.channel == update::Channel::Stable
                                {
                                    "You are on a beta build. No newer stable release is out yet."
                                } else {
                                    "Crafthost is up to date."
                                };
                                self.toast(message, false);
                            }
                        }
                    }
                    Err(error) => {
                        crate::applog::info(&format!("update check failed: {error}"));
                        self.update.error = Some(error.clone());
                        self.update.error_title = "Update check failed".to_string();
                        if manual {
                            self.toast(format!("Could not check for updates: {error}"), false);
                        }
                    }
                }
            }
        }

        let finished = self
            .update
            .download
            .as_ref()
            .and_then(|download| download.progress.lock().ok().map(|guard| guard.done))
            .unwrap_or(false);
        if finished {
            let download = self.update.download.take();
            if let Some(download) = download {
                let (error, message) = download
                    .progress
                    .lock()
                    .map(|guard| (guard.error.clone(), guard.message.clone()))
                    .unwrap_or((Some("download state was lost".to_string()), String::new()));
                if let Some(error) = error {
                    self.update.error = Some(error.clone());
                    self.update.error_title = "Update download failed".to_string();
                    self.update.mandatory_auto = false;
                    self.update.mandatory_install_attempted = false;
                    self.toast(format!("Update download failed: {error}"), true);
                } else if let Ok(path) = update::verify_staged(&download.manifest) {
                    self.update.error = None;
                    self.update.error_title.clear();
                    if self.update_strategy() == update::InstallStrategy::DownloadOnly {
                        self.mark_portable_update_done(&download.manifest, &path);
                    } else {
                        self.update.ready = Some(path);
                        self.update.ready_manifest = Some(download.manifest.clone());
                        self.toast(message, false);
                    }
                } else {
                    let error =
                        "The downloaded update disappeared before it could be staged.".to_string();
                    self.update.error = Some(error.clone());
                    self.update.error_title = "Update download failed".to_string();
                    self.update.mandatory_auto = false;
                    self.update.mandatory_install_attempted = false;
                    self.toast(error, true);
                }
            }
        }
    }

    /// Move a mandatory update forward without blocking: download, then install
    /// when no job is in flight. A failure leaves `update.error` set, and the
    /// mandatory screen then owns the window until the user retries or
    /// postpones it for this session.
    fn drive_mandatory_update(&mut self) {
        let Some(manifest) = self.update.found.clone() else {
            return;
        };
        if !manifest.mandatory
            || self.update.mandatory_continue
            || self.update.error.is_some()
            || !self.update.mandatory_auto
        {
            return;
        }
        let strategy = self.update_strategy();
        if strategy == update::InstallStrategy::DownloadOnly
            && self.update.portable_done == manifest.version
        {
            self.update.mandatory_auto = false;
            return;
        }
        if self.update.download.is_some() {
            return;
        }
        if self.update.ready.is_none() {
            self.begin_update_download();
            return;
        }
        if self.update.ready_manifest.as_ref() != Some(&manifest) {
            return;
        }
        if self.update.mandatory_install_attempted {
            return;
        }
        if strategy == update::InstallStrategy::SelfReplace
            && (!self.update_blockers().is_empty() || !self.can_close())
        {
            // Wait for the active job instead of failing the mandatory update.
            return;
        }
        self.update.mandatory_install_attempted = true;
        let closed = self.perform_update();
        if self.update.error.is_some() {
            self.update.mandatory_auto = false;
        } else if strategy == update::InstallStrategy::SystemInstaller {
            if update::current_kind() == Some(update::UpdateKind::Apk) {
                // PackageInstaller runs asynchronously. The mandatory screen
                // stays hidden while it works and comes back if it fails or
                // the confirmation dialog is dismissed.
                self.ctx
                    .request_repaint_after(std::time::Duration::from_millis(150));
            } else {
                // The installer is open. Let the user finish it and reopen the app;
                // blocking the old window would only hide the package manager.
                self.update.mandatory_continue = true;
                self.update.mandatory_auto = false;
            }
        } else if !closed {
            // A job was still closing; try again after it is safe to close.
            self.update.mandatory_install_attempted = false;
        }
    }

    /// Records a chosen/downloaded version. Only these two fields are written to
    /// the stored config, so unsaved settings drafts are never persisted by a
    /// download.
    pub(crate) fn remember_download(&mut self, server_id: &str, version: &str, software: &str) {
        // A job that was started before the user switched to Pro must not
        // rewrite the Pro config when it completes. Start/Save already block
        // entering Pro during a job; this is the defensive companion, and it
        // includes an unsaved Pro toggle in Settings.
        if self.pro_mode_in_effect(server_id) {
            return;
        }
        if let Some(cfg) = self.cfg.find_mut(server_id) {
            cfg.version = version.to_string();
            cfg.adopt_jar_launch("server.jar", software);
        }
        if let Some(draft) = self
            .server_ui
            .get_mut(server_id)
            .and_then(|state| state.draft.as_mut())
        {
            draft.version = version.to_string();
            draft.adopt_jar_launch("server.jar", software);
        }
        let mut persisted = AppConfig::load();
        if let Some(target) = persisted.find_mut(server_id) {
            target.version = version.to_string();
            target.adopt_jar_launch("server.jar", software);
            if let Err(error) = persisted.try_save() {
                self.toast(
                    format!(
                        "The downloaded jar works, but the server list could not be updated on \
                         disk: {error}. Check that {} is writable.",
                        crate::model::data_dir().display()
                    ),
                    true,
                );
            }
        }
    }

    pub fn toast(&mut self, text: impl Into<String>, error: bool) {
        let text = crate::redact::text(&text.into());
        if error {
            // Keep the full text; the top-bar toast is shortened to a single
            // line, which used to cut off the actionable part of the message.
            self.action_error = Some(text.clone());
        }
        self.toasts.push(Toast {
            text,
            error,
            until: self.now + 5.0,
        });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
        // Actions run after `tick`, so the frame that will show this toast still
        // has to be requested explicitly.
        self.ctx.request_repaint();
    }

    pub fn dismiss_action_error(&mut self) {
        // Dismiss the failure everywhere, so reopening the New Server dialog
        // cannot resurrect a message the user already acknowledged.
        self.action_error = None;
        self.new.error = None;
        self.ctx.request_repaint();
    }

    /// Every refusal or failure inside the New Server dialog lands here: the
    /// dialog keeps a persistent, full explanation even after the toast fades.
    pub(crate) fn new_server_failure(&mut self, message: impl Into<String>) {
        let message = message.into();
        // A window started from the dock has no console. Keep the reason for a
        // failed desktop creation in the app log as well as in the dialog.
        crate::applog::info(&format!("New server: {message}"));
        self.new.error = Some(message.clone());
        self.toast(message, true);
    }

    /// Adds a server and persists the list. The caller must already own the
    /// folder; on failure the entry is rolled back so the in-memory list never
    /// disagrees with config.json.
    pub(crate) fn try_add_server_config(&mut self, mut cfg: ServerConfig) -> Result<(), String> {
        if cfg.owner.trim().is_empty() {
            cfg.owner = self.current_user_id();
        }
        let name = cfg.name.clone();
        self.cfg.servers.push(cfg);
        if let Err(error) = self.cfg.try_save() {
            self.cfg.servers.pop();
            return Err(error);
        }
        self.log_audit(audit::action::SERVER_CREATE, &name, "Server added");
        Ok(())
    }

    /// Choose a runtime for display/preflight. Production returns only the
    /// verified runtime inside this server's folder (or a configured path that
    /// matches that manifest); shared-cache and other-server paths are copy
    /// sources, never launch choices. The test seam widens this to injected
    /// fake runtimes so headless tests can drive the preflight without a JVM.
    /// The verified major version of an executable, when Crafthost knows it.
    /// A configured path that is not in either list is left unknown rather than
    /// guessed; the launch itself still checks the runtime it starts.
    pub(crate) fn java_major_for(&self, cfg: &ServerConfig, path: &str) -> Option<u32> {
        if let Some(info) = self.node.server_java_runtime(cfg) {
            if info.java.to_string_lossy().eq_ignore_ascii_case(path) {
                return Some(info.manifest.major);
            }
        }
        self.java_list
            .iter()
            .find(|java| java.path.eq_ignore_ascii_case(path))
            .and_then(|java| java.major())
    }

    pub fn java_for(&self, cfg: &ServerConfig, required: Option<u32>) -> Option<String> {
        let configured = cfg.java_path.trim();
        if self.java_auto_download {
            // Production: only the verified copy in this server's folder is a
            // launch path. Shared-cache and other-server paths are sources for
            // copying, never something the UI or a launch may use directly.
            if !configured.is_empty()
                && std::path::Path::new(configured).is_file()
                && std::path::Path::new(configured)
                    .starts_with(java_runtime::runtime_root(&cfg.dir))
            {
                // A configured executable inside the runtime folder is only a
                // launch/display path when it is the manifest's executable and
                // still matches its hash. Otherwise fall through to the next
                // verified runtime (or to the managed resolver).
                let configured_info = self
                    .node
                    .server_java_runtime(cfg)
                    .filter(|info| info.java.to_string_lossy().eq_ignore_ascii_case(configured))
                    .filter(|info| {
                        required
                            .map(|required| info.manifest.major >= required)
                            .unwrap_or(true)
                    })
                    .filter(|info| {
                        self.node
                            .verify_java_quick(&info.root, Some(info.manifest.major))
                            .is_ok()
                    })
                    .map(|info| info.java.to_string_lossy().into_owned());
                if configured_info.is_some() {
                    return configured_info;
                }
            }
            return self
                .node
                .server_java_runtime(cfg)
                .filter(|info| {
                    required
                        .map(|required| info.manifest.major >= required)
                        .unwrap_or(true)
                })
                .filter(|info| {
                    self.node
                        .verify_java_quick(&info.root, Some(info.manifest.major))
                        .is_ok()
                })
                .map(|info| info.java.to_string_lossy().into_owned());
        }
        if !configured.is_empty() && std::path::Path::new(configured).is_file() {
            return Some(configured.to_string());
        }
        if let Some(info) = self.node.server_java_runtime(cfg) {
            let compatible = required
                .map(|required| info.manifest.major >= required)
                .unwrap_or(true);
            if compatible
                && self
                    .node
                    .verify_java_quick(&info.root, Some(info.manifest.major))
                    .is_ok()
            {
                return Some(info.java.to_string_lossy().into_owned());
            }
        }
        if let Some(required) = required {
            if let Some(install) = self
                .java_list
                .iter()
                .filter(|java| java.major().map(|major| major >= required).unwrap_or(false))
                .min_by_key(|java| java.major().unwrap_or(u32::MAX))
            {
                return Some(install.path.clone());
            }
            // Nothing is new enough: hand the newest one to the preflight so
            // the user sees the required version instead of "no Java found".
            return self
                .java_list
                .iter()
                .max_by_key(|java| java.major().unwrap_or(0))
                .map(|java| java.path.clone());
        }
        self.java_list
            .iter()
            .find(|j| j.major().map(|m| m >= 17).unwrap_or(true))
            .or_else(|| self.java_list.first())
            .map(|j| j.path.clone())
    }

    /// True for a path in the app-wide download cache. A cache runtime is never
    /// launched directly: Start copies it into the server folder first.
    fn is_shared_java(path: &str) -> bool {
        Path::new(path).starts_with(java_runtime::shared_cache_dir())
    }

    /// True when `path` is an explicit runtime belonging to a different
    /// Crafthost server. That runtime is copied, never borrowed for launch.
    fn belongs_to_another_server(&self, id: &str, path: &str) -> bool {
        self.cfg.servers.iter().any(|server| {
            server.id != id && Path::new(path).starts_with(java_runtime::runtime_root(&server.dir))
        })
    }

    pub fn start_server(&mut self, id: &str) {
        if !self.can_control_server(id) {
            self.toast("You have view-only access to this server.", true);
            return;
        }
        if let Some(reason) = self.server_offline_reason(id) {
            self.toast(reason, true);
            return;
        }
        let target = self
            .cfg
            .find(id)
            .map(|cfg| cfg.name.clone())
            .unwrap_or_else(|| id.to_string());
        self.log_audit(audit::action::SERVER_START, target, "Start requested");
        if self.firewall.running() {
            self.toast("Waiting for the Windows Firewall approval to finish.", true);
            return;
        }
        if self.firewall_prompt.is_some() {
            self.toast("Answer the Windows Firewall question first.", true);
            return;
        }
        self.start_server_with_firewall(id, true);
    }

    pub(crate) fn start_server_with_firewall(&mut self, id: &str, ask_firewall: bool) {
        if let Some(reason) = self.server_offline_reason(id) {
            self.toast(reason, true);
            return;
        }
        if self.server_is_remote(id) {
            let _ = ask_firewall;
            self.start_remote_server(id);
            return;
        }
        // Cleanup takes a snapshot of which runtimes a running server uses.
        // Blocking a start for the few seconds the scan runs keeps that
        // snapshot true and makes deleting a live runtime impossible.
        if self.java_cleanup.is_running() {
            self.toast(
                "Java cleanup is checking runtimes. Try again in a moment.",
                false,
            );
            return;
        }
        // A new attempt supersedes the previous failure banner; if this attempt
        // fails, its own reason replaces it.
        self.action_error = None;
        if self.restore_in_flight(id) {
            self.toast(
                "A restore is running for this server. Wait for it to finish.",
                true,
            );
            return;
        }
        if self.migration_in_flight(id) {
            self.toast(
                "Wait for the version migration to finish before starting the server.",
                true,
            );
            return;
        }
        if self.multiworld_in_flight(id) {
            self.toast(
                "Wait for Multiverse-Core to finish installing before starting the server.",
                true,
            );
            return;
        }
        if self.install_in_flight(id) {
            self.toast(
                "Wait for the plugin/mod install to finish before starting the server.",
                true,
            );
            return;
        }
        // A Java replacement for this folder may rename the runtime while a
        // launch is starting. Refuse even when the old runtime is still usable.
        if let Some(cfg) = self.cfg.find(id) {
            let dir = canonical_dir(&cfg.dir);
            if self.jobs.iter().any(|job| {
                !job.finished
                    && matches!(&job.kind, JobKind::Java { .. })
                    && job_belongs_to(job, id, &dir)
            }) {
                self.toast(
                    "Java is being prepared for this server. Wait for that to finish, then start it.",
                    false,
                );
                return;
            }
        }
        // Check unsaved Pro edits before they are written, so an unclosed quote
        // or missing custom target is reported without persisting it first.
        if let Some(draft) = self
            .server_ui
            .get(id)
            .and_then(|state| state.draft.as_ref())
            .filter(|draft| draft.pro_mode)
        {
            if let Err(error) = crate::pro::preflight(draft) {
                self.toast(error, true);
                // The fix is in the Pro card; take the user there instead of
                // leaving a dead-end error on the console.
                self.tab = Tab::Settings;
                return;
            }
        }
        // Start what the user sees: commit any unsaved settings edits first.
        self.commit_settings_draft(id);
        let Some(mut cfg) = self.cfg.find(id).cloned() else {
            self.toast(
                "That server is no longer in the list. Create or import it again.",
                true,
            );
            return;
        };
        // Pro mode is the user's setup. Refuse with a specific reason instead of
        // downloading, migrating or repairing over it. Nothing is written here.
        if let Err(error) = crate::pro::preflight(&cfg) {
            self.toast(error, true);
            self.tab = Tab::Settings;
            return;
        }
        // A duplicate config for the same folder must not launch a second JVM.
        if self.live_status_of(id).is_active() {
            self.toast(format!("{} is already running.", cfg.name), false);
            return;
        }
        if !cfg.has_launch_target() {
            let advice = if cfg.launch_args.trim().is_empty() {
                "download a server or drop the jar into the folder"
            } else {
                "reinstall the loader to regenerate its launch arguments"
            };
            self.toast(
                format!("{} is missing - {advice}.", cfg.launch_description()),
                true,
            );
            return;
        }
        let flavor = ServerFlavor::from_software(&cfg.software);
        let native = flavor.is_some_and(|f| f.is_native_binary());
        let proxy = flavor.is_some_and(|f| f.is_proxy());
        if !proxy && !native && !minecraft::eula_accepted(&cfg.dir) {
            self.eula_prompt = Some(id.to_string());
            self.eula_agree = false;
            return;
        }
        if native {
            let launch_port = crate::software::configured_port(&cfg.dir, &cfg.software);
            let _ = self.runtime(id);
            let started = self.node.start(StartRequest {
                config: cfg.clone(),
                java: String::new(),
                java_major: None,
                port: launch_port,
            });
            if started.is_ok() {
                if let Some(runtime) = self.runtimes.get_mut(id) {
                    runtime.refresh();
                }
            }
            match started {
                Ok(()) => {
                    if let Some(ui) = self.server_ui.get_mut(id) {
                        ui.restart_at = None;
                        ui.started_port = Some(launch_port);
                    }
                    let _ = self.ensure_pack_host();
                    if cfg.tunnel_enabled {
                        self.start_tunnel_internal(id);
                    }
                }
                Err(err) => self.toast(err, true),
            }
            return;
        }
        let required = self.required_java_for(id, &cfg.jar_path());
        let exact_java8 = ServerFlavor::from_software(&cfg.software)
            .is_some_and(|flavor| loader::loader_java_exact(flavor, &cfg.version));
        let desired = if exact_java8 {
            8
        } else {
            required.unwrap_or(25)
        };
        let configured = cfg.java_path.trim().to_string();
        // An explicit path outside Crafthost's storage is honored for backwards
        // compatibility and for the UI tests' fake executables. A path in the
        // shared cache or another server is not a launch location: it has to be
        // copied into this server first.
        let configured_is_launchable = !configured.is_empty()
            && Path::new(&configured).is_file()
            && !Self::is_shared_java(&configured)
            && !self.belongs_to_another_server(id, &configured)
            // In production only the server-folder copy may launch. Explicit
            // external paths remain a test seam for the headless UI suite.
            && (Path::new(&configured).starts_with(java_runtime::runtime_root(&cfg.dir))
                || !self.java_auto_download);
        let mut java = if configured_is_launchable {
            if self.java_auto_download {
                // In production an explicit path inside the server folder must
                // still match the manifest and its executable hash; a tampered
                // java.exe is replaced through the managed resolver.
                self.node
                    .server_java_runtime(&cfg)
                    .filter(|info| {
                        info.java
                            .to_string_lossy()
                            .eq_ignore_ascii_case(&configured)
                    })
                    .and_then(|info| {
                        self.node
                            .verify_java(&info.root, Some(info.manifest.major))
                            .ok()
                            .map(|info| info.java.to_string_lossy().into_owned())
                    })
            } else {
                Some(configured.clone())
            }
        } else if let Some(info) = self.node.server_java_runtime(&cfg).filter(|info| {
            required
                .map(|required| info.manifest.major >= required)
                .unwrap_or(true)
        }) {
            // Verify the executable and the full tree digest before launch. A
            // modified library or launcher is replaced through the resolver.
            self.node
                .verify_java(&info.root, Some(info.manifest.major))
                .ok()
                .map(|info| info.java.to_string_lossy().into_owned())
        } else if !self.java_auto_download {
            // The UI suite injects fake runtimes and must not touch the network
            // when a managed one is absent.
            self.java_for(&cfg, required)
                .filter(|path| !Self::is_shared_java(path))
        } else {
            None
        };
        let Some(ref mut selected_java) = java else {
            if self.java_auto_download {
                if self
                    .jobs
                    .iter()
                    .any(|job| !job.finished && matches!(&job.kind, JobKind::Java { .. }))
                {
                    self.toast(
                        "A Java install is already running. Wait for it to finish before starting this server.",
                        false,
                    );
                    return;
                }
                self.pending_java_start = Some(id.to_string());
                self.pending_java_start_ask_firewall = ask_firewall;
                self.begin_java_install(desired, Some(id.to_string()));
                self.toast(
                    format!(
                        "Java {desired} is required for {}. Crafthost is reusing or downloading \
                         it once and will place it in {}. The server will start when that finishes.",
                        cfg.name,
                        java_runtime::runtime_root(&cfg.dir).display()
                    ),
                    false,
                );
                return;
            }
            let newest = self
                .java_list
                .iter()
                .filter_map(|install| install.major())
                .max();
            if let Some(found) = newest {
                if exact_java8 && found > 8 {
                    self.toast(
                        format!(
                            "{} needs Java 8 exactly for its legacy Forge/BuildTools installer, but Java {found} is too new. Install Java 8 (not a newer release) in Settings.",
                            cfg.name
                        ),
                        true,
                    );
                    return;
                }
                if !exact_java8 && required.is_some_and(|required| found < required) {
                    self.toast(
                        format!(
                            "{} needs Java {}, but Java {found} is too old. Install Java {} in Settings.",
                            cfg.name,
                            required.unwrap_or(found),
                            required.unwrap_or(found)
                        ),
                        true,
                    );
                    return;
                }
            }
            self.toast(
                format!(
                    "No Java runtime found in {} or another Crafthost server. Install Java {desired} \
                     from the header or Settings; Crafthost downloads it once and copies it into \
                     this server folder.",
                    java_runtime::runtime_root(&cfg.dir).display()
                ),
                true,
            );
            return;
        };

        // The server jar itself says which Java release its classes need. Do
        // not launch an older runtime into UnsupportedClassVersionError, or a
        // newer runtime into legacy Forge/BuildTools that only runs on Java 8.
        let selected_major = self.java_major(selected_java);
        if exact_java8 {
            if selected_major != Some(8) {
                let found = selected_major
                    .map(|major| major.to_string())
                    .unwrap_or_else(|| "unknown".to_string());
                let too_new = selected_major.map(|major| major > 8).unwrap_or(false);
                if self.java_auto_download {
                    if self
                        .jobs
                        .iter()
                        .any(|job| !job.finished && matches!(&job.kind, JobKind::Java { .. }))
                    {
                        self.toast(
                            "A Java install is already running. Wait for it to finish before starting this server.",
                            false,
                        );
                        return;
                    }
                    self.pending_java_start = Some(id.to_string());
                    self.pending_java_start_ask_firewall = ask_firewall;
                    self.begin_java_install(8, Some(id.to_string()));
                    self.toast(
                        format!(
                            "{} needs Java 8 exactly for its legacy installer, but Java {found} is {}. Crafthost is preparing Java 8 in the server folder and will start it when ready.",
                            cfg.name,
                            if too_new { "too new" } else { "too old" }
                        ),
                        false,
                    );
                    return;
                }
                let compatible = self
                    .java_list
                    .iter()
                    .filter(|install| install.major() == Some(8))
                    .min_by_key(|install| install.major().unwrap_or(u32::MAX))
                    .map(|install| install.path.clone());
                if let Some(path) = compatible {
                    if !path.eq_ignore_ascii_case(selected_java) {
                        self.adopt_java_path(id, &path);
                        cfg.java_path = path.clone();
                        self.toast(
                            format!("Using Java 8 for {} (legacy Forge/BuildTools needs Java 8 exactly).", cfg.name),
                            false,
                        );
                        *selected_java = path;
                    }
                } else {
                    self.toast(
                        format!(
                            "{} needs Java 8 exactly for its legacy installer, but Java {found} is {}. Install Java 8 (not a newer release) in Settings.",
                            cfg.name,
                            if too_new { "too new" } else { "too old" }
                        ),
                        true,
                    );
                    return;
                }
            }
        } else if let Some(required) = required {
            let selected = self.java_major(selected_java);
            if selected.map(|major| major < required).unwrap_or(true) {
                if self.java_auto_download {
                    // The jar's own class metadata can require more than the
                    // selected game minimum. Resolve that major through the
                    // same managed path instead of borrowing a shared-cache or
                    // other-server executable for launch.
                    if self
                        .jobs
                        .iter()
                        .any(|job| !job.finished && matches!(&job.kind, JobKind::Java { .. }))
                    {
                        self.toast(
                            "A Java install is already running. Wait for it to finish before starting this server.",
                            false,
                        );
                        return;
                    }
                    self.pending_java_start = Some(id.to_string());
                    self.pending_java_start_ask_firewall = ask_firewall;
                    self.begin_java_install(required, Some(id.to_string()));
                    self.toast(
                        format!(
                            "{} needs Java {required}. Crafthost is preparing that runtime in the server folder and will start it when ready.",
                            cfg.name
                        ),
                        false,
                    );
                    return;
                }
                let compatible = self
                    .java_list
                    .iter()
                    .filter(|install| {
                        install
                            .major()
                            .map(|major| major >= required)
                            .unwrap_or(false)
                    })
                    .min_by_key(|install| install.major().unwrap_or(u32::MAX))
                    .map(|install| install.path.clone());
                if let Some(path) = compatible {
                    if !path.eq_ignore_ascii_case(selected_java) {
                        // Commit the switch so Settings, the header and the
                        // launched process all describe the same runtime.
                        self.adopt_java_path(id, &path);
                        cfg.java_path = path.clone();
                        self.toast(
                            format!(
                                "Using Java {} for {} (the server jar requires Java {required}).",
                                self.java_major(&path).unwrap_or(required),
                                cfg.name
                            ),
                            false,
                        );
                        *selected_java = path;
                    }
                } else {
                    self.toast(
                        format!(
                            "{} needs Java {required}, but no compatible runtime is installed. \
                             Install Java {required} in Settings.",
                            cfg.name
                        ),
                        true,
                    );
                    return;
                }
            }
        }

        if ask_firewall {
            let skipped = self
                .firewall_skipped
                .iter()
                .any(|path| path.eq_ignore_ascii_case(selected_java));
            let loopback_only = server_binds_loopback(&cfg.dir);
            let installed = loopback_only
                || if skipped {
                    true
                } else {
                    self.firewall_override
                        .unwrap_or_else(|| firewall::rule_installed(Path::new(selected_java)))
                };
            if !installed {
                // Ask before Java starts: adding the rule now means Windows will
                // not show its own prompt once the server begins listening.
                self.firewall_prompt = Some(FirewallPrompt {
                    server_id: id.to_string(),
                    java: selected_java.clone(),
                });
                self.ctx.request_repaint();
                return;
            }
        }
        // The port the process will actually bind is the one on disk.
        let launch_port = crate::software::configured_port(&cfg.dir, &cfg.software);
        let java_major = self.java_major(selected_java);
        let _ = self.runtime(id);
        let started = self.node.start(StartRequest {
            config: cfg.clone(),
            java: selected_java.to_string(),
            java_major,
            port: launch_port,
        });
        if started.is_ok() {
            if let Some(runtime) = self.runtimes.get_mut(id) {
                runtime.refresh();
            }
        }
        match started {
            Ok(()) => {
                if let Some(ui) = self.server_ui.get_mut(id) {
                    ui.restart_at = None;
                    ui.started_port = Some(launch_port);
                }
                let _ = self.ensure_pack_host();
                if cfg.tunnel_enabled {
                    self.start_tunnel_internal(id);
                }
            }
            Err(err) => self.toast(err, true),
        }
    }

    /// Starts a server that runs on an enrolled remote node. The request and
    /// the remote server.properties read go through the node client; no local
    /// firewall rule or local Java preflight runs for a remote machine.
    fn start_remote_server(&mut self, id: &str) {
        if !self.can_control_server(id) {
            self.toast("You have view-only access to this server.", true);
            return;
        }
        if let Some(reason) = self.server_offline_reason(id) {
            self.toast(reason, true);
            return;
        }
        if self.restore_in_flight(id) {
            self.toast(
                "A restore is running for this server. Wait for it to finish.",
                true,
            );
            return;
        }
        if self.job_in_flight(id) {
            self.toast(
                "Wait for the running background job to finish before starting the server.",
                true,
            );
            return;
        }
        self.action_error = None;
        self.commit_settings_draft(id);
        let Some(cfg) = self.cfg.find(id).cloned() else {
            self.toast(
                "That server is no longer in the list. Create or import it again.",
                true,
            );
            return;
        };
        let node = match self.node_for_server(id) {
            Ok(node) => node,
            Err(error) => {
                self.toast(error, true);
                return;
            }
        };
        let port = self
            .read_server_properties(id, &cfg)
            .map(|props| props.port())
            .unwrap_or(25565);
        let runtime = self.runtime(id);
        runtime.set_remote(true);
        let java = if cfg.java_path.trim().is_empty() {
            "java".to_string()
        } else {
            cfg.java_path.trim().to_string()
        };
        let started = node.start(StartRequest {
            config: cfg.clone(),
            java,
            java_major: None,
            port,
        });
        match started {
            Ok(()) => {
                if let Some(runtime) = self.runtimes.get_mut(id) {
                    runtime.apply_remote_status(Status::Starting);
                }
                if let Some(ui) = self.server_ui.get_mut(id) {
                    ui.restart_at = None;
                    ui.started_port = Some(port);
                }
                self.refresh_remote_server(id);
            }
            Err(error) => {
                self.toast(error, true);
                self.refresh_remote_server(id);
            }
        }
    }

    /// Starts the public relay that was opted into for this server. The tunnel
    /// follows the server lifecycle: Stop, Kill, a crash, removal and app exit
    /// all tear it down rather than leaving a public listener behind.
    pub fn start_tunnel(&mut self, id: &str) {
        if !self.can_settings_server(id) {
            self.toast("Your role cannot change settings on this server.", true);
            return;
        }
        self.start_tunnel_internal(id);
    }

    /// Automatic tunnel start for a server that just started or changed its
    /// already-permitted tunnel settings. Lifecycle work must not be blocked by
    /// whichever account happens to be signed in on the desktop.
    fn start_tunnel_internal(&mut self, id: &str) {
        let provider = self
            .cfg
            .find(id)
            .map(|cfg| {
                if tunnel::playit_supported() {
                    cfg.tunnel_provider
                } else {
                    TunnelProvider::Pinggy
                }
            })
            .unwrap_or_default();
        match provider {
            TunnelProvider::Pinggy => self.start_pinggy_tunnel(id),
            TunnelProvider::Playit => self.start_playit_tunnel(id),
        }
    }

    fn start_pinggy_tunnel(&mut self, id: &str) {
        self.pinggy_warned.remove(id);
        if let Some(existing) = self.tunnels.get_mut(id) {
            if existing.is_running() {
                return;
            }
            existing.stop();
        }
        self.tunnels.remove(id);
        if self.tunnel_pending.contains_key(id) {
            return;
        }
        let Some(cfg) = self.cfg.find(id).cloned() else {
            return;
        };
        let port = self
            .server_ui
            .get(id)
            .and_then(|ui| ui.started_port)
            .unwrap_or_else(|| crate::software::configured_port(&cfg.dir, &cfg.software));
        let launcher = self.tunnel_launcher.clone();
        let embedded = self.tunnel_use_embedded;
        let result: Arc<Mutex<Option<Result<tunnel::Tunnel, String>>>> = Arc::new(Mutex::new(None));
        let worker_result = result.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = cancelled.clone();
        self.tunnel_pending
            .insert(id.to_string(), PendingTunnel { result, cancelled });
        self.tunnel_errors.remove(id);
        self.toast(
            format!("Invite tunnel starting for {} on port {port}.", cfg.name),
            false,
        );
        // Connecting to the relay can take a few seconds; never block a UI
        // frame on SSH or the network. The worker stores the child here and the
        // tick polls it (or drops it, stopping the child, if the app exits).
        std::thread::spawn(move || {
            let mut started = if embedded {
                tunnel::Tunnel::start_embedded(port)
            } else {
                tunnel::Tunnel::start(port, &launcher)
            };
            // The pending entry can disappear before SSH finishes connecting
            // (server deletion is the common case). Cancellation still stops
            // the child here, even if no UI frame is left to poll its result.
            if worker_cancelled.load(Ordering::SeqCst) {
                if let Ok(tunnel) = started.as_mut() {
                    tunnel.stop();
                }
            }
            if let Ok(mut slot) = worker_result.lock() {
                *slot = Some(started);
            }
        });
        self.ctx.request_repaint();
    }

    fn start_playit_tunnel(&mut self, id: &str) {
        if self.playit_servers.contains_key(id) || self.playit_pending.contains_key(id) {
            return;
        }
        let Some(cfg) = self.cfg.find(id).cloned() else {
            return;
        };
        let kind = match playit::tunnel_kind_for(&cfg.software, cfg.playit_tunnel) {
            Ok(kind) => kind,
            Err(error) => {
                self.tunnel_errors.insert(id.to_string(), error.clone());
                self.toast(error, true);
                return;
            }
        };
        if let Err(error) = self.playit.ensure_agent() {
            self.tunnel_errors.insert(id.to_string(), error.clone());
            self.toast(error, true);
            if !self.playit.linked() || !self.playit.agent_installed() {
                self.playit.begin_setup();
            }
            return;
        }
        let Some(secret) = self.playit.secret().map(str::to_string) else {
            return;
        };
        let api = self.playit.api.clone();
        let server_port = self
            .server_ui
            .get(id)
            .and_then(|ui| ui.started_port)
            .unwrap_or_else(|| crate::software::configured_port(&cfg.dir, &cfg.software));
        let port = playit::local_port(&cfg, server_port);
        let pack_port = self.ensure_pack_host().ok();
        let result: Arc<Mutex<Option<Result<playit::ServerTunnels, String>>>> =
            Arc::new(Mutex::new(None));
        let worker_result = result.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = cancelled.clone();
        self.playit_pending
            .insert(id.to_string(), PendingPlayit { result, cancelled });
        self.tunnel_errors.remove(id);
        self.toast(
            format!("playit.gg is preparing the invite tunnel for {}.", cfg.name),
            false,
        );
        let server_id = id.to_string();
        let server_name = cfg.name.clone();
        let pack_secret = secret.clone();
        let fallback = cfg.tunnel_fallback;
        let bedrock =
            (cfg.playit_bedrock && kind != playit::TunnelKind::RawUdp).then_some(cfg.bedrock_port);
        std::thread::spawn(move || {
            let mut outcome = playit::start_server_tunnels_with_bedrock(
                &api,
                &secret,
                &server_id,
                &server_name,
                port,
                kind,
                fallback,
                bedrock,
                &worker_cancelled,
            );
            if worker_cancelled.load(Ordering::SeqCst) {
                // Keep any tunnel that was already created. Stop only stops the
                // agent; the next Start reuses the same address.
                outcome = Err("tunnel setup was cancelled".to_string());
            }
            if let (Ok(tunnels), Some(pack_port)) = (outcome.as_mut(), pack_port) {
                match playit::start_pack_tunnel(
                    &api,
                    &pack_secret,
                    &server_id,
                    &server_name,
                    pack_port,
                ) {
                    Ok(tunnel) => tunnels.packs = Some(tunnel),
                    Err(error) => {
                        tunnels.warning =
                            Some(format!("The resource-pack tunnel is not live yet: {error}"));
                    }
                }
            }
            if let Ok(mut slot) = worker_result.lock() {
                *slot = Some(outcome);
            }
        });
        self.ctx.request_repaint();
    }

    pub fn stop_tunnel(&mut self, id: &str) {
        self.stop_pinggy_tunnel(id);
        self.stop_playit_tunnel(id);
    }

    fn stop_pinggy_tunnel(&mut self, id: &str) {
        self.pinggy_warned.remove(id);
        if let Some(pending) = self.tunnel_pending.get(id) {
            pending.cancelled.store(true, Ordering::SeqCst);
        }
        if let Some(mut tunnel) = self.tunnels.remove(id) {
            tunnel.stop();
        }
    }

    fn stop_playit_tunnel(&mut self, id: &str) {
        // Stop only the agent process. The tunnel, its public address and the
        // saved state stay on playit.gg, so the next Start reuses them.
        if let Some(pending) = self.playit_pending.remove(id) {
            pending.cancelled.store(true, Ordering::SeqCst);
        }
        self.playit_servers.remove(id);
        if self.playit_servers.is_empty() && self.playit_pending.is_empty() {
            self.playit.stop_agent();
        }
    }

    fn delete_playit_ids(&self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        if let Some(secret) = self.playit.secret().map(str::to_string) {
            let api = self.playit.api.clone();
            let ids = ids.to_vec();
            std::thread::spawn(move || playit::delete_tunnels(&api, &secret, &ids));
        }
    }

    /// Starts the local pack host once and returns its stable port. A failure is
    /// kept for the serve panel instead of blocking a server start.
    ///
    /// Process rule: this host binds loopback unless `pack_lan` is true. That
    /// flag is set only by a deliberate click in the serve panel, next to the
    /// warning that Windows may ask for network access. This is the only
    /// listening socket the app opens besides the Minecraft server itself.
    pub fn ensure_pack_host(&mut self) -> Result<u16, String> {
        if let Some(host) = &self.pack_host {
            if host.lan() == self.pack_lan {
                return Ok(host.port());
            }
        }
        // A mode change replaces the host. Dropping the old one closes its
        // listener before the new bind.
        self.pack_host = None;
        match pack_host::PackHost::start(crate::model::data_dir(), self.pack_lan) {
            Ok(host) => {
                let port = host.port();
                self.pack_host = Some(host);
                self.pack_host_error = None;
                Ok(port)
            }
            Err(error) => {
                self.pack_host_error = Some(error.clone());
                Err(error)
            }
        }
    }

    /// The address players should use right now. A raw-TCP playit tunnel that
    /// points at the pack host wins; otherwise the local network address is the
    /// valid one. The second value is the one-line reason shown in the panel.
    pub fn pack_url(&mut self, id: &str) -> Result<(String, String), String> {
        self.ensure_pack_host()?;
        if let Some(address) = self
            .playit_servers
            .get(id)
            .and_then(|server| server.packs.as_ref())
            .map(|tunnel| tunnel.address.clone())
        {
            let url = self
                .pack_host
                .as_ref()
                .map(|host| host.tunnel_url(id, &address))
                .ok_or_else(|| "The resource-pack host is not ready.".to_string())?;
            return Ok((
                url,
                "Tunnel link: it works for players outside your network.".to_string(),
            ));
        }
        let url = self
            .pack_host
            .as_ref()
            .map(|host| host.local_url(id))
            .ok_or_else(|| "The resource-pack host is not ready.".to_string())?;
        Ok((
            url,
            if self.pack_lan {
                "Local network link: it works for players on the same network.".to_string()
            } else {
                "This computer only. Tick network sharing to let friends on your network use it."
                    .to_string()
            },
        ))
    }

    pub fn tunnel_address(&self, id: &str) -> Option<String> {
        if let Some(server) = self.playit_servers.get(id) {
            if let Some(primary) = &server.primary {
                return Some(primary.address.clone());
            }
        }
        if let Some(address) = self
            .tunnels
            .get(id)
            .and_then(|tunnel| tunnel.public_address())
        {
            return Some(address);
        }
        let playit = self
            .cfg
            .find(id)
            .is_some_and(|cfg| cfg.tunnel_provider == TunnelProvider::Playit);
        playit.then(|| self.playit.last_address(id)).flatten()
    }

    /// After a claim finishes while servers are already running, start the
    /// invite tunnels that were waiting for the account link.
    fn start_waiting_playit_tunnels(&mut self) {
        let waiting: Vec<String> = self
            .cfg
            .servers
            .iter()
            .filter(|cfg| {
                cfg.tunnel_enabled
                    && cfg.tunnel_provider == TunnelProvider::Playit
                    && self.status_of(&cfg.id).is_active()
                    && !self.playit_servers.contains_key(&cfg.id)
                    && !self.playit_pending.contains_key(&cfg.id)
            })
            .map(|cfg| cfg.id.clone())
            .collect();
        for id in waiting {
            self.start_playit_tunnel(&id);
        }
    }

    pub fn set_tunnel_enabled(&mut self, id: &str, enabled: bool) {
        if !self.can_settings_server(id) {
            self.toast("Your role cannot change settings on this server.", true);
            return;
        }
        let (provider, name) = {
            let Some(cfg) = self.cfg.find_mut(id) else {
                return;
            };
            if cfg.tunnel_enabled == enabled {
                return;
            }
            cfg.tunnel_enabled = enabled;
            let provider = if tunnel::playit_supported() {
                cfg.tunnel_provider
            } else {
                TunnelProvider::Pinggy
            };
            (provider, cfg.name.clone())
        };
        self.cfg.save();
        self.log_audit(
            audit::action::CONFIG_CHANGE,
            &name,
            if enabled {
                "Invite tunnel enabled"
            } else {
                "Invite tunnel disabled"
            },
        );
        if enabled {
            if self.status_of(id).is_active() {
                self.start_tunnel_internal(id);
            } else {
                self.toast("Invite tunnel will start with the server.", false);
            }
            if provider == TunnelProvider::Playit && !self.playit.linked() {
                self.playit.begin_setup();
            }
        } else {
            self.stop_tunnel(id);
            self.toast("Invite tunnel stopped.", false);
        }
    }

    pub fn set_tunnel_provider(&mut self, id: &str, provider: TunnelProvider) {
        if provider == TunnelProvider::Playit && !tunnel::playit_supported() {
            self.toast(
                "playit.gg has no Android agent. Use the Pinggy quick tunnel on this device.",
                true,
            );
            return;
        }
        if provider == TunnelProvider::Pinggy && !tunnel::pinggy_supported() {
            self.toast(
                "Pinggy is only available on Android. Crafthost uses playit.gg on desktop.",
                true,
            );
            return;
        }
        if !self.can_settings_server(id) {
            self.toast("Your role cannot change settings on this server.", true);
            return;
        }
        let (enabled, name) = {
            let Some(cfg) = self.cfg.find_mut(id) else {
                return;
            };
            if cfg.tunnel_provider == provider {
                return;
            }
            let enabled = cfg.tunnel_enabled;
            cfg.tunnel_provider = provider;
            (enabled, cfg.name.clone())
        };
        self.cfg.save();
        self.log_audit(
            audit::action::CONFIG_CHANGE,
            &name,
            format!("Invite tunnel provider: {}", provider.label()),
        );
        self.tunnel_errors.remove(id);
        self.stop_tunnel(id);
        if enabled {
            if provider == TunnelProvider::Playit && !self.playit.linked() {
                self.playit.begin_setup();
            } else if self.status_of(id).is_active() {
                self.start_tunnel_internal(id);
            }
        }
        self.toast(
            format!("Invite tunnel provider set to {}.", provider.label()),
            false,
        );
    }

    pub fn set_tunnel_fallback(&mut self, id: &str, fallback: bool) {
        if !self.can_settings_server(id) {
            self.toast("Your role cannot change settings on this server.", true);
            return;
        }
        let (restart, name) = {
            let Some(cfg) = self.cfg.find_mut(id) else {
                return;
            };
            if cfg.tunnel_fallback == fallback {
                return;
            }
            cfg.tunnel_fallback = fallback;
            (
                cfg.tunnel_enabled && cfg.tunnel_provider == TunnelProvider::Playit,
                cfg.name.clone(),
            )
        };
        self.cfg.save();
        self.log_audit(
            audit::action::CONFIG_CHANGE,
            &name,
            if fallback {
                "Fallback tunnel enabled"
            } else {
                "Fallback tunnel disabled"
            },
        );
        if restart {
            self.stop_tunnel(id);
            if self.status_of(id).is_active() {
                self.start_tunnel_internal(id);
            }
        }
    }

    /// Switch a playit server between the free Minecraft Java tunnel and the
    /// explicit raw TCP opt-in. This is deliberately separate from the
    /// provider switch: a free-account paywall on raw TCP can recover by
    /// choosing the Java tunnel without leaving playit.gg.
    pub fn set_playit_tunnel(&mut self, id: &str, tunnel: crate::model::PlayitTunnel) {
        if !self.can_settings_server(id) {
            self.toast("Your role cannot change settings on this server.", true);
            return;
        }
        let (restart, name, label) = {
            let Some(cfg) = self.cfg.find_mut(id) else {
                return;
            };
            if cfg.playit_tunnel == tunnel {
                return;
            }
            cfg.playit_tunnel = tunnel;
            (
                cfg.tunnel_enabled && cfg.tunnel_provider == TunnelProvider::Playit,
                cfg.name.clone(),
                match tunnel {
                    PlayitTunnel::Auto | PlayitTunnel::MinecraftJava => "Minecraft Java (free)",
                    PlayitTunnel::RawTcp => "Raw TCP",
                    PlayitTunnel::RawUdp => "Raw UDP",
                },
            )
        };
        self.cfg.save();
        self.log_audit(
            audit::action::CONFIG_CHANGE,
            &name,
            format!("playit tunnel type: {label}"),
        );
        self.tunnel_errors.remove(id);
        if restart {
            self.stop_tunnel(id);
            if self.status_of(id).is_active() {
                self.start_tunnel_internal(id);
            }
        }
    }

    /// Change the local UDP port used by the explicit raw-udp tunnel. This is
    /// separate from the Minecraft server port and only restarts an active
    /// playit tunnel, never the Minecraft process.
    pub fn set_bedrock_port(&mut self, id: &str, port: u16) {
        if !self.can_settings_server(id) {
            self.toast("Your role cannot change settings on this server.", true);
            return;
        }
        let (restart, name) = {
            let Some(cfg) = self.cfg.find_mut(id) else {
                return;
            };
            if cfg.bedrock_port == port {
                return;
            }
            cfg.bedrock_port = port;
            (
                (cfg.playit_tunnel == crate::model::PlayitTunnel::RawUdp || cfg.playit_bedrock)
                    && cfg.tunnel_enabled
                    && cfg.tunnel_provider == TunnelProvider::Playit,
                cfg.name.clone(),
            )
        };
        self.cfg.save();
        self.log_audit(
            audit::action::CONFIG_CHANGE,
            &name,
            format!("Bedrock tunnel port: {port}"),
        );
        if restart {
            self.stop_tunnel(id);
            if self.status_of(id).is_active() {
                self.start_tunnel_internal(id);
            }
        }
    }

    /// Toggle the optional raw UDP Bedrock companion. The Java primary stays
    /// untouched; only an active playit tunnel is restarted to add/remove the
    /// companion.
    pub fn set_playit_bedrock(&mut self, id: &str, enabled: bool) {
        if !self.can_settings_server(id) {
            self.toast("Your role cannot change settings on this server.", true);
            return;
        }
        let (restart, name) = {
            let Some(cfg) = self.cfg.find_mut(id) else {
                return;
            };
            if cfg.playit_bedrock == enabled {
                return;
            }
            cfg.playit_bedrock = enabled;
            (
                cfg.tunnel_enabled && cfg.tunnel_provider == TunnelProvider::Playit,
                cfg.name.clone(),
            )
        };
        self.cfg.save();
        self.log_audit(
            audit::action::CONFIG_CHANGE,
            &name,
            if enabled {
                "Bedrock companion tunnel enabled"
            } else {
                "Bedrock companion tunnel disabled"
            },
        );
        self.tunnel_errors.remove(id);
        if restart {
            self.stop_tunnel(id);
            if self.status_of(id).is_active() {
                self.start_tunnel_internal(id);
            }
        }
    }

    /// Account recovery: cancel in-flight playit work, delete the old account's
    /// tunnels while its secret is still usable, then forget the DPAPI secret
    /// and installed agent and start a fresh claim. The old setup worker is
    /// invalidated by the setup generation and cannot save its secret later.
    pub fn relink_playit(&mut self) {
        if self
            .current_user()
            .is_none_or(|user| user.role != Role::Owner)
        {
            self.toast("Only an owner-role account can relink playit.gg.", true);
            return;
        }
        self.playit.cancel_setup();
        let mut ids = Vec::new();
        let pending: Vec<(String, PendingPlayit)> = self.playit_pending.drain().collect();
        for (id, pending) in pending {
            pending.cancelled.store(true, Ordering::SeqCst);
            self.tunnel_errors.remove(&id);
            if let Ok(mut slot) = pending.result.lock() {
                if let Some(Ok(tunnels)) = slot.take() {
                    ids.extend(tunnels.primary.iter().map(|tunnel| tunnel.id.clone()));
                    ids.extend(tunnels.fallback.iter().map(|tunnel| tunnel.id.clone()));
                    ids.extend(tunnels.bedrock.iter().map(|tunnel| tunnel.id.clone()));
                }
            }
        }
        for server in self.playit_servers.values() {
            ids.extend(server.primary.iter().map(|tunnel| tunnel.id.clone()));
            ids.extend(server.fallback.iter().map(|tunnel| tunnel.id.clone()));
            ids.extend(server.bedrock.iter().map(|tunnel| tunnel.id.clone()));
        }
        let server_ids: Vec<String> = self.playit_servers.keys().cloned().collect();
        self.playit_servers.clear();
        for id in server_ids {
            self.tunnel_errors.remove(&id);
        }
        self.delete_playit_ids(&ids);
        self.playit.unlink();
        self.playit.clear_tunnel_registry();
        self.playit.begin_setup();
    }

    pub fn pinggy_expiry(&self, id: &str) -> Option<Duration> {
        let cfg = self.cfg.find(id)?;
        if cfg.tunnel_provider != TunnelProvider::Pinggy {
            return None;
        }
        self.tunnels
            .get(id)
            .and_then(tunnel::Tunnel::expiry_warning)
    }

    pub fn stop_server(&mut self, id: &str) {
        if !self.can_control_server(id) {
            self.toast("You have view-only access to this server.", true);
            return;
        }
        if self.server_is_remote(id) {
            let target = self
                .cfg
                .find(id)
                .map(|cfg| cfg.name.clone())
                .unwrap_or_else(|| id.to_string());
            self.log_audit(audit::action::SERVER_STOP, target, "Stop requested");
            self.stop_tunnel(id);
            if self.pending_java_start.as_deref() == Some(id) {
                self.pending_java_start = None;
                self.pending_java_start_ask_firewall = false;
            }
            if let Some(ui) = self.server_ui.get_mut(id) {
                ui.restart_at = None;
            }
            let node = match self.node_for_server(id) {
                Ok(node) => node,
                Err(error) => {
                    self.toast(error, true);
                    return;
                }
            };
            let outcome = node.stop(id);
            match outcome {
                StopOutcome::Sent => {
                    if let Some(runtime) = self.runtimes.get_mut(id) {
                        runtime.apply_remote_status(Status::Stopping);
                    }
                    self.refresh_remote_server(id);
                }
                StopOutcome::NotRunning => {
                    if let Some(runtime) = self.runtimes.get_mut(id) {
                        runtime.apply_remote_status(Status::Stopped);
                    }
                }
                StopOutcome::Failed(error) => {
                    self.toast(error, true);
                    self.refresh_remote_server(id);
                }
            }
            return;
        }
        let target = self
            .cfg
            .find(id)
            .map(|cfg| cfg.name.clone())
            .unwrap_or_else(|| id.to_string());
        self.log_audit(audit::action::SERVER_STOP, target, "Stop requested");
        self.stop_tunnel(id);
        if self.pending_java_start.as_deref() == Some(id) {
            self.pending_java_start = None;
            self.pending_java_start_ask_firewall = false;
        }
        // An explicit Stop cancels any pending (re)start.
        if let Some(ui) = self.server_ui.get_mut(id) {
            ui.restart_at = None;
        }
        self.sync_node_runtime(id);
        let _outcome = self.node.stop(id);
        if let Some(runtime) = self.runtimes.get_mut(id) {
            runtime.refresh();
        }
    }

    pub fn kill_server(&mut self, id: &str) {
        if !self.can_control_server(id) {
            self.toast("You have view-only access to this server.", true);
            return;
        }
        if let Some(reason) = self.server_offline_reason(id) {
            self.toast(reason, true);
            return;
        }
        if self.server_is_remote(id) {
            let target = self
                .cfg
                .find(id)
                .map(|cfg| cfg.name.clone())
                .unwrap_or_else(|| id.to_string());
            self.log_audit(audit::action::SERVER_KILL, target, "Kill requested");
            self.stop_tunnel(id);
            let node = match self.node_for_server(id) {
                Ok(node) => node,
                Err(error) => {
                    self.toast(error, true);
                    return;
                }
            };
            match node.kill(id) {
                Ok(()) => {
                    if let Some(runtime) = self.runtimes.get_mut(id) {
                        runtime.apply_remote_status(Status::Stopped);
                        runtime.forget_crash();
                    }
                    self.refresh_remote_server(id);
                }
                Err(error) => self.toast(error, true),
            }
            if let Some(ui) = self.server_ui.get_mut(id) {
                ui.restart_at = None;
            }
            return;
        }
        let target = self
            .cfg
            .find(id)
            .map(|cfg| cfg.name.clone())
            .unwrap_or_else(|| id.to_string());
        self.log_audit(audit::action::SERVER_KILL, target, "Kill requested");
        self.stop_tunnel(id);
        self.sync_node_runtime(id);
        let _ = self.node.kill(id);
        if let Some(runtime) = self.runtimes.get_mut(id) {
            runtime.refresh();
            // A crash seen before the Kill must not schedule a relaunch later.
            runtime.forget_crash();
        }
        if let Some(ui) = self.server_ui.get_mut(id) {
            ui.restart_at = None;
        }
    }

    pub fn restart_server(&mut self, id: &str) -> schedule::RestartResult {
        if !self.can_control_server(id) {
            self.toast("You have view-only access to this server.", true);
            return schedule::RestartResult::Failed("view-only access to this server".to_string());
        }
        self.restart_server_checked(id, false)
    }

    fn restart_server_checked(&mut self, id: &str, scheduled: bool) -> schedule::RestartResult {
        if let Some(reason) = self.server_offline_reason(id) {
            if !scheduled {
                self.toast(reason.clone(), true);
            }
            return schedule::RestartResult::Failed(reason);
        }
        let shown = self.status_of(id);
        let allowed = if scheduled {
            // A scheduled restart must observe Running twice: once when the
            // scheduler snapshots statuses and once against the authoritative
            // runtime immediately before the stop. Starting/Stopping is not a
            // running server for this action.
            shown == Status::Running && self.live_status_of(id) == Status::Running
        } else {
            shown.is_active()
        };
        if !allowed {
            // Nothing to restart: a stopped server is started with Start, not
            // silently launched by a Restart action.
            return schedule::RestartResult::AbortedNotRunning;
        }
        // Restart must launch the same settings Start would, pending edits included.
        self.commit_settings_draft(id);
        let result = if self.server_is_remote(id) {
            match self.node_for_server(id) {
                Ok(node) => node.stop(id),
                Err(error) => StopOutcome::Failed(error),
            }
        } else if self.runtimes.contains_key(id) {
            self.sync_node_runtime(id);
            self.node.stop(id)
        } else {
            StopOutcome::Failed("the server runtime is unavailable".to_string())
        };
        if let Some(runtime) = self.runtimes.get_mut(id) {
            runtime.refresh();
        }
        match result {
            StopOutcome::Sent => {
                if let Some(ui) = self.server_ui.get_mut(id) {
                    ui.restart_at = Some(self.now + 6.0);
                }
                let target = self
                    .cfg
                    .find(id)
                    .map(|cfg| cfg.name.clone())
                    .unwrap_or_else(|| id.to_string());
                if scheduled {
                    self.log_audit_as(
                        "Scheduler",
                        "system",
                        audit::action::SERVER_RESTART,
                        target,
                        "Scheduled restart",
                    );
                } else {
                    self.log_audit(audit::action::SERVER_RESTART, target, "Restart requested");
                }
                self.toast(
                    "Server is stopping - it will start again automatically.",
                    false,
                );
                schedule::RestartResult::Completed
            }
            StopOutcome::NotRunning => schedule::RestartResult::AbortedNotRunning,
            StopOutcome::Failed(error) => {
                self.toast(format!("Restart failed: {error}"), true);
                schedule::RestartResult::Failed(error)
            }
        }
    }

    /// Pro mode as the user currently sees it: selected in the saved config or
    /// in the unsaved Settings draft. Jar-replacing actions must use this, not
    /// the saved flag alone, so toggling Pro on cannot be bypassed before Save.
    pub(crate) fn pro_mode_in_effect(&self, id: &str) -> bool {
        self.cfg.find(id).is_some_and(|cfg| cfg.pro_mode)
            || self
                .server_ui
                .get(id)
                .and_then(|state| state.draft.as_ref())
                .is_some_and(|draft| draft.pro_mode)
    }

    /// Commits pending settings edits so Start and Restart launch what is shown.
    fn commit_settings_draft(&mut self, id: &str) {
        if let Some(draft) = self.server_ui.get(id).and_then(|u| u.draft.clone()) {
            let Some(stored) = self.cfg.find(id).cloned() else {
                return;
            };
            let draft = normalized_runtime_edit(&stored, draft);
            if stored != draft {
                if let Some(target) = self.cfg.find_mut(id) {
                    *target = draft;
                }
                if let Err(error) = self.cfg.try_save() {
                    self.toast(
                        format!(
                            "The settings were applied for this session but could not be saved: \
                             {error}. Check that {} is writable before relying on them next launch.",
                            crate::model::data_dir().display()
                        ),
                        true,
                    );
                }
            }
        }
    }

    pub fn send_command(&mut self, id: &str, command: &str) {
        if !self.can_control_server(id) {
            self.toast("You have view-only access to this server.", true);
            return;
        }
        if let Some(reason) = self.server_offline_reason(id) {
            self.toast(reason, true);
            return;
        }
        self.send_command_as_system(id, command);
    }

    /// Console writes from schedules and other automatic work do not carry a
    /// user permission check. Returns whether the console accepted the line.
    fn send_command_as_system(&mut self, id: &str, command: &str) -> bool {
        if self.server_is_remote(id) {
            if let Ok(node) = self.node_for_server(id) {
                let runtime = self.runtime(id);
                runtime.set_remote(true);
                let sent = node.send(id, command);
                self.refresh_remote_server(id);
                return sent;
            }
            return false;
        }
        // A duplicate config for a running folder has no process of its own.
        // The visible console must write to the runtime that owns the JVM.
        let runtime_id = self.runtime_id_for_live_server(id);
        if !self.runtimes.contains_key(&runtime_id) {
            return false;
        }
        self.sync_node_runtime(&runtime_id);
        self.node.send(&runtime_id, command)
    }

    /// Sends a Players-tab command to the runtime that owns the folder. Configs
    /// can share a directory, and the one selected in the sidebar may not be
    /// the one running the JVM.
    pub(crate) fn send_players_command(&mut self, id: &str, command: &str) -> bool {
        if !self.can_control_server(id) {
            self.toast("You have view-only access to this server.", true);
            return false;
        }
        if self.server_is_remote(id) {
            if let Some(reason) = self.server_offline_reason(id) {
                self.toast(reason, true);
                return false;
            }
            if let Ok(node) = self.node_for_server(id) {
                let runtime = self.runtime(id);
                runtime.set_remote(true);
                let delivered = node.send(id, command);
                self.refresh_remote_server(id);
                return delivered;
            }
            return false;
        }
        let runtime_id = self.runtime_id_for_live_server(id);
        if self.runtimes.contains_key(&runtime_id) {
            self.sync_node_runtime(&runtime_id);
            return self.node.send(&runtime_id, command);
        }
        false
    }

    /// The runtime whose session data the Players tab must show. A duplicate
    /// config for an already-running folder has no process and no players of
    /// its own.
    pub(crate) fn players_runtime_id(&self, id: &str) -> String {
        self.runtime_id_for_live_server(id)
    }

    /// Adds one name to the whitelist. Offline mode writes the file itself,
    /// because the server's own command asks Mojang for a profile even when
    /// online mode is off. Online mode keeps the live command and its reply,
    /// so a name with no account gets the server's real error. Neither path
    /// enables the whitelist.
    pub(crate) fn whitelist_player(&mut self, id: &str, name: &str) {
        if !self.can_control_server(id) {
            self.toast("You have view-only access to this server.", true);
            return;
        }
        if let Some(reason) = self.server_offline_reason(id) {
            self.toast(reason, true);
            return;
        }
        let Some(cfg) = self.cfg.find(id).cloned() else {
            self.toast("That server is no longer in the list.", true);
            return;
        };
        if self.server_is_remote(id) {
            self.send_players_command(id, &format!("whitelist add {name}"));
            self.toast(
                format!("Sent whitelist add for {name} to the remote server."),
                false,
            );
            return;
        }
        if minecraft::Properties::load(&cfg.dir).get_bool("online-mode", true) {
            self.whitelist_refused_player(id, name);
            return;
        }
        match minecraft::whitelist_add_offline(&cfg.dir, name) {
            Ok(added) => {
                let runtime_id = self.runtime_id_for_live_server(id);
                // Always reload a running server, even when the file already
                // had the name: the server's in-memory whitelist can be stale.
                let reloaded = self.send_players_command(id, "whitelist reload");
                if reloaded {
                    if let Some(runtime) = self.runtimes.get_mut(&runtime_id) {
                        if let Some(names) = minecraft::whitelist_names(&cfg.dir) {
                            runtime.observe_whitelist(names);
                        }
                        runtime.confirm_whitelisted(name);
                    }
                }
                if added && reloaded {
                    self.toast(
                        format!("Added {name} to the whitelist with its offline UUID."),
                        false,
                    );
                } else if added {
                    self.toast(
                        format!("Added {name} to whitelist.json. Restart the server to apply it."),
                        false,
                    );
                } else if reloaded {
                    self.toast(format!("Reloaded the whitelist for {name}."), false);
                } else {
                    self.toast(
                        format!(
                            "{name} is already in whitelist.json. Restart the server to apply it."
                        ),
                        false,
                    );
                }
            }
            Err(error) => self.toast(error, true),
        }
    }

    /// Removes one name from the whitelist. Offline mode edits the file itself
    /// and reloads it, matching the name by case so a lowercase stale entry is
    /// removed when the owner types the correct spelling. Online mode and
    /// remote servers keep the live command path.
    pub(crate) fn whitelist_remove_player(&mut self, id: &str, name: &str) {
        if !self.can_control_server(id) {
            self.toast("You have view-only access to this server.", true);
            return;
        }
        if let Some(reason) = self.server_offline_reason(id) {
            self.toast(reason, true);
            return;
        }
        let Some(cfg) = self.cfg.find(id).cloned() else {
            self.toast("That server is no longer in the list.", true);
            return;
        };
        if self.server_is_remote(id)
            || minecraft::Properties::load(&cfg.dir).get_bool("online-mode", true)
        {
            self.send_players_command(id, &format!("whitelist remove {name}"));
            return;
        }
        match minecraft::whitelist_remove_offline(&cfg.dir, name) {
            Ok(removed) => {
                if !removed {
                    self.toast(format!("{name} is not in whitelist.json."), false);
                    return;
                }
                let runtime_id = self.runtime_id_for_live_server(id);
                let reloaded = self.send_players_command(id, "whitelist reload");
                if reloaded {
                    if let Some(runtime) = self.runtimes.get_mut(&runtime_id) {
                        if let Some(names) = minecraft::whitelist_names(&cfg.dir) {
                            runtime.observe_whitelist(names);
                        }
                    }
                    self.toast(format!("Removed {name} from the whitelist."), false);
                } else {
                    self.toast(
                        format!(
                            "Removed {name} from whitelist.json. Restart the server to apply it."
                        ),
                        false,
                    );
                }
            }
            Err(error) => self.toast(error, true),
        }
    }

    /// Adds one player through the live server's own console. Used in online
    /// mode, where the server's Mojang lookup is authoritative. The runtime
    /// reads the reply and either moves the row or keeps the server's error.
    fn whitelist_refused_player(&mut self, id: &str, name: &str) {
        let runtime_id = self.runtime_id_for_live_server(id);
        let result = self
            .runtimes
            .get(&runtime_id)
            .map(|runtime| runtime.request_whitelist_add(name));
        match result {
            Some(Ok(())) => {}
            Some(Err(error)) => self.toast(error, true),
            None => self.toast("No running server accepted that command.", true),
        }
    }

    /// Saves server.properties and keeps the whitelist change in sync with a
    /// running JVM. The server keeps its own copy of the property in memory, so
    /// writing the file alone would not admit players until the next restart.
    pub(crate) fn save_server_properties(
        &mut self,
        id: &str,
        props: &Properties,
    ) -> Result<(), String> {
        if !self.can_control_server(id) {
            return Err("You have view-only access to this server.".to_string());
        }
        if let Some(reason) = self.server_offline_reason(id) {
            return Err(reason);
        }
        let Some(cfg) = self.cfg.find(id).cloned() else {
            return Err("that server is no longer in the list".to_string());
        };
        let before_props = self.read_server_properties(id, &cfg)?;
        let default = minecraft::whitelist_default(&cfg.version);
        let before = before_props.get_bool("white-list", default);
        let after = props.get_bool("white-list", default);
        let status = self.live_status_of(id);
        let transitional = !matches!(status, Status::Stopped | Status::Running);
        let whitelist_changed = before != after;
        // An absent key still reads as off for older versions, but the owner's
        // saved state must be physically present on disk. Write the canonical
        // key without disturbing any other edited property.
        let mut persisted = props.clone();
        persisted.set_bool("white-list", after);
        let command = whitelist_reconcile_command(status, after);
        let mut applied = false;
        if let Some(command) = command {
            if self.server_is_remote(id) {
                if let Ok(node) = self.node_for_server(id) {
                    if let Some(true) = node.send_and_wait(id, command) {
                        applied = true;
                    }
                }
            } else {
                let runtime_id = self.runtime_id_for_live_server(id);
                if self.runtimes.contains_key(&runtime_id) {
                    self.sync_node_runtime(&runtime_id);
                    if let Some(true) = self.node.send_and_wait(&runtime_id, command) {
                        applied = true;
                    }
                }
            }
        }

        // Persisting the user's save is unconditional. If the server rewrites
        // the file after this, the pending repair below restores these values.
        self.write_server_properties(id, &cfg, &persisted)?;
        if status == Status::Stopped {
            self.pending_properties.remove(id);
        } else {
            // Every save made while the server is alive stays authoritative
            // until it stops, including a confirmed live change and a shutdown
            // rewrite.
            self.pending_properties.insert(
                id.to_string(),
                PendingPropertiesSave {
                    props: persisted.clone(),
                    next_check: self.now + 0.25,
                    stop_attempted: false,
                },
            );
        }

        let toast = if let (true, Some(command)) = (applied, command) {
            format!("server.properties saved; `{command}` applied to the running server.")
        } else if transitional && (whitelist_changed || !after) {
            "server.properties saved; the server is starting or stopping. Restart it to apply the \
             whitelist."
                .to_string()
        } else if transitional {
            "server.properties saved; the server is starting or stopping. The saved properties will \
             be restored after it stops."
                .to_string()
        } else if command.is_some() {
            "server.properties saved; the running server did not confirm the whitelist change. \
             Restart it to apply the whitelist."
                .to_string()
        } else {
            "server.properties saved.".to_string()
        };
        self.toast(toast, false);
        Ok(())
    }

    /// Discards a pending settings repair when the user writes the file
    /// explicitly, so the newer explicit edit owns the file.
    pub(crate) fn discard_pending_properties(&mut self, id: &str) {
        self.pending_properties.remove(id);
    }

    /// Restores saved properties if the server rewrites server.properties after
    /// the save returned. The saved values stay authoritative until the server
    /// stops; the final write happens as soon as the stopped status is seen, so
    /// a shutdown rewrite cannot win even across a fast restart.
    fn repair_pending_properties(&mut self) {
        if self.pending_properties.is_empty() {
            return;
        }
        let now = self.now;
        let ids: Vec<String> = self.pending_properties.keys().cloned().collect();
        for id in ids {
            let Some(pending) = self.pending_properties.get(&id) else {
                continue;
            };
            let props = pending.props.clone();
            let Some(cfg) = self.cfg.find(&id).cloned() else {
                self.pending_properties.remove(&id);
                continue;
            };
            let node = if self.server_is_remote(&id) {
                match self.node_for_server(&id) {
                    Ok(node) => node,
                    Err(_) => continue,
                }
            } else {
                Arc::clone(&self.node)
            };
            let status = self.live_status_of(&id);
            if status == Status::Stopped {
                if pending.stop_attempted && now < pending.next_check {
                    continue;
                }
                if node.write_properties(&cfg.dir, &props).is_ok() {
                    self.pending_properties.remove(&id);
                } else if let Some(pending) = self.pending_properties.get_mut(&id) {
                    pending.stop_attempted = true;
                    pending.next_check = now + 0.25;
                }
                continue;
            }
            if now < pending.next_check {
                continue;
            }
            let current = self.read_server_properties(&id, &cfg).unwrap_or_default();
            if current != props {
                let _ = node.write_properties(&cfg.dir, &props);
            }
            if let Some(pending) = self.pending_properties.get_mut(&id) {
                pending.next_check = now + 0.25;
                pending.stop_attempted = false;
            }
        }
    }

    fn write_server_properties(
        &mut self,
        id: &str,
        cfg: &ServerConfig,
        props: &Properties,
    ) -> Result<(), String> {
        let node = self.node_for_server(id)?;
        node.write_properties(&cfg.dir, props)?;
        if let Some(state) = self.server_ui.get_mut(id) {
            state.props = props.clone();
            state.port = props.port();
        }
        Ok(())
    }

    /// Appends the recent tail of the server's own `logs/latest.log` to the
    /// console. Minecraft writes that file even while Crafthost is closed, so
    /// this recovers output from before the current app session (and from a
    /// crash that happened before the panel saw it).
    pub fn load_console_history(&mut self, id: &str) {
        if !self.can_view_server(id) {
            self.toast("You do not have access to this server.", true);
            return;
        }
        if self.server_is_remote(id) {
            if let Some(reason) = self.server_offline_reason(id) {
                self.toast(reason, true);
                return;
            }
            self.refresh_remote_server(id);
            let count = self
                .runtimes
                .get(id)
                .map(|runtime| runtime.cache.logs.len())
                .unwrap_or(0);
            self.toast(
                format!(
                    "Loaded {count} console line{} from the remote node replay buffer.",
                    if count == 1 { "" } else { "s" }
                ),
                false,
            );
            return;
        }
        let Some(dir) = self.cfg.find(id).map(|cfg| cfg.dir.clone()) else {
            return;
        };
        let runtime_id = self.runtime_id_for_live_server(id);
        let path = dir.join("logs").join("latest.log");
        let streaming = self.status_of(&runtime_id).is_active();
        let lines = match runtime::read_log_tail(&path, runtime::LOG_TAIL_LINES, streaming) {
            Ok(lines) => lines,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.toast(
                    "No logs/latest.log yet - start the server once to create it.",
                    false,
                );
                return;
            }
            Err(error) => {
                self.toast(format!("Could not read logs/latest.log: {error}"), true);
                return;
            }
        };
        if lines.is_empty() {
            // A live server can leave only an unterminated line in the file;
            // that line is deliberately skipped until the next load.
            let has_bytes = fs::metadata(&path).map(|m| m.len() > 0).unwrap_or(false);
            if streaming && has_bytes {
                self.toast(WAITING_FOR_LIVE_LOG, false);
            } else {
                self.toast("logs/latest.log is empty.", false);
            }
            return;
        }
        let previous = self
            .server_ui
            .entry(id.to_string())
            .or_default()
            .loaded_log_tail
            .clone();
        let previous_seq = self.server_ui.get(id).and_then(|ui| ui.loaded_log_seq);
        let console: Vec<String> = self
            .runtime(&runtime_id)
            .cache
            .logs
            .iter()
            .map(|line| line.text.clone())
            .collect();
        // A file that no longer overlaps the consumed tail was rotated or
        // truncated. Live lines delivered before this load may belong to the
        // old file, and matching them against the new one can import a line
        // the new run is about to deliver. Only output delivered since the
        // previous load may anchor a replaced file.
        let rotated =
            !previous.is_empty() && Self::new_history_lines(&previous, &lines).len() == lines.len();
        // Only real server output can anchor the file. The app's own notices
        // and command echoes are not in latest.log and would split the live
        // frontier if they were matched as if they were.
        let live_console: Vec<String> = self
            .runtime(&runtime_id)
            .cache
            .logs
            .iter()
            .filter(|line| {
                !line.history
                    && !matches!(line.kind, LogKind::System | LogKind::Command)
                    && (!rotated || previous_seq.is_none_or(|seq| line.seq > seq))
            })
            .map(|line| line.text.clone())
            .collect();
        let load = Self::history_load(&previous, &lines, &console, &live_console, streaming);
        let count = load.lines.len();
        if count > 0 {
            self.runtime(&runtime_id)
                .import_log("logs/latest.log", &load.lines);
        }
        let loaded_seq = self.runtime(&runtime_id).last_log_seq();
        if let Some(ui) = self.server_ui.get_mut(id) {
            ui.loaded_log_tail = load.consumed;
            ui.loaded_log_seq = Some(loaded_seq);
        }
        if count == 0 {
            if load.waiting {
                self.toast(WAITING_FOR_LIVE_LOG, false);
            } else {
                self.toast("No new lines in logs/latest.log.", false);
            }
            return;
        }
        self.toast(
            format!(
                "Loaded {count} new line{} from logs/latest.log.",
                if count == 1 { "" } else { "s" }
            ),
            false,
        );
    }

    /// Forgets what was imported so the next load starts from the whole tail
    /// again. Only clearing the console resets it: a log that disappears and
    /// is recreated must keep the old memory, otherwise the live block already
    /// shown below an appended older block could be imported a second time.
    pub(crate) fn reset_loaded_history(&mut self, id: &str) {
        if let Some(ui) = self.server_ui.get_mut(id) {
            ui.loaded_log_tail.clear();
            ui.loaded_log_seq = None;
        }
    }

    /// The part of `current` that follows the tail already loaded from
    /// `previous`. The largest suffix/prefix overlap handles a log that merely
    /// grew; a rotated or unrelated file has no overlap and loads from the
    /// start. Matching the largest overlap keeps repeated identical lines from
    /// being appended twice.
    fn new_history_lines<'a>(previous: &[String], current: &'a [String]) -> &'a [String] {
        let max = previous.len().min(current.len());
        let overlap = (1..=max)
            .rev()
            .find(|&count| previous[previous.len() - count..] == current[..count])
            .unwrap_or(0);
        &current[overlap..]
    }

    /// Decides what a load should append. The previous import removes lines
    /// already handled; matching against the whole current tail, not just the
    /// post-overlap suffix, keeps a visible line that predates that suffix as
    /// the live anchor. Only live console lines (not appended history blocks)
    /// define the frontier, and the frontier is the newest file line that
    /// occurrence matching can account for, so a repeated line never reaches
    /// past an in-flight copy. While streaming, nothing newer than the frontier
    /// is imported: those lines are still in flight and the live reader will
    /// deliver them.
    fn history_load(
        previous: &[String],
        current: &[String],
        console: &[String],
        live_console: &[String],
        streaming: bool,
    ) -> HistoryLoad {
        let new_lines = Self::new_history_lines(previous, current);
        let start = current.len() - new_lines.len();
        let visible = Self::console_matches(current, console);
        // The frontier uses the same one-for-one occurrence matching as
        // visibility, so an older visible copy of a repeated line cannot
        // vouch for a newer copy that is still in flight. Only live console
        // lines are considered, so appended history cannot move it backwards.
        let live_visible = Self::console_matches(current, live_console);
        let frontier = live_visible.iter().rposition(|&shown| shown);
        let mut imported = vec![false; current.len()];
        let mut lines = Vec::new();
        if !streaming {
            for (index, line) in current.iter().enumerate().skip(start) {
                if !visible[index] {
                    imported[index] = true;
                    lines.push(line.clone());
                }
            }
        } else if let Some(frontier) = frontier {
            for (index, line) in current.iter().enumerate().take(frontier).skip(start) {
                if !visible[index] {
                    imported[index] = true;
                    lines.push(line.clone());
                }
            }
        }
        // Persist only a prefix that is unambiguously accounted for: retained
        // by the previous import, imported now, or a visible line whose text is
        // unique in the file. A repeated line may be an older on-screen copy
        // while the newer copy is still in flight, so consuming it here could
        // permanently lose it if the live reader never delivers it. A repeated
        // visible line stays out of the consumed prefix and is re-evaluated on
        // the next load; the count matching keeps it from being duplicated.
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for line in current {
            *counts.entry(line.as_str()).or_default() += 1;
        }
        let mut consumed_len = 0;
        for (index, line) in current.iter().enumerate() {
            let unambiguous_visible = visible[index] && counts[line.as_str()] == 1;
            if index < start || imported[index] || unambiguous_visible {
                consumed_len = index + 1;
            } else {
                break;
            }
        }
        // With no live anchor (for example, right after Clear), importing the
        // whole tail could duplicate the newest lines when they stream in. The
        // previous consumed prefix is retained until a live line anchors the
        // file again or the server stops.
        let consumed = if streaming {
            if frontier.is_some() {
                current[..consumed_len].to_vec()
            } else {
                previous.to_vec()
            }
        } else {
            current.to_vec()
        };
        HistoryLoad {
            lines,
            consumed,
            waiting: streaming && frontier.is_none(),
        }
    }

    /// Marks the candidate occurrences the console already shows, oldest first,
    /// and returns the flags. Each console occurrence accounts for one candidate
    /// occurrence, independent of the order the two blocks appear in: live
    /// output sits above appended history, so an ordered cursor would let an
    /// old imported block hide newer live lines. Oldest-first is deliberate:
    /// with repeated identical lines, it leaves a newer occurrence unmatched
    /// rather than treating an in-flight copy as the one already on screen.
    /// System lines that are not in the file find no match.
    fn console_matches(candidate: &[String], console: &[String]) -> Vec<bool> {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for line in console {
            *counts.entry(line.as_str()).or_default() += 1;
        }
        let mut visible = vec![false; candidate.len()];
        for (index, line) in candidate.iter().enumerate() {
            let Some(count) = counts.get_mut(line.as_str()) else {
                continue;
            };
            if *count > 0 {
                *count -= 1;
                visible[index] = true;
            }
        }
        visible
    }

    /// Any restore job currently touching this server's folder. Keyed by the
    /// canonical directory, so a second config for the same folder cannot race.
    pub fn restore_in_flight(&self, id: &str) -> bool {
        let Some(dir) = self.dir_key(id) else {
            return false;
        };
        self.jobs.iter().any(|job| {
            !job.finished && matches!(&job.kind, JobKind::Restore { .. }) && job_in_dir(job, &dir)
        })
    }

    /// Any background job currently touching this server's folder. The scope is
    /// captured when the job starts, so it still applies if the config that
    /// started the job is removed while the job runs.
    pub fn job_in_flight(&self, id: &str) -> bool {
        let Some(dir) = self.dir_key(id) else {
            return false;
        };
        self.jobs
            .iter()
            .any(|job| !job.finished && job_in_dir(job, &dir))
    }

    /// Whether this job belongs to the selected server or to another config for
    /// the same folder. The panel shows such jobs so a duplicate import still
    /// names the restore that is busy.
    fn job_touches_dir(&self, job: &Job, id: &str) -> bool {
        if job.server.as_deref() == Some(id) {
            return true;
        }
        let Some(dir) = self.dir_key(id) else {
            return false;
        };
        job_in_dir(job, &dir)
    }

    /// Closing mid-swap would strand a half-renamed world, so the window stays
    /// open until every restore or migration job has finished.
    pub fn can_close(&self) -> bool {
        self.tunnel_pending.is_empty()
            && self.playit_pending.is_empty()
            && !self.playit.setup.active
            && self.update.download.is_none()
            && !self.jobs.iter().any(|job| {
                !job.finished
                    && matches!(
                        &job.kind,
                        JobKind::Restore { .. }
                            | JobKind::Migration { .. }
                            | JobKind::LoaderCreate { .. }
                            | JobKind::SoftwareCreate { .. }
                            | JobKind::DirectCreate { .. }
                            | JobKind::Provision { .. }
                            | JobKind::Java { .. }
                            | JobKind::ServerDownload { initial: true, .. }
                    )
            })
    }

    /// Re-checks the stopped state and starts a background restore. Returns
    /// false when the request was refused.
    pub fn request_restore(&mut self, id: &str, path: PathBuf) -> bool {
        if !self.can_control_server(id) {
            self.toast("You have view-only access to this server.", true);
            return false;
        }
        if let Some(reason) = self.server_offline_reason(id) {
            self.toast(reason, true);
            return false;
        }
        let Some(cfg) = self.cfg.find(id).cloned() else {
            return false;
        };
        if self.live_status_of(id).is_active() {
            crate::applog::info(&format!(
                "Restore refused for {id}: the server is not stopped"
            ));
            self.toast("Stop the server before restoring a backup.", true);
            return false;
        }
        if self.restore_in_flight(id) {
            crate::applog::info(&format!(
                "Restore refused for {id}: a restore is already running"
            ));
            self.toast("A restore is already running for this server.", true);
            return false;
        }
        if self.job_in_flight(id) {
            crate::applog::info(&format!("Restore refused for {id}: another job is running"));
            self.toast(
                "Wait for the running background job to finish before restoring.",
                true,
            );
            return false;
        }
        let archive_name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "backup".to_string());
        let label = format!("Restoring {}", cfg.name);
        let level = self
            .read_server_properties(id, &cfg)
            .map(|props| props.level_name())
            .unwrap_or_else(|_| "world".to_string());
        let context = ArchiveContext {
            server_id: id.to_string(),
            server_name: cfg.name.clone(),
            minecraft_version: cfg.version.clone(),
            loader: cfg.software.clone(),
        };
        let dir = cfg.dir;
        if let Some(state) = self.server_ui.get_mut(id) {
            // A timed restart must not start a JVM while the world is swapped.
            state.restart_at = None;
        }
        let audit_target = cfg.name.clone();
        let audit_detail = format!("Restored from {archive_name}");
        self.log_audit(audit::action::BACKUP_RESTORE, audit_target, audit_detail);
        let node = match self.node_for_server(id) {
            Ok(node) => node,
            Err(error) => {
                self.toast(error, true);
                return false;
            }
        };
        let request = BackupRestoreRequest {
            server_dir: dir.clone(),
            archive: path,
            context,
            level,
        };
        self.spawn_job(
            label,
            Some(id.to_string()),
            Some(dir),
            JobKind::Restore {
                server_id: id.to_string(),
                archive_name,
            },
            Box::new(move |progress| {
                let outcome =
                    node.restore_backup_with_progress(request, &mut |fraction, message| {
                        progress(fraction, message);
                    })?;
                let detail = if outcome.report.worlds.is_empty() {
                    "configuration files".to_string()
                } else {
                    outcome.report.worlds.join(", ")
                };
                progress(1.0, &detail);
                Ok(())
            }),
        );
        true
    }

    pub fn refresh_backups(&mut self, id: &str) {
        if !self.can_view_server(id) {
            return;
        }
        let Some(cfg) = self.cfg.find(id).cloned() else {
            return;
        };
        let node = match self.node_for_server(id) {
            Ok(node) => node,
            Err(_) => return,
        };
        let list = node.list_backups(&cfg.dir).unwrap_or_default();
        // Keep the central store's backup section in step with the node list.
        if let Err(error) = crate::panel::save_backups_in(&crate::model::data_dir(), id, &list) {
            crate::applog::info(&format!("Could not save backup list: {error}"));
        }
        let ui = self.server_ui.entry(id.to_string()).or_default();
        ui.backups = list;
        ui.backups_at = Some(Instant::now());
    }

    /// Ends a backup pause through the normal save path. Safe to call more than
    /// once: only the first call clears the marker.
    fn resume_world_saves(&mut self, id: &str) {
        let paused = self
            .server_ui
            .get_mut(id)
            .and_then(|state| state.saves_paused.take())
            .is_some();
        if !paused || !self.live_status_of(id).is_active() {
            return;
        }
        let sent = if self.server_is_remote(id) {
            self.node_for_server(id)
                .map(|node| node.send(id, "save-on"))
                .unwrap_or(false)
        } else {
            let runtime_id = self.runtime_id_for_live_server(id);
            self.runtimes.contains_key(&runtime_id) && {
                self.sync_node_runtime(&runtime_id);
                self.node.send(&runtime_id, "save-on")
            }
        };
        if sent {
            let name = self
                .cfg
                .find(id)
                .map(|cfg| cfg.name.clone())
                .unwrap_or_else(|| id.to_string());
            crate::applog::info(&format!("Backup: world saving resumed for {name}"));
        }
    }

    pub fn spawn_job(
        &mut self,
        label: impl Into<String>,
        server: Option<String>,
        dir: Option<PathBuf>,
        kind: JobKind,
        work: JobWork,
    ) -> Arc<Mutex<JobProgress>> {
        let progress = Arc::new(Mutex::new(JobProgress {
            fraction: 0.0,
            message: "Starting".to_string(),
            done: false,
            error: None,
        }));
        let cancel = match &kind {
            JobKind::ServerDownload {
                cancel: Some(cancel),
                ..
            } => cancel.clone(),
            JobKind::Java { cancel, .. }
            | JobKind::LoaderCreate { cancel, .. }
            | JobKind::SoftwareCreate { cancel, .. }
            | JobKind::DirectCreate { cancel, .. }
            | JobKind::Provision { cancel, .. }
            | JobKind::LocalModpack { cancel, .. }
            | JobKind::CatalogInstall { cancel, .. }
            | JobKind::ContentInstall { cancel, .. }
            | JobKind::Migration { cancel, .. }
            | JobKind::Multiworld { cancel, .. } => cancel.clone(),
            _ => Arc::new(AtomicBool::new(false)),
        };
        let for_finish = progress.clone();
        let worker = std::thread::spawn(move || run_job(for_finish, work));

        self.jobs.push(Job {
            label: label.into(),
            server,
            dir: dir.map(|dir| canonical_dir(&dir)),
            progress: progress.clone(),
            kind,
            finished: false,
            cancel,
            worker: Some(worker),
        });
        // Show the new progress row now instead of waiting for the next click.
        self.ctx.request_repaint();
        progress
    }

    /// Copies a validated plugin/mod plan on the existing background-job
    /// thread. The callers have already applied the running-server and
    /// folder-job guards; this method only owns the copy and its completion.
    pub(crate) fn start_file_install(&mut self, server_id: &str, plan: files::InstallPlan) {
        if !self.can_control_server(server_id) {
            self.toast("You have view-only access to this server.", true);
            return;
        }
        let Some(cfg) = self.cfg.find(server_id).cloned() else {
            return;
        };
        let name = plan.file_name();
        let label = format!("Installing {name} into {}", plan.destination_kind.folder());
        self.log_audit(
            audit::action::FILE_EDIT,
            cfg.name.clone(),
            format!("Installed {name} into {}", plan.destination_kind.folder()),
        );
        let kind = JobKind::InstallFile {
            server_id: server_id.to_string(),
            relative: plan.relative.clone(),
            source: plan.source.clone(),
        };
        let node = match self.node_for_server(server_id) {
            Ok(node) => node,
            Err(error) => {
                self.toast(error, true);
                return;
            }
        };
        self.spawn_job(
            label,
            Some(server_id.to_string()),
            Some(cfg.dir),
            kind,
            Box::new(move |progress| {
                progress(0.05, "Copying file");
                let request = InstallFileRequest {
                    root: plan.root.clone(),
                    source: plan.source.clone(),
                    relative: plan.relative.clone(),
                    destination: plan.destination_kind,
                    overwrite: plan.overwrite,
                };
                node.install_file(request)?;
                progress(1.0, "Installed");
                Ok(())
            }),
        );
    }

    /// Builds the automatic before-install backup request for a server.
    fn content_install_backup_request(
        &self,
        cfg: &crate::model::ServerConfig,
    ) -> BackupCreateRequest {
        let level = crate::minecraft::Properties::load(&cfg.dir)
            .level_name()
            .to_string();
        BackupCreateRequest {
            server_dir: cfg.dir.clone(),
            context: ArchiveContext {
                server_id: cfg.id.clone(),
                server_name: cfg.name.clone(),
                minecraft_version: cfg.version.clone(),
                loader: cfg.software.clone(),
            },
            level,
            world_only: false,
            reason: Reason::BeforeInstall,
        }
    }

    /// Downloads one browsed archive, then hands it to the safe content copy.
    /// The record is saved only after the final file exists.
    pub(crate) fn start_content_install(&mut self, server_id: &str, plan: ContentInstallPlan) {
        if !self.can_control_server(server_id) {
            self.toast("You have view-only access to this server.", true);
            return;
        }
        if self.live_status_of(server_id).is_active() {
            self.toast("Stop the server before changing content files.", true);
            return;
        }
        if self.job_in_flight(server_id) {
            self.toast(
                "Wait for the background job to finish before changing files.",
                true,
            );
            return;
        }
        let Some(cfg) = self.cfg.find(server_id).cloned() else {
            return;
        };
        if plan.kind == InstallContentKind::Modpacks {
            self.start_modpack_install(server_id, &cfg, plan);
            return;
        }
        let name = match content_install::sanitize_install_name(&plan.record.file_name) {
            Ok(name) => name,
            Err(error) => {
                self.toast(error, true);
                return;
            }
        };
        let folder = match plan.kind.server_folder(&cfg.dir, &plan.world) {
            Ok(folder) => folder,
            Err(error) => {
                self.toast(error, true);
                return;
            }
        };
        let relative = folder
            .strip_prefix(&cfg.dir)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| folder.clone())
            .join(&name);
        let mut record = plan.record;
        record.file_name = name.clone();
        let record_path = content_install::metadata_path(&crate::model::data_dir(), server_id);
        let extra_record_path = record_path.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let kind = JobKind::ContentInstall {
            server_id: server_id.to_string(),
            relative: relative.clone(),
            record: Box::new(record.clone()),
            record_path,
            cancel: cancel.clone(),
        };
        let label = format!("Installing {} from Modrinth", record.title);
        let url = plan.url;
        let target_kind = plan.kind;
        let world = plan.world;
        let overwrite = plan.overwrite;
        let extra_files = plan.extra_files;
        let node = match self.node_for_server(server_id) {
            Ok(node) => node,
            Err(error) => {
                self.toast(error, true);
                return;
            }
        };
        let remote = self.server_is_remote(server_id);
        let remote_request = remote.then(|| node::ModrinthInstallRequest {
            server_dir: cfg.dir.clone(),
            kind: target_kind,
            slug: record.slug.clone(),
            version_id: record.version_id.clone(),
            overwrite,
            api_base: self.catalog_base.clone(),
        });
        let backup_request = self.content_install_backup_request(&cfg);
        let catalog_base = self.catalog_base.clone();
        let server_dir = cfg.dir.clone();
        self.spawn_job(
            label,
            Some(server_id.to_string()),
            Some(cfg.dir.clone()),
            kind,
            Box::new(move |progress| {
                progress(0.01, "Writing automatic backup");
                node.create_backup(backup_request).map_err(|error| {
                    format!(
                        "Install stopped before any file was placed: the automatic backup failed: {error}"
                    )
                })?;
                if let Some(request) = remote_request {
                    progress(0.05, &format!("Downloading on the node: {}", request.slug));
                    let result = node.install_modrinth(request)?;
                    for extra in &extra_files {
                        let extra_result = node.install_modrinth(node::ModrinthInstallRequest {
                            server_dir: server_dir.clone(),
                            kind: target_kind,
                            slug: extra.record.slug.clone(),
                            version_id: extra.record.version_id.clone(),
                            overwrite: false,
                            api_base: catalog_base.clone(),
                        })?;
                        let mut extra_record = extra.record.clone();
                        extra_record.file_name = extra_result.file_name;
                        content_install::record_install(&extra_record_path, extra_record)?;
                    }
                    progress(1.0, &format!("Installed {}", result.file_name));
                    return Ok(());
                }
                let temp_root = crate::platform::temp_dir().join(format!(
                    "crafthost-content-{}-{}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos()
                ));
                fs::create_dir_all(&temp_root)
                    .map_err(|error| format!("Could not prepare the download: {error}"))?;
                let source = temp_root.join(&name);
                let result = (|| {
                    progress(0.05, &format!("Downloading {name}"));
                    minecraft::download_to_limited_cancellable(
                        &url,
                        &source,
                        Some(content_install::MAX_INSTALL_BYTES),
                        &worker_cancel,
                        &mut |fraction, note| progress(0.05 + fraction * 0.55, note),
                    )
                    .map_err(|error| format!("Download failed for {name}: {error:#}"))?;
                    if worker_cancel.load(Ordering::Relaxed) {
                        return Err("Install cancelled.".to_string());
                    }
                    progress(0.62, &format!("Installing {name}"));
                    content_install::install_file(
                        &source,
                        &server_dir,
                        target_kind,
                        &world,
                        &name,
                        overwrite,
                    )?;
                    for (index, extra) in extra_files.iter().enumerate() {
                        if worker_cancel.load(Ordering::Relaxed) {
                            return Err("Install cancelled.".to_string());
                        }
                        let extra_name = content_install::sanitize_install_name(
                            &extra.record.file_name,
                        )?;
                        let extra_source = temp_root.join(&extra_name);
                        let base_fraction = 0.66 + 0.30 * (index as f32 / extra_files.len().max(1) as f32);
                        progress(base_fraction, &format!("Downloading dependency {extra_name}"));
                        minecraft::download_to_limited_cancellable(
                            &extra.url,
                            &extra_source,
                            Some(content_install::MAX_INSTALL_BYTES),
                            &worker_cancel,
                            &mut |fraction, note| {
                                progress(base_fraction + fraction * 0.04, note)
                            },
                        )
                        .map_err(|error| {
                            format!("Download failed for required dependency {extra_name}: {error:#}")
                        })?;
                        progress(base_fraction + 0.05, &format!("Installing dependency {extra_name}"));
                        content_install::install_file(
                            &extra_source,
                            &server_dir,
                            target_kind,
                            "",
                            &extra_name,
                            false,
                        )?;
                        let mut extra_record = extra.record.clone();
                        extra_record.file_name = extra_name;
                        content_install::record_install(&extra_record_path, extra_record)?;
                    }
                    progress(1.0, &format!("Installed {name}"));
                    Ok(())
                })();
                let _ = fs::remove_dir_all(&temp_root);
                result
            }),
        );
    }

    /// Downloads one `.mrpack`, installs only its server part into the server
    /// folder and keeps a record. Every file is staged and hash-checked before
    /// the first move into the server folder.
    pub(crate) fn start_modpack_install(
        &mut self,
        server_id: &str,
        cfg: &crate::model::ServerConfig,
        plan: ContentInstallPlan,
    ) {
        let name = match content_install::sanitize_install_name(&plan.record.file_name) {
            Ok(name) => name,
            Err(error) => {
                self.toast(error, true);
                return;
            }
        };
        let mut record = plan.record;
        record.file_name = name.clone();
        let relative = PathBuf::from(&name);
        let record_path = content_install::metadata_path(&crate::model::data_dir(), server_id);
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let kind = JobKind::ContentInstall {
            server_id: server_id.to_string(),
            relative: relative.clone(),
            record: Box::new(record.clone()),
            record_path,
            cancel: cancel.clone(),
        };
        let label = format!("Installing {} from Modrinth", record.title);
        let url = plan.url;
        let overwrite = plan.overwrite;
        let node = match self.node_for_server(server_id) {
            Ok(node) => node,
            Err(error) => {
                self.toast(error, true);
                return;
            }
        };
        let remote = self.server_is_remote(server_id);
        let remote_request = remote.then(|| node::ModrinthInstallRequest {
            server_dir: cfg.dir.clone(),
            kind: InstallContentKind::Modpacks,
            slug: record.slug.clone(),
            version_id: record.version_id.clone(),
            overwrite,
            api_base: self.catalog_base.clone(),
        });
        let backup_request = self.content_install_backup_request(cfg);
        let server_dir = cfg.dir.clone();
        self.spawn_job(
            label,
            Some(server_id.to_string()),
            Some(cfg.dir.clone()),
            kind,
            Box::new(move |progress| {
                progress(0.01, "Writing automatic backup");
                node.create_backup(backup_request).map_err(|error| {
                    format!(
                        "Install stopped before any file was placed: the automatic backup failed: {error}"
                    )
                })?;
                if let Some(request) = remote_request {
                    progress(0.05, &format!("Downloading on the node: {}", request.slug));
                    let result = node.install_modrinth(request)?;
                    progress(1.0, &format!("Installed {}", result.file_name));
                    return Ok(());
                }
                let temp_root = crate::platform::temp_dir().join(format!(
                    "crafthost-modpack-{}-{}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos()
                ));
                fs::create_dir_all(&temp_root)
                    .map_err(|error| format!("Could not prepare the download: {error}"))?;
                let archive = temp_root.join(&name);
                let result = (|| {
                    progress(0.0, &format!("Downloading {name}"));
                    minecraft::download_to_limited_cancellable(
                        &url,
                        &archive,
                        Some(content_install::MAX_INSTALL_BYTES),
                        &worker_cancel,
                        &mut |fraction, note| progress(fraction * 0.15, note),
                    )
                    .map_err(|error| format!("Download failed for {name}: {error:#}"))?;
                    if worker_cancel.load(Ordering::Relaxed) {
                        return Err("Install cancelled.".to_string());
                    }
                    let mut download = |file_url: &str, target: &Path| {
                        if !crate::mrpack::is_allowed_download_url(file_url) {
                            return Err(
                                "the modpack returned a download address that is not secure"
                                    .to_string(),
                            );
                        }
                        minecraft::download_to_limited_cancellable(
                            file_url,
                            target,
                            Some(content_install::MAX_INSTALL_BYTES),
                            &worker_cancel,
                            &mut |_, _| {},
                        )
                        .map_err(|error| format!("{error:#}"))
                    };
                    crate::mrpack::install_mrpack(
                        &archive,
                        &server_dir,
                        overwrite,
                        &worker_cancel,
                        &mut |fraction, note| progress(0.15 + fraction * 0.85, note),
                        &mut download,
                    )?;
                    Ok(())
                })();
                let _ = fs::remove_dir_all(&temp_root);
                result
            }),
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn download_server_version(
        &mut self,
        server_id: &str,
        entry: VersionEntry,
        software: String,
        initial: bool,
        created_dir: bool,
        geyser_port: Option<u16>,
        experimental: bool,
    ) {
        let version = entry.id.clone();
        self.start_download(
            server_id,
            version,
            Some(entry),
            software,
            initial,
            created_dir,
            geyser_port,
            experimental,
        );
    }

    pub fn download_paper_version(
        &mut self,
        server_id: &str,
        version: String,
        initial: bool,
        created_dir: bool,
        geyser_port: Option<u16>,
        experimental: bool,
    ) {
        self.start_download(
            server_id,
            version,
            None,
            minecraft::SOFTWARE_PAPER.to_string(),
            initial,
            created_dir,
            geyser_port,
            experimental,
        );
    }

    /// Downloads a version by id, fetching Mojang's list inside the job when the
    /// panel has not loaded it yet (an imported server needs this).
    pub fn download_version(&mut self, server_id: &str, version: String) {
        if !self.can_settings_server(server_id) {
            self.toast("Your role cannot change settings on this server.", true);
            return;
        }
        let software = self
            .cfg
            .find(server_id)
            .map(|cfg| cfg.software.clone())
            .unwrap_or_else(|| minecraft::SOFTWARE_VANILLA.to_string());
        self.start_download(
            server_id, version, None, software, false, false, None, false,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn start_download(
        &mut self,
        server_id: &str,
        version: String,
        entry: Option<VersionEntry>,
        software: String,
        initial: bool,
        created_dir: bool,
        geyser_port: Option<u16>,
        experimental: bool,
    ) {
        self.action_error = None;
        if self.job_in_flight(server_id) {
            self.toast(
                "A background job is already running for this server. Wait for it to finish.",
                true,
            );
            return;
        }
        if self.status_of(server_id).is_active() {
            self.toast("Stop the server before replacing its jar.", true);
            return;
        }
        let Some(cfg) = self.cfg.find(server_id).cloned() else {
            self.toast(
                "That server is no longer in the list. Reopen this window and try again.",
                true,
            );
            return;
        };
        if self.pro_mode_in_effect(server_id) {
            self.toast(
                "Pro mode keeps this server's jar and launch under your control. Turn Pro mode off before Crafthost downloads or replaces a jar.",
                true,
            );
            return;
        }
        let dir = cfg.dir.clone();
        let paper = software == minecraft::SOFTWARE_PAPER;
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let label = if paper {
            format!("Downloading Paper {version}")
        } else {
            format!("Downloading Minecraft {version}")
        };
        let kind = JobKind::ServerDownload {
            server_id: server_id.to_string(),
            version: version.clone(),
            software: software.clone(),
            initial,
            created_dir,
            geyser_port,
            cancel: Some(cancel),
        };
        let sources = self.software_sources.clone();
        self.spawn_job(
            label,
            Some(server_id.to_string()),
            Some(dir.clone()),
            kind,
            Box::new(move |progress| {
                let cancel = Some(worker_cancel.as_ref());
                if paper {
                    let artifact = software::fetch_artifact(
                        ServerFlavor::Paper,
                        &version,
                        &sources,
                        experimental,
                    )
                    .map_err(|e| format!("{e:#}"))?;
                    software::download_artifact(
                        &artifact,
                        &dir.join("server.jar"),
                        worker_cancel.as_ref(),
                        progress,
                    )
                    .map_err(|e| format!("{e:#}"))?;
                } else {
                    let entry = match entry {
                        Some(entry) => entry,
                        None => {
                            progress(0.01, "Reading Mojang's version list");
                            let versions =
                                minecraft::fetch_versions().map_err(|e| format!("{e:#}"))?;
                            versions
                                .into_iter()
                                .find(|candidate| candidate.id == version)
                                .ok_or_else(|| {
                                    format!("Minecraft {version} is not in Mojang's version list")
                                })?
                        }
                    };
                    let target = dir.join("server.jar");
                    minecraft::download_server_to_cancellable(&entry, &target, cancel, progress)
                        .map(|_| ())
                        .map_err(|e| format!("{e:#}"))?;
                }
                if let Some(port) = geyser_port {
                    let flavor = ServerFlavor::from_software(&software)
                        .ok_or_else(|| format!("unsupported software {software}"))?;
                    software::install_geyser(
                        &dir,
                        flavor,
                        &version,
                        port,
                        &sources,
                        worker_cancel.as_ref(),
                        progress,
                    )
                    .map_err(|error| format!("{error:#}"))?;
                }
                Ok(())
            }),
        );
    }

    pub fn create_backup(&mut self, id: &str) {
        if !self.can_control_server(id) {
            self.toast("You have view-only access to this server.", true);
            return;
        }
        let policy = self.cfg.schedules(id).backup;
        let _ = self.start_backup(id, false, policy.retention.max(1), policy.retention_days);
    }

    /// The only write path for scheduling policy. Backups and Settings both
    /// pass a complete schedule through this setter; no UI module writes config
    /// directly and no Settings draft owns a copy that could roll it back.
    pub fn save_runtime_config(&mut self, id: &str, cfg: &ServerConfig) {
        if !self.can_settings_server(id) {
            self.toast("Your role cannot change settings on this server.", true);
            return;
        }
        if let Some(reason) = self.server_offline_reason(id) {
            self.toast(reason, true);
            return;
        }
        let Some(stored) = self.cfg.find(id).cloned() else {
            return;
        };
        let edited = normalized_runtime_edit(&stored, cfg.clone());
        if edited == stored {
            return;
        }
        let changed = changed_server_fields(&stored, &edited);
        if let Some(target) = self.cfg.find_mut(id) {
            *target = edited;
        }
        self.cfg.save();
        self.log_audit(
            audit::action::CONFIG_CHANGE,
            stored.name,
            format!("Runtime settings: {changed}"),
        );
    }

    fn remove_server_config(&mut self, id: &str) -> Result<(), String> {
        let previous = self.cfg.clone();
        self.cfg.servers.retain(|server| server.id != id);
        self.cfg.schedules.remove(id);
        self.cfg.shares.retain(|share| share.server_id != id);
        self.cfg.members.retain(|member| member.server_id != id);
        self.cfg.invites.retain(|invite| invite.server_id != id);
        if let Err(error) = self.cfg.try_save() {
            self.cfg = previous;
            return Err(format!(
                "could not save the server list, so nothing was deleted: {error}"
            ));
        }
        self.refresh_java_runtimes();
        Ok(())
    }

    /// Removes a server. `keep_files` is the soft path: the runtime, tunnel and
    /// app entry are removed, but the folder, external backups and Java firewall
    /// rule are deliberately left alone. A hard delete stops Java, cancels and
    /// joins every folder job, removes its Java firewall rules, and only then
    /// deletes the folder and backups.
    pub fn delete_server(&mut self, id: &str, keep_files: bool) -> Result<DeleteOutcome, String> {
        if !self.can_manage_server(id) {
            return Err(
                "only the server owner or an owner-role account can delete a server".to_string(),
            );
        }
        let cfg = self
            .cfg
            .find(id)
            .cloned()
            .ok_or_else(|| "that server is no longer configured".to_string())?;
        let dir = cfg.dir.clone();
        let remote = self.server_is_remote(id);

        if !keep_files {
            if !remote {
                validate_delete_target(&dir)?;
            }
            if self
                .cfg
                .servers
                .iter()
                .any(|other| other.id != id && same_folder(&other.dir, &dir))
            {
                return Err(format!(
                    "another Crafthost server entry uses {}. Remove that entry first so its files cannot be deleted by mistake.",
                    dir.display()
                ));
            }
        }
        if self.firewall.running() && self.firewall_pending_start.as_deref() == Some(id) {
            return Err(
                "the Windows Firewall approval for this server is still running. Wait for it to finish, then delete again."
                    .to_string(),
            );
        }

        // Close the public relay first, then give the JVM a chance to save.
        self.stop_tunnel(id);
        // The worker owns the cancellation bit too, so dropping the pending
        // entry cannot leak a relay that finishes connecting later.
        self.tunnel_pending.remove(id);
        self.tunnel_errors.remove(id);
        self.stop_runtime_for_delete(id)?;
        self.cancel_and_wait_jobs_for(id, &dir);

        if !keep_files && remote {
            let node = self.node_for_server(id)?;
            node.delete_server_folder(&dir)?;
            self.remove_server_config(id)?;
            self.forget_deleted_ui(id, &cfg, &dir);
            if let Some(external) = backup::external_backups_dir(id) {
                remove_path_if_present(&external, "external backup folder")?;
            }
            self.log_audit(
                audit::action::SERVER_DELETE,
                &cfg.name,
                "Server, files and backups deleted on the remote node",
            );
            return Ok(DeleteOutcome::default());
        }

        if !keep_files {
            let mut warnings = Vec::new();
            // Save the checked config first. If this fails, no firewall rule
            // has been touched and the server remains usable; the previous
            // order removed rules and then failed the save, leaving a running
            // server without its allow rule.
            self.remove_server_config(id)?;
            let mut java_paths: Vec<PathBuf> = cfg
                .firewall_java_paths
                .iter()
                .filter(|path| !path.trim().is_empty())
                .map(PathBuf::from)
                .collect();
            if let Some(java) = self.java_for_delete(&cfg) {
                java_paths.push(java);
            }
            let mut seen = Vec::<String>::new();
            for java in java_paths {
                let key = java.to_string_lossy().to_lowercase();
                if seen.contains(&key) {
                    continue;
                }
                seen.push(key);
                if self.other_server_uses_java(id, java.as_path()) {
                    // One executable has one Firewall rule. Keep it while a
                    // server that remains can still start through it.
                    continue;
                }
                if let Err(error) = (self.firewall_remover)(java.as_path()) {
                    warnings.push(format!(
                        "The server was deleted, but its Java firewall rule for {} could not be removed: {error}",
                        java.display()
                    ));
                }
            }

            self.forget_deleted_ui(id, &cfg, &dir);
            if let Some(external) = backup::external_backups_dir(id) {
                remove_path_if_present(&external, "external backup folder")?;
            }
            remove_path_if_present(&dir, "server folder")?;
            self.log_audit(
                audit::action::SERVER_DELETE,
                &cfg.name,
                if keep_files {
                    "Removed from app, files kept"
                } else {
                    "Server, files and backups deleted"
                },
            );
            return Ok(DeleteOutcome { warnings });
        }

        self.remove_server_config(id)?;
        self.forget_deleted_ui(id, &cfg, &dir);
        self.log_audit(
            audit::action::SERVER_DELETE,
            &cfg.name,
            if keep_files {
                "Removed from app, files kept"
            } else {
                "Server, files and backups deleted"
            },
        );
        Ok(DeleteOutcome::default())
    }

    fn remember_firewall_java(&mut self, id: &str, java: &str) {
        let java = java.trim();
        if java.is_empty() {
            return;
        }
        let Some(cfg) = self.cfg.find_mut(id) else {
            return;
        };
        if cfg
            .firewall_java_paths
            .iter()
            .any(|known| known.eq_ignore_ascii_case(java))
        {
            return;
        }
        cfg.firewall_java_paths.push(java.to_string());
        self.cfg.save();
    }

    fn other_server_uses_java(&self, id: &str, java: &Path) -> bool {
        self.cfg.servers.iter().any(|other| {
            other.id != id
                && (other
                    .java_path
                    .trim()
                    .eq_ignore_ascii_case(&java.to_string_lossy())
                    || other
                        .firewall_java_paths
                        .iter()
                        .any(|known| known.trim().eq_ignore_ascii_case(&java.to_string_lossy())))
        })
    }

    fn java_for_delete(&self, cfg: &ServerConfig) -> Option<PathBuf> {
        // Never guess an installed runtime here: a rule belongs to the exact
        // configured executable, and a guessed Java may be shared with another
        // server. Automatic runtimes are covered by the recorded rule history.
        let configured = cfg.java_path.trim();
        if configured.is_empty() {
            None
        } else {
            Some(PathBuf::from(configured))
        }
    }

    /// Graceful stop followed by force and a wait. A failed console write takes
    /// the force path immediately; a successful one gets `delete_grace` to save.
    fn stop_runtime_for_delete(&mut self, id: &str) -> Result<(), String> {
        let Some(live) = self.runtimes.get(id).map(Runtime::live_status) else {
            return Ok(());
        };
        if !live.is_active() {
            return Ok(());
        }
        let node = if self.server_is_remote(id) {
            self.node_for_server(id)?
        } else {
            self.sync_node_runtime(id);
            Arc::clone(&self.node)
        };
        let outcome = node.stop(id);
        if matches!(outcome, StopOutcome::Sent) {
            let deadline = Instant::now() + self.delete_grace;
            while self
                .runtimes
                .get(id)
                .is_some_and(|runtime| runtime.live_status().is_active())
                && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        if self
            .runtimes
            .get(id)
            .is_some_and(|runtime| runtime.live_status().is_active())
        {
            let _ = node.kill(id);
        }
        if self
            .runtimes
            .get(id)
            .is_some_and(|runtime| runtime.live_status().is_active())
        {
            return Err(
                "the server process could not be stopped; the server was not deleted".to_string(),
            );
        }
        Ok(())
    }

    fn cancel_and_wait_jobs_for(&mut self, id: &str, dir: &Path) {
        let mut workers = Vec::new();
        for job in &mut self.jobs {
            if !job_belongs_to(job, id, dir) {
                continue;
            }
            job.request_cancel();
            if let Some(worker) = job.worker.take() {
                workers.push(worker);
            }
        }
        // Join before touching the folder. Cancel-aware workers stop early;
        // backup/restore/migration workers finish their current atomic step so
        // no writer can recreate the folder after it is removed.
        for worker in workers {
            let _ = worker.join();
        }
        self.jobs.retain(|job| !job_belongs_to(job, id, dir));
    }

    fn forget_deleted_ui(&mut self, id: &str, cfg: &ServerConfig, dir: &Path) {
        self.runtimes.remove(id);
        self.server_ui.remove(id);
        self.pending_auto_start = self
            .pending_auto_start
            .take()
            .filter(|pending| pending != id);
        self.pending_java_start = self
            .pending_java_start
            .take()
            .filter(|pending| pending != id);
        if self.pending_java_start.is_none() {
            self.pending_java_start_ask_firewall = false;
        }
        if self.selected.as_deref() == Some(id) {
            self.selected = self.cfg.servers.first().map(|server| server.id.clone());
        }
        if self.show_remove.as_deref() == Some(id) {
            self.show_remove = None;
        }
        if self.migration_server.as_deref() == Some(id) {
            self.show_migration = false;
            self.migration_server = None;
        }
        if self.preset_server.as_deref() == Some(id) {
            self.show_presets = false;
            self.preset_server = None;
        }
        if self.multiworld_server.as_deref() == Some(id) {
            self.show_multiworld = false;
            self.multiworld_server = None;
        }
        if self
            .firewall_prompt
            .as_ref()
            .is_some_and(|prompt| prompt.server_id == id)
        {
            self.firewall_prompt = None;
        }
        if self.firewall_pending_start.as_deref() == Some(id) {
            self.firewall_pending_start = None;
            self.firewall_pending_java = None;
        }
        if self.eula_prompt.as_deref() == Some(id) {
            self.eula_prompt = None;
        }
        self.firewall_skipped
            .retain(|java| !cfg.java_path.trim().eq_ignore_ascii_case(java));
        if self
            .initial_retry
            .as_ref()
            .is_some_and(|form| same_folder(Path::new(&form.dir), dir))
        {
            self.initial_retry = None;
        }
    }

    pub fn set_schedules(&mut self, id: &str, schedules: ServerSchedules) {
        if !self.can_settings_server(id) {
            self.toast("Your role cannot change settings on this server.", true);
            return;
        }
        let before = self.cfg.schedules(id);
        if before == schedules {
            return;
        }
        let target = self
            .cfg
            .find(id)
            .map(|cfg| cfg.name.clone())
            .unwrap_or_else(|| id.to_string());
        self.cfg.schedules = self
            .node
            .replace_schedule(self.cfg.schedules.clone(), id, schedules);
        self.cfg.save();
        self.log_audit(
            audit::action::CONFIG_CHANGE,
            target,
            "Backups, restarts or scheduled commands changed",
        );
    }

    /// Enables or disables one installed content file under plugins/ or mods/.
    /// View-only access is refused before anything on disk changes.
    /// Deletes one installed content file after the UI confirmation.
    pub fn delete_content_file(
        &mut self,
        id: &str,
        destination: crate::files::InstallDestination,
        file: &crate::mods::InstalledFile,
    ) -> Result<(), String> {
        if !self.can_control_server(id) {
            return Err("You have view-only access to this server.".to_string());
        }
        let cfg = self
            .cfg
            .find(id)
            .cloned()
            .ok_or_else(|| "That server is no longer in the list.".to_string())?;
        if self.live_status_of(id).is_active() {
            return Err("Stop the server before changing content files.".to_string());
        }
        if self.job_in_flight(id) {
            return Err("Wait for the background job to finish before changing files.".to_string());
        }
        if self.server_is_remote(id) {
            if std::path::Path::new(&file.name).components().count() != 1 {
                return Err("That file name is not inside the plugin or mod folder.".to_string());
            }
            let node = self.node_for_server(id)?;
            let relative = std::path::Path::new(destination.folder()).join(&file.name);
            node.delete_file(&cfg.dir, &relative)?;
        } else {
            crate::mods::delete(&cfg.dir, destination, file)?;
        }
        let path = content_install::metadata_path(&crate::model::data_dir(), id);
        let mut records = content_install::load_records(&path);
        let kind = match destination {
            crate::files::InstallDestination::Mods => InstallContentKind::Mods,
            crate::files::InstallDestination::Plugins => InstallContentKind::Plugins,
        };
        let wanted = file.name.trim_end_matches(".disabled");
        records.retain(|record| {
            !(record.kind == kind
                && (record.file_name.eq_ignore_ascii_case(&file.name)
                    || record.file_name.eq_ignore_ascii_case(wanted)))
        });
        let _ = content_install::save_records(&path, &records);
        self.log_audit(
            audit::action::FILE_DELETE,
            &cfg.name,
            format!("Deleted {} ({})", file.display_name(), destination.folder()),
        );
        Ok(())
    }

    /// Renames one installed mod or plugin inside its own `mods/` or
    /// `plugins/` folder. A disabled file keeps its `.disabled` suffix and the
    /// saved install record follows the new base name. View-only access is
    /// refused before anything on disk changes.
    pub fn rename_content_file(
        &mut self,
        id: &str,
        destination: crate::files::InstallDestination,
        file: &crate::mods::InstalledFile,
        new_name: &str,
    ) -> Result<String, String> {
        if !self.can_control_server(id) {
            return Err("You have view-only access to this server.".to_string());
        }
        let cfg = self
            .cfg
            .find(id)
            .cloned()
            .ok_or_else(|| "That server is no longer in the list.".to_string())?;
        if self.live_status_of(id).is_active() {
            return Err("Stop the server before changing content files.".to_string());
        }
        if self.job_in_flight(id) {
            return Err("Wait for the background job to finish before changing files.".to_string());
        }
        let clean = new_name.trim();
        if clean.is_empty() {
            return Err("Enter a new name.".to_string());
        }
        if std::path::Path::new(clean).components().count() != 1
            || clean.contains('/')
            || clean.contains('\\')
        {
            return Err("Enter only a file name, without a folder.".to_string());
        }
        let lower = clean.to_ascii_lowercase();
        if lower.ends_with(".disabled") {
            return Err(
                "Enter the file name without .disabled. Crafthost keeps the disabled state."
                    .to_string(),
            );
        }
        if !lower.ends_with(".jar") {
            return Err("A mod or plugin file name must end with .jar.".to_string());
        }
        let target_name = if file.disabled {
            format!("{}{}", clean, crate::mods::DISABLED_SUFFIX)
        } else {
            clean.to_string()
        };
        if target_name == file.name {
            return Err("The name did not change.".to_string());
        }
        let relative = std::path::Path::new(destination.folder()).join(&file.name);
        if self.server_is_remote(id) {
            let node = self.node_for_server(id)?;
            node.rename_entry(&cfg.dir, &relative, &target_name)?;
        } else {
            crate::files::rename_entry(&cfg.dir, &relative, &target_name)?;
        }
        let path = content_install::metadata_path(&crate::model::data_dir(), id);
        let mut records = content_install::load_records(&path);
        let kind = match destination {
            crate::files::InstallDestination::Mods => InstallContentKind::Mods,
            crate::files::InstallDestination::Plugins => InstallContentKind::Plugins,
        };
        let mut changed = false;
        for record in &mut records {
            if record.kind == kind
                && (record.file_name.eq_ignore_ascii_case(&file.name)
                    || record.file_name.eq_ignore_ascii_case(&file.base_name))
            {
                record.file_name = clean.to_string();
                changed = true;
            }
        }
        if changed {
            let _ = content_install::save_records(&path, &records);
        }
        self.log_audit(
            audit::action::FILE_RENAME,
            &cfg.name,
            format!(
                "Renamed {} to {} ({})",
                file.name,
                target_name,
                destination.folder()
            ),
        );
        Ok(target_name)
    }

    pub fn set_content_enabled(
        &mut self,
        id: &str,
        destination: crate::files::InstallDestination,
        file: &crate::mods::InstalledFile,
        enabled: bool,
    ) -> Result<(), String> {
        if !self.can_control_server(id) {
            return Err("You have view-only access to this server.".to_string());
        }
        let cfg = self
            .cfg
            .find(id)
            .cloned()
            .ok_or_else(|| "That server is no longer in the list.".to_string())?;
        if self.live_status_of(id).is_active() {
            return Err("Stop the server before changing content files.".to_string());
        }
        if self.job_in_flight(id) {
            return Err("Wait for the background job to finish before changing files.".to_string());
        }
        if self.server_is_remote(id) {
            let target_name = if enabled {
                file.base_name.clone()
            } else {
                format!("{}{}", file.base_name, crate::mods::DISABLED_SUFFIX)
            };
            if std::path::Path::new(&file.name).components().count() != 1
                || std::path::Path::new(&target_name).components().count() != 1
            {
                return Err("That file name is not inside the plugin or mod folder.".to_string());
            }
            let node = self.node_for_server(id)?;
            let relative = std::path::Path::new(destination.folder()).join(&file.name);
            node.rename_entry(&cfg.dir, &relative, &target_name)?;
        } else {
            crate::mods::set_enabled(&cfg.dir, destination, file, enabled)?;
        }
        self.log_audit(
            audit::action::FILE_EDIT,
            &cfg.name,
            format!(
                "{} {} ({})",
                if enabled { "Enabled" } else { "Disabled" },
                file.display_name(),
                destination.folder()
            ),
        );
        Ok(())
    }

    /// Starts a world backup. Manual requests report refusals. The automatic
    /// path returns the skip reason so the schedule owner can persist it; it
    /// still waits for the next interval before trying again.
    fn start_backup(
        &mut self,
        id: &str,
        automatic: bool,
        keep: u32,
        keep_days: u32,
    ) -> Result<(), String> {
        if self.server_is_remote(id) && !self.can_control_server(id) {
            return Err("You have view-only access to this server.".to_string());
        }
        if self.restore_in_flight(id) {
            let reason = "a restore is using this server".to_string();
            crate::applog::info(&format!("Backup refused for {id}: {reason}"));
            if !automatic {
                self.toast(
                    "A restore is running for this server. Wait for it to finish.",
                    true,
                );
            }
            return Err(reason);
        }
        if self.job_in_flight(id) {
            let reason = "another background job is using this server".to_string();
            crate::applog::info(&format!("Backup refused for {id}: {reason}"));
            if !automatic {
                self.toast(
                    "Wait for the running background job to finish before creating a backup.",
                    true,
                );
            }
            return Err(reason);
        }
        let Some(cfg) = self.cfg.find(id).cloned() else {
            crate::applog::info(&format!("Backup refused: server {id} is not configured"));
            return Err("the server configuration is missing".to_string());
        };
        if let Some(reason) = self.server_offline_reason(id) {
            if !automatic {
                self.toast(reason.clone(), true);
            }
            return Err(reason);
        }
        // Starting and Stopping both write the world. Neither is a safe moment
        // for a copy, and the server is not ready for a save-off pause either.
        let live = self.live_status_of(id);
        if matches!(live, Status::Starting | Status::Stopping) {
            let reason = "the server is starting or stopping".to_string();
            crate::applog::info(&format!("Backup refused for {}: {reason}", cfg.name));
            if !automatic {
                self.toast(
                    "Wait until the server is online or offline before creating a backup.",
                    true,
                );
            }
            return Err(reason);
        }
        // Back up the world that is on disk, not an unsaved properties edit.
        let level = self
            .read_server_properties(id, &cfg)
            .map(|props| props.level_name())
            .unwrap_or_else(|_| "world".to_string());
        let dir = cfg.dir.clone();
        let node = match self.node_for_server(id) {
            Ok(node) => node,
            Err(error) => {
                if !automatic {
                    self.toast(error.clone(), true);
                }
                return Err(error);
            }
        };
        // A running server is paused through its normal save path: stop
        // autosaving, flush the world, copy, then turn saving back on. The
        // archive therefore never reads a region file while it is written.
        let mut resume_saves = false;
        if live == Status::Running {
            let runtime_id = self.runtime_id_for_live_server(id);
            if self.server_is_remote(id) || self.runtimes.contains_key(&runtime_id) {
                if !self.server_is_remote(id) {
                    self.sync_node_runtime(&runtime_id);
                }
                let send_id = if self.server_is_remote(id) {
                    id
                } else {
                    runtime_id.as_str()
                };
                if node.send(send_id, "save-off") {
                    if node.send(send_id, "save-all flush") {
                        resume_saves = true;
                        if let Some(state) = self.server_ui.get_mut(id) {
                            state.saves_paused = Some(Instant::now());
                        }
                        crate::applog::info(&format!(
                            "Backup: paused world saving for {} so the archive is consistent",
                            cfg.name
                        ));
                    } else {
                        let _ = node.send(send_id, "save-on");
                    }
                }
            }
        }
        let context = ArchiveContext {
            server_id: id.to_string(),
            server_name: cfg.name.clone(),
            minecraft_version: cfg.version.clone(),
            loader: cfg.software.clone(),
        };
        let label = if automatic {
            format!("Automatic backup of {}", cfg.name)
        } else {
            format!("Backing up {}", cfg.name)
        };
        let outcome = Arc::new(Mutex::new(None));
        let kind = JobKind::Backup {
            server_id: id.to_string(),
            automatic,
            resume_saves,
            outcome: outcome.clone(),
        };
        self.spawn_job(
            label,
            Some(id.to_string()),
            Some(dir.clone()),
            kind,
            Box::new(move |progress| {
                if resume_saves {
                    progress(0.08, "Waiting for the server to finish saving");
                    // The flush runs on the server thread. A short pause keeps
                    // the copy off a region file that is still being written.
                    std::thread::sleep(Duration::from_secs(3));
                }
                progress(0.2, "Compressing world files");
                let reason = if automatic {
                    Reason::Scheduled
                } else {
                    Reason::Manual
                };
                let created = node.create_backup(BackupCreateRequest {
                    server_dir: dir.clone(),
                    context,
                    level,
                    world_only: true,
                    reason,
                })?;
                let result = if automatic {
                    node.prune_backups(BackupPruneRequest {
                        server_dir: dir,
                        retention: Retention {
                            keep: keep.max(1),
                            days: keep_days,
                        },
                        now: schedule::unix_now(),
                    })
                    .unwrap_or_default()
                } else {
                    BackupRunOutcome::default()
                };
                let file_name = created
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default();
                let detail = if let Some(error) = &result.cleanup_error {
                    format!("Backup saved as {file_name}; cleanup failed: {error}")
                } else if automatic && result.removed > 0 {
                    format!(
                        "Automatic backup saved as {file_name}; removed {} old backup{}",
                        result.removed,
                        if result.removed == 1 { "" } else { "s" }
                    )
                } else if automatic {
                    format!("Automatic backup saved as {file_name}")
                } else {
                    format!("Backup saved as {file_name}")
                };
                if let Ok(mut slot) = outcome.lock() {
                    *slot = Some(result);
                }
                progress(1.0, &detail);
                Ok(())
            }),
        );
        let target = self
            .cfg
            .find(id)
            .map(|server| server.name.clone())
            .unwrap_or_else(|| id.to_string());
        if automatic {
            self.log_audit_as(
                "Scheduler",
                "system",
                audit::action::BACKUP_CREATE,
                target,
                "Automatic backup started",
            );
        } else {
            self.log_audit(
                audit::action::BACKUP_CREATE,
                target,
                "Manual backup started",
            );
        }
        Ok(())
    }

    /// The schedule owner advances timers and persists its map. The app only
    /// supplies observed status and executes the returned actions. Public so a
    /// headless test can drive one real action tick without a rendered frame.
    pub fn tick_schedules(&mut self) {
        let statuses: Vec<(String, bool)> = self
            .cfg
            .servers
            .iter()
            // A duplicate config can point at a folder whose JVM runs under
            // another config id. Timers follow the folder's running snapshot.
            .map(|cfg| {
                (
                    cfg.id.clone(),
                    self.schedule_status_of(&cfg.id) == Status::Running,
                )
            })
            .collect();
        let (schedules, actions) =
            self.node
                .advance_schedules(self.cfg.schedules.clone(), self.schedule_now, &statuses);
        if schedules != self.cfg.schedules {
            self.cfg.schedules = schedules;
            self.cfg.save();
        }
        for action in actions {
            match action {
                schedule::ScheduleAction::Backup {
                    server_id,
                    keep,
                    keep_days,
                } => {
                    if let Err(reason) = self.start_backup(&server_id, true, keep, keep_days) {
                        self.record_backup_schedule(
                            &server_id,
                            schedule::RunOutcome::Aborted,
                            format!("Automatic backup skipped: {reason}"),
                        );
                    }
                }
                schedule::ScheduleAction::Say { server_id, command } => {
                    self.send_command_as_system(&server_id, &command);
                }
                schedule::ScheduleAction::Restart { server_id } => {
                    let result = self.restart_server_checked(&server_id, true);
                    // Record only what the action actually reached. The stop
                    // path returns Completed after the console accepted it;
                    // a later JVM relaunch is still unobservable.
                    self.record_restart_schedule(&server_id, result);
                }
                schedule::ScheduleAction::Command {
                    server_id,
                    task_id,
                    command,
                } => {
                    // Use the runtime that owns this folder: a duplicate config
                    // can be selected while another entry runs the JVM. A
                    // remote server sends the command through its node client.
                    let sent = self.send_command_as_system(&server_id, &command);
                    let (outcome, detail) = if sent {
                        (
                            schedule::RunOutcome::Success,
                            format!("Command sent: {command}"),
                        )
                    } else {
                        (
                            schedule::RunOutcome::Failed,
                            format!(
                                "Not sent: {command} (the server did not accept console input)"
                            ),
                        )
                    };
                    self.record_command_schedule(&server_id, task_id, outcome, detail);
                }
                schedule::ScheduleAction::Task {
                    server_id,
                    task_id,
                    kind,
                    command,
                    keep,
                    keep_days,
                } => {
                    self.perform_task(&server_id, task_id, kind, &command, keep, keep_days, false);
                }
            }
        }
    }

    /// Runs one task action from the scheduler or from Run now. Command and
    /// restart outcomes are recorded immediately; a backup records its result
    /// when the background job finishes.
    #[allow(clippy::too_many_arguments)]
    fn perform_task(
        &mut self,
        id: &str,
        task_id: u64,
        kind: schedule::TaskKind,
        command: &str,
        keep: u32,
        keep_days: u32,
        manual: bool,
    ) {
        match kind {
            schedule::TaskKind::Command => {
                let sent = self.send_command_as_system(id, command);
                let (outcome, detail) = if sent {
                    (
                        schedule::RunOutcome::Success,
                        format!("Command sent: {command}"),
                    )
                } else {
                    (
                        schedule::RunOutcome::Failed,
                        format!("Not sent: {command} (the server did not accept console input)"),
                    )
                };
                self.record_task_run(id, task_id, outcome, detail, manual);
            }
            schedule::TaskKind::Restart => {
                let result = if manual {
                    self.restart_server_checked(id, false)
                } else {
                    self.restart_server_checked(id, true)
                };
                let (outcome, detail) = match result {
                    schedule::RestartResult::Completed => (
                        schedule::RunOutcome::Success,
                        "Restart requested; relaunch not observed".to_string(),
                    ),
                    schedule::RestartResult::AbortedNotRunning => (
                        schedule::RunOutcome::Aborted,
                        "Restart aborted: server was not Running".to_string(),
                    ),
                    schedule::RestartResult::Failed(reason) => {
                        (schedule::RunOutcome::Failed, reason)
                    }
                };
                self.record_task_run(id, task_id, outcome, detail, manual);
            }
            schedule::TaskKind::Backup => match self.start_backup(id, true, keep, keep_days) {
                Ok(()) => {
                    self.pending_task_backups
                        .entry(id.to_string())
                        .or_default()
                        .push((task_id, manual));
                }
                Err(reason) => {
                    self.record_task_run(
                        id,
                        task_id,
                        schedule::RunOutcome::Aborted,
                        format!("Backup skipped: {reason}"),
                        manual,
                    );
                }
            },
        }
    }

    /// Runs one task once by hand from the desktop Tasks tab. The UI asks for
    /// confirmation before calling this.
    pub fn run_task_now(&mut self, id: &str, task_id: u64) -> Result<String, String> {
        if !self.can_control_server(id) {
            return Err("You have view-only access to this server.".to_string());
        }
        if let Some(reason) = self.server_offline_reason(id) {
            return Err(reason);
        }
        let Some(task) = self
            .cfg
            .schedules(id)
            .tasks
            .into_iter()
            .find(|task| task.id == task_id)
        else {
            return Err("That task no longer exists.".to_string());
        };
        let running = self.schedule_status_of(id) == Status::Running;
        if task.kind != schedule::TaskKind::Backup && !running {
            return Err("Start the server before running this task.".to_string());
        }
        if task.kind == schedule::TaskKind::Command && task.command.trim().is_empty() {
            return Err("Enter a command for this task first.".to_string());
        }
        let keep = self.cfg.schedules(id).backup.retention.max(1);
        let keep_days = self.cfg.schedules(id).backup.retention_days;
        let message = match task.kind {
            schedule::TaskKind::Command => format!("Command sent: {}", task.command.trim()),
            schedule::TaskKind::Restart => "Restart requested".to_string(),
            schedule::TaskKind::Backup => {
                "Backup started; the result appears in the run list.".to_string()
            }
        };
        self.perform_task(
            id,
            task_id,
            task.kind,
            task.command.trim(),
            keep,
            keep_days,
            true,
        );
        Ok(message)
    }

    fn record_task_run(
        &mut self,
        id: &str,
        task_id: u64,
        outcome: schedule::RunOutcome,
        detail: String,
        manual: bool,
    ) {
        let label = self
            .cfg
            .schedules(id)
            .tasks
            .iter()
            .find(|task| task.id == task_id)
            .map(|task| schedule::task_label(task.kind, &task.command))
            .unwrap_or_else(|| "Task".to_string());
        self.cfg.schedules.record_task(
            id,
            task_id,
            self.schedule_now,
            outcome,
            detail.clone(),
            manual,
        );
        self.cfg.save();
        let target = self
            .cfg
            .find(id)
            .map(|server| server.name.clone())
            .unwrap_or_else(|| id.to_string());
        if matches!(
            outcome,
            schedule::RunOutcome::Failed | schedule::RunOutcome::Warning
        ) {
            let title = if outcome == schedule::RunOutcome::Failed {
                format!("Task failed: {target}")
            } else {
                format!("Task finished with warnings: {target}")
            };
            let key = format!("task-{id}-{task_id}-{}", self.schedule_now / 60);
            crate::notify::push_config(
                &mut self.cfg,
                self.schedule_now,
                crate::notify::NotificationKind::Task,
                id,
                &target,
                &title,
                &format!("{label}: {}", outcome.label()),
                &key,
            );
        }
        let detail = format!(
            "{label}{}: {} - {detail}",
            if manual { " (manual)" } else { "" },
            outcome.label()
        );
        if manual {
            self.log_audit(audit::action::TASK_RUN, target, detail);
        } else {
            self.log_audit_as(
                "Scheduler",
                "system",
                audit::action::TASK_RUN,
                target,
                detail,
            );
        }
    }

    fn record_backup_schedule(&mut self, id: &str, outcome: schedule::RunOutcome, detail: String) {
        self.cfg.schedules = self.node.record_backup_schedule(
            self.cfg.schedules.clone(),
            id,
            self.schedule_now,
            outcome,
            detail,
        );
        self.cfg.save();
    }

    fn record_restart_schedule(&mut self, id: &str, result: schedule::RestartResult) {
        self.cfg.schedules = self.node.record_restart_schedule(
            self.cfg.schedules.clone(),
            id,
            self.schedule_now,
            result,
        );
        self.cfg.save();
    }

    fn record_command_schedule(
        &mut self,
        id: &str,
        task_id: u64,
        outcome: schedule::RunOutcome,
        detail: String,
    ) {
        self.cfg.schedules = self.node.record_command_schedule(
            self.cfg.schedules.clone(),
            id,
            task_id,
            self.schedule_now,
            outcome,
            detail,
        );
        self.cfg.save();
    }

    fn record_backup_outcome(&mut self, id: &str, outcome: &BackupRunOutcome) {
        if let Some(error) = &outcome.cleanup_error {
            self.record_backup_schedule(
                id,
                schedule::RunOutcome::Warning,
                format!("Automatic backup saved; cleanup failed: {error}"),
            );
        } else {
            self.record_backup_schedule(
                id,
                schedule::RunOutcome::Success,
                "Automatic backup saved".to_string(),
            );
        }
    }

    fn record_backup_failure(&mut self, id: &str, detail: &str) {
        self.record_backup_schedule(id, schedule::RunOutcome::Failed, detail.to_string());
    }

    /// A plugin download must finish before the server starts, otherwise the
    /// queued `/mv` commands would be sent to a server that never loaded it.
    pub fn multiworld_in_flight(&self, id: &str) -> bool {
        let Some(dir) = self.dir_key(id) else {
            return false;
        };
        self.jobs.iter().any(|job| {
            !job.finished
                && matches!(&job.kind, JobKind::Multiworld { .. })
                && job_in_dir(job, &dir)
        })
    }

    /// A migration replaces the server jar, so Start must wait for it.
    pub fn migration_in_flight(&self, id: &str) -> bool {
        let Some(dir) = self.dir_key(id) else {
            return false;
        };
        self.jobs.iter().any(|job| {
            !job.finished && matches!(&job.kind, JobKind::Migration { .. }) && job_in_dir(job, &dir)
        })
    }

    /// A plugin/mod install writes into plugins/ or mods/. Starting the server
    /// while it is still copying would load a half-populated plugin folder, so
    /// Start waits for this job just like it waits for a restore or migration.
    pub fn install_in_flight(&self, id: &str) -> bool {
        let Some(dir) = self.dir_key(id) else {
            return false;
        };
        self.jobs.iter().any(|job| {
            !job.finished
                && matches!(
                    &job.kind,
                    JobKind::InstallFile { .. }
                        | JobKind::CatalogInstall { .. }
                        | JobKind::ContentInstall { .. }
                )
                && job_in_dir(job, &dir)
        })
    }

    pub fn open_migration(&mut self, id: &str) {
        if !self.can_settings_server(id) {
            self.toast("Your role cannot change settings on this server.", true);
            return;
        }
        let Some(cfg) = self.cfg.find(id).cloned() else {
            return;
        };
        self.ensure_versions();
        self.show_migration = true;
        self.migration_server = Some(id.to_string());
        self.migration.software = Software::from_label(&cfg.software);
        self.migration.acknowledge_loader = false;
        self.migration.acknowledge_downgrade = false;
        self.migration.assets = Some(migration::inspect(&cfg.dir));
        self.migration.versions.clear();
        self.migration.versions_error = None;
        self.migration_versions_key = None;
        self.migration_versions_request = None;
        if self.migration.target_version.is_empty()
            || !self
                .releases
                .iter()
                .any(|release| release == &self.migration.target_version)
        {
            self.migration.target_version = self
                .releases
                .iter()
                .find(|release| **release != cfg.version)
                .cloned()
                .or_else(|| self.releases.first().cloned())
                .unwrap_or_default();
        }
    }

    pub fn open_presets(&mut self, id: &str) {
        if !self.can_settings_server(id) {
            self.toast("Your role cannot change settings on this server.", true);
            return;
        }
        if self.cfg.find(id).is_none() {
            return;
        }
        self.preset_server = Some(id.to_string());
        self.show_presets = true;
    }

    pub fn open_multiworld(&mut self, id: &str) {
        if !self.can_settings_server(id) {
            self.toast("Your role cannot change settings on this server.", true);
            return;
        }
        self.show_multiworld = true;
        if self.multiworld_server.as_deref() != Some(id) {
            self.multiworld_server = Some(id.to_string());
            self.multiworld.name.clear();
            self.multiworld.environment = WorldEnvironment::Normal;
            self.multiworld.worlds = ["pvp", "creative"]
                .into_iter()
                .filter_map(|name| WorldSpec::new(name, WorldEnvironment::Normal))
                .collect();
        }
    }

    /// Opens one server's view from the server list or the sidebar.
    pub fn open_server(&mut self, id: &str) {
        if !self.can_view_server(id) {
            self.toast("You do not have access to that server.", true);
            return;
        }
        if self.selected.as_deref() != Some(id) {
            // A draft typed for one server must never be sent to another.
            self.console_input.clear();
        }
        self.selected = Some(id.to_string());
        self.show_server_list = false;
        self.tab = Tab::Console;
        if !self.server_ui.contains_key(id) {
            self.load_server(id);
        }
    }

    /// Leaving the Test join tab is the tab equivalent of closing the old join
    /// window: a pending download is cancelled, but a client already running is
    /// left alone.
    fn leave_join_tab(&mut self) {
        self.join.open = false;
        self.join.pending = false;
        self.cancel_join_provision();
    }

    /// Starts a background refresh of the installed clients. The cached list
    /// stays visible while the registry and folders are scanned.
    pub fn start_installed_scan(&mut self) {
        if !self.installed_scan_enabled || self.join.installed_scan.running() {
            return;
        }
        self.join
            .installed_scan
            .spawn(|| Ok(installed::scan_system()));
        self.ctx.request_repaint();
    }

    pub fn installed_client_enabled(&self, key: &str) -> bool {
        !self
            .cfg
            .join_disabled_clients
            .iter()
            .any(|disabled| disabled == key)
    }

    /// Takes the background scan result, keeps the selection when that client
    /// is still installed, and persists the list so the next start is instant.
    fn poll_installed_clients(&mut self) {
        let Some(result) = self.join.installed_scan.take() else {
            return;
        };
        match result {
            Ok(clients) => {
                installed::save_cache(&clients);
                let previous = self.join.selected_installed.clone();
                self.join.installed = clients;
                self.join.installed_error = None;
                let keep = previous.as_deref().is_some_and(|key| {
                    self.join.installed.iter().any(|client| client.key() == key)
                });
                if !keep {
                    self.join.selected_installed = self
                        .join
                        .installed
                        .iter()
                        .find(|client| self.installed_client_enabled(client.key()))
                        .or_else(|| self.join.installed.first())
                        .map(|client| client.key().to_string());
                }
                if self.join.installed.is_empty() && self.join.source == JoinSource::Installed {
                    self.join.source = JoinSource::Crafthost;
                    self.join.source_auto = true;
                }
                // An online-mode server needs a signed-in client. When the scan
                // finds one after the tab opened, use it without making the
                // owner change any setting.
                if self.join.open
                    && self.join.source_auto
                    && self.join.source == JoinSource::Crafthost
                {
                    if let Some(cfg) = self
                        .join
                        .server
                        .as_deref()
                        .and_then(|id| self.cfg.find(id))
                        .cloned()
                    {
                        if self.join_requires_account(&cfg) {
                            if let Some(client) = self
                                .join
                                .installed
                                .iter()
                                .find(|client| self.installed_client_enabled(client.key()))
                            {
                                self.join.selected_installed = Some(client.key().to_string());
                                self.join.source = JoinSource::Installed;
                            }
                        }
                    }
                }
                self.ctx.request_repaint();
            }
            Err(error) => {
                // Keep the cached list. A failed refresh must not remove a
                // client that is still installed.
                self.join.installed_error = Some(error);
            }
        }
    }

    /// Turns one detected client off or on in Test join. Like every other
    /// launcher setting this is saved at once, not with a separate Apply.
    pub fn set_installed_client_enabled(&mut self, key: &str, enabled: bool) {
        let key = key.to_string();
        let before = self.cfg.join_disabled_clients.len();
        if enabled {
            self.cfg
                .join_disabled_clients
                .retain(|disabled| disabled != &key);
        } else if !self.cfg.join_disabled_clients.contains(&key) {
            self.cfg.join_disabled_clients.push(key.clone());
        }
        if before != self.cfg.join_disabled_clients.len() {
            self.cfg.save();
        }
        if !enabled
            && self.join.source == JoinSource::Installed
            && self.join.selected_installed.as_deref() == Some(key.as_str())
        {
            self.join.source = JoinSource::Crafthost;
            self.join.error = None;
        }
    }

    /// Opens the Test join tab and detects Prism/MultiMC afresh, so installing
    /// a launcher while Crafthost is open does not require a restart. A switch
    /// to another server clears the previous launch, but reopening the same tab
    /// keeps its test client and download progress.
    pub fn open_join(&mut self, id: &str) {
        if !self.can_control_server(id) {
            self.toast("You have view-only access to this server.", true);
            return;
        }
        let Some(cfg) = self.cfg.find(id).cloned() else {
            return;
        };
        self.start_installed_scan();
        // The tab belongs to the selected server, so opening it for another
        // server also switches the view instead of fighting the tab next frame.
        self.selected = Some(id.to_string());
        self.show_server_list = false;
        self.tab = Tab::Join;
        let detection = join::detect();
        if self.join.server.as_deref() != Some(id) {
            self.stop_test_client();
            // The worker may still be downloading for the old dialog. Cancel it
            // before dropping the only receiver that could observe it.
            self.join.job.request_cancel();
            self.join.job = ProvisionJob::default();
            self.join.launched = None;
            self.join.error = None;
            self.join.version.clear();
            self.join.versions.clear();
            self.join.selected_installed = None;
            let online_mode = self.join_requires_account(&cfg);
            let installed_key = self
                .join
                .installed
                .iter()
                .find(|client| self.installed_client_enabled(client.key()))
                .map(|client| client.key().to_string());
            if !self.cfg.join_client_path.trim().is_empty() {
                self.join.source = JoinSource::Custom;
                self.join.source_auto = false;
            } else if online_mode && installed_key.is_some() {
                // Most Minecraft servers require a real account. Use a detected
                // installed client that already holds the account and its own
                // Minecraft version, so no setting has to be changed first.
                self.join.selected_installed = installed_key;
                self.join.source = JoinSource::Installed;
                self.join.source_auto = true;
            } else {
                self.join.source = JoinSource::Crafthost;
                self.join.source_auto = true;
            }
        }
        // Prefer the launcher last used for this server, but never let an empty
        // Prism install hide a working MultiMC install.
        let selected_client =
            join::preferred_client(&detection.clients, &cfg.join_launcher, &cfg.join_instance)
                .unwrap_or(0);
        let selected_instance = detection
            .clients
            .get(selected_client)
            .and_then(|client| {
                join::choose_instance(&client.instances, &cfg.join_instance, &cfg.version)
            })
            .unwrap_or_default();
        if self.join.source == JoinSource::Custom && self.cfg.join_client_path.trim().is_empty() {
            self.join.source = JoinSource::Crafthost;
        }
        if self.join.source == JoinSource::Launcher && detection.clients.is_empty() {
            self.join.source = JoinSource::Crafthost;
        }
        self.join.open = true;
        self.join.server = Some(id.to_string());
        self.join.detection = detection;
        self.join.selected_client = selected_client;
        self.join.selected_instance = selected_instance;
        self.join.pinned_version = cfg.version.clone();
        if self.join.version.trim().is_empty() {
            self.join.version = cfg.version.clone();
        }
        self.tab = Tab::Join;
        self.ctx.request_repaint();
    }

    /// Loads the versions Test join can provision for `flavor`, using the same
    /// catalogs as the create flow. Cached per flavor, so reopening the dialog
    /// or switching back to a server does not refetch.
    pub fn ensure_join_versions(&mut self, flavor: ServerFlavor) {
        if flavor.is_proxy() {
            self.join.versions.clear();
            return;
        }
        if let Some(cached) = self.join_versions_cache.get(&flavor) {
            self.join_versions_key = Some(flavor);
            let mut versions = cached.clone();
            self.merge_pinned_version(&mut versions);
            self.join.versions = versions;
            self.join_versions_error = None;
            self.choose_join_version();
            return;
        }
        if self.join_versions_key == Some(flavor)
            && (self.join_versions.running() || self.join_versions_error.is_some())
        {
            return;
        }
        if self.join_versions.running() {
            self.ctx.request_repaint();
            return;
        }
        self.join_versions_key = Some(flavor);
        self.join_versions_request = Some(flavor);
        self.join_versions_error = None;
        self.join.versions.clear();
        let sources = self.software_sources.clone();
        let loader_sources = self.loader_sources.clone();
        self.join_versions.spawn(move || {
            let versions = if flavor.needs_loader() {
                loader::supported_games(flavor, &loader_sources)
                    .map_err(|error| format!("{error:#}"))?
            } else if flavor.needs_source_catalog() {
                software::supported_versions(flavor, &sources)
                    .map_err(|error| format!("{error:#}"))?
                    .stable
            } else {
                minecraft::fetch_versions()
                    .map_err(|error| format!("{error:#}"))?
                    .into_iter()
                    .filter(|entry| entry.kind == "release")
                    .map(|entry| entry.id)
                    .collect()
            };
            if versions.is_empty() {
                return Err(format!(
                    "{} publishes no Minecraft versions right now.",
                    flavor.label()
                ));
            }
            Ok(versions)
        });
        self.ctx.request_repaint();
    }

    pub fn retry_join_versions(&mut self) {
        self.join_versions_error = None;
        if let Some(flavor) = self.join_versions_key {
            self.join_versions_request = None;
            self.ensure_join_versions(flavor);
        }
    }

    /// `versions` for a flavor can arrive after the dialog was reopened. The
    /// configured server version wins when it is offered; otherwise the newest
    /// catalog entry is the default.
    /// Keeps the server's own version selectable even when the catalog only
    /// lists stable releases (a snapshot or experimental Paper build).
    fn merge_pinned_version(&self, versions: &mut Vec<String>) {
        let pinned = self.join.pinned_version.trim();
        if !pinned.is_empty() && !versions.iter().any(|version| version == pinned) {
            versions.insert(0, pinned.to_string());
        }
    }

    fn choose_join_version(&mut self) {
        if self.join.versions.is_empty() {
            return;
        }
        if self
            .join
            .versions
            .iter()
            .any(|version| version == &self.join.version)
        {
            return;
        }
        let configured = self
            .join
            .server
            .as_ref()
            .and_then(|id| self.cfg.find(id))
            .map(|cfg| cfg.version.clone())
            .unwrap_or_default();
        self.join.version = if self.join.versions.contains(&configured) {
            configured
        } else {
            self.join.versions[0].clone()
        };
    }

    pub fn poll_join_versions(&mut self) {
        let Some(result) = self.join_versions.take() else {
            return;
        };
        let Some(flavor) = self.join_versions_request.take() else {
            return;
        };
        if self.join_versions_key != Some(flavor) {
            return;
        }
        match result {
            Ok(versions) => {
                self.join_versions_cache.insert(flavor, versions.clone());
                let mut versions = versions;
                self.merge_pinned_version(&mut versions);
                self.join.versions = versions;
                self.join_versions_error = None;
                self.choose_join_version();
            }
            Err(error) => self.join_versions_error = Some(error),
        }
    }

    /// The server version is what a client must match; `online-mode` decides
    /// whether an offline test can possibly be accepted.
    pub fn join_requires_account(&self, cfg: &ServerConfig) -> bool {
        Properties::load(&cfg.dir).get_bool("online-mode", true)
    }

    pub fn refresh_join(&mut self) {
        let Some(id) = self.join.server.clone() else {
            return;
        };
        let pending = self.join.pending;
        let pending_since = self.join.pending_since;
        let pending_until = self.join.pending_until;
        let error = self.join.error.clone();
        let selected_kind = self
            .join
            .detection
            .clients
            .get(self.join.selected_client)
            .map(|client| client.kind.key().to_string());
        let selected_instance = self.join.selected_instance.clone();
        self.open_join(&id);
        // Refreshing discovery must not cancel the intent to launch once the
        // server becomes ready.
        if pending {
            self.join.pending = true;
            self.join.pending_since = pending_since;
            self.join.pending_until = pending_until;
            self.join.error = error;
        }
        if let Some(kind) = selected_kind {
            if let Some(index) = self
                .join
                .detection
                .clients
                .iter()
                .position(|client| client.kind.key() == kind)
            {
                self.join.selected_client = index;
                let has_instance = self.join.detection.clients[index]
                    .instances
                    .iter()
                    .any(|instance| instance.id == selected_instance);
                if has_instance {
                    self.join.selected_instance = selected_instance;
                }
            }
        }
    }

    /// The address the client on this computer should use. While a server is
    /// running, the port it was launched with wins over an unsaved properties
    /// draft, exactly like the header.
    pub fn join_address(&self, id: &str) -> Option<String> {
        let cfg = self.cfg.find(id)?;
        let status = self.status_of(id);
        let port = if status.is_active() {
            self.server_ui
                .get(id)
                .and_then(|ui| ui.started_port)
                .unwrap_or_else(|| self.server_ui.get(id).map(|ui| ui.port).unwrap_or(25565))
        } else {
            self.server_ui.get(id).map(|ui| ui.port).unwrap_or(25565)
        };
        let bound = Properties::load(&cfg.dir).get_or("server-ip", "");
        let host = match bound.trim() {
            "" | "0.0.0.0" | "::" => "127.0.0.1",
            host => host,
        };
        join::address_for(host, port)
    }

    /// Pings the Minecraft status endpoint without opening a client or writing
    /// launcher preferences.
    pub fn check_join_status(&mut self, id: &str) {
        if !self.can_control_server(id) {
            self.toast("You have view-only access to this server.", true);
            return;
        }
        let can_succeed = matches!(self.status_of(id), Status::Starting | Status::Running);
        let Some(address) = self.join_address(id) else {
            self.join.check.sync(Some(id), None, can_succeed);
            self.join.check.fail(
                id,
                StatusError::connection("This server has no usable port."),
            );
            self.ctx.request_repaint();
            return;
        };
        self.join.check.sync(Some(id), Some(&address), can_succeed);
        self.join.check.start(id, &address);
        self.ctx.request_repaint();
    }

    /// Keeps the one status-check owner aligned with the current dialog,
    /// address and server state. This is where stale results are invalidated.
    fn sync_join_check(&mut self) {
        if !self.join.open {
            self.join.check.cancel();
            return;
        }
        let Some(id) = self.join.server.clone() else {
            self.join.check.cancel();
            return;
        };
        let address = self.join_address(&id);
        let can_succeed = matches!(self.status_of(&id), Status::Starting | Status::Running);
        self.join
            .check
            .sync(Some(&id), address.as_deref(), can_succeed);
    }

    /// Starts the client chosen in the dialog. Returns whether the dialog can
    /// close: Crafthost's own client stays open so the owner can read what was
    /// actually tested and stop the process.
    pub(crate) fn launch_join(&mut self, id: &str) -> bool {
        if !self.can_control_server(id) {
            self.toast("You have view-only access to this server.", true);
            return false;
        }
        if self.join.client.is_some() {
            self.join.error = Some(
                "A test client is already running. Stop it before starting another one."
                    .to_string(),
            );
            return false;
        }
        // The other sources have no child handle, so a discovered launcher is
        // the only way to see a client that is already open. Refuse them too:
        // Start must never put two Minecraft clients on this computer.
        if self.join.source != JoinSource::Installed {
            if let Some(running) = self
                .join
                .installed
                .iter()
                .find(|client| installed::is_running(client))
            {
                self.join.error = Some(format!(
                    "{} is already running. Close it before starting another client.",
                    running.name
                ));
                return false;
            }
        }
        let address = self.join_address(id);
        match self.join.source {
            JoinSource::Installed => {
                self.launch_installed_client(id);
                false
            }
            JoinSource::Launcher => {
                let Some(address) = address else {
                    self.join.error = Some("This server has no usable port.".to_string());
                    return false;
                };
                self.launch_via_launcher(id, &address)
            }
            JoinSource::Custom => {
                self.launch_custom_client(id);
                false
            }
            JoinSource::Crafthost => {
                self.start_or_launch_provisioned(id);
                false
            }
        }
    }

    /// Opens or starts the selected discovered client. A client that does not
    /// document a server flag is opened only; the address is copied so the
    /// owner can paste it without guessing that an ignored argument worked.
    fn launch_installed_client(&mut self, id: &str) {
        let Some(address) = self.join_address(id) else {
            self.join.error = Some("This server has no usable port.".to_string());
            return;
        };
        let Some(client) = self
            .join
            .installed
            .iter()
            .find(|client| Some(client.key()) == self.join.selected_installed.as_deref())
            .cloned()
        else {
            self.join.error = Some(
                "Choose an installed client, or refresh the list if it was uninstalled."
                    .to_string(),
            );
            return;
        };
        if !self.installed_client_enabled(client.key()) {
            self.join.error = Some(format!(
                "{} is switched off. Switch it on in the client list first.",
                client.name
            ));
            return;
        }
        let running: Vec<installed::InstalledClient> = self
            .join
            .installed
            .iter()
            .filter(|candidate| installed::is_running(candidate))
            .cloned()
            .collect();
        if let Err(error) = installed::ensure_can_start(&client, &running) {
            self.join.error = Some(error.clone());
            self.toast(error, true);
            return;
        }
        if let Some((key, at)) = &self.join.installed_launch {
            if key == client.key() && self.now - at < 30.0 {
                self.join.error = Some(format!(
                    "{} was just started. Give it time to open before starting it again.",
                    client.name
                ));
                return;
            }
        }
        match client.launch_target(&address) {
            installed::LaunchTarget::Link { url, label } => match join::open_url(&url) {
                Ok(()) => {
                    self.join.pending = false;
                    self.join.error = None;
                    self.join.installed_launch = Some((client.key().to_string(), self.now));
                    self.join.launched = Some(format!(
                        "Opened {label} with a direct join for {address}. The client signs in with its own account and version."
                    ));
                    self.toast(format!("Opening {label} and joining {address}..."), false);
                }
                Err(error) => {
                    self.join.error = Some(error.clone());
                    self.toast(error, true);
                }
            },
            installed::LaunchTarget::Command(plan) => {
                let open_only = client.join_mode == installed::JoinMode::OpenOnly;
                if open_only {
                    self.ctx.copy_text(address.clone());
                }
                let dir = crate::model::data_dir()
                    .join("test-clients")
                    .join("installed")
                    .join(client.key());
                if let Err(error) = fs::create_dir_all(&dir) {
                    self.join.error = Some(format!("could not create {}: {error}", dir.display()));
                    return;
                }
                match (self.join_child_opener)(&plan, &dir) {
                    Ok((child, log)) => {
                        self.join.pending = false;
                        self.join.error = None;
                        self.join.installed_launch = None;
                        self.join.client = Some(TestClient {
                            child,
                            log,
                            label: plan.label.clone(),
                            // The stored version is the launcher version, not
                            // Minecraft's. Keep it out of the Minecraft-version
                            // wording in exit errors.
                            version: String::new(),
                        });
                        if open_only {
                            self.join.launched = Some(format!(
                                "Opened {} and copied {address}. Paste it in Multiplayer -> Direct Connection; this client has no documented server-launch flag.",
                                client.name
                            ));
                            self.toast(
                                "Client opened and address copied. Paste it in Multiplayer.",
                                false,
                            );
                        } else {
                            self.join.launched = Some(format!(
                                "Started {} for {address}. The client signs in with its own account and version.",
                                client.name
                            ));
                            self.toast(
                                format!("Opening {} and joining {address}...", client.name),
                                false,
                            );
                        }
                    }
                    Err(error) => {
                        self.join.error = Some(error.clone());
                        self.toast(error, true);
                    }
                }
            }
        }
    }

    fn launch_via_launcher(&mut self, id: &str, address: &str) -> bool {
        let Some(client) = self
            .join
            .detection
            .clients
            .get(self.join.selected_client)
            .cloned()
        else {
            self.join.error = Some(
                "Install Prism Launcher or MultiMC to launch Minecraft from here.".to_string(),
            );
            return false;
        };
        let Some(instance) = client
            .instances
            .iter()
            .find(|instance| instance.id == self.join.selected_instance)
            .cloned()
        else {
            self.join.error = Some(format!(
                "Create a Minecraft instance in {} first.",
                client.label()
            ));
            return false;
        };
        let plan = client.launch_plan(&instance.id, address);
        match (self.join_opener)(&plan) {
            Ok(()) => {
                self.join.pending = false;
                self.join.error = None;
                self.remember_join_instance(id, client.kind.key(), &instance.id);
                self.toast(
                    format!("Opening {} and joining {address}...", client.label()),
                    false,
                );
                true
            }
            Err(err) => {
                self.join.pending = false;
                self.join.error = Some(err.clone());
                self.toast(err, true);
                false
            }
        }
    }

    fn join_server_config(&self, id: &str) -> Option<ServerConfig> {
        self.cfg.find(id).cloned()
    }

    /// Uses the owner's configured executable. Crafthost never guesses a
    /// launcher path; the settings value is the whole contract.
    fn launch_custom_client(&mut self, id: &str) {
        let Some(cfg) = self.join_server_config(id) else {
            return;
        };
        let Some(address) = self.join_address(id) else {
            self.join.error = Some("This server has no usable port.".to_string());
            return;
        };
        let values = self.join_placeholders(&cfg, &address);
        let plan = match client_provision::custom_plan(
            &self.cfg.join_client_path,
            &self.cfg.join_client_args,
            &values,
        ) {
            Ok(plan) => plan,
            Err(error) => {
                self.join.error = Some(error);
                return;
            }
        };
        let dir = crate::model::data_dir().join("test-clients").join("custom");
        if let Err(error) = fs::create_dir_all(&dir) {
            self.join.error = Some(format!("could not create {}: {error}", dir.display()));
            return;
        }
        if plan.args.is_empty() {
            self.join.error = Some(format!(
                "Your configured client has no arguments, so nothing would join {address}. Add --server {{server}} --port {{port}} in Crafthost settings."
            ));
            return;
        }
        let args = plan.args.len();
        match (self.join_child_opener)(&plan, &dir) {
            Ok((child, log)) => {
                self.join.error = None;
                self.join.pending = false;
                self.join.client = Some(TestClient {
                    child,
                    log,
                    label: plan.label.clone(),
                    version: String::new(),
                });
                self.join.launched = Some(format!(
                    "Launched your configured client ({args} argument(s)) for {address}. Crafthost did not sign in; the account and the Minecraft version are whatever that client uses."
                ));
                self.join.job.running = false;
            }
            Err(error) => {
                self.join.error = Some(error.clone());
                self.toast(error, true);
            }
        }
    }

    fn join_placeholders(
        &self,
        cfg: &ServerConfig,
        address: &str,
    ) -> client_provision::Placeholders {
        let (host, port) = address
            .rsplit_once(':')
            .and_then(|(host, port)| port.parse::<u16>().ok().map(|port| (host, port)))
            .unwrap_or_else(|| {
                let port = crate::software::configured_port(&cfg.dir, &cfg.software);
                (address, port)
            });
        client_provision::Placeholders::new(host, port, address, &cfg.version)
    }

    /// Crafthost's own client: reuse a ready version, otherwise provision it
    /// and launch as soon as the download finishes.
    fn start_or_launch_provisioned(&mut self, id: &str) {
        let Some(cfg) = self.join_server_config(id) else {
            return;
        };
        let Some(address) = self.join_address(id) else {
            self.join.error = Some("This server has no usable port.".to_string());
            return;
        };
        let flavor = ServerFlavor::from_software(&cfg.software).unwrap_or_default();
        if flavor.is_proxy() {
            self.join.error = Some(
                "A proxy has no Minecraft client version. Join a backend server through it instead."
                    .to_string(),
            );
            return;
        }
        if self.join_requires_account(&cfg) {
            self.join.error = Some(
                "This server has online-mode=true, so it requires a Microsoft account. Set a client command in Crafthost settings that is already signed in, or turn online-mode off to use Crafthost's offline test player."
                    .to_string(),
            );
            return;
        }
        let version = self.join.version.trim().to_string();
        if version.is_empty() {
            self.join.error = Some("Choose a Minecraft version first.".to_string());
            return;
        }
        if !client_provision::launchable_version(&version) {
            self.join.error = Some(format!(
                "Minecraft {version} is older than 1.6 and cannot run with Crafthost's test client arguments. Choose 1.6 or newer, or set your own client command in Crafthost settings."
            ));
            return;
        }
        let root = client_provision::client_root();
        let dir = match client_provision::version_dir(&root, &version) {
            Ok(dir) => dir,
            Err(error) => {
                self.join.error = Some(error);
                return;
            }
        };
        // The ready marker was written after a verified download, but files
        // can disappear or be damaged afterwards. Report the exact missing
        // file instead of starting a JVM that would fail with a
        // ClassNotFoundException, and point at the delete action.
        let ready = match client_provision::ready_state(&dir) {
            client_provision::ReadyState::Ready(provisioned) => Some(provisioned),
            client_provision::ReadyState::Incomplete(error) => {
                self.join.error = Some(format!(
                    "Crafthost's Minecraft {version} install is incomplete: {error}. Delete the downloaded client in this dialog, then test join again to download it."
                ));
                return;
            }
            client_provision::ReadyState::NotProvisioned => None,
        };
        if ready
            .as_ref()
            .is_some_and(|provisioned| !provisioned.client_jar_valid(&dir))
        {
            self.join.error = Some(format!(
                "Crafthost's Minecraft {version} client jar is damaged and cannot be opened. Delete the downloaded client in this dialog, then test join again to download it."
            ));
            return;
        }
        // Check Java before a multi-hundred-megabyte download, not after it.
        let required_java = crate::loader::required_java_for_game(&version);
        let java = self.java_for(&cfg, Some(required_java));
        let java_major = java
            .as_deref()
            .and_then(|path| self.java_major_for(&cfg, path));
        if java.is_none() || java_major.is_some_and(|major| major < required_java) {
            let found = java_major
                .map(|major| format!("The selected runtime is Java {major}. "))
                .unwrap_or_default();
            self.join.error = Some(format!(
                "Minecraft {version} needs Java {required_java}. {found}Install or select a compatible Java from the Java card in Settings, then test join."
            ));
            return;
        }
        if let Some(provisioned) = ready {
            self.launch_provisioned(&cfg, &address, provisioned, &dir);
            return;
        }
        self.start_provision_job(&version, &dir);
    }

    fn start_provision_job(&mut self, version: &str, dir: &Path) {
        self.join.job.request_cancel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let version_owned = version.to_string();
        let dir_owned = dir.to_path_buf();
        let version_url = self
            .version_list
            .iter()
            .find(|entry| entry.id == version)
            .map(|entry| entry.url.clone());
        let worker_cancel = cancel.clone();
        std::thread::spawn(move || {
            let progress_tx = tx.clone();
            let mut report = move |fraction: f32, step: &str| {
                let _ = progress_tx.send(ProvisionEvent::Progress {
                    fraction,
                    step: step.to_string(),
                });
            };
            let ready_dir = dir_owned.clone();
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                client_provision::provision_into(
                    &version_owned,
                    version_url.as_deref(),
                    &dir_owned,
                    &worker_cancel,
                    &mut report,
                )
            }))
            .unwrap_or_else(|_| {
                Err("The download stopped unexpectedly. Check the log and retry.".to_string())
            });
            match outcome {
                Ok(provisioned) => {
                    let _ = tx.send(ProvisionEvent::Ready {
                        provisioned: Box::new(provisioned),
                        dir: ready_dir,
                    });
                }
                Err(error) => {
                    let _ = tx.send(ProvisionEvent::Failed(error));
                }
            }
        });
        self.join.job = ProvisionJob {
            running: true,
            version: version.to_string(),
            step: "Preparing the test client".to_string(),
            fraction: 0.0,
            error: None,
            cancel,
            receiver: Some(rx),
            launch_when_ready: true,
        };
        self.join.error = None;
        self.join.launched = None;
        self.ctx.request_repaint();
    }

    pub fn poll_join_job(&mut self) {
        let mut progress = None;
        let mut finished: Option<Result<(Box<client_provision::Provisioned>, PathBuf), String>> =
            None;
        let mut disconnected = false;
        if let Some(receiver) = &self.join.job.receiver {
            loop {
                match receiver.try_recv() {
                    Ok(ProvisionEvent::Progress { fraction, step }) => {
                        progress = Some((fraction, step));
                    }
                    Ok(ProvisionEvent::Ready { provisioned, dir }) => {
                        finished = Some(Ok((provisioned, dir)))
                    }
                    Ok(ProvisionEvent::Failed(error)) => finished = Some(Err(error)),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if let Some((fraction, step)) = progress {
            self.join.job.fraction = fraction;
            self.join.job.step = step;
        }
        if let Some(outcome) = finished {
            self.join.job.running = false;
            self.join.job.receiver = None;
            let launch_when_ready = self.join.job.launch_when_ready;
            match outcome {
                Ok((provisioned, dir)) => {
                    self.join.job.fraction = 1.0;
                    self.join.job.step = "Test client ready".to_string();
                    self.join.job.error = None;
                    // The owner may have closed the dialog, switched servers or
                    // changed the version while the download ran. Only the exact
                    // target that asked for this download may launch a client.
                    let target_unchanged = self.join.open
                        && self.join.source == JoinSource::Crafthost
                        && self.join.version == provisioned.version
                        && !self.join.job.cancel.load(Ordering::SeqCst);
                    if launch_when_ready && target_unchanged {
                        if let Some(id) = self.join.server.clone() {
                            if let Some(cfg) = self.join_server_config(&id) {
                                if let Some(address) = self.join_address(&id) {
                                    self.launch_provisioned(&cfg, &address, *provisioned, &dir);
                                }
                            }
                        }
                    }
                }
                Err(error) => {
                    if error.to_ascii_lowercase().contains("cancelled") {
                        self.join.job.step = "Download cancelled.".to_string();
                        self.join.job.fraction = 0.0;
                        self.join.job.error = None;
                        self.join.error = None;
                    } else {
                        self.join.job.error = Some(error.clone());
                        self.join.error = Some(error);
                    }
                }
            }
            self.ctx.request_repaint();
        } else if disconnected && self.join.job.running {
            self.join.job.running = false;
            self.join.job.receiver = None;
            let error = "The download stopped unexpectedly. Check the log and retry.".to_string();
            self.join.job.error = Some(error.clone());
            self.join.error = Some(error);
        }
    }

    fn launch_provisioned(
        &mut self,
        cfg: &ServerConfig,
        address: &str,
        provisioned: client_provision::Provisioned,
        dir: &Path,
    ) {
        let java = self.java_for(cfg, Some(provisioned.java_major));
        let Some(java) = java else {
            self.join.error = Some(format!(
                "Minecraft {} needs Java {}. Install it from the Java card in Settings, then retry.",
                provisioned.version, provisioned.java_major
            ));
            return;
        };
        let java_major = self.java_major(&java);
        let plan = match provisioned.launch_plan(
            dir,
            Path::new(&java),
            java_major,
            address,
            client_provision::PLAYER_NAME,
        ) {
            Ok(plan) => plan,
            Err(error) => {
                self.join.pending = false;
                self.join.error = Some(error.clone());
                self.toast(error, true);
                return;
            }
        };
        match (self.join_child_opener)(&plan, dir) {
            Ok((child, log)) => {
                self.join.pending = false;
                self.join.error = None;
                self.join.job.error = None;
                self.join.client = Some(TestClient {
                    child,
                    log,
                    label: plan.label.clone(),
                    version: provisioned.version.clone(),
                });
                self.join.launched = Some(format!(
                    "Launched Crafthost's own Minecraft {} client as the offline player {} for {address}. This tests a {} client against this server; no Microsoft account was used because online-mode is off.",
                    provisioned.version,
                    client_provision::PLAYER_NAME,
                    provisioned.version
                ));
            }
            Err(error) => {
                self.join.error = Some(error.clone());
                self.toast(error, true);
            }
        }
    }

    /// Reaps a client that has exited. A non-zero exit keeps the real log tail
    /// as a persistent error instead of losing it with the process handle.
    pub fn poll_test_client(&mut self) {
        let outcome = match self.join.client.as_mut() {
            Some(client) => match client.child.try_wait() {
                Ok(Some(status)) => Some(Ok(status)),
                Ok(None) => None,
                Err(error) => Some(Err(error)),
            },
            None => None,
        };
        let Some(outcome) = outcome else {
            return;
        };
        let client = self.join.client.take();
        match outcome {
            Ok(status) if status.success() => {
                if let Some(client) = client {
                    self.join.launched = Some(format!("{} exited normally.", client.label));
                }
            }
            Ok(status) => {
                let (label, log, version) = client
                    .map(|client| (client.label, client.log, client.version))
                    .unwrap_or_else(|| {
                        ("The test client".to_string(), PathBuf::new(), String::new())
                    });
                let code = status
                    .code()
                    .map(|code| format!("exit code {code}"))
                    .unwrap_or_else(|| "terminated".to_string());
                let tail = client_provision::log_tail(&log).unwrap_or_default();
                let detail = if tail.is_empty() {
                    String::new()
                } else {
                    format!("\n{tail}")
                };
                let subject = if version.is_empty() {
                    label
                } else {
                    format!("{label} for Minecraft {version}")
                };
                self.join.error = Some(format!("{subject} stopped with {code}.{detail}"));
                self.join.launched = None;
            }
            Err(error) => {
                self.join.error = Some(format!("Could not monitor the test client: {error}"));
                self.join.launched = None;
            }
        }
    }

    pub fn stop_test_client(&mut self) {
        if let Some(mut client) = self.join.client.take() {
            let _ = client.child.kill();
            let _ = client.child.wait();
        }
    }

    /// Deletes only Crafthost's own copy of a provisioned version. The
    /// official launcher and other launchers are never touched.
    pub fn delete_join_client(&mut self, version: &str) -> Result<(), String> {
        let allowed = match self.join.server.as_deref() {
            Some(id) => self.can_control_server(id),
            None => self
                .current_user()
                .is_some_and(|user| user.role == Role::Owner),
        };
        if !allowed {
            return Err(if self.join.server.is_some() {
                "You have view-only access to this server.".to_string()
            } else {
                "Only an owner-role account can delete the shared test client.".to_string()
            });
        }
        if self
            .join
            .client
            .as_ref()
            .is_some_and(|client| client.version == version)
        {
            return Err("Stop the test client before deleting its files.".to_string());
        }
        if self.join.job.running {
            return Err("Cancel the download before deleting its files.".to_string());
        }
        let root = client_provision::client_root();
        if client_provision::is_provisioning(&root, version) {
            return Err(
                "That download is still stopping. Try deleting it again in a moment.".to_string(),
            );
        }
        let dir = client_provision::version_dir(&root, version)?;
        if dir.is_dir() {
            fs::remove_dir_all(&dir)
                .map_err(|error| format!("could not delete {}: {error}", dir.display()))?;
        }
        if self.join.version == version {
            self.join.job = ProvisionJob::default();
            self.join.launched = None;
            // A damaged-jar error pointed at this button; it is stale now.
            self.join.error = None;
            self.join.job.error = None;
        }
        Ok(())
    }

    pub fn cancel_join_provision(&mut self) {
        if self.join.job.running {
            self.join.job.request_cancel();
            // Even a `Ready` message that was already in flight must not launch
            // a client the owner cancelled.
            self.join.job.launch_when_ready = false;
            self.join.job.step = "Cancelling the download...".to_string();
        }
    }

    pub fn retry_join_provision(&mut self) {
        if self
            .join
            .server
            .as_deref()
            .is_some_and(|id| !self.can_control_server(id))
        {
            self.toast("You have view-only access to this server.", true);
            return;
        }
        if self.join.server.is_none() {
            return;
        }
        if self.join.version.trim().is_empty() {
            self.join.error = Some("Choose a Minecraft version first.".to_string());
            return;
        }
        let root = client_provision::client_root();
        match client_provision::version_dir(&root, &self.join.version) {
            Ok(dir) => {
                self.join.job.error = None;
                self.join.error = None;
                let version = self.join.version.clone();
                self.start_provision_job(&version, &dir);
            }
            Err(error) => self.join.error = Some(error),
        }
    }

    fn remember_join_instance(&mut self, id: &str, launcher: &str, instance: &str) {
        let mut changed = false;
        if let Some(cfg) = self.cfg.find_mut(id) {
            if cfg.join_launcher != launcher {
                cfg.join_launcher = launcher.to_string();
                changed = true;
            }
            if cfg.join_instance != instance {
                cfg.join_instance = instance.to_string();
                changed = true;
            }
        }
        if let Some(draft) = self
            .server_ui
            .get_mut(id)
            .and_then(|state| state.draft.as_mut())
        {
            draft.join_launcher = launcher.to_string();
            draft.join_instance = instance.to_string();
        }
        if changed {
            self.cfg.save();
        }
    }

    /// Starts the server and opens the selected client as soon as it is ready.
    /// If start needs an EULA or firewall answer, the dialog stays open with a
    /// concrete error instead of pretending Minecraft will appear.
    pub fn start_server_and_join(&mut self, id: &str) {
        if !self.can_control_server(id) {
            self.toast("You have view-only access to this server.", true);
            return;
        }
        if self.join.server.as_deref() != Some(id) {
            self.open_join(id);
        }
        match self.live_status_of(id) {
            Status::Running => {
                // The Test join tab stays open after the client starts; the
                // running client and its Stop action are shown there.
                self.launch_join(id);
            }
            Status::Starting => {
                self.join.pending = true;
                self.join.pending_since = self.now;
                self.join.pending_until = self.now + 180.0;
                self.join.error = None;
            }
            Status::Stopping => {
                self.join.error = Some("Wait for the server to finish stopping.".to_string());
            }
            Status::RunningUntracked => {
                self.join.error = Some(
                    "The server is running (untracked). Stop or restart it from Crafthost first."
                        .to_string(),
                );
            }
            Status::Stopped | Status::StoppedUnexpectedly => {
                self.start_server(id);
                let waiting_for_eula = self.eula_prompt.as_deref() == Some(id);
                let waiting_for_firewall = self
                    .firewall_prompt
                    .as_ref()
                    .is_some_and(|prompt| prompt.server_id == id);
                if self.live_status_of(id).is_active() {
                    self.join.pending = true;
                    self.join.pending_since = self.now;
                    self.join.pending_until = self.now + 180.0;
                    self.join.error = None;
                } else if waiting_for_eula || waiting_for_firewall || self.firewall.running() {
                    // Keep the join intent alive across the EULA/firewall prompt.
                    // The prompt's Accept path starts the server normally, and
                    // `poll_pending_join` opens the client once it is ready.
                    self.join.pending = true;
                    self.join.pending_since = self.now;
                    self.join.pending_until = self.now + 900.0;
                    self.join.error = Some(if waiting_for_eula {
                        "Accept Mojang's EULA to continue; the test client opens automatically."
                            .to_string()
                    } else {
                        "Answer the Windows Firewall question to continue; the test client opens automatically."
                            .to_string()
                    });
                } else {
                    self.join.pending = false;
                    self.join.error = Some(
                        "The server did not start. Check its jar, Java runtime and console for the reason."
                            .to_string(),
                    );
                }
            }
        }
    }

    fn poll_pending_join(&mut self) {
        if !self.join.open || !self.join.pending {
            return;
        }
        let Some(id) = self.join.server.clone() else {
            self.join.pending = false;
            return;
        };
        let status = self.live_status_of(&id);
        if status == Status::Running {
            if !self.launch_join(&id) {
                // A missing address or instance should show its error once, not
                // retry every frame while the server stays Running.
                self.join.pending = false;
                self.ctx.request_repaint();
            }
            return;
        }
        if status == Status::Starting {
            self.join.error = None;
        }
        let waiting_for_user = self.eula_prompt.as_deref() == Some(id.as_str())
            || self
                .firewall_prompt
                .as_ref()
                .is_some_and(|prompt| prompt.server_id == id)
            || self.firewall.running();
        if status == Status::Stopped
            && !waiting_for_user
            && self.now > self.join.pending_since + 5.0
        {
            self.join.pending = false;
            self.join.error = Some(
                "The server stopped before it became ready. Fix the console error and try again."
                    .to_string(),
            );
            self.ctx.request_repaint();
        } else if waiting_for_user {
            // A UAC prompt or reading the EULA can take minutes; do not turn
            // that into a timeout while the user is still answering it.
            self.join.pending_until = self.join.pending_until.max(self.now + 60.0);
        } else if self.now > self.join.pending_until {
            self.join.pending = false;
            self.join.error = Some(
                "The server did not become ready within three minutes. Try joining once the console says Done."
                    .to_string(),
            );
            self.ctx.request_repaint();
        }
    }

    /// Applies a common gameplay profile to server.properties. Port, MOTD,
    /// world name/seed and whitelist settings are preserved by the preset.
    /// Returns whether the preset was written; refusals keep the dialog open.
    pub fn apply_preset(&mut self, id: &str, preset: ServerPreset) -> bool {
        if !self.can_settings_server(id) {
            self.toast("Your role cannot change settings on this server.", true);
            return false;
        }
        if self.live_status_of(id).is_active() {
            self.toast("Stop the server before changing its preset.", true);
            return false;
        }
        if self.job_in_flight(id) {
            self.toast(
                "Wait for the running background job to finish before changing the preset.",
                true,
            );
            return false;
        }
        let Some(cfg) = self.cfg.find(id).cloned() else {
            return false;
        };
        let on_disk = Properties::load(&cfg.dir);
        if self
            .server_ui
            .get(id)
            .map(|state| state.props != on_disk)
            .unwrap_or(false)
        {
            self.toast(
                "Save or reload your unsaved server.properties edits before applying a preset.",
                true,
            );
            return false;
        }
        match presets::apply_to_dir(&cfg.dir, preset) {
            Ok(keys) => {
                let props = Properties::load(&cfg.dir);
                let port = props.port();
                if let Some(state) = self.server_ui.get_mut(id) {
                    state.props = props;
                    state.port = port;
                }
                self.log_audit(
                    audit::action::CONFIG_CHANGE,
                    &cfg.name,
                    format!(
                        "Preset applied: {} ({} settings)",
                        preset.label(),
                        keys.len()
                    ),
                );
                self.toast(
                    format!(
                        "{} preset applied ({} settings). Restart the server to use it.",
                        preset.label(),
                        keys.len()
                    ),
                    false,
                );
                true
            }
            Err(err) => {
                self.toast(format!("Could not apply preset: {err}"), true);
                false
            }
        }
    }

    /// Installs Multiverse-Core if needed and queues one `/mv create` command per
    /// new world. The queue is sent only after the server reports ready.
    pub fn start_multiworld_setup(&mut self, id: &str, worlds: Vec<WorldSpec>) {
        if !self.can_settings_server(id) {
            self.toast("Your role cannot change settings on this server.", true);
            return;
        }
        if self.live_status_of(id).is_active() {
            self.toast("Stop the server before setting up multiworld.", true);
            return;
        }
        if self.job_in_flight(id) {
            self.toast(
                "Wait for the running background job to finish before setting up multiworld.",
                true,
            );
            return;
        }
        // Mirror Start: use the version/software the user sees in Settings, not
        // a stale saved value. The job guard above keeps the draft stable while
        // the plugin installs.
        self.commit_settings_draft(id);
        let Some(cfg) = self.cfg.find(id).cloned() else {
            return;
        };
        if !cfg.software.eq_ignore_ascii_case(minecraft::SOFTWARE_PAPER) {
            self.toast(
                "Multiworld needs Paper. Use Version migration to switch this server to Paper.",
                true,
            );
            return;
        }
        if worlds.is_empty() {
            self.toast("Add at least one world first.", true);
            return;
        }
        if cfg.version.trim().is_empty() {
            self.toast(
                "Set the server's Minecraft version before adding Multiverse.",
                true,
            );
            return;
        }
        if multiworld::find_multiverse(&cfg.dir).is_some() {
            self.log_audit(
                audit::action::CONFIG_CHANGE,
                &cfg.name,
                format!("Multiworld setup queued: {} worlds", worlds.len()),
            );
            self.queue_multiworld(id, &worlds);
            return;
        }
        let version = cfg.version.clone();
        let dir = cfg.dir.clone();
        let label = format!("Installing Multiverse-Core for {}", cfg.name);
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        self.spawn_job(
            label,
            Some(id.to_string()),
            Some(dir.clone()),
            JobKind::Multiworld {
                server_id: id.to_string(),
                worlds,
                cancel: cancel.clone(),
            },
            Box::new(move |progress| {
                multiworld::install_multiverse(&dir, &version, &worker_cancel, progress)
                    .map(|_| ())
                    .map_err(|e| format!("{e:#}"))
            }),
        );
    }

    fn queue_multiworld(&mut self, id: &str, worlds: &[WorldSpec]) {
        let Some(cfg) = self.cfg.find(id).cloned() else {
            return;
        };
        let existing = multiworld::existing_worlds(&cfg.dir);
        let queued: Vec<String> = self
            .server_ui
            .get(id)
            .map(|state| {
                state
                    .world_commands
                    .iter()
                    .filter(|command| command.is_active())
                    .map(|command| command.world.clone())
                    .collect()
            })
            .unwrap_or_default();
        let new_worlds: Vec<WorldSpec> = worlds
            .iter()
            .filter(|world| {
                !existing.iter().any(|name| name == &world.name)
                    && !queued.iter().any(|name| name == &world.name)
            })
            .cloned()
            .collect();
        let commands = multiworld::commands(&new_worlds);
        if commands.is_empty() {
            self.toast("Those worlds already exist or are already queued.", false);
            return;
        }
        let names: Vec<String> = new_worlds.iter().map(|world| world.name.clone()).collect();
        if let Some(state) = self.server_ui.get_mut(id) {
            for (world, command) in new_worlds.iter().zip(commands) {
                // A retried world replaces its old result row; the new request
                // only reads log lines from its own send point.
                state
                    .world_commands
                    .retain(|existing| existing.world != world.name);
                state
                    .world_commands
                    .push(WorldCommand::queued(&world.name, command));
            }
        }
        self.toast(
            format!(
                "Multiverse ready. Start the server; Crafthost will create {} and report each result.",
                names.join(", ")
            ),
            false,
        );
    }

    /// Puts failed worlds back into the send queue. A new request starts a new
    /// log window, so an old failure line cannot immediately fail the retry.
    pub fn retry_failed_worlds(&mut self, id: &str) {
        let Some(state) = self.server_ui.get_mut(id) else {
            return;
        };
        let mut retried = 0;
        for command in &mut state.world_commands {
            if matches!(command.state, WorldCommandState::Failed(_)) {
                command.state = WorldCommandState::Queued;
                command.send_at = 0.0;
                command.sent_at = None;
                command.after_seq = 0;
                command.capture_id = None;
                retried += 1;
            }
        }
        if retried > 0 {
            self.toast(
                format!("Retrying {retried} Multiverse world command(s)."),
                false,
            );
        }
    }

    /// Removes finished result rows without touching active commands.
    pub fn clear_world_results(&mut self, id: &str) {
        let Some(state) = self.server_ui.get_mut(id) else {
            return;
        };
        let before = state.world_commands.len();
        state.world_commands.retain(|command| command.is_active());
        let removed = before - state.world_commands.len();
        if removed > 0 {
            self.toast("Cleared Multiverse results.", false);
        }
    }

    fn flush_pending_commands(&mut self) {
        let ids: Vec<String> = self.server_ui.keys().cloned().collect();
        for id in ids {
            if self.status_of(&id) != Status::Running {
                continue;
            }
            let Some(index) = self
                .server_ui
                .get(&id)
                .and_then(|state| next_world_to_send(&state.world_commands, self.now))
            else {
                continue;
            };
            let Some(command) = self
                .server_ui
                .get(&id)
                .map(|state| state.world_commands[index].command.clone())
            else {
                continue;
            };
            let Some(runtime) = self.runtimes.get(&id) else {
                continue;
            };
            let (capture_id, after_seq) = runtime.begin_capture();
            self.sync_node_runtime(&id);
            let delivered = self.node.send(&id, &command);
            if !delivered {
                if let Some(runtime) = self.runtimes.get(&id) {
                    runtime.end_capture(capture_id);
                }
            }
            if let Some(state) = self.server_ui.get_mut(&id) {
                let world = &mut state.world_commands[index];
                if delivered {
                    world.state = WorldCommandState::Sent;
                    world.sent_at = Some(self.now);
                    world.after_seq = after_seq;
                    world.capture_id = Some(capture_id);
                } else {
                    // Keep the world queued and retry after the server's stdin
                    // is available again.
                    world.send_at = self.now + 5.0;
                }
            }
            if delivered {
                self.toast(format!("Multiworld: /{command}"), false);
            } else {
                self.toast(
                    format!("Multiworld command not delivered yet; retrying: /{command}"),
                    true,
                );
            }
        }
    }

    /// Reads new console lines for every sent world command and records
    /// Multiverse's result. One command is outstanding at a time so a slow
    /// world generation cannot make the next result ambiguous.
    fn collect_world_results(&mut self) {
        let ids: Vec<String> = self.server_ui.keys().cloned().collect();
        for id in ids {
            let status = self.status_of(&id);
            let has_sent = self.server_ui.get(&id).is_some_and(|state| {
                state
                    .world_commands
                    .iter()
                    .any(|command| command.state == WorldCommandState::Sent)
            });
            if !has_sent {
                continue;
            }
            // The full runtime buffer is used, not the 1,200-line visible cache:
            // a result must still be found after the console fills up.
            let Some(runtime) = self.runtimes.get(&id) else {
                continue;
            };
            let Some(state) = self.server_ui.get_mut(&id) else {
                continue;
            };
            let mut results: Vec<(String, WorldCommandState, String)> = Vec::new();
            for command in &mut state.world_commands {
                if command.state != WorldCommandState::Sent {
                    continue;
                }
                let (mut outcome, rejected) = match command.capture_id {
                    Some(capture_id) => (
                        runtime.scan_capture(capture_id, command.after_seq, |line| {
                            multiworld::creation_outcome(&line.text, &command.world)
                        }),
                        runtime.command_rejected_in_capture(capture_id, &command.command),
                    ),
                    None => (
                        runtime.scan_since(command.after_seq, |line| {
                            multiworld::creation_outcome(&line.text, &command.world)
                        }),
                        runtime.command_rejected_since(command.after_seq, &command.command),
                    ),
                };
                if outcome.is_none() && rejected {
                    outcome = Some(multiworld::CreationOutcome::CommandMissing);
                }
                if let Some(outcome) = outcome {
                    let (state, message) = match outcome {
                        multiworld::CreationOutcome::Created => (
                            WorldCommandState::Created,
                            format!("Multiverse created world '{}'.", command.world),
                        ),
                        multiworld::CreationOutcome::AlreadyExists => (
                            WorldCommandState::AlreadyPresent,
                            format!(
                                "World '{}' already exists; no new world was needed.",
                                command.world
                            ),
                        ),
                        multiworld::CreationOutcome::Failed => (
                            WorldCommandState::Failed("Multiverse reported an error".to_string()),
                            format!(
                                "Multiverse could not create '{}'; see the console for details.",
                                command.world
                            ),
                        ),
                        multiworld::CreationOutcome::CommandMissing => (
                            WorldCommandState::Failed(
                                "the /mv command was not recognized; check that Multiverse-Core loaded"
                                    .to_string(),
                            ),
                            format!(
                                "The server did not recognize /mv for '{}'; check that Multiverse-Core loaded.",
                                command.world
                            ),
                        ),
                    };
                    command.state = state;
                    end_world_capture(runtime, command);
                    results.push((command.world.clone(), command.state.clone(), message));
                } else if status == Status::Stopped {
                    command.state = WorldCommandState::Failed(
                        "the server stopped before Multiverse confirmed it".to_string(),
                    );
                    end_world_capture(runtime, command);
                    results.push((
                        command.world.clone(),
                        command.state.clone(),
                        format!(
                            "Multiverse did not confirm '{}' before the server stopped; retry when it is online.",
                            command.world
                        ),
                    ));
                } else if command
                    .sent_at
                    .map(|sent| self.now - sent > WORLD_CONFIRM_TIMEOUT)
                    .unwrap_or(false)
                {
                    command.state = WorldCommandState::Failed(
                        "no response from Multiverse after 5 minutes".to_string(),
                    );
                    end_world_capture(runtime, command);
                    results.push((
                        command.world.clone(),
                        command.state.clone(),
                        format!(
                            "Multiverse did not confirm world '{}' within 5 minutes; check that the plugin loaded.",
                            command.world
                        ),
                    ));
                }
            }
            // Give the next world a short pause after the previous result, but
            // never send while the server is stopped or stopping.
            if status == Status::Running
                && !state
                    .world_commands
                    .iter()
                    .any(|command| command.state == WorldCommandState::Sent)
            {
                if let Some(next) = state
                    .world_commands
                    .iter_mut()
                    .find(|command| command.state == WorldCommandState::Queued)
                {
                    next.send_at = next.send_at.max(self.now + WORLD_COMMAND_GAP);
                }
            }
            for (_, command_state, message) in results {
                let failed = matches!(command_state, WorldCommandState::Failed(_));
                self.toast(message, failed);
            }
        }
    }

    /// Starts a safe in-place switch. The old jar is kept beside the new one
    /// and a full pre-switch archive is written before anything is changed.
    pub fn migrate_server(&mut self, id: &str, target_version: String, software: Software) {
        if !self.can_settings_server(id) {
            self.toast("Your role cannot change settings on this server.", true);
            return;
        }
        self.action_error = None;
        if self.live_status_of(id).is_active() {
            self.toast("Stop the server before switching its software.", true);
            return;
        }
        if self.job_in_flight(id) {
            self.toast(
                "Wait for the running background job to finish before switching.",
                true,
            );
            return;
        }
        if self.pro_mode_in_effect(id) {
            self.toast(
                "Pro mode keeps this server's jar and launch under your control. Turn Pro mode off before switching it.",
                true,
            );
            return;
        }
        // The switch replaces the jar the Settings draft names. Commit first so
        // the saved config and the file that changes are the same jar.
        self.commit_settings_draft(id);
        let Some(cfg) = self.cfg.find(id).cloned() else {
            self.toast(
                "That server is no longer in the list. Reopen the switch window and try again.",
                true,
            );
            return;
        };
        if !Software::is_supported_software(&cfg.software) && !self.migration.acknowledge_loader {
            self.toast(
                "This server's jar is not one of the six switch targets. Confirm the loader replacement in the switch dialog first.",
                true,
            );
            return;
        }
        let Some(entry) = self
            .version_list
            .iter()
            .find(|entry| entry.id == target_version)
            .cloned()
        else {
            self.toast(
                "Choose a target version from the loaded Minecraft release list.",
                true,
            );
            return;
        };
        let world_version = world_import::world_version(&cfg.dir);
        if migration::downgrade_warning(world_version.as_deref(), &entry.id).is_some()
            && !self.migration.acknowledge_downgrade
        {
            self.toast(
                "This world is newer than the target. Confirm the downgrade warning before switching.",
                true,
            );
            return;
        }
        let java = self.available_installer_java(software.flavor(), &entry.id);
        let need_installer_java = software.needs_java_installer() && java.is_none();
        let installer_java_major = loader::loader_java_major(software.flavor(), &entry.id);
        let installer_java_text = Self::installer_java_requirement(software.flavor(), &entry.id);
        let java_auto_download = self.java_auto_download;
        let java_node = Arc::clone(&self.node);
        let java_servers = self.cfg.servers.clone();
        let java_api_base = self.java_api_base.clone();
        let source_version = cfg.version.clone();
        let source_software = if Software::is_supported_software(&cfg.software) {
            Some(Software::from_label(&cfg.software))
        } else {
            None
        };
        // Vanilla and Paper use the canonical server.jar. Loader targets ignore
        // this name and read the launcher jar from their own staged install. An
        // args-file Forge/NeoForge server may not have a configured jar.
        let jar = if matches!(software, Software::Vanilla | Software::Paper)
            || cfg.jar.trim().is_empty()
        {
            "server.jar".to_string()
        } else {
            cfg.jar.clone()
        };
        let dir = cfg.dir.clone();
        let label = format!(
            "Switching {} to Minecraft {} ({})",
            cfg.name,
            entry.id,
            software.label()
        );
        let installer_runner = self.installer_runner.clone();
        let modrinth_base = self.catalog_base.clone();
        let app_data = crate::model::data_dir();
        let server_id = id.to_string();
        let report_path = migration::report_path(&app_data, &server_id);
        let report_slot = Arc::new(Mutex::new(None));
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        self.log_audit(
            audit::action::CONFIG_CHANGE,
            &cfg.name,
            format!(
                "Version migration started: {} -> {} {}",
                cfg.software,
                software.label(),
                entry.id
            ),
        );
        self.spawn_job(
            label,
            Some(id.to_string()),
            Some(dir.clone()),
            JobKind::Migration {
                server_id: id.to_string(),
                version: entry.id.clone(),
                software: software.label().to_string(),
                jar: jar.clone(),
                cancel,
                report: report_slot.clone(),
            },
            Box::new(move |progress| {
                let mut java = java;
                if need_installer_java {
                    if !java_auto_download {
                        return Err(format!(
                            "{} needs {} for Minecraft {}. Install that Java runtime in Settings, then try the switch again. Nothing in the server folder was changed.",
                            software.label(),
                            installer_java_text,
                            entry.id
                        ));
                    }
                    let path = Self::prepare_installer_java(
                        java_node.as_ref(),
                        java_servers,
                        java_api_base,
                        installer_java_major,
                        software.flavor(),
                        worker_cancel.as_ref(),
                        progress,
                        0.01,
                        0.10,
                    )?;
                    java = Some(path);
                }
                let context = migration::SwitchContext {
                    java,
                    installer_runner: &installer_runner,
                    modrinth_base: &modrinth_base,
                    app_data: &app_data,
                    server_id: &server_id,
                    records: None,
                };
                let report = migration::migrate_cancellable(
                    &dir,
                    &jar,
                    &source_version,
                    source_software,
                    &entry,
                    software,
                    &context,
                    worker_cancel,
                    progress,
                )
                .map_err(|err| format!("{err:#}"))?;
                if let Ok(mut slot) = report_slot.lock() {
                    *slot = Some(report.clone());
                }
                if let Err(error) = migration::save_report(&report_path, &report) {
                    progress(
                        0.99,
                        &format!(
                            "The switch finished, but its report could not be saved: {error:#}"
                        ),
                    );
                }
                let note = format!(
                    "{} worlds, {} players, {} content files checked; backup at {}",
                    report.assets.worlds.len(),
                    report.assets.players,
                    report.content.len(),
                    report.backup.display()
                );
                progress(1.0, &note);
                Ok(())
            }),
        );
    }

    /// Opens the saved switch report for one server. A missing report is shown
    /// as a clear message, never as an invented result.
    pub fn open_switch_report(&mut self, id: &str) {
        let path = migration::report_path(&crate::model::data_dir(), id);
        self.switch_report = migration::load_report(&path);
        self.switch_report_error = if self.switch_report.is_none() {
            Some("No saved switch report exists for this server yet.".to_string())
        } else {
            None
        };
        self.switch_report_server = Some(id.to_string());
        self.show_switch_report = true;
    }

    /// Install/reuse Java for the selected server. The copy into its folder is
    /// attempted without the network first; a download is only started when no
    /// verified runtime exists in any Crafthost server or the shared cache.
    pub fn install_java(&mut self, major: u32) {
        self.begin_java_install(major, self.selected.clone());
    }

    /// Retry an install for the server that originally started it, even when
    /// the sidebar selection changed while the error dialog was open.
    pub fn retry_java_install(&mut self, major: u32) {
        self.begin_java_install(major, self.java_setup.server_id.clone());
    }

    /// Download only into the shared cache. The New Server dialog uses this
    /// before a server folder exists; the first Start copies the verified
    /// runtime into that folder.
    pub fn install_java_shared(&mut self, major: u32) {
        self.begin_java_install(major, None);
    }

    fn begin_java_install(&mut self, major: u32, server_id: Option<String>) {
        if self.java_cleanup.is_running() {
            self.toast(
                "Java cleanup is checking runtimes. Try again in a moment.",
                false,
            );
            return;
        }
        if self
            .jobs
            .iter()
            .any(|job| matches!(&job.kind, JobKind::Java { .. }) && !job.finished)
        {
            self.toast("Java is already being installed.", false);
            self.java_setup.open = true;
            return;
        }
        // A new install replaces the previous Java failure banner; the dialog
        // now owns whatever happens next.
        self.action_error = None;
        let target = server_id.as_ref().and_then(|id| self.cfg.find(id).cloned());
        let servers = self.cfg.servers.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let result: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
        self.java_setup = JavaSetupState {
            open: true,
            major,
            server_id: server_id.clone(),
            cancel: cancel.clone(),
            error: None,
            done: false,
            installed: None,
        };
        let label = format!(
            "Preparing Java {major} ({})",
            crate::platform::java::provider_label()
        );
        let api_base = self.java_api_base.clone();
        let job_result = result.clone();
        let job_dir = target.as_ref().map(|cfg| cfg.dir.clone());
        let worker_cancel = cancel.clone();
        let node = Arc::clone(&self.node);
        let request = InstallJavaRequest {
            server: target,
            servers,
            major,
            api_base,
        };
        self.spawn_job(
            label.clone(),
            server_id,
            job_dir,
            JobKind::Java {
                cancel: cancel.clone(),
                result,
            },
            Box::new(move |progress| {
                // Try the server's own folder, then another server's verified
                // copy, then the one shared cache. Only a Missing result causes
                // an Adoptium request, so reuse never spends bandwidth.
                let installed =
                    node.install_java(request, worker_cancel.as_ref(), &mut |fraction, note| {
                        progress(fraction, note)
                    })?;
                if let Ok(mut slot) = job_result.lock() {
                    *slot = Some(installed);
                }
                Ok(())
            }),
        );
        self.ctx.request_repaint();
    }

    /// Re-read the runtimes that really exist on disk. The top-bar count and
    /// the runtime panel both use this, so a deleted server's stale runtime
    /// cannot stay in the count.
    pub(crate) fn refresh_java_runtimes(&mut self) {
        self.java_runtimes = self.node.java_inventory(&self.cfg.servers);
    }

    pub(crate) fn format_disk(bytes: u64) -> String {
        if bytes >= 1024 * 1024 * 1024 {
            format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
        } else {
            format!("{:.0} MB", bytes as f64 / (1024.0 * 1024.0))
        }
    }

    /// Remove one shared download-cache major. It is never a launch path, but a
    /// legacy config may still point at it, so refuse until that is fixed.
    pub fn remove_java_cache(&mut self, major: u32) {
        if self
            .jobs
            .iter()
            .any(|job| !job.finished && matches!(&job.kind, JobKind::Java { .. }))
        {
            self.toast("Wait for the Java install to finish first.", true);
            return;
        }
        if self.jobs.iter().any(|job| {
            !job.finished
                && matches!(
                    &job.kind,
                    JobKind::LoaderCreate { .. } | JobKind::SoftwareCreate { .. }
                )
        }) {
            self.toast(
                "Wait for the server creation to finish before removing a Java cache.",
                true,
            );
            return;
        }
        let root = java_runtime::shared_runtime_root(major);
        if let Some(server) = self.cfg.servers.iter().find(|server| {
            let path = server.java_path.trim();
            !path.is_empty() && Path::new(path).starts_with(&root)
        }) {
            self.toast(
                format!(
                    "{} still points at the shared Java {major} cache. Start it once to place a \
                     server-folder copy, then remove the cache.",
                    server.name
                ),
                true,
            );
            return;
        }
        match self.node.remove_shared_java(major) {
            Ok(bytes) => {
                self.java_remove_cache_confirm = None;
                self.java_list
                    .retain(|java| !Path::new(&java.path).starts_with(&root));
                self.toast(
                    format!(
                        "Removed the shared Java {major} cache ({}). The next install downloads it \
                         once again.",
                        Self::format_disk(bytes)
                    ),
                    false,
                );
                self.refresh_java_runtimes();
                let servers = self.cfg.servers.clone();
                let node = Arc::clone(&self.node);
                self.java.spawn(move || Ok(node.scan_java(&servers)));
            }
            Err(error) => self.toast(error, true),
        }
    }

    /// Remove the runtime inside one server folder. The confirmation warning is
    /// shown by Settings; this method also refuses if another config still
    /// points into that folder, so a shared path can never be pulled out from
    /// under a second server.
    pub fn remove_java_runtime(&mut self, id: &str) {
        let Some(cfg) = self.cfg.find(id).cloned() else {
            return;
        };
        // A duplicate config for the same folder owns the same runtime. Use
        // the live status (which already checks every config with this folder)
        // rather than only the selected config's cached snapshot.
        if self.live_status_of(id).is_active() {
            self.toast("Stop the server before removing its Java runtime.", true);
            return;
        }
        // A Java job may be copying from this folder or writing into it; any
        // other folder job can be using the same runtime. Refuse until done.
        let canonical = canonical_dir(&cfg.dir);
        if self.jobs.iter().any(|job| {
            !job.finished
                && (matches!(&job.kind, JobKind::Java { .. }) || job_in_dir(job, &canonical))
        }) {
            self.toast(
                "Wait for background work on this server to finish before removing its Java runtime.",
                true,
            );
            return;
        }
        let root = java_runtime::runtime_root(&cfg.dir);
        let mut referrers: Vec<String> = self
            .cfg
            .servers
            .iter()
            .filter(|server| {
                server.id != id
                    && (canonical_dir(&server.dir) == canonical
                        || (!server.java_path.trim().is_empty()
                            && Path::new(server.java_path.trim()).starts_with(&root)))
            })
            .map(|server| server.name.clone())
            .collect();
        if !referrers.is_empty() {
            referrers.sort();
            self.toast(
                format!(
                    "The Java runtime in {} is still referenced by {}. Repoint those servers first.",
                    cfg.name,
                    referrers.join(", ")
                ),
                true,
            );
            return;
        }
        match self.node.remove_server_java(&cfg) {
            Ok(bytes) => {
                if Path::new(cfg.java_path.trim()).starts_with(&root) {
                    if let Some(stored) = self.cfg.find_mut(id) {
                        stored.java_path.clear();
                    }
                    if let Some(draft) = self
                        .server_ui
                        .get_mut(id)
                        .and_then(|state| state.draft.as_mut())
                    {
                        draft.java_path.clear();
                    }
                    self.cfg.save();
                }
                self.java_remove_confirm = None;
                self.toast(
                    format!(
                        "Removed the Java runtime from {} ({}). Crafthost will reuse or download one before the next start.",
                        cfg.name,
                        Self::format_disk(bytes)
                    ),
                    false,
                );
                self.refresh_java_runtimes();
                let servers = self.cfg.servers.clone();
                let node = Arc::clone(&self.node);
                self.java.spawn(move || Ok(node.scan_java(&servers)));
            }
            Err(error) => self.toast(error, true),
        }
    }

    /// The Java release required to start this server. The jar's class header
    /// supplies the exact minimum for Paper/vanilla; loader servers also get
    /// the selected game's minimum, because their launcher/args file may not
    /// contain the Minecraft classes that would reveal it. Metadata is cached
    /// by path and file metadata, while the game part is recomputed so a
    /// migration or version edit cannot leave a stale requirement.
    pub fn required_java_for(&mut self, id: &str, jar: &Path) -> Option<u32> {
        if self
            .cfg
            .find(id)
            .is_some_and(|cfg| cfg.software == crate::minecraft::SOFTWARE_PUMPKIN)
        {
            return None;
        }
        let metadata = fs::metadata(jar).ok();
        let modified = metadata.as_ref().and_then(|meta| meta.modified().ok());
        let len = metadata.map(|meta| meta.len()).unwrap_or(0);
        // The selected game version supplies a minimum for every software
        // type, not only loader launchers. The jar's class-file major can still
        // raise it. This keeps a Vanilla/Paper server on the documented Java 21
        // even when its jar has not been replaced or read yet, instead of
        // falling through to the Java 25 default.
        let game_required = self
            .cfg
            .find(id)
            .map(|cfg| loader::required_java_for_game(&cfg.version));
        let combine = |jar_required: Option<u32>| match (jar_required, game_required) {
            (Some(jar), Some(game)) => Some(jar.max(game)),
            (Some(jar), None) => Some(jar),
            (None, Some(game)) => Some(game),
            (None, None) => None,
        };
        if let Some(state) = self.server_ui.get_mut(id) {
            if let Some((cached, cached_modified, cached_len, required)) = &state.required_java {
                if cached == jar && *cached_modified == modified && *cached_len == len {
                    return combine(*required);
                }
            }
            let required = minecraft::required_java_major(jar);
            state.required_java = Some((jar.to_path_buf(), modified, len, required));
            return combine(required);
        }
        combine(minecraft::required_java_major(jar))
    }

    /// Persist an automatic runtime choice, and update an open Settings draft,
    /// so the next frame does not show (or save) the incompatible old choice.
    fn adopt_java_path(&mut self, id: &str, path: &str) {
        let mut changed = false;
        if let Some(cfg) = self.cfg.find_mut(id) {
            if !cfg.java_path.eq_ignore_ascii_case(path) {
                cfg.java_path = path.to_string();
                changed = true;
            }
        }
        if changed {
            self.cfg.save();
        }
        if let Some(draft) = self.server_ui.get_mut(id).and_then(|ui| ui.draft.as_mut()) {
            draft.java_path = path.to_string();
        }
    }

    /// Major version of a runtime, using the scanned list first and asking
    /// `java -version` only for a custom executable outside that list.
    pub fn java_major(&self, path: &str) -> Option<u32> {
        if let Some(install) = self
            .java_list
            .iter()
            .find(|install| install.path.eq_ignore_ascii_case(path))
        {
            return install.major();
        }
        minecraft::java_version(path).and_then(|version| {
            version
                .split('.')
                .next()
                .and_then(|value| value.parse().ok())
        })
    }

    /// Loads Mojang's version catalog once. Settings, the header and the
    /// new-server dialog share this so none of them shows a dead-end picker.
    pub fn ensure_versions(&mut self) {
        if self.versions_attempted || self.versions.running() || !self.version_list.is_empty() {
            return;
        }
        self.versions_attempted = true;
        self.versions
            .spawn(|| minecraft::fetch_versions().map_err(|e| format!("{e:#}")));
        self.ctx.request_repaint();
    }

    /// Explicit retry after a failed or empty fetch.
    pub fn retry_versions(&mut self) {
        // A retry supersedes the failure it is retrying. Without this the red
        // banner stayed above a version picker that had just started working.
        self.action_error = None;
        if self.versions.running() {
            return;
        }
        self.versions_attempted = false;
        self.versions_error = None;
        self.ensure_versions();
    }

    /// Loads the selected source's version catalog. Vanilla uses Mojang's
    /// release catalog directly; proxies have their own picker.
    pub fn ensure_source_versions(&mut self) {
        let flavor = self.new.server_type;
        if !flavor.needs_source_catalog() {
            self.source_versions_key = None;
            self.source_versions_list.clear();
            self.source_experimental_list.clear();
            self.source_versions_error = None;
            return;
        }
        if let Some(cached) = self.source_versions_cache.get(&flavor) {
            self.source_versions_key = Some(flavor);
            self.source_versions_list = cached.stable.clone();
            self.source_experimental_list = cached.experimental.clone();
            self.source_versions_error = None;
            return;
        }
        if self.source_versions_key == Some(flavor)
            && (self.source_versions.running() || self.source_versions_error.is_some())
        {
            return;
        }
        // A result for the previous flavor must finish before this slot can be
        // reused; the next frame starts the new request.
        if self.source_versions.running() {
            return;
        }
        self.source_versions_key = Some(flavor);
        self.source_versions_list.clear();
        self.source_experimental_list.clear();
        self.source_versions_error = None;
        self.source_versions_request = Some(flavor);
        let sources = self.software_sources.clone();
        let loader_sources = self.loader_sources.clone();
        self.source_versions.spawn(move || {
            if flavor.needs_loader() {
                loader::supported_games(flavor, &loader_sources).map(|versions| {
                    software::SourceCatalog {
                        stable: versions.clone(),
                        experimental: versions,
                    }
                })
            } else {
                software::supported_versions(flavor, &sources)
            }
            .map_err(|error| format!("{error:#}"))
        });
        self.ctx.request_repaint();
    }

    pub fn retry_source_versions(&mut self) {
        self.action_error = None;
        if self.source_versions.running() {
            return;
        }
        if let Some(flavor) = self.source_versions_key {
            self.source_versions_cache.remove(&flavor);
        }
        self.source_versions_key = None;
        self.source_versions_request = None;
        self.source_versions_list.clear();
        self.source_experimental_list.clear();
        self.source_versions_error = None;
        self.ensure_source_versions();
    }

    /// Loads the official Minecraft versions that the target software
    /// publishes for the Switch server software dialog. Vanilla uses the
    /// Mojang release list; Paper uses Fill; Fabric, Quilt, Forge and NeoForge
    /// use their official loader metadata. Cached per software so reopening the
    /// dialog does not fetch again.
    pub fn ensure_migration_versions(&mut self) {
        let software = self.migration.software;
        if software == Software::Vanilla {
            self.migration.versions = self.releases.clone();
            self.migration.versions_error = self.versions_error.clone().map(|error| {
                format!(
                    "Could not load the Minecraft release list: {error}. Check your internet connection, then press Retry."
                )
            });
            if self.releases.is_empty() && !self.versions.running() && self.versions_error.is_none()
            {
                self.ensure_versions();
            }
            self.pick_migration_version();
            return;
        }
        let flavor = software.flavor();
        if let Some(catalog) = self.source_versions_cache.get(&flavor) {
            self.migration.versions = catalog.stable.clone();
            self.migration.versions_error = None;
            self.pick_migration_version();
            return;
        }
        if let Some(cached) = self.migration_versions_cache.get(&software) {
            self.migration.versions = cached.clone();
            self.migration.versions_error = None;
            self.pick_migration_version();
            return;
        }
        if self.migration_versions_key != Some(software) {
            self.migration_versions_key = Some(software);
            self.migration.versions.clear();
            self.migration.versions_error = None;
            self.migration_versions_request = None;
        }
        if self.migration_versions.running() || self.migration_versions_error_is_set(software) {
            return;
        }
        self.migration_versions_request = Some(software);
        let sources = self.software_sources.clone();
        let loader_sources = self.loader_sources.clone();
        self.migration_versions.spawn(move || {
            let versions = if flavor.needs_loader() {
                loader::supported_games(flavor, &loader_sources)
                    .map_err(|error| format!("{error:#}"))?
            } else {
                software::supported_versions(flavor, &sources)
                    .map_err(|error| format!("{error:#}"))?
                    .stable
            };
            if versions.is_empty() {
                return Err(format!(
                    "{} publishes no Minecraft versions right now.",
                    software.label()
                ));
            }
            Ok(versions)
        });
        self.ctx.request_repaint();
    }

    fn migration_versions_error_is_set(&self, software: Software) -> bool {
        self.migration.versions_error.is_some() && self.migration_versions_key == Some(software)
    }

    /// Chooses a valid target version after a new software list arrives. The
    /// server's current version is skipped when another target exists.
    pub fn pick_migration_version(&mut self) {
        if self.migration.versions.is_empty() {
            return;
        }
        if !self.migration.target_version.is_empty()
            && self
                .migration
                .versions
                .iter()
                .any(|version| version == &self.migration.target_version)
        {
            return;
        }
        let current = self
            .migration_server
            .as_deref()
            .and_then(|id| self.cfg.find(id))
            .map(|cfg| cfg.version.clone())
            .unwrap_or_default();
        self.migration.target_version = self
            .migration
            .versions
            .iter()
            .find(|version| **version != current)
            .cloned()
            .or_else(|| self.migration.versions.first().cloned())
            .unwrap_or_default();
    }

    pub fn retry_migration_versions(&mut self) {
        let software = self.migration.software;
        self.migration.versions_error = None;
        self.migration.versions.clear();
        if software == Software::Vanilla {
            self.retry_versions();
            return;
        }
        self.migration_versions_cache.remove(&software);
        self.migration_versions_key = None;
        self.migration_versions_request = None;
        self.ensure_migration_versions();
    }

    /// Drop a loader selection when the software or game version changes. An
    /// in-flight request for the old key is discarded by `poll_async`.
    pub fn reset_loader_choice(&mut self) {
        self.new.loader_version.clear();
        self.loader_catalog = LoaderCatalog::default();
        self.loader_key = None;
        self.loader_request = None;
        self.loader_attempted = None;
        self.loader_error = None;
    }

    /// Load Fabric/Quilt/Forge/NeoForge builds for the selected software and
    /// Minecraft version. Results are keyed so a late response cannot populate
    /// a newer dialog choice.
    pub fn ensure_loader_versions(&mut self) {
        let flavor = self.new.server_type;
        if !flavor.needs_loader() || self.new.version.trim().is_empty() {
            return;
        }
        let key = LoaderKey {
            flavor,
            game: self.new.version.trim().to_string(),
        };
        if self.loader_key.as_ref() != Some(&key) {
            self.loader_key = Some(key.clone());
            self.loader_catalog = LoaderCatalog::default();
            self.loader_request = None;
            self.loader_attempted = None;
            self.loader_error = None;
            self.new.loader_version.clear();
        }
        if self.loader_attempted.as_ref() == Some(&key) || self.loader_async.running() {
            return;
        }
        self.loader_attempted = Some(key.clone());
        self.loader_request = Some(key.clone());
        let game = key.game.clone();
        let sources = self.loader_sources.clone();
        self.loader_async.spawn(move || {
            loader::fetch_catalog(flavor, &game, &sources).map_err(|error| format!("{error:#}"))
        });
        self.ctx.request_repaint();
    }

    pub fn retry_loader_versions(&mut self) {
        self.action_error = None;
        if self.loader_async.running() {
            return;
        }
        self.loader_attempted = None;
        self.loader_catalog = LoaderCatalog::default();
        self.loader_error = None;
        self.new.loader_version.clear();
        self.ensure_loader_versions();
    }

    /// Returns an already detected runtime that matches the loader installer's
    /// Java rule. Missing or incompatible runtimes are installed automatically
    /// inside the background job, so one click is enough.
    fn available_installer_java(&self, flavor: ServerFlavor, game: &str) -> Option<String> {
        if !flavor.needs_java_installer() {
            return None;
        }
        self.java_list
            .iter()
            .filter(|install| {
                install
                    .major()
                    .map(|major| loader::loader_java_matches(flavor, game, major))
                    .unwrap_or(false)
            })
            .min_by_key(|install| install.major().unwrap_or(u32::MAX))
            .map(|install| install.path.clone())
    }

    fn installer_java_requirement(flavor: ServerFlavor, game: &str) -> String {
        if !loader::loader_java_exact(flavor, game) {
            return format!("Java {} or newer", loader::loader_java_major(flavor, game));
        }
        if flavor == ServerFlavor::Forge {
            "Java 8 (legacy Forge)".to_string()
        } else {
            "Java 8 (legacy BuildTools)".to_string()
        }
    }

    /// Downloads the matching Java runtime into the shared cache if no
    /// compatible runtime is installed. Used by both one-click creation and
    /// the Switch server software job.
    #[allow(clippy::too_many_arguments)]
    fn prepare_installer_java(
        node: &dyn Node,
        servers: Vec<ServerConfig>,
        api_base: String,
        major: u32,
        flavor: ServerFlavor,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32, &str),
        start: f32,
        span: f32,
    ) -> Result<String, String> {
        progress(
            start,
            &format!(
                "Downloading Java {major} for the {} installer",
                flavor.label()
            ),
        );
        let request = InstallJavaRequest {
            server: None,
            servers,
            major,
            api_base,
        };
        let path = node
            .install_java(request, cancel, &mut |fraction, note| {
                progress(
                    start + fraction.clamp(0.0, 1.0) * span,
                    note,
                )
            })
            .map_err(|error| {
                format!(
                    "could not prepare Java {major} for the {} installer: {error}. Check your internet connection or firewall, then try again.",
                    flavor.label()
                )
            })?;
        Ok(path.to_string_lossy().into_owned())
    }

    /// Copies an imported world into the prepared server folder and returns
    /// the name the server must use. A collision gets a suffix, never an
    /// overwrite. A non-import server returns its existing world name.
    fn copy_imported_world(
        dir: &Path,
        source: Option<&WorldSource>,
        fallback: &str,
        progress: &mut dyn FnMut(f32, &str),
        base: f32,
        span: f32,
    ) -> Result<String, String> {
        let Some(source) = source else {
            return Ok(fallback.to_string());
        };
        progress(base, "Copying the Minecraft world into the server folder");
        let installed = world_import::install(source, dir, &mut |done, total| {
            let fraction = if total == 0 {
                1.0
            } else {
                done as f32 / total as f32
            };
            progress(
                base + span * fraction,
                &format!("Copying the Minecraft world ({done} of {total} bytes)"),
            );
        })?;
        progress(base + span, "Writing the world settings");
        Ok(installed.name)
    }

    /// The world copy is complete. Keep its terrain neutral and add the first
    /// whitelist player when the owner asked for one. A name that cannot be
    /// resolved is a clear failure: an offline UUID would not let an online
    /// player into a server that uses Mojang authentication.
    fn finish_imported_world(
        dir: &Path,
        imported_name: &str,
        whitelist_player: Option<&str>,
    ) -> Result<(), String> {
        world_import::neutralise_properties(dir, imported_name)?;
        if let Some(name) = whitelist_player {
            let uuid = crate::player_skin::fetch_uuid_by_name(name).map_err(|error| {
                format!(
                    "Could not find the Minecraft account {name} for the whitelist: {error}. Check the spelling and your internet connection, or turn the whitelist off and add the player after the server starts."
                )
            })?;
            world_import::write_whitelist(dir, name, &uuid)?;
        }
        Ok(())
    }

    /// Starts a loader creation after all validations. The folder itself is not
    /// touched until the job prepares a sibling staging directory. The new
    /// config is added only on success.
    pub(crate) fn start_loader_create(&mut self, name: &str, target: PathBuf, created_dir: bool) {
        if self.new.pending.is_some() {
            return;
        }
        let flavor = self.new.server_type;
        let game = self.new.version.trim().to_string();
        if game.is_empty() {
            self.toast("Choose a Minecraft version first.", true);
            return;
        }
        let key = LoaderKey {
            flavor,
            game: game.clone(),
        };
        if self.loader_key.as_ref() != Some(&key) || self.loader_catalog.versions.is_empty() {
            self.toast(
                format!(
                    "Wait for the live {} version list to load before creating the server.",
                    flavor.label()
                ),
                true,
            );
            return;
        }
        if self.new.loader_version.trim().is_empty() {
            self.toast("Choose a loader version.", true);
            return;
        }
        let java = self.available_installer_java(flavor, &game);
        let need_installer_java = flavor.needs_java_installer() && java.is_none();
        let installer_java_major = loader::loader_java_major(flavor, &game);
        let installer_java_text = Self::installer_java_requirement(flavor, &game);
        let java_auto_download = self.java_auto_download;
        let java_node = Arc::clone(&self.node);
        let java_servers = self.cfg.servers.clone();
        let java_api_base = self.java_api_base.clone();
        let mut cfg = ServerConfig::new(name, target.clone());
        let created_id = cfg.id.clone();
        cfg.version = game.clone();
        cfg.software = flavor.software().to_string();
        // The installer may have borrowed a runtime from another Crafthost
        // server or the shared cache, but this new server must not reference
        // that path for launch. Leave the field empty; the first Start resolves
        // the game's required major and copies a verified runtime into this
        // server's own folder.
        cfg.java_path.clear();
        cfg.memory_max_mb = self.new.ram;
        cfg.memory_min_mb = (self.new.ram / 2).max(512);
        cfg.tunnel_enabled = self.new.invite_friends;
        cfg.tunnel_provider = self.new.invite_provider;
        cfg.playit_tunnel = self.new.invite_playit_tunnel;
        cfg.tunnel_fallback = self.new.invite_fallback;
        cfg.geyser = self.new.geyser && software::geyser_compatible(flavor);
        cfg.playit_bedrock =
            self.new.invite_playit_bedrock && cfg.playit_tunnel != PlayitTunnel::RawUdp;
        cfg.bedrock_port = self.new.bedrock_port;
        let cancel = Arc::new(AtomicBool::new(false));
        let mut plan = match loader::create_plan(
            flavor,
            &game,
            self.new.loader_version.trim(),
            &self.loader_catalog,
            &self.loader_sources,
            target.clone(),
            cfg,
            java,
            cancel.clone(),
        ) {
            Ok(plan) => plan,
            Err(error) => {
                self.toast(format!("Could not prepare the loader: {error:#}"), true);
                return;
            }
        };
        let accept_eula = self.new.accept_eula;
        let preset = self.new.preset;
        let auto_start = self.new.start_after_create;
        let port = self.new.port;
        let players = self.new.players;
        let motd = if self.new.motd.trim().is_empty() {
            presets::suggested_motd(name)
        } else {
            self.new.motd.trim().to_string()
        };
        let world = if self.new.world.trim().is_empty() {
            presets::suggested_world(name)
        } else {
            self.new.world.trim().to_string()
        };
        let import_world = self.new.import_world.clone();
        let whitelist_player = self
            .new
            .whitelist
            .then(|| self.new.whitelist_player.trim().to_string());
        let runner = self.installer_runner.clone();
        let commit_cancel = cancel.clone();
        let geyser = (self.new.geyser && software::geyser_compatible(flavor))
            .then_some(self.new.bedrock_port);
        let geyser_sources = self.software_sources.clone();
        let geyser_cancel = cancel.clone();
        let slot = Arc::new(Mutex::new(None));
        let finish_slot = slot.clone();
        let label = if import_world.is_some() {
            format!(
                "Importing the world as a {} {} server",
                flavor.label(),
                game
            )
        } else {
            format!("Creating {} {} server", flavor.label(), game)
        };
        let progress = self.spawn_job(
            label.clone(),
            None,
            Some(target),
            JobKind::LoaderCreate {
                flavor,
                config: finish_slot,
                cancel: cancel.clone(),
                created_dir,
            },
            Box::new(move |progress| {
                if need_installer_java {
                    if !java_auto_download {
                        return Err(format!(
                            "{} needs {} for Minecraft {game}. Install that Java runtime in Settings, then create the server again; no server folder was created.",
                            flavor.label(),
                            installer_java_text
                        ));
                    }
                    let path = Self::prepare_installer_java(
                        java_node.as_ref(),
                        java_servers,
                        java_api_base,
                        installer_java_major,
                        flavor,
                        plan.cancel.as_ref(),
                        progress,
                        0.01,
                        0.11,
                    )?;
                    plan.java = Some(path);
                }
                let prepared = loader::prepare(&plan, &runner, progress)
                    .map_err(|error| format!("{error:#}"))?;
                if accept_eula {
                    minecraft::accept_eula(prepared.path())
                        .map_err(|error| format!("could not write eula.txt: {error:#}"))?;
                }
                if let Some(preset) = preset {
                    presets::apply_to_dir(prepared.path(), preset).map_err(|error| {
                        format!("could not apply the {} preset: {error:#}", preset.label())
                    })?;
                }
                let imported = import_world.as_ref().is_some();
                let world = Self::copy_imported_world(
                    prepared.path(),
                    import_world.as_ref(),
                    &world,
                    progress,
                    0.86,
                    0.05,
                )?;
                presets::apply_identity(prepared.path(), port, players, &motd, &world)
                    .map_err(|error| format!("could not write server defaults: {error:#}"))?;
                if imported {
                    Self::finish_imported_world(
                        prepared.path(),
                        &world,
                        whitelist_player.as_deref(),
                    )?;
                }
                if let Some(bedrock_port) = geyser {
                    software::install_geyser(
                        prepared.path(),
                        flavor,
                        &game,
                        bedrock_port,
                        &geyser_sources,
                        &geyser_cancel,
                        progress,
                    )
                    .map_err(|error| format!("could not install Geyser: {error:#}"))?;
                }
                if commit_cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(
                        "Loader creation was cancelled; the staging folder was removed."
                            .to_string(),
                    );
                }
                let config = prepared.commit().map_err(|error| format!("{error:#}"))?;
                let mut guard = slot
                    .lock()
                    .map_err(|_| "the creation result was lost".to_string())?;
                *guard = Some(config);
                progress(1.0, "Server folder ready");
                Ok(())
            }),
        );
        self.new.pending = Some(PendingNewServer {
            label: label.clone(),
            flavor,
            progress,
            cancel,
            staged: true,
        });
        self.pending_auto_start = auto_start.then_some(created_id);
        self.new.open = true;
        self.ctx.request_repaint();
    }

    /// Stages a direct fork, proxy, or BuildTools server. The target folder is
    /// untouched until the download/build, preset and optional Geyser plugin
    /// have all succeeded in the sibling staging folder.
    pub(crate) fn start_software_create(
        &mut self,
        name: &str,
        target: PathBuf,
        port: u16,
        created_dir: bool,
    ) {
        if self.new.pending.is_some() {
            return;
        }
        let flavor = self.new.server_type;
        let game = if flavor.is_proxy() {
            self.new.proxy_version.trim().to_string()
        } else {
            self.new.version.trim().to_string()
        };
        if game.is_empty() {
            self.toast("Choose a version first.", true);
            return;
        }
        if flavor.is_buildtools() && !software::git_available() {
            self.toast(
                "Spigot and Bukkit are compiled by BuildTools, which needs Git on PATH. Install Git and try again; no server folder was created.",
                true,
            );
            return;
        }
        let java = if flavor.is_buildtools() {
            match self.available_installer_java(flavor, &game) {
                Some(java) => Some(java),
                None => {
                    self.toast(
                        format!(
                            "{} needs {} for Minecraft {game}. Install that Java runtime in the dialog first; no server folder was created.",
                            flavor.label(),
                            Self::installer_java_requirement(flavor, &game)
                        ),
                        true,
                    );
                    return;
                }
            }
        } else {
            None
        };
        let mut cfg = ServerConfig::new(name, target.clone());
        cfg.version = game.clone();
        cfg.software = flavor.software().to_string();
        // BuildTools/installer Java is temporary. The server itself uses a
        // runtime copied into its own folder on first Start.
        cfg.java_path.clear();
        cfg.memory_max_mb = self.new.ram;
        cfg.memory_min_mb = (self.new.ram / 2).max(512);
        cfg.tunnel_enabled = self.new.invite_friends;
        cfg.tunnel_provider = self.new.invite_provider;
        cfg.playit_tunnel = self.new.invite_playit_tunnel;
        cfg.tunnel_fallback = self.new.invite_fallback;
        cfg.geyser = self.new.geyser && software::geyser_compatible(flavor);
        cfg.playit_bedrock =
            self.new.invite_playit_bedrock && cfg.playit_tunnel != PlayitTunnel::RawUdp;
        cfg.bedrock_port = self.new.bedrock_port;
        if flavor.is_proxy() {
            cfg.server_args.clear();
        }
        let accept_eula = self.new.accept_eula;
        let preset = self.new.preset;
        let auto_start = self.new.start_after_create;
        let players = self.new.players;
        let motd = if self.new.motd.trim().is_empty() {
            presets::suggested_motd(name)
        } else {
            self.new.motd.trim().to_string()
        };
        let world = if self.new.world.trim().is_empty() {
            presets::suggested_world(name)
        } else {
            self.new.world.trim().to_string()
        };
        let import_world = self.new.import_world.clone();
        let whitelist_player = self
            .new
            .whitelist
            .then(|| self.new.whitelist_player.trim().to_string());
        let geyser = (self.new.geyser && software::geyser_compatible(flavor))
            .then_some(self.new.bedrock_port);
        let geyser_game = if self.new.version.trim().is_empty() {
            self.releases.first().cloned().unwrap_or_default()
        } else {
            self.new.version.trim().to_string()
        };
        let experimental = self.new.experimental;
        let sources = self.software_sources.clone();
        let cache = self.buildtools_cache.clone();
        let runner = self.buildtools_runner.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let created_id = cfg.id.clone();
        let slot = Arc::new(Mutex::new(None));
        let finish_slot = slot.clone();
        let worker_cancel = cancel.clone();
        let label = if import_world.is_some() {
            format!(
                "Importing the world as a {} {} server",
                flavor.label(),
                game
            )
        } else {
            format!("Creating {} {} server", flavor.label(), game)
        };
        let progress = self.spawn_job(
            label.clone(),
            None,
            Some(target),
            JobKind::SoftwareCreate {
                flavor,
                config: finish_slot,
                cancel: cancel.clone(),
                created_dir,
            },
            Box::new(move |progress| {
                let prepared = software::prepare(
                    flavor,
                    &game,
                    &cfg.dir,
                    port,
                    &motd,
                    players,
                    cfg.clone(),
                    java,
                    &sources,
                    &cache,
                    experimental,
                    &worker_cancel,
                    runner.as_ref(),
                    progress,
                )
                .map_err(|error| format!("{error:#}"))?;
                if !flavor.is_proxy() && !flavor.is_native_binary() {
                    if accept_eula {
                        minecraft::accept_eula(prepared.path())
                            .map_err(|error| format!("could not write eula.txt: {error:#}"))?;
                    }
                    if let Some(preset) = preset {
                        presets::apply_to_dir(prepared.path(), preset).map_err(|error| {
                            format!("could not apply the {} preset: {error:#}", preset.label())
                        })?;
                    }
                    let imported = import_world.as_ref().is_some();
                    let world = Self::copy_imported_world(
                        prepared.path(),
                        import_world.as_ref(),
                        &world,
                        progress,
                        0.86,
                        0.05,
                    )?;
                    presets::apply_identity(prepared.path(), port, players, &motd, &world)
                        .map_err(|error| format!("could not write server defaults: {error:#}"))?;
                    if imported {
                        Self::finish_imported_world(
                            prepared.path(),
                            &world,
                            whitelist_player.as_deref(),
                        )?;
                    }
                }
                if let Some(bedrock_port) = geyser {
                    software::install_geyser(
                        prepared.path(),
                        flavor,
                        &geyser_game,
                        bedrock_port,
                        &sources,
                        &worker_cancel,
                        progress,
                    )
                    .map_err(|error| format!("could not install Geyser: {error:#}"))?;
                }
                if worker_cancel.load(Ordering::SeqCst) {
                    return Err(
                        "Server creation was cancelled; the staging folder was removed."
                            .to_string(),
                    );
                }
                let config = prepared.commit().map_err(|error| format!("{error:#}"))?;
                let mut guard = slot
                    .lock()
                    .map_err(|_| "the creation result was lost".to_string())?;
                *guard = Some(config);
                progress(1.0, "Server folder ready");
                Ok(())
            }),
        );
        self.new.pending = Some(PendingNewServer {
            label,
            flavor,
            progress,
            cancel,
            staged: true,
        });
        self.pending_auto_start = auto_start.then_some(created_id);
        self.new.open = true;
        self.ctx.request_repaint();
    }

    /// One-click Vanilla/Paper creation. Everything failure-prone (folder,
    /// settings, jar, optional Geyser) happens in the worker with real step
    /// labels; the config is registered only after all of it succeeded. The
    /// dialog therefore keeps its progress/error surface until the outcome is
    /// known instead of closing and leaving a background download unaccounted
    /// for.
    pub(crate) fn start_direct_create(&mut self, request: DirectCreateRequest) {
        if self.new.pending.is_some() {
            self.new_server_failure(
                "A server creation is already running. Wait for it to finish, then try again.",
            );
            return;
        }
        let DirectCreateRequest {
            config,
            entry,
            paper,
            geyser_port,
            experimental,
            accept_eula,
            preset,
            port,
            players,
            motd,
            world,
            import_world,
            whitelist_player,
            auto_start,
        } = request;
        let id = config.id.clone();
        let version = config.version.clone();
        let dir = config.dir.clone();
        let flavor = if paper {
            ServerFlavor::Paper
        } else {
            ServerFlavor::Vanilla
        };
        let label = if import_world.is_some() {
            format!("Importing the world as a Paper {version} server")
        } else if paper {
            format!("Creating Paper {version} server")
        } else {
            format!("Creating Minecraft {version} server")
        };
        let sources = self.software_sources.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let slot = Arc::new(Mutex::new(None));
        let finish_slot = slot.clone();
        let cleanup_error = Arc::new(Mutex::new(None));
        let worker_cleanup = cleanup_error.clone();
        let work_dir = dir.clone();
        let progress = self.spawn_job(
            label.clone(),
            None,
            Some(dir.clone()),
            JobKind::DirectCreate {
                config: finish_slot.clone(),
                cancel: cancel.clone(),
                cleanup_error: cleanup_error.clone(),
            },
            Box::new(move |progress| {
                // The dialog does not touch the disk; this worker owns the
                // folder lifecycle. Measuring existence and occupancy here is
                // race-free and cannot freeze the frame before progress shows.
                let existed = work_dir.exists();
                if existed {
                    match fs::read_dir(&work_dir) {
                        Ok(mut entries) => {
                            if entries.next().is_some() {
                                return Err(format!(
                                    "the folder {} already has files in it. Choose an empty \
                                     folder or a new folder name, then press Create server again.",
                                    work_dir.display()
                                ));
                            }
                        }
                        Err(error) => {
                            return Err(format!(
                                "could not check the folder {}: {error}",
                                work_dir.display()
                            ));
                        }
                    }
                }
                let mut folder = CreateFolderGuard::new(work_dir.clone(), existed, worker_cleanup);
                progress(0.02, "Creating the server folder");
                fs::create_dir_all(&work_dir)
                    .map_err(|error| crate::platform::write_error(&work_dir, &error))?;
                if worker_cancel.load(Ordering::SeqCst) {
                    return Err("Server creation was cancelled; nothing was added.".to_string());
                }

                progress(0.08, "Writing the server settings");
                if accept_eula {
                    minecraft::accept_eula(&work_dir)
                        .map_err(|error| format!("could not write eula.txt: {error:#}"))?;
                }
                if let Some(preset) = preset {
                    presets::apply_to_dir(&work_dir, preset).map_err(|error| {
                        format!("could not apply the {} preset: {error:#}", preset.label())
                    })?;
                }
                let imported = import_world.as_ref().is_some();
                let world = Self::copy_imported_world(
                    &work_dir,
                    import_world.as_ref(),
                    &world,
                    progress,
                    0.08,
                    0.06,
                )?;
                presets::apply_identity(&work_dir, port, players, &motd, &world)
                    .map_err(|error| format!("could not write server.properties: {error:#}"))?;
                if imported {
                    Self::finish_imported_world(&work_dir, &world, whitelist_player.as_deref())?;
                }
                if worker_cancel.load(Ordering::SeqCst) {
                    return Err("Server creation was cancelled; nothing was added.".to_string());
                }

                let jar = work_dir.join("server.jar");
                progress(
                    0.15,
                    if paper {
                        "Downloading the Paper server jar"
                    } else {
                        "Downloading the Minecraft server jar"
                    },
                );
                if paper {
                    let artifact = software::fetch_artifact(
                        ServerFlavor::Paper,
                        &version,
                        &sources,
                        experimental,
                    )
                    .map_err(|error| format!("{error:#}"))?;
                    software::download_artifact(
                        &artifact,
                        &jar,
                        worker_cancel.as_ref(),
                        &mut |fraction, note| progress(0.15 + fraction * 0.72, note),
                    )
                    .map_err(|error| format!("{error:#}"))?;
                } else {
                    let entry = entry.ok_or_else(|| {
                        format!("Minecraft {version} is not in Mojang's version list")
                    })?;
                    minecraft::download_server_to_cancellable(
                        &entry,
                        &jar,
                        Some(worker_cancel.as_ref()),
                        &mut |fraction, note| progress(0.15 + fraction * 0.72, note),
                    )
                    .map_err(|error| format!("{error:#}"))?;
                }
                if worker_cancel.load(Ordering::SeqCst) {
                    return Err("Server creation was cancelled; nothing was added.".to_string());
                }

                if let Some(bedrock_port) = geyser_port {
                    progress(0.90, "Installing the Geyser plugin");
                    software::install_geyser(
                        &work_dir,
                        flavor,
                        &version,
                        bedrock_port,
                        &sources,
                        &worker_cancel,
                        &mut |fraction, note| progress(0.90 + fraction * 0.08, note),
                    )
                    .map_err(|error| format!("could not install Geyser: {error:#}"))?;
                }
                if worker_cancel.load(Ordering::SeqCst) {
                    return Err("Server creation was cancelled; nothing was added.".to_string());
                }

                progress(0.99, "Saving the server");
                let mut guard = finish_slot
                    .lock()
                    .map_err(|_| "the creation result was lost".to_string())?;
                *guard = Some(CreatedServer {
                    config,
                    created_dir: !existed,
                });
                // Commit only once the result is stored: if anything below
                // failed, the guard would still remove this attempt's folder.
                folder.commit();
                progress(1.0, "Server folder ready");
                Ok(())
            }),
        );
        self.new.pending = Some(PendingNewServer {
            label: label.clone(),
            flavor,
            progress,
            cancel,
            staged: false,
        });
        self.new.error = None;
        self.new.open = true;
        self.pending_auto_start = auto_start.then_some(id);
        self.ctx.request_repaint();
    }

    /// Creates a server on a chosen node through the node protocol. The node
    /// prepares the folder and downloads the jar with progress; the server is
    /// registered only after the node reports success.
    pub(crate) fn start_remote_provision(&mut self, plan: crate::wizard::Plan) {
        if self.new.pending.is_some() {
            let message =
                "A server creation is already running. Wait for it to finish, then try again.";
            self.wizard.error = Some(message.to_string());
            self.new_server_failure(message);
            return;
        }
        if let Err(error) = self.require_node_manager() {
            self.wizard.error = Some(error);
            return;
        }
        let node_id = plan.node_id.trim().to_string();
        let local_target = node_id.is_empty()
            || node_id == node::LOCAL_NODE_ID
            || node_id == self.node_identity.id;
        let node = match self.node_client_for_id(&node_id) {
            Ok(node) => node,
            Err(error) => {
                self.wizard.error = Some(error);
                return;
            }
        };
        let id = crate::model::new_id();
        let software = plan.software;
        let version = plan.version.clone();
        let dir = plan.dir.clone();
        let name = plan.name.clone();
        let request = node::ProvisionRequest {
            server_id: id.clone(),
            name: name.clone(),
            dir: dir.clone(),
            software,
            version: version.clone(),
            port: plan.port,
            memory_mb: plan.ram_mb,
            players: plan.players,
            motd: presets::suggested_motd(&name),
            accept_eula: true,
        };
        let node_label = if local_target {
            "the local node".to_string()
        } else {
            self.nodes
                .find(&node_id)
                .map(|record| record.name.clone())
                .unwrap_or_else(|| node_id.clone())
        };
        let label = format!(
            "Creating {} {} server on {}",
            software.label(),
            version,
            node_label
        );
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let slot = Arc::new(Mutex::new(None));
        let finish_slot = slot.clone();
        let progress = self.spawn_job(
            label.clone(),
            None,
            Some(dir),
            JobKind::Provision {
                config: finish_slot.clone(),
                cancel: cancel.clone(),
            },
            Box::new(move |progress| {
                let result =
                    node.provision(request, worker_cancel.as_ref(), &mut |fraction, message| {
                        progress(fraction, message);
                    })?;
                let mut cfg = ServerConfig::new(&name, result.dir.clone());
                cfg.id = id.clone();
                cfg.node_id = if local_target {
                    String::new()
                } else {
                    node_id.clone()
                };
                cfg.version = result.version.clone();
                cfg.software = result.software.software().to_string();
                cfg.jar = result.jar.clone();
                cfg.memory_max_mb = result.memory_mb;
                cfg.memory_min_mb = (result.memory_mb / 2).max(512);
                let mut guard = finish_slot
                    .lock()
                    .map_err(|_| "the creation result was lost".to_string())?;
                *guard = Some(cfg);
                progress(1.0, "Server folder ready");
                Ok(())
            }),
        );
        self.new.pending = Some(PendingNewServer {
            label,
            flavor: software,
            progress,
            cancel,
            staged: false,
        });
        self.new.error = None;
        self.new.open = true;
        self.pending_auto_start = None;
        self.ctx.request_repaint();
    }

    fn poll_async(&mut self) {
        self.join.check.poll();
        self.sync_join_check();

        if let Some(result) = self.firewall.take() {
            let pending = self.firewall_pending_start.take();
            let pending_java = self.firewall_pending_java.take();
            match result {
                Ok(code) => {
                    self.firewall_helper_exit = Some(code);
                    if let (Some(id), Some(java)) = (&pending, pending_java) {
                        self.remember_firewall_java(id, &java);
                    }
                    self.toast("Java is allowed through Windows Firewall.", false);
                    if let Some(id) = pending {
                        self.start_server_with_firewall(&id, false);
                    }
                }
                Err(err) => {
                    // Starting now would trigger the very Windows prompt the
                    // approval was meant to prevent. Let the user choose again.
                    self.firewall_helper_exit = None;
                    self.toast(err, true);
                }
            }
        }

        if !self.java.running() {
            if let Some(result) = self.java.take() {
                match result {
                    Ok(mut list) => {
                        list.sort_by_key(|install| std::cmp::Reverse(install.major().unwrap_or(0)));
                        self.java_list = list;
                        self.refresh_java_runtimes();
                    }
                    Err(err) => self.toast(format!("Java scan failed: {err}"), true),
                }
            }
        }

        if !self.versions.running() {
            if let Some(result) = self.versions.take() {
                match result {
                    Ok(list) => {
                        self.releases = list
                            .iter()
                            .filter(|v| v.kind == "release")
                            .map(|v| v.id.clone())
                            .take(400)
                            .collect();
                        if let Some(first) = self.releases.first() {
                            if self.new.version.is_empty() {
                                self.new.version = first.clone();
                            }
                        }
                        self.version_list = list;
                        self.versions_error = None;
                    }
                    Err(err) => {
                        self.versions_error = Some(err.clone());
                        self.toast(format!("Version list failed: {err}"), true);
                    }
                }
            }
        }

        if !self.source_versions.running() {
            if let Some(result) = self.source_versions.take() {
                let request = self.source_versions_request.take();
                if request.is_some() && request == self.source_versions_key {
                    match result {
                        Ok(catalog) => {
                            if let Some(flavor) = request {
                                self.source_versions_cache.insert(flavor, catalog.clone());
                            }
                            self.source_versions_list = catalog.stable;
                            self.source_experimental_list = catalog.experimental;
                            self.source_versions_error = None;
                        }
                        Err(error) => {
                            self.source_versions_list.clear();
                            self.source_experimental_list.clear();
                            self.source_versions_error = Some(error);
                        }
                    }
                }
            }
        }

        if !self.migration_versions.running() {
            if let Some(result) = self.migration_versions.take() {
                let request = self.migration_versions_request.take();
                if let Some(software) = request {
                    if self.migration_versions_key == Some(software) {
                        match result {
                            Ok(versions) => {
                                self.migration_versions_cache
                                    .insert(software, versions.clone());
                                if self.migration.software == software {
                                    self.migration.versions = versions;
                                    self.migration.versions_error = None;
                                    self.pick_migration_version();
                                }
                            }
                            Err(error) => {
                                if self.migration.software == software {
                                    self.migration.versions.clear();
                                    self.migration.versions_error = Some(format!(
                                        "Could not load {} versions: {error}. Check your internet connection, then press Retry.",
                                        software.label()
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }

        if !self.loader_async.running() {
            if let Some(result) = self.loader_async.take() {
                let request = self.loader_request.take();
                if request.is_some() && request == self.loader_key {
                    match result {
                        Ok(mut catalog) => {
                            if self.new.loader_version.is_empty()
                                || !catalog
                                    .versions
                                    .iter()
                                    .any(|version| version.id == self.new.loader_version)
                            {
                                self.new.loader_version = catalog
                                    .versions
                                    .first()
                                    .map(|version| version.id.clone())
                                    .unwrap_or_default();
                            }
                            // The format shown in the dialog is the live label;
                            // the id remains what the installer receives.
                            for version in &mut catalog.versions {
                                if version.label.trim().is_empty() {
                                    version.label = version.id.clone();
                                }
                            }
                            self.loader_catalog = catalog;
                            self.loader_error = None;
                        }
                        Err(error) => {
                            self.loader_catalog = LoaderCatalog {
                                versions: Vec::new(),
                                installer: String::new(),
                                installer_url: String::new(),
                            };
                            self.loader_error = Some(error.clone());
                            self.new.loader_version.clear();
                            self.toast(format!("Loader list failed: {error}"), true);
                        }
                    }
                }
            }
        }
    }

    /// Registers a fully prepared server. The folder is already committed by
    /// the worker; if the server list cannot be persisted, that folder is
    /// rolled back and the dialog keeps a full explanation, so the user never
    /// gets a server that silently disappears on the next launch.
    fn complete_created_server(
        &mut self,
        config: ServerConfig,
        flavor_label: &str,
        created_dir: bool,
    ) {
        self.new.pending = None;
        self.initial_retry = None;
        let dir = config.dir.clone();
        let online_mode = self.new.online_mode;
        let apply_whitelist = self.new.apply_whitelist || self.new.whitelist;
        let apply_pro = self.new.apply_pro_mode;
        let open_settings = self.open_settings_after_create;
        self.open_settings_after_create = false;
        if let Err(error) = self.try_add_server_config(config.clone()) {
            let reset = reset_created_folder(&dir, !created_dir);
            let removal = create_rollback_note(&dir, created_dir, reset);
            let message = format!(
                "The server was prepared in {} but Crafthost could not save its server \
                 list in {}: {error}\n\n{removal} Check that this location is writable \
                 (antivirus or a read-only Windows profile can block it), then create the \
                 server again.",
                dir.display(),
                crate::model::data_dir().display()
            );
            self.new.open = true;
            self.pending_auto_start = None;
            self.new.error = Some(message.clone());
            // The banner must keep the folder/cleanup facts after the dialog
            // closes, not only the config error.
            self.toast(message, true);
            return;
        }
        let imported_world = self.new.import_world.clone();
        let whitelist_player = self
            .new
            .whitelist
            .then(|| self.new.whitelist_player.trim().to_string());
        if online_mode.is_some() || apply_whitelist {
            let mut props = Properties::load(&config.dir);
            if let Some(online) = online_mode {
                props.set_bool("online-mode", online);
            }
            if apply_whitelist {
                props.set_bool("white-list", true);
            }
            let _ = props.save(&config.dir);
        }
        if apply_pro {
            if let Some(stored) = self.cfg.find_mut(&config.id) {
                stored.pro_mode = true;
                self.cfg.save();
            }
        }
        self.selected = Some(config.id.clone());
        self.show_server_list = false;
        self.load_server(&config.id);
        self.tab = if open_settings {
            Tab::Settings
        } else {
            Tab::Console
        };
        let mrpack = self.new.mrpack_path.clone();
        self.new = NewServerForm::default();
        self.action_error = None;
        if let Some(source) = imported_world {
            let level = Properties::load(&config.dir).level_name();
            let destination = config.dir.join(&level);
            let summary = format!(
                "Imported world from {} to {}. The original world was not changed.",
                source.source_text(),
                destination.display()
            );
            self.runtime(&config.id)
                .shared
                .push(LogKind::System, summary.clone());
            self.toast(summary, false);
            if let Some(player) = whitelist_player {
                self.runtime(&config.id).shared.push(
                    LogKind::System,
                    format!("Whitelist enabled and {player} was added."),
                );
            }
        } else {
            self.toast(
                if open_settings {
                    format!(
                        "Created {} ({}). Server settings are open. Press Start when you are ready.",
                        config.name, flavor_label
                    )
                } else {
                    format!("Created {} ({flavor_label})", config.name)
                },
                false,
            );
        }
        let auto = self.pending_auto_start.as_deref() == Some(config.id.as_str());
        self.pending_auto_start = None;
        if let Some(archive) = mrpack {
            // Install the pack before any automatic start so the server runs
            // with its mods and overrides in place.
            if auto {
                self.pending_auto_start = Some(config.id.clone());
            }
            self.start_local_modpack_install(&config.id, &archive);
        } else if auto {
            // Start owns Java reuse/copy/download.
            self.start_server(&config.id);
        }
    }

    /// Installs a picked local `.mrpack` into an existing server. Existing
    /// files are reported before anything is written; a backup is written
    /// before the first pack file is placed.
    pub fn start_local_modpack_install(&mut self, server_id: &str, archive: &Path) {
        let Some(cfg) = self.cfg.find(server_id).cloned() else {
            self.pending_auto_start = None;
            return;
        };
        let node = match self.node_for_server(server_id) {
            Ok(node) => node,
            Err(error) => {
                self.pending_auto_start = None;
                self.toast(error, true);
                return;
            }
        };
        let backup_request = self.content_install_backup_request(&cfg);
        let server_dir = cfg.dir.clone();
        let archive = archive.to_path_buf();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let result = Arc::new(Mutex::new(None));
        let worker_result = result.clone();
        let label = format!("Installing modpack into {}", cfg.name);
        self.spawn_job(
            label,
            Some(server_id.to_string()),
            Some(cfg.dir.clone()),
            JobKind::LocalModpack {
                server_id: server_id.to_string(),
                archive: archive.clone(),
                result,
                cancel,
            },
            Box::new(move |progress| {
                progress(0.01, "Checking modpack files against the server folder");
                let conflicts = crate::mrpack::conflicts(&archive, &server_dir)?;
                if !conflicts.is_empty() {
                    let list = conflicts
                        .iter()
                        .map(|path| format!("- {path}"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    return Err(format!(
                        "The modpack was not installed because these files already exist in the server folder:\n{list}\n\nNo files were changed. Remove or rename these files, then install the modpack again."
                    ));
                }
                progress(0.03, "Writing automatic backup");
                node.create_backup(backup_request).map_err(|error| {
                    format!(
                        "Install stopped before any file was placed: the automatic backup failed: {error}"
                    )
                })?;
                if worker_cancel.load(Ordering::Relaxed) {
                    return Err("Modpack install was cancelled before any file was placed.".to_string());
                }
                progress(0.08, "Installing modpack files");
                let mut download = |url: &str, target: &Path| -> Result<(), String> {
                    if !crate::mrpack::is_allowed_download_url(url) {
                        return Err(
                            "the modpack returned a download address that is not secure".to_string(),
                        );
                    }
                    minecraft::download_to_limited_cancellable(
                        url,
                        target,
                        Some(content_install::MAX_INSTALL_BYTES),
                        &worker_cancel,
                        &mut |_, _| {},
                    )
                    .map_err(|error| format!("{error:#}"))
                };
                // Mod/plugin conflicts were checked above. Config overrides
                // such as server.properties may replace the freshly created
                // defaults; the backup keeps the previous state.
                let installed = crate::mrpack::install_mrpack(
                    &archive,
                    &server_dir,
                    true,
                    &worker_cancel,
                    &mut |fraction, note| progress(0.08 + fraction * 0.90, note),
                    &mut download,
                )?;
                progress(0.99, "Saving the modpack result");
                if let Ok(mut slot) = worker_result.lock() {
                    *slot = Some(installed.clone());
                }
                progress(
                    1.0,
                    &format!("Installed {} {}", installed.name, installed.version_id),
                );
                Ok(())
            }),
        );
    }

    /// Registers a server the node already prepared. The panel must not touch
    /// the server folder on its own disk: the folder lives on the node.
    fn complete_provisioned_server(&mut self, config: ServerConfig, flavor_label: &str) {
        self.new.pending = None;
        self.initial_retry = None;
        self.open_settings_after_create = false;
        let dir = config.dir.clone();
        if let Err(error) = self.try_add_server_config(config.clone()) {
            let message = format!(
                "The server was prepared on the node at {} but Crafthost could not save its \
                 server list in {}: {error}. The folder remains on the node; remove it there \
                 or fix the server list and create the server again.",
                dir.display(),
                crate::model::data_dir().display()
            );
            self.new.open = true;
            self.pending_auto_start = None;
            self.new.error = Some(message.clone());
            self.toast(message, true);
            return;
        }
        self.selected = Some(config.id.clone());
        self.show_server_list = false;
        self.load_server(&config.id);
        self.tab = Tab::Console;
        self.new = NewServerForm::default();
        self.action_error = None;
        self.pending_auto_start = None;
        self.toast(
            format!("Created {} ({flavor_label}) on its node", config.name),
            false,
        );
    }

    /// The worker reported success but produced no config. That is a bug, not a
    /// user mistake; keep the form and say so instead of failing silently.
    fn created_server_lost(&mut self, label: &str) {
        self.new.pending = None;
        self.new.open = true;
        self.pending_auto_start = None;
        let message = format!(
            "{label} creation finished without a server configuration. Nothing was added \
             to your server list. Press Create server to try again; if this repeats, the \
             folder may be blocked by another program."
        );
        self.new.error = Some(message.clone());
        self.toast(message, true);
    }

    fn poll_jobs(&mut self) {
        for index in 0..self.jobs.len() {
            if self.jobs[index].finished {
                continue;
            }
            let (done, error, message) = {
                let guard = match self.jobs[index].progress.lock() {
                    Ok(g) => g,
                    Err(_) => continue,
                };
                (guard.done, guard.error.clone(), guard.message.clone())
            };
            if !done {
                continue;
            }
            self.jobs[index].finished = true;
            let label = self.jobs[index].label.clone();
            let kind = self.jobs[index].kind.clone();
            match error {
                Some(mut err) => {
                    let mut cancelled_create = false;
                    let mut cancelled_cleanup_error = false;
                    let mut create_error: Option<String> = None;
                    let cancelled_migration = matches!(&kind, JobKind::Migration { .. })
                        && err.starts_with("Switch cancelled");
                    if let JobKind::Restore { archive_name, .. } = &kind {
                        if err.starts_with("background job panicked") {
                            err.push_str(
                                ". The restore may have stopped mid-swap; if the world is \
                                 missing, look for a .crafthost-restore-old-* folder in the \
                                 server folder.",
                            );
                        }
                        self.restore_failures.push(RestoreFailure {
                            archive: archive_name.clone(),
                            detail: err.clone(),
                        });
                    }
                    if let JobKind::Backup {
                        server_id,
                        automatic: true,
                        ..
                    } = &kind
                    {
                        self.record_backup_failure(server_id, &err);
                    }
                    if let JobKind::Backup {
                        server_id,
                        resume_saves,
                        ..
                    } = &kind
                    {
                        let name = self
                            .cfg
                            .find(server_id)
                            .map(|cfg| cfg.name.clone())
                            .unwrap_or_else(|| server_id.clone());
                        crate::applog::info(&format!("Backup failed for {name}: {err}"));
                        if *resume_saves {
                            self.resume_world_saves(server_id);
                        }
                    }
                    if let JobKind::Restore {
                        server_id,
                        archive_name,
                    } = &kind
                    {
                        let name = self
                            .cfg
                            .find(server_id)
                            .map(|cfg| cfg.name.clone())
                            .unwrap_or_else(|| server_id.clone());
                        crate::applog::info(&format!(
                            "Restore of {archive_name} failed for {name}: {err}"
                        ));
                    }
                    if let JobKind::DirectCreate { cleanup_error, .. } = &kind {
                        if let Some(note) = cleanup_error.lock().ok().and_then(|slot| slot.clone())
                        {
                            // Do not claim the folder was removed when a locked
                            // jar or antivirus left files behind.
                            err.push_str(&format!(
                                "\n\nThe files this attempt added could not be fully removed: \
                                 {note}. Delete the remaining files from the server folder before \
                                 retrying."
                            ));
                        }
                    }
                    if matches!(
                        &kind,
                        JobKind::LoaderCreate { .. }
                            | JobKind::SoftwareCreate { .. }
                            | JobKind::DirectCreate { .. }
                            | JobKind::Provision { .. }
                    ) {
                        // The worker removed anything it had prepared. Keep the
                        // completed form and show the reason in the dialog, not
                        // only in a five-second toast.
                        self.new.pending = None;
                        self.new.open = true;
                        self.pending_auto_start = None;
                        if err.contains("cancelled") {
                            cancelled_create = true;
                            let mut message = "Server creation was cancelled. Nothing was added \
                                               to your server list. Press Create server to start \
                                               again."
                                .to_string();
                            if let Some((_, note)) =
                                err.split_once("\n\nThe files this attempt added")
                            {
                                cancelled_cleanup_error = true;
                                message.push_str("\n\nThe files this attempt added");
                                message.push_str(note);
                            }
                            self.new.error = Some(message);
                        } else {
                            self.new.error = Some(format!(
                                "{label} failed.\n\n{err}\n\nNothing was added to your server \
                                 list. Check the selected version, the folder path and your \
                                 internet connection, then press Create server again."
                            ));
                        }
                        // A clean cancel is informational. If cleanup failed,
                        // the user must see the remaining files in the banner
                        // too, not just in the form.
                        create_error = if cancelled_create && !cancelled_cleanup_error {
                            None
                        } else {
                            self.new.error.clone()
                        };
                    }
                    if let JobKind::ServerDownload {
                        server_id,
                        initial: true,
                        created_dir,
                        ..
                    } = &kind
                    {
                        let server_id = server_id.clone();
                        let folder = self.cfg.find(&server_id).map(|cfg| cfg.dir.clone());
                        self.cfg.servers.retain(|server| server.id != server_id);
                        self.cfg.save();
                        self.server_ui.remove(&server_id);
                        self.runtimes.remove(&server_id);
                        if self.selected.as_deref() == Some(server_id.as_str()) {
                            self.selected =
                                self.cfg.servers.first().map(|server| server.id.clone());
                        }
                        if let Some(folder) = folder {
                            let shared = self.cfg.servers.iter().any(|server| server.dir == folder);
                            if !shared {
                                if *created_dir {
                                    let _ = std::fs::remove_dir_all(&folder);
                                } else {
                                    // The user picked an existing empty folder. Keep
                                    // the folder itself, but remove everything this
                                    // failed attempt added (jar, plugins, configs).
                                    if let Ok(entries) = std::fs::read_dir(&folder) {
                                        for entry in entries.flatten() {
                                            let path = entry.path();
                                            if path.is_dir() {
                                                let _ = std::fs::remove_dir_all(path);
                                            } else {
                                                let _ = std::fs::remove_file(path);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if self.new.open {
                            // Another New Server form is already open. Never
                            // overwrite what the user has typed there with an
                            // older failed attempt.
                            self.initial_retry = None;
                        } else {
                            self.new = self.initial_retry.take().unwrap_or_default();
                            self.new.open = true;
                            self.initial_retry = None;
                            err.push_str(
                                " No server was created; the incomplete server was removed.",
                            );
                            // Keep the full explanation in the dialog. The
                            // toast alone is short-lived and truncated.
                            self.new.error = Some(format!(
                                "{err}\n\nCheck your internet connection and that the \
                                 folder is writable, then press Create server again."
                            ));
                            create_error = self.new.error.clone();
                        }
                        if !err.contains("No server was created") {
                            err.push_str(
                                " No server was created; the incomplete server was removed.",
                            );
                        }
                    }
                    if matches!(&kind, JobKind::ServerDownload { .. }) {
                        self.pending_auto_start = None;
                    }
                    if let JobKind::LocalModpack { server_id, .. } = &kind {
                        if self.pending_auto_start.as_deref() == Some(server_id.as_str()) {
                            self.pending_auto_start = None;
                        }
                    }
                    if matches!(&kind, JobKind::Java { .. }) {
                        self.java_setup.error = Some(err.clone());
                        self.java_setup.done = false;
                        self.java_setup.open = true;
                        self.pending_java_start = None;
                        self.pending_java_start_ask_firewall = false;
                    }
                    if let JobKind::InstallFile {
                        server_id,
                        relative,
                        source,
                    } = &kind
                    {
                        // A copy can fail after the form closed. Reopen it with
                        // the same source and folder so the specific error can
                        // be retried without retyping the path.
                        if let Some(state) = self.server_ui.get_mut(server_id) {
                            state.files.install_open = true;
                            state.files.install_source = source.to_string_lossy().into_owned();
                            state.files.install_destination =
                                if relative.parent() == Some(Path::new("mods")) {
                                    files::InstallDestination::Mods
                                } else {
                                    files::InstallDestination::Plugins
                                };
                            state.files.install_replace = None;
                        }
                    }
                    if let Some(message) = create_error {
                        // The banner must carry the same path-and-next-step
                        // explanation as the dialog, not just the raw error.
                        self.toast(message, true);
                    } else if cancelled_create {
                        self.toast(
                            format!("{label}: creation cancelled; nothing was added."),
                            false,
                        );
                    } else if cancelled_migration {
                        self.toast(err, false);
                    } else {
                        let advice = match &kind {
                            JobKind::ServerDownload { initial: true, .. } => {
                                "\n\nCheck your internet connection and that the folder is \
                                 writable, then press Create server again."
                            }
                            JobKind::ServerDownload { .. } => {
                                "\n\nCheck your internet connection and any antivirus or \
                                 firewall blocking Crafthost, confirm the chosen version, then \
                                 press Download again."
                            }
                            JobKind::Migration { .. } => {
                                "\n\nCheck that the server is stopped and your internet \
                                 connection works, then try the migration again."
                            }
                            _ => "",
                        };
                        self.toast(format!("{label} failed: {err}{advice}"), true);
                    }
                }
                None => match kind {
                    JobKind::Restore {
                        server_id,
                        archive_name,
                        ..
                    } => {
                        let detail = if message.trim().is_empty() {
                            "backup".to_string()
                        } else {
                            message
                        };
                        self.toast(format!("Restored {detail} from {archive_name}."), false);
                        self.load_server(&server_id);
                        // The restore keeps the replaced world as a new archive.
                        self.refresh_backups(&server_id);
                    }
                    JobKind::ServerDownload {
                        server_id,
                        version,
                        software,
                        ..
                    } => {
                        self.initial_retry = None;
                        self.toast(format!("{label} - done."), false);
                        self.remember_download(&server_id, &version, &software);
                        if let Some(state) = self.server_ui.get_mut(&server_id) {
                            state.required_java = None;
                        }
                        // Do not reload properties here: that would discard
                        // unsaved edits in the properties editor.
                        let _ = self.runtime(&server_id);
                        if self.pending_auto_start.as_deref() == Some(server_id.as_str()) {
                            self.pending_auto_start = None;
                            // Start owns Java resolution now: it reuses/copies a
                            // verified runtime or starts the one managed
                            // download, then launches after it is ready.
                            self.start_server(&server_id);
                        }
                    }
                    JobKind::InstallFile {
                        server_id,
                        relative,
                        ..
                    } => {
                        let name = relative
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let folder = relative
                            .parent()
                            .map(files::display_relative)
                            .unwrap_or_default();
                        self.toast(format!("Installed {name} into {folder}."), false);
                        if let Some(state) = self.server_ui.get_mut(&server_id) {
                            state.files.relative =
                                relative.parent().map(Path::to_path_buf).unwrap_or_default();
                            state.files.reload_requested = true;
                            // The form that started this job was closed before
                            // the job began. Do not close a different form the
                            // user opened while the install was running.
                        }
                    }
                    JobKind::ContentInstall {
                        server_id,
                        relative,
                        record,
                        record_path,
                        ..
                    } => {
                        let folder = relative
                            .parent()
                            .map(files::display_relative)
                            .unwrap_or_default();
                        let saved =
                            content_install::record_install(&record_path, (*record).clone());
                        if record.kind == InstallContentKind::Modpacks {
                            match saved {
                                Ok(()) => self.toast(
                                    format!(
                                        "Installed the server part of {} from Modrinth. Client-only files were skipped.",
                                        record.title
                                    ),
                                    false,
                                ),
                                Err(error) => self.toast(
                                    format!(
                                        "Installed {}'s server part, but its source record could not be saved: {error}",
                                        record.title
                                    ),
                                    true,
                                ),
                            }
                        } else {
                            match saved {
                                Ok(()) => self.toast(
                                    format!(
                                        "Installed {} from Modrinth into {folder}.",
                                        record.title
                                    ),
                                    false,
                                ),
                                Err(error) => self.toast(
                                    format!(
                                        "Installed {} into {folder}, but its source record could not be saved: {error}",
                                        record.title
                                    ),
                                    true,
                                ),
                            }
                        }
                        if let Some(state) = self.server_ui.get_mut(&server_id) {
                            if record.kind != InstallContentKind::Modpacks {
                                state.files.relative =
                                    relative.parent().map(Path::to_path_buf).unwrap_or_default();
                            }
                            state.files.reload_requested = true;
                            state.catalog.browse.records_loaded = false;
                            state.catalog.browse.packs_loaded = false;
                            state.catalog.browse.invalidate_installed_rows();
                        }
                    }
                    JobKind::CatalogInstall {
                        server_id,
                        relatives,
                        project,
                        ..
                    } => {
                        let folder = relatives
                            .first()
                            .and_then(|relative| relative.parent())
                            .map(files::display_relative)
                            .unwrap_or_default();
                        let extra = relatives.len().saturating_sub(1);
                        let note = if extra == 0 {
                            format!("Installed {project} from Modrinth into {folder}.")
                        } else {
                            format!(
                                "Installed {project} and {extra} required file(s) from Modrinth into {folder}."
                            )
                        };
                        self.toast(note, false);
                        if let Some(state) = self.server_ui.get_mut(&server_id) {
                            if let Some(relative) = relatives.first() {
                                state.files.relative =
                                    relative.parent().map(Path::to_path_buf).unwrap_or_default();
                            }
                            state.files.reload_requested = true;
                            state.catalog.installed_scanned = false;
                        }
                    }
                    JobKind::LocalModpack {
                        server_id, result, ..
                    } => {
                        let installed = result.lock().ok().and_then(|slot| slot.clone());
                        if let Some(installed) = installed {
                            let files = installed.installed_files;
                            let overrides = installed.installed_overrides;
                            let skipped = installed.skipped_client_only;
                            self.toast(
                                format!(
                                    "Installed {} {} into the server: {files} modpack file(s), {overrides} override(s), {skipped} client-only file(s) skipped. A backup was saved first.",
                                    installed.name, installed.version_id
                                ),
                                false,
                            );
                        } else {
                            self.toast("Installed the modpack files.", false);
                        }
                        if let Some(state) = self.server_ui.get_mut(&server_id) {
                            state.files.reload_requested = true;
                            state.files.was_busy = false;
                            state.catalog.installed_scanned = false;
                            state.catalog.browse.records_loaded = false;
                            state.catalog.browse.packs_loaded = false;
                            state.catalog.browse.invalidate_installed_rows();
                        }
                        self.refresh_backups(&server_id);
                        if self.pending_auto_start.as_deref() == Some(server_id.as_str()) {
                            self.pending_auto_start = None;
                            self.start_server(&server_id);
                        }
                    }
                    JobKind::SoftwareCreate {
                        flavor,
                        config,
                        created_dir,
                        ..
                    } => {
                        let config = config.lock().ok().and_then(|slot| slot.clone());
                        match config {
                            Some(config) => {
                                self.complete_created_server(config, flavor.label(), created_dir)
                            }
                            None => self.created_server_lost(flavor.label()),
                        }
                    }
                    JobKind::LoaderCreate {
                        flavor,
                        config,
                        created_dir,
                        ..
                    } => {
                        let config = config.lock().ok().and_then(|slot| slot.clone());
                        match config {
                            Some(config) => {
                                self.complete_created_server(config, flavor.label(), created_dir)
                            }
                            None => self.created_server_lost(flavor.label()),
                        }
                    }
                    JobKind::DirectCreate { config, .. } => {
                        let outcome = config.lock().ok().and_then(|mut slot| slot.take());
                        match outcome {
                            Some(CreatedServer {
                                config,
                                created_dir,
                            }) => {
                                let software = config.software.clone();
                                self.complete_created_server(config, &software, created_dir);
                            }
                            None => self.created_server_lost("The server"),
                        }
                    }
                    JobKind::Provision { config, .. } => {
                        let config = config.lock().ok().and_then(|mut slot| slot.take());
                        match config {
                            Some(config) => {
                                let software = config.software.clone();
                                self.complete_provisioned_server(config, &software);
                            }
                            None => self.created_server_lost("The server"),
                        }
                    }
                    JobKind::Java { result, .. } => {
                        let installed = result.lock().ok().and_then(|slot| slot.clone());
                        if let Some(path) = installed.clone() {
                            let path_text = path.to_string_lossy().to_string();
                            let version = self
                                .node
                                .inspect_java(
                                    path.parent()
                                        .and_then(Path::parent)
                                        .unwrap_or(Path::new("")),
                                    None,
                                )
                                .map(|info| info.manifest.major.to_string())
                                .or_else(|| minecraft::java_version(&path_text));
                            if !self
                                .java_list
                                .iter()
                                .any(|java| java.path.eq_ignore_ascii_case(&path_text))
                            {
                                self.java_list.push(JavaInstall {
                                    path: path_text.clone(),
                                    version,
                                });
                                self.java_list.sort_by(|a, b| {
                                    b.major().unwrap_or(0).cmp(&a.major().unwrap_or(0))
                                });
                            }
                            // A download targeted at a server also places the
                            // verified copy in that folder. Adopt it so Settings
                            // and the next Start point at the server-local exe.
                            if let Some(id) = self.java_setup.server_id.clone() {
                                if self.cfg.find(&id).is_some() {
                                    self.adopt_java_path(&id, &path_text);
                                }
                            }
                        }
                        if installed.is_some() {
                            // A cleanup report from before this install can say the
                            // shared cache is empty while this runtime now fills it.
                            self.java_cleanup.report = None;
                            java_cleanup::clear_report();
                        }
                        self.java_setup.done = installed.is_some();
                        self.java_setup.installed = installed;
                        self.toast(format!("{label} - done."), false);
                        // Refresh both server-folder runtimes and the one shared
                        // cache entry that was downloaded for this major.
                        let servers = self.cfg.servers.clone();
                        let node = Arc::clone(&self.node);
                        self.java.spawn(move || Ok(node.scan_java(&servers)));
                        // Start requested this runtime and is waiting for it.
                        let target = self.java_setup.server_id.clone();
                        if self.pending_java_start.as_deref() == target.as_deref()
                            && self.java_setup.installed.is_some()
                        {
                            let ask_firewall = self.pending_java_start_ask_firewall;
                            self.pending_java_start = None;
                            self.pending_java_start_ask_firewall = false;
                            self.java_setup.open = false;
                            if let Some(id) = target {
                                if self.cfg.find(&id).is_some() {
                                    self.start_server_with_firewall(&id, ask_firewall);
                                }
                            }
                        }
                    }
                    JobKind::Migration {
                        server_id,
                        version,
                        software,
                        jar,
                        report: report_slot,
                        ..
                    } => {
                        let report = report_slot
                            .lock()
                            .ok()
                            .and_then(|mut slot| slot.take())
                            .or_else(|| {
                                migration::load_report(&migration::report_path(
                                    &crate::model::data_dir(),
                                    &server_id,
                                ))
                            });
                        let (target_jar, target_launch_args) = report
                            .as_ref()
                            .map(|report| {
                                (report.target_jar.clone(), report.target_launch_args.clone())
                            })
                            .unwrap_or((jar.clone(), String::new()));
                        // A switch started before the user switched to Pro may
                        // already have changed files. Do not also adopt its
                        // jar/launch into the saved config or the Pro draft.
                        let pro = self.pro_mode_in_effect(&server_id);
                        if !pro {
                            if let Some(cfg) = self.cfg.find_mut(&server_id) {
                                cfg.version = version.clone();
                                cfg.adopt_launch(
                                    target_jar.clone(),
                                    target_launch_args.clone(),
                                    software.clone(),
                                );
                            }
                            if let Some(draft) = self
                                .server_ui
                                .get_mut(&server_id)
                                .and_then(|state| state.draft.as_mut())
                            {
                                draft.version = version.clone();
                                draft.adopt_launch(
                                    target_jar.clone(),
                                    target_launch_args.clone(),
                                    software.clone(),
                                );
                            }
                            if let Err(error) = self.cfg.try_save() {
                                self.toast(
                                    format!(
                                        "The switch finished, but the updated server list \
                                         could not be saved: {error}. Check that {} is writable.",
                                        crate::model::data_dir().display()
                                    ),
                                    true,
                                );
                            }
                        }
                        if let Some(state) = self.server_ui.get_mut(&server_id) {
                            state.required_java = None;
                        }
                        self.switch_report = report;
                        self.switch_report_server = Some(server_id.clone());
                        self.switch_report_error = if self.switch_report.is_none() {
                            Some(
                                "The switch finished, but its saved report could not be read."
                                    .to_string(),
                            )
                        } else {
                            None
                        };
                        self.show_switch_report = true;
                        if pro {
                            self.toast(
                                format!(
                                    "Switch to Minecraft {version} finished on disk, but Pro mode kept the saved jar and launch. Review the folder before starting."
                                ),
                                true,
                            );
                        } else {
                            self.toast(
                                format!("Switched to Minecraft {version} ({software}) - {message}"),
                                false,
                            );
                        }
                        self.refresh_backups(&server_id);
                    }
                    JobKind::Multiworld {
                        server_id, worlds, ..
                    } => {
                        self.queue_multiworld(&server_id, &worlds);
                    }
                    JobKind::Backup {
                        server_id,
                        automatic,
                        resume_saves,
                        outcome,
                    } => {
                        let outcome = outcome.lock().ok().and_then(|slot| slot.clone());
                        let cleanup_failed = outcome
                            .as_ref()
                            .and_then(|outcome| outcome.cleanup_error.as_ref())
                            .is_some();
                        if automatic {
                            if let Some(outcome) = &outcome {
                                self.record_backup_outcome(&server_id, outcome);
                            }
                        }
                        let pending = self
                            .pending_task_backups
                            .remove(&server_id)
                            .unwrap_or_default();
                        for (task_id, manual) in pending {
                            let task_outcome = match &outcome {
                                Some(result) if result.cleanup_error.is_some() => {
                                    schedule::RunOutcome::Warning
                                }
                                Some(_) => schedule::RunOutcome::Success,
                                None => schedule::RunOutcome::Failed,
                            };
                            let task_detail = if message.trim().is_empty() {
                                "Backup finished".to_string()
                            } else {
                                message.clone()
                            };
                            self.record_task_run(
                                &server_id,
                                task_id,
                                task_outcome,
                                task_detail,
                                manual,
                            );
                        }
                        let detail = if message.trim().is_empty() {
                            "done".to_string()
                        } else {
                            message
                        };
                        self.toast(format!("{label} - {detail}"), cleanup_failed);
                        if resume_saves {
                            self.resume_world_saves(&server_id);
                        }
                        self.refresh_backups(&server_id);
                    }
                },
            }
        }
        self.jobs.retain(|job| !job.finished);
    }

    /// Start the automatic cleanup when this app version has not completed it
    /// yet. The latest Minecraft release is fetched in the background so the
    /// one cache entry a new server needs can be kept. If the catalog cannot
    /// be fetched, cleanup still runs and keeps every cache entry.
    fn java_job_active(&self) -> bool {
        self.jobs
            .iter()
            .any(|job| !job.finished && matches!(&job.kind, JobKind::Java { .. }))
    }

    fn maybe_start_java_cleanup(&mut self) {
        if !self.java_cleanup.is_pending() || self.java_cleanup.is_running() {
            return;
        }
        if self.java_job_active() {
            self.ctx.request_repaint_after(Duration::from_millis(250));
            return;
        }
        if self.releases.is_empty() && self.version_list.is_empty() && !self.versions_attempted {
            self.ensure_versions();
            self.ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        if self.versions.running() {
            self.ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        // An attempted catalog with no releases (offline or empty) still lets
        // cleanup run. It then keeps every shared cache entry because the next
        // server's Java cannot be determined.
        let automatic = self.java_cleanup.pending_auto;
        self.start_java_cleanup(automatic);
    }

    /// The manual "Clean up now" action. It uses the same scan and the same
    /// saved report as the automatic run. If the Minecraft catalog is not
    /// loaded yet, wait for it so the next-server cache exception is accurate.
    pub fn start_manual_java_cleanup(&mut self) {
        if self.java_cleanup.is_running() || self.java_cleanup.pending_manual {
            return;
        }
        if self.java_job_active() {
            self.toast(
                "Wait for the current Java install to finish before cleaning up.",
                false,
            );
            return;
        }
        if self.java_cleanup.pending_auto {
            self.toast(
                "Java cleanup will run as soon as the latest Minecraft version is known.",
                false,
            );
            return;
        }
        if self.releases.is_empty()
            && (self.versions.running()
                || (!self.versions_attempted && self.version_list.is_empty()))
        {
            self.java_cleanup.pending_manual = true;
            self.ensure_versions();
            self.ctx.request_repaint_after(Duration::from_millis(100));
            self.toast(
                "Loading the latest Minecraft version before Java cleanup.",
                false,
            );
            return;
        }
        // If no release is known here, the catalog was attempted and produced
        // none. Run anyway; the report says every shared cache entry was kept.
        self.start_java_cleanup(false);
    }

    fn start_java_cleanup(&mut self, automatic: bool) {
        self.java_cleanup.pending_auto = false;
        self.java_cleanup.pending_manual = false;
        let next_minecraft = self.releases.first().cloned();
        let next_java = next_minecraft
            .as_deref()
            .map(loader::required_java_for_game);
        let servers: Vec<java_cleanup::CleanupServer> = self
            .cfg
            .servers
            .iter()
            .map(|server| java_cleanup::CleanupServer {
                name: server.name.clone(),
                dir: server.dir.clone(),
                java_path: server.java_path.clone(),
                minecraft_version: server.version.clone(),
                running: self.live_status_of(&server.id).is_active(),
            })
            .collect();
        let cache_dir = java_runtime::shared_cache_dir();
        let node = Arc::clone(&self.node);
        let request = CleanupJavaRequest {
            servers,
            cache_dir,
            next_minecraft,
            next_java,
            automatic,
        };
        self.java_cleanup
            .running
            .spawn(move || node.cleanup_java(request));
        self.ctx.request_repaint();
    }

    fn poll_java_cleanup(&mut self) {
        if self.java_cleanup.is_running() {
            self.ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        let Some(result) = self.java_cleanup.running.take() else {
            return;
        };
        match result {
            Ok(report) => {
                let summary = if report.removed_count() == 0 {
                    format!(
                        "Java cleanup found nothing to remove. {} Java cop{} kept.",
                        report.kept_count(),
                        if report.kept_count() == 1 { "y" } else { "ies" }
                    )
                } else {
                    format!(
                        "Java cleanup freed {} and removed {} cop{}. {} kept.",
                        java_cleanup::human_bytes(report.freed_bytes),
                        report.removed_count(),
                        if report.removed_count() == 1 {
                            "y"
                        } else {
                            "ies"
                        },
                        report.kept_count()
                    )
                };
                let summary =
                    if report.skipped_count() > 0 {
                        format!(
                        "{summary} {} cop{} skipped (locked or in use); see the Java cleanup log.",
                        report.skipped_count(),
                        if report.skipped_count() == 1 { "y" } else { "ies" }
                    )
                    } else {
                        summary
                    };
                let save_error = java_cleanup::save_report(&report).err();
                self.java_cleanup.report = Some(report);
                self.cfg.java_cleanup_version = crate::version::VERSION.to_string();
                self.cfg.save();
                self.refresh_java_runtimes();
                let servers = self.cfg.servers.clone();
                let node = Arc::clone(&self.node);
                self.java.spawn(move || Ok(node.scan_java(&servers)));
                self.toast(summary, false);
                if let Some(error) = save_error {
                    self.toast(
                        format!("Java cleanup finished, but its log could not be saved: {error}"),
                        false,
                    );
                }
                self.ctx.request_repaint();
            }
            Err(error) => {
                self.toast(format!("Java cleanup failed: {error}"), true);
            }
        }
    }

    /// Adopts servers that were added or removed outside this window. The
    /// watcher thread delivered the parsed file and already asked for this
    /// frame; only the list and its schedules come from the file.
    fn poll_external_config(&mut self) {
        let Some(config) = self.config_watch.poll() else {
            return;
        };
        let channel_changed = config.update_channel != self.cfg.update_channel;
        let theme_changed = config.color_scheme != self.cfg.color_scheme
            || config.disabled_auto_themes != self.cfg.disabled_auto_themes
            || config.auto_themes != self.cfg.auto_themes;
        if !channel_changed
            && !theme_changed
            && self.cfg.servers == config.servers
            && self.cfg.schedules == config.schedules
        {
            return;
        }
        let previous = std::mem::take(&mut self.cfg.servers);
        let added: Vec<String> = config
            .servers
            .iter()
            .filter(|new| !previous.iter().any(|old| old.id == new.id))
            .map(|new| new.id.clone())
            .collect();
        let removed: Vec<String> = previous
            .iter()
            .filter(|old| !config.servers.iter().any(|new| new.id == old.id))
            .map(|old| old.id.clone())
            .collect();
        self.cfg.servers = config.servers;
        self.cfg.schedules = config.schedules;
        for id in added {
            self.load_server(&id);
        }
        for id in removed {
            let running = self
                .runtimes
                .get(&id)
                .is_some_and(|runtime| runtime.status().is_active());
            if !running {
                self.runtimes.remove(&id);
                self.server_ui.remove(&id);
            }
        }
        if self
            .selected
            .as_ref()
            .is_some_and(|id| self.cfg.find(id).is_none())
        {
            self.selected = self.cfg.servers.first().map(|server| server.id.clone());
        }
        if theme_changed {
            // The web panel changed the appearance. Take the saved choice over;
            // the frame loop paints the effective theme on the next frame.
            self.cfg.color_scheme = config.color_scheme;
            self.cfg.disabled_auto_themes = config.disabled_auto_themes.clone();
            self.cfg.auto_themes = config.auto_themes;
            self.theme_applied = false;
        }
        if channel_changed {
            // Another window (the web panel) switched the update channel. Follow
            // it and check the new feed at once; the servers above are already
            // adopted, so saving the channel cannot undo them.
            self.cfg.update_channel = config.update_channel;
            if let Some(channel) = config.update_channel {
                self.set_update_channel(channel);
            }
        }
        self.ctx.request_repaint();
    }

    /// Pumps backgrounds and runtime snapshots without drawing a frame. The
    /// CLI uses this so an operation follows the exact same job and runtime
    /// paths as the desktop app.
    pub fn cli_poll(&mut self) {
        for runtime in self.runtimes.values_mut() {
            runtime.refresh();
        }
        self.poll_async();
        self.poll_jobs();
    }

    /// Opens a terminal with this app folder first on PATH. The shell runs
    /// `crafthost tui`, so the button works even if the global PATH is stale.
    pub fn open_cli_terminal(&mut self) {
        if let Err(error) = (self.cli_opener)() {
            self.toast(error, true);
        }
    }

    /// Runs the remembered start mode when the chooser is switched off. An
    /// empty value means Desktop servers, which is already the normal view.
    pub fn apply_remembered_start_mode(&mut self) {
        match self.cfg.start_mode.as_str() {
            "panel" => self.open_panel(""),
            "cli" => self.open_cli_terminal(),
            _ => {}
        }
    }

    /// Applies one start chooser choice: saves the last used mode, optionally
    /// turns the question off, closes the chooser, and performs the action.
    pub fn choose_start_mode(&mut self, mode: &str, remember: bool) {
        let mode = match mode {
            "panel" => "panel",
            "cli" => "cli",
            _ => "desktop",
        };
        self.cfg.start_mode = mode.to_string();
        if remember {
            self.cfg.ask_on_start = crate::model::AskOnStart(false);
        }
        self.cfg.save();
        self.start_chooser_open = false;
        match mode {
            "panel" => self.open_panel(""),
            "cli" => self.open_cli_terminal(),
            _ => self.show_server_list = true,
        }
    }

    /// Starts the panel service if needed, waits until it answers, then opens
    /// the system browser. A fresh single-use token signs in the current local
    /// account automatically; an already running panel is reused.
    pub fn open_panel(&mut self, next: &str) {
        self.panel_error = None;
        if self.panel_server.is_none() {
            match (self.panel_launcher)() {
                Ok(server) => {
                    if let Err(error) = server.wait_until_ready() {
                        self.panel_error = Some(error.clone());
                        self.toast(error, true);
                        return;
                    }
                    self.panel_server = Some(server);
                }
                Err(error) => {
                    let message = format!("The web panel could not start: {error}");
                    self.panel_error = Some(message.clone());
                    self.toast(message, true);
                    return;
                }
            }
        }
        let base = self
            .panel_server
            .as_ref()
            .map(|server| server.url())
            .unwrap_or_default();
        let next_path = if next.is_empty() { "/" } else { next };
        let mut target = format!("{base}{next_path}");
        // Only the signed-in local account receives an automatic sign-in. A
        // signed-out desktop app opens the normal panel sign-in instead.
        let user_id = self.current_user().map(|user| user.id.clone());
        if let Some(user_id) = user_id {
            if let Ok(token) = (self.panel_token_issuer)(&user_id) {
                target = format!(
                    "{base}/auto-login?token={}&next={}",
                    url_encode(&token),
                    url_encode(next_path)
                );
            }
        }
        if let Err(error) = (self.panel_url_opener)(&target) {
            self.toast(error, true);
        }
    }

    /// Stops the panel service and frees its loopback listener.
    pub fn stop_panel(&mut self) {
        if self.panel_server.take().is_some() {
            self.panel_error = None;
            self.toast("Web panel stopped.", false);
        }
    }

    pub fn panel_running(&self) -> bool {
        self.panel_server.is_some()
    }

    /// Opens the panel on its accounts page. If the panel cannot start, the
    /// built-in desktop Users & access window opens instead.
    pub fn open_accounts(&mut self) {
        self.hub_open = false;
        self.open_panel("/accounts");
        if self.panel_server.is_none() {
            self.open_users();
        }
    }

    /// Updates the idle timer from real input events and schedules a wake-up
    /// when a lock deadline is pending. Background polling continues in `tick`
    /// whether or not the session is locked.
    fn track_idle_activity(&mut self, ctx: &egui::Context) {
        if self.current_user().is_none() {
            self.session_locked = false;
            self.last_activity_at = self.now;
            return;
        }
        if self.session_locked {
            return;
        }
        let active = ctx.input(|i| {
            !i.events.is_empty()
                || i.pointer.any_down()
                || i.pointer.any_click()
                || i.pointer.delta() != egui::Vec2::ZERO
        });
        if active || self.last_activity_at <= 0.0 || self.last_activity_at > self.now {
            self.last_activity_at = self.now;
        }
        self.check_idle_lock();
        if !self.session_locked && self.cfg.idle_lock_minutes > 0 {
            let timeout = f64::from(self.cfg.idle_lock_minutes) * 60.0;
            let remaining = timeout - (self.now - self.last_activity_at);
            if remaining > 0.0 {
                ctx.request_repaint_after(Duration::from_secs_f64(remaining.min(60.0)));
            }
        }
    }

    /// Shows the one-time notice when Linux has to keep secrets in the private
    /// fallback file instead of the desktop keyring.
    pub fn note_secret_fallback(&mut self, location: crate::secret_store::SecretLocation) {
        let Some(text) = location.fallback_notice() else {
            return;
        };
        if self.cfg.secret_fallback_notice_seen || self.secret_notice.is_some() {
            return;
        }
        self.secret_notice = Some(text.to_string());
        self.cfg.secret_fallback_notice_seen = true;
        self.cfg.save();
        self.ctx.request_repaint();
    }

    /// Dismisses the secret fallback notice. It stays dismissed for later starts.
    pub fn dismiss_secret_notice(&mut self) {
        self.secret_notice = None;
        self.ctx.request_repaint();
    }

    /// Loads the saved Discord token and starts the local bot when no node is
    /// selected. The token text stays in the platform secret store.
    pub fn load_discord_bot_state(&mut self) {
        let dir = crate::model::data_dir();
        match crate::discord::load_token(&dir) {
            Ok(Some(loaded)) => {
                self.discord_bot.token_present = true;
                self.discord_bot.token_hint = crate::discord::token_hint(&loaded.value);
                self.discord_bot.storage = Some(loaded.location);
                self.discord_bot.error = None;
                self.note_secret_fallback(loaded.location);
            }
            Ok(None) => {
                self.discord_bot.token_present = false;
                self.discord_bot.token_hint.clear();
                self.discord_bot.storage = None;
            }
            Err(error) => {
                self.discord_bot.error = Some(error);
            }
        }
        if let Some(location) = self.playit.secret_location {
            self.note_secret_fallback(location);
        }
        self.discord_bot.handed_to_node = String::new();
        if self.discord_bot.token_present && self.cfg.discord_bot.target_node_id.trim().is_empty() {
            self.start_discord_local_worker();
        }
    }

    /// Starts the Gateway worker for this Crafthost computer. A missing token
    /// or a node target leaves the worker stopped.
    pub fn start_discord_local_worker(&mut self) {
        self.stop_discord_worker();
        if !self.cfg.discord_bot.target_node_id.trim().is_empty() {
            return;
        }
        let dir = crate::model::data_dir();
        let token = match crate::discord::load_token(&dir) {
            Ok(Some(loaded)) => loaded.value,
            Ok(None) => return,
            Err(error) => {
                self.discord_bot.error = Some(error);
                return;
            }
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        let control = Arc::new(crate::discord::ChannelControl::new(sender));
        let worker = crate::discord::BotWorker::start(
            token,
            crate::discord::active_content(),
            control,
            &self.discord_bot.gateway_url,
            &self.discord_bot.api_base,
        );
        self.discord_bot.status = worker.status();
        self.discord_bot.worker = Some(worker);
        self.discord_bot.control_rx = Some(receiver);
        self.discord_bot.error = None;
    }

    pub fn stop_discord_worker(&mut self) {
        if let Some(mut worker) = self.discord_bot.worker.take() {
            worker.stop();
        }
        self.discord_bot.control_rx = None;
        self.discord_bot.status = crate::discord::BotStatus::Offline;
    }

    /// Polls the Gateway status and answers bot control requests with the same
    /// server actions as the window.
    pub fn poll_discord_bot(&mut self) {
        if let Some(worker) = &self.discord_bot.worker {
            let status = worker.status();
            if status != self.discord_bot.status {
                self.discord_bot.status = status;
            }
        }
        let mut requests = Vec::new();
        if let Some(receiver) = &self.discord_bot.control_rx {
            while let Ok(request) = receiver.try_recv() {
                requests.push(request);
            }
        }
        for request in requests {
            let reply =
                self.discord_action_reply(&request.action, request.allowed_control, &request.actor);
            let _ = request.reply.send(reply);
        }
    }

    fn discord_action_reply(
        &mut self,
        action: &crate::discord::BotAction,
        allowed_control: bool,
        actor: &str,
    ) -> String {
        use crate::discord::BotAction;
        if action.wants_control() && !allowed_control {
            return "You need the Manage Server permission to start or stop a server.".to_string();
        }
        match action {
            BotAction::Status { server } => {
                let servers = match self.discord_resolve_servers(server.as_deref()) {
                    Ok(servers) => servers,
                    Err(error) => return error,
                };
                if servers.is_empty() {
                    return "There are no Minecraft servers in Crafthost yet.".to_string();
                }
                let mut lines = Vec::new();
                for cfg in &servers {
                    lines.push(self.discord_status_line(cfg));
                }
                lines.join("\n")
            }
            BotAction::Address { server } => {
                let servers = match self.discord_resolve_servers(server.as_deref()) {
                    Ok(servers) => servers,
                    Err(error) => return error,
                };
                let mut lines = Vec::new();
                for cfg in &servers {
                    match self.tunnel_address(&cfg.id) {
                        Some(address) => lines.push(format!("{}: {address}", cfg.name)),
                        None => lines.push(format!(
                            "{}: no public invite address is active. Turn on the invite tunnel in Crafthost.",
                            cfg.name
                        )),
                    }
                }
                if lines.is_empty() {
                    "There are no Minecraft servers in Crafthost yet.".to_string()
                } else {
                    lines.join("\n")
                }
            }
            BotAction::Start { server } => {
                let Some(cfg) = self.discord_one_server(server.as_deref()) else {
                    return match self.discord_resolve_servers(server.as_deref()) {
                        Err(error) => error,
                        _ => "Choose a server: /start server:<name>".to_string(),
                    };
                };
                if !self.can_control_server(&cfg.id) {
                    return format!("{} cannot be started with this account.", cfg.name);
                }
                if self.status_of(&cfg.id).is_active() {
                    return format!(
                        "{} is already {}.",
                        cfg.name,
                        self.status_of(&cfg.id).label()
                    );
                }
                self.log_audit(
                    audit::action::SERVER_START,
                    cfg.name.clone(),
                    format!("Start requested from Discord by {actor}"),
                );
                self.start_server(&cfg.id);
                let status = self.status_of(&cfg.id).label();
                format!(
                    "Start requested for {}. Current status: {status}.",
                    cfg.name
                )
            }
            BotAction::Stop { server } => {
                let Some(cfg) = self.discord_one_server(server.as_deref()) else {
                    return match self.discord_resolve_servers(server.as_deref()) {
                        Err(error) => error,
                        _ => "Choose a server: /stop server:<name>".to_string(),
                    };
                };
                if !self.can_control_server(&cfg.id) {
                    return format!("{} cannot be stopped with this account.", cfg.name);
                }
                if !self.status_of(&cfg.id).is_active() {
                    return format!("{} is already offline.", cfg.name);
                }
                self.log_audit(
                    audit::action::SERVER_STOP,
                    cfg.name.clone(),
                    format!("Stop requested from Discord by {actor}"),
                );
                self.stop_server(&cfg.id);
                format!(
                    "Stop requested for {}. Current status: {}.",
                    cfg.name,
                    self.status_of(&cfg.id).label()
                )
            }
        }
    }

    fn discord_resolve_servers(
        &self,
        wanted: Option<&str>,
    ) -> Result<Vec<crate::model::ServerConfig>, String> {
        if let Some(wanted) = wanted.map(str::trim).filter(|name| !name.is_empty()) {
            let found = self
                .cfg
                .servers
                .iter()
                .find(|cfg| {
                    cfg.id.eq_ignore_ascii_case(wanted) || cfg.name.eq_ignore_ascii_case(wanted)
                })
                .cloned()
                .ok_or_else(|| format!("No server named \"{wanted}\" was found in Crafthost."))?;
            Ok(vec![found])
        } else {
            Ok(self.cfg.servers.clone())
        }
    }

    fn discord_one_server(&self, wanted: Option<&str>) -> Option<crate::model::ServerConfig> {
        let wanted = wanted?;
        self.discord_resolve_servers(Some(wanted))
            .ok()
            .and_then(|servers| servers.into_iter().next())
    }

    fn discord_status_line(&self, cfg: &crate::model::ServerConfig) -> String {
        let status = self.status_of(&cfg.id);
        let mut line = format!("{}: {}", cfg.name, status.label());
        if status.is_active() {
            let view = self.dashboard_view(&cfg.id, true);
            if let Some(players) = view.players_online {
                line.push_str(&format!(", {players} player(s) online"));
            }
            if let Some(address) = self.tunnel_address(&cfg.id) {
                line.push_str(&format!(", {address}"));
            }
        }
        line
    }

    /// Saves a new bot token in the platform secret store and reconnects.
    pub fn discord_save_token(&mut self) {
        let token = self.discord_bot.token_input.trim().to_string();
        let dir = crate::model::data_dir();
        match crate::discord::save_token(&dir, &token) {
            Ok(location) => {
                self.discord_bot.token_present = true;
                self.discord_bot.token_hint = crate::discord::token_hint(&token);
                self.discord_bot.storage = Some(location);
                self.discord_bot.token_input.clear();
                self.discord_bot.error = None;
                self.note_secret_fallback(location);
                self.toast(
                    if location == crate::secret_store::SecretLocation::FileFallback {
                        "Discord bot token saved in a private file that only you can read."
                    } else {
                        "Discord bot token saved in the platform secret store."
                    },
                    false,
                );
                self.apply_discord_target();
            }
            Err(error) => {
                self.discord_bot.error = Some(error);
            }
        }
    }

    /// Removes the saved token and stops the bot or clears the node handoff.
    pub fn discord_remove_token(&mut self) {
        self.stop_discord_worker();
        let dir = crate::model::data_dir();
        if let Err(error) = crate::discord::clear_token(&dir) {
            self.discord_bot.error = Some(error);
            return;
        }
        self.discord_bot.token_present = false;
        self.discord_bot.token_hint.clear();
        self.discord_bot.storage = None;
        self.discord_bot.token_input.clear();
        self.discord_bot.error = None;
        if !self.discord_bot.handed_to_node.is_empty() {
            let node_id = self.discord_bot.handed_to_node.clone();
            self.discord_clear_node_token(&node_id);
        }
        self.discord_bot.handed_to_node.clear();
        self.discord_bot.node_message = None;
        self.toast("Discord bot token removed.", false);
    }

    /// Chooses where the bot runs: this computer or a paired node.
    pub fn discord_select_target(&mut self, node_id: &str) {
        let node_id = node_id.trim();
        if self.cfg.discord_bot.target_node_id.trim() == node_id {
            return;
        }
        let previous = self.discord_bot.handed_to_node.clone();
        self.cfg.discord_bot.target_node_id = node_id.to_string();
        self.cfg.save();
        if !previous.is_empty() && previous != node_id {
            self.discord_clear_node_token(&previous);
        }
        self.apply_discord_target();
    }

    /// Starts the local bot or hands the saved token to the selected node.
    pub fn apply_discord_target(&mut self) {
        let target = self.cfg.discord_bot.target_node_id.trim().to_string();
        self.stop_discord_worker();
        if target.is_empty() {
            self.discord_bot.handed_to_node.clear();
            self.discord_bot.node_message = None;
            if self.discord_bot.token_present {
                self.start_discord_local_worker();
            }
            return;
        }
        if !self.discord_bot.token_present {
            self.discord_bot.node_message = None;
            return;
        }
        let dir = crate::model::data_dir();
        match crate::discord::load_token(&dir) {
            Ok(Some(loaded)) => self.discord_handoff_node(&target, &loaded.value),
            Ok(None) => {}
            Err(error) => self.discord_bot.error = Some(error),
        }
    }

    fn discord_node_client(&self, node_id: &str) -> Result<Arc<dyn Node>, String> {
        let record = self
            .nodes
            .find(node_id)
            .filter(|record| !record.is_disabled())
            .cloned()
            .ok_or_else(|| "The selected node is not enrolled or is disabled.".to_string())?;
        let panel_token = self.panel_token()?;
        let target = node::NodeTarget {
            address: record.address,
            certificate_fingerprint: record.certificate_fingerprint,
        };
        Ok(Arc::new(node::RemoteNode::new(
            record.id,
            Arc::clone(&self.node_health),
            Arc::clone(&self.node_transport),
            target,
            record.token_hash,
            panel_token.as_str().to_string(),
        )))
    }

    /// Hands the saved token and the node's server list to one paired node
    /// over the authenticated pinned-TLS node channel. The node stores the
    /// token in its own platform secret store.
    fn discord_handoff_node(&mut self, node_id: &str, token: &str) {
        let client = match self.discord_node_client(node_id) {
            Ok(client) => client,
            Err(error) => {
                self.discord_bot.error = Some(error);
                return;
            }
        };
        let servers: Vec<ServerConfig> = self
            .cfg
            .servers
            .iter()
            .filter(|cfg| cfg.routing_node_id(&self.node_identity.id) == node_id)
            .cloned()
            .collect();
        let addresses: Vec<(String, String)> = servers
            .iter()
            .filter_map(|cfg| {
                self.tunnel_address(&cfg.id)
                    .map(|address| (cfg.id.clone(), address))
            })
            .collect();
        let request = crate::node::NodeRequest::DiscordBotConfigure {
            token: Some(token.to_string()),
            content: crate::discord::active_content(),
            servers,
            addresses,
        };
        match client.execute(request) {
            Ok(crate::node::NodeReply::Unit) => {
                self.discord_bot.handed_to_node = node_id.to_string();
                let name = self
                    .nodes
                    .find(node_id)
                    .map(|record| record.name.clone())
                    .unwrap_or_else(|| node_id.to_string());
                self.discord_bot.node_message = Some(format!(
                    "Bot token handed to node \"{name}\" and saved in that node's secret store. The node runs the bot for its servers."
                ));
                self.discord_bot.error = None;
            }
            Ok(_) => {
                self.discord_bot.error =
                    Some("The node returned an unexpected reply for the bot setup.".to_string());
            }
            Err(error) => {
                self.discord_bot.error =
                    Some(format!("Could not hand the bot token to the node: {error}"));
            }
        }
    }

    fn discord_clear_node_token(&mut self, node_id: &str) {
        let client = match self.discord_node_client(node_id) {
            Ok(client) => client,
            Err(error) => {
                self.discord_bot.error = Some(error);
                return;
            }
        };
        let request = crate::node::NodeRequest::DiscordBotConfigure {
            token: None,
            content: crate::discord::default_content(),
            servers: Vec::new(),
            addresses: Vec::new(),
        };
        match client.execute(request) {
            Ok(crate::node::NodeReply::Unit) => {
                if self.discord_bot.handed_to_node == node_id {
                    self.discord_bot.handed_to_node.clear();
                }
                self.discord_bot.node_message = None;
            }
            Ok(_) => {
                self.discord_bot.error =
                    Some("The node returned an unexpected reply for the bot removal.".to_string());
            }
            Err(error) => {
                self.discord_bot.error = Some(format!(
                    "Could not clear the bot token on the node: {error}"
                ));
            }
        }
    }

    pub fn tick(&mut self, ctx: &egui::Context) {
        self.now = ctx.input(|i| i.time);
        self.track_idle_activity(ctx);
        // The CLI can create or remove a server at any time. The watcher wakes
        // this frame when the shared config changes, so an idle window does not
        // poll or repaint.
        self.poll_external_config();
        self.maybe_start_java_cleanup();
        self.poll_java_cleanup();
        if let Some(notice) = self.update.notice.take() {
            self.toast(notice, false);
        }
        let background_check_due = !self.update.auto_check_pending
            && !self.update.check.running()
            && self
                .update
                .background_check_at
                .is_some_and(|at| Instant::now() >= at);
        if self.update.auto_check_pending || background_check_due {
            self.check_for_updates(false);
        }
        self.poll_update();
        self.drive_mandatory_update();
        self.poll_feedback();
        self.poll_join_versions();
        self.poll_installed_clients();
        self.poll_nodes_dialog();
        self.poll_node_connect();
        self.poll_discord_bot();
        self.poll_settings_cache();
        if self.join.installed_scan.running() {
            // A background scan has no event handle. Keep frames coming until
            // its result is taken, without blocking or spinning every frame.
            self.ctx.request_repaint_after(Duration::from_millis(250));
        }
        self.poll_join_job();
        self.poll_test_client();
        if !self.schedule_clock_fixed {
            self.schedule_now = schedule::unix_now();
        }

        self.poll_node_health_results();
        self.tick_server_updates();
        let has_remote_nodes = self.nodes.nodes.iter().any(|record| !record.is_disabled());
        let has_remote_servers = self
            .cfg
            .servers
            .iter()
            .any(|cfg| !cfg.is_local_node(&self.node_identity.id));
        if has_remote_nodes {
            self.schedule_node_health_probes();
        }
        if has_remote_servers && !self.node_health_job.running() {
            let due = self
                .remote_poll_at
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(1));
            if due {
                self.remote_poll_at = Some(Instant::now());
                self.refresh_remote_servers_only();
            }
        }
        if self.node_health_job.running() {
            ctx.request_repaint_after(Duration::from_millis(250));
        } else if has_remote_nodes || has_remote_servers {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        for runtime in self.runtimes.values_mut() {
            runtime.refresh();
        }
        let refused_notices: Vec<String> = self
            .runtimes
            .values()
            .filter_map(|runtime| runtime.take_refused_notice())
            .collect();
        for name in refused_notices {
            self.toast(
                format!("{name} tried to join but is not whitelisted. Open Players to add them."),
                false,
            );
        }
        // The heartbeat reports only how many configured servers are in the
        // Running state. Starting, stopping and stopped servers are not counted.
        let running_servers = self
            .cfg
            .servers
            .iter()
            .filter(|cfg| self.status_of(&cfg.id) == Status::Running)
            .count();
        self.heartbeat.set_running_servers(running_servers);
        // A backup pause must never outlive its job. The completion normally
        // resumes saving; this covers a lost completion or a very slow archive.
        let stale_saves: Vec<String> = self
            .server_ui
            .iter()
            .filter(|(_, state)| {
                state
                    .saves_paused
                    .is_some_and(|at| at.elapsed() > Duration::from_secs(600))
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in stale_saves {
            crate::applog::info("Backup: resuming world saving after a long pause");
            self.resume_world_saves(&id);
        }
        self.repair_pending_properties();
        // A tunnel must never outlive the server it publishes. Crash and
        // auto-stop paths do not go through stop_server, so reconcile here.
        let orphaned: Vec<String> = self
            .tunnels
            .keys()
            .filter(|id| !self.status_of(id).is_active())
            .cloned()
            .collect();
        for id in orphaned {
            self.stop_tunnel(&id);
        }
        let playit_orphans: Vec<String> = self
            .playit_servers
            .keys()
            .filter(|id| !self.status_of(id).is_active())
            .cloned()
            .collect();
        for id in playit_orphans {
            self.stop_playit_tunnel(&id);
        }
        let dead: Vec<(String, String)> = self
            .tunnels
            .iter_mut()
            .filter_map(|(id, tunnel)| {
                (!tunnel.is_running()).then(|| {
                    (
                        id.clone(),
                        tunnel
                            .error()
                            .unwrap_or_else(|| "the tunnel stopped unexpectedly".to_string()),
                    )
                })
            })
            .collect();
        for (id, error) in dead {
            self.tunnel_errors.insert(id, error);
        }
        let expiring: Vec<(String, u64)> = self
            .tunnels
            .iter()
            .filter(|(id, _)| !self.pinggy_warned.contains(*id))
            .filter(|(id, _)| {
                self.cfg
                    .find(id)
                    .map(|cfg| cfg.tunnel_provider == TunnelProvider::Pinggy)
                    .unwrap_or(false)
            })
            .filter_map(|(id, tunnel)| {
                tunnel
                    .expiry_warning()
                    .map(|left| (id.clone(), left.as_secs() / 60))
            })
            .collect();
        for (id, minutes) in expiring {
            self.pinggy_warned.insert(id);
            self.toast(
                format!(
                    "Pinggy's free session has about {minutes} minutes left. Crafthost will reconnect automatically and show the new address; players using the old address will need it again."
                ),
                false,
            );
        }
        let reconnect: Vec<String> = self
            .tunnels
            .iter()
            .filter(|(id, tunnel)| {
                self.cfg
                    .find(id)
                    .map(|cfg| cfg.tunnel_provider == TunnelProvider::Pinggy)
                    .unwrap_or(false)
                    && tunnel.needs_reconnect()
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in reconnect {
            // Pinggy's free session is about to die. Replace it now, before
            // players see a dead address, and let the new address publish in
            // the UI like the first connection.
            self.stop_pinggy_tunnel(&id);
            self.start_pinggy_tunnel(&id);
            self.toast(
                "Pinggy's 60-minute free session is about to expire; reconnecting for a new address.",
                false,
            );
        }
        let pending_ids: Vec<String> = self.tunnel_pending.keys().cloned().collect();
        for id in pending_ids {
            let active = self.status_of(&id).is_active();
            let ready = {
                let Some(pending) = self.tunnel_pending.get(&id) else {
                    continue;
                };
                if !active {
                    pending.cancelled.store(true, Ordering::SeqCst);
                }
                pending.result.lock().ok().and_then(|mut slot| slot.take())
            };
            let Some(result) = ready else {
                continue;
            };
            let cancelled = self
                .tunnel_pending
                .remove(&id)
                .map(|pending| pending.cancelled.load(Ordering::SeqCst))
                .unwrap_or(true);
            match result {
                Ok(mut tunnel) if cancelled => tunnel.stop(),
                Ok(tunnel) => {
                    self.tunnel_errors.remove(&id);
                    self.tunnels.insert(id, tunnel);
                }
                Err(error) if cancelled => {
                    let _ = error;
                }
                Err(error) => {
                    self.tunnel_errors.insert(id.clone(), error.clone());
                    self.toast(format!("Could not start the invite tunnel: {error}"), true);
                }
            }
        }
        let playit_pending_ids: Vec<String> = self.playit_pending.keys().cloned().collect();
        for id in playit_pending_ids {
            let active = self.status_of(&id).is_active();
            let ready = {
                let Some(pending) = self.playit_pending.get(&id) else {
                    continue;
                };
                if !active {
                    pending.cancelled.store(true, Ordering::SeqCst);
                }
                pending.result.lock().ok().and_then(|mut slot| slot.take())
            };
            let Some(result) = ready else {
                continue;
            };
            let cancelled = self
                .playit_pending
                .remove(&id)
                .map(|pending| pending.cancelled.load(Ordering::SeqCst))
                .unwrap_or(true);
            match result {
                Ok(tunnels) if cancelled => {
                    // A tunnel created while the server stopped stays on
                    // playit.gg for the next Start; only the agent stops.
                    let _ = tunnels;
                }
                Ok(tunnels) => {
                    self.tunnel_errors.remove(&id);
                    if let Some(warning) = tunnels.warning.clone() {
                        self.toast(warning, true);
                    }
                    self.playit.remember_tunnels(&id, &tunnels);
                    self.playit_servers.insert(id, tunnels);
                }
                Err(error) if cancelled => {
                    let _ = error;
                }
                Err(error) => {
                    let verification = playit::is_verification_error(&error);
                    self.tunnel_errors.insert(id.clone(), error.clone());
                    if verification {
                        // Not fatal: the server is still up, an existing
                        // tunnel still works, and the Join panel offers the
                        // verification page plus Check again without blocking
                        // a Start or Restart.
                        self.playit.check_account_now();
                        self.toast(
                            "playit.gg asks for email verification. Open the verification page, then press Check again in Test join. The server stays running.",
                            false,
                        );
                    } else {
                        self.toast(
                            format!("Could not start the playit.gg tunnel: {error}"),
                            true,
                        );
                    }
                }
            }
            if self.playit_servers.is_empty() && self.playit_pending.is_empty() {
                self.playit.stop_agent();
            }
        }
        // Keep the saved process description current while a relay is known.
        // A reattached server may still be running before its relay starts, so
        // this never erases the last address; it only records a new one.
        for id in self
            .cfg
            .servers
            .iter()
            .map(|cfg| cfg.id.clone())
            .collect::<Vec<_>>()
        {
            if !self.status_of(&id).is_active() {
                continue;
            }
            let address = self
                .tunnels
                .get(&id)
                .and_then(tunnel::Tunnel::public_address)
                .or_else(|| {
                    self.playit_servers
                        .get(&id)
                        .and_then(|tunnels| tunnels.primary.as_ref())
                        .map(|tunnel| tunnel.address.clone())
                });
            if let Some(runtime) = self.runtimes.get(&id) {
                runtime.note_tunnel_address(address);
            }
        }
        if let Some(result) = self.playit.poll_setup() {
            match result {
                Ok(()) => {
                    if let Some(location) = self.playit.secret_location {
                        self.note_secret_fallback(location);
                    }
                    self.toast("playit.gg is linked; invite tunnels are ready.", false);
                    self.playit.probe_account();
                    self.start_waiting_playit_tunnels();
                }
                Err(error) => self.toast(format!("playit.gg setup failed: {error}"), true),
            }
        }
        if self.playit.poll_account() {
            self.ctx.request_repaint();
        }
        self.poll_async();
        self.poll_jobs();
        self.tick_schedules();
        self.flush_pending_commands();
        self.collect_world_results();
        self.poll_pending_join();

        self.toasts.retain(|toast| toast.until > self.now);

        // Crash recovery: schedule a restart, then honour it once the delay passed.
        let snapshot: Vec<(String, bool, bool, bool, Option<f64>)> = self
            .cfg
            .servers
            .iter()
            .map(|cfg| {
                let crashed = self
                    .runtimes
                    .get(&cfg.id)
                    .map(|rt| rt.cache.crashed)
                    .unwrap_or(false);
                let active = self.status_of(&cfg.id).is_active();
                let restart_at = self.server_ui.get(&cfg.id).and_then(|u| u.restart_at);
                // Settings holds an unsaved draft; honour the checkbox the user
                // just unchecked, not only the last saved value.
                let auto_restart = self
                    .server_ui
                    .get(&cfg.id)
                    .and_then(|state| state.draft.as_ref())
                    .map(|draft| draft.auto_restart)
                    .unwrap_or(cfg.auto_restart);
                (cfg.id.clone(), crashed, active, auto_restart, restart_at)
            })
            .collect();

        let mut to_start: Vec<String> = Vec::new();
        let mut crash_notices: Vec<(String, String, bool)> = Vec::new();
        for (id, crashed, active, auto_restart, restart_at) in snapshot {
            if active {
                if let Some(state) = self.server_ui.get_mut(&id) {
                    // A successful launch ends the crash episode.
                    state.auto_restarted = false;
                    state.crash_notified = false;
                    if restart_at.is_some() {
                        // Measure the restart delay from when the server actually
                        // stops; a slow shutdown must not fire the timer later on.
                        state.restart_at = Some(self.now + 6.0);
                    }
                }
                continue;
            }
            if crashed {
                let first_notice = self
                    .server_ui
                    .get(&id)
                    .map(|state| !state.crash_notified)
                    .unwrap_or(true);
                if first_notice {
                    let state = self.server_ui.entry(id.clone()).or_default();
                    state.crash_notified = true;
                    let name = self
                        .cfg
                        .find(&id)
                        .map(|server| server.name.clone())
                        .unwrap_or_else(|| id.clone());
                    crash_notices.push((id.clone(), name, auto_restart));
                }
            }
            if crashed && auto_restart {
                let state = self.server_ui.entry(id.clone()).or_default();
                if !state.auto_restarted {
                    // One automatic attempt per crash episode.
                    state.auto_restarted = true;
                    state.restart_at = Some(self.now + 8.0);
                    continue;
                }
            }
            if let Some(at) = restart_at {
                if self.now >= at {
                    if crashed && !auto_restart {
                        // Automatic restarts were turned off after this plan was made.
                        if let Some(state) = self.server_ui.get_mut(&id) {
                            state.restart_at = None;
                        }
                        continue;
                    }
                    to_start.push(id);
                }
            }
        }
        for (id, name, auto_restart) in crash_notices {
            let detail = if auto_restart {
                format!("{name} stopped unexpectedly. Crafthost starts it again automatically.")
            } else {
                format!(
                    "{name} stopped unexpectedly. Automatic restart is off in the server Settings."
                )
            };
            let key = format!("crash-{id}-{}", self.schedule_now);
            crate::notify::push_config(
                &mut self.cfg,
                self.schedule_now,
                crate::notify::NotificationKind::Crash,
                &id,
                &name,
                &format!("Server crashed: {name}"),
                &detail,
                &key,
            );
        }
        for id in to_start {
            if let Some(state) = self.server_ui.get_mut(&id) {
                state.restart_at = None;
            }
            let was_crashed = self
                .runtimes
                .get(&id)
                .map(|runtime| runtime.cache.crashed)
                .unwrap_or(false);
            if let Some(runtime) = self.runtimes.get_mut(&id) {
                runtime.forget_crash();
            }
            if was_crashed {
                let name = self
                    .cfg
                    .find(&id)
                    .map(|server| server.name.clone())
                    .unwrap_or_else(|| id.clone());
                crate::notify::push_config(
                    &mut self.cfg,
                    self.schedule_now,
                    crate::notify::NotificationKind::Restart,
                    &id,
                    &name,
                    &format!("Server started again automatically: {name}"),
                    "Crafthost restarted the server after an unexpected stop.",
                    &format!("auto-restart-{id}-{}", self.schedule_now),
                );
            }
            self.start_server_with_firewall(&id, false);
        }

        if !self.jobs.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
        if !self.toasts.is_empty()
            || self.join.pending
            || self.java.running()
            || self.update.check.running()
            || self.update.download.is_some()
            || self.firewall.running()
            || self.versions.running()
            || self.join.check.is_running()
            || self
                .tunnels
                .values()
                .any(|tunnel| tunnel.public_address().is_none())
            || !self.tunnel_pending.is_empty()
            || !self.playit_pending.is_empty()
            || self.playit.setup.active
            || self.runtimes.values().any(|rt| rt.status().is_active())
            || self.cfg.servers.iter().any(|cfg| {
                self.status_of(&cfg.id) == Status::Running
                    && self.cfg.schedules.has_active_timer(&cfg.id)
            })
            || self.server_ui.values().any(|state| {
                state.restart_at.is_some()
                    || state
                        .world_commands
                        .iter()
                        .any(|command| command.is_active())
            })
        {
            // Live uptime, pending timed (re)starts and toast expiry must make
            // progress even when the user is not touching the window. A crash
            // without a planned relaunch is already reflected in the cache and
            // must not keep waking the app forever.
            ctx.request_repaint_after(Duration::from_millis(600));
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let installing = self
            .jobs
            .iter()
            .any(|job| matches!(&job.kind, JobKind::Java { .. }) && !job.finished);
        // Offer the release the selected server actually needs (25 when no
        // server says otherwise), so Java 26+ is not sent to a Java 25 button.
        let selected_required = self.selected.clone().and_then(|id| {
            let jar = self.cfg.find(&id)?.jar_path();
            self.required_java_for(&id, &jar)
        });
        let install_offer = selected_required.unwrap_or(25);
        let runtime_count = java_runtime::used_runtime_count(&self.java_runtimes);
        // The title bar owns the brand and window buttons. This content is
        // rendered to their left in the same right-to-left layout.
        if theme::ghost_button(ui, "Crafthost settings").clicked() {
            self.update.settings_open = true;
        }
        let unread = crate::notify::unread_count(&self.cfg);
        let bell = if unread > 0 {
            format!("Notifications ({unread})")
        } else {
            "Notifications".to_string()
        };
        if theme::ghost_button(ui, &bell)
            .on_hover_text("Crashes, failed tasks, node status and server updates")
            .clicked()
        {
            self.notifications_open = true;
        }
        if theme::ghost_button(ui, "Open CLI").clicked() {
            self.open_cli_terminal();
        }
        let scanning = self.java.running() && self.java_list.is_empty();
        if scanning {
            ui.spinner();
            ui.label(
                RichText::new("Scanning for Java...")
                    .size(12.0)
                    .color(theme::muted()),
            );
        } else if let Some(java) = self.java_list.first().cloned() {
            let text = match &java.version {
                Some(v) => format!("Java {v}"),
                None => "Java found".to_string(),
            };
            theme::chip(ui, &text, theme::accent());
            let has_offer = self.java_list.iter().any(|install| {
                install
                    .major()
                    .map(|major| major >= install_offer)
                    .unwrap_or(false)
            });
            if installing {
                ui.spinner();
            } else if !has_offer
                && theme::ghost_button(ui, &format!("Install Java {install_offer}")).clicked()
            {
                self.install_java(install_offer);
            }
        } else {
            if installing {
                ui.spinner();
                ui.label(
                    RichText::new("Installing Java...")
                        .size(12.0)
                        .color(theme::muted()),
                );
            } else if theme::ghost_button(ui, &format!("Install Java {install_offer}")).clicked() {
                self.install_java(install_offer);
            }
            theme::chip(ui, "No Java installed", theme::red());
        }
        if !self.java_runtimes.is_empty() {
            let label = match runtime_count {
                0 => "Runtimes".to_string(),
                1 => "1 runtime".to_string(),
                count => format!("{count} runtimes"),
            };
            if theme::chip_button(ui, &label)
                .on_hover_text(
                    "Show the Java runtimes on this PC. The count is the runtime builds \
                     your servers use, counted once; shared download caches are listed \
                     in the panel.",
                )
                .clicked()
            {
                self.refresh_java_runtimes();
                self.java_runtimes_open = true;
            }
        }
        // The node chip sits left of the runtime chip so the controls keep
        // their even spacing and stay visible at the minimum window width.
        theme::chip(ui, &self.node_identity.name, theme::muted()).on_hover_text(format!(
            "Node {} ({})",
            self.node_identity.name, self.node_identity.id
        ));

        // Transient messages live in the header so they never cover the
        // console input or the action buttons. Errors are shown in full by the
        // persistent action-error banner below the header; repeating a
        // shortened copy here would make the same failure appear twice.
        // The notification bell shares this row with the status toast. On a
        // normal window the toast shrinks a little instead of disappearing; at
        // the minimum width it still drops out before it can hit the brand.
        if ui.available_width() >= 140.0 {
            if let Some(toast) = self.toasts.iter().rev().find(|toast| !toast.error) {
                let width = ui.available_width().min(300.0);
                ui.scope(|ui| {
                    ui.set_max_width(width);
                    ui.add(
                        egui::Label::new(
                            RichText::new(shorten(&toast.text, 96))
                                .size(11.5)
                                .color(theme::accent()),
                        )
                        .truncate(),
                    );
                });
            }
        }
    }

    fn empty_state(&mut self, ui: &mut egui::Ui) {
        crate::ui::winter::paint_background(ui);
        ui.add_space(28.0);
        ui.vertical_centered(|ui| {
            let (tile, _) = ui.allocate_exact_size(egui::vec2(44.0, 44.0), egui::Sense::hover());
            ui.painter().rect_filled(tile, 0, theme::card_color());
            ui.painter().rect_stroke(
                tile,
                0,
                egui::Stroke::new(1.0_f32, theme::line()),
                egui::StrokeKind::Inside,
            );
            crate::ui::title_bar::paint_logo(ui, tile.shrink(12.0));
            ui.add_space(6.0);
            // A painted eyebrow keeps the brand in the title bar the only
            // accessible "CRAFTHOST" label on the empty screen.
            let (eyebrow, _) = ui
                .allocate_exact_size(egui::vec2(ui.available_width(), 14.0), egui::Sense::hover());
            ui.painter().text(
                eyebrow.center(),
                egui::Align2::CENTER_CENTER,
                "CRAFTHOST",
                egui::FontId::proportional(10.0),
                theme::accent(),
            );
            ui.add_space(2.0);
            ui.label(
                RichText::new("No servers yet")
                    .size(20.0)
                    .strong()
                    .color(theme::text_strong()),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Start here:\n\
                     1. Click Create a server.\n\
                     2. Pick a Minecraft version and a folder.\n\
                     3. Click Start. Crafthost downloads Java and the server jar for you.",
                )
                .size(11.5)
                .color(theme::muted()),
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let total = 620.0;
                let pad = (ui.available_width() - total).max(0.0) / 2.0;
                ui.add_space(pad);
                if theme::primary_button(ui, "Create a server").clicked() {
                    self.open_new_server();
                }
                if theme::ghost_button(ui, "Server Assistant").clicked() {
                    self.open_server_assistant();
                }
                if theme::ghost_button(ui, "Import Minecraft world").clicked() {
                    self.open_import_menu();
                }
            });
        });
        ui.add_space(12.0);
        self.partner_promo(ui);
    }

    /// The detailed form. The Server Assistant wraps this flow with a Quick
    /// setup and a Guided setup entry; this form stays available for power
    /// users, proxies and the world-import flow.
    /// Parent folder for new servers: the platform default unless a test set
    /// an explicit scratch folder.
    pub fn default_servers_dir(&self) -> std::path::PathBuf {
        self.default_servers_dir_override
            .clone()
            .unwrap_or_else(crate::platform::default_servers_dir)
    }

    /// Folder for a new server with the given name inside the default parent.
    pub fn suggested_server_dir(&self, name: &str) -> std::path::PathBuf {
        self.default_servers_dir().join(sanitize(name))
    }

    pub fn open_new_server(&mut self) {
        self.new.mrpack_preview = None;
        self.new.mrpack_path = None;
        let base = self.default_servers_dir();
        let requested = if self.new.name.trim().is_empty() {
            "My Minecraft server".to_string()
        } else {
            self.new.name.trim().to_string()
        };
        // The default name must stay usable after the first server exists. A
        // fixed "My Minecraft server" made Create refuse every later server
        // with a duplicate-name or duplicate-folder error.
        let name = self.unique_new_server_name(&base, &requested);
        self.new.name = name.clone();
        self.new.dir = base.join(sanitize(&name)).to_string_lossy().to_string();
        if self.new.version.trim().is_empty() {
            if let Some(latest) = self.releases.first() {
                self.new.version = latest.clone();
            }
        }
        // Pick a port that is free on the machine and not already reserved by a
        // configured server. The dialog still lets the user change it and will
        // name the owning process if the chosen port is busy.
        let reserved: Vec<u16> = self
            .cfg
            .servers
            .iter()
            .map(|server| crate::software::configured_port(&server.dir, &server.software))
            .collect();
        self.open_settings_after_create = false;
        self.new.port = minecraft::choose_free_port(25565, &reserved).unwrap_or(25565);
        self.new.port_checked = None;
        self.new.open = true;
        self.ensure_versions();
    }

    /// A default name and folder that no configured server uses yet. The
    /// desktop and the CLI share config.json, so this also covers a server
    /// created in another terminal.
    fn unique_new_server_name(&self, base: &std::path::Path, preferred: &str) -> String {
        let free = |name: &str| {
            crate::wizard::name_problem(name).is_none()
                && !self
                    .cfg
                    .servers
                    .iter()
                    .any(|server| server.name.trim().eq_ignore_ascii_case(name))
                && crate::wizard::folder_problem(&base.join(sanitize(name)), &self.cfg.servers)
                    .is_none()
        };
        if free(preferred) {
            return preferred.to_string();
        }
        for index in 2..10_000 {
            let candidate = format!("{preferred} {index}");
            if free(&candidate) {
                return candidate;
            }
        }
        preferred.to_string()
    }

    /// The chooser behind "Import Minecraft world". The world list is first;
    /// the server-folder action below is unchanged. The world actions accept a
    /// world folder, a saves folder, or a .zip of either.
    pub fn open_import_menu(&mut self) {
        self.import_menu = true;
        self.start_world_scan();
    }

    pub fn start_world_scan(&mut self) {
        self.world_scan_result.clear();
        self.world_scan_error = None;
        self.world_scan.spawn(|| Ok(world_import::scan_all()));
        self.ctx.request_repaint();
    }

    /// Show a file picker on desktop. On Android this starts the system picker
    /// without blocking and returns None; the result arrives in
    /// `poll_android_pick` on a later frame.
    pub fn pick_file_for(
        &mut self,
        dialog: crate::rfd::FileDialog,
        action: crate::rfd::PickAction,
    ) -> Option<PathBuf> {
        #[cfg(target_os = "android")]
        {
            match crate::rfd::begin_file(dialog, action) {
                Ok(()) => self
                    .ctx
                    .request_repaint_after(std::time::Duration::from_millis(150)),
                Err(error) => self.toast(error, true),
            }
            None
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = action;
            dialog.pick_file()
        }
    }

    /// Show a folder picker on desktop. On Android this starts the system
    /// picker without blocking and returns None.
    pub fn pick_folder_for(
        &mut self,
        dialog: crate::rfd::FileDialog,
        for_new_server: bool,
        action: crate::rfd::PickAction,
    ) -> Option<PathBuf> {
        #[cfg(target_os = "android")]
        {
            let _ = dialog;
            match crate::rfd::begin_folder(for_new_server, action) {
                Ok(()) => self
                    .ctx
                    .request_repaint_after(std::time::Duration::from_millis(150)),
                Err(error) => self.toast(error, true),
            }
            None
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = action;
            if for_new_server {
                dialog.pick_folder_for_new_server()
            } else {
                dialog.pick_folder()
            }
        }
    }

    fn poll_android_pick(&mut self, ctx: &egui::Context) {
        #[cfg(target_os = "android")]
        {
            if crate::rfd::pick_pending() {
                ctx.request_repaint_after(std::time::Duration::from_millis(150));
                if let Some((action, path)) = crate::rfd::take_pick_result() {
                    if let Some(path) = path {
                        self.handle_picked_path(action, path);
                    }
                }
            }
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = ctx;
        }
    }

    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn handle_picked_path(&mut self, action: crate::rfd::PickAction, path: PathBuf) {
        use crate::rfd::PickAction;
        match action {
            PickAction::NewServerFolder => {
                if self.new.open {
                    self.new.dir = path.to_string_lossy().to_string();
                }
            }
            PickAction::ImportServerFolder => self.finish_import_folder(path),
            PickAction::WorldFolder | PickAction::WorldZip => self.accept_world_pick(path),
            PickAction::WizardServerFolder => {
                self.wizard.folder = path.to_string_lossy().to_string();
                self.wizard.folder_auto = false;
            }
            PickAction::WizardWorldFolder | PickAction::WizardWorldZip => {
                self.scan_wizard_world(path);
            }
            PickAction::TestJoinClient => {
                self.cfg.join_client_path = path.display().to_string();
                self.cfg.save();
            }
            PickAction::ServerIcon(id) => self.apply_picked_server_icon(&id, &path),
            PickAction::ProFolder(id) => self.apply_picked_pro_folder(&id, &path),
            PickAction::CustomJar(id) => self.apply_picked_custom_jar(&id, &path),
            PickAction::InstallMoveFolder => {}
            PickAction::ModpackFile => self.prepare_mrpack_file(&path),
        }
    }

    /// Picks an `.mrpack` file and prepares the New Server form from its
    /// loader and Minecraft version. No server folder is changed here.
    pub fn pick_modpack_file(&mut self) {
        let dialog = crate::rfd::FileDialog::new()
            .set_title("Choose a Modrinth modpack")
            .add_filter("Modrinth modpack", &["mrpack"]);
        if let Some(path) = self.pick_file_for(dialog, crate::rfd::PickAction::ModpackFile) {
            self.prepare_mrpack_file(&path);
        }
    }

    /// Reads an `.mrpack` index, detects loader and Minecraft version, and
    /// fills the New Server form so Create installs the matching server. Pack
    /// files themselves are not installed by this preparation step.
    pub fn prepare_mrpack_file(&mut self, path: &std::path::Path) {
        let preview = match crate::mrpack::read_preview(path) {
            Ok(preview) => preview,
            Err(error) => {
                self.toast(format!("Could not import the modpack: {error}"), true);
                return;
            }
        };
        if !self.new.open {
            self.open_new_server();
        }
        let base = self.default_servers_dir();
        let requested = if preview.name.trim().is_empty() {
            "Imported modpack".to_string()
        } else {
            preview.name.trim().to_string()
        };
        let name = self.unique_new_server_name(&base, &requested);
        self.new.name = name.clone();
        self.new.dir = base.join(sanitize(&name)).to_string_lossy().to_string();
        self.new.server_type = preview.target.flavor;
        self.new.version = preview.target.game_version.clone();
        self.reset_loader_choice();
        self.ensure_source_versions();
        self.ensure_loader_versions();
        self.new.loader_version = preview.target.loader_version.clone();
        self.new.mrpack_preview = Some(preview);
        self.new.mrpack_path = Some(path.to_path_buf());
        self.new.error = None;
    }

    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn apply_picked_pro_folder(&mut self, id: &str, folder: &Path) {
        let outcome: Result<String, String> = {
            let Some(state) = self.server_ui.get_mut(id) else {
                return;
            };
            let Some(cfg) = state.draft.as_mut() else {
                return;
            };
            match crate::pro::apply_custom_folder(cfg, folder) {
                Ok(detected) => {
                    let dir = cfg.dir.clone();
                    state.props = minecraft::Properties::load(&dir);
                    Ok(format!(
                        "Pro folder recorded: {} (detected {}). Press Save Pro & runtime to keep it.",
                        dir.display(),
                        detected.software
                    ))
                }
                Err(error) => Err(error),
            }
        };
        match outcome {
            Ok(message) => self.toast(message, false),
            Err(error) => self.toast(error, true),
        }
    }

    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn apply_picked_custom_jar(&mut self, id: &str, jar: &Path) {
        let outcome: Result<String, String> = {
            let Some(state) = self.server_ui.get_mut(id) else {
                return;
            };
            let Some(cfg) = state.draft.as_mut() else {
                return;
            };
            match crate::pro::apply_custom_jar(cfg, jar) {
                Ok(detected) => Ok(format!(
                    "Pro jar recorded: {} (detected {}). Press Save Pro & runtime to keep it.",
                    cfg.jar, detected.software
                )),
                Err(error) => Err(error),
            }
        };
        match outcome {
            Ok(message) => self.toast(message, false),
            Err(error) => self.toast(error, true),
        }
    }

    pub fn pick_world_folder(&mut self) {
        let Some(folder) = self.pick_folder_for(
            crate::rfd::FileDialog::new().set_title("Choose a Minecraft world or saves folder"),
            false,
            crate::rfd::PickAction::WorldFolder,
        ) else {
            return;
        };
        self.accept_world_pick(folder);
    }

    pub fn pick_world_zip(&mut self) {
        let Some(file) = self.pick_file_for(
            crate::rfd::FileDialog::new()
                .set_title("Choose a Minecraft world .zip")
                .add_filter("Minecraft world zip", &["zip"]),
            crate::rfd::PickAction::WorldZip,
        ) else {
            return;
        };
        self.accept_world_pick(file);
    }

    fn accept_world_pick(&mut self, path: PathBuf) {
        match world_import::scan(&path) {
            Ok(mut worlds) if worlds.len() == 1 => {
                let source = worlds.remove(0);
                self.begin_world_import(source);
            }
            Ok(worlds) => {
                self.import_pick = Some(ImportPickUi {
                    path,
                    worlds,
                    selected: 0,
                });
            }
            Err(error) => self.toast(error, true),
        }
    }

    /// Prepares the existing New Server form for a world import. The user
    /// still chooses software, version, port and memory there; the world is
    /// copied when Create server runs.
    pub fn begin_world_import(&mut self, source: WorldSource) {
        let mut name = source.folder_name.trim().to_string();
        if name.is_empty() || name.eq_ignore_ascii_case("world") {
            name = "My Minecraft world".to_string();
        }
        let base = self.default_servers_dir();
        let reserved: Vec<u16> = self
            .cfg
            .servers
            .iter()
            .map(|server| crate::software::configured_port(&server.dir, &server.software))
            .collect();
        let form = NewServerForm {
            name: name.clone(),
            dir: base.join(sanitize(&name)).to_string_lossy().to_string(),
            server_type: ServerFlavor::Paper,
            // Start on the world's own version when it is available. This is
            // the safe path: an older server cannot read newer chunks.
            version: source
                .version
                .clone()
                .filter(|version| self.releases.contains(version))
                .or_else(|| self.releases.first().cloned())
                .unwrap_or_default(),
            world: source.folder_name.clone(),
            import_world: Some(source),
            port: minecraft::choose_free_port(25565, &reserved).unwrap_or(25565),
            port_checked: None,
            open: true,
            ..NewServerForm::default()
        };
        self.new = form;
        self.import_menu = false;
        self.import_pick = None;
        self.ensure_versions();
        if self.new.version.is_empty() {
            self.ensure_source_versions();
        }
    }

    pub fn import_folder(&mut self) {
        let Some(folder) = self.pick_folder_for(
            crate::rfd::FileDialog::new().set_title("Choose a Minecraft server folder"),
            false,
            crate::rfd::PickAction::ImportServerFolder,
        ) else {
            return;
        };
        self.finish_import_folder(folder);
    }

    fn finish_import_folder(&mut self, folder: PathBuf) {
        let Some(jar) = minecraft::find_server_jar(&folder) else {
            self.toast("That folder has no .jar file to run.", true);
            return;
        };
        let name = folder
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "Imported server".to_string());
        let mut cfg = ServerConfig::new(&name, folder.clone());
        cfg.owner = self.current_user_id();
        cfg.software = minecraft::detect_server_software(&folder.join(&jar))
            .unwrap_or(minecraft::SOFTWARE_UNKNOWN)
            .to_string();
        cfg.jar = jar;
        self.cfg.servers.push(cfg);
        self.cfg.save();
        self.log_audit(
            audit::action::SERVER_CREATE,
            &name,
            "Server folder imported",
        );
        self.selected = self.cfg.servers.last().map(|s| s.id.clone());
        self.show_server_list = false;
        let id = self.selected.clone().unwrap_or_default();
        self.load_server(&id);
        self.tab = Tab::Console;
        self.toast(format!("Imported {name}"), false);
    }

    fn main_panel(&mut self, ui: &mut egui::Ui) {
        if self.cfg.servers.is_empty() {
            self.empty_state(ui);
            return;
        }
        if self.show_server_list {
            self.server_list(ui);
            return;
        }
        let Some(id) = self.selected.clone() else {
            self.show_server_list = true;
            self.server_list(ui);
            return;
        };
        if self.cfg.find(&id).is_none() || !self.can_view_server(&id) {
            self.selected = self
                .cfg
                .servers
                .iter()
                .find(|server| self.can_view_server(&server.id))
                .map(|server| server.id.clone());
            self.show_server_list = true;
            self.server_list(ui);
            return;
        }
        if self.tab != Tab::Join && self.join.open {
            self.leave_join_tab();
        }
        if !self.server_ui.contains_key(&id) {
            self.load_server(&id);
        }

        self.server_header(ui, &id);

        for job in self
            .jobs
            .iter()
            .filter(|job| self.job_touches_dir(job, &id))
        {
            let guard = match job.progress.lock() {
                Ok(g) => g,
                Err(_) => continue,
            };
            theme::inset().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&job.label).size(12.5).color(theme::text()));
                    if let JobKind::Restore { archive_name, .. } = &job.kind {
                        ui.label(
                            RichText::new(format!("from {archive_name}"))
                                .size(11.5)
                                .color(theme::muted()),
                        );
                    }
                    ui.label(
                        RichText::new(&guard.message)
                            .size(11.5)
                            .color(theme::muted()),
                    );
                });
                ui.add(
                    egui::ProgressBar::new(guard.fraction)
                        .desired_height(6.0)
                        .fill(theme::accent()),
                );
            });
        }

        if self.tab == Tab::Join && !self.can_control_server(&id) {
            self.leave_join_tab();
            self.tab = Tab::Console;
        }
        self.tab_bar(ui, &id);
        if let Some(reason) = self.server_offline_reason(&id) {
            theme::inset().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(format!(
                        "Node offline - {reason} Last known state: {}. Last contact: {}. Showing last known state and last contact time. The server cannot be started or edited until the node reconnects.",
                        self.status_of(&id).label(),
                        self.server_last_contact_label(&id)
                    ))
                    .size(11.5)
                    .color(theme::red()),
                );
            });
            ui.add_space(6.0);
        }

        match self.tab {
            Tab::Dashboard => self.dashboard_tab(ui, &id),
            Tab::Console => self.console_tab(ui, &id),
            Tab::Settings => self.settings_tab(ui, &id),
            Tab::Players => {
                // Refused joins and the whitelist can grow past the window;
                // keep every card reachable without changing short tabs.
                theme::scroll_area(ui, egui::ScrollArea::vertical(), |ui| {
                    self.players_tab(ui, &id)
                });
            }
            Tab::Files => self.files_tab(ui, &id),
            Tab::Backups => self.backups_tab(ui, &id),
            Tab::Tasks => self.tasks_tab(ui, &id),
            // The browse tab owns the full height so its result grid can
            // scroll and load the next page without nesting scroll areas.
            Tab::Mods => self.mods_tab(ui, &id),
            Tab::Join => self.join_tab(ui, &id),
        }
    }

    fn tab_bar(&mut self, ui: &mut egui::Ui, id: &str) {
        ui.add_space(2.0);
        let can_control = self.can_control_server(id);
        let mut tabs = vec![
            (Tab::Dashboard, "Dashboard"),
            (Tab::Console, "Console"),
            (Tab::Players, "Players"),
            (Tab::Mods, "Mods & Plugins"),
            (Tab::Files, "Files"),
            (Tab::Backups, "Backups"),
            (Tab::Tasks, "Tasks"),
            (Tab::Settings, "Settings"),
        ];
        if can_control {
            tabs.push((Tab::Join, "Test join"));
        }
        let mut chosen: Option<Tab> = None;
        if theme::is_mobile(ui.ctx()) {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (tab, label) in tabs {
                    if tab_button(ui, label, self.tab == tab).clicked() {
                        chosen = Some(tab);
                    }
                }
            });
            ui.add_space(2.0);
            let line = egui::Rect::from_min_max(
                egui::pos2(ui.max_rect().left(), ui.cursor().top()),
                egui::pos2(ui.max_rect().right(), ui.cursor().top() + 1.0),
            );
            ui.painter().rect_filled(line, 0, theme::line());
            ui.add_space(2.0);
        } else {
            let mut strip = ui.available_rect_before_wrap();
            strip.set_height(theme::TAB_HEIGHT);
            ui.allocate_new_ui(egui::UiBuilder::new().max_rect(strip), |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    for (tab, label) in tabs {
                        if tab_button(ui, label, self.tab == tab).clicked() {
                            chosen = Some(tab);
                        }
                    }
                });
            });
            let line = egui::Rect::from_min_max(
                egui::pos2(strip.left(), strip.bottom() - 1.0),
                egui::pos2(strip.right(), strip.bottom()),
            );
            ui.painter().rect_filled(line, 0, theme::line());
        }
        if let Some(tab) = chosen {
            if tab == Tab::Join {
                if let Some(id) = self.selected.clone() {
                    self.open_join(&id);
                }
            } else {
                self.tab = tab;
                if tab == Tab::Files {
                    // Entering Files must not show a listing from before a
                    // restore or migration changed the folder.
                    if let Some(selected) = &self.selected {
                        if let Some(ui) = self.server_ui.get_mut(selected) {
                            ui.files.reload_requested = true;
                        }
                    }
                }
                if tab == Tab::Mods {
                    // Mods can change outside this tab (another tool, the old
                    // Files catalog). Re-read the folder on entry.
                    if let Some(selected) = &self.selected {
                        if let Some(ui) = self.server_ui.get_mut(selected) {
                            ui.catalog.installed_scanned = false;
                            ui.catalog.browse.invalidate_installed_rows();
                        }
                    }
                }
            }
        }
        ui.add_space(6.0);
    }

    fn server_header(&mut self, ui: &mut egui::Ui, id: &str) {
        let status = self.status_of(id);
        let access = self.server_access(id);
        let view_only = !access.can_control();
        let mut cfg = self.cfg.find(id).cloned().unwrap_or_default();
        // Reflect unsaved settings edits; Start/Restart commit them before launching.
        if let Some(draft) = self.server_ui.get(id).and_then(|u| u.draft.clone()) {
            cfg = draft;
        }
        // While running, describe the process that is actually up: its launch
        // config and port, never an unsaved draft edited since.
        if status.is_active() {
            if let Some(launched) = self.runtimes.get(id).and_then(|r| r.started_with()) {
                cfg = launched;
            }
        }
        let port = if status.is_active() {
            self.server_ui
                .get(id)
                .and_then(|u| u.started_port)
                .unwrap_or_else(|| self.server_ui.get(id).map(|u| u.port).unwrap_or(25565))
        } else {
            self.server_ui.get(id).map(|u| u.port).unwrap_or(25565)
        };
        let uptime = self.runtimes.get(id).and_then(|r| r.uptime_secs());
        let players = self
            .runtimes
            .get(id)
            .map(|r| r.cache.players.len())
            .unwrap_or(0);
        // Show the runtime this server will use, not just the globally newest
        // detected runtime in the top bar.
        let required_java = self.required_java_for(id, &cfg.jar_path());
        let tunnel_public = self.tunnel_address(id);
        let tunnel_fallback = self
            .playit_servers
            .get(id)
            .and_then(|server| server.fallback.as_ref())
            .map(|tunnel| tunnel.address.clone());
        let selected_path = self.java_for(&cfg, required_java);
        let server_runtime = self.cached_server_runtime(&cfg);
        let selected_java = selected_path.as_ref().and_then(|path| {
            server_runtime
                .as_ref()
                .filter(|info| info.java.to_string_lossy().eq_ignore_ascii_case(path))
                .map(|info| info.manifest.major)
                .or_else(|| {
                    self.java_list
                        .iter()
                        .find(|install| install.path.eq_ignore_ascii_case(path))
                        .and_then(JavaInstall::major)
                })
        });
        // The header names the server-local executable when one exists. This
        // keeps the displayed runtime and its provenance tied to the selected
        // server, not to a globally newest cache entry.
        let java_origin = server_runtime.as_ref().map(|info| info.origin_label());
        let resolved_java = match (required_java, selected_java) {
            (Some(required), Some(selected)) if selected < required => self
                .java_list
                .iter()
                .filter(|java| java.major().map(|major| major >= required).unwrap_or(false))
                .min_by_key(|java| java.major().unwrap_or(u32::MAX))
                .and_then(JavaInstall::major)
                .or(Some(selected)),
            (_, selected) => selected,
        };
        let switching_java = resolved_java.is_some() && resolved_java != selected_java;
        let java_chip = resolved_java.map(|major| {
            (
                format!("Java {major}"),
                if switching_java {
                    theme::accent()
                } else {
                    theme::muted()
                },
            )
        });

        let mut action: Option<&str> = None;
        let mut open_list = false;
        let mobile = theme::is_mobile(ui.ctx());
        let has_server_icon = crate::server_icon::icon_path(&cfg.dir).is_file();
        egui::Frame::new()
            .fill(theme::bg())
            .inner_margin(egui::Margin::symmetric(0, if mobile { 2 } else { 6 }))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                // Server icons are user or modpack files. Never enlarge them to
                // a header backdrop; draw a neutral Crafthost motif instead.
                let header_rect = ui.available_rect_before_wrap();
                let banner_height = if mobile { 84.0 } else { 118.0 };
                let banner_rect = egui::Rect::from_min_size(
                    header_rect.min,
                    egui::vec2(header_rect.width(), banner_height),
                );
                if has_server_icon {
                    let painter = ui.painter().with_clip_rect(banner_rect);
                    paint_crafthost_header_motif(&painter, banner_rect, mobile);
                }
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("Servers").size(9.5).color(theme::muted()),
                            )
                            .frame(false),
                        )
                        .clicked()
                    {
                        open_list = true;
                    }
                    ui.label(RichText::new("/").size(9.5).color(theme::muted()));
                    ui.label(RichText::new(&cfg.name).size(9.5).color(theme::text()));
                });
                ui.add_space(4.0);
                let status_chips = |ui: &mut egui::Ui| {
                    theme::chip(ui, status.label(), status.color());
                    // A start/stop is not a background job, so give the
                    // status chip a moving indicator of its own instead
                    // of a label that can look frozen during JVM boot.
                    if matches!(status, Status::Starting | Status::Stopping) {
                        ui.add(egui::Spinner::new().size(13.0));
                    }
                    if !cfg.version.is_empty() {
                        theme::chip(ui, &format!("MC {}", cfg.version), theme::blue());
                    }
                    if !cfg.software.is_empty()
                        && cfg.software != minecraft::SOFTWARE_VANILLA
                        && cfg.software != minecraft::SOFTWARE_UNKNOWN
                    {
                        theme::chip(ui, &cfg.software, theme::muted());
                    }
                };
                let runtime_chips = |ui: &mut egui::Ui| {
                    theme::chip(ui, &format!("port {port}"), theme::muted());
                    if view_only {
                        theme::chip(ui, "View only", theme::blue());
                    }
                    if let Some((java, color)) = &java_chip {
                        let response = theme::chip(ui, java, *color);
                        if let Some(origin) = &java_origin {
                            response
                                .on_hover_text(format!("Stored in this server folder - {origin}"));
                        }
                    }
                };
                let title_label = |ui: &mut egui::Ui| {
                    ui.label(
                        RichText::new(&cfg.name)
                            .size(if theme::is_mobile(ui.ctx()) {
                                18.0
                            } else {
                                22.0
                            })
                            .strong()
                            .color(theme::text_strong()),
                    );
                };
                let server_info = |ui: &mut egui::Ui| {
                    if theme::is_mobile(ui.ctx()) {
                        // A narrow phone has no room for the name and all
                        // chips on one line. Give the chips their own two
                        // short rows so none is squeezed off the right edge.
                        title_label(ui);
                        ui.horizontal_wrapped(|ui| status_chips(ui));
                        ui.horizontal_wrapped(|ui| runtime_chips(ui));
                    } else {
                        ui.horizontal(|ui| {
                            title_label(ui);
                            status_chips(ui);
                            runtime_chips(ui);
                        });
                    }
                    ui.label(
                        RichText::new(cfg.dir.to_string_lossy().to_string())
                            .size(9.5)
                            .color(theme::muted()),
                    );
                    if cfg.tunnel_enabled {
                        ui.horizontal_wrapped(|ui| match &tunnel_public {
                            Some(public) => {
                                ui.label(
                                    RichText::new(format!("PUBLIC - {public}"))
                                        .monospace()
                                        .size(11.0)
                                        .color(theme::accent()),
                                );
                                if theme::ghost_button(ui, "Copy public address").clicked() {
                                    ui.ctx().copy_text(public.clone());
                                }
                                if let Some(fallback) = &tunnel_fallback {
                                    ui.label(
                                        RichText::new(format!("FALLBACK - {fallback}"))
                                            .monospace()
                                            .size(10.0)
                                            .color(theme::muted()),
                                    );
                                }
                            }
                            None => {
                                ui.label(
                                    RichText::new(
                                        "Public invite address appears while the relay is running.",
                                    )
                                    .size(10.5)
                                    .color(theme::muted()),
                                );
                            }
                        });
                    }
                };
                let mut server_actions = |ui: &mut egui::Ui| {
                    if view_only {
                        ui.label(
                            RichText::new(format!(
                                "View only - owned by {}",
                                self.server_owner_name(id)
                            ))
                            .size(10.5)
                            .color(theme::muted()),
                        );
                    } else if status.is_active() {
                        if theme::danger_button(ui, "Kill").clicked() {
                            action = Some("kill");
                        }
                        if theme::ghost_button(ui, "Restart").clicked() {
                            action = Some("restart");
                        }
                        if theme::ghost_button(ui, "Stop").clicked() {
                            action = Some("stop");
                        }
                    } else if theme::primary_button(ui, "Start server").clicked() {
                        action = Some("start");
                    }
                };
                if theme::is_mobile(ui.ctx()) {
                    ui.vertical(|ui| {
                        server_info(ui);
                        ui.horizontal_wrapped(|ui| server_actions(ui));
                    });
                } else {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| server_info(ui));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            server_actions(ui);
                        });
                    });
                }
            });

        egui::Frame::new()
            .fill(theme::panel())
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let rect = ui.max_rect();
                let hairline = egui::Stroke::new(1.0_f32, theme::line());
                ui.painter().hline(rect.x_range(), rect.top(), hairline);
                ui.painter()
                    .hline(rect.x_range(), rect.bottom() - 0.5, hairline);
                ui.horizontal_wrapped(|ui| {
                    let uptime_text = match uptime {
                        Some(secs) => format_duration(secs),
                        None => "-".to_string(),
                    };
                    small_stat(ui, "Uptime", &uptime_text);
                    small_stat(ui, "Online", &players.to_string());
                    small_stat(ui, "Memory", &format!("{} MB", cfg.memory_max_mb));
                    let jar_ready = cfg.has_launch_target();
                    let jar_state = if jar_ready { "ready" } else { "missing" };
                    let color = if jar_ready {
                        theme::muted()
                    } else {
                        theme::accent()
                    };
                    ui.label(
                        RichText::new(if cfg.launch_args.trim().is_empty() {
                            "Jar"
                        } else {
                            "Launch"
                        })
                        .size(11.0)
                        .color(theme::muted()),
                    );
                    ui.label(RichText::new(jar_state).size(11.0).color(color));
                    let mut file_actions = |ui: &mut egui::Ui| {
                        if crate::platform::open_folder_supported()
                            && theme::ghost_button(ui, "Open folder").clicked()
                        {
                            minecraft::reveal_dir(&cfg.dir);
                        }
                        if !cfg.has_launch_target()
                            && !self.jobs.iter().any(|j| j.server.as_deref() == Some(id))
                            && theme::ghost_button(ui, "Download jar").clicked()
                        {
                            let wanted = cfg.version.clone();
                            if wanted.is_empty() {
                                // A fresh import has no version yet. There is
                                // nothing to download until one is picked, and
                                // the new-server form is not the place to pick
                                // it: send the user to the version picker.
                                self.tab = Tab::Settings;
                                self.ensure_versions();
                                self.toast(
                                    "Choose a Minecraft version in Settings, then press Download.",
                                    false,
                                );
                            } else {
                                self.download_version(id, wanted);
                            }
                        }
                    };
                    if mobile {
                        file_actions(ui);
                    } else {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            file_actions(ui);
                        });
                    }
                });
            });

        if open_list {
            self.show_server_list = true;
        }
        match action {
            Some("start") => self.start_server(id),
            Some("stop") => self.stop_server(id),
            Some("kill") => self.kill_server(id),
            Some("restart") => {
                self.restart_server(id);
            }
            _ => {}
        }
        ui.add_space(6.0);
    }
}

/// Neutral Crafthost header motif used in place of a raw server icon. It is
/// built from a few accent-colored bars so no external image enters the header.
fn paint_crafthost_header_motif(painter: &egui::Painter, rect: egui::Rect, mobile: bool) {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let accent = theme::accent();
    let width = if mobile { 64.0 } else { 96.0 };
    let bar_height = if mobile { 4.0 } else { 5.0 };
    let gap = if mobile { 4.0 } else { 5.0 };
    let right = rect.right() - if mobile { 10.0 } else { 18.0 };
    let top = rect.top() + 3.0;
    for (index, factor) in [1.0_f32, 0.72, 0.46].into_iter().enumerate() {
        let bar_width = width * factor;
        let bar_rect = egui::Rect::from_min_size(
            egui::pos2(right - bar_width, top + index as f32 * (bar_height + gap)),
            egui::vec2(bar_width, bar_height),
        );
        let color = egui::Color32::from_rgba_unmultiplied(
            accent.r(),
            accent.g(),
            accent.b(),
            38 - index as u8 * 9,
        );
        painter.rect_filled(bar_rect, egui::CornerRadius::same(2), color);
    }
}

fn small_stat(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.label(RichText::new(label).size(9.5).color(theme::muted()));
    ui.label(
        RichText::new(value)
            .size(10.5)
            .color(theme::text())
            .strong(),
    );
    ui.add_space(9.0);
}

/// One tile in the server view's section bar. The button owns the click and
/// the accessible name; the frame only supplies the selected tile look.
fn tab_button(ui: &mut egui::Ui, label: &str, selected: bool) -> egui::Response {
    // Natural text width plus the normal button padding: `horizontal_wrapped`
    // needs a real width to decide where the next tab wraps on phones. A fixed
    // zero-width allocation made every tab report width 0, so the row never
    // wrapped and Settings/Test join were clipped off screen.
    let response = ui.add(
        egui::Button::new(RichText::new(label).size(11.5).color(if selected {
            theme::accent()
        } else {
            theme::muted()
        }))
        .min_size(egui::vec2(0.0, theme::TAB_HEIGHT))
        .fill(if selected {
            theme::card_selected()
        } else {
            egui::Color32::TRANSPARENT
        })
        .stroke(egui::Stroke::NONE)
        .corner_radius(egui::CornerRadius::ZERO),
    );
    let underline = egui::Rect::from_min_max(
        egui::pos2(response.rect.left(), response.rect.bottom() - 2.0),
        egui::pos2(response.rect.right(), response.rect.bottom()),
    );
    if selected {
        ui.painter().rect_filled(underline, 0, theme::accent());
    } else if response.is_pointer_button_down_on() {
        ui.painter()
            .rect_filled(response.rect, 0, theme::accent_dim());
    } else if response.hovered() {
        ui.painter().rect_filled(
            egui::Rect::from_min_max(
                response.rect.min,
                egui::pos2(response.rect.right(), response.rect.bottom() - 2.0),
            ),
            0,
            theme::card_hover().gamma_multiply(0.5),
        );
    }
    response
}

pub fn format_duration(secs: u64) -> String {
    let hours = secs / 3600;
    let minutes = (secs % 3600) / 60;
    let seconds = secs % 60;
    if hours > 0 {
        format!("{hours}h {minutes:02}m")
    } else if minutes > 0 {
        format!("{minutes}m {seconds:02}s")
    } else {
        format!("{seconds}s")
    }
}

pub fn sanitize(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == ' ' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "server".to_string()
    } else {
        trimmed.replace(' ', "-").to_lowercase()
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // Backstop for every clean exit path: fail-safe and never waits.
        self.heartbeat.goodbye();
        // A test client and an in-flight download must never outlive the app.
        self.join.job.request_cancel();
        if let Some(mut client) = self.join.client.take() {
            let _ = client.child.kill();
            let _ = client.child.wait();
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.frame(ctx);
    }
}

impl App {
    /// Keeps automatic themes in sync while the app stays open past midnight,
    /// and restores the saved normal scheme when a period ends.
    fn sync_seasonal_theme(&mut self, ctx: &egui::Context) {
        let desired = theme::effective_theme(
            self.cfg.color_scheme,
            self.cfg.auto_themes.0,
            &self.cfg.disabled_auto_themes,
        );
        if theme::scheme() != desired {
            theme::set_scheme(desired);
            theme::install(ctx);
            ctx.request_repaint();
        }
    }

    fn properties_stamp(dir: &Path) -> Option<(Option<SystemTime>, u64)> {
        let metadata = fs::metadata(dir.join("server.properties")).ok()?;
        Some((metadata.modified().ok(), metadata.len()))
    }

    /// Refreshes the cached card data for the visible servers. Properties are
    /// re-read only when the file stamp changed; the Java runtime is probed at
    /// most every two seconds.
    pub fn refresh_card_cache(&mut self, servers: &[ServerConfig]) {
        let known: HashSet<String> = servers.iter().map(|server| server.id.clone()).collect();
        self.card_cache.retain(|id, _| known.contains(id));
        let now = Instant::now();
        for cfg in servers {
            let remote = self.server_is_remote(&cfg.id);
            let entry = self.card_cache.entry(cfg.id.clone()).or_default();
            if remote {
                if let Some(ui) = self.server_ui.get(&cfg.id).filter(|ui| ui.props_loaded) {
                    entry.props = ui.props.clone();
                    entry.props_loaded = true;
                } else if !entry.props_loaded {
                    entry.props = Properties::from_text("");
                    entry.props_loaded = true;
                }
            } else {
                let stamp = Self::properties_stamp(&cfg.dir);
                if !entry.props_loaded || entry.props_stamp != stamp {
                    entry.props = Properties::load(&cfg.dir);
                    entry.props_loaded = true;
                    entry.props_stamp = stamp;
                }
            }
            let runtime_due = entry
                .runtime_at
                .is_none_or(|at| now.duration_since(at) >= Duration::from_secs(2));
            if runtime_due {
                entry.runtime = self.node.server_java_runtime(cfg);
                entry.runtime_at = Some(now);
            }
        }
    }

    /// Cached properties for one server, refreshed on the same rules as the
    /// server cards. Used by tabs that only need the port or a few keys.
    pub fn cached_properties(&mut self, cfg: &ServerConfig) -> Properties {
        let remote = self.server_is_remote(&cfg.id);
        let entry = self.card_cache.entry(cfg.id.clone()).or_default();
        if remote {
            if let Some(ui) = self.server_ui.get(&cfg.id).filter(|ui| ui.props_loaded) {
                entry.props = ui.props.clone();
                entry.props_loaded = true;
            } else if !entry.props_loaded {
                entry.props = Properties::from_text("");
                entry.props_loaded = true;
            }
        } else {
            let stamp = Self::properties_stamp(&cfg.dir);
            if !entry.props_loaded || entry.props_stamp != stamp {
                entry.props = Properties::load(&cfg.dir);
                entry.props_loaded = true;
                entry.props_stamp = stamp;
            }
        }
        entry.props.clone()
    }

    /// Cached server-local Java runtime for the header. Refreshed at most every
    /// two seconds so a frame never probes the disk for every server.
    pub fn cached_server_runtime(
        &mut self,
        cfg: &ServerConfig,
    ) -> Option<java_runtime::RuntimeInfo> {
        let now = Instant::now();
        let entry = self.card_cache.entry(cfg.id.clone()).or_default();
        let due = entry
            .runtime_at
            .is_none_or(|at| now.duration_since(at) >= Duration::from_secs(2));
        if due {
            entry.runtime = self.node.server_java_runtime(cfg);
            entry.runtime_at = Some(now);
        }
        entry.runtime.clone()
    }

    /// The saved all-time player peak for one server, but only when the
    /// signed feature flag `player_peaks_history` allows it. The peak keeps
    /// its Unix timestamp, so the UI can show its local weekday, date and time
    /// across restarts.
    pub fn saved_player_peak(&self, server_id: &str) -> Option<crate::player_peaks::PlayerPeak> {
        if !self.feature_enabled("player_peaks_history") {
            return None;
        }
        self.player_peaks
            .get(server_id)
            .and_then(|log| log.best.clone())
    }

    /// The Dashboard values for one server. Local runtime players and uptime
    /// are read from the runtime snapshot; remote values come from the node
    /// reply stored in the monitor.
    pub fn dashboard_view(&self, id: &str, running: bool) -> crate::dashboard::DashboardView {
        let mut view = self.dashboard.view(id, running);
        if running && !self.server_is_remote(id) {
            if let Some(runtime) = self.runtimes.get(id) {
                view.players_online = runtime.cache.online_count;
                view.uptime_seconds = runtime.uptime_secs();
                view.remote = false;
            }
        }
        view
    }

    /// Point the Dashboard workers at the local servers and keep peaks and the
    /// short history current. Remote servers feed the same path through their
    /// node's ServerUsage replies. Only small values move through memory; no
    /// sample runs here.
    fn sync_dashboard(&mut self) {
        let local_id = self.node_identity.id.clone();
        let targets: Vec<crate::dashboard::DashboardTarget> = self
            .cfg
            .servers
            .iter()
            .filter(|server| server.is_local_node(&local_id))
            .map(|server| crate::dashboard::DashboardTarget {
                id: server.id.clone(),
                pid: self
                    .runtimes
                    .get(&server.id)
                    .and_then(|runtime| runtime.pid()),
                dir: server.dir.clone(),
                memory_limit_mb: server.memory_max_mb,
            })
            .collect();
        self.dashboard.watch(targets);
        self.dashboard.poll();
        let at = crate::dashboard::clock_label();
        let updates = self.dashboard.take_updates();
        for update in &updates {
            let Some(server) = self.cfg.find(&update.id).cloned() else {
                continue;
            };
            let running = self.status_of(&update.id).is_active();
            let view = self.dashboard_view(&update.id, running);
            self.dashboard_peaks
                .entry(update.id.clone())
                .or_default()
                .observe_full(
                    update.cpu.or(view.cpu),
                    update.ram.or(view.ram_bytes),
                    update.disk.or(view.disk_bytes),
                    update.players.or(view.players_online),
                    &at,
                );
            if update.cpu.is_some()
                || update.ram.is_some()
                || update.players.is_some()
                || update.uptime.is_some()
            {
                self.dashboard_history
                    .entry(update.id.clone())
                    .or_default()
                    .observe(view.cpu, view.ram_bytes, server.memory_max_mb, &at);
            }
            let alerts = crate::notify::resource_alerts(
                &mut self.cfg,
                self.schedule_now,
                &update.id,
                &server.name,
                server.memory_max_mb,
                update.ram.or(view.ram_bytes),
                server.disk_limit_mb,
                update.disk.or(view.disk_bytes),
            );
            if !alerts.is_empty() {
                self.cfg.save();
            }
        }
        let known: HashSet<String> = self.cfg.servers.iter().map(|s| s.id.clone()).collect();
        self.dashboard_peaks.retain(|id, _| known.contains(id));
        self.dashboard_history.retain(|id, _| known.contains(id));
        // Player peaks with full date and time are a flag-gated feature. When
        // the signed flag is not enabled nothing is recorded or saved.
        if self.feature_enabled("player_peaks_history") {
            let mut changed = crate::player_peaks::retain_servers(&mut self.player_peaks, &known);
            let now = crate::player_peaks::now_unix();
            for update in &updates {
                // Local servers report players through the runtime snapshot;
                // remote nodes put the count on the update itself.
                let players = update.players.or_else(|| {
                    let running = self.status_of(&update.id).is_active();
                    self.dashboard_view(&update.id, running).players_online
                });
                if let Some(players) = players {
                    if crate::player_peaks::record(&mut self.player_peaks, &update.id, players, now)
                    {
                        changed = true;
                    }
                }
            }
            if changed {
                let dir = crate::model::data_dir();
                if let Err(error) = crate::player_peaks::save(&dir, &self.player_peaks) {
                    crate::applog::info(&format!("could not save player peaks: {error}"));
                }
            }
        }
    }

    /// Draws one complete frame: background work first, then the window layout.
    pub fn frame(&mut self, ctx: &egui::Context) {
        self.sync_seasonal_theme(ctx);
        if !self.theme_applied {
            // The context can differ from the one the app was built with (headless harness).
            theme::install(ctx);
            self.theme_applied = true;
        }
        self.ctx = ctx.clone();
        self.poll_android_pick(ctx);
        self.tick(ctx);
        self.poll_features();
        self.poll_content();
        self.sync_dashboard();

        if ctx.input(|input| input.key_pressed(egui::Key::Escape)) && self.close_top_overlay() {
            ctx.input_mut(|input| {
                input.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
            });
            ctx.request_repaint();
        }

        if self.maybe_update_on_exit(ctx) {
            return;
        }

        let close_requested = ctx.input(|i| i.viewport().close_requested());
        if close_requested && !self.update.pending_on_exit && self.can_close() {
            // The window is really closing. Start the stopped heartbeat now,
            // while the window is still tearing down; it never waits here.
            self.heartbeat.goodbye();
        }
        if close_requested && !self.update.pending_on_exit && !self.can_close() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            let create_running = self.jobs.iter().any(|job| {
                !job.finished
                    && matches!(
                        &job.kind,
                        JobKind::LoaderCreate { .. }
                            | JobKind::SoftwareCreate { .. }
                            | JobKind::DirectCreate { .. }
                    )
            });
            let download_running = self
                .jobs
                .iter()
                .any(|job| !job.finished && matches!(&job.kind, JobKind::ServerDownload { .. }));
            let java_running = self
                .jobs
                .iter()
                .any(|job| !job.finished && matches!(&job.kind, JobKind::Java { .. }));
            let tunnel_running = !self.tunnel_pending.is_empty();
            let update_running = self.update.download.is_some();
            let message = if update_running {
                "The app update is still downloading. Cancel it in Crafthost settings, or wait for it to finish, before closing."
            } else if create_running {
                "A server is still being created. Use Cancel install in the New Server dialog, or wait for it to finish, before closing."
            } else if download_running {
                "A server jar is still downloading. Wait for it to finish, or cancel it in the job banner, before closing."
            } else if java_running {
                "Java is still being downloaded or installed. Wait for the progress dialog to finish before closing."
            } else if tunnel_running {
                "The invite tunnel is connecting. Wait a moment for it to finish or fail before closing."
            } else {
                "A restore or migration is running. Wait for it to finish before closing."
            };
            self.toast(message, true);
        }

        if self.startup.terms_open {
            // Keep the window controls, but hide every server control until the
            // user has accepted the terms. The notes panel never blocks the app;
            // it waits for the Terms window and for busy work to finish.
            crate::ui::title_bar::show(ctx, |_| {});
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(theme::bg()))
                .show(ctx, |_| {});
            let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.startup_dialogs(ctx);
            }))
            .is_err();
            if failed {
                // A broken startup window must not take the app down with it.
                // Drop both windows and let the next frame draw the normal UI.
                self.startup.terms_open = false;
                self.startup.whats_new_open = false;
                self.action_error = Some(
                    "A startup window could not be shown. You can continue with the app."
                        .to_string(),
                );
                self.ctx.request_repaint();
            }
            return;
        }

        if self.mandatory_update_screen(ctx) {
            return;
        }

        if self.start_chooser_open {
            self.start_screen(ctx);
            return;
        }

        // An idle-locked session shows only the lock window. Server data,
        // dialogs and the console stay hidden until the password is entered.
        if self.session_locked {
            if self.current_user().is_some() {
                crate::ui::title_bar::show(ctx, |_| {});
                egui::CentralPanel::default()
                    .frame(egui::Frame::new().fill(theme::bg()))
                    .show(ctx, |_| {});
                self.lock_dialog(ctx);
                return;
            }
            self.session_locked = false;
        }

        // Without a local session, only the title bar and the sign-in window
        // render. No server list, console or file data is shown behind it.
        if self.current_user().is_none() {
            crate::ui::title_bar::show(ctx, |_| {});
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(theme::bg()))
                .show(ctx, |_| {});
            self.login_dialog(ctx);
            return;
        }

        // An admin password reset requires a new password before any server
        // data or actions are available.
        if self
            .current_user()
            .is_some_and(|user| user.needs_password_change())
        {
            crate::ui::title_bar::show(ctx, |_| {});
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(theme::bg()))
                .show(ctx, |_| {});
            self.forced_password_change_dialog(ctx);
            return;
        }

        let mobile = theme::is_mobile(ctx);
        let mobile_menu_id = egui::Id::new("crafthost-mobile-servers");
        let mut open_hub = false;
        let mut toggle_servers = false;
        crate::ui::title_bar::show_with_action(
            ctx,
            |ui| {
                if mobile && theme::ghost_button(ui, "Servers").clicked() {
                    toggle_servers = true;
                }
                if theme::ghost_button(ui, "Hub")
                    .on_hover_text(
                        "Switch between Desktop servers, Web panel, CLI, Settings and Accounts",
                    )
                    .clicked()
                {
                    open_hub = true;
                }
            },
            |ui| {
                if !mobile {
                    self.top_bar(ui);
                }
            },
        );
        if toggle_servers {
            let open = ctx
                .data(|data| data.get_temp::<bool>(mobile_menu_id))
                .unwrap_or(false);
            ctx.data_mut(|data| data.insert_temp(mobile_menu_id, !open));
        }
        if open_hub {
            self.hub_open = true;
        }

        // A failed action must stay readable after the five-second toast is
        // gone. This banner wraps the whole message (the toast is truncated)
        // and is shared by create, download, migrate and start failures.
        // While the New Server dialog shows its own persistent explanation,
        // repeating the same words in the banner behind it only adds noise.
        // Dismissing the dialog brings the banner back, so the failure is never
        // lost.
        let banner_hidden_by_dialog = (self.new.open && self.new.error.is_some())
            || (self.java_setup.open && self.java_setup.error.is_some());
        if let Some(notice) = self
            .secret_notice
            .clone()
            .map(|notice| crate::redact::text(&notice))
        {
            let mut dismiss = false;
            egui::TopBottomPanel::top("secret-notice")
                .frame(
                    egui::Frame::new()
                        .fill(theme::accent_dim())
                        .inner_margin(egui::Margin::symmetric(theme::PAGE_MARGIN_X, 6)),
                )
                .show(ctx, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("NOTICE")
                                .size(10.0)
                                .strong()
                                .color(theme::accent()),
                        );
                        ui.label(RichText::new(&notice).size(11.5).color(theme::text()));
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::ghost_button(ui, "Dismiss").clicked() {
                            dismiss = true;
                        }
                    });
                });
            if dismiss {
                self.dismiss_secret_notice();
            }
        }
        if let Some(error) = self
            .action_error
            .clone()
            .map(|error| crate::redact::text(&error))
        {
            if !banner_hidden_by_dialog {
                egui::TopBottomPanel::top("action-error")
                    .frame(
                        egui::Frame::new()
                            .fill(theme::red_dim())
                            .inner_margin(egui::Margin::symmetric(theme::PAGE_MARGIN_X, 6)),
                    )
                    .show(ctx, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new("ERROR")
                                    .size(10.0)
                                    .strong()
                                    .color(theme::red()),
                            );
                            ui.label(RichText::new(&error).size(11.5).color(theme::red()));
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if theme::ghost_button(ui, "Dismiss").clicked() {
                                self.dismiss_action_error();
                            }
                        });
                    });
            }
        }

        let initial_job = self.jobs.iter().find_map(|job| {
            if job.finished {
                return None;
            }
            let JobKind::ServerDownload {
                initial: true,
                cancel,
                ..
            } = &job.kind
            else {
                return None;
            };
            let fraction = job
                .progress
                .lock()
                .map(|progress| progress.fraction)
                .unwrap_or(0.0);
            Some((job.label.clone(), fraction, cancel.clone()))
        });
        if let Some((label, fraction, cancel)) = initial_job {
            egui::TopBottomPanel::top("job-banner")
                .frame(
                    egui::Frame::new()
                        .fill(theme::panel())
                        .inner_margin(egui::Margin::symmetric(theme::PAGE_MARGIN_X, 6)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new(label).size(11.5).color(theme::text()));
                        ui.add(
                            egui::ProgressBar::new(fraction)
                                .desired_width(180.0)
                                .desired_height(6.0)
                                .fill(theme::accent()),
                        );
                        if let Some(cancel) = cancel {
                            if theme::ghost_button(ui, "Cancel download").clicked() {
                                cancel.store(true, Ordering::SeqCst);
                            }
                        }
                    });
                });
        }

        if mobile {
            let mut menu_open = ctx
                .data(|data| data.get_temp::<bool>(mobile_menu_id))
                .unwrap_or(false);
            if menu_open {
                let screen = ctx.screen_rect();
                let before_selected = self.selected.clone();
                let before_list = self.show_server_list;
                let mut close_menu = false;
                egui::TopBottomPanel::top("servers-mobile")
                    .resizable(false)
                    .frame(
                        egui::Frame::new()
                            .fill(theme::sidebar())
                            .stroke(egui::Stroke::new(1.0_f32, theme::line()))
                            .inner_margin(egui::Margin::symmetric(10, 8)),
                    )
                    .show(ctx, |ui| {
                        ui.set_max_height(screen.height() * 0.55);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Servers")
                                    .size(13.0)
                                    .strong()
                                    .color(theme::text_strong()),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if theme::ghost_button(ui, "Close").clicked() {
                                    close_menu = true;
                                }
                            });
                        });
                        egui::ScrollArea::vertical()
                            .max_height(screen.height() * 0.45)
                            .show(ui, |ui| self.sidebar(ui));
                    });
                if close_menu
                    || self.selected != before_selected
                    || self.show_server_list != before_list
                {
                    menu_open = false;
                }
            }
            ctx.data_mut(|data| data.insert_temp(mobile_menu_id, menu_open));
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::new()
                        .fill(theme::bg())
                        .inner_margin(egui::Margin::symmetric(10, 8)),
                )
                .show(ctx, |ui| self.main_panel(ui));
        } else {
            egui::SidePanel::left("servers")
                .exact_width(theme::SIDEBAR_WIDTH)
                .resizable(false)
                .show_separator_line(false)
                .frame(
                    egui::Frame::new()
                        .fill(theme::sidebar())
                        .stroke(egui::Stroke::new(1.0_f32, theme::line()))
                        .inner_margin(egui::Margin::symmetric(10, 10)),
                )
                .show(ctx, |ui| self.sidebar(ui));

            egui::CentralPanel::default()
                .frame(
                    egui::Frame::new()
                        .fill(theme::bg())
                        .inner_margin(egui::Margin::symmetric(
                            theme::PAGE_MARGIN_X,
                            theme::PAGE_MARGIN_Y,
                        )),
                )
                .show(ctx, |ui| self.main_panel(ui));
        }

        self.sync_overlay_focus(ctx);
        self.dialogs(ctx);
        self.sync_overlay_focus(ctx);
        self.whats_new_panel(ctx);
        self.sync_overlay_focus(ctx);
    }
}

fn run_job(progress: Arc<Mutex<JobProgress>>, work: JobWork) {
    let for_callback = progress.clone();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut callback = move |fraction: f32, message: &str| {
            if let Ok(mut guard) = for_callback.lock() {
                guard.fraction = fraction;
                guard.message = message.to_string();
            }
        };
        work(&mut callback)
    }));

    let mut guard = match progress.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.done = true;
    match outcome {
        Ok(Ok(())) => {
            guard.fraction = 1.0;
            guard.error = None;
        }
        Ok(Err(err)) => {
            guard.error = Some(err);
            guard.message = "Failed".to_string();
        }
        Err(payload) => {
            guard.error = Some(format!(
                "background job panicked: {}",
                panic_detail(payload)
            ));
            guard.message = "Failed".to_string();
        }
    }
}

fn panic_detail(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "unknown panic".to_string()
    }
}

fn canonical_dir(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Owns a target folder during a direct creation. Dropping it without a commit
/// removes everything this attempt added, including when the worker panics.
struct CreateFolderGuard {
    dir: PathBuf,
    existed: bool,
    committed: bool,
    cleanup_error: Arc<Mutex<Option<String>>>,
}

impl CreateFolderGuard {
    fn new(dir: PathBuf, existed: bool, cleanup_error: Arc<Mutex<Option<String>>>) -> Self {
        Self {
            dir,
            existed,
            committed: false,
            cleanup_error,
        }
    }

    fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for CreateFolderGuard {
    fn drop(&mut self) {
        if !self.committed {
            if let Err(error) = reset_created_folder(&self.dir, self.existed) {
                if let Ok(mut slot) = self.cleanup_error.lock() {
                    *slot = Some(error);
                }
            }
        }
    }
}

/// Describes what a failed create's rollback did, without claiming more than
/// happened. `created_dir` means this app made the folder; otherwise the user
/// chose an existing folder that rollback empties but deliberately keeps.
fn create_rollback_note(dir: &Path, created_dir: bool, reset: Result<(), String>) -> String {
    match (created_dir, reset) {
        (true, Ok(())) => "Nothing was added and the prepared folder was removed.".to_string(),
        (false, Ok(())) => format!(
            "Nothing was added; the folder {} itself was kept and only the files this attempt \
             added were removed. You can choose it again.",
            dir.display()
        ),
        (true, Err(note)) => format!(
            "Nothing was added, but the prepared folder could not be fully removed: {note}. \
             Delete the remaining files from {} before retrying.",
            dir.display()
        ),
        (false, Err(note)) => format!(
            "Nothing was added and the folder {} itself was kept, but some files this attempt \
             added could not be removed: {note}. Delete the remaining files from it, or choose \
             another folder, before retrying.",
            dir.display()
        ),
    }
}

/// Removes a failed creation's files. A folder the user chose is kept (and
/// emptied); a folder this app created is removed entirely.
fn reset_created_folder(dir: &Path, existed: bool) -> Result<(), String> {
    let mut failures = Vec::new();
    if existed {
        match fs::read_dir(dir) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let path = entry.path();
                    let removed = if path.is_dir() {
                        fs::remove_dir_all(&path)
                    } else {
                        fs::remove_file(&path)
                    };
                    if let Err(error) = removed {
                        if error.kind() != std::io::ErrorKind::NotFound {
                            failures.push(format!("{}: {error}", path.display()));
                        }
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => failures.push(format!("{}: {error}", dir.display())),
        }
    } else if let Err(error) = fs::remove_dir_all(dir) {
        if error.kind() != std::io::ErrorKind::NotFound {
            failures.push(format!("{}: {error}", dir.display()));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

#[cfg(test)]
#[path = "permission_matrix_tests.rs"]
mod permission_matrix_tests;

#[cfg(test)]
mod create_folder_guard_tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("crafthost-guard-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn unwinding_removes_a_folder_this_attempt_created() {
        let root = scratch("new");
        let target = root.join("server");
        let result = std::panic::catch_unwind(|| {
            let _guard = CreateFolderGuard::new(target.clone(), false, Arc::new(Mutex::new(None)));
            fs::create_dir_all(&target).unwrap();
            fs::write(target.join("server.jar"), b"partial").unwrap();
            panic!("simulated worker panic");
        });
        assert!(result.is_err(), "the panic must propagate to the job catch");
        assert!(!target.exists(), "a panicked create must not leave files");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unwinding_keeps_a_user_chosen_folder_but_removes_partial_files() {
        let root = scratch("existing");
        let target = root.join("server");
        fs::create_dir_all(&target).unwrap();
        let result = std::panic::catch_unwind(|| {
            let _guard = CreateFolderGuard::new(target.clone(), true, Arc::new(Mutex::new(None)));
            fs::write(target.join("server.jar"), b"partial").unwrap();
            panic!("simulated worker panic");
        });
        assert!(result.is_err());
        assert!(target.is_dir(), "the user's folder itself must survive");
        assert!(
            fs::read_dir(&target).unwrap().next().is_none(),
            "files added by the failed attempt must be removed"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rollback_notes_never_claim_a_user_folder_was_removed() {
        let dir = Path::new("C:/servers/chosen");
        let created = create_rollback_note(dir, true, Ok(()));
        assert!(created.contains("prepared folder was removed"), "{created}");

        let user = create_rollback_note(dir, false, Ok(()));
        assert!(user.contains("itself was kept"), "{user}");
        assert!(!user.contains("prepared folder was removed"), "{user}");

        let app_failure = create_rollback_note(dir, true, Err("server.jar is locked".into()));
        assert!(
            app_failure.contains("prepared folder could not be fully removed"),
            "{app_failure}"
        );

        let user_failure = create_rollback_note(dir, false, Err("server.jar is locked".into()));
        assert!(user_failure.contains("itself was kept"), "{user_failure}");
        assert!(
            user_failure.contains("could not be removed"),
            "{user_failure}"
        );
        assert!(
            !user_failure.contains("prepared folder could not be fully removed"),
            "{user_failure}"
        );
    }
}

fn same_folder(one: &Path, other: &Path) -> bool {
    canonical_dir(one) == canonical_dir(other)
}

/// Refuse paths where `remove_dir_all` would destroy the app's own settings, a
/// filesystem root, or an unrelated entry that merely shares a folder with a
/// second server config.
fn validate_delete_target(dir: &Path) -> Result<(), String> {
    if dir.as_os_str().is_empty() {
        return Err("the server has no folder configured, so nothing was deleted".to_string());
    }
    if !dir.exists() {
        return Ok(());
    }
    if !dir.is_dir() {
        return Err(format!(
            "{} is not a folder, so it was not deleted",
            dir.display()
        ));
    }
    let target = canonical_dir(dir);
    let data = canonical_dir(&crate::model::data_dir());
    if target.parent().is_none() {
        return Err(format!(
            "refusing to delete the filesystem root {}",
            dir.display()
        ));
    }
    if target == data || data.starts_with(&target) {
        return Err(format!(
            "refusing to delete {} because it contains Crafthost's settings and runtime cache",
            dir.display()
        ));
    }
    if std::env::current_dir()
        .ok()
        .is_some_and(|current| canonical_dir(&current) == target)
    {
        return Err(format!(
            "refusing to delete the current working folder {}",
            dir.display()
        ));
    }
    Ok(())
}

fn remove_path_if_present(path: &Path, label: &str) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("could not inspect {label} {}: {error}", path.display()))?;
    if metadata.file_type().is_symlink() {
        return Err(format!(
            "refusing to follow the link at {} while deleting the {label}",
            path.display()
        ));
    }
    let removed = if metadata.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    removed.map_err(|error| format!("could not delete {label} {}: {error}", path.display()))?;
    if path.exists() {
        return Err(format!(
            "{label} {} is still present after deletion",
            path.display()
        ));
    }
    Ok(())
}

fn job_in_dir(job: &Job, dir: &Path) -> bool {
    job.dir
        .as_deref()
        .map(|job_dir| canonical_dir(job_dir) == dir)
        .unwrap_or(false)
}

/// A deletion owns every job for the server id or its folder, including a job
/// whose config was already removed.
fn job_belongs_to(job: &Job, id: &str, dir: &Path) -> bool {
    job.server.as_deref() == Some(id)
        || job
            .dir
            .as_deref()
            .is_some_and(|job_dir| same_folder(job_dir, dir))
}

fn end_world_capture(runtime: &Runtime, command: &mut WorldCommand) {
    if let Some(capture_id) = command.capture_id.take() {
        runtime.end_capture(capture_id);
    }
}

/// The queue head is the only command allowed to send. A gap assigned to it
/// delays the whole queue rather than letting a later world jump ahead.
fn next_world_to_send(commands: &[WorldCommand], now: f64) -> Option<usize> {
    if commands
        .iter()
        .any(|command| command.state == WorldCommandState::Sent)
    {
        return None;
    }
    let index = commands
        .iter()
        .position(|command| command.state == WorldCommandState::Queued)?;
    (now >= commands[index].send_at).then_some(index)
}

/// Percent-encodes one query value for the local panel auto-login URL.
fn url_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut shortened: String = text.chars().take(max.saturating_sub(3)).collect();
    shortened.push_str("...");
    shortened
}

#[cfg(test)]
mod job_tests {
    use super::*;

    #[test]
    fn a_delayed_queue_head_does_not_let_a_later_world_jump_ahead() {
        let mut commands = vec![
            WorldCommand::queued("pvp", "mv create pvp normal".to_string()),
            WorldCommand::queued("creative", "mv create creative normal".to_string()),
            WorldCommand::queued("arena", "mv create arena normal".to_string()),
        ];
        commands[0].state = WorldCommandState::Created;
        commands[1].send_at = 10.0;
        assert_eq!(
            next_world_to_send(&commands, 1.0),
            None,
            "arena must wait for the delayed head of the queue"
        );
        assert_eq!(next_world_to_send(&commands, 10.0), Some(1));
    }

    #[test]
    fn a_panicking_job_finishes_with_an_error() {
        let progress = Arc::new(Mutex::new(JobProgress {
            fraction: 0.4,
            message: "Working".to_string(),
            done: false,
            error: None,
        }));
        run_job(progress.clone(), Box::new(|_| panic!("injected panic")));
        let guard = progress.lock().unwrap_or_else(|e| e.into_inner());
        assert!(guard.done, "a panicked job must still finish");
        assert_eq!(guard.message, "Failed");
        assert!(
            guard
                .error
                .as_deref()
                .is_some_and(|error| error.contains("injected panic")),
            "the panic should be reported: {:?}",
            guard.error
        );
    }
}

#[cfg(test)]
mod history_tests {
    use super::App;

    fn owned(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|line| line.to_string()).collect()
    }

    fn new_lines(previous: &[&str], current: &[&str]) -> Vec<String> {
        App::new_history_lines(&owned(previous), &owned(current)).to_vec()
    }

    fn decision(
        previous: &[&str],
        current: &[&str],
        console: &[&str],
        live_console: &[&str],
        streaming: bool,
    ) -> (Vec<String>, Vec<String>) {
        let load = App::history_load(
            &owned(previous),
            &owned(current),
            &owned(console),
            &owned(live_console),
            streaming,
        );
        (load.lines, load.consumed)
    }

    fn pending(
        previous: &[&str],
        current: &[&str],
        console: &[&str],
        streaming: bool,
    ) -> Vec<String> {
        decision(previous, current, console, console, streaming).0
    }

    fn pending_split(
        previous: &[&str],
        current: &[&str],
        console: &[&str],
        live_console: &[&str],
        streaming: bool,
    ) -> Vec<String> {
        decision(previous, current, console, live_console, streaming).0
    }

    #[test]
    fn history_overlap_imports_only_the_new_suffix() {
        assert!(new_lines(&["a", "b", "c"], &["a", "b", "c"]).is_empty());
        assert_eq!(new_lines(&["a", "b"], &["a", "b", "c"]), owned(&["c"]));
        assert_eq!(
            new_lines(&["a", "b", "c"], &["b", "c", "d", "e"]),
            owned(&["d", "e"])
        );
        assert_eq!(new_lines(&[], &["a", "b"]), owned(&["a", "b"]));
        assert!(new_lines(&["a"], &[]).is_empty());
    }

    #[test]
    fn history_overlap_handles_rotation_truncation_and_identical_lines() {
        // A rotated or unrelated file shares no overlap and is loaded whole.
        assert_eq!(new_lines(&["a", "b"], &["x", "y"]), owned(&["x", "y"]));
        // A file truncated to content already shown has nothing to add.
        assert!(new_lines(&["a", "b", "c"], &["b", "c"]).is_empty());
        // Identical lines are compared by position: three copies now vs two
        // before means exactly one new line.
        assert_eq!(new_lines(&["a", "a"], &["a", "a", "a"]), owned(&["a"]));
        // More new lines than one reader window: nothing overlaps, so the
        // current window is imported whole; the middle is not recoverable.
        let current = ["1", "2", "3"];
        assert_eq!(
            App::new_history_lines(&owned(&["old"]), &owned(&current)).to_vec(),
            owned(&current)
        );
    }

    #[test]
    fn console_matching_handles_lag_system_lines_and_repeats() {
        assert!(pending(&[], &["a", "b", "c"], &["a", "b", "c"], false).is_empty());
        assert_eq!(
            pending(&[], &["a", "b", "c"], &["b", "c"], false),
            owned(&["a"])
        );
        assert!(
            pending(
                &[],
                &["a", "b", "c"],
                &["a", "system", "b", "system", "c"],
                false
            )
            .is_empty(),
            "system lines between live output must not hide visible lines"
        );
        assert_eq!(
            pending(&[], &["a", "a", "a"], &["a", "a"], false),
            owned(&["a"]),
            "identical lines are matched one-for-one"
        );
        assert_eq!(
            pending(&[], &["a", "b", "c"], &["b"], false),
            owned(&["a", "c"]),
            "a console cache that lags behind the newest file line must not duplicate the visible middle"
        );
        assert_eq!(
            pending(&[], &["a", "b"], &["x", "y"], false),
            owned(&["a", "b"])
        );
        assert!(pending(&[], &[], &["x"], false).is_empty());
    }

    #[test]
    fn pending_history_imports_only_what_the_console_does_not_show() {
        // The live stream already shows the newest five lines; the older two
        // are still imported.
        assert_eq!(
            pending(
                &[],
                &["1", "2", "3", "4", "5", "6", "7"],
                &["3", "4", "5", "6", "7"],
                true
            ),
            owned(&["1", "2"])
        );
        // A system line between live lines must not cause duplication.
        assert_eq!(
            pending(
                &[],
                &["1", "2", "3", "4"],
                &["2", "Console notice", "3", "4"],
                true
            ),
            owned(&["1"])
        );
        // Three identical lines in the file, two visible: the extra copy may
        // still be in flight, so a live load leaves it alone.
        assert!(pending(&[], &["A", "A", "A"], &["A", "A"], true).is_empty());
        // Stopped, the missing copy is imported exactly once.
        assert_eq!(
            pending(&[], &["A", "A", "A"], &["A", "A"], false),
            owned(&["A"])
        );
        // A rotated file has no live anchor: while streaming the live reader
        // still owns the new run, so nothing is imported; stopped, it loads
        // whole.
        assert!(pending(&["A", "B"], &["X", "Y"], &["A"], true).is_empty());
        assert_eq!(
            pending(&["A", "B"], &["X", "Y"], &["A"], false),
            owned(&["X", "Y"])
        );
        // A truncation to content already imported adds nothing.
        assert!(pending(&["A", "B", "C"], &["B", "C"], &[], false).is_empty());
        // A live console that already shows the whole candidate adds nothing.
        assert!(pending(&[], &["1", "2", "3"], &["1", "2", "3"], true).is_empty());
        // While streaming, an unseen line newer than the newest shown line is
        // left to the live reader; the older unseen line is still imported.
        assert_eq!(
            pending(&[], &["1", "2", "3", "4"], &["2", "3"], true),
            owned(&["1"])
        );
        // Stopped: there is no live reader, so that newest line is imported.
        assert_eq!(
            pending(&[], &["1", "2", "3", "4"], &["2", "3"], false),
            owned(&["1", "4"])
        );
        // A repeated live click whose only anchor is in the previous import:
        // the file line after it is still in flight and must not be imported.
        assert!(pending(&["A", "B", "C"], &["B", "C", "D"], &["C"], true).is_empty());
        assert_eq!(
            pending(&["A", "B", "C"], &["B", "C", "D"], &["C"], false),
            owned(&["D"])
        );
        // The consumed state stops at the live frontier, so a line left for
        // the live reader can still be recovered after the server stops.
        let (lines, consumed) =
            decision(&[], &["1", "2", "3", "4"], &["2", "3"], &["2", "3"], true);
        assert_eq!(lines, owned(&["1"]));
        assert_eq!(
            consumed,
            owned(&["1", "2", "3"]),
            "the in-flight newest line must not be marked consumed"
        );
        // Repeated identical output must not lose a newer in-flight copy. The
        // visible A is treated as the older file copy, so the unconsumed prefix
        // stops before the new A; if the live reader never delivers it, a
        // stopped load imports it exactly once.
        let (lines, consumed) = decision(&["A", "B"], &["A", "B", "A"], &["A"], &["A"], true);
        assert!(lines.is_empty());
        assert_eq!(
            consumed,
            owned(&["A", "B"]),
            "the in-flight repeated A must not be marked consumed"
        );
        assert_eq!(
            decision(&["A", "B"], &["A", "B", "A"], &["A"], &["A"], false).0,
            owned(&["A"]),
            "stopping must recover the repeated line left to the live reader"
        );
        // Without a live anchor, the whole tail could be in flight: import
        // nothing (for example, immediately after Clear); stopped, load it.
        assert!(pending(&[], &["1", "2"], &[], true).is_empty());
        assert_eq!(pending(&[], &["1", "2"], &[], false), owned(&["1", "2"]));
        // A recreated log repeating the retained tail contributes only its new
        // line when stopped; while streaming that line is left to live output.
        assert!(pending(&["A", "B"], &["A", "B", "C"], &["A", "B"], true).is_empty());
        assert_eq!(
            pending(&["A", "B"], &["A", "B", "C"], &["A", "B"], false),
            owned(&["C"])
        );
    }

    #[test]
    fn imported_blocks_do_not_hide_the_live_frontier() {
        let current = [
            "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12",
        ];
        // Console order after an import: live output first, then the appended
        // older block and its history header.
        let console = [
            "9",
            "10",
            "11",
            "12",
            "--- logs/latest.log: 4 lines ---",
            "1",
            "2",
            "3",
            "4",
        ];
        let live = ["9", "10", "11", "12"];
        assert_eq!(
            pending_split(&[], &current, &console, &live, true),
            owned(&["5", "6", "7", "8"]),
            "the older imported block must not become the live frontier"
        );
    }

    #[test]
    fn rotation_and_truncation_with_repeated_lines_import_the_missing_copy_once() {
        // Rotation: the old file was [A, B], the new one starts [A, A, C]. The
        // visible A covers one copy; stopped, the other A and C import once.
        let (lines, consumed) = decision(&["A", "B"], &["A", "A", "C"], &["A"], &["A"], false);
        assert_eq!(lines, owned(&["A", "C"]));
        assert_eq!(consumed, owned(&["A", "A", "C"]));
        // Truncation: the old file was [A, B, C], the truncated one [A, A].
        // The visible A covers one copy; stopped, the missing copy imports once.
        let (lines, consumed) = decision(&["A", "B", "C"], &["A", "A"], &["A"], &["A"], false);
        assert_eq!(lines, owned(&["A"]));
        assert_eq!(consumed, owned(&["A", "A"]));
    }

    #[test]
    fn streaming_without_a_live_anchor_leaves_the_tail_for_live_output() {
        let (lines, consumed) = decision(&[], &["1", "2", "3"], &[], &[], true);
        assert!(lines.is_empty());
        assert!(consumed.is_empty());
        assert_eq!(
            decision(&[], &["1", "2", "3"], &[], &[], false).0,
            owned(&["1", "2", "3"])
        );
        // Once a newer live line anchors the file, the older unseen lines can
        // be imported without touching the visible live line.
        let (lines, consumed) = decision(&[], &["1", "2", "3", "4"], &["4"], &["4"], true);
        assert_eq!(lines, owned(&["1", "2", "3"]));
        assert_eq!(consumed, owned(&["1", "2", "3", "4"]));
    }

    #[test]
    fn repeated_visible_lines_do_not_move_the_live_frontier_past_an_in_flight_line() {
        // The console shows the first A and B. C is written but not delivered;
        // the second A later in the file must not become the frontier anchor.
        let (lines, consumed) = decision(
            &[],
            &["A", "B", "C", "A", "D"],
            &["A", "B"],
            &["A", "B"],
            true,
        );
        assert!(
            lines.is_empty(),
            "C and D are newer than the newest visible line"
        );
        assert!(consumed.is_empty());
        // Once stopped there is no live reader: every unseen occurrence loads
        // once, including one of the two identical A lines.
        assert_eq!(
            decision(
                &[],
                &["A", "B", "C", "A", "D"],
                &["A", "B"],
                &["A", "B"],
                false
            )
            .0,
            owned(&["C", "A", "D"])
        );
    }

    #[test]
    fn an_ambiguous_repeated_anchor_defers_the_following_lines_until_stopping() {
        // The console's visible A could be the first or the last file copy. The
        // matcher assumes the older one, so the unique lines between them wait
        // rather than risk importing one the live reader is about to deliver.
        let (lines, consumed) = decision(&[], &["A", "B", "C", "D", "A"], &["A"], &["A"], true);
        assert!(lines.is_empty());
        assert!(consumed.is_empty());
        assert_eq!(
            decision(&[], &["A", "B", "C", "D", "A"], &["A"], &["A"], false).0,
            owned(&["B", "C", "D", "A"]),
            "stopping imports every unseen occurrence exactly once"
        );
    }
}

#[cfg(test)]
mod async_tests {
    use super::Async;
    use std::time::{Duration, Instant};

    #[test]
    fn starting_a_new_request_discards_an_unconsumed_result() {
        let slot: Async<u8> = Async::new();
        slot.spawn(|| Ok(1));
        let deadline = Instant::now() + Duration::from_secs(2);
        while slot.running() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!slot.running(), "the first request should finish");

        let (release_tx, release_rx) = std::sync::mpsc::channel();
        slot.spawn(move || {
            let _ = release_rx.recv();
            Ok(2)
        });
        assert!(
            slot.take().is_none(),
            "the new request must invalidate the old completed result"
        );
        release_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while slot.running() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            slot.take().map(|result| result.expect("second result")),
            Some(2)
        );
    }
}

#[cfg(test)]
mod tunnel_draft_tests {
    use super::*;

    #[test]
    fn a_stale_settings_draft_cannot_reset_the_invite_tunnel() {
        let stored = ServerConfig {
            tunnel_enabled: true,
            tunnel_provider: crate::model::TunnelProvider::Playit,
            tunnel_fallback: true,
            playit_tunnel: crate::model::PlayitTunnel::RawTcp,
            playit_bedrock: true,
            bedrock_port: 19133,
            ..Default::default()
        };

        // Start/Restart can commit a Settings draft copied before Test join
        // ticked the option. The draft still has the values from creation.
        let mut stale = stored.clone();
        stale.tunnel_enabled = false;
        stale.tunnel_provider = crate::model::TunnelProvider::Pinggy;
        stale.tunnel_fallback = false;
        stale.playit_tunnel = crate::model::PlayitTunnel::Auto;
        stale.playit_bedrock = false;
        stale.bedrock_port = 19132;
        stale.memory_max_mb = 4096;

        let committed = normalized_runtime_edit(&stored, stale);
        assert!(committed.tunnel_enabled, "the tick must survive restart");
        assert_eq!(
            committed.tunnel_provider,
            crate::model::TunnelProvider::Playit
        );
        assert!(committed.tunnel_fallback);
        assert_eq!(committed.playit_tunnel, crate::model::PlayitTunnel::RawTcp);
        assert!(committed.playit_bedrock);
        assert_eq!(committed.bedrock_port, 19133);
        assert_eq!(committed.memory_max_mb, 4096, "other settings still apply");
    }
}

#[cfg(test)]
mod world_import_job_tests {
    use super::*;
    use crate::world_import::{WorldKind, WorldSource};

    #[test]
    fn an_imported_world_is_copied_under_a_safe_name_and_properties_keep_terrain() {
        let root =
            std::env::temp_dir().join(format!("crafthost-app-world-import-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let source_dir = root.join("source").join("April World");
        fs::create_dir_all(source_dir.join("region")).unwrap();
        fs::write(source_dir.join("level.dat"), b"not parsed for copying").unwrap();
        fs::write(source_dir.join("region/r.0.0.mca"), b"terrain").unwrap();

        let server = root.join("server");
        fs::create_dir_all(server.join("April World")).unwrap();
        fs::write(server.join("April World/keep.txt"), b"old").unwrap();
        let source = WorldSource {
            picked: root.join("source"),
            kind: WorldKind::Folder(source_dir.clone()),
            folder_name: "April World".to_string(),
            level_name: "April".to_string(),
            version: None,
            size_bytes: 0,
            modified: None,
            origin: "Other folder".to_string(),
        };

        let name =
            App::copy_imported_world(&server, Some(&source), "fallback", &mut |_, _| {}, 0.0, 1.0)
                .unwrap();
        assert_eq!(name, "April World-2");
        assert!(server.join("April World-2/level.dat").is_file());
        assert_eq!(
            fs::read(server.join("April World/keep.txt")).unwrap(),
            b"old"
        );
        assert_eq!(
            fs::read(source_dir.join("region/r.0.0.mca")).unwrap(),
            b"terrain",
            "the source is still intact"
        );

        App::finish_imported_world(&server, &name, None).unwrap();
        let props = Properties::load(&server);
        assert_eq!(props.get("level-name"), Some("April World-2"));
        assert_eq!(props.get("level-type"), Some("minecraft:normal"));
        assert_eq!(props.get("generator-settings"), Some(""));
        assert_eq!(props.get("level-seed"), Some(""));
        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod audit_cache_tests {
    use super::*;

    fn entry(actor: &str, action: &str, at: i64) -> AuditEntry {
        AuditEntry {
            at,
            actor: actor.to_string(),
            actor_id: "id".to_string(),
            action: action.to_string(),
            target: "server".to_string(),
            detail: "detail".to_string(),
        }
    }

    #[test]
    fn audit_view_cache_reuses_rows_until_inputs_change() {
        let entries = vec![
            entry("bob", audit::action::SERVER_START, 1_700_000_090),
            entry("alice", audit::action::FILE_EDIT, 1_700_000_080),
            entry("alice", audit::action::USER_CREATE, 1_700_000_070),
        ];
        let mut cache = AuditViewCache::default();
        cache.refresh(&entries, 1, "", "", audit::TimeRange::All, 1_700_000_100);
        assert_eq!(cache.builds, 1);
        assert_eq!(cache.rows.len(), 3);
        assert_eq!(cache.users, vec!["alice", "bob"]);
        let time = cache.rows[0].time_label.clone();

        cache.refresh(&entries, 1, "", "", audit::TimeRange::All, 1_700_000_101);
        assert_eq!(
            cache.builds, 1,
            "same inputs in the same minute reuse the cache"
        );
        assert_eq!(cache.rows[0].time_label, time);

        cache.refresh(
            &entries,
            1,
            "alice",
            "",
            audit::TimeRange::All,
            1_700_000_101,
        );
        assert_eq!(cache.builds, 2, "a filter change rebuilds the rows");
        assert_eq!(cache.rows.len(), 2);

        cache.refresh(
            &entries,
            2,
            "alice",
            "",
            audit::TimeRange::All,
            1_700_000_101,
        );
        assert_eq!(cache.builds, 3, "new log entries rebuild the rows");

        cache.refresh(
            &entries,
            2,
            "alice",
            "",
            audit::TimeRange::All,
            1_700_000_161,
        );
        assert_eq!(cache.builds, 4, "a new minute rebuilds time-filtered rows");
    }
}

#[cfg(test)]
mod node_health_notice_tests {
    use super::*;

    fn node_record() -> node::NodeRecord {
        node::NodeRecord {
            id: "node-1".to_string(),
            name: "Build box".to_string(),
            address: "https://node.example.test:38412".to_string(),
            certificate_fingerprint: "ab".repeat(32),
            agent_version: "old".to_string(),
            protocol_version: 1,
            last_seen: 500,
            status: node::NodeStatus::Online,
            token_hash: "cd".repeat(32),
            ..Default::default()
        }
    }

    #[test]
    fn offline_notice_is_shown_once_per_transition_and_status_is_saved() {
        let ctx = egui::Context::default();
        let mut app = App::with_config(&ctx, AppConfig::default());
        app.identity_persisted = false;
        app.nodes.nodes.push(node_record());

        let health = node::NodeHealthInfo {
            agent_version: "0.4.1".to_string(),
            protocol_version: node::PROTOCOL_VERSION,
        };
        app.node_health
            .record_health_success("node-1", 1_000, &health);
        app.sync_node_health();
        let record = app.nodes.find("node-1").unwrap();
        assert_eq!(record.status, node::NodeStatus::Online);
        assert_eq!(record.last_seen, 1_000);
        assert_eq!(record.agent_version, "0.4.1");
        assert!(app.toasts.is_empty());

        app.node_health
            .record_failure_at("node-1", "timeout", 1_010);
        app.sync_node_health();
        let record = app.nodes.find("node-1").unwrap();
        assert_eq!(record.status, node::NodeStatus::Offline);
        assert_eq!(
            record.last_seen, 1_000,
            "the last successful answer stays visible"
        );
        assert_eq!(app.toasts.len(), 1);
        let notice = &app.toasts[0].text;
        assert!(
            notice.contains("Node Build box is offline since"),
            "{notice}"
        );
        assert!(notice.contains(&format_node_time(1_000)), "{notice}");
        assert!(notice.contains("timeout"), "{notice}");

        app.node_health
            .record_failure_at("node-1", "timeout", 1_011);
        app.sync_node_health();
        assert_eq!(app.toasts.len(), 1, "repeated failures must stay quiet");

        app.node_health
            .record_health_success("node-1", 1_020, &health);
        app.sync_node_health();
        assert_eq!(
            app.nodes.find("node-1").unwrap().status,
            node::NodeStatus::Online
        );
        assert_eq!(app.toasts.len(), 1);

        app.node_health
            .record_failure_at("node-1", "timeout", 1_030);
        app.sync_node_health();
        assert_eq!(
            app.toasts.len(),
            2,
            "a new offline transition gets a new notice"
        );
    }

    #[test]
    fn server_update_targets_include_servers_on_online_nodes_and_skip_offline_ones() {
        let ctx = egui::Context::default();
        let mut config = AppConfig::default();
        let mut local = crate::model::ServerConfig::new("Local", std::path::PathBuf::from("local"));
        local.id = "local".to_string();
        let mut remote =
            crate::model::ServerConfig::new("Remote", std::path::PathBuf::from("remote"));
        remote.id = "remote".to_string();
        remote.node_id = "node-1".to_string();
        let mut offline =
            crate::model::ServerConfig::new("Offline", std::path::PathBuf::from("offline"));
        offline.id = "offline".to_string();
        offline.node_id = "node-2".to_string();
        config.servers = vec![local, remote, offline];
        let mut app = App::with_config(&ctx, config);
        app.nodes.nodes.push(node_record());
        let mut down = node_record();
        down.id = "node-2".to_string();
        down.name = "Offline box".to_string();
        down.status = node::NodeStatus::Offline;
        app.nodes.nodes.push(down);

        let targets = app.server_update_targets();
        let ids: Vec<&str> = targets
            .iter()
            .map(|(server, _)| server.id.as_str())
            .collect();
        assert_eq!(ids, vec!["local", "remote"]);
        assert!(targets[0].1.is_none(), "local servers use their folder");
        assert!(targets[1].1.is_some(), "remote servers use their node");
    }
}
