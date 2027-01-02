//! Permission-checked panel operations shared by the web panel.
//!
//! The HTTP handlers in [`crate::panel_web`] never touch desktop state or the
//! desktop `App`. They authenticate a web session, then call these functions,
//! which reuse [`PanelData::server_access`], the [`Node`] trait and the central
//! panel document for audit and backup metadata.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::audit::{self, AuditEntry};
use crate::backup::{ArchiveContext, BackupInfo, Reason, Retention};
use crate::content_install::{self, InstallContentKind};
use crate::content_source::{self, ContentKind, SearchRequest, Sort};
use crate::crash::CrashExplanation;
use crate::files::{self, EntryKind};
use crate::loader::{self, ServerFlavor};
use crate::migration::{self, ContentAction, ContentOutcome, Report, Software};
use crate::minecraft::{self, Properties, VersionEntry};
use crate::model::ServerConfig;
use crate::node::{
    BackupCreateRequest, BackupPruneRequest, BackupRestoreRequest, ConsoleLine, FileUploadRequest,
    InstallFileRequest, InstallJavaRequest, MigrateRequest, ModrinthInstallRequest, Node,
    NodeHealth, NodeHealthInfo, NodeHeartbeatRequest, NodeHeartbeatResponse, NodeOfflineRequest,
    NodeOfflineResponse, NodeRegisterRequest, NodeRegisterResponse, NodeReply, NodeRequest,
    NodeStats, NodeStatus, ProvisionRequest, StartRequest, NODE_HEARTBEAT_SECONDS,
    NODE_HEARTBEAT_TIMEOUT_SECONDS,
};
use crate::panel::{self, PanelData};
use crate::preflight;
use crate::presets;
use crate::runtime::{Status, StopOutcome};
use crate::schedule::{self, ServerSchedules};
use crate::users::{self, Role, ServerAccess, ServerRole, ShareLevel, UserAccount, UserStore};
use crate::wizard;

/// Failure from a panel operation, with the HTTP status the web layer uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelError {
    BadRequest(String),
    Unauthorized(String),
    Forbidden(String),
    NotFound(String),
    Conflict(String),
    PayloadTooLarge(String),
    Unavailable(String),
    Internal(String),
}

impl PanelError {
    pub fn status(&self) -> u16 {
        match self {
            Self::BadRequest(_) => 400,
            Self::Unauthorized(_) => 401,
            Self::Forbidden(_) => 403,
            Self::NotFound(_) => 404,
            Self::Conflict(_) => 409,
            Self::PayloadTooLarge(_) => 413,
            Self::Unavailable(_) => 503,
            Self::Internal(_) => 500,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::BadRequest(message)
            | Self::Unauthorized(message)
            | Self::Forbidden(message)
            | Self::NotFound(message)
            | Self::Conflict(message)
            | Self::PayloadTooLarge(message)
            | Self::Unavailable(message)
            | Self::Internal(message) => message,
        }
    }
}

impl fmt::Display for PanelError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for PanelError {}

/// The one storage seam for panel operations. The web binary uses
/// [`FsPanelStore`], which reads and updates the same versioned `config.json`
/// document as the desktop app. Tests use [`MemoryPanelStore`].
pub trait PanelStore: Send + Sync {
    fn load(&self) -> Result<PanelData, String>;
    fn update(
        &self,
        change: &mut dyn FnMut(&mut PanelData) -> Result<(), String>,
    ) -> Result<PanelData, String>;
}

/// Panel document on disk, written through the panel core's atomic update.
pub struct FsPanelStore {
    dir: PathBuf,
    lock: Mutex<()>,
}

impl FsPanelStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            lock: Mutex::new(()),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

impl PanelStore for FsPanelStore {
    fn load(&self) -> Result<PanelData, String> {
        panel::load_from(&self.dir)
    }

    fn update(
        &self,
        change: &mut dyn FnMut(&mut PanelData) -> Result<(), String>,
    ) -> Result<PanelData, String> {
        let _guard = self.lock.lock().unwrap_or_else(|error| error.into_inner());
        panel::update(&self.dir, |data| change(data))
    }
}

/// In-memory panel store for headless handler tests. A failed change leaves the
/// previous document untouched, like the atomic file store.
pub struct MemoryPanelStore {
    data: Mutex<PanelData>,
}

impl MemoryPanelStore {
    pub fn new(data: PanelData) -> Self {
        Self {
            data: Mutex::new(data),
        }
    }

    pub fn snapshot(&self) -> PanelData {
        self.data
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

impl PanelStore for MemoryPanelStore {
    fn load(&self) -> Result<PanelData, String> {
        Ok(self.snapshot())
    }

    fn update(
        &self,
        change: &mut dyn FnMut(&mut PanelData) -> Result<(), String>,
    ) -> Result<PanelData, String> {
        let mut guard = self.data.lock().unwrap_or_else(|error| error.into_inner());
        let mut next = guard.clone();
        change(&mut next)?;
        *guard = next.clone();
        Ok(next)
    }
}

/// Resolves the node that runs a server. Local mode returns the same node for
/// every server; the web binary routes enrolled remote servers to a remote node.
pub trait ServerNodes: Send + Sync {
    fn node_for(&self, server: &ServerConfig) -> Result<Arc<dyn Node>, String>;
    /// Resolves one node id for node capacity and provisioning. The local node
    /// id and an empty id both address the local node.
    fn node_for_id(&self, node_id: &str) -> Result<Arc<dyn Node>, String>;
    /// Runs the cheap health probe even when the stored record is offline. The
    /// default works for simple single-node setups.
    fn probe_node(&self, node_id: &str) -> Result<NodeHealthInfo, String> {
        self.node_for_id(node_id)?.health()
    }
    fn local_node_id(&self) -> String;

    /// Name of the node shown in the web server list.
    fn node_label(&self, server: &ServerConfig) -> String {
        let node_id = server.node_id.trim();
        if server.is_local_node(&self.local_node_id()) || node_id.is_empty() {
            "This computer".to_string()
        } else {
            node_id.to_string()
        }
    }

    /// A plain reason when server actions cannot run on this server's node
    /// yet. `None` means the node can receive actions.
    fn action_unavailable_reason(&self, server: &ServerConfig) -> Option<String> {
        let _ = server;
        None
    }
}

/// Local-only node directory, used by tests and single-machine setups.
pub struct LocalNodes {
    node: Arc<dyn Node>,
}

impl LocalNodes {
    pub fn new(node: Arc<dyn Node>) -> Self {
        Self { node }
    }
}

impl ServerNodes for LocalNodes {
    fn node_for(&self, _server: &ServerConfig) -> Result<Arc<dyn Node>, String> {
        Ok(Arc::clone(&self.node))
    }

    fn node_for_id(&self, node_id: &str) -> Result<Arc<dyn Node>, String> {
        if node_id.trim().is_empty() || node_id.trim() == crate::node::LOCAL_NODE_ID {
            Ok(Arc::clone(&self.node))
        } else {
            Err(format!("The node {node_id} is not enrolled."))
        }
    }

    fn local_node_id(&self) -> String {
        crate::node::LOCAL_NODE_ID.to_string()
    }
}

/// One account row for the owner/admin accounts view and the signed-in user's
/// own account area. Last seen is derived from the shared audit history, so no
/// separate timestamp has to be migrated on existing accounts.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct AccountSummary {
    pub id: String,
    pub username: String,
    pub role: String,
    pub created_at: i64,
    pub last_seen_at: Option<i64>,
    pub enabled: bool,
    pub password_set: bool,
    pub must_change_password: bool,
    pub two_factor: bool,
}

/// One account with access to a server, for the sharing section.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ShareSummary {
    pub user_id: String,
    pub username: String,
    pub access: ShareLevel,
    pub access_label: String,
}

/// One account that can be given access to a server.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ShareCandidate {
    pub id: String,
    pub username: String,
    pub role: String,
}

/// Sharing state of one server as shown to an owner or admin.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct SharingView {
    pub server_id: String,
    pub owner_id: String,
    pub owner_name: String,
    pub shares: Vec<ShareSummary>,
    pub users: Vec<ShareCandidate>,
}

/// One account with access to a server and its per-server role.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct MemberSummary {
    pub user_id: String,
    pub username: String,
    pub role: ServerRole,
    pub role_label: String,
    pub is_server_owner: bool,
    pub last_owner: bool,
    pub can_change_role: bool,
    pub can_remove: bool,
}

/// One pending one-time server invite. The code itself is never listed.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct MemberInviteSummary {
    pub id: String,
    pub username: String,
    pub role: ServerRole,
    pub role_label: String,
    pub created_at: i64,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ServerRoleInfo {
    pub role: ServerRole,
    pub label: String,
    pub description: String,
    pub can_start_stop: bool,
    pub can_commands: bool,
    pub can_files: bool,
    pub can_settings: bool,
    pub can_manage_users: bool,
}

/// Users and roles of one server as shown in the panel.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct MembersView {
    pub server_id: String,
    pub server_name: String,
    pub actor_user_id: String,
    pub actor_role: ServerRole,
    pub actor_role_label: String,
    pub can_manage_users: bool,
    pub can_manage: bool,
    pub members: Vec<MemberSummary>,
    pub invites: Vec<MemberInviteSummary>,
    pub candidates: Vec<ShareCandidate>,
    pub roles: Vec<ServerRoleInfo>,
}

/// Raw invite code and path returned once at creation.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct InviteCreatedView {
    pub code: String,
    pub path: String,
    pub invite: MemberInviteSummary,
    pub view: MembersView,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct InviteAcceptedView {
    pub server_id: String,
    pub server_name: String,
    pub role: ServerRole,
    pub role_label: String,
}

/// One read-only API key row. The hash and raw token never leave the server.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ApiKeySummary {
    pub id: String,
    pub label: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    pub expires_at: Option<i64>,
}

/// Secret, `otpauth://` URI and inline QR SVG for a pending two-factor setup.
/// Returned once.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct TotpSetup {
    pub secret: String,
    pub uri: String,
    pub qr_svg: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ServerSummary {
    pub id: String,
    pub name: String,
    pub node_id: String,
    pub node_name: String,
    pub node_local: bool,
    pub version: String,
    pub software: String,
    pub folder: String,
    pub port: u16,
    pub memory_mb: u32,
    pub java_major: Option<u32>,
    pub players_online: Option<u32>,
    pub players_max: Option<u32>,
    pub status: String,
    pub status_label: String,
    pub running: bool,
    pub active: bool,
    pub access: String,
    pub can_control: bool,
    pub can_settings: bool,
    pub can_manage: bool,
    pub error: Option<String>,
    /// Set when start, stop, restart, kill or console actions cannot run on
    /// the server's node. The web UI disables those controls with this text.
    pub action_unavailable_reason: Option<String>,
    /// True when the server folder has a server-icon.png for the header.
    pub has_icon: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ActionView {
    pub ok: bool,
    pub message: String,
    pub status: String,
    pub status_label: String,
    pub running: bool,
    pub active: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ConsoleView {
    pub status: String,
    pub status_label: String,
    pub running: bool,
    pub active: bool,
    /// True only when the account has control and the server is online and
    /// ready for console commands.
    pub can_send: bool,
    pub lines: Vec<ConsoleLine>,
    pub cursor: u64,
    pub reset: bool,
    /// Plain-language crash explanation for a stopped server, when the files
    /// in its folder show a crash.
    pub crash: Option<CrashView>,
}

/// Crash explanation as shown in the web panel's Live console card.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct CrashView {
    pub title: String,
    pub what_happened: String,
    pub what_to_do: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct FileView {
    pub name: String,
    pub path: String,
    pub kind: String,
    pub is_dir: bool,
    pub size: u64,
    /// Unix seconds, when the node reports a modification time.
    pub modified: Option<u64>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct FileContent {
    pub path: String,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ExtractView {
    pub path: String,
    pub entries: u32,
    pub bytes: u64,
}

/// Result of installing one plugin or mod file from a path on the node.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct FileInstallView {
    pub path: String,
    pub name: String,
    pub destination: String,
    pub replaced: bool,
}

/// Whether the server folder has a server-icon.png after a change.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct IconView {
    pub has_icon: bool,
}

/// The server list MOTD for the Settings editor. `motd` keeps the § codes and
/// the two real line breaks; the warnings and line lengths are computed here
/// with the same helpers the desktop Server list card uses.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct MotdView {
    pub motd: String,
    pub warnings: Vec<String>,
    pub line1_len: usize,
    pub line2_len: usize,
    pub line_limit: usize,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct BackupView {
    pub name: String,
    pub size: u64,
    pub created: String,
    pub reason: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct FileChunkView {
    pub path: String,
    pub offset: u64,
    pub total: u64,
    pub data: String,
    pub eof: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct FileUploadView {
    pub path: String,
    pub size: u64,
    pub done: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct RestoreView {
    pub worlds: Vec<String>,
    pub before: Option<String>,
    pub progress: Vec<String>,
    /// The panel stopped a running server before restoring.
    pub stopped_server: bool,
    /// The panel started the server again after restoring.
    pub restarted_server: bool,
    /// Why the restarted server did not accept the start request, if any.
    pub start_error: Option<String>,
}

/// Temporary world ZIP prepared for a direct browser download.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct WorldDownloadView {
    pub name: String,
    pub size: u64,
    pub running: bool,
}

/// One panel access token row. The hash and raw token never leave the server.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct AccessTokenView {
    pub id: String,
    pub label: String,
    pub created_by: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    pub expires_at: Option<i64>,
}

/// One active web session in the who-is-signed-in list.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct SessionView {
    pub id: String,
    pub user_id: String,
    pub username: String,
    pub role: String,
    pub ip: String,
    pub user_agent: String,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub expires_at: i64,
    pub via: String,
    pub current: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct PruneView {
    pub removed: usize,
    pub cleanup_error: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct NodeStatsView {
    pub cpu_percent: Option<f32>,
    pub memory_used_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    pub disk_free_bytes: Option<u64>,
}

impl From<NodeStats> for NodeStatsView {
    fn from(stats: NodeStats) -> Self {
        Self {
            cpu_percent: stats.cpu_percent,
            memory_used_bytes: stats.memory_used_bytes,
            memory_total_bytes: stats.memory_total_bytes,
            disk_free_bytes: stats.disk_free_bytes,
        }
    }
}

/// Live host values of one node plus its highest CPU and memory readings
/// since the panel process started.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct DashboardNodeSummary {
    pub id: String,
    pub name: String,
    pub local: bool,
    pub status: String,
    pub cpu_percent: Option<f32>,
    pub cpu_peak_percent: Option<f32>,
    pub memory_used_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    pub memory_peak_bytes: Option<u64>,
    pub disk_free_bytes: Option<u64>,
    pub servers_total: u32,
    pub servers_running: u32,
}

/// Panel-wide overview for the server library. Server counts cover only the
/// servers the signed-in account can view. Host load and peaks cover the local
/// node and all remote nodes and stay `None` for accounts that may not manage
/// nodes, like the Nodes page.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct DashboardView {
    pub can_view_host: bool,
    pub servers_total: u32,
    pub servers_running: u32,
    pub servers_offline: u32,
    pub players_online: Option<u32>,
    pub nodes_online: u32,
    pub nodes_total: u32,
    pub cpu_percent: Option<f32>,
    pub cpu_peak_percent: Option<f32>,
    pub memory_used_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    pub memory_peak_bytes: Option<u64>,
    pub disk_free_bytes: Option<u64>,
    pub nodes: Vec<DashboardNodeSummary>,
    pub sampled_at: i64,
}

/// Highest CPU percent and used memory of one scope (one node or the total).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct DashboardPeakPair {
    cpu_percent: Option<f32>,
    memory_used_bytes: Option<u64>,
}

impl DashboardPeakPair {
    /// Folds one reading into the peak. Missing values change nothing, and a
    /// lower reading never replaces a higher peak.
    fn observe(&mut self, cpu_percent: Option<f32>, memory_used_bytes: Option<u64>) {
        if let Some(cpu) = cpu_percent {
            self.cpu_percent = Some(self.cpu_percent.map_or(cpu, |peak| peak.max(cpu)));
        }
        if let Some(memory) = memory_used_bytes {
            self.memory_used_bytes = Some(
                self.memory_used_bytes
                    .map_or(memory, |peak| peak.max(memory)),
            );
        }
    }
}

/// In-memory peak tracker behind the dashboard. A new tracker starts empty, so
/// restarting the panel resets every peak like closing the desktop app does.
#[derive(Clone, Debug, Default)]
struct DashboardPeakTracker {
    total: DashboardPeakPair,
    nodes: std::collections::HashMap<String, DashboardPeakPair>,
}

impl DashboardPeakTracker {
    fn observe_node(
        &mut self,
        node_id: &str,
        cpu_percent: Option<f32>,
        memory_used_bytes: Option<u64>,
    ) -> DashboardPeakPair {
        let pair = self.nodes.entry(node_id.to_string()).or_default();
        pair.observe(cpu_percent, memory_used_bytes);
        *pair
    }

    fn observe_total(
        &mut self,
        cpu_percent: Option<f32>,
        memory_used_bytes: Option<u64>,
    ) -> DashboardPeakPair {
        self.total.observe(cpu_percent, memory_used_bytes);
        self.total
    }

    #[cfg(test)]
    fn node_peaks(&self, node_id: &str) -> DashboardPeakPair {
        self.nodes.get(node_id).copied().unwrap_or_default()
    }
}

/// One node row as the dashboard reads it: identity, live status and stats,
/// plus the node handle for counting its running servers.
struct DashboardNodeSource {
    id: String,
    name: String,
    local: bool,
    status: String,
    stats: NodeStats,
    node: Option<Arc<dyn Node>>,
}

/// One server's consumption against its own configured limits. Missing values
/// stay `None`; the UI shows a dash instead of inventing a number.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ResourceUsageView {
    pub ram_limit_mb: u32,
    pub cpu_cores: u32,
    pub disk_limit_mb: u64,
    pub ram_used_bytes: Option<u64>,
    pub disk_used_bytes: Option<u64>,
    pub ram_percent: Option<f32>,
    pub disk_percent: Option<f32>,
    pub ram_warning: bool,
    pub disk_warning: bool,
    pub disk_near_limit: bool,
    pub warnings: Vec<String>,
}

/// Sum of the servers assigned to one node, compared with the sum of their
/// configured limits. Used by the node overview cards.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct NodeServerUsageView {
    pub ram_used_bytes: Option<u64>,
    pub ram_limit_bytes: u64,
    pub disk_used_bytes: Option<u64>,
    pub disk_limit_bytes: u64,
    pub ram_percent: Option<f32>,
    pub disk_percent: Option<f32>,
    pub ram_warning: bool,
    pub disk_warning: bool,
    pub resource_warning: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct NodeView {
    pub id: String,
    pub name: String,
    pub local: bool,
    pub status: String,
    pub address: String,
    /// Last successful health answer (unix seconds).
    pub last_seen: i64,
    pub agent_version: String,
    /// Platform label such as `Windows`, `Linux` or `Android`.
    #[serde(default)]
    pub platform: String,
    pub stats: NodeStatsView,
    /// Number of servers reported by the node heartbeat.
    pub server_count: u32,
    /// Server names from the last heartbeat.
    pub servers: Vec<String>,
    /// Consumption of the servers on this node against their configured limits.
    pub server_usage: NodeServerUsageView,
    /// Endpoint port configured for this node.
    pub port: u16,
    /// Configured capacity values. Zero means not configured.
    pub total_ram_mb: u64,
    pub total_disk_mb: u64,
    pub max_servers: u32,
    /// Servers assigned to this node in the central server list.
    pub assigned_servers: u32,
    /// Assigned servers whose process currently reports running.
    pub running_servers: u32,
    pub used_ram_mb: u64,
    pub used_disk_mb: u64,
    /// Capacity still free for new servers. None when the node did not report
    /// enough information to calculate it.
    pub free_ram_mb: Option<u64>,
    pub free_disk_mb: Option<u64>,
    pub can_remove: bool,
    pub remove_blocked_reason: Option<String>,
}

/// Input for creating or editing a remote node from the web panel.
#[derive(Clone, Debug, Default)]
pub struct NodeInput {
    pub node_id: String,
    pub name: String,
    pub address: String,
    pub port: u16,
    /// Optional raw access token. Empty keeps the current token on edit and
    /// generates a fresh token on create.
    pub token: String,
    pub total_ram_mb: u64,
    pub total_disk_mb: u64,
    pub max_servers: u32,
}

/// Saved node settings. The raw token is present only when the server
/// generated a fresh one during creation.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct SavedNodeView {
    pub node_id: String,
    pub name: String,
    pub address: String,
    pub port: u16,
    pub total_ram_mb: u64,
    pub total_disk_mb: u64,
    pub max_servers: u32,
    pub token: Option<String>,
    pub heartbeat_seconds: u32,
    pub timeout_seconds: i64,
}

/// In-app notifications for the web panel plus the shared switches.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct NotificationsView {
    pub items: Vec<crate::notify::Notification>,
    pub unread: usize,
    pub settings: crate::notify::NotificationSettings,
    pub can_manage: bool,
}

/// Result of a manual node connection test.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct NodeConnectionTestView {
    pub node_id: String,
    pub name: String,
    pub result: String,
    pub ok: bool,
    pub message: String,
    pub agent_version: String,
    pub protocol_version: u32,
    pub last_contact: i64,
}

/// State of the short node pairing code shown on the main computer. The raw
/// code lives only in memory while the panel runs.
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct PairingCodeView {
    /// True while a code was created in this panel process, even if it has
    /// already been used or expired. The browser keeps showing it until the
    /// owner closes the pairing box or creates a new code.
    pub has_code: bool,
    /// `idle`, `active`, `used`, `expired` or `missing`.
    pub state: String,
    pub display_code: String,
    pub expires_at: i64,
    pub remaining_secs: i64,
}

/// Result of disabling or enabling one remote node.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct NodeStateView {
    pub node_id: String,
    pub name: String,
    /// `disabled` or `offline`.
    pub status: String,
    pub message: String,
}

/// Connection of this panel computer as a node of another main computer, as
/// saved in `node_agent.json` and run by the panel's outbound node agent.
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct NodeRoleView {
    pub paired: bool,
    pub name: String,
    pub panel_url: String,
    pub node_id: String,
    /// True while this panel process runs the outbound node agent.
    pub running: bool,
}

/// State kept in memory while the owner shows a node pairing code: the raw
/// code (never written to disk) and the gateway that answers pairing requests.
#[derive(Default)]
struct PanelPairing {
    gateway: Option<crate::node::PairingGateway>,
    offer: Option<crate::node::IssuedPanelPairing>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct NodeCapacityNumbers {
    total_ram_mb: u64,
    total_disk_mb: u64,
    max_servers: u32,
    assigned_servers: u32,
    used_ram_mb: u64,
    used_disk_mb: u64,
    free_ram_mb: Option<u64>,
    free_disk_mb: Option<u64>,
}

fn server_belongs_to_node(server: &ServerConfig, node_id: &str, local_id: &str) -> bool {
    let assigned = server.node_id.trim();
    assigned == node_id || (node_id == local_id && assigned.is_empty())
}

fn node_capacity_numbers(
    record: Option<&crate::node::NodeRecord>,
    stats: &NodeStats,
    servers: &[ServerConfig],
    node_id: &str,
    local_id: &str,
) -> NodeCapacityNumbers {
    let assigned: Vec<&ServerConfig> = servers
        .iter()
        .filter(|server| server_belongs_to_node(server, node_id, local_id))
        .collect();
    let used_ram_mb: u64 = assigned
        .iter()
        .map(|server| u64::from(server.memory_max_mb))
        .sum();
    let used_disk_mb: u64 = assigned.iter().map(|server| server.disk_limit_mb).sum();
    let live_ram_mb = stats
        .memory_total_bytes
        .map(|bytes| bytes / (1024 * 1024))
        .unwrap_or(0);
    let live_free_disk_mb = stats.disk_free_bytes.map(|bytes| bytes / (1024 * 1024));
    let total_ram_mb = record
        .map(|record| record.total_ram_mb)
        .filter(|value| *value > 0)
        .unwrap_or(live_ram_mb);
    let total_disk_mb = record
        .map(|record| record.total_disk_mb)
        .filter(|value| *value > 0)
        .unwrap_or(0);
    let free_ram_mb = (total_ram_mb > 0).then(|| total_ram_mb.saturating_sub(used_ram_mb));
    let free_disk_mb = if total_disk_mb > 0 {
        Some(total_disk_mb.saturating_sub(used_disk_mb))
    } else {
        live_free_disk_mb
    };
    NodeCapacityNumbers {
        total_ram_mb,
        total_disk_mb,
        max_servers: record.map(|record| record.max_servers).unwrap_or(0),
        assigned_servers: assigned.len() as u32,
        used_ram_mb,
        used_disk_mb,
        free_ram_mb,
        free_disk_mb,
    }
}

fn node_capacity_problem(
    name: &str,
    capacity: &NodeCapacityNumbers,
    memory_mb: u32,
) -> Option<String> {
    if capacity.max_servers > 0 && capacity.assigned_servers >= capacity.max_servers {
        return Some(format!(
            "Node {name} already has its maximum of {} servers.",
            capacity.max_servers
        ));
    }
    if let Some(free) = capacity.free_ram_mb {
        if u64::from(memory_mb) > free {
            return Some(format!(
                "Node {name} has only {free} MB free RAM; {memory_mb} MB is needed."
            ));
        }
    }
    if let Some(free) = capacity.free_disk_mb {
        if free < crate::preflight::MIN_FREE_DISK_MB {
            return Some(format!(
                "Node {name} has only {free} MB free disk; at least {} MB is needed.",
                crate::preflight::MIN_FREE_DISK_MB
            ));
        }
    }
    None
}

fn validate_node_input(input: &NodeInput) -> Result<(String, String, String), PanelError> {
    let name = input.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 80 {
        return Err(PanelError::BadRequest(
            "Enter a node name with at most 80 characters.".to_string(),
        ));
    }
    let address = input.address.trim().to_string();
    if address.is_empty()
        || address.len() > 255
        || address
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(PanelError::BadRequest(
            "Enter the node address without spaces, for example 192.168.1.20 or https://node.example."
                .to_string(),
        ));
    }
    if input.port == 0 && !crate::node::address_has_port(&address) {
        return Err(PanelError::BadRequest(
            "Enter a port between 1 and 65535.".to_string(),
        ));
    }
    if input.total_ram_mb > 4_194_304 {
        return Err(PanelError::BadRequest(
            "Total RAM can be at most 4194304 MB.".to_string(),
        ));
    }
    if input.total_disk_mb > 1_073_741_824 {
        return Err(PanelError::BadRequest(
            "Total disk space can be at most 1073741824 MB.".to_string(),
        ));
    }
    if input.max_servers > 10_000 {
        return Err(PanelError::BadRequest(
            "Maximum servers can be at most 10000.".to_string(),
        ));
    }
    let token = input.token.trim().to_string();
    if token.len() > 256 || token.chars().any(char::is_control) {
        return Err(PanelError::BadRequest(
            "The access token is too long or contains invalid characters.".to_string(),
        ));
    }
    Ok((name, address, token))
}

/// Raw token returned once after a panel token rotation.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct RotatedNodeToken {
    pub node_id: String,
    pub name: String,
    pub token: String,
    pub heartbeat_seconds: u32,
    pub timeout_seconds: i64,
}

/// Result of removing one remote node record.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct RemovedNodeView {
    pub node_id: String,
    pub name: String,
}

/// Input for creating a server on a chosen node through the web panel.
#[derive(Clone, Debug)]
pub struct ProvisionInput {
    pub node_id: String,
    pub name: String,
    pub software: String,
    pub version: String,
    pub port: u16,
    pub memory_mb: u32,
    pub folder: String,
    pub players: Option<u32>,
    pub motd: Option<String>,
    pub accept_eula: Option<bool>,
    pub start_after: Option<bool>,
}

/// Input for the same pre-creation checks the desktop Server Assistant and
/// `crafthost create` run. All fields match the web create form.
#[derive(Clone, Debug)]
pub struct PreflightInput {
    pub node_id: String,
    pub name: String,
    pub software: String,
    pub version: String,
    pub port: u16,
    pub memory_mb: u32,
    pub folder: String,
    pub players: Option<u32>,
    pub accept_eula: Option<bool>,
}

/// One clickable fix, with the same label the desktop assistant and CLI use.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct PreflightFixView {
    pub action: String,
    pub label: String,
    pub value: Option<u32>,
}

/// One preflight row: title, plain-language detail and optional fix.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct PreflightFindingView {
    pub kind: String,
    pub title: String,
    pub severity: String,
    pub detail: String,
    pub fix: Option<PreflightFixView>,
}

/// Result of the web panel preflight checks before creation.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct PreflightView {
    pub findings: Vec<PreflightFindingView>,
    pub can_create: bool,
    pub name_error: Option<String>,
    pub version_error: Option<String>,
    pub remote: bool,
    pub recommended_memory_mb: u32,
    pub suggested_port: Option<u16>,
}

/// Starter values for the web panel create form. The latest stable Minecraft
/// release is filled in when the version list is available.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct CreateDefaultsView {
    pub version: Option<String>,
    pub note: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ProvisionView {
    pub id: String,
    pub name: String,
    pub node_id: String,
    pub dir: String,
    pub software: String,
    pub version: String,
    pub port: u16,
    pub memory_mb: u32,
    pub progress: Vec<String>,
    pub started: bool,
    pub start_error: Option<String>,
}

/// One selectable Minecraft version for the web switch dialog.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct SwitchVersionView {
    pub id: String,
    pub kind: String,
}

/// State and choices for switching one server's software or version.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct SwitchOptionsView {
    pub id: String,
    pub name: String,
    pub software: String,
    pub version: String,
    pub running: bool,
    pub pro_mode: bool,
    pub can_switch: bool,
    pub reason: Option<String>,
    pub source_software: String,
    pub source_supported: bool,
    pub requires_loader_replacement: bool,
    pub source_warning: Option<String>,
    pub world_version: Option<String>,
    pub requires_downgrade: bool,
    pub downgrade_warning: Option<String>,
    pub targets: Vec<String>,
    pub versions: Vec<SwitchVersionView>,
}

/// Input for one web-panel switch.
#[derive(Clone, Debug, Default)]
pub struct SwitchInput {
    pub software: String,
    pub version: String,
    pub accept_loader_replacement: bool,
    pub accept_downgrade: bool,
}

/// Counts by result in one switch report.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct SwitchSummary {
    pub changed: usize,
    pub kept: usize,
    pub disabled: usize,
    pub skipped: usize,
}

/// One plugin or mod row in the web switch report.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct SwitchContentRow {
    pub file: String,
    pub project: String,
    pub action: String,
    pub action_label: String,
    pub reason: String,
    pub new_file: Option<String>,
}

/// Serializable switch report shown in the web panel.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct SwitchReportView {
    pub source_version: String,
    pub target_version: String,
    pub software: String,
    pub source_software: Option<String>,
    pub backup: String,
    pub previous_jar: Option<String>,
    pub target_jar: String,
    pub target_launch_args: String,
    pub loader_build: Option<String>,
    pub world_version: Option<String>,
    pub downgrade_warning: Option<String>,
    pub assets: migration::Assets,
    pub summary: SwitchSummary,
    pub content: Vec<SwitchContentRow>,
    pub notes: Vec<String>,
    pub completed_at_unix: u64,
}

/// Result of a completed web-panel switch.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct SwitchResultView {
    pub ok: bool,
    pub id: String,
    pub name: String,
    pub software: String,
    pub version: String,
    pub report: SwitchReportView,
}

fn parse_switch_software(value: &str) -> Option<Software> {
    Software::ALL
        .into_iter()
        .find(|software| software.label().eq_ignore_ascii_case(value.trim()))
}

fn switch_report_view(report: &Report) -> SwitchReportView {
    let count = |action: ContentAction| {
        report
            .content
            .iter()
            .filter(|outcome| outcome.action == action)
            .count()
    };
    let content = report
        .content
        .iter()
        .map(|outcome: &ContentOutcome| SwitchContentRow {
            file: outcome.file.clone(),
            project: outcome.project.clone(),
            action: outcome.action.label().to_string(),
            action_label: outcome.action.label().to_string(),
            reason: outcome.reason.clone(),
            new_file: outcome.new_file.clone(),
        })
        .collect();
    SwitchReportView {
        source_version: report.source_version.clone(),
        target_version: report.target_version.clone(),
        software: report.software.label().to_string(),
        source_software: report
            .source_software
            .map(|source| source.label().to_string()),
        backup: report.backup.to_string_lossy().into_owned(),
        previous_jar: report
            .previous_jar
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned()),
        target_jar: report.target_jar.clone(),
        target_launch_args: report.target_launch_args.clone(),
        loader_build: report.loader_build.clone(),
        world_version: report.world_version.clone(),
        downgrade_warning: report.downgrade_warning.clone(),
        assets: report.assets.clone(),
        summary: SwitchSummary {
            changed: count(ContentAction::Moved),
            kept: count(ContentAction::Kept),
            disabled: count(ContentAction::Disabled),
            skipped: count(ContentAction::Skipped),
        },
        content,
        notes: report.notes.clone(),
        completed_at_unix: report.completed_at_unix,
    }
}

fn status_key(status: Status) -> &'static str {
    match status {
        Status::Stopped => "stopped",
        Status::StoppedUnexpectedly => "stopped_unexpectedly",
        Status::Starting => "starting",
        Status::Running => "running",
        Status::RunningUntracked => "running_untracked",
        Status::Stopping => "stopping",
    }
}

fn missing_java_message(server_name: &str) -> String {
    format!(
        "{server_name} needs Java, but no Java runtime was found on the node. Open this server's Startup tab and click Install Java, or set the Java path in the desktop app."
    )
}

fn status_is_running(status: Status) -> bool {
    matches!(status, Status::Running | Status::RunningUntracked)
}

fn access_label(access: ServerAccess) -> &'static str {
    access.label()
}

fn path_display(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Records a node offline or online notification on panel-wide node events.
fn push_node_status_notification(
    cfg: &mut crate::model::AppConfig,
    now: i64,
    node_id: &str,
    name: &str,
    online: bool,
    detail: Option<&str>,
) {
    let (title, text, state) = if online {
        (
            format!("Node online: {name}"),
            detail
                .unwrap_or("The node answers again. Its servers can be controlled.")
                .to_string(),
            "online",
        )
    } else {
        (
            format!("Node offline: {name}"),
            detail
                .unwrap_or("The node did not answer. Its servers keep their last known state.")
                .to_string(),
            "offline",
        )
    };
    crate::notify::push(
        cfg,
        now,
        crate::notify::NotificationKind::Node,
        "",
        name,
        &title,
        &text,
        &format!("node-{node_id}-{state}-{}", now / 60),
    );
}

/// Validates a path from the web API before it reaches the node. The node's
/// own file functions also canonicalise and reject escapes; this second check
/// refuses parent components, absolute paths, drive prefixes and alternate
/// Windows separators before any node work starts.
pub fn safe_relative_path(value: &str) -> Result<PathBuf, PanelError> {
    if value.is_empty() {
        return Ok(PathBuf::new());
    }
    if value.len() > 4096 {
        return Err(PanelError::BadRequest("That path is too long.".to_string()));
    }
    if value.contains('\0') || value.contains('\\') {
        return Err(PanelError::BadRequest(
            "That path is outside the server folder.".to_string(),
        ));
    }
    if value.starts_with('/') || value.contains(':') {
        return Err(PanelError::BadRequest(
            "That path is outside the server folder.".to_string(),
        ));
    }
    let mut relative = PathBuf::new();
    for segment in value.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(PanelError::BadRequest(
                "That path is outside the server folder.".to_string(),
            ));
        }
        relative.push(segment);
    }
    Ok(relative)
}

fn map_file_error(error: String) -> PanelError {
    let error = files::with_storage_hint(error);
    let lower = error.to_ascii_lowercase();
    if lower.contains("outside the server folder") {
        PanelError::BadRequest(error)
    } else if lower.contains("no such file")
        || lower.contains("not found")
        || lower.contains("could not open")
    {
        PanelError::NotFound(error)
    } else if lower.contains("changed on disk") {
        PanelError::Conflict(error)
    } else {
        PanelError::BadRequest(error)
    }
}

fn backup_view(info: &BackupInfo) -> BackupView {
    BackupView {
        name: info.name.clone(),
        size: info.size,
        created: info.created.clone(),
        reason: info.reason.label().to_string(),
        sha256: info.sha256.clone(),
    }
}

/// Service layer reused by the web panel. Every method takes the signed-in
/// account id, loads a fresh panel document and applies
/// [`PanelData::server_access`] before touching the node.
#[derive(Clone)]
pub struct PanelService {
    store: Arc<dyn PanelStore>,
    nodes: Arc<dyn ServerNodes>,
    node_health: Arc<NodeHealth>,
    modrinth_base: String,
    update_manifest_url: String,
    /// Optional fixed Minecraft version list for tests. Production reads the
    /// public Mojang manifest.
    switch_versions: Option<Vec<VersionEntry>>,
    /// Folder that holds the shared installed-content records. `None` in
    /// memory-only tests; the web binary passes its panel data folder.
    data_dir: Option<PathBuf>,
    /// One in-flight server action per server id, shared by request threads.
    busy_servers: Arc<Mutex<std::collections::HashSet<String>>>,
    /// Serializes pairing-code redemption so one code cannot be used twice.
    pairing_lock: Arc<Mutex<()>>,
    /// Runs the pairing gateway and keeps the raw pairing code in memory
    /// while the owner shows it in the web panel.
    pairing: Arc<Mutex<PanelPairing>>,
    /// Outbound node agent started by "Connect as node" in the web panel.
    node_agent: Arc<Mutex<Option<crate::node::RunningPairingAgent>>>,
    /// Tests start the pairing gateway on loopback with a free port instead
    /// of the fixed pairing port and the LAN address.
    pairing_loopback: bool,
    /// Content warnings collected at the last server start, keyed by server id.
    content_warnings: Arc<Mutex<std::collections::HashMap<String, ContentWarningsView>>>,
    /// Mojang face lookup for player heads. Tests replace it to stay offline.
    face_fetcher: crate::player_skin::SkinFetcher,
    /// Highest CPU and memory readings since this panel process started, per
    /// node and in total. The values stay in memory and reset on restart, like
    /// the desktop dashboard peaks.
    dashboard_peaks: Arc<Mutex<DashboardPeakTracker>>,
}

/// Removes the server id from the in-flight set even when the action fails.
struct ActionLock<'a> {
    busy: &'a Mutex<std::collections::HashSet<String>>,
    server_id: String,
}

impl Drop for ActionLock<'_> {
    fn drop(&mut self) {
        if let Ok(mut busy) = self.busy.lock() {
            busy.remove(&self.server_id);
        }
    }
}

impl PanelService {
    pub fn new(store: Arc<dyn PanelStore>, nodes: Arc<dyn ServerNodes>) -> Self {
        Self {
            store,
            nodes,
            node_health: Arc::new(NodeHealth::default()),
            modrinth_base: "https://api.modrinth.com/v2".to_string(),
            update_manifest_url: crate::update::default_manifest_url(),
            switch_versions: None,
            data_dir: None,
            busy_servers: Arc::new(Mutex::new(std::collections::HashSet::new())),
            pairing_lock: Arc::new(Mutex::new(())),
            pairing: Arc::new(Mutex::new(PanelPairing::default())),
            node_agent: Arc::new(Mutex::new(None)),
            pairing_loopback: false,
            content_warnings: Arc::new(Mutex::new(std::collections::HashMap::new())),
            face_fetcher: Arc::new(crate::player_skin::fetch_face_by_name),
            dashboard_peaks: Arc::new(Mutex::new(DashboardPeakTracker::default())),
        }
    }

    /// Replaces the Mojang face lookup. Web panel tests use it to stay offline.
    pub fn with_face_fetcher(mut self, fetcher: crate::player_skin::SkinFetcher) -> Self {
        self.face_fetcher = fetcher;
        self
    }

    /// Collects missing dependencies and wrong loader or version warnings for
    /// enabled mods and plugins, then stores the result for the panel.
    fn refresh_content_warnings(&self, server: &ServerConfig, node: &dyn Node) {
        let records = self.install_records(&server.id);
        let mut enabled_files: Vec<(InstallContentKind, String)> = Vec::new();
        for (folder, kind) in [
            ("mods", InstallContentKind::Mods),
            ("plugins", InstallContentKind::Plugins),
        ] {
            let entries = node
                .list_files(&server.dir, Path::new(folder))
                .unwrap_or_default();
            for entry in entries {
                if entry.kind != EntryKind::File {
                    continue;
                }
                let lower = entry.name.to_ascii_lowercase();
                if lower.ends_with(".disabled") {
                    continue;
                }
                if lower.ends_with(".jar") || lower.ends_with(".zip") {
                    enabled_files.push((kind, entry.name));
                }
            }
        }
        let mut warnings = crate::content_check::startup_warnings(
            &server.software,
            &server.version,
            &records,
            &enabled_files,
        );
        warnings.extend(crate::content_check::jar_mod_warnings(
            &server.dir,
            &enabled_files,
        ));
        let view = ContentWarningsView {
            server_id: server.id.clone(),
            checked_at: Some(content_install::now_unix()),
            warnings,
        };
        if let Ok(mut map) = self.content_warnings.lock() {
            map.insert(server.id.clone(), view);
        }
    }

    /// Returns the warnings collected at the last server start. Before the
    /// first start the list is empty and `checked_at` is null.
    pub fn content_warnings(
        &self,
        user_id: &str,
        server_id: &str,
    ) -> Result<ContentWarningsView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let cached = self
            .content_warnings
            .lock()
            .ok()
            .and_then(|map| map.get(&server.id).cloned());
        Ok(cached.unwrap_or(ContentWarningsView {
            server_id: server.id,
            checked_at: None,
            warnings: Vec::new(),
        }))
    }

    /// Uses the shared data folder for installed-content records and other
    /// desktop-compatible files. Without it, records stay empty and installs
    /// still work, but the source hint falls back to a local file.
    pub fn with_data_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.data_dir = Some(dir.into());
        self
    }

    /// Starts the pairing gateway on loopback with a free port. Tests use
    /// this so they never need the fixed pairing port or a LAN address.
    pub fn with_pairing_loopback(mut self) -> Self {
        self.pairing_loopback = true;
        self
    }

    fn records_path(&self, server_id: &str) -> Option<PathBuf> {
        self.data_dir
            .as_ref()
            .map(|dir| content_install::metadata_path(dir, server_id))
    }

    fn install_records(&self, server_id: &str) -> Vec<content_install::InstallRecord> {
        self.records_path(server_id)
            .map(|path| content_install::load_records(&path))
            .unwrap_or_default()
    }

    fn save_install_record(&self, server_id: &str, record: content_install::InstallRecord) {
        if let Some(path) = self.records_path(server_id) {
            let _ = content_install::record_install(&path, record);
        }
    }

    fn forget_install_record(&self, server_id: &str, folder: &str, file_name: &str) {
        let Some(path) = self.records_path(server_id) else {
            return;
        };
        let kind = if folder == "mods" {
            InstallContentKind::Mods
        } else {
            InstallContentKind::Plugins
        };
        let records = content_install::load_records(&path);
        let wanted = file_name.strip_suffix(".disabled").unwrap_or(file_name);
        let Some(record) = records.iter().find(|record| {
            let stored = record
                .file_name
                .strip_suffix(".disabled")
                .unwrap_or(&record.file_name);
            record.kind == kind && stored.eq_ignore_ascii_case(wanted)
        }) else {
            return;
        };
        let _ = content_install::remove_record(&path, &record.slug, kind);
    }

    fn lock_action(&self, server_id: &str) -> Result<ActionLock<'_>, PanelError> {
        let mut busy = self
            .busy_servers
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if !busy.insert(server_id.to_string()) {
            return Err(PanelError::Conflict(
                "An action is already in progress for this server. Wait for it to finish."
                    .to_string(),
            ));
        }
        Ok(ActionLock {
            busy: &self.busy_servers,
            server_id: server_id.to_string(),
        })
    }

    fn ensure_actions_available(&self, server: &ServerConfig) -> Result<(), PanelError> {
        if let Some(reason) = self.nodes.action_unavailable_reason(server) {
            return Err(PanelError::Conflict(reason));
        }
        Ok(())
    }

    /// Starts a server that already passed the control and node checks.
    fn start_on_node(
        &self,
        server: &ServerConfig,
        user: &UserAccount,
        node: &dyn Node,
    ) -> Result<ActionView, PanelError> {
        let current = node.status(&server.id);
        if current.is_active() {
            return Err(PanelError::Conflict(format!(
                "{} is already running.",
                server.name
            )));
        }
        let properties = Self::read_properties(node, server);
        let native = ServerFlavor::from_software(&server.software)
            .is_some_and(|flavor| flavor.is_native_binary());
        let (java, java_major) = if native {
            (String::new(), None)
        } else {
            Self::resolve_java(node, server).map_err(PanelError::Conflict)?
        };
        let port = if native {
            crate::software::configured_port(&server.dir, &server.software)
        } else {
            properties.port()
        };
        let request = StartRequest {
            config: server.clone(),
            java,
            java_major,
            port,
        };
        node.start(request).map_err(PanelError::Unavailable)?;
        self.refresh_content_warnings(server, node);
        self.record_audit(
            user,
            audit::action::SERVER_START,
            &server.name,
            "Start requested from the web panel",
        )?;
        let status = node.status(&server.id);
        Ok(ActionView {
            ok: true,
            message: format!("Start requested for {}.", server.name),
            status: status_key(status).to_string(),
            status_label: status.label().to_string(),
            running: status_is_running(status),
            active: status.is_active(),
        })
    }

    /// Uses a fixed Minecraft version list for the switch dialog. Tests use
    /// this to stay offline; production reads the public Mojang manifest.
    pub fn with_switch_versions(mut self, versions: Vec<VersionEntry>) -> Self {
        self.switch_versions = Some(versions);
        self
    }

    /// Points Modrinth lookups and downloads at another API base. Tests use a
    /// loopback stub; production keeps the public Modrinth v2 API.
    pub fn with_modrinth_base(mut self, base: impl Into<String>) -> Self {
        self.modrinth_base = base.into();
        self
    }

    /// Points the update check at another release manifest. Tests use a
    /// loopback stub; production keeps the public Crafthost manifest.
    pub fn with_update_manifest(mut self, url: impl Into<String>) -> Self {
        self.update_manifest_url = url.into();
        self
    }

    pub fn store(&self) -> Arc<dyn PanelStore> {
        Arc::clone(&self.store)
    }

    fn account_summary(data: &PanelData, user: &UserAccount) -> AccountSummary {
        let last_seen_at = data
            .audit
            .iter()
            .filter(|entry| entry.actor_id == user.id)
            .map(|entry| entry.at)
            .max();
        AccountSummary {
            id: user.id.clone(),
            username: user.username.clone(),
            role: user.role.label().to_string(),
            created_at: user.created_at,
            last_seen_at,
            enabled: user.is_enabled(),
            password_set: user.has_password(),
            must_change_password: user.needs_password_change(),
            two_factor: user.has_totp(),
        }
    }

    /// Lists every local account. Only owners and admins may see the list.
    pub fn list_accounts(&self, actor_id: &str) -> Result<Vec<AccountSummary>, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let actor = self.user(&data, actor_id)?;
        if actor.role == Role::User {
            return Err(PanelError::Forbidden(
                "Only owners and admins can see all accounts.".to_string(),
            ));
        }
        Ok(data
            .users
            .iter()
            .map(|user| Self::account_summary(&data, user))
            .collect())
    }

    /// Returns the signed-in user's own account details.
    pub fn own_account(&self, actor_id: &str) -> Result<AccountSummary, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, actor_id)?;
        Ok(Self::account_summary(&data, &user))
    }

    /// Returns the panel version and the release notes compiled into this
    /// build, so What's new works without a network connection.
    pub fn about(&self, user_id: &str) -> Result<AboutView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        self.user(&data, user_id)?;
        let notes = crate::changelog::RELEASES
            .iter()
            .map(|release| ReleaseNotesView {
                version: release.version.to_string(),
                items: release
                    .items
                    .iter()
                    .map(|item| (*item).to_string())
                    .collect(),
            })
            .collect();
        Ok(AboutView {
            version: crate::version::VERSION.to_string(),
            is_beta: crate::version::is_prerelease(),
            channel: data.config.update_channel.unwrap_or_default(),
            appearance: appearance_view(&data),
            notes,
        })
    }

    /// Returns the saved theme choice, the active automatic theme and the
    /// available normal schemes for the web panel.
    pub fn appearance(&self, user_id: &str) -> Result<AppearanceView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        self.user(&data, user_id)?;
        Ok(appearance_view(&data))
    }

    /// Saves one appearance change: a normal theme choice, turning an active
    /// optional automatic theme back on, the master switch for automatic
    /// themes, or switching one automatic theme on or off. A forced theme
    /// cannot be changed during its period.
    pub fn set_appearance(
        &self,
        user_id: &str,
        change: AppearanceChange,
    ) -> Result<AppearanceView, PanelError> {
        let actions = usize::from(change.scheme.is_some())
            + usize::from(change.automatic)
            + usize::from(change.auto_themes.is_some())
            + usize::from(change.theme_toggle.is_some());
        if actions != 1 {
            return Err(PanelError::BadRequest(
                "Choose one appearance change at a time.".to_string(),
            ));
        }
        if let Some(scheme) = change.scheme {
            if !matches!(
                scheme,
                crate::theme::ColorScheme::Amber | crate::theme::ColorScheme::Classic
            ) {
                return Err(PanelError::BadRequest(
                    "Choose Amber or Classic as your own theme.".to_string(),
                ));
            }
        }
        if let Some((scheme, _)) = change.theme_toggle {
            if !crate::theme::optional_themes()
                .iter()
                .any(|spec| spec.scheme == scheme)
            {
                return Err(PanelError::BadRequest(
                    "Choose an automatic theme.".to_string(),
                ));
            }
        }
        let today = crate::theme::today();
        let mut failure: Option<PanelError> = None;
        let updated = self.store.update(&mut |data| {
            if let Err(error) = self.user(data, user_id) {
                failure = Some(error);
                return Err("sign in to continue".to_string());
            }
            if crate::theme::forced_theme_on(today).is_some() {
                failure = Some(PanelError::Conflict(
                    "This theme is fixed for its period and cannot be turned off.".to_string(),
                ));
                return Err("theme is fixed".to_string());
            }
            let active = crate::theme::active_optional_themes(today);
            if change.automatic {
                for theme in &active {
                    data.config
                        .disabled_auto_themes
                        .retain(|scheme| *scheme != theme.scheme);
                }
            } else if let Some(scheme) = change.scheme {
                data.config.color_scheme = scheme;
                for theme in &active {
                    if !data.config.disabled_auto_themes.contains(&theme.scheme) {
                        data.config.disabled_auto_themes.push(theme.scheme);
                    }
                }
            } else if let Some(enabled) = change.auto_themes {
                data.config.auto_themes = crate::model::AutoThemes(enabled);
            } else if let Some((scheme, enabled)) = change.theme_toggle {
                if enabled {
                    data.config
                        .disabled_auto_themes
                        .retain(|item| *item != scheme);
                } else if !data.config.disabled_auto_themes.contains(&scheme) {
                    data.config.disabled_auto_themes.push(scheme);
                }
            }
            Ok(())
        });
        match updated {
            Ok(data) => Ok(appearance_view(&data)),
            Err(error) => Err(failure.unwrap_or(PanelError::Internal(error))),
        }
    }

    /// Theme used to paint the panel stylesheets for this install.
    pub fn effective_panel_theme(&self) -> crate::theme::ColorScheme {
        match self.store.load() {
            Ok(data) => {
                crate::theme::resolve_theme(
                    data.config.color_scheme,
                    data.config.auto_themes.0,
                    &data.config.disabled_auto_themes,
                )
                .effective
            }
            Err(_) => crate::theme::ColorScheme::Amber,
        }
    }

    /// Checks the release manifest for a newer Crafthost version on the selected
    /// channel. A network failure is returned as an unavailable message, never
    /// as a fatal error.
    pub fn check_update(&self, user_id: &str) -> Result<UpdateView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        self.user(&data, user_id)?;
        let channel = data.config.update_channel.unwrap_or_default();
        let check = crate::update::check_for_channel(&self.update_manifest_url, channel)
            .map_err(PanelError::Unavailable)?;
        Ok(UpdateView {
            current_version: crate::update::CURRENT_VERSION.to_string(),
            latest_version: check.manifest.version.clone(),
            newer: check.newer,
            // The panel runs on this computer, so the link offers the package
            // for this host (Windows, .deb, .rpm or AppImage). A feed without
            // that package falls back to the Windows file it always shipped.
            download_url: if check.newer {
                crate::update::current_kind()
                    .and_then(|kind| check.manifest.asset_for(kind).ok())
                    .map(|asset| asset.download_url)
                    .unwrap_or_else(|| check.manifest.download_url.clone())
            } else {
                String::new()
            },
            page_url: crate::version::PROJECT_URL.to_string(),
            channel,
            is_beta: crate::version::is_prerelease(),
            latest_is_beta: crate::version::is_prerelease_str(&check.manifest.version),
            // Direct links to the newest file for every device and platform,
            // this computer's platform first, for the web panel's update card.
            downloads: crate::update::platform_downloads(
                crate::update::current_kind().unwrap_or(crate::update::UpdateKind::Windows),
                &check.manifest,
            ),
        })
    }

    /// Saves the update channel for this panel and Crafthost install. Any
    /// signed-in user may choose it; it only picks which public feed the panel
    /// reads and never changes a server or an account.
    pub fn set_update_channel(
        &self,
        user_id: &str,
        channel: crate::update::Channel,
    ) -> Result<ChannelView, PanelError> {
        let mut failure: Option<PanelError> = None;
        let updated = self.store.update(&mut |data| {
            if let Err(error) = self.user(data, user_id) {
                failure = Some(error);
                return Err("sign in to continue".to_string());
            }
            data.config.update_channel = Some(channel);
            Ok(())
        });
        match updated {
            Ok(_) => Ok(ChannelView { channel }),
            Err(error) => Err(failure.unwrap_or(PanelError::Internal(error))),
        }
    }

    /// Changes the signed-in user's display name and/or password. A password
    /// change requires the current password except for the auto-created local
    /// owner that has no password yet. Owner and admin roles are not changed
    /// here, so the last owner can never be removed or demoted by this path.
    pub fn update_own_account(
        &self,
        actor_id: &str,
        username: Option<&str>,
        current_password: Option<&str>,
        new_password: Option<&str>,
    ) -> Result<AccountSummary, PanelError> {
        if username.is_none() && new_password.is_none() {
            return Err(PanelError::BadRequest(
                "Nothing to change. Enter a new name or a new password.".to_string(),
            ));
        }
        let mut failure: Option<PanelError> = None;
        let updated = self.store.update(&mut |data| {
            let Some(user) = data.users.iter().find(|user| user.id == actor_id).cloned() else {
                failure = Some(PanelError::Forbidden("Sign in to continue.".to_string()));
                return Err("sign in to continue".to_string());
            };
            if let Some(password) = new_password {
                if let Err(error) = users::validate_password(password) {
                    failure = Some(PanelError::BadRequest(error));
                    return Err("invalid password".to_string());
                }
                let current = current_password.unwrap_or("");
                let accepted = if user.has_password() {
                    users::verify_password(&user.password_hash, current)
                } else {
                    current.is_empty()
                };
                if !accepted {
                    failure = Some(PanelError::BadRequest(
                        "The current password is not correct.".to_string(),
                    ));
                    return Err("wrong current password".to_string());
                }
            }
            let mut store = data.user_store();
            let mut entries = Vec::new();
            if let Some(name) = username {
                let renamed = match store.rename_user(actor_id, actor_id, name) {
                    Ok(name) => name,
                    Err(error) => {
                        failure = Some(PanelError::BadRequest(error));
                        return Err("invalid user name".to_string());
                    }
                };
                if renamed != user.username {
                    entries.push(AuditEntry::new(
                        user.username.clone(),
                        user.id.clone(),
                        audit::action::USER_RENAME,
                        renamed.clone(),
                        format!("{} -> {renamed}", user.username),
                    ));
                }
            }
            if let Some(password) = new_password {
                if let Err(error) = store.set_password(actor_id, password) {
                    failure = Some(PanelError::BadRequest(error));
                    return Err("invalid password".to_string());
                }
                let current_name = store
                    .find(actor_id)
                    .map(|account| account.username.clone())
                    .unwrap_or_else(|| user.username.clone());
                entries.push(AuditEntry::new(
                    current_name.clone(),
                    user.id.clone(),
                    audit::action::PASSWORD_SET,
                    current_name,
                    "Own password changed from the web panel",
                ));
            }
            data.users = store.users;
            data.audit.extend(entries);
            Ok(())
        });
        let data = match updated {
            Ok(data) => data,
            Err(error) => {
                return Err(failure.unwrap_or(PanelError::Internal(error)));
            }
        };
        let user = self.user(&data, actor_id)?;
        Ok(Self::account_summary(&data, &user))
    }

    fn active_account(
        data: &PanelData,
        actor_id: &str,
    ) -> Result<(UserStore, UserAccount), PanelError> {
        let store = data.user_store();
        let actor = store
            .find(actor_id)
            .filter(|user| user.is_enabled())
            .cloned()
            .ok_or_else(|| PanelError::Forbidden("Sign in to continue.".to_string()))?;
        Ok((store, actor))
    }

    /// Creates a new local account. The role rules match the desktop app:
    /// only an owner can create owners and admins, an admin can create users,
    /// and the actor needs a password of its own first.
    pub fn create_account(
        &self,
        actor_id: &str,
        username: &str,
        role: Role,
        password: &str,
    ) -> Result<AccountSummary, PanelError> {
        let mut failure: Option<PanelError> = None;
        let mut created_id = String::new();
        let updated = self.store.update(&mut |data| {
            let (mut accounts, actor) = match Self::active_account(data, actor_id) {
                Ok(pair) => pair,
                Err(error) => {
                    failure = Some(error);
                    return Err("sign in to continue".to_string());
                }
            };
            if !users::can_create_role(&actor, role) {
                failure = Some(PanelError::Forbidden(
                    "Your role cannot create that account type.".to_string(),
                ));
                return Err("forbidden".to_string());
            }
            if !actor.has_password() {
                failure = Some(PanelError::BadRequest(
                    "Set your own password before adding another user.".to_string(),
                ));
                return Err("missing own password".to_string());
            }
            let created = match accounts.add_user(username, role, password) {
                Ok(created) => created,
                Err(error) => {
                    failure = Some(PanelError::BadRequest(error));
                    return Err("invalid account".to_string());
                }
            };
            created_id = created.id.clone();
            data.users = accounts.users;
            data.audit.push(AuditEntry::new(
                actor.username,
                actor.id,
                audit::action::USER_CREATE,
                created.username,
                format!("Role: {}", role.label()),
            ));
            Ok(())
        });
        let data = match updated {
            Ok(data) => data,
            Err(error) => return Err(failure.unwrap_or(PanelError::Internal(error))),
        };
        let account = data
            .users
            .iter()
            .find(|user| user.id == created_id)
            .ok_or_else(|| PanelError::NotFound("That account no longer exists.".to_string()))?;
        Ok(Self::account_summary(&data, account))
    }

    /// Changes another account's role. Only an owner can do this and the last
    /// owner cannot be demoted, matching [`UserStore::set_role`].
    pub fn set_account_role(
        &self,
        actor_id: &str,
        target_id: &str,
        role: Role,
    ) -> Result<AccountSummary, PanelError> {
        let mut failure: Option<PanelError> = None;
        let updated = self.store.update(&mut |data| {
            let (mut accounts, actor) = match Self::active_account(data, actor_id) {
                Ok(pair) => pair,
                Err(error) => {
                    failure = Some(error);
                    return Err("sign in to continue".to_string());
                }
            };
            let target = match accounts.find(target_id).cloned() {
                Some(target) => target,
                None => {
                    failure = Some(PanelError::NotFound(
                        "That account no longer exists.".to_string(),
                    ));
                    return Err("account not found".to_string());
                }
            };
            let previous = match accounts.set_role(actor_id, target_id, role) {
                Ok(previous) => previous,
                Err(error) => {
                    failure = Some(PanelError::BadRequest(error));
                    return Err("invalid role change".to_string());
                }
            };
            if previous != role {
                data.audit.push(AuditEntry::new(
                    actor.username,
                    actor.id,
                    audit::action::ROLE_CHANGE,
                    target.username,
                    format!("{} -> {}", previous.label(), role.label()),
                ));
            }
            data.users = accounts.users;
            Ok(())
        });
        let data = match updated {
            Ok(data) => data,
            Err(error) => return Err(failure.unwrap_or(PanelError::Internal(error))),
        };
        let account = data
            .users
            .iter()
            .find(|user| user.id == target_id)
            .ok_or_else(|| PanelError::NotFound("That account no longer exists.".to_string()))?;
        Ok(Self::account_summary(&data, account))
    }

    /// Renames another account under the same rules as the desktop app.
    pub fn rename_account(
        &self,
        actor_id: &str,
        target_id: &str,
        username: &str,
    ) -> Result<AccountSummary, PanelError> {
        let mut failure: Option<PanelError> = None;
        let updated = self.store.update(&mut |data| {
            let (mut accounts, actor) = match Self::active_account(data, actor_id) {
                Ok(pair) => pair,
                Err(error) => {
                    failure = Some(error);
                    return Err("sign in to continue".to_string());
                }
            };
            let target = match accounts.find(target_id).cloned() {
                Some(target) => target,
                None => {
                    failure = Some(PanelError::NotFound(
                        "That account no longer exists.".to_string(),
                    ));
                    return Err("account not found".to_string());
                }
            };
            let renamed = match accounts.rename_user(actor_id, target_id, username) {
                Ok(renamed) => renamed,
                Err(error) => {
                    failure = Some(PanelError::BadRequest(error));
                    return Err("invalid user name".to_string());
                }
            };
            if renamed != target.username {
                data.audit.push(AuditEntry::new(
                    actor.username,
                    actor.id,
                    audit::action::USER_RENAME,
                    renamed.clone(),
                    format!("{} -> {renamed}", target.username),
                ));
            }
            data.users = accounts.users;
            Ok(())
        });
        let data = match updated {
            Ok(data) => data,
            Err(error) => return Err(failure.unwrap_or(PanelError::Internal(error))),
        };
        let account = data
            .users
            .iter()
            .find(|user| user.id == target_id)
            .ok_or_else(|| PanelError::NotFound("That account no longer exists.".to_string()))?;
        Ok(Self::account_summary(&data, account))
    }

    /// Sets a new password for another account. The actor must be allowed to
    /// manage that account; owners and admins follow [`users::can_manage_user`].
    pub fn reset_account_password(
        &self,
        actor_id: &str,
        target_id: &str,
        password: &str,
    ) -> Result<AccountSummary, PanelError> {
        let mut failure: Option<PanelError> = None;
        let updated = self.store.update(&mut |data| {
            let (mut accounts, actor) = match Self::active_account(data, actor_id) {
                Ok(pair) => pair,
                Err(error) => {
                    failure = Some(error);
                    return Err("sign in to continue".to_string());
                }
            };
            let target = match accounts.find(target_id).cloned() {
                Some(target) => target,
                None => {
                    failure = Some(PanelError::NotFound(
                        "That account no longer exists.".to_string(),
                    ));
                    return Err("account not found".to_string());
                }
            };
            if !users::can_manage_user(&actor, &target) {
                failure = Some(PanelError::Forbidden(
                    "You cannot change that account's password.".to_string(),
                ));
                return Err("forbidden".to_string());
            }
            if let Err(error) = accounts.reset_password(&actor.id, target_id, password) {
                failure = Some(PanelError::BadRequest(error));
                return Err("invalid password".to_string());
            }
            data.users = accounts.users;
            data.audit.push(AuditEntry::new(
                actor.username,
                actor.id,
                audit::action::PASSWORD_SET,
                target.username,
                "Password reset from the web panel",
            ));
            Ok(())
        });
        let data = match updated {
            Ok(data) => data,
            Err(error) => return Err(failure.unwrap_or(PanelError::Internal(error))),
        };
        let account = data
            .users
            .iter()
            .find(|user| user.id == target_id)
            .ok_or_else(|| PanelError::NotFound("That account no longer exists.".to_string()))?;
        Ok(Self::account_summary(&data, account))
    }

    /// Deletes another account and removes its shares, web sessions, sign-in
    /// links, API keys and pending two-factor setup.
    pub fn delete_account(&self, actor_id: &str, target_id: &str) -> Result<(), PanelError> {
        let mut failure: Option<PanelError> = None;
        let updated = self.store.update(&mut |data| {
            let (mut accounts, actor) = match Self::active_account(data, actor_id) {
                Ok(pair) => pair,
                Err(error) => {
                    failure = Some(error);
                    return Err("sign in to continue".to_string());
                }
            };
            let removed = match accounts.remove_user(actor_id, target_id) {
                Ok(removed) => removed,
                Err(error) => {
                    failure = Some(PanelError::BadRequest(error));
                    return Err("invalid account removal".to_string());
                }
            };
            let server_ids: Vec<String> = data
                .config
                .servers
                .iter()
                .map(|server| server.id.clone())
                .collect();
            users::prune_access(
                &mut data.config.shares,
                &mut data.config.members,
                &mut data.config.invites,
                &accounts,
                &server_ids,
            );
            data.users = accounts.users;
            data.web_sessions
                .retain(|session| session.user_id != target_id);
            data.auto_login_tokens
                .retain(|token| token.user_id != target_id);
            data.api_keys.retain(|key| key.user_id != target_id);
            data.totp_pending
                .retain(|pending| pending.user_id != target_id);
            if data.session.as_deref() == Some(target_id) {
                data.session = None;
            }
            if data.cli_session.as_deref() == Some(target_id) {
                data.cli_session = None;
            }
            data.audit.push(AuditEntry::new(
                actor.username,
                actor.id,
                audit::action::USER_DELETE,
                removed.username,
                format!("Role: {}", removed.role.label()),
            ));
            Ok(())
        });
        match updated {
            Ok(_) => Ok(()),
            Err(error) => Err(failure.unwrap_or(PanelError::Internal(error))),
        }
    }

    fn user(&self, data: &PanelData, user_id: &str) -> Result<UserAccount, PanelError> {
        data.users
            .iter()
            .find(|user| user.id == user_id && user.is_enabled())
            .cloned()
            .ok_or_else(|| PanelError::Forbidden("Sign in to continue.".to_string()))
    }

    /// Disables or enables one account. Owners and admins follow the same rules
    /// as the desktop app. Disabling also ends the account's web sessions and
    /// removes pending desktop sign-in links.
    pub fn set_account_enabled(
        &self,
        actor_id: &str,
        target_id: &str,
        enabled: bool,
    ) -> Result<AccountSummary, PanelError> {
        let mut failure: Option<PanelError> = None;
        let updated = self.store.update(&mut |data| {
            let mut store = data.user_store();
            let actor = match store.find(actor_id) {
                Some(actor) if actor.is_enabled() => actor.clone(),
                _ => {
                    failure = Some(PanelError::Forbidden("Sign in to continue.".to_string()));
                    return Err("sign in to continue".to_string());
                }
            };
            let target = match store.find(target_id) {
                Some(target) => target.clone(),
                None => {
                    failure = Some(PanelError::NotFound(
                        "That account no longer exists.".to_string(),
                    ));
                    return Err("account not found".to_string());
                }
            };
            if !matches!(actor.role, Role::Owner | Role::Admin) {
                failure = Some(PanelError::Forbidden(
                    "Only owners and admins can change accounts.".to_string(),
                ));
                return Err("forbidden".to_string());
            }
            if let Err(error) = store.set_disabled(actor_id, target_id, !enabled) {
                failure = Some(PanelError::BadRequest(error));
                return Err("invalid account change".to_string());
            }
            data.users = store.users;
            if !enabled {
                data.web_sessions
                    .retain(|session| session.user_id != target_id);
                data.auto_login_tokens
                    .retain(|token| token.user_id != target_id);
                data.totp_pending
                    .retain(|pending| pending.user_id != target_id);
                if data.session.as_deref() == Some(target_id) {
                    data.session = None;
                }
                if data.cli_session.as_deref() == Some(target_id) {
                    data.cli_session = None;
                }
            }
            data.audit.push(AuditEntry::new(
                actor.username.clone(),
                actor.id.clone(),
                if enabled {
                    audit::action::USER_ENABLE
                } else {
                    audit::action::USER_DISABLE
                },
                target.username.clone(),
                if enabled {
                    "Account enabled from the web panel"
                } else {
                    "Account disabled from the web panel"
                },
            ));
            Ok(())
        });
        let data = match updated {
            Ok(data) => data,
            Err(error) => {
                return Err(failure.unwrap_or(PanelError::Internal(error)));
            }
        };
        let target = data
            .users
            .iter()
            .find(|user| user.id == target_id)
            .ok_or_else(|| PanelError::NotFound("That account no longer exists.".to_string()))?;
        Ok(Self::account_summary(&data, target))
    }

    fn members_view(
        data: &PanelData,
        actor_id: &str,
        server_id: &str,
    ) -> Result<MembersView, PanelError> {
        let server = data
            .config
            .find(server_id)
            .ok_or_else(|| PanelError::NotFound("That server no longer exists.".to_string()))?;
        let actor = data
            .users
            .iter()
            .find(|user| user.id == actor_id)
            .ok_or_else(|| PanelError::NotFound("That account no longer exists.".to_string()))?;
        let access = data.server_access(actor_id, server_id);
        let can_manage_users = access.can_manage_users();
        let owners = users::owner_count(&server.owner, &data.config.members, server_id);
        let now = crate::schedule::unix_now();

        // Combine the configured server owner, explicit member roles and legacy
        // shares into one row per account. The highest role wins.
        let mut rows: Vec<(String, ServerRole, bool)> = Vec::new();
        if let Some(owner) = data.users.iter().find(|user| user.id == server.owner) {
            rows.push((owner.id.clone(), ServerRole::Owner, true));
        }
        for member in data
            .config
            .members
            .iter()
            .filter(|member| member.server_id == server_id)
        {
            if data.users.iter().any(|user| user.id == member.user_id) {
                if let Some(row) = rows.iter_mut().find(|row| row.0 == member.user_id) {
                    if !row.2 {
                        row.1 = row.1.max(member.role);
                    }
                } else {
                    rows.push((member.user_id.clone(), member.role, false));
                }
            }
        }
        for share in data
            .config
            .shares
            .iter()
            .filter(|share| share.server_id == server_id)
        {
            let role = share.access.access().role().unwrap_or(ServerRole::Viewer);
            if data.users.iter().any(|user| user.id == share.user_id) {
                if let Some(row) = rows.iter_mut().find(|row| row.0 == share.user_id) {
                    if !row.2 {
                        row.1 = row.1.max(role);
                    }
                } else {
                    rows.push((share.user_id.clone(), role, false));
                }
            }
        }
        rows.sort_by(|left, right| {
            right
                .2
                .cmp(&left.2)
                .then(right.1.cmp(&left.1))
                .then_with(|| {
                    let left_name = data
                        .users
                        .iter()
                        .find(|user| user.id == left.0)
                        .map(|user| user.username.to_lowercase())
                        .unwrap_or_default();
                    let right_name = data
                        .users
                        .iter()
                        .find(|user| user.id == right.0)
                        .map(|user| user.username.to_lowercase())
                        .unwrap_or_default();
                    left_name.cmp(&right_name)
                })
        });
        let members: Vec<MemberSummary> = rows
            .into_iter()
            .map(|(user_id, role, is_server_owner)| {
                let username = data
                    .users
                    .iter()
                    .find(|user| user.id == user_id)
                    .map(|user| user.username.clone())
                    .unwrap_or_else(|| "Deleted user".to_string());
                let role_change_probe = match role {
                    ServerRole::Owner => Some(ServerRole::Admin),
                    _ => Some(ServerRole::Operator),
                };
                let can_change_role = !is_server_owner
                    && users::can_change_member(
                        actor_id,
                        access,
                        &user_id,
                        Some(role),
                        role_change_probe,
                        is_server_owner,
                        owners,
                    )
                    .is_ok();
                let can_remove = users::can_change_member(
                    actor_id,
                    access,
                    &user_id,
                    Some(role),
                    None,
                    is_server_owner,
                    owners,
                )
                .is_ok();
                MemberSummary {
                    user_id,
                    username,
                    role,
                    role_label: role.label().to_string(),
                    is_server_owner,
                    last_owner: role == ServerRole::Owner && owners <= 1,
                    can_change_role,
                    can_remove,
                }
            })
            .collect();

        let invites = if can_manage_users {
            data.config
                .invites
                .iter()
                .filter(|invite| invite.server_id == server_id && invite.expires_at > now)
                .map(|invite| MemberInviteSummary {
                    id: invite.id.clone(),
                    username: invite.username.clone(),
                    role: invite.role,
                    role_label: invite.role.label().to_string(),
                    created_at: invite.created_at,
                    expires_at: invite.expires_at,
                })
                .collect()
        } else {
            Vec::new()
        };
        let candidates = data
            .users
            .iter()
            .filter(|user| {
                user.is_enabled()
                    && user.role != Role::Owner
                    && user.id != actor_id
                    && users::effective_role(
                        &user.id,
                        &server.owner,
                        &data.config.shares,
                        &data.config.members,
                        server_id,
                    )
                    .is_none()
            })
            .map(|user| ShareCandidate {
                id: user.id.clone(),
                username: user.username.clone(),
                role: user.role.label().to_string(),
            })
            .collect();
        let roles = ServerRole::ALL
            .into_iter()
            .map(|role| ServerRoleInfo {
                role,
                label: role.label().to_string(),
                description: role.description().to_string(),
                can_start_stop: role.can_start_stop(),
                can_commands: role.can_commands(),
                can_files: role.can_files(),
                can_settings: role.can_settings(),
                can_manage_users: role.can_manage_users(),
            })
            .collect();
        let actor_role = access.role().unwrap_or(ServerRole::Viewer);
        Ok(MembersView {
            server_id: server.id.clone(),
            server_name: server.name.clone(),
            actor_user_id: actor.id.clone(),
            actor_role,
            actor_role_label: actor_role.label().to_string(),
            can_manage_users,
            can_manage: access.can_manage(),
            members,
            invites,
            candidates,
            roles,
        })
    }

    /// Lists who has access to one server and with which role. Every account
    /// that can view the server may read this list; management controls stay
    /// disabled unless the actor is an Admin or Owner on this server.
    pub fn members(&self, user_id: &str, server_id: &str) -> Result<MembersView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        self.server_view(&data, user_id, server_id)?;
        Self::members_view(&data, user_id, server_id)
    }

    /// Creates a one-time expiring invite for one existing account and server
    /// role. The raw code is returned once; only its hash is stored.
    pub fn invite_member(
        &self,
        actor_id: &str,
        server_id: &str,
        username: &str,
        role: ServerRole,
        expires_in_minutes: Option<i64>,
    ) -> Result<InviteCreatedView, PanelError> {
        let ttl_secs = match expires_in_minutes {
            Some(minutes) if (5..=10_080).contains(&minutes) => minutes * 60,
            Some(_) => {
                return Err(PanelError::BadRequest(
                    "Invite expiry must be 5 to 10080 minutes.".to_string(),
                ))
            }
            None => users::INVITE_DEFAULT_TTL_SECS,
        };
        let now = crate::schedule::unix_now();
        let mut failure: Option<PanelError> = None;
        let mut created: Option<(users::ServerInvite, String)> = None;
        let updated = self.store.update(&mut |data| {
            let actor = match Self::active_account(data, actor_id) {
                Ok((_, actor)) => actor,
                Err(error) => {
                    failure = Some(error);
                    return Err("sign in to continue".to_string());
                }
            };
            let server = match data.config.find(server_id).cloned() {
                Some(server) => server,
                None => {
                    failure = Some(PanelError::NotFound(
                        "That server no longer exists.".to_string(),
                    ));
                    return Err("server not found".to_string());
                }
            };
            let access = data.server_access(actor_id, server_id);
            if let Err(message) = users::can_assign_role(access, role) {
                failure = Some(if access.can_manage_users() {
                    PanelError::BadRequest(message)
                } else {
                    PanelError::Forbidden(message)
                });
                return Err("refused".to_string());
            }
            let name = username.trim();
            if name.is_empty() || name.len() > 64 {
                failure = Some(PanelError::BadRequest(
                    "Enter the name of an existing account to invite.".to_string(),
                ));
                return Err("invalid name".to_string());
            }
            let Some(target) = data
                .users
                .iter()
                .find(|user| user.is_enabled() && user.username.eq_ignore_ascii_case(name))
                .cloned()
            else {
                failure = Some(PanelError::NotFound(
                    "No enabled account has that name.".to_string(),
                ));
                return Err("account not found".to_string());
            };
            if target.id == actor_id {
                failure = Some(PanelError::BadRequest(
                    "You already have access to this server.".to_string(),
                ));
                return Err("self invite".to_string());
            }
            if target.id == server.owner {
                failure = Some(PanelError::BadRequest(
                    "That account already owns this server.".to_string(),
                ));
                return Err("owner".to_string());
            }
            if target.role == Role::Owner {
                failure = Some(PanelError::BadRequest(
                    "Accounts with the Owner role already have access to every server.".to_string(),
                ));
                return Err("global owner".to_string());
            }
            if users::effective_role(
                &target.id,
                &server.owner,
                &data.config.shares,
                &data.config.members,
                server_id,
            )
            .is_some()
            {
                failure = Some(PanelError::BadRequest(
                    "That account already has access. Change the role instead.".to_string(),
                ));
                return Err("has access".to_string());
            }
            let (invite, code) = match users::create_invite(
                &mut data.config.invites,
                server_id,
                &target,
                role,
                &actor.username,
                now,
                ttl_secs,
            ) {
                Ok(value) => value,
                Err(message) => {
                    failure = Some(PanelError::BadRequest(message));
                    return Err("invite refused".to_string());
                }
            };
            data.audit.push(AuditEntry::new(
                actor.username.clone(),
                actor.id.clone(),
                audit::action::MEMBER_INVITE,
                server.name.clone(),
                format!(
                    "Invited {} as {} (one-time code, expires in {} minutes)",
                    target.username,
                    role.label(),
                    ttl_secs / 60
                ),
            ));
            created = Some((invite, code));
            Ok(())
        });
        let data = match updated {
            Ok(data) => data,
            Err(error) => return Err(failure.unwrap_or(PanelError::Internal(error))),
        };
        let (invite, code) =
            created.ok_or_else(|| PanelError::Internal("invite was not created".to_string()))?;
        let view = Self::members_view(&data, actor_id, server_id)?;
        Ok(InviteCreatedView {
            path: format!("/?invite={code}"),
            invite: MemberInviteSummary {
                id: invite.id,
                username: invite.username,
                role: invite.role,
                role_label: invite.role.label().to_string(),
                created_at: invite.created_at,
                expires_at: invite.expires_at,
            },
            code,
            view,
        })
    }

    /// Changes one account's server role. Admins may manage Operators and
    /// Viewers only; only an Owner may grant Admin or Owner. The last owner
    /// cannot be demoted. The change is audited.
    pub fn set_member_role(
        &self,
        actor_id: &str,
        server_id: &str,
        target_id: &str,
        role: ServerRole,
    ) -> Result<MembersView, PanelError> {
        let now = crate::schedule::unix_now();
        let mut failure: Option<PanelError> = None;
        let updated = self.store.update(&mut |data| {
            let actor = match Self::active_account(data, actor_id) {
                Ok((_, actor)) => actor,
                Err(error) => {
                    failure = Some(error);
                    return Err("sign in to continue".to_string());
                }
            };
            let server = match data.config.find(server_id).cloned() {
                Some(server) => server,
                None => {
                    failure = Some(PanelError::NotFound(
                        "That server no longer exists.".to_string(),
                    ));
                    return Err("server not found".to_string());
                }
            };
            let Some(target) = data.users.iter().find(|user| user.id == target_id).cloned() else {
                failure = Some(PanelError::NotFound(
                    "That account no longer exists.".to_string(),
                ));
                return Err("account not found".to_string());
            };
            let access = data.server_access(actor_id, server_id);
            let previous = users::effective_role(
                target_id,
                &server.owner,
                &data.config.shares,
                &data.config.members,
                server_id,
            );
            let owners = users::owner_count(&server.owner, &data.config.members, server_id);
            let target_is_owner = server.owner == target_id;
            if let Err(message) = users::can_change_member(
                actor_id,
                access,
                target_id,
                previous,
                Some(role),
                target_is_owner,
                owners,
            ) {
                failure = Some(if access.can_manage_users() {
                    PanelError::BadRequest(message)
                } else {
                    PanelError::Forbidden(message)
                });
                return Err("refused".to_string());
            }
            if previous == Some(role) {
                return Ok(());
            }
            users::remove_share(&mut data.config.shares, server_id, target_id);
            users::set_member_role(
                &mut data.config.members,
                server_id,
                target_id,
                role,
                &actor.username,
                now,
            );
            data.audit.push(AuditEntry::new(
                actor.username.clone(),
                actor.id.clone(),
                audit::action::MEMBER_ROLE,
                server.name.clone(),
                format!(
                    "{}: {} -> {}",
                    target.username,
                    previous.map(|role| role.label()).unwrap_or("none"),
                    role.label()
                ),
            ));
            Ok(())
        });
        let data = match updated {
            Ok(data) => data,
            Err(error) => return Err(failure.unwrap_or(PanelError::Internal(error))),
        };
        Self::members_view(&data, actor_id, server_id)
    }

    /// Removes one account's access to a server. The last owner and the server's
    /// configured owner cannot be removed. The removal is audited.
    pub fn remove_member(
        &self,
        actor_id: &str,
        server_id: &str,
        target_id: &str,
    ) -> Result<MembersView, PanelError> {
        let mut failure: Option<PanelError> = None;
        let updated = self.store.update(&mut |data| {
            let actor = match Self::active_account(data, actor_id) {
                Ok((_, actor)) => actor,
                Err(error) => {
                    failure = Some(error);
                    return Err("sign in to continue".to_string());
                }
            };
            let server = match data.config.find(server_id).cloned() {
                Some(server) => server,
                None => {
                    failure = Some(PanelError::NotFound(
                        "That server no longer exists.".to_string(),
                    ));
                    return Err("server not found".to_string());
                }
            };
            let Some(target) = data.users.iter().find(|user| user.id == target_id).cloned() else {
                failure = Some(PanelError::NotFound(
                    "That account no longer exists.".to_string(),
                ));
                return Err("account not found".to_string());
            };
            let access = data.server_access(actor_id, server_id);
            let previous = users::effective_role(
                target_id,
                &server.owner,
                &data.config.shares,
                &data.config.members,
                server_id,
            );
            let owners = users::owner_count(&server.owner, &data.config.members, server_id);
            let target_is_owner = server.owner == target_id;
            if let Err(message) = users::can_change_member(
                actor_id,
                access,
                target_id,
                previous,
                None,
                target_is_owner,
                owners,
            ) {
                failure = Some(if access.can_manage_users() {
                    PanelError::BadRequest(message)
                } else {
                    PanelError::Forbidden(message)
                });
                return Err("refused".to_string());
            }
            users::remove_share(&mut data.config.shares, server_id, target_id);
            users::remove_member(&mut data.config.members, server_id, target_id);
            data.audit.push(AuditEntry::new(
                actor.username.clone(),
                actor.id.clone(),
                audit::action::MEMBER_REMOVE,
                server.name.clone(),
                format!(
                    "Removed {} ({})",
                    target.username,
                    previous.map(|role| role.label()).unwrap_or("no access")
                ),
            ));
            Ok(())
        });
        let data = match updated {
            Ok(data) => data,
            Err(error) => return Err(failure.unwrap_or(PanelError::Internal(error))),
        };
        Self::members_view(&data, actor_id, server_id)
    }

    /// Accepts a one-time expiring invite code for the signed-in account and
    /// grants that server role. The invite is consumed once and audited.
    pub fn accept_invite(
        &self,
        actor_id: &str,
        code: &str,
    ) -> Result<InviteAcceptedView, PanelError> {
        let now = crate::schedule::unix_now();
        let mut failure: Option<PanelError> = None;
        let mut accepted: Option<(users::ServerInvite, String)> = None;
        let updated =
            self.store.update(&mut |data| {
                let actor = match Self::active_account(data, actor_id) {
                    Ok((_, actor)) => actor,
                    Err(error) => {
                        failure = Some(error);
                        return Err("sign in to continue".to_string());
                    }
                };
                let trimmed = code.trim();
                if trimmed.is_empty() || trimmed.len() > 128 {
                    failure = Some(PanelError::BadRequest(
                        "Enter your invite code.".to_string(),
                    ));
                    return Err("empty code".to_string());
                }
                let Some(index) = data.config.invites.iter().position(|invite| {
                    crate::node::token::hash_matches(&invite.code_hash, trimmed)
                }) else {
                    failure = Some(PanelError::BadRequest(
                        "That invite code is not valid or has expired.".to_string(),
                    ));
                    return Err("unknown code".to_string());
                };
                let invite = data.config.invites[index].clone();
                let Some(server) = data.config.find(&invite.server_id).cloned() else {
                    data.config.invites.remove(index);
                    failure = Some(PanelError::NotFound(
                        "That server no longer exists.".to_string(),
                    ));
                    return Err("server not found".to_string());
                };
                if let Err(message) = users::accept_invite(
                    &mut data.config.invites,
                    &mut data.config.members,
                    &actor,
                    &server.id,
                    &server.owner,
                    trimmed,
                    now,
                ) {
                    failure = Some(PanelError::BadRequest(message));
                    return Err("invite refused".to_string());
                }
                users::remove_share(&mut data.config.shares, &server.id, &actor.id);
                data.audit.push(AuditEntry::new(
                    actor.username.clone(),
                    actor.id.clone(),
                    audit::action::MEMBER_ACCEPT,
                    server.name.clone(),
                    format!("Joined with the {} role", invite.role.label()),
                ));
                accepted = Some((invite, server.name));
                Ok(())
            });
        match updated {
            Ok(_) => {}
            Err(error) => return Err(failure.unwrap_or(PanelError::Internal(error))),
        }
        let (invite, server_name) =
            accepted.ok_or_else(|| PanelError::Internal("invite was not accepted".to_string()))?;
        Ok(InviteAcceptedView {
            server_id: invite.server_id,
            server_name,
            role: invite.role,
            role_label: invite.role.label().to_string(),
        })
    }

    fn sharing_view(data: &PanelData, server_id: &str) -> Result<SharingView, PanelError> {
        let server = data
            .config
            .find(server_id)
            .ok_or_else(|| PanelError::NotFound("That server no longer exists.".to_string()))?;
        let owner_name = data
            .users
            .iter()
            .find(|user| user.id == server.owner)
            .map(|user| user.username.clone())
            .unwrap_or_else(|| "Unassigned".to_string());
        let shares = data
            .config
            .shares
            .iter()
            .filter(|share| share.server_id == server_id)
            .map(|share| ShareSummary {
                user_id: share.user_id.clone(),
                username: data
                    .users
                    .iter()
                    .find(|user| user.id == share.user_id)
                    .map(|user| user.username.clone())
                    .unwrap_or_else(|| "Deleted user".to_string()),
                access: share.access,
                access_label: share.access.label().to_string(),
            })
            .collect();
        let users = data
            .users
            .iter()
            .filter(|user| user.is_enabled() && user.role != Role::Owner && user.id != server.owner)
            .map(|user| ShareCandidate {
                id: user.id.clone(),
                username: user.username.clone(),
                role: user.role.label().to_string(),
            })
            .collect();
        Ok(SharingView {
            server_id: server.id.clone(),
            owner_id: server.owner.clone(),
            owner_name,
            shares,
            users,
        })
    }

    /// Returns the owner and share list of one server. Only the server owner
    /// or an Owner-role account may see and change sharing.
    pub fn server_sharing(
        &self,
        actor_id: &str,
        server_id: &str,
    ) -> Result<SharingView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        self.user(&data, actor_id)?;
        if !data.server_access(actor_id, server_id).can_manage() {
            return Err(PanelError::Forbidden(
                "Only the server owner or an owner-role account can change sharing on this server."
                    .to_string(),
            ));
        }
        Self::sharing_view(&data, server_id)
    }

    /// Gives one account view or control access to a server. The same rules as
    /// the desktop app apply: the actor manages the server, the target exists,
    /// is not the actor, not the server owner and has no Owner role.
    pub fn set_server_share(
        &self,
        actor_id: &str,
        server_id: &str,
        target_id: &str,
        access: ShareLevel,
    ) -> Result<SharingView, PanelError> {
        let mut failure: Option<PanelError> = None;
        let updated = self.store.update(&mut |data| {
            let actor = match Self::active_account(data, actor_id) {
                Ok((_, actor)) => actor,
                Err(error) => {
                    failure = Some(error);
                    return Err("sign in to continue".to_string());
                }
            };
            let server = match data.config.find(server_id).cloned() {
                Some(server) => server,
                None => {
                    failure = Some(PanelError::NotFound(
                        "That server no longer exists.".to_string(),
                    ));
                    return Err("server not found".to_string());
                }
            };
            if !data.server_access(actor_id, server_id).can_manage() {
                failure = Some(PanelError::Forbidden(
                    "Only the server owner or an owner-role account can share this server."
                        .to_string(),
                ));
                return Err("forbidden".to_string());
            }
            let target = match data.users.iter().find(|user| user.id == target_id) {
                Some(target) => target.clone(),
                None => {
                    failure = Some(PanelError::NotFound(
                        "That account no longer exists.".to_string(),
                    ));
                    return Err("account not found".to_string());
                }
            };
            if target.id == actor.id {
                failure = Some(PanelError::BadRequest(
                    "You already have access to this server.".to_string(),
                ));
                return Err("self share".to_string());
            }
            if target.id == server.owner {
                failure = Some(PanelError::BadRequest(
                    "That account already owns this server.".to_string(),
                ));
                return Err("owner share".to_string());
            }
            if target.role == Role::Owner {
                failure = Some(PanelError::BadRequest(
                    "Accounts with the Owner role already have access to every server.".to_string(),
                ));
                return Err("role share".to_string());
            }
            if users::share_for(&data.config.shares, server_id, target_id)
                .is_some_and(|share| share.access == access)
            {
                return Ok(());
            }
            let previous = users::set_share(&mut data.config.shares, server_id, target_id, access);
            let detail = match previous {
                Some(old) => format!("{}: {} -> {}", target.username, old.label(), access.label()),
                None => format!("Shared with {}: {}", target.username, access.label()),
            };
            data.audit.push(AuditEntry::new(
                actor.username,
                actor.id,
                audit::action::SHARE_CHANGE,
                server.name,
                detail,
            ));
            Ok(())
        });
        let data = match updated {
            Ok(data) => data,
            Err(error) => return Err(failure.unwrap_or(PanelError::Internal(error))),
        };
        Self::sharing_view(&data, server_id)
    }

    /// Removes one account's share from a server.
    pub fn remove_server_share(
        &self,
        actor_id: &str,
        server_id: &str,
        target_id: &str,
    ) -> Result<SharingView, PanelError> {
        let mut failure: Option<PanelError> = None;
        let updated = self.store.update(&mut |data| {
            let actor = match Self::active_account(data, actor_id) {
                Ok((_, actor)) => actor,
                Err(error) => {
                    failure = Some(error);
                    return Err("sign in to continue".to_string());
                }
            };
            let server = match data.config.find(server_id).cloned() {
                Some(server) => server,
                None => {
                    failure = Some(PanelError::NotFound(
                        "That server no longer exists.".to_string(),
                    ));
                    return Err("server not found".to_string());
                }
            };
            if !data.server_access(actor_id, server_id).can_manage() {
                failure = Some(PanelError::Forbidden(
                    "Only the server owner or an owner-role account can change sharing on this server."
                        .to_string(),
                ));
                return Err("forbidden".to_string());
            }
            let username = data
                .users
                .iter()
                .find(|user| user.id == target_id)
                .map(|user| user.username.clone())
                .unwrap_or_else(|| "user".to_string());
            if !users::remove_share(&mut data.config.shares, server_id, target_id) {
                failure = Some(PanelError::NotFound(
                    "That account has no share on this server.".to_string(),
                ));
                return Err("share not found".to_string());
            }
            data.audit.push(AuditEntry::new(
                actor.username,
                actor.id,
                audit::action::SHARE_CHANGE,
                server.name,
                format!("Removed share for {username}"),
            ));
            Ok(())
        });
        let data = match updated {
            Ok(data) => data,
            Err(error) => return Err(failure.unwrap_or(PanelError::Internal(error))),
        };
        Self::sharing_view(&data, server_id)
    }

    /// Moves a server to another local account. Only an Owner-role account may
    /// do this; the new owner's old share is dropped and both names are audited.
    pub fn transfer_server_ownership(
        &self,
        actor_id: &str,
        server_id: &str,
        target_id: &str,
    ) -> Result<SharingView, PanelError> {
        let mut failure: Option<PanelError> = None;
        let updated = self.store.update(&mut |data| {
            let actor = match Self::active_account(data, actor_id) {
                Ok((_, actor)) => actor,
                Err(error) => {
                    failure = Some(error);
                    return Err("sign in to continue".to_string());
                }
            };
            if actor.role != Role::Owner {
                failure = Some(PanelError::Forbidden(
                    "Only an owner-role account can transfer server ownership.".to_string(),
                ));
                return Err("forbidden".to_string());
            }
            let server = match data.config.find(server_id).cloned() {
                Some(server) => server,
                None => {
                    failure = Some(PanelError::NotFound(
                        "That server no longer exists.".to_string(),
                    ));
                    return Err("server not found".to_string());
                }
            };
            let target = match data.users.iter().find(|user| user.id == target_id) {
                Some(target) if target.is_enabled() => target.clone(),
                _ => {
                    failure = Some(PanelError::NotFound(
                        "That account no longer exists.".to_string(),
                    ));
                    return Err("account not found".to_string());
                }
            };
            if target.id == server.owner {
                failure = Some(PanelError::BadRequest(
                    "That account already owns this server.".to_string(),
                ));
                return Err("same owner".to_string());
            }
            let previous_owner = data
                .users
                .iter()
                .find(|user| user.id == server.owner)
                .map(|user| user.username.clone())
                .unwrap_or_else(|| "Unassigned".to_string());
            if let Some(config) = data.config.find_mut(server_id) {
                config.owner = target.id.clone();
            }
            users::remove_share(&mut data.config.shares, server_id, &target.id);
            data.audit.push(AuditEntry::new(
                actor.username,
                actor.id,
                audit::action::OWNER_TRANSFER,
                server.name,
                format!("{} -> {}", previous_owner, target.username),
            ));
            Ok(())
        });
        let data = match updated {
            Ok(data) => data,
            Err(error) => return Err(failure.unwrap_or(PanelError::Internal(error))),
        };
        Self::sharing_view(&data, server_id)
    }

    fn verify_current_password(user: &UserAccount, password: &str) -> Result<(), PanelError> {
        let accepted = if user.has_password() {
            users::verify_password(&user.password_hash, password)
        } else {
            password.is_empty()
        };
        if accepted {
            Ok(())
        } else {
            Err(PanelError::BadRequest(
                "The current password is not correct.".to_string(),
            ))
        }
    }

    /// Creates a pending TOTP secret. The account is not protected until the
    /// user confirms it with a valid code via [`Self::confirm_totp`].
    pub fn begin_totp(
        &self,
        actor_id: &str,
        current_password: &str,
        now: i64,
    ) -> Result<TotpSetup, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, actor_id)?;
        if user.has_totp() {
            return Err(PanelError::Conflict(
                "Two-factor sign-in is already on. Turn it off before setting it up again."
                    .to_string(),
            ));
        }
        Self::verify_current_password(&user, current_password)?;
        let secret = crate::totp::generate_secret();
        let uri = crate::totp::otpauth_uri("Crafthost", &user.username, &secret);
        let qr_svg = crate::qr::svg_for_uri(&uri).map_err(PanelError::Internal)?;
        self.store
            .update(&mut |data| {
                if !data
                    .users
                    .iter()
                    .any(|user| user.id == actor_id && user.is_enabled())
                {
                    return Err("sign in to continue".to_string());
                }
                data.totp_pending
                    .retain(|pending| pending.user_id != actor_id);
                data.totp_pending.push(crate::panel::PendingTotp {
                    user_id: actor_id.to_string(),
                    secret: secret.clone(),
                    created_at: now,
                });
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        Ok(TotpSetup {
            secret,
            uri,
            qr_svg,
        })
    }

    /// Confirms the pending secret with a six-digit code and turns 2FA on.
    pub fn confirm_totp(
        &self,
        actor_id: &str,
        code: &str,
        now: i64,
    ) -> Result<(AccountSummary, Vec<String>), PanelError> {
        let mut failure: Option<PanelError> = None;
        let mut recovered_codes_from_update: Vec<String> = Vec::new();
        let updated = self.store.update(&mut |data| {
            let Some(user) = data
                .users
                .iter()
                .find(|user| user.id == actor_id && user.is_enabled())
                .cloned()
            else {
                failure = Some(PanelError::Forbidden("Sign in to continue.".to_string()));
                return Err("sign in to continue".to_string());
            };
            let Some(pending) = data
                .totp_pending
                .iter()
                .find(|pending| pending.user_id == actor_id)
                .cloned()
            else {
                failure = Some(PanelError::BadRequest(
                    "Start two-factor setup first.".to_string(),
                ));
                return Err("no pending setup".to_string());
            };
            if !crate::totp::verify(&pending.secret, code, now) {
                failure = Some(PanelError::BadRequest(
                    "That code is not valid. Check the clock on your phone and try again."
                        .to_string(),
                ));
                return Err("invalid code".to_string());
            }
            let mut store = data.user_store();
            if let Err(error) = store.set_totp_secret(actor_id, &pending.secret) {
                failure = Some(PanelError::BadRequest(error));
                return Err("invalid user".to_string());
            }
            let recovery_codes = users::generate_recovery_codes();
            let hashes: Vec<String> = recovery_codes
                .iter()
                .map(|code| users::hash_recovery_code(code))
                .collect();
            if let Err(error) = store.set_recovery_code_hashes(actor_id, &hashes) {
                failure = Some(PanelError::BadRequest(error));
                return Err("invalid user".to_string());
            }
            data.users = store.users;
            recovered_codes_from_update = recovery_codes;
            data.totp_pending
                .retain(|pending| pending.user_id != actor_id);
            data.audit.push(AuditEntry::new(
                user.username.clone(),
                user.id.clone(),
                audit::action::TOTP_ENABLE,
                user.username.clone(),
                "Two-factor sign-in enabled from the web panel",
            ));
            Ok(())
        });
        let data = match updated {
            Ok(data) => data,
            Err(error) => {
                return Err(failure.unwrap_or(PanelError::Internal(error)));
            }
        };
        let user = self.user(&data, actor_id)?;
        let recovery_codes = recovered_codes_from_update;
        Ok((Self::account_summary(&data, &user), recovery_codes))
    }

    /// Turns 2FA off after checking the password and a current code.
    pub fn disable_totp(
        &self,
        actor_id: &str,
        current_password: &str,
        code: &str,
        now: i64,
    ) -> Result<AccountSummary, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, actor_id)?;
        if !user.has_totp() {
            return Err(PanelError::BadRequest(
                "Two-factor sign-in is not on.".to_string(),
            ));
        }
        Self::verify_current_password(&user, current_password)?;
        if !crate::totp::verify(&user.totp_secret, code, now) {
            return Err(PanelError::BadRequest(
                "That code is not valid. Check the clock on your phone and try again.".to_string(),
            ));
        }
        self.store
            .update(&mut |data| {
                let mut store = data.user_store();
                store.set_totp_secret(actor_id, "")?;
                data.users = store.users;
                data.totp_pending
                    .retain(|pending| pending.user_id != actor_id);
                data.audit.push(AuditEntry::new(
                    user.username.clone(),
                    user.id.clone(),
                    audit::action::TOTP_DISABLE,
                    user.username.clone(),
                    "Two-factor sign-in disabled from the web panel",
                ));
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, actor_id)?;
        Ok(Self::account_summary(&data, &user))
    }

    /// Lists the signed-in account's read-only API keys.
    pub fn list_api_keys(&self, actor_id: &str) -> Result<Vec<ApiKeySummary>, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, actor_id)?;
        Ok(data
            .api_keys
            .iter()
            .filter(|key| key.user_id == user.id)
            .map(|key| ApiKeySummary {
                id: key.id.clone(),
                label: key.label.clone(),
                created_at: key.created_at,
                last_used_at: key.last_used_at,
                expires_at: key.expires_at,
            })
            .collect())
    }

    /// Creates a read-only API key for the signed-in account. The raw key is
    /// returned once and never stored in plain text. An optional expiry must be
    /// in the future.
    pub fn create_api_key(
        &self,
        actor_id: &str,
        label: &str,
        expires_at: Option<i64>,
        now: i64,
    ) -> Result<(ApiKeySummary, String), PanelError> {
        let label = label.trim();
        if let Some(expiry) = expires_at {
            if expiry <= now {
                return Err(PanelError::BadRequest(
                    "The API key expiry must be in the future.".to_string(),
                ));
            }
        }
        if label.is_empty() {
            return Err(PanelError::BadRequest(
                "Give the key a short label so you can recognise it later.".to_string(),
            ));
        }
        if label.chars().count() > 60 {
            return Err(PanelError::BadRequest(
                "The key label can have at most 60 characters.".to_string(),
            ));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, actor_id)?;
        if data
            .api_keys
            .iter()
            .filter(|key| key.user_id == user.id)
            .count()
            >= 20
        {
            return Err(PanelError::Conflict(
                "This account already has 20 API keys. Revoke an old key first.".to_string(),
            ));
        }
        let raw = format!("ck_{}", crate::node::token::generate());
        let token_hash = crate::node::token::hash_token(&raw);
        let id = format!("key-{}", crate::node::token::generate());
        let key = crate::panel::ApiKey {
            id: id.clone(),
            user_id: user.id.clone(),
            label: label.to_string(),
            token_hash,
            created_at: now,
            last_used_at: None,
            expires_at,
        };
        let summary = ApiKeySummary {
            id,
            label: key.label.clone(),
            created_at: now,
            last_used_at: None,
            expires_at,
        };
        self.store
            .update(&mut |data| {
                if !data
                    .users
                    .iter()
                    .any(|user| user.id == actor_id && user.is_enabled())
                {
                    return Err("sign in to continue".to_string());
                }
                data.api_keys.push(key.clone());
                data.audit.push(AuditEntry::new(
                    user.username.clone(),
                    user.id.clone(),
                    audit::action::API_KEY_CREATE,
                    label.to_string(),
                    match expires_at {
                        Some(expiry) => format!("Read-only API key created, expires at {expiry}"),
                        None => "Read-only API key created, no expiry".to_string(),
                    },
                ));
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        Ok((summary, raw))
    }

    /// Revokes one of the signed-in account's API keys.
    pub fn revoke_api_key(&self, actor_id: &str, key_id: &str) -> Result<(), PanelError> {
        let mut failure: Option<PanelError> = None;
        self.store
            .update(&mut |data| {
                let Some(user) = data
                    .users
                    .iter()
                    .find(|user| user.id == actor_id && user.is_enabled())
                    .cloned()
                else {
                    failure = Some(PanelError::Forbidden("Sign in to continue.".to_string()));
                    return Err("sign in to continue".to_string());
                };
                let Some(index) = data
                    .api_keys
                    .iter()
                    .position(|key| key.id == key_id && key.user_id == actor_id)
                else {
                    failure = Some(PanelError::NotFound(
                        "That API key no longer exists.".to_string(),
                    ));
                    return Err("key not found".to_string());
                };
                let removed = data.api_keys.remove(index);
                data.audit.push(AuditEntry::new(
                    user.username.clone(),
                    user.id.clone(),
                    audit::action::API_KEY_REVOKE,
                    removed.label,
                    "Read-only API key revoked",
                ));
                Ok(())
            })
            .map_err(|error| failure.unwrap_or(PanelError::Internal(error)))?;
        Ok(())
    }

    /// Returns the newest audit entries. Owners and admins only. The UI view
    /// is capped at `audit::VIEW_LIMIT` (500); the log file keeps full history.
    /// Returns the in-app notifications visible to this account. Server
    /// entries follow the server access rules; node and panel entries are for
    /// owners and admins. The prepared Discord and e-mail switches come with
    /// the view so the browser can show the same settings as the desktop app.
    pub fn notifications(&self, user_id: &str) -> Result<NotificationsView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        let can_manage = users::can_manage_nodes(&user);
        let items: Vec<crate::notify::Notification> = data
            .config
            .notification_log
            .iter()
            .rev()
            .filter(|entry| {
                if entry.server_id.trim().is_empty() {
                    can_manage
                } else {
                    data.server_access(user_id, &entry.server_id).can_view()
                }
            })
            .take(crate::notify::MAX_NOTIFICATIONS)
            .cloned()
            .collect();
        let unread = items.iter().filter(|entry| !entry.read).count();
        Ok(NotificationsView {
            items,
            unread,
            settings: data.config.notifications.clone(),
            can_manage,
        })
    }

    /// Marks the notifications this account can see as read.
    pub fn mark_notifications_read(&self, user_id: &str) -> Result<NotificationsView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        let can_manage = users::can_manage_nodes(&user);
        let visible: Vec<String> = data
            .config
            .notification_log
            .iter()
            .filter(|entry| {
                if entry.server_id.trim().is_empty() {
                    can_manage
                } else {
                    data.server_access(user_id, &entry.server_id).can_view()
                }
            })
            .map(|entry| entry.id.clone())
            .collect();
        self.store
            .update(&mut |data| {
                for entry in &mut data.config.notification_log {
                    if visible.contains(&entry.id) {
                        entry.read = true;
                    }
                }
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        self.notifications(user_id)
    }

    /// Removes every notification. Owners and admins only.
    pub fn clear_notifications(&self, user_id: &str) -> Result<NotificationsView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can clear notifications.".to_string(),
            ));
        }
        self.store
            .update(&mut |data| {
                crate::notify::clear(&mut data.config);
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        self.notifications(user_id)
    }

    /// Saves the notification switches. Owners and admins only. Discord and
    /// e-mail are prepared switches: values are checked and stored, and no
    /// message is sent yet.
    pub fn update_notification_settings(
        &self,
        user_id: &str,
        settings: crate::notify::NotificationSettings,
    ) -> Result<crate::notify::NotificationSettings, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can change notification settings.".to_string(),
            ));
        }
        let valid = settings.validate().map_err(PanelError::BadRequest)?;
        let entry = AuditEntry::new(
            user.username.clone(),
            user.id.clone(),
            audit::action::CONFIG_CHANGE,
            "Notifications".to_string(),
            format!(
                "Notification settings changed (in-app {}, Discord {}, e-mail {})",
                if valid.in_app { "on" } else { "off" },
                if valid.discord_enabled { "on" } else { "off" },
                if valid.email_enabled {
                    "prepared"
                } else {
                    "off"
                }
            ),
        );
        self.store
            .update(&mut |data| {
                data.config.notifications = valid.clone();
                data.audit.push(entry.clone());
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        Ok(valid)
    }

    /// Sends a test message to the saved Discord webhook. Owners and admins
    /// only. The message goes through the same webhook validation as a new
    /// alert and reports the result immediately.
    pub fn send_test_notification(&self, user_id: &str) -> Result<(), PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can send a test notification.".to_string(),
            ));
        }
        crate::notify::send_test_message(&data.config.notifications).map_err(PanelError::BadRequest)
    }

    /// Checks one server for a newer Minecraft release or Paper build and
    /// records a notification when one is available. Read access is enough to
    /// see the notice; nothing in the server folder changes.
    pub fn check_server_update(
        &self,
        user_id: &str,
        server_id: &str,
    ) -> Result<crate::server_update::ServerUpdateInfo, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let now = schedule::unix_now();
        let node = self.node_for(&server)?;
        let info = crate::server_update::check(
            &server,
            node.as_ref(),
            &crate::software::Sources::default(),
            now,
        )
        .map_err(PanelError::Unavailable)?;
        self.remember_server_update(&server, &info, now)?;
        Ok(info)
    }

    fn remember_server_update(
        &self,
        server: &ServerConfig,
        info: &crate::server_update::ServerUpdateInfo,
        now: i64,
    ) -> Result<(), PanelError> {
        if !info.available {
            return Ok(());
        }
        let key = format!(
            "update-{}-{}-{}-{}",
            server.id,
            info.software,
            info.latest_version,
            info.latest_build.unwrap_or(0)
        );
        let title = format!("Server update available: {}", server.name);
        let detail = info.summary.clone();
        let server_id = server.id.clone();
        let name = server.name.clone();
        self.store
            .update(&mut |data| {
                crate::notify::push(
                    &mut data.config,
                    now,
                    crate::notify::NotificationKind::ServerUpdate,
                    &server_id,
                    &name,
                    &title,
                    &detail,
                    &key,
                );
                Ok(())
            })
            .map(|_| ())
            .map_err(PanelError::Internal)
    }

    /// Background pass for the panel worker: checks every server and records
    /// one notification per available update. Unreachable sources are skipped.
    pub fn check_server_updates(&self, now: i64) -> Result<usize, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let servers = data.config.servers.clone();
        let sources = crate::software::Sources::default();
        let mut available = 0;
        for server in servers {
            let Ok(node) = self.node_for(&server) else {
                continue;
            };
            let Ok(info) = crate::server_update::check(&server, node.as_ref(), &sources, now)
            else {
                continue;
            };
            if info.available {
                self.remember_server_update(&server, &info, now)?;
                available += 1;
            }
        }
        Ok(available)
    }

    /// Installs the latest Paper build for the installed Minecraft version.
    /// The normal switch path is used, so the server stops first, a safety
    /// backup is written and plugins stay in place.
    pub fn update_server_build(
        &self,
        user_id: &str,
        server_id: &str,
    ) -> Result<SwitchResultView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let software = server.software.clone();
        let version = server.version.clone();
        self.switch_server(
            user_id,
            server_id,
            SwitchInput {
                software,
                version,
                accept_loader_replacement: false,
                accept_downgrade: false,
            },
        )
    }

    pub fn list_audit(&self, actor_id: &str, limit: usize) -> Result<Vec<AuditEntry>, PanelError> {
        self.list_audit_filtered(
            actor_id,
            limit,
            "",
            "",
            audit::TimeRange::All,
            audit::unix_now(),
        )
    }

    /// Returns the newest audit entries filtered by user name, action type and
    /// time range. The newest `audit::VIEW_LIMIT` entries are considered, so
    /// the UI never loads the whole history. Owners and admins only.
    #[allow(clippy::too_many_arguments)]
    pub fn list_audit_filtered(
        &self,
        actor_id: &str,
        limit: usize,
        user: &str,
        action: &str,
        range: audit::TimeRange,
        now: i64,
    ) -> Result<Vec<AuditEntry>, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let actor = self.user(&data, actor_id)?;
        if actor.role == Role::User {
            return Err(PanelError::Forbidden(
                "Only owners and admins can see the audit log.".to_string(),
            ));
        }
        let mut entries = data.audit;
        entries.reverse();
        entries.truncate(limit.min(audit::VIEW_LIMIT));
        Ok(audit::filter_entries(&entries, user, action, range, now))
    }

    /// Records that an owner or admin exported the audit log.
    pub fn log_audit_export(
        &self,
        actor_id: &str,
        format: &str,
        count: usize,
    ) -> Result<(), PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let actor = self.user(&data, actor_id)?;
        self.store
            .update(&mut |data| {
                data.audit.push(AuditEntry::new(
                    actor.username.clone(),
                    actor.id.clone(),
                    audit::action::AUDIT_EXPORT,
                    format.to_string(),
                    format!("Exported {count} entries from the web panel"),
                ));
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        Ok(())
    }

    fn server_view(
        &self,
        data: &PanelData,
        user_id: &str,
        server_id: &str,
    ) -> Result<(ServerConfig, UserAccount, ServerAccess), PanelError> {
        let user = self.user(data, user_id)?;
        let server = data.config.find(server_id).cloned().ok_or_else(|| {
            PanelError::NotFound("That server is no longer in the list.".to_string())
        })?;
        let access = data.server_access(user_id, server_id);
        if !access.can_view() {
            return Err(PanelError::Forbidden(format!(
                "You do not have access to {}.",
                server.name
            )));
        }
        Ok((server, user, access))
    }

    fn require_control(server: &ServerConfig, access: ServerAccess) -> Result<(), PanelError> {
        if !access.can_control() {
            return Err(PanelError::Forbidden(format!(
                "Your access to {} is view only.",
                server.name
            )));
        }
        Ok(())
    }

    fn require_settings(server: &ServerConfig, access: ServerAccess) -> Result<(), PanelError> {
        if !access.can_settings() {
            return Err(PanelError::Forbidden(format!(
                "Your access to {} does not allow changing settings. Ask for the Admin or Owner role.",
                server.name
            )));
        }
        Ok(())
    }

    fn require_delete(server: &ServerConfig, access: ServerAccess) -> Result<(), PanelError> {
        if !access.can_settings() {
            return Err(PanelError::Forbidden(format!(
                "Your access to {} does not allow deleting files. Ask for the Admin or Owner role.",
                server.name
            )));
        }
        Ok(())
    }

    fn node_for(&self, server: &ServerConfig) -> Result<Arc<dyn Node>, PanelError> {
        self.nodes.node_for(server).map_err(PanelError::Unavailable)
    }

    fn record_audit(
        &self,
        user: &UserAccount,
        action: &str,
        target: &str,
        detail: &str,
    ) -> Result<(), PanelError> {
        let entry = AuditEntry::new(
            user.username.clone(),
            user.id.clone(),
            action,
            target,
            detail,
        );
        self.store
            .update(&mut |data| {
                data.audit.push(entry.clone());
                Ok(())
            })
            .map(|_| ())
            .map_err(PanelError::Internal)
    }

    fn read_properties(node: &dyn Node, server: &ServerConfig) -> Properties {
        match node.read_file(&server.dir, Path::new("server.properties")) {
            Ok(text) => Properties::from_text(&text),
            Err(_) => Properties::default(),
        }
    }

    fn resolve_java(
        node: &dyn Node,
        server: &ServerConfig,
    ) -> Result<(String, Option<u32>), String> {
        let runtime = node.server_java_runtime(server);
        let configured = server.java_path.trim();
        if !configured.is_empty() {
            let major = runtime
                .filter(|info| info.java.to_string_lossy().eq_ignore_ascii_case(configured))
                .map(|info| info.manifest.major);
            return Ok((configured.to_string(), major));
        }
        if let Some(info) = runtime {
            return Ok((
                info.java.to_string_lossy().into_owned(),
                Some(info.manifest.major),
            ));
        }
        let installs = node.scan_java(std::slice::from_ref(server));
        let install = installs
            .iter()
            .find(|java| java.major().map(|major| major >= 17).unwrap_or(true))
            .or_else(|| installs.first());
        if let Some(install) = install {
            return Ok((install.path.clone(), install.major()));
        }
        Err(missing_java_message(&server.name))
    }

    fn refresh_backups(&self, server_id: &str, backups: &[BackupInfo]) {
        let backups = backups.to_vec();
        let _ = self.store.update(&mut |data| {
            if data.config.find(server_id).is_none() {
                return Ok(());
            }
            if backups.is_empty() {
                data.backups.remove(server_id);
            } else {
                data.backups.insert(server_id.to_string(), backups.clone());
            }
            Ok(())
        });
    }

    /// Lists every server the account may view. A node that cannot be reached
    /// leaves its servers in the list with an offline status and a reason.
    pub fn list_servers(&self, user_id: &str) -> Result<Vec<ServerSummary>, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        self.user(&data, user_id)?;
        let mut out = Vec::new();
        for server in &data.config.servers {
            let access = data.server_access(user_id, &server.id);
            if !access.can_view() {
                continue;
            }
            let node_name = self.nodes.node_label(server);
            let node_local = server.is_local_node(&self.nodes.local_node_id());
            let action_unavailable_reason = self.nodes.action_unavailable_reason(server);
            let node = self.nodes.node_for(server);
            let (status, status_label, running, active, error) = match &node {
                Ok(node) => {
                    let status = node.status(&server.id);
                    (
                        status_key(status).to_string(),
                        status.label().to_string(),
                        status_is_running(status),
                        status.is_active(),
                        None,
                    )
                }
                Err(error) => (
                    "offline".to_string(),
                    "Node offline".to_string(),
                    false,
                    false,
                    Some(error.clone()),
                ),
            };
            let (port, memory_mb, java_major, players_online, players_max) = match &node {
                Ok(node) => {
                    let properties = Self::read_properties(node.as_ref(), server);
                    let players_max = Some(properties.get_u32("max-players", 20).max(1));
                    let players_online = if running {
                        match node.execute(NodeRequest::Players {
                            server_id: server.id.clone(),
                        }) {
                            Ok(NodeReply::Players {
                                players,
                                online_count,
                                ..
                            }) => online_count.or(Some(players.len() as u32)),
                            _ => None,
                        }
                    } else {
                        Some(0)
                    };
                    let java_major = node
                        .server_java_runtime(server)
                        .map(|info| info.manifest.major);
                    (
                        properties.port(),
                        server.memory_max_mb,
                        java_major,
                        players_online,
                        players_max,
                    )
                }
                Err(_) => (25565, server.memory_max_mb, None, None, None),
            };
            let has_icon = node
                .as_ref()
                .map(|node| icon_present(node.as_ref(), server))
                .unwrap_or(false);
            out.push(ServerSummary {
                id: server.id.clone(),
                name: server.name.clone(),
                node_id: server.node_id.clone(),
                node_name,
                node_local,
                version: server.version.clone(),
                software: server.software.clone(),
                folder: path_display(&server.dir),
                port,
                memory_mb,
                java_major,
                players_online,
                players_max,
                status,
                status_label,
                running,
                active,
                access: access_label(access).to_string(),
                can_control: access.can_control(),
                can_settings: access.can_settings(),
                can_manage: access.can_manage(),
                error,
                action_unavailable_reason,
                has_icon,
            });
        }
        Ok(out)
    }

    /// Panel-wide overview for the server library: counts of the visible
    /// servers and, for owners and admins, the live host load of every node
    /// with the peaks since this panel process started.
    pub fn dashboard(&self, user_id: &str) -> Result<DashboardView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        let now = schedule::unix_now();
        let local_id = self.nodes.local_node_id();
        let mut servers_total = 0u32;
        let mut servers_running = 0u32;
        let mut servers_offline = 0u32;
        let mut players_total = 0u32;
        let mut players_known = false;
        for server in &data.config.servers {
            if !data.server_access(user_id, &server.id).can_view() {
                continue;
            }
            servers_total += 1;
            match self.nodes.node_for(server) {
                Ok(node) => {
                    if status_is_running(node.status(&server.id)) {
                        servers_running += 1;
                        if let Ok(NodeReply::Players {
                            players,
                            online_count,
                            ..
                        }) = node.execute(NodeRequest::Players {
                            server_id: server.id.clone(),
                        }) {
                            players_total += online_count.unwrap_or(players.len() as u32);
                        }
                    }
                    players_known = true;
                }
                Err(_) => servers_offline += 1,
            }
        }
        let can_view_host = users::can_manage_nodes(&user);
        let mut nodes = Vec::new();
        let mut nodes_online = 0u32;
        let mut nodes_total = 0u32;
        let mut cpu_sum = 0f32;
        let mut cpu_known = false;
        let mut memory_used_sum = 0u64;
        let mut memory_total_sum = 0u64;
        let mut memory_known = false;
        let mut disk_free_sum = 0u64;
        let mut disk_known = false;
        let mut total_peak = DashboardPeakPair::default();
        if can_view_host {
            let sources = self.dashboard_node_sources(&data, now);
            nodes_total = sources.len() as u32;
            let mut tracker = self.dashboard_peaks.lock().map_err(|_| {
                PanelError::Internal("The dashboard peaks are unavailable.".to_string())
            })?;
            for source in &sources {
                let online = source.status == "online";
                if online {
                    nodes_online += 1;
                }
                let cpu = source.stats.cpu_percent.filter(|_| online);
                let memory_used = source.stats.memory_used_bytes.filter(|_| online);
                let memory_total = source.stats.memory_total_bytes.filter(|_| online);
                let disk_free = source.stats.disk_free_bytes.filter(|_| online);
                if let Some(cpu) = cpu {
                    cpu_sum += cpu;
                    cpu_known = true;
                }
                if let (Some(used), Some(total)) = (memory_used, memory_total) {
                    memory_used_sum = memory_used_sum.saturating_add(used);
                    memory_total_sum = memory_total_sum.saturating_add(total);
                    memory_known = true;
                }
                if let Some(free) = disk_free {
                    disk_free_sum = disk_free_sum.saturating_add(free);
                    disk_known = true;
                }
                let node_peaks = tracker.observe_node(&source.id, cpu, memory_used);
                let assigned = data
                    .config
                    .servers
                    .iter()
                    .filter(|server| server_belongs_to_node(server, &source.id, &local_id))
                    .count() as u32;
                let running = source
                    .node
                    .as_ref()
                    .map(|node| {
                        data.config
                            .servers
                            .iter()
                            .filter(|server| server_belongs_to_node(server, &source.id, &local_id))
                            .filter(|server| {
                                matches!(
                                    node.status(&server.id),
                                    Status::Running | Status::RunningUntracked
                                )
                            })
                            .count() as u32
                    })
                    .unwrap_or(0);
                nodes.push(DashboardNodeSummary {
                    id: source.id.clone(),
                    name: source.name.clone(),
                    local: source.local,
                    status: source.status.clone(),
                    cpu_percent: cpu,
                    cpu_peak_percent: node_peaks.cpu_percent,
                    memory_used_bytes: memory_used,
                    memory_total_bytes: memory_total,
                    memory_peak_bytes: node_peaks.memory_used_bytes,
                    disk_free_bytes: disk_free,
                    servers_total: assigned,
                    servers_running: running,
                });
            }
            total_peak = tracker.observe_total(
                cpu_known.then_some(cpu_sum),
                memory_known.then_some(memory_used_sum),
            );
        }
        Ok(DashboardView {
            can_view_host,
            servers_total,
            servers_running,
            servers_offline,
            players_online: players_known.then_some(players_total),
            nodes_online,
            nodes_total,
            cpu_percent: cpu_known.then_some(cpu_sum),
            cpu_peak_percent: total_peak.cpu_percent,
            memory_used_bytes: memory_known.then_some(memory_used_sum),
            memory_total_bytes: memory_known.then_some(memory_total_sum),
            memory_peak_bytes: total_peak.memory_used_bytes,
            disk_free_bytes: disk_known.then_some(disk_free_sum),
            nodes,
            sampled_at: now,
        })
    }

    /// Live node records for the dashboard. Mirrors `list_nodes`: the local
    /// node is always online, and a remote node reports live stats only while
    /// it is enabled, online and has a pinned certificate.
    fn dashboard_node_sources(&self, data: &PanelData, now: i64) -> Vec<DashboardNodeSource> {
        let local_id = self.nodes.local_node_id();
        let mut out = Vec::new();
        let (local_name, local_stats, local_node) = match self.nodes.node_for_id(&local_id) {
            Ok(node) => {
                let name = node.identity().name;
                (
                    if name.trim().is_empty() {
                        "Local node".to_string()
                    } else {
                        name
                    },
                    node.node_stats(),
                    Some(node),
                )
            }
            Err(_) => ("Local node".to_string(), NodeStats::default(), None),
        };
        out.push(DashboardNodeSource {
            id: local_id,
            name: local_name,
            local: true,
            status: "online".to_string(),
            stats: local_stats,
            node: local_node,
        });
        for record in &data.nodes {
            let (status, stats, node) = if record.is_disabled() {
                ("disabled".to_string(), NodeStats::default(), None)
            } else if record.effective_status(now) == NodeStatus::Online {
                if record.certificate_fingerprint.trim().is_empty() {
                    // Token-only nodes report their load through the heartbeat.
                    (
                        "online".to_string(),
                        NodeStats {
                            cpu_percent: record.cpu_percent,
                            memory_used_bytes: record.memory_used_bytes,
                            memory_total_bytes: record.memory_total_bytes,
                            disk_free_bytes: record.disk_free_bytes,
                            disk_total_bytes: record.disk_total_bytes,
                            cpu_cores: None,
                        },
                        None,
                    )
                } else {
                    match self.nodes.node_for_id(&record.id) {
                        Ok(node) => {
                            let stats = node.node_stats();
                            ("online".to_string(), stats, Some(node))
                        }
                        Err(_) => ("offline".to_string(), NodeStats::default(), None),
                    }
                }
            } else {
                ("offline".to_string(), NodeStats::default(), None)
            };
            out.push(DashboardNodeSource {
                id: record.id.clone(),
                name: record.name.clone(),
                local: false,
                status,
                stats,
                node,
            });
        }
        out
    }

    /// Returns console lines after `after_seq` plus the current runtime state.
    pub fn console(
        &self,
        user_id: &str,
        server_id: &str,
        after_seq: u64,
    ) -> Result<ConsoleView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, access) = self.server_view(&data, user_id, server_id)?;
        let node = self.node_for(&server)?;
        let reply = node
            .execute(NodeRequest::Console {
                server_id: server.id.clone(),
                after_seq,
            })
            .map_err(PanelError::Unavailable)?;
        let (lines, cursor, reset) = match reply {
            NodeReply::Console {
                lines,
                cursor,
                reset,
            } => (lines, cursor, reset),
            _ => {
                return Err(PanelError::Internal(
                    "The node returned an unexpected console reply.".to_string(),
                ))
            }
        };
        let status = node.status(&server.id);
        let crash = if status.is_active() {
            None
        } else {
            node.crash_explanation(&server.dir)
                .map(|explanation: CrashExplanation| CrashView {
                    title: explanation.title,
                    what_happened: explanation.what_happened,
                    what_to_do: explanation.what_to_do,
                })
        };
        Ok(ConsoleView {
            status: status_key(status).to_string(),
            status_label: status.label().to_string(),
            running: status_is_running(status),
            active: status.is_active(),
            can_send: status == Status::Running
                && access.can_control()
                && self.nodes.action_unavailable_reason(&server).is_none(),
            lines,
            cursor,
            reset,
            crash,
        })
    }

    /// Starts one server on its node after checking control access and resolving
    /// a Java runtime and the launch port from `server.properties`.
    pub fn start_server(&self, user_id: &str, server_id: &str) -> Result<ActionView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        self.ensure_actions_available(&server)?;
        let _lock = self.lock_action(&server.id)?;
        let node = self.node_for(&server)?;
        self.start_on_node(&server, &user, node.as_ref())
    }

    /// Requests a graceful stop for one server after checking control access.
    pub fn stop_server(&self, user_id: &str, server_id: &str) -> Result<ActionView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        self.ensure_actions_available(&server)?;
        let _lock = self.lock_action(&server.id)?;
        let node = self.node_for(&server)?;
        match node.stop(&server.id) {
            StopOutcome::Sent => {
                self.record_audit(
                    &user,
                    audit::action::SERVER_STOP,
                    &server.name,
                    "Stop requested from the web panel",
                )?;
                let status = node.status(&server.id);
                Ok(ActionView {
                    ok: true,
                    message: format!("Stop requested for {}.", server.name),
                    status: status_key(status).to_string(),
                    status_label: status.label().to_string(),
                    running: status == Status::Running,
                    active: status.is_active(),
                })
            }
            StopOutcome::NotRunning => Err(PanelError::Conflict(format!(
                "{} is not running.",
                server.name
            ))),
            StopOutcome::Failed(error) => Err(PanelError::Unavailable(error)),
        }
    }

    /// Lists one folder inside the server folder.
    pub fn list_files(
        &self,
        user_id: &str,
        server_id: &str,
        relative: &str,
    ) -> Result<Vec<FileView>, PanelError> {
        let relative_path = safe_relative_path(relative)?;
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let node = self.node_for(&server)?;
        let entries = node
            .list_files(&server.dir, &relative_path)
            .map_err(map_file_error)?;
        Ok(entries
            .into_iter()
            .map(|entry| {
                let is_dir = entry.kind == EntryKind::Directory;
                let path = path_display(&entry.relative);
                let modified = entry
                    .modified
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map(|duration| duration.as_secs());
                FileView {
                    name: entry.name,
                    path,
                    kind: if is_dir { "directory" } else { "file" }.to_string(),
                    is_dir,
                    size: entry.size,
                    modified,
                }
            })
            .collect())
    }

    /// Reads one text file inside the server folder.
    pub fn read_file(
        &self,
        user_id: &str,
        server_id: &str,
        relative: &str,
    ) -> Result<FileContent, PanelError> {
        let relative_path = safe_relative_path(relative)?;
        if relative_path.as_os_str().is_empty() {
            return Err(PanelError::BadRequest("Choose a file.".to_string()));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let node = self.node_for(&server)?;
        let text = node
            .read_file(&server.dir, &relative_path)
            .map_err(map_file_error)?;
        Ok(FileContent {
            path: path_display(&relative_path),
            text,
        })
    }

    /// Saves an existing text file after checking control access and the
    /// editor size limit, then records the edit in the shared audit log.
    pub fn write_file(
        &self,
        user_id: &str,
        server_id: &str,
        relative: &str,
        expected: &str,
        text: &str,
        props_hash: Option<&str>,
    ) -> Result<FileContent, PanelError> {
        let relative_path = safe_relative_path(relative)?;
        if relative_path.as_os_str().is_empty() {
            return Err(PanelError::BadRequest("Choose a file.".to_string()));
        }
        if text.len() as u64 > files::MAX_EDIT_BYTES {
            return Err(PanelError::PayloadTooLarge(format!(
                "The file is larger than the {} MiB editor limit.",
                files::MAX_EDIT_BYTES / (1024 * 1024)
            )));
        }
        if expected.len() as u64 > files::MAX_EDIT_BYTES {
            return Err(PanelError::PayloadTooLarge(
                "The original file text is too large.".to_string(),
            ));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        if files::is_server_properties(&relative_path) {
            check_properties_hash(node.as_ref(), &server, props_hash, PROPS_CONFLICT)?;
        }
        node.write_file(&server.dir, &relative_path, expected, text)
            .map_err(map_file_error)?;
        let display = path_display(&relative_path);
        self.record_audit(
            &user,
            audit::action::FILE_EDIT,
            &server.name,
            &format!("Edited {display} from the web panel"),
        )?;
        Ok(FileContent {
            path: display,
            text: text.to_string(),
        })
    }

    /// Lists backups for one server and refreshes the central metadata cache.
    pub fn list_backups(
        &self,
        user_id: &str,
        server_id: &str,
    ) -> Result<Vec<BackupView>, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let node = self.node_for(&server)?;
        let backups = node
            .list_backups(&server.dir)
            .map_err(PanelError::Unavailable)?;
        self.refresh_backups(&server.id, &backups);
        Ok(backups.iter().map(backup_view).collect())
    }

    /// Creates a manual backup of the server folder.
    pub fn create_backup(&self, user_id: &str, server_id: &str) -> Result<BackupView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        let properties = Self::read_properties(node.as_ref(), &server);
        let context = ArchiveContext {
            server_id: server.id.clone(),
            server_name: server.name.clone(),
            minecraft_version: server.version.clone(),
            loader: server.software.clone(),
        };
        // Match the desktop app: pause autosaving and flush the world before
        // copying it while the server is running, then resume saves afterwards.
        let running = node.status(&server.id) == Status::Running;
        let mut resume_saves = false;
        if running && node.send(&server.id, "save-off") {
            if node.send(&server.id, "save-all flush") {
                resume_saves = true;
                // Give the server thread time to finish writing its region files.
                std::thread::sleep(std::time::Duration::from_secs(3));
            } else {
                let _ = node.send(&server.id, "save-on");
            }
        }
        let result = node.create_backup(BackupCreateRequest {
            server_dir: server.dir.clone(),
            context,
            level: properties.level_name(),
            world_only: true,
            reason: Reason::Manual,
        });
        if resume_saves {
            let _ = node.send(&server.id, "save-on");
        }
        let created =
            result.map_err(|error| PanelError::BadRequest(files::with_storage_hint(error)))?;
        let name = created
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "backup.zip".to_string());
        self.record_audit(
            &user,
            audit::action::BACKUP_CREATE,
            &server.name,
            &format!("Created {name} from the web panel"),
        )?;
        if let Ok(backups) = node.list_backups(&server.dir) {
            self.refresh_backups(&server.id, &backups);
        }
        Ok(BackupView {
            name,
            size: created.manifest.size,
            created: created.manifest.created,
            reason: created.manifest.reason.label().to_string(),
            sha256: created.manifest.sha256,
        })
    }

    /// Deletes one backup by its listed file name. Only a name that matches the
    /// node's own backup list is accepted; paths from the request are never used.
    pub fn delete_backup(
        &self,
        user_id: &str,
        server_id: &str,
        name: &str,
    ) -> Result<(), PanelError> {
        if !valid_backup_name(name) {
            return Err(PanelError::BadRequest(
                "That backup name is not valid.".to_string(),
            ));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        let backups = node
            .list_backups(&server.dir)
            .map_err(PanelError::Unavailable)?;
        let Some(backup) = backups.iter().find(|backup| backup.name == name) else {
            return Err(PanelError::NotFound(format!(
                "The backup {name} is no longer in the list."
            )));
        };
        node.delete_backup(&backup.path)
            .map_err(PanelError::Unavailable)?;
        self.record_audit(
            &user,
            audit::action::BACKUP_DELETE,
            &server.name,
            &format!("Deleted {name} from the web panel"),
        )?;
        if let Ok(remaining) = node.list_backups(&server.dir) {
            self.refresh_backups(&server.id, &remaining);
        }
        Ok(())
    }

    /// Downloads one bounded chunk of a listed backup archive through the node.
    pub fn download_backup(
        &self,
        user_id: &str,
        server_id: &str,
        name: &str,
        offset: u64,
        max_bytes: u32,
    ) -> Result<FileChunkView, PanelError> {
        if !valid_backup_name(name) {
            return Err(PanelError::BadRequest(
                "That backup name is not valid.".to_string(),
            ));
        }
        let max_bytes = if max_bytes == 0 {
            files::TRANSFER_CHUNK_BYTES as u32
        } else {
            max_bytes.min(files::TRANSFER_CHUNK_BYTES as u32)
        };
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, _access) = self.server_view(&data, user_id, server_id)?;
        let node = self.node_for(&server)?;
        let backups = node
            .list_backups(&server.dir)
            .map_err(PanelError::Unavailable)?;
        let Some(backup) = backups.iter().find(|backup| backup.name == name) else {
            return Err(PanelError::NotFound(format!(
                "The backup {name} is no longer in the list."
            )));
        };
        let relative = backup
            .path
            .strip_prefix(&server.dir)
            .map_err(|_| {
                PanelError::Unavailable(
                    "This backup is stored outside the server folder and cannot be downloaded here."
                        .to_string(),
                )
            })?
            .to_path_buf();
        let chunk = node
            .download_file_chunk(&server.dir, &relative, offset, max_bytes)
            .map_err(PanelError::Unavailable)?;
        if offset == 0 {
            self.record_audit(
                &user,
                audit::action::BACKUP_DOWNLOAD,
                &server.name,
                &format!("Downloaded {name} from the web panel"),
            )?;
        }
        Ok(FileChunkView {
            path: name.to_string(),
            offset: chunk.offset,
            total: chunk.total,
            data: chunk.data,
            eof: chunk.eof,
        })
    }

    /// Accepts the Minecraft EULA in eula.txt for one server.
    pub fn accept_eula(&self, user_id: &str, server_id: &str) -> Result<StartupView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_settings(&server, access)?;
        let node = self.node_for(&server)?;
        let existing = node
            .read_file(&server.dir, Path::new("eula.txt"))
            .unwrap_or_default();
        let updated = accept_eula_text(&existing);
        let upload_id = format!("{:032x}", crate::audit::unix_now() as u128 ^ 0x5eed);
        node.upload_file_chunk(FileUploadRequest {
            root: server.dir.clone(),
            relative: PathBuf::from("eula.txt"),
            upload_id,
            offset: 0,
            total: updated.len() as u64,
            data: base64::engine::general_purpose::STANDARD.encode(updated.as_bytes()),
            last: true,
        })
        .map_err(map_file_error)?;
        self.record_audit(
            &user,
            audit::action::CONFIG_CHANGE,
            &server.name,
            "Accepted the Minecraft EULA from the web panel",
        )?;
        let refreshed = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&refreshed, user_id, server_id)?;
        Ok(self.startup_view(node.as_ref(), &server, &refreshed.config.servers))
    }

    /// Removes a server from the panel. With `keep_files` the folder stays on
    /// disk; otherwise the local server folder and its backups are deleted.
    pub fn delete_server(
        &self,
        user_id: &str,
        server_id: &str,
        keep_files: bool,
    ) -> Result<(), PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        if !access.can_manage() {
            return Err(PanelError::Forbidden(
                "Only the server owner or an owner-role account can delete a server.".to_string(),
            ));
        }
        let local = server.is_local_node(&self.nodes.local_node_id());
        if !keep_files {
            if local {
                validate_delete_target(&server.dir)?;
            }
            if data
                .config
                .servers
                .iter()
                .any(|other| other.id != server.id && same_folder(&other.dir, &server.dir))
            {
                return Err(PanelError::Conflict(format!(
                    "Another Crafthost server entry uses {}. Remove that entry first so its files cannot be deleted by mistake.",
                    server.dir.display()
                )));
            }
        }
        let node = self.node_for(&server)?;
        if node.status(&server.id).is_active() {
            let _ = node.kill(&server.id);
        }
        if !keep_files {
            if local {
                remove_path_if_present(&server.dir)?;
            } else {
                node.delete_server_folder(&server.dir)
                    .map_err(map_remote_delete_error)?;
            }
            if let Some(external) = crate::backup::external_backups_dir(&server.id) {
                remove_path_if_present(&external)?;
            }
        }
        self.store
            .update(&mut |data| {
                data.config.servers.retain(|item| item.id != server.id);
                data.config.schedules.remove(&server.id);
                data.config
                    .shares
                    .retain(|share| share.server_id != server.id);
                data.config
                    .members
                    .retain(|member| member.server_id != server.id);
                data.config
                    .invites
                    .retain(|invite| invite.server_id != server.id);
                data.backups.remove(&server.id);
                data.audit.push(AuditEntry::new(
                    user.username.clone(),
                    user.id.clone(),
                    audit::action::SERVER_DELETE,
                    server.name.clone(),
                    if keep_files {
                        "Removed from panel, files kept"
                    } else {
                        "Server, files and backups deleted from the web panel"
                    },
                ));
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        Ok(())
    }

    /// Downloads one bounded chunk of a server file through the node. The node
    /// enforces path containment and the transfer size limit.
    pub fn download_file(
        &self,
        user_id: &str,
        server_id: &str,
        relative: &str,
        offset: u64,
        max_bytes: u32,
    ) -> Result<FileChunkView, PanelError> {
        let relative_path = safe_relative_path(relative)?;
        if relative_path.as_os_str().is_empty() {
            return Err(PanelError::BadRequest("Choose a file.".to_string()));
        }
        let max_bytes = if max_bytes == 0 {
            files::TRANSFER_CHUNK_BYTES as u32
        } else {
            max_bytes.min(files::TRANSFER_CHUNK_BYTES as u32)
        };
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, _access) = self.server_view(&data, user_id, server_id)?;
        let node = self.node_for(&server)?;
        let chunk = node
            .download_file_chunk(&server.dir, &relative_path, offset, max_bytes)
            .map_err(map_file_error)?;
        let display = path_display(&relative_path);
        self.record_audit(
            &user,
            audit::action::FILE_DOWNLOAD,
            &server.name,
            &format!("Downloaded {display} from the web panel"),
        )?;
        Ok(FileChunkView {
            path: display,
            offset: chunk.offset,
            total: chunk.total,
            data: chunk.data,
            eof: chunk.eof,
        })
    }

    /// Uploads one chunk of a file through the node. The final chunk records
    /// the upload in the audit log.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_file(
        &self,
        user_id: &str,
        server_id: &str,
        relative: &str,
        upload_id: &str,
        offset: u64,
        total: u64,
        data: &str,
        last: bool,
    ) -> Result<FileUploadView, PanelError> {
        let relative_path = safe_relative_path(relative)?;
        if relative_path.as_os_str().is_empty() {
            return Err(PanelError::BadRequest("Choose a file name.".to_string()));
        }
        if upload_id.len() < 8
            || upload_id.len() > 64
            || !upload_id
                .chars()
                .all(|character| character.is_ascii_hexdigit())
        {
            return Err(PanelError::BadRequest(
                "The upload id is not valid.".to_string(),
            ));
        }
        if total > files::MAX_TRANSFER_BYTES {
            return Err(PanelError::PayloadTooLarge(format!(
                "That file is larger than the {} MiB transfer limit.",
                files::MAX_TRANSFER_BYTES / (1024 * 1024)
            )));
        }
        if offset > total {
            return Err(PanelError::BadRequest(
                "The upload offset is not valid.".to_string(),
            ));
        }
        let max_base64 = files::TRANSFER_CHUNK_BYTES.div_ceil(3) * 4 + 4;
        if data.len() > max_base64 {
            return Err(PanelError::PayloadTooLarge(format!(
                "The upload chunk is larger than the {} KiB limit.",
                files::TRANSFER_CHUNK_BYTES / 1024
            )));
        }
        let panel_data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&panel_data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        let size = node
            .upload_file_chunk(FileUploadRequest {
                root: server.dir.clone(),
                relative: relative_path.clone(),
                upload_id: upload_id.to_string(),
                offset,
                total,
                data: data.to_string(),
                last,
            })
            .map_err(map_file_error)?;
        let display = path_display(&relative_path);
        if last {
            self.record_audit(
                &user,
                audit::action::FILE_UPLOAD,
                &server.name,
                &format!("Uploaded {display} from the web panel"),
            )?;
        }
        Ok(FileUploadView {
            path: display,
            size,
            done: last,
        })
    }

    /// Restores one listed backup through the node. A running server is
    /// stopped first, the current world is kept as a before-restore archive,
    /// then the chosen backup is restored and the server is started again
    /// when it was running before. The result reports every step.
    pub fn restore_backup(
        &self,
        user_id: &str,
        server_id: &str,
        name: &str,
    ) -> Result<RestoreView, PanelError> {
        if !valid_backup_name(name) {
            return Err(PanelError::BadRequest(
                "That backup name is not valid.".to_string(),
            ));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        self.ensure_actions_available(&server)?;
        let _lock = self.lock_action(&server.id)?;
        let node = self.node_for(&server)?;
        let backups = node
            .list_backups(&server.dir)
            .map_err(PanelError::Unavailable)?;
        let Some(backup) = backups.iter().find(|backup| backup.name == name) else {
            return Err(PanelError::NotFound(format!(
                "The backup {name} is no longer in the list."
            )));
        };
        let was_active = node.status(&server.id).is_active();
        let mut stopped_server = false;
        if was_active {
            match node.stop(&server.id) {
                StopOutcome::Sent | StopOutcome::NotRunning => {}
                StopOutcome::Failed(error) => return Err(PanelError::Unavailable(error)),
            }
            let mut stopped = false;
            for _ in 0..200 {
                if !node.status(&server.id).is_active() {
                    stopped = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            if !stopped {
                return Err(PanelError::Conflict(format!(
                    "{} is still stopping. Nothing was replaced; try the restore again once it has stopped.",
                    server.name
                )));
            }
            stopped_server = true;
            self.record_audit(
                &user,
                audit::action::SERVER_STOP,
                &server.name,
                "Stopped for a backup restore from the web panel",
            )?;
        }
        let properties = Self::read_properties(node.as_ref(), &server);
        let context = ArchiveContext {
            server_id: server.id.clone(),
            server_name: server.name.clone(),
            minecraft_version: server.version.clone(),
            loader: server.software.clone(),
        };
        let mut progress = Vec::new();
        let restore_result = node.restore_backup_with_progress(
            BackupRestoreRequest {
                server_dir: server.dir.clone(),
                archive: backup.path.clone(),
                context,
                level: properties.level_name(),
            },
            &mut |fraction, message| {
                progress.push(format!("{:.0}% {}", (fraction * 100.0).round(), message));
            },
        );
        let mut restarted_server = false;
        let mut start_error = None;
        if stopped_server {
            match self.start_on_node(&server, &user, node.as_ref()) {
                Ok(_) => restarted_server = true,
                Err(error) => start_error = Some(error.message().to_string()),
            }
        }
        let outcome = match restore_result {
            Ok(outcome) => outcome,
            Err(error) => {
                let suffix = if stopped_server {
                    match &start_error {
                        Some(reason) => format!(" The server could not be started again: {reason}"),
                        None => " The server was started again.".to_string(),
                    }
                } else {
                    String::new()
                };
                return Err(PanelError::BadRequest(format!("{error}{suffix}")));
            }
        };
        let detail = match (&start_error, stopped_server) {
            (Some(reason), _) => format!(
                "Restored {name} from the web panel; the server could not be started again: {reason}"
            ),
            (None, true) => format!(
                "Restored {name} from the web panel after stopping the server; restarted the server"
            ),
            (None, false) => format!("Restored {name} from the web panel"),
        };
        self.record_audit(&user, audit::action::BACKUP_RESTORE, &server.name, &detail)?;
        if let Ok(remaining) = node.list_backups(&server.dir) {
            self.refresh_backups(&server.id, &remaining);
        }
        let before = outcome.before.and_then(|created| {
            created
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        });
        Ok(RestoreView {
            worlds: outcome.report.worlds,
            before,
            progress,
            stopped_server,
            restarted_server,
            start_error,
        })
    }

    /// Prepares a temporary ZIP of the active world folders while the server
    /// keeps running. Autosaving is paused and the world is flushed first so
    /// the archive is a clean snapshot. The browser downloads it in chunks
    /// and then calls [`Self::finish_world_download`] to remove the snapshot.
    pub fn start_world_download(
        &self,
        user_id: &str,
        server_id: &str,
    ) -> Result<WorldDownloadView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        self.ensure_actions_available(&server)?;
        let _lock = self.lock_action(&server.id)?;
        let node = self.node_for(&server)?;
        let properties = Self::read_properties(node.as_ref(), &server);
        let context = ArchiveContext {
            server_id: server.id.clone(),
            server_name: server.name.clone(),
            minecraft_version: server.version.clone(),
            loader: server.software.clone(),
        };
        let running = node.status(&server.id) == Status::Running;
        let mut resume_saves = false;
        if running && node.send(&server.id, "save-off") {
            if node.send(&server.id, "save-all flush") {
                resume_saves = true;
                std::thread::sleep(std::time::Duration::from_secs(3));
            } else {
                let _ = node.send(&server.id, "save-on");
            }
        }
        let result = node.create_backup(BackupCreateRequest {
            server_dir: server.dir.clone(),
            context,
            level: properties.level_name(),
            world_only: true,
            reason: Reason::Download,
        });
        if resume_saves {
            let _ = node.send(&server.id, "save-on");
        }
        let created =
            result.map_err(|error| PanelError::BadRequest(files::with_storage_hint(error)))?;
        let name = created
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "world-download.zip".to_string());
        self.record_audit(
            &user,
            audit::action::WORLD_DOWNLOAD,
            &server.name,
            &format!("Prepared world ZIP {name} for download from the web panel"),
        )?;
        Ok(WorldDownloadView {
            name,
            size: created.manifest.size,
            running,
        })
    }

    /// Downloads one bounded chunk of a prepared world snapshot.
    pub fn download_world(
        &self,
        user_id: &str,
        server_id: &str,
        name: &str,
        offset: u64,
        max_bytes: u32,
    ) -> Result<FileChunkView, PanelError> {
        if !valid_backup_name(name) || !name.starts_with(crate::backup::WORLD_DOWNLOAD_PREFIX) {
            return Err(PanelError::BadRequest(
                "That world download name is not valid.".to_string(),
            ));
        }
        let max_bytes = if max_bytes == 0 {
            files::TRANSFER_CHUNK_BYTES as u32
        } else {
            max_bytes.min(files::TRANSFER_CHUNK_BYTES as u32)
        };
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        let relative = std::path::PathBuf::from("backups").join(name);
        let chunk = node
            .download_file_chunk(&server.dir, &relative, offset, max_bytes)
            .map_err(PanelError::Unavailable)?;
        if offset == 0 {
            self.record_audit(
                &user,
                audit::action::WORLD_DOWNLOAD,
                &server.name,
                &format!("Downloaded world ZIP {name} from the web panel"),
            )?;
        }
        Ok(FileChunkView {
            path: name.to_string(),
            offset: chunk.offset,
            total: chunk.total,
            data: chunk.data,
            eof: chunk.eof,
        })
    }

    /// Removes one temporary world snapshot after the browser download ends.
    pub fn finish_world_download(
        &self,
        user_id: &str,
        server_id: &str,
        name: &str,
    ) -> Result<(), PanelError> {
        if !valid_backup_name(name) || !name.starts_with(crate::backup::WORLD_DOWNLOAD_PREFIX) {
            return Err(PanelError::BadRequest(
                "That world download name is not valid.".to_string(),
            ));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        let path = server.dir.join("backups").join(name);
        node.delete_backup(&path).map_err(PanelError::BadRequest)
    }

    /// Applies backup retention through the node. Only scheduled archives are
    /// removed; manual and before-restore archives are kept.
    pub fn prune_backups(
        &self,
        user_id: &str,
        server_id: &str,
        keep: u32,
        days: u32,
    ) -> Result<PruneView, PanelError> {
        if !(1..=1000).contains(&keep) {
            return Err(PanelError::BadRequest(
                "Keep between 1 and 1000 automatic backups.".to_string(),
            ));
        }
        if days > 3650 {
            return Err(PanelError::BadRequest(
                "The retention day window must be 3650 days or less.".to_string(),
            ));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        let outcome = node
            .prune_backups(BackupPruneRequest {
                server_dir: server.dir.clone(),
                retention: Retention { keep, days },
                now: schedule::unix_now(),
            })
            .map_err(PanelError::Unavailable)?;
        self.record_audit(
            &user,
            audit::action::BACKUP_RETENTION,
            &server.name,
            &format!(
                "Retention keep {keep}, days {days}: removed {} from the web panel",
                outcome.removed
            ),
        )?;
        if let Ok(remaining) = node.list_backups(&server.dir) {
            self.refresh_backups(&server.id, &remaining);
        }
        Ok(PruneView {
            removed: outcome.removed,
            cleanup_error: outcome.cleanup_error,
        })
    }

    /// Runs automatic backups whose timer is due at `now`. The server must be
    /// running. After each new scheduled archive, the configured retention is
    /// applied so old automatic backups are removed by plan. Returns how many
    /// backup jobs were due and started.
    pub fn run_due_backups(&self, now: i64) -> Result<usize, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let mut statuses = Vec::new();
        for server in &data.config.servers {
            let running = self
                .node_for(server)
                .ok()
                .is_some_and(|node| node.status(&server.id) == Status::Running);
            statuses.push((server.id.clone(), running));
        }
        let mut schedules = data.config.schedules.clone();
        let tick = schedules.advance_backups(now, &statuses);
        if tick.changed {
            self.store
                .update(&mut |data| {
                    data.config.schedules = schedules.clone();
                    Ok(())
                })
                .map_err(PanelError::Internal)?;
        }
        let mut count = 0;
        for action in tick.actions {
            if let schedule::ScheduleAction::Backup {
                server_id,
                keep,
                keep_days,
            } = action
            {
                self.run_scheduled_backup(&server_id, keep, keep_days, now);
                count += 1;
            }
        }
        Ok(count)
    }

    fn run_scheduled_backup(&self, server_id: &str, keep: u32, keep_days: u32, now: i64) {
        let Ok(data) = self.store.load() else {
            return;
        };
        let Some(server) = data.config.find(server_id).cloned() else {
            return;
        };
        let (outcome, detail, removed) = self.execute_scheduled_backup(&server, keep, keep_days);
        let audit_entry = AuditEntry::new(
            "Scheduler",
            "system",
            audit::action::BACKUP_CREATE,
            server.name.clone(),
            detail.clone(),
        );
        let retention_entry = (removed > 0).then(|| {
            AuditEntry::new(
                "Scheduler",
                "system",
                audit::action::BACKUP_RETENTION,
                server.name.clone(),
                format!(
                    "Automatic retention removed {removed} old backup{} after the scheduled backup",
                    if removed == 1 { "" } else { "s" }
                ),
            )
        });
        let _ = self.store.update(&mut |data| {
            data.config
                .schedules
                .record_backup(server_id, now, outcome, detail.clone());
            if matches!(
                outcome,
                schedule::RunOutcome::Failed | schedule::RunOutcome::Warning
            ) {
                let title = if outcome == schedule::RunOutcome::Failed {
                    format!("Automatic backup failed: {}", server.name)
                } else {
                    format!("Automatic backup finished with warnings: {}", server.name)
                };
                crate::notify::push(
                    &mut data.config,
                    now,
                    crate::notify::NotificationKind::Backup,
                    &server.id,
                    &server.name,
                    &title,
                    &detail,
                    &format!("backup-{}-{}", server.id, now / 60),
                );
            }
            data.audit.push(audit_entry.clone());
            if let Some(entry) = retention_entry.clone() {
                data.audit.push(entry);
            }
            Ok(())
        });
        if let Ok(node) = self.node_for(&server) {
            if let Ok(backups) = node.list_backups(&server.dir) {
                self.refresh_backups(&server.id, &backups);
            }
        }
    }

    fn execute_scheduled_backup(
        &self,
        server: &ServerConfig,
        keep: u32,
        keep_days: u32,
    ) -> (schedule::RunOutcome, String, usize) {
        let node = match self.node_for(server) {
            Ok(node) => node,
            Err(error) => {
                return (
                    schedule::RunOutcome::Failed,
                    format!("Automatic backup failed: {}", error.message()),
                    0,
                )
            }
        };
        if let Some(reason) = self.nodes.action_unavailable_reason(server) {
            return (
                schedule::RunOutcome::Aborted,
                format!("Automatic backup skipped: {reason}"),
                0,
            );
        }
        let _lock = match self.lock_action(&server.id) {
            Ok(lock) => lock,
            Err(error) => {
                return (
                    schedule::RunOutcome::Aborted,
                    format!("Automatic backup skipped: {}", error.message()),
                    0,
                )
            }
        };
        if node.status(&server.id) != Status::Running {
            return (
                schedule::RunOutcome::Aborted,
                "Automatic backup skipped: the server is not running".to_string(),
                0,
            );
        }
        let properties = Self::read_properties(node.as_ref(), server);
        let context = ArchiveContext {
            server_id: server.id.clone(),
            server_name: server.name.clone(),
            minecraft_version: server.version.clone(),
            loader: server.software.clone(),
        };
        let mut resume_saves = false;
        if node.send(&server.id, "save-off") {
            if node.send(&server.id, "save-all flush") {
                resume_saves = true;
                std::thread::sleep(std::time::Duration::from_secs(3));
            } else {
                let _ = node.send(&server.id, "save-on");
            }
        }
        let result = node.create_backup(BackupCreateRequest {
            server_dir: server.dir.clone(),
            context,
            level: properties.level_name(),
            world_only: true,
            reason: Reason::Scheduled,
        });
        if resume_saves {
            let _ = node.send(&server.id, "save-on");
        }
        let created = match result {
            Ok(created) => created,
            Err(error) => {
                return (
                    schedule::RunOutcome::Failed,
                    format!("Automatic backup failed: {error}"),
                    0,
                )
            }
        };
        let name = created
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "auto-backup.zip".to_string());
        let prune = node
            .prune_backups(BackupPruneRequest {
                server_dir: server.dir.clone(),
                retention: Retention {
                    keep: keep.max(1),
                    days: keep_days,
                },
                now: schedule::unix_now(),
            })
            .unwrap_or_default();
        if let Some(error) = &prune.cleanup_error {
            return (
                schedule::RunOutcome::Warning,
                format!("Automatic backup saved as {name}; cleanup failed: {error}"),
                prune.removed,
            );
        }
        let detail = if prune.removed > 0 {
            format!(
                "Automatic backup saved as {name}; removed {} old backup{}",
                prune.removed,
                if prune.removed == 1 { "" } else { "s" }
            )
        } else {
            format!("Automatic backup saved as {name}")
        };
        (schedule::RunOutcome::Success, detail, prune.removed)
    }

    /// Lists panel access tokens for an owner. The hashes and raw values never
    /// leave the server.
    pub fn list_access_tokens(&self, actor_id: &str) -> Result<Vec<AccessTokenView>, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let actor = self.user(&data, actor_id)?;
        if actor.role != Role::Owner {
            return Err(PanelError::Forbidden(
                "Only an owner-role account can manage remote access tokens.".to_string(),
            ));
        }
        Ok(data
            .access_tokens
            .iter()
            .map(|token| AccessTokenView {
                id: token.id.clone(),
                label: token.label.clone(),
                created_by: token.created_by.clone(),
                created_at: token.created_at,
                last_used_at: token.last_used_at,
                expires_at: token.expires_at,
            })
            .collect())
    }

    /// Creates a remote access token. The raw token is returned once and only
    /// its SHA-256 hash is stored.
    pub fn create_access_token(
        &self,
        actor_id: &str,
        label: &str,
        expires_at: Option<i64>,
        now: i64,
    ) -> Result<(AccessTokenView, String), PanelError> {
        let label = label.trim();
        if label.is_empty() {
            return Err(PanelError::BadRequest(
                "Give the access token a short label so you can recognise it later.".to_string(),
            ));
        }
        if label.chars().count() > 60 {
            return Err(PanelError::BadRequest(
                "The access token label can have at most 60 characters.".to_string(),
            ));
        }
        if let Some(expiry) = expires_at {
            if expiry <= now {
                return Err(PanelError::BadRequest(
                    "The access token expiry must be in the future.".to_string(),
                ));
            }
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let actor = self.user(&data, actor_id)?;
        if actor.role != Role::Owner {
            return Err(PanelError::Forbidden(
                "Only an owner-role account can manage remote access tokens.".to_string(),
            ));
        }
        if data.access_tokens.len() >= 20 {
            return Err(PanelError::Conflict(
                "This panel already has 20 access tokens. Revoke an old token first.".to_string(),
            ));
        }
        let raw = format!("cpa_{}", crate::node::token::generate());
        let token_hash = crate::node::token::hash_token(&raw);
        let id = format!("access-{}", crate::node::token::generate());
        let token = panel::AccessToken {
            id: id.clone(),
            label: label.to_string(),
            token_hash,
            created_by: actor.id.clone(),
            created_at: now,
            last_used_at: None,
            expires_at,
        };
        let view = AccessTokenView {
            id,
            label: token.label.clone(),
            created_by: token.created_by.clone(),
            created_at: now,
            last_used_at: None,
            expires_at,
        };
        self.store
            .update(&mut |data| {
                if !data
                    .users
                    .iter()
                    .any(|user| user.id == actor_id && user.is_enabled())
                {
                    return Err("sign in to continue".to_string());
                }
                data.access_tokens.push(token.clone());
                data.audit.push(AuditEntry::new(
                    actor.username.clone(),
                    actor.id.clone(),
                    audit::action::ACCESS_TOKEN_CREATE,
                    label.to_string(),
                    match expires_at {
                        Some(expiry) => {
                            format!("Remote access token created, expires at {expiry}")
                        }
                        None => "Remote access token created, no expiry".to_string(),
                    },
                ));
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        Ok((view, raw))
    }

    /// Revokes one remote access token. Existing browser sessions stay signed
    /// in until they end, but new external requests need another valid token.
    pub fn revoke_access_token(&self, actor_id: &str, id: &str) -> Result<(), PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let actor = self.user(&data, actor_id)?;
        if actor.role != Role::Owner {
            return Err(PanelError::Forbidden(
                "Only an owner-role account can manage remote access tokens.".to_string(),
            ));
        }
        let Some(token) = data.access_tokens.iter().find(|token| token.id == id) else {
            return Err(PanelError::NotFound(
                "That access token no longer exists.".to_string(),
            ));
        };
        let label = token.label.clone();
        self.store
            .update(&mut |data| {
                data.access_tokens.retain(|token| token.id != id);
                data.audit.push(AuditEntry::new(
                    actor.username.clone(),
                    actor.id.clone(),
                    audit::action::ACCESS_TOKEN_REVOKE,
                    label.clone(),
                    "Remote access token revoked from the web panel",
                ));
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        Ok(())
    }

    /// Lists active web sessions. Owners and admins see every signed-in
    /// account; other users see only their own sessions.
    pub fn list_sessions(
        &self,
        actor_id: &str,
        current_session_id: &str,
        now: i64,
    ) -> Result<Vec<SessionView>, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let actor = self.user(&data, actor_id)?;
        let can_see_all = matches!(actor.role, Role::Owner | Role::Admin);
        let mut sessions: Vec<SessionView> = data
            .web_sessions
            .iter()
            .filter(|session| session.expires_at > now)
            .filter(|session| can_see_all || session.user_id == actor.id)
            .filter_map(|session| {
                let user = data.users.iter().find(|user| user.id == session.user_id)?;
                if !user.is_enabled() {
                    return None;
                }
                let id = session.public_id();
                Some(SessionView {
                    current: id == current_session_id,
                    id,
                    user_id: user.id.clone(),
                    username: user.username.clone(),
                    role: user.role.label().to_string(),
                    ip: session.ip.clone(),
                    user_agent: session.user_agent.clone(),
                    created_at: session.created_at,
                    last_seen_at: session.last_seen_at.max(session.created_at),
                    expires_at: session.expires_at,
                    via: session.via.clone(),
                })
            })
            .collect();
        sessions.sort_by_key(|session| std::cmp::Reverse(session.created_at));
        Ok(sessions)
    }

    /// Ends one signed-in web session. A user can end their own sessions;
    /// owners and admins can end sessions of accounts they manage.
    pub fn revoke_session(
        &self,
        actor_id: &str,
        current_session_id: &str,
        id: &str,
    ) -> Result<(), PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let actor = self.user(&data, actor_id)?;
        let Some(session) = data
            .web_sessions
            .iter()
            .find(|session| session.public_id() == id)
            .cloned()
        else {
            return Err(PanelError::NotFound(
                "That session is no longer signed in.".to_string(),
            ));
        };
        let target = data
            .users
            .iter()
            .find(|user| user.id == session.user_id)
            .cloned()
            .ok_or_else(|| PanelError::NotFound("That account no longer exists.".to_string()))?;
        if target.id != actor.id && !users::can_manage_user(&actor, &target) {
            return Err(PanelError::Forbidden(
                "You cannot end that account's session.".to_string(),
            ));
        }
        let target_name = target.username.clone();
        let _ = current_session_id;
        self.store
            .update(&mut |data| {
                data.web_sessions
                    .retain(|candidate| candidate.token_hash != session.token_hash);
                data.audit.push(AuditEntry::new(
                    actor.username.clone(),
                    actor.id.clone(),
                    audit::action::SESSION_REVOKE,
                    target_name.clone(),
                    "Web session ended from the signed-in sessions list",
                ));
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        Ok(())
    }

    /// Probes every non-disabled remote node that is due. Healthy nodes are
    /// checked every five seconds; failures use the reconnect backoff. Each
    /// result stores the status, last successful answer and agent version in
    /// the panel document.
    pub fn refresh_node_health(&self) -> Result<(), PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let now = schedule::unix_now();
        self.expire_pairing_code(now);
        let mut outcomes: Vec<(String, Result<NodeHealthInfo, String>)> = Vec::new();
        for record in &data.nodes {
            if record.is_disabled() || record.certificate_fingerprint.trim().is_empty() {
                // Token-only nodes report health through their heartbeat.
                continue;
            }
            if !self.node_health.is_probe_due(&record.id, now) {
                continue;
            }
            let result = self.nodes.probe_node(&record.id);
            match &result {
                Ok(info) => self
                    .node_health
                    .record_health_success(&record.id, now, info),
                Err(error) => self.node_health.record_failure_at(&record.id, error, now),
            }
            let changed = match &result {
                Ok(info) => {
                    record.status != NodeStatus::Online
                        || now > record.last_seen
                        || (!info.agent_version.is_empty()
                            && record.agent_version != info.agent_version)
                        || (info.protocol_version != 0
                            && record.protocol_version != info.protocol_version)
                }
                Err(_) => record.status != NodeStatus::Offline,
            };
            if changed {
                outcomes.push((record.id.clone(), result));
            }
        }
        if outcomes.is_empty() {
            return Ok(());
        }
        self.store
            .update(&mut |data| {
                let mut events: Vec<(String, String, bool)> = Vec::new();
                for (id, result) in &outcomes {
                    let Some(record) = data.nodes.iter_mut().find(|record| record.id == *id) else {
                        continue;
                    };
                    if record.is_disabled() {
                        continue;
                    }
                    let was_online = record.status == NodeStatus::Online;
                    match result {
                        Ok(info) => {
                            record.status = NodeStatus::Online;
                            record.last_seen = now;
                            if !info.agent_version.trim().is_empty() {
                                record.agent_version = info.agent_version.clone();
                            }
                            if info.protocol_version != 0 {
                                record.protocol_version = info.protocol_version;
                            }
                            if !was_online {
                                events.push((record.id.clone(), record.name.clone(), true));
                            }
                        }
                        Err(error) => {
                            record.status = NodeStatus::Offline;
                            if was_online {
                                events.push((record.id.clone(), record.name.clone(), false));
                            }
                            let _ = error;
                        }
                    }
                }
                for (id, name, online) in events {
                    push_node_status_notification(&mut data.config, now, &id, &name, online, None);
                }
                Ok(())
            })
            .map(|_| ())
            .map_err(PanelError::Internal)
    }

    /// Finds the node for a token-only request. A wrong token is 401, an
    /// expired or rotated token is 401 with an expiry message, and a disabled
    /// node is 403.
    fn token_node<'a>(
        data: &'a PanelData,
        token: &str,
        now: i64,
    ) -> Result<&'a crate::node::NodeRecord, PanelError> {
        let record = data
            .nodes
            .iter()
            .find(|record| record.verify_token(token))
            .ok_or_else(|| PanelError::Unauthorized("The node token is not valid.".to_string()))?;
        if record.is_token_expired(now) {
            return Err(PanelError::Unauthorized(
                "The node token has expired. Rotate the token in the panel and start the node again."
                    .to_string(),
            ));
        }
        if record.is_disabled() {
            return Err(PanelError::Forbidden("This node is disabled.".to_string()));
        }
        Ok(record)
    }

    /// Token-only node registration. The node sends its long-lived token; the
    /// panel finds the matching record by token hash and marks it online. No
    /// session or cookie is involved, so the node needs only the panel URL.
    pub fn register_node(
        &self,
        request: &NodeRegisterRequest,
        now: i64,
    ) -> Result<NodeRegisterResponse, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let record = Self::token_node(&data, &request.token, now)?;
        let node_id = record.id.clone();
        let agent_version = request.agent_version.trim().to_string();
        let requested_name = request.name.trim().to_string();
        self.store
            .update(&mut |data| {
                if let Some(record) = data.nodes.iter_mut().find(|record| record.id == node_id) {
                    if !record.is_disabled() {
                        record.mark_seen(now);
                        if !agent_version.is_empty() {
                            record.agent_version = agent_version.clone();
                        }
                        if !request.platform.trim().is_empty() {
                            record.platform = request.platform.trim().chars().take(32).collect();
                        }
                        if record.name.trim().is_empty() && !requested_name.is_empty() {
                            record.name = requested_name.clone();
                        }
                    }
                }
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        let name = self
            .store
            .load()
            .ok()
            .and_then(|data| data.nodes.into_iter().find(|record| record.id == node_id))
            .map(|record| record.name)
            .unwrap_or_default();
        Ok(NodeRegisterResponse {
            ok: true,
            node_id,
            name,
            heartbeat_seconds: NODE_HEARTBEAT_SECONDS,
            timeout_seconds: NODE_HEARTBEAT_TIMEOUT_SECONDS,
        })
    }

    /// Token-only heartbeat: updates status, last seen time, server list and
    /// load. A missing heartbeat makes `effective_status` report offline.
    pub fn node_heartbeat(
        &self,
        request: &NodeHeartbeatRequest,
        now: i64,
    ) -> Result<NodeHeartbeatResponse, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let record = Self::token_node(&data, &request.token, now)?;
        let node_id = record.id.clone();
        let servers: Vec<String> = request
            .servers
            .iter()
            .map(|name| name.trim())
            .filter(|name| !name.is_empty())
            .take(500)
            .map(|name| name.chars().take(120).collect())
            .collect();
        let server_count = request.server_count.max(servers.len() as u32);
        let cpu_percent = request.cpu_percent;
        let memory_used_bytes = request.memory_used_bytes;
        let memory_total_bytes = request.memory_total_bytes;
        let disk_free_bytes = request.disk_free_bytes;
        let disk_total_bytes = request.disk_total_bytes;
        self.store
            .update(&mut |data| {
                let mut came_online = None;
                if let Some(record) = data.nodes.iter_mut().find(|record| record.id == node_id) {
                    let was_online = record.effective_status(now) == NodeStatus::Online;
                    record.apply_heartbeat(
                        now,
                        server_count,
                        servers.clone(),
                        cpu_percent,
                        memory_used_bytes,
                        memory_total_bytes,
                        disk_free_bytes,
                        disk_total_bytes,
                    );
                    if !was_online && record.status == NodeStatus::Online {
                        came_online = Some(record.name.clone());
                    }
                }
                if let Some(name) = came_online {
                    push_node_status_notification(
                        &mut data.config,
                        now,
                        &node_id,
                        &name,
                        true,
                        None,
                    );
                }
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        Ok(NodeHeartbeatResponse {
            ok: true,
            node_id,
            heartbeat_seconds: NODE_HEARTBEAT_SECONDS,
        })
    }

    /// Token-only clean shutdown: the node reports offline at once so the
    /// panel does not wait for the heartbeat timeout.
    pub fn node_offline(
        &self,
        request: &NodeOfflineRequest,
        now: i64,
    ) -> Result<NodeOfflineResponse, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let record = Self::token_node(&data, &request.token, now)?;
        let node_id = record.id.clone();
        self.store
            .update(&mut |data| {
                let mut went_offline = None;
                if let Some(record) = data.nodes.iter_mut().find(|record| record.id == node_id) {
                    if !record.is_disabled() {
                        if record.status == NodeStatus::Online {
                            went_offline = Some(record.name.clone());
                        }
                        record.status = NodeStatus::Offline;
                    }
                }
                if let Some(name) = went_offline {
                    push_node_status_notification(
                        &mut data.config,
                        now,
                        &node_id,
                        &name,
                        false,
                        Some("The node stopped and reported offline."),
                    );
                }
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        Ok(NodeOfflineResponse { ok: true, node_id })
    }

    /// Pairs a node that entered a short code from the main computer. The code
    /// is single use and short lived; success creates a token-only node record
    /// (name, platform, token hash) and returns the raw token once. No
    /// connection to the node is made, so the node opens no port and connects
    /// outbound with its heartbeat afterwards.
    pub fn pair_node(
        &self,
        request: &crate::node::PairNodeRequest,
        now: i64,
    ) -> Result<crate::node::PairNodeResponse, PanelError> {
        let _guard = self
            .pairing_lock
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let dir = self
            .data_dir
            .as_ref()
            .ok_or_else(|| PanelError::Internal("Pairing storage is unavailable.".to_string()))?;
        let mut codes = crate::node::PanelPairingCodes::load(dir).map_err(PanelError::Internal)?;
        codes
            .redeem(&request.code, now)
            .map_err(PanelError::BadRequest)?;
        let platform: String = {
            let trimmed = request.platform.trim();
            if trimmed.is_empty() {
                "Unknown".to_string()
            } else {
                trimmed.chars().take(32).collect()
            }
        };
        let name: String = {
            let trimmed = request.name.trim();
            if trimmed.is_empty() {
                format!("{platform} node")
            } else if trimmed.chars().count() > 64 {
                return Err(PanelError::BadRequest(
                    "The node name must be 64 characters or less.".to_string(),
                ));
            } else {
                trimmed.chars().collect()
            }
        };
        if name.chars().any(char::is_control) {
            return Err(PanelError::BadRequest(
                "The node name contains invalid characters.".to_string(),
            ));
        }
        let agent_version: String = request
            .agent_version
            .trim()
            .chars()
            .filter(|character| !character.is_control())
            .take(64)
            .collect();
        let address: String = {
            let trimmed = request.panel_url.trim();
            if trimmed.is_empty() {
                "Outbound HTTPS".to_string()
            } else {
                trimmed.chars().take(255).collect()
            }
        };
        let mut token = String::new();
        let mut node_id = String::new();
        self.store
            .update(&mut |data| {
                node_id = loop {
                    let candidate = format!("node-{}", &crate::node::token::generate()[..12]);
                    if data.nodes.iter().all(|record| record.id != candidate)
                        && candidate != crate::node::LOCAL_NODE_ID
                    {
                        break candidate;
                    }
                };
                token = crate::node::token::generate();
                let record = crate::node::nodes::NodeRecord {
                    id: node_id.clone(),
                    name: name.clone(),
                    address: address.clone(),
                    certificate_fingerprint: String::new(),
                    agent_version: agent_version.clone(),
                    platform: platform.clone(),
                    protocol_version: crate::node::PROTOCOL_VERSION,
                    last_seen: 0,
                    status: NodeStatus::Unknown,
                    token_hash: crate::node::token::hash_token(&token),
                    ..Default::default()
                };
                data.nodes.push(record);
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        codes.save(dir).map_err(PanelError::Internal)?;
        Ok(crate::node::PairNodeResponse {
            ok: true,
            node_id,
            name,
            token,
            heartbeat_seconds: NODE_HEARTBEAT_SECONDS,
            timeout_seconds: NODE_HEARTBEAT_TIMEOUT_SECONDS,
        })
    }

    /// Rotates one node token. The old token stops working at once; the node
    /// must register again with the new token. The raw token is returned once.
    pub fn rotate_node_token(
        &self,
        user_id: &str,
        node_id: &str,
    ) -> Result<RotatedNodeToken, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can rotate a node token.".to_string(),
            ));
        }
        let record = data
            .nodes
            .iter()
            .find(|record| record.id == node_id)
            .ok_or_else(|| {
                PanelError::NotFound("That node is no longer in the list.".to_string())
            })?;
        let name = record.name.clone();
        let mut issued: Option<String> = None;
        self.store
            .update(&mut |data| {
                let record = data
                    .nodes
                    .iter_mut()
                    .find(|record| record.id == node_id)
                    .ok_or_else(|| "That node is no longer in the list.".to_string())?;
                issued = Some(record.rotate_token());
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        let token = issued.ok_or_else(|| {
            PanelError::Internal("The node token could not be rotated.".to_string())
        })?;
        self.record_audit(
            &user,
            audit::action::NODE_ROTATE,
            &name,
            "Node token rotated from the panel",
        )?;
        Ok(RotatedNodeToken {
            node_id: node_id.to_string(),
            name,
            token,
            heartbeat_seconds: NODE_HEARTBEAT_SECONDS,
            timeout_seconds: NODE_HEARTBEAT_TIMEOUT_SECONDS,
        })
    }

    /// Creates a remote node record with its endpoint, configured capacity and
    /// an optional access token. A generated token is returned once.
    pub fn create_node(
        &self,
        user_id: &str,
        input: NodeInput,
    ) -> Result<SavedNodeView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can add a node.".to_string(),
            ));
        }
        let (name, address, token) = validate_node_input(&input)?;
        let id = loop {
            let candidate = format!("node-{}", &crate::node::token::generate()[..12]);
            if !data.nodes.iter().any(|record| record.id == candidate) {
                break candidate;
            }
        };
        let (mut record, generated) = crate::node::NodeRecord::new_token_node(&id, &name, &address);
        record.port = input.port;
        record.total_ram_mb = input.total_ram_mb;
        record.total_disk_mb = input.total_disk_mb;
        record.max_servers = input.max_servers;
        let returned_token = if token.is_empty() {
            Some(generated)
        } else {
            record.token_hash = crate::node::token::hash_token(&token);
            None
        };
        self.store
            .update(&mut |data| {
                data.nodes.push(record.clone());
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        self.record_audit(
            &user,
            audit::action::NODE_ADD,
            &name,
            &format!("{} at {}:{}", record.id, address, input.port),
        )?;
        Ok(SavedNodeView {
            node_id: record.id,
            name,
            address,
            port: input.port,
            total_ram_mb: input.total_ram_mb,
            total_disk_mb: input.total_disk_mb,
            max_servers: input.max_servers,
            token: returned_token,
            heartbeat_seconds: NODE_HEARTBEAT_SECONDS,
            timeout_seconds: NODE_HEARTBEAT_TIMEOUT_SECONDS,
        })
    }

    /// Edits one remote node's endpoint, capacity and optional access token.
    pub fn update_node(
        &self,
        user_id: &str,
        input: NodeInput,
    ) -> Result<SavedNodeView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can edit a node.".to_string(),
            ));
        }
        let node_id = input.node_id.trim();
        if node_id.is_empty()
            || node_id == self.nodes.local_node_id()
            || node_id == crate::node::LOCAL_NODE_ID
        {
            return Err(PanelError::BadRequest(
                "The local node cannot be edited.".to_string(),
            ));
        }
        let (name, address, token) = validate_node_input(&input)?;
        if !data.nodes.iter().any(|record| record.id == node_id) {
            return Err(PanelError::NotFound(
                "That node is no longer in the list.".to_string(),
            ));
        }
        let token_changed = !token.is_empty();
        self.store
            .update(&mut |data| {
                let record = data
                    .nodes
                    .iter_mut()
                    .find(|record| record.id == node_id)
                    .ok_or_else(|| "That node is no longer in the list.".to_string())?;
                record.name = name.clone();
                record.address = address.clone();
                record.port = input.port;
                record.total_ram_mb = input.total_ram_mb;
                record.total_disk_mb = input.total_disk_mb;
                record.max_servers = input.max_servers;
                if token_changed {
                    record.token_hash = crate::node::token::hash_token(&token);
                    record.token_expires_at = 0;
                    if !record.is_disabled() {
                        record.status = NodeStatus::Offline;
                    }
                }
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        self.record_audit(
            &user,
            audit::action::NODE_EDIT,
            &name,
            &format!(
                "Updated {}:{} ({} MB RAM, {} MB disk, max {} servers){}",
                address,
                input.port,
                input.total_ram_mb,
                input.total_disk_mb,
                input.max_servers,
                if token_changed {
                    ", token replaced"
                } else {
                    ""
                }
            ),
        )?;
        Ok(SavedNodeView {
            node_id: node_id.to_string(),
            name,
            address,
            port: input.port,
            total_ram_mb: input.total_ram_mb,
            total_disk_mb: input.total_disk_mb,
            max_servers: input.max_servers,
            token: None,
            heartbeat_seconds: NODE_HEARTBEAT_SECONDS,
            timeout_seconds: NODE_HEARTBEAT_TIMEOUT_SECONDS,
        })
    }

    /// Tests one node connection and returns a clear result category.
    pub fn test_node_connection(
        &self,
        user_id: &str,
        node_id: &str,
    ) -> Result<NodeConnectionTestView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can test a node.".to_string(),
            ));
        }
        let node_id = node_id.trim();
        let local_id = self.nodes.local_node_id();
        let now = schedule::unix_now();
        if node_id.is_empty() || node_id == local_id || node_id == crate::node::LOCAL_NODE_ID {
            let info = self.nodes.probe_node(&local_id).ok();
            self.record_audit(
                &user,
                audit::action::NODE_TEST,
                "Local node",
                "Connection test from the web panel: Reachable",
            )?;
            return Ok(NodeConnectionTestView {
                node_id: local_id.clone(),
                name: "Local node".to_string(),
                result: "reachable".to_string(),
                ok: true,
                message: "Reachable".to_string(),
                agent_version: info
                    .as_ref()
                    .map(|info| info.agent_version.clone())
                    .unwrap_or_else(|| crate::version::VERSION.to_string()),
                protocol_version: info
                    .map(|info| info.protocol_version)
                    .unwrap_or(crate::node::PROTOCOL_VERSION),
                last_contact: now,
            });
        }
        let name = data
            .nodes
            .iter()
            .find(|record| record.id == node_id)
            .map(|record| record.name.clone())
            .ok_or_else(|| {
                PanelError::NotFound("That node is no longer in the list.".to_string())
            })?;
        if data
            .nodes
            .iter()
            .any(|record| record.id == node_id && record.is_disabled())
        {
            return Err(PanelError::BadRequest("This node is disabled.".to_string()));
        }
        let mut agent_version = String::new();
        let mut protocol_version = 0u32;
        let (outcome, detail) = match self.nodes.probe_node(node_id) {
            Ok(info) => {
                agent_version = info.agent_version.clone();
                protocol_version = info.protocol_version;
                if info.protocol_version != crate::node::PROTOCOL_VERSION {
                    (
                        crate::node::NodeProbeOutcome::VersionMismatch,
                        format!(
                            "node protocol {} does not match panel protocol {}",
                            info.protocol_version,
                            crate::node::PROTOCOL_VERSION
                        ),
                    )
                } else {
                    (crate::node::NodeProbeOutcome::Reachable, String::new())
                }
            }
            Err(error) => {
                let outcome = crate::node::classify_probe_error(&error);
                (outcome, error)
            }
        };
        let message = if outcome == crate::node::NodeProbeOutcome::Unreachable {
            format!("Not reachable: {detail}")
        } else {
            outcome.message().to_string()
        };
        if outcome == crate::node::NodeProbeOutcome::Reachable {
            self.store
                .update(&mut |data| {
                    if let Some(record) = data.nodes.iter_mut().find(|record| record.id == node_id)
                    {
                        record.mark_seen(now);
                        if !agent_version.trim().is_empty() {
                            record.agent_version = agent_version.clone();
                        }
                        record.protocol_version = protocol_version;
                    }
                    Ok(())
                })
                .map_err(PanelError::Internal)?;
        }
        self.record_audit(
            &user,
            audit::action::NODE_TEST,
            &name,
            &format!("Connection test from the web panel: {message}"),
        )?;
        let last_contact = self
            .store
            .load()
            .ok()
            .and_then(|data| data.nodes.into_iter().find(|record| record.id == node_id))
            .map(|record| record.last_seen)
            .unwrap_or(0);
        Ok(NodeConnectionTestView {
            node_id: node_id.to_string(),
            name,
            result: outcome.code().to_string(),
            ok: outcome == crate::node::NodeProbeOutcome::Reachable,
            message,
            agent_version,
            protocol_version,
            last_contact,
        })
    }

    /// Creates a short single-use pairing code on this main computer, like
    /// the desktop "Pair a node" dialog. The gateway answers pairing requests
    /// on loopback and the LAN pairing port until the code is used, expires
    /// or the owner closes the pairing box. Only the code hash is stored.
    pub fn create_pairing_code(
        &self,
        user_id: &str,
        now: i64,
    ) -> Result<PairingCodeView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can create a pairing code.".to_string(),
            ));
        }
        let dir = self.data_dir()?.to_path_buf();
        let view = {
            let mut pairing = self
                .pairing
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if pairing.gateway.is_none() {
                let gateway = if self.pairing_loopback {
                    crate::node::PairingGateway::start_loopback(dir.clone(), 0)
                } else {
                    crate::node::PairingGateway::start(dir.clone(), crate::node::PAIR_GATEWAY_PORT)
                }
                .map_err(PanelError::Internal)?;
                pairing.gateway = Some(gateway);
            }
            let mut codes =
                crate::node::PanelPairingCodes::load(&dir).map_err(PanelError::Internal)?;
            let issued = codes
                .issue(now, crate::node::PAIRING_TTL_SECS)
                .map_err(PanelError::Internal)?;
            codes.save(&dir).map_err(PanelError::Internal)?;
            let view = pairing_code_view(
                Some(&issued),
                crate::node::PanelPairingStatus::Active {
                    remaining_secs: issued.remaining_secs(now),
                },
            );
            pairing.offer = Some(issued);
            view
        };
        self.record_audit(
            &user,
            audit::action::NODE_JOIN_TOKEN,
            "Pairing code",
            &format!("Pairing code created, expires at {}", view.expires_at),
        )?;
        Ok(view)
    }

    /// Reports the state of the pairing code shown in the web panel. A used,
    /// expired or replaced code stops the gateway at once.
    pub fn pairing_code_status(
        &self,
        user_id: &str,
        now: i64,
    ) -> Result<PairingCodeView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can see the pairing code.".to_string(),
            ));
        }
        let dir = self.data_dir()?.to_path_buf();
        let mut pairing = self
            .pairing
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(offer) = pairing.offer.clone() else {
            pairing.gateway = None;
            return Ok(pairing_code_view(
                None,
                crate::node::PanelPairingStatus::Missing,
            ));
        };
        let codes = crate::node::PanelPairingCodes::load(&dir).map_err(PanelError::Internal)?;
        let status = codes.status(&offer.code, now);
        if !matches!(status, crate::node::PanelPairingStatus::Active { .. }) {
            pairing.gateway = None;
        }
        Ok(pairing_code_view(Some(&offer), status))
    }

    /// Stops the pairing gateway once the code shown in the browser is used
    /// or expired, so no pairing listener stays open after the browser stops
    /// polling. The next status poll and the background health thread call it.
    fn expire_pairing_code(&self, now: i64) {
        let mut pairing = self
            .pairing
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(offer) = pairing.offer.as_ref() else {
            pairing.gateway = None;
            return;
        };
        let Ok(dir) = self.data_dir() else {
            return;
        };
        let active = crate::node::PanelPairingCodes::load(dir)
            .map(|codes| {
                matches!(
                    codes.status(&offer.code, now),
                    crate::node::PanelPairingStatus::Active { .. }
                )
            })
            .unwrap_or(false);
        if !active {
            pairing.gateway = None;
        }
    }

    /// Stops the pairing gateway and expires the unused code when the owner
    /// closes the pairing box. No pairing listener stays open after close.
    pub fn stop_pairing_code(
        &self,
        user_id: &str,
        now: i64,
    ) -> Result<PairingCodeView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can stop the pairing code.".to_string(),
            ));
        }
        let dir = self.data_dir()?.to_path_buf();
        let mut pairing = self
            .pairing
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        pairing.gateway = None;
        if let Some(offer) = pairing.offer.take() {
            if let Ok(mut codes) = crate::node::PanelPairingCodes::load(&dir) {
                codes.expire(&offer.code, now);
                let _ = codes.save(&dir);
            }
        }
        Ok(pairing_code_view(
            None,
            crate::node::PanelPairingStatus::Missing,
        ))
    }

    /// Disables or enables one remote node. A disabled node keeps its record
    /// and configuration but refuses work until the owner enables it again.
    pub fn set_node_disabled(
        &self,
        user_id: &str,
        node_id: &str,
        disabled: bool,
    ) -> Result<NodeStateView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            let verb = if disabled { "disable" } else { "enable" };
            return Err(PanelError::Forbidden(format!(
                "Only an owner or admin can {verb} a node."
            )));
        }
        let node_id = node_id.trim();
        let local_id = self.nodes.local_node_id();
        if node_id.is_empty() || node_id == local_id || node_id == crate::node::LOCAL_NODE_ID {
            let verb = if disabled { "disabled" } else { "enabled" };
            return Err(PanelError::BadRequest(format!(
                "The local node cannot be {verb}."
            )));
        }
        let record = data
            .nodes
            .iter()
            .find(|record| record.id == node_id)
            .ok_or_else(|| {
                PanelError::NotFound("That node is no longer in the list.".to_string())
            })?;
        let name = record.name.clone();
        if disabled && record.is_disabled() {
            return Err(PanelError::BadRequest(
                "This node is already disabled.".to_string(),
            ));
        }
        if !disabled && !record.is_disabled() {
            return Err(PanelError::BadRequest(
                "This node is not disabled.".to_string(),
            ));
        }
        self.store
            .update(&mut |data| {
                let record = data
                    .nodes
                    .iter_mut()
                    .find(|record| record.id == node_id)
                    .ok_or_else(|| "That node is no longer in the list.".to_string())?;
                if disabled {
                    record.mark_disabled();
                } else {
                    // The next heartbeat or Reconnect brings the node back
                    // online; until then it shows as offline.
                    record.status = NodeStatus::Offline;
                }
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        let (status, audit_action, audit_detail) = if disabled {
            (
                "disabled",
                audit::action::NODE_DISABLE,
                "Remote actions disabled from the web panel",
            )
        } else {
            (
                "offline",
                audit::action::NODE_ENABLE,
                "Enabled from the web panel; reconnects on the next heartbeat or Reconnect",
            )
        };
        self.record_audit(&user, audit_action, &name, audit_detail)?;
        let message = if disabled {
            format!(
                "Node {name} disabled. Servers on it are unavailable until it is enabled again."
            )
        } else {
            format!(
                "Node {name} enabled. It comes back online with its next heartbeat or Reconnect."
            )
        };
        Ok(NodeStateView {
            node_id: node_id.to_string(),
            name,
            status: status.to_string(),
            message,
        })
    }

    /// Probes one remote node right now and brings an offline node back
    /// online without waiting for the background health check.
    pub fn reconnect_node(
        &self,
        user_id: &str,
        node_id: &str,
    ) -> Result<NodeConnectionTestView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can reconnect a node.".to_string(),
            ));
        }
        let node_id = node_id.trim();
        let local_id = self.nodes.local_node_id();
        let now = schedule::unix_now();
        if node_id.is_empty() || node_id == local_id || node_id == crate::node::LOCAL_NODE_ID {
            return Err(PanelError::BadRequest(
                "The local node is always reachable.".to_string(),
            ));
        }
        let name = data
            .nodes
            .iter()
            .find(|record| record.id == node_id)
            .map(|record| record.name.clone())
            .ok_or_else(|| {
                PanelError::NotFound("That node is no longer in the list.".to_string())
            })?;
        if data
            .nodes
            .iter()
            .any(|record| record.id == node_id && record.is_disabled())
        {
            return Err(PanelError::BadRequest(
                "This node is disabled. Enable it before reconnecting.".to_string(),
            ));
        }
        let mut agent_version = String::new();
        let mut protocol_version = 0u32;
        let (outcome, detail) = match self.nodes.probe_node(node_id) {
            Ok(info) => {
                agent_version = info.agent_version.clone();
                protocol_version = info.protocol_version;
                if info.protocol_version != crate::node::PROTOCOL_VERSION {
                    (
                        crate::node::NodeProbeOutcome::VersionMismatch,
                        format!(
                            "node protocol {} does not match panel protocol {}",
                            info.protocol_version,
                            crate::node::PROTOCOL_VERSION
                        ),
                    )
                } else {
                    (crate::node::NodeProbeOutcome::Reachable, String::new())
                }
            }
            Err(error) => {
                let outcome = crate::node::classify_probe_error(&error);
                (outcome, error)
            }
        };
        let message = if outcome == crate::node::NodeProbeOutcome::Unreachable {
            format!("Not reachable: {detail}")
        } else {
            outcome.message().to_string()
        };
        let reachable = outcome == crate::node::NodeProbeOutcome::Reachable;
        self.store
            .update(&mut |data| {
                if let Some(record) = data.nodes.iter_mut().find(|record| record.id == node_id) {
                    if reachable {
                        record.mark_seen(now);
                        if !agent_version.trim().is_empty() {
                            record.agent_version = agent_version.clone();
                        }
                        if protocol_version != 0 {
                            record.protocol_version = protocol_version;
                        }
                    } else if !record.is_disabled() {
                        record.status = NodeStatus::Offline;
                    }
                }
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        let last_contact = self
            .store
            .load()
            .ok()
            .and_then(|data| data.nodes.into_iter().find(|record| record.id == node_id))
            .map(|record| record.last_seen)
            .unwrap_or(0);
        self.record_audit(
            &user,
            if reachable {
                audit::action::NODE_ONLINE
            } else {
                audit::action::NODE_TEST
            },
            &name,
            &format!("Reconnect from the web panel: {message}"),
        )?;
        Ok(NodeConnectionTestView {
            node_id: node_id.to_string(),
            name,
            result: outcome.code().to_string(),
            ok: reachable,
            message,
            agent_version,
            protocol_version,
            last_contact,
        })
    }

    /// Reports whether this computer is connected as a node of another main
    /// computer and whether this panel process runs its outbound agent.
    pub fn node_role(&self, user_id: &str) -> Result<NodeRoleView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can manage the node connection.".to_string(),
            ));
        }
        let dir = self.data_dir()?.to_path_buf();
        let running = self
            .node_agent
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some();
        node_role_view(&dir, running)
    }

    /// Pairs this panel computer as a node of another main computer with a
    /// short pairing code and starts its outbound node agent in this process.
    pub fn connect_as_node_code(
        &self,
        user_id: &str,
        code: &str,
        name: &str,
    ) -> Result<NodeRoleView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can connect this computer as a node.".to_string(),
            ));
        }
        let dir = self.data_dir()?.to_path_buf();
        let paired =
            crate::node::pair_with_code(code, name, &dir).map_err(PanelError::BadRequest)?;
        self.start_node_agent(&paired.settings, &dir)?;
        node_role_view(&dir, true)
    }

    /// Connects this panel computer with a panel address and node token typed
    /// by hand, like the desktop "Set up by hand" form.
    pub fn connect_as_node_manual(
        &self,
        user_id: &str,
        panel_url: &str,
        token: &str,
        name: &str,
    ) -> Result<NodeRoleView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can connect this computer as a node.".to_string(),
            ));
        }
        let dir = self.data_dir()?.to_path_buf();
        let connected = crate::node::connect_manual(panel_url, token, name, &dir)
            .map_err(PanelError::BadRequest)?;
        self.start_node_agent(&connected.settings, &dir)?;
        node_role_view(&dir, true)
    }

    /// Stops the outbound node agent started in this panel process. The saved
    /// connection stays for the next start.
    pub fn stop_node_agent(&self, user_id: &str) -> Result<NodeRoleView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can manage the node connection.".to_string(),
            ));
        }
        self.node_agent
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        let dir = self.data_dir()?.to_path_buf();
        node_role_view(&dir, false)
    }

    /// Starts the saved outbound node agent when this panel starts, like the
    /// desktop app does for a device that was paired earlier.
    pub fn resume_node_agent(&self) -> Result<(), PanelError> {
        let dir = self.data_dir()?.to_path_buf();
        let settings = crate::node::NodeAgentSettings::load(&dir).map_err(PanelError::Internal)?;
        let Some(settings) = settings else {
            return Ok(());
        };
        let mut slot = self
            .node_agent
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if slot.is_none() {
            *slot = Some(
                crate::node::start_pairing_agent(&settings, &dir).map_err(PanelError::Internal)?,
            );
        }
        Ok(())
    }

    fn start_node_agent(
        &self,
        settings: &crate::node::NodeAgentSettings,
        dir: &Path,
    ) -> Result<(), PanelError> {
        let agent =
            crate::node::start_pairing_agent(settings, dir).map_err(PanelError::Internal)?;
        // Dropping the previous handle stops a previous agent before the new
        // connection replaces it.
        *self
            .node_agent
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(agent);
        Ok(())
    }

    fn data_dir(&self) -> Result<&Path, PanelError> {
        self.data_dir.as_deref().ok_or_else(|| {
            PanelError::Internal("The panel data folder is unavailable.".to_string())
        })
    }

    /// Removes one remote node record. The local node cannot be removed.
    pub fn remove_node(&self, user_id: &str, node_id: &str) -> Result<RemovedNodeView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can remove a node.".to_string(),
            ));
        }
        let node_id = node_id.trim();
        if node_id.is_empty()
            || node_id == self.nodes.local_node_id()
            || node_id == crate::node::LOCAL_NODE_ID
        {
            return Err(PanelError::BadRequest(
                "The local node cannot be removed.".to_string(),
            ));
        }
        let name = data
            .nodes
            .iter()
            .find(|record| record.id == node_id)
            .map(|record| record.name.clone())
            .ok_or_else(|| {
                PanelError::NotFound("That node is no longer in the list.".to_string())
            })?;
        let local_id = self.nodes.local_node_id();
        let assigned: Vec<&ServerConfig> = data
            .config
            .servers
            .iter()
            .filter(|server| server_belongs_to_node(server, node_id, &local_id))
            .collect();
        if !assigned.is_empty() {
            let names: Vec<&str> = assigned.iter().map(|server| server.name.as_str()).collect();
            return Err(PanelError::BadRequest(format!(
                "Node {name} still has {} server(s) ({}). Remove or move them before removing the node.",
                assigned.len(),
                names.join(", ")
            )));
        }
        self.store
            .update(&mut |data| {
                data.nodes.retain(|record| record.id != node_id);
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        self.record_audit(
            &user,
            audit::action::NODE_REMOVE,
            &name,
            "Node record removed from the web panel",
        )?;
        Ok(RemovedNodeView {
            node_id: node_id.to_string(),
            name,
        })
    }

    /// Lists every node with live disk, memory and CPU capacity. Only owners
    /// and admins may see node capacity and pick a node.
    pub fn list_nodes(&self, user_id: &str) -> Result<Vec<NodeView>, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can view node capacity.".to_string(),
            ));
        }
        // Health is refreshed by the panel's background thread so a web request
        // never waits on an unreachable node.
        let data = self.store.load().map_err(PanelError::Internal)?;
        let local_id = self.nodes.local_node_id();
        let now = schedule::unix_now();
        let server_names = |node_id: &str| -> Vec<String> {
            data.config
                .servers
                .iter()
                .filter(|server| {
                    let assigned = server.node_id.trim();
                    assigned == node_id || (node_id == local_id && assigned.is_empty())
                })
                .map(|server| server.name.clone())
                .collect()
        };
        let mut out = Vec::new();
        let (local_name, local_stats, local_agent) = match self.nodes.node_for_id(&local_id) {
            Ok(node) => {
                let name = node.identity().name;
                let agent = node
                    .health()
                    .map(|info| info.agent_version)
                    .unwrap_or_default();
                (
                    if name.trim().is_empty() {
                        "Local node".to_string()
                    } else {
                        name
                    },
                    node.node_stats(),
                    agent,
                )
            }
            Err(_) => (
                "Local node".to_string(),
                NodeStats::default(),
                crate::version::VERSION.to_string(),
            ),
        };
        let local_servers = server_names(&local_id);
        let local_node = self.nodes.node_for_id(&local_id).ok();
        let local_usage =
            self.node_server_usage(local_node.as_deref(), &data.config.servers, &local_id);
        let local_capacity = node_capacity_numbers(
            None,
            &local_stats,
            &data.config.servers,
            &local_id,
            &local_id,
        );
        let local_running = local_node
            .as_ref()
            .map(|node| {
                data.config
                    .servers
                    .iter()
                    .filter(|server| server_belongs_to_node(server, &local_id, &local_id))
                    .filter(|server| {
                        matches!(
                            node.status(&server.id),
                            crate::runtime::Status::Running
                                | crate::runtime::Status::RunningUntracked
                        )
                    })
                    .count() as u32
            })
            .unwrap_or(0);
        out.push(NodeView {
            id: local_id.clone(),
            name: local_name,
            local: true,
            status: "online".to_string(),
            address: "127.0.0.1".to_string(),
            last_seen: now,
            agent_version: if local_agent.trim().is_empty() {
                crate::version::VERSION.to_string()
            } else {
                local_agent
            },
            platform: crate::node::platform_label().to_string(),
            stats: local_stats.into(),
            server_count: local_servers.len() as u32,
            servers: local_servers,
            server_usage: local_usage,
            port: 0,
            total_ram_mb: local_capacity.total_ram_mb,
            total_disk_mb: local_capacity.total_disk_mb,
            max_servers: 0,
            assigned_servers: local_capacity.assigned_servers,
            running_servers: local_running,
            used_ram_mb: local_capacity.used_ram_mb,
            used_disk_mb: local_capacity.used_disk_mb,
            free_ram_mb: local_capacity.free_ram_mb,
            free_disk_mb: local_capacity.free_disk_mb,
            can_remove: false,
            remove_blocked_reason: Some("The local node cannot be removed.".to_string()),
        });
        for record in &data.nodes {
            let mut live_node: Option<Arc<dyn Node>> = None;
            let (status, stats) = if record.is_disabled() {
                ("disabled".to_string(), NodeStats::default())
            } else if record.effective_status(now) == NodeStatus::Online {
                let live = if record.certificate_fingerprint.trim().is_empty() {
                    Err("token-only node".to_string())
                } else {
                    self.nodes.node_for_id(&record.id)
                };
                match live {
                    Ok(node) => {
                        let stats = node.node_stats();
                        live_node = Some(node);
                        ("online".to_string(), stats)
                    }
                    Err(_) => (
                        "online".to_string(),
                        NodeStats {
                            cpu_percent: record.cpu_percent,
                            memory_used_bytes: record.memory_used_bytes,
                            memory_total_bytes: record.memory_total_bytes,
                            disk_free_bytes: record.disk_free_bytes,
                            disk_total_bytes: record.disk_total_bytes,
                            cpu_cores: None,
                        },
                    ),
                }
            } else {
                ("offline".to_string(), NodeStats::default())
            };
            let server_usage =
                self.node_server_usage(live_node.as_deref(), &data.config.servers, &record.id);
            let mut servers = record.servers.clone();
            if servers.is_empty() && status == "online" {
                servers = server_names(&record.id);
            }
            let server_count = record.server_count.max(servers.len() as u32);
            let capacity = node_capacity_numbers(
                Some(record),
                &stats,
                &data.config.servers,
                &record.id,
                &local_id,
            );
            let running_servers = live_node
                .as_ref()
                .map(|node| {
                    data.config
                        .servers
                        .iter()
                        .filter(|server| server_belongs_to_node(server, &record.id, &local_id))
                        .filter(|server| {
                            matches!(
                                node.status(&server.id),
                                crate::runtime::Status::Running
                                    | crate::runtime::Status::RunningUntracked
                            )
                        })
                        .count() as u32
                })
                .unwrap_or(0);
            let can_remove = capacity.assigned_servers == 0;
            let remove_blocked_reason = if can_remove {
                None
            } else {
                Some(format!(
                    "Node {} still has {} server(s). Remove or move them first before removing the node.",
                    record.name, capacity.assigned_servers
                ))
            };
            out.push(NodeView {
                id: record.id.clone(),
                name: record.name.clone(),
                local: false,
                status,
                address: record.address.clone(),
                last_seen: record.last_seen,
                agent_version: record.agent_version.clone(),
                platform: if record.platform.trim().is_empty() {
                    "Unknown".to_string()
                } else {
                    record.platform.clone()
                },
                stats: stats.into(),
                server_count,
                servers,
                server_usage,
                port: record.port,
                total_ram_mb: capacity.total_ram_mb,
                total_disk_mb: capacity.total_disk_mb,
                max_servers: capacity.max_servers,
                assigned_servers: capacity.assigned_servers,
                running_servers,
                used_ram_mb: capacity.used_ram_mb,
                used_disk_mb: capacity.used_disk_mb,
                free_ram_mb: capacity.free_ram_mb,
                free_disk_mb: capacity.free_disk_mb,
                can_remove,
                remove_blocked_reason,
            });
        }
        self.record_audit(
            &user,
            audit::action::NODE_STATS,
            "Nodes",
            "Listed node capacity from the web panel",
        )?;
        Ok(out)
    }

    /// Returns safe starter values for the web panel create form. Only a user
    /// who may create servers on a node gets a version; a version lookup
    /// failure returns a plain typing hint instead of a hard error.
    pub fn create_defaults(&self, user_id: &str) -> Result<CreateDefaultsView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can create a server on a node.".to_string(),
            ));
        }
        match self.switch_version_entries() {
            Ok(versions) => {
                let version = versions
                    .iter()
                    .find(|version| version.kind == "release")
                    .or_else(|| versions.first())
                    .map(|version| version.id.clone());
                Ok(CreateDefaultsView {
                    version,
                    note: None,
                })
            }
            Err(_) => Ok(CreateDefaultsView {
                version: None,
                note: Some(
                    "The latest Minecraft version could not be loaded. Type a version, for example 1.21.4."
                        .to_string(),
                ),
            }),
        }
    }

    /// Runs the shared Server Assistant checks on the panel or node side.
    /// The desktop app and CLI use the same [`preflight::evaluate`] rules, so
    /// titles, details and fix labels match across all three surfaces.
    pub fn preflight_server(
        &self,
        user_id: &str,
        input: PreflightInput,
    ) -> Result<PreflightView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can create a server on a node.".to_string(),
            ));
        }
        let name = input.name.trim().to_string();
        let name_error = wizard::name_problem(&name);
        let version = input.version.trim().to_string();
        let version_error = if version.is_empty() {
            Some("Choose a Minecraft version.".to_string())
        } else {
            None
        };
        let flavor = ServerFlavor::from_software(&input.software).ok_or_else(|| {
            PanelError::BadRequest(format!("Unknown server software: {}.", input.software))
        })?;
        let local_id = self.nodes.local_node_id();
        let requested_node = input.node_id.trim();
        let node_id = if requested_node.is_empty() {
            local_id.clone()
        } else {
            requested_node.to_string()
        };
        let node = self
            .nodes
            .node_for_id(&node_id)
            .map_err(PanelError::Unavailable)?;
        let local = node_id == local_id || node_id == crate::node::LOCAL_NODE_ID;
        let remote = !local;
        let servers = data.config.servers.clone();
        let stats = node.node_stats();
        let record_ref = data.nodes.iter().find(|record| record.id == node_id);
        let node_name = record_ref
            .map(|record| record.name.clone())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| {
                let name = node.identity().name;
                if name.trim().is_empty() {
                    "Local node".to_string()
                } else {
                    name
                }
            });
        let capacity = node_capacity_numbers(record_ref, &stats, &servers, &node_id, &local_id);
        let capacity_error = node_capacity_problem(&node_name, &capacity, input.memory_mb);
        let total_ram_mb = stats
            .memory_total_bytes
            .map(|bytes| bytes / (1024 * 1024))
            .filter(|mb| *mb > 0)
            .unwrap_or(8192);
        let folder = PathBuf::from(input.folder.trim());
        let folder_error = if remote {
            wizard::node_folder_problem(&folder)
        } else {
            wizard::folder_problem(&folder, &servers)
        };
        let port_owner = servers
            .iter()
            .find(|server| Properties::load(&server.dir).port() == input.port)
            .map(|server| server.name.clone());
        let port_free = if remote {
            true
        } else {
            minecraft::port_is_available(input.port)
        };
        let disk_free_bytes = if remote {
            None
        } else {
            preflight::disk_free_bytes(&folder)
        };
        let required = wizard::required_java(&version);
        let java_ready = if remote {
            false
        } else {
            let installs = node.scan_java(&servers);
            let majors: Vec<u32> = installs
                .iter()
                .filter_map(|install| install.major())
                .collect();
            preflight::java_ready(&majors, required)
        };
        let players = input.players.unwrap_or(20).clamp(1, 200);
        let accept_eula = input.accept_eula.unwrap_or(true);
        let modded = flavor.needs_loader();
        let (loader_ready, loader_busy, loader_error_text) =
            if !flavor.needs_loader() || version.is_empty() {
                (true, false, None)
            } else {
                match loader::fetch_catalog(flavor, &version, &loader::Sources::default()) {
                    Ok(catalog) if !catalog.versions.is_empty() => (true, false, None),
                    Ok(_) => (false, false, None),
                    Err(error) => (false, false, Some(format!("{error:#}"))),
                }
            };
        let existing_tunnels = servers
            .iter()
            .filter(|server| server.tunnel_enabled)
            .count();
        let preflight_input = preflight::Input {
            version: &version,
            software: flavor,
            required_java: Some(required),
            java_ready,
            java_busy: false,
            java_error: None,
            ram_mb: input.memory_mb,
            total_ram_mb,
            players,
            modded,
            port: input.port,
            port_owner: port_owner.as_deref(),
            port_free,
            folder_error: folder_error.as_deref(),
            folder: Some(folder.as_path()),
            disk_free_bytes,
            eula_accepted: accept_eula,
            existing_tunnels,
            playit_linked: false,
            playit_agent_installed: false,
            loader_ready,
            loader_busy,
            loader_error: loader_error_text.as_deref(),
            remote,
            node_capacity_error: capacity_error.as_deref(),
        };
        let evaluated = preflight::evaluate(&preflight_input);
        let recommended_memory_mb = wizard::recommend_ram(total_ram_mb, players, modded);
        let suggested_port = evaluated
            .iter()
            .any(|finding| matches!(finding.fix, Some(preflight::Fix::FindFreePort)))
            .then(|| {
                let reserved: Vec<u16> = servers
                    .iter()
                    .map(|server| Properties::load(&server.dir).port())
                    .collect();
                wizard::suggest_port(
                    input.port.saturating_add(1).max(1024),
                    &reserved,
                    minecraft::port_is_available,
                )
            });
        let findings: Vec<PreflightFindingView> = evaluated
            .iter()
            .map(|finding| {
                let kind = match finding.kind {
                    preflight::CheckKind::Java => "java",
                    preflight::CheckKind::Memory => "memory",
                    preflight::CheckKind::Port => "port",
                    preflight::CheckKind::Folder => "folder",
                    preflight::CheckKind::Disk => "disk",
                    preflight::CheckKind::Eula => "eula",
                    preflight::CheckKind::Tunnel => "tunnel",
                    preflight::CheckKind::Loader => "loader",
                };
                let severity = match finding.severity {
                    preflight::Severity::Ok => "ok",
                    preflight::Severity::Warning => "warning",
                    preflight::Severity::Problem => "problem",
                };
                let fix = finding.fix.as_ref().map(|fix| {
                    let (action, value) = match fix {
                        preflight::Fix::DownloadJava(major) => ("download_java", Some(*major)),
                        preflight::Fix::UseRecommendedRam(mb) => ("use_recommended_ram", Some(*mb)),
                        preflight::Fix::FindFreePort => {
                            ("find_free_port", suggested_port.map(u32::from))
                        }
                        preflight::Fix::ChooseFolder => ("choose_folder", None),
                        preflight::Fix::AcceptEula => ("accept_eula", None),
                        preflight::Fix::SetUpTunnel => ("set_up_tunnel", None),
                        preflight::Fix::ReloadLoader => ("reload_loader", None),
                        preflight::Fix::UseLoader(_) => ("use_loader", None),
                    };
                    PreflightFixView {
                        action: action.to_string(),
                        label: fix.label(),
                        value,
                    }
                });
                PreflightFindingView {
                    kind: kind.to_string(),
                    title: finding.title.to_string(),
                    detail: finding.detail.clone(),
                    severity: severity.to_string(),
                    fix,
                }
            })
            .collect();
        let port_ok = (1024..=65535).contains(&input.port);
        let preflight_ok = !evaluated.iter().any(|finding| finding.is_problem());
        let remote_software_ok = crate::node::provision::supported_software(flavor);
        let can_create = version_error.is_none()
            && name_error.is_none()
            && folder_error.is_none()
            && port_ok
            && preflight_ok
            && loader_ready
            && remote_software_ok;
        Ok(PreflightView {
            findings,
            can_create,
            name_error,
            version_error,
            remote,
            recommended_memory_mb,
            suggested_port,
        })
    }

    /// Applies the desktop assistant's Download Java fix on the chosen node.
    /// The returned path is the verified java executable in the shared cache.
    pub fn download_java_for_preflight(
        &self,
        user_id: &str,
        node_id: &str,
        major: u32,
    ) -> Result<String, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can create a server on a node.".to_string(),
            ));
        }
        if ![8, 17, 21, 25].contains(&major) {
            return Err(PanelError::BadRequest(
                "Choose Java 8, 17, 21 or 25.".to_string(),
            ));
        }
        let requested = node_id.trim();
        let node_id = if requested.is_empty() {
            self.nodes.local_node_id()
        } else {
            requested.to_string()
        };
        let node = self
            .nodes
            .node_for_id(&node_id)
            .map_err(PanelError::Unavailable)?;
        let path = node
            .install_java(
                InstallJavaRequest {
                    server: None,
                    servers: data.config.servers.clone(),
                    major,
                    api_base: "https://api.adoptium.net/v3".to_string(),
                },
                &AtomicBool::new(false),
                &mut |_, _| {},
            )
            .map_err(PanelError::Unavailable)?;
        Ok(path.to_string_lossy().into_owned())
    }

    /// Creates a server on a chosen node. The node does the folder setup and
    /// jar download; the panel registers the server only after it succeeds.
    pub fn provision_server(
        &self,
        user_id: &str,
        input: ProvisionInput,
    ) -> Result<ProvisionView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can create a server on a node.".to_string(),
            ));
        }
        let name = input.name.trim().to_string();
        if let Some(problem) = wizard::name_problem(&name) {
            return Err(PanelError::BadRequest(problem));
        }
        let version = input.version.trim().to_string();
        if version.is_empty() {
            return Err(PanelError::BadRequest(
                "Choose a Minecraft version.".to_string(),
            ));
        }
        if !(1024..=65535).contains(&input.port) {
            return Err(PanelError::BadRequest(
                "Use a port between 1024 and 65535.".to_string(),
            ));
        }
        if !(wizard::MIN_RAM_MB..=wizard::MAX_RAM_MB).contains(&input.memory_mb) {
            return Err(PanelError::BadRequest(format!(
                "Use between {} and {} MB of memory.",
                wizard::MIN_RAM_MB,
                wizard::MAX_RAM_MB
            )));
        }
        let accept_eula = input.accept_eula.unwrap_or(true);
        let start_after = input.start_after.unwrap_or(false);
        if start_after && !accept_eula {
            return Err(PanelError::BadRequest(
                "Accept the Minecraft EULA to start the server after creation.".to_string(),
            ));
        }
        let software = ServerFlavor::from_software(&input.software).ok_or_else(|| {
            PanelError::BadRequest(format!("Unknown server software: {}.", input.software))
        })?;
        if !crate::node::provision::supported_software(software) {
            return Err(PanelError::BadRequest(format!(
                "{} is not supported for node provisioning yet. Choose one of the six server targets.",
                software.label()
            )));
        }
        let dir = PathBuf::from(input.folder.trim());
        if let Some(problem) = wizard::node_folder_problem(&dir) {
            return Err(PanelError::BadRequest(problem));
        }
        let local_id = self.nodes.local_node_id();
        let node_id = if input.node_id.trim().is_empty() {
            local_id.clone()
        } else {
            input.node_id.trim().to_string()
        };
        let node = self
            .nodes
            .node_for_id(&node_id)
            .map_err(PanelError::Unavailable)?;
        let stats = node.node_stats();
        let record_ref = data.nodes.iter().find(|record| record.id == node_id);
        let node_name = record_ref
            .map(|record| record.name.clone())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "Local node".to_string());
        let capacity = node_capacity_numbers(
            record_ref,
            &stats,
            &data.config.servers,
            &node_id,
            &local_id,
        );
        if let Some(problem) = node_capacity_problem(&node_name, &capacity, input.memory_mb) {
            return Err(PanelError::BadRequest(problem));
        }
        let server_id = crate::model::new_id();
        let players = input.players.unwrap_or(20).clamp(1, 200);
        let motd = input
            .motd
            .filter(|motd| !motd.trim().is_empty())
            .unwrap_or_else(|| presets::suggested_motd(&name));
        let request = ProvisionRequest {
            server_id: server_id.clone(),
            name: name.clone(),
            dir: dir.clone(),
            software,
            version: version.clone(),
            port: input.port,
            memory_mb: input.memory_mb,
            players,
            motd,
            accept_eula,
        };
        let mut progress = Vec::new();
        let result = node
            .provision(
                request,
                &AtomicBool::new(false),
                &mut |fraction, message| {
                    progress.push(format!("{:.0}% {}", (fraction * 100.0).round(), message));
                },
            )
            .map_err(PanelError::BadRequest)?;
        let is_local_node = node_id == local_id || node_id == crate::node::LOCAL_NODE_ID;
        let mut cfg = ServerConfig::new(&name, result.dir.clone());
        cfg.id = server_id.clone();
        cfg.owner = user.id.clone();
        cfg.node_id = if is_local_node {
            String::new()
        } else {
            node_id.clone()
        };
        cfg.version = result.version.clone();
        cfg.software = result.software.software().to_string();
        cfg.jar = result.jar.clone();
        cfg.launch_args = result.launch_args.clone();
        cfg.memory_max_mb = result.memory_mb;
        cfg.memory_min_mb = (result.memory_mb / 2).max(512);
        let cfg_for_store = cfg.clone();
        self.store
            .update(&mut |data| {
                data.config.servers.push(cfg_for_store.clone());
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        self.record_audit(
            &user,
            audit::action::SERVER_PROVISION,
            &name,
            &format!(
                "Created {} {} on node {}",
                result.software.label(),
                result.version,
                if cfg.node_id.is_empty() {
                    &local_id
                } else {
                    &node_id
                }
            ),
        )?;
        let mut started = false;
        let mut start_error = None;
        if start_after {
            match self.start_server(user_id, &server_id) {
                Ok(_) => started = true,
                Err(error) => start_error = Some(error.message().to_string()),
            }
        }
        Ok(ProvisionView {
            id: server_id,
            name,
            node_id: if cfg.node_id.is_empty() {
                local_id
            } else {
                node_id
            },
            dir: result.dir.to_string_lossy().into_owned(),
            software: result.software.label().to_string(),
            version: result.version,
            port: result.port,
            memory_mb: result.memory_mb,
            progress,
            started,
            start_error,
        })
    }

    fn switch_version_entries(&self) -> Result<Vec<VersionEntry>, PanelError> {
        match &self.switch_versions {
            Some(versions) => Ok(versions.clone()),
            None => minecraft::fetch_versions().map_err(|error| {
                PanelError::Unavailable(format!(
                    "Could not load the Minecraft version list: {error:#}"
                ))
            }),
        }
    }

    /// Options, warnings and version choices for the web switch dialog.
    /// Optional target values preview the downgrade warning for that choice.
    pub fn switch_options(
        &self,
        user_id: &str,
        server_id: &str,
        target_software: Option<&str>,
        target_version: Option<&str>,
    ) -> Result<SwitchOptionsView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_settings(&server, access)?;
        let node = self.node_for(&server)?;
        let running = node.status(&server.id).is_active();
        let pro_mode = server.pro_mode;
        let unavailable = self.nodes.action_unavailable_reason(&server);
        let reason = if running {
            Some("Stop the server before switching its software.".to_string())
        } else if pro_mode {
            Some(
                "Pro mode keeps this server's jar and launch under your control. Turn Pro mode off before switching it."
                    .to_string(),
            )
        } else {
            unavailable
        };
        let source_supported = Software::is_supported_software(&server.software);
        let source_software = if server.software.trim().is_empty() {
            "Unknown".to_string()
        } else {
            server.software.clone()
        };
        let source_warning = if source_supported {
            None
        } else {
            Some(format!(
                "This server is labelled {} - not Vanilla or Paper. Its current loader jar will be replaced; mods stay on disk but will not load until you install that loader for the target version.",
                source_software
            ))
        };
        let versions = self.switch_version_entries()?;
        let world_version = crate::world_import::world_version(&server.dir);
        let mut requires_downgrade = false;
        let mut downgrade_warning = None;
        let preview_version = target_version.map(str::trim).unwrap_or("");
        let preview_software_ok = target_software
            .map(parse_switch_software)
            .unwrap_or(None)
            .is_some();
        if preview_software_ok && !preview_version.is_empty() {
            downgrade_warning =
                migration::downgrade_warning(world_version.as_deref(), preview_version);
            requires_downgrade = downgrade_warning.is_some();
        }
        let version_views = versions
            .into_iter()
            .map(|entry| SwitchVersionView {
                id: entry.id,
                kind: entry.kind,
            })
            .collect();
        Ok(SwitchOptionsView {
            id: server.id.clone(),
            name: server.name.clone(),
            software: server.software.clone(),
            version: server.version.clone(),
            running,
            pro_mode,
            can_switch: reason.is_none(),
            reason,
            source_software,
            source_supported,
            requires_loader_replacement: !source_supported,
            source_warning,
            world_version,
            requires_downgrade,
            downgrade_warning,
            targets: Software::ALL
                .iter()
                .map(|software| software.label().to_string())
                .collect(),
            versions: version_views,
        })
    }

    /// Switches one stopped server to another software or Minecraft version.
    /// The node writes the safety backup and changes the folder; the panel
    /// saves the report, updates the server entry and install records, and
    /// records an audit entry.
    pub fn switch_server(
        &self,
        user_id: &str,
        server_id: &str,
        input: SwitchInput,
    ) -> Result<SwitchResultView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_settings(&server, access)?;
        self.ensure_actions_available(&server)?;
        let _lock = self.lock_action(&server.id)?;
        let node = self.node_for(&server)?;
        if node.status(&server.id).is_active() {
            return Err(PanelError::Conflict(
                "Stop the server before switching its software.".to_string(),
            ));
        }
        if server.pro_mode {
            return Err(PanelError::Conflict(
                "Pro mode keeps this server's jar and launch under your control. Turn Pro mode off before switching it."
                    .to_string(),
            ));
        }
        let target_software = parse_switch_software(&input.software).ok_or_else(|| {
            PanelError::BadRequest(format!("Unknown server software: {}.", input.software))
        })?;
        let target_version = input.version.trim().to_string();
        if target_version.is_empty() {
            return Err(PanelError::BadRequest(
                "Choose a Minecraft version.".to_string(),
            ));
        }
        let versions = self.switch_version_entries()?;
        let entry = versions
            .into_iter()
            .find(|entry| entry.id == target_version)
            .ok_or_else(|| {
                PanelError::BadRequest(
                    "Choose a target version from the loaded Minecraft release list.".to_string(),
                )
            })?;
        // Choosing the same software and version updates a Paper server to the
        // latest build of that release through the normal backup and switch
        // path. Vanilla has no builds, so a repeat there changes nothing.
        let source_supported = Software::is_supported_software(&server.software);
        if !source_supported && !input.accept_loader_replacement {
            return Err(PanelError::BadRequest(
                "This server's jar is not one of the six switch targets. Confirm the loader replacement first."
                    .to_string(),
            ));
        }
        let world_version = crate::world_import::world_version(&server.dir);
        if let Some(warning) = migration::downgrade_warning(world_version.as_deref(), &entry.id) {
            if !input.accept_downgrade {
                return Err(PanelError::BadRequest(format!(
                    "{warning} Confirm the downgrade warning before switching."
                )));
            }
        }
        let java = if target_software.needs_java_installer() {
            let flavor = target_software.flavor();
            let required = loader::loader_java_major(flavor, &entry.id);
            let existing =
                Self::resolve_java(node.as_ref(), &server)
                    .ok()
                    .and_then(|(path, major)| {
                        major
                            .map(|major| loader::loader_java_matches(flavor, &entry.id, major))
                            .unwrap_or(false)
                            .then_some(path)
                    });
            match existing {
                Some(path) => Some(path),
                None => {
                    let cancel = std::sync::atomic::AtomicBool::new(false);
                    let request = InstallJavaRequest {
                        server: None,
                        servers: Vec::new(),
                        major: required,
                        api_base: "https://api.adoptium.net/v3".to_string(),
                    };
                    let mut progress = |_: f32, _: &str| {};
                    let path = node
                        .install_java(request, &cancel, &mut progress)
                        .map_err(|error| {
                            PanelError::Conflict(format!(
                                "{} needs Java {required} for its installer, but it could not be prepared: {error}. Check the internet connection, then try the switch again.",
                                target_software.label()
                            ))
                        })?;
                    Some(path.to_string_lossy().into_owned())
                }
            }
        } else {
            None
        };
        let jar = if matches!(target_software, Software::Vanilla | Software::Paper)
            || server.jar.trim().is_empty()
        {
            "server.jar".to_string()
        } else {
            server.jar.clone()
        };
        let request = MigrateRequest {
            dir: server.dir.clone(),
            jar_name: jar,
            source_version: server.version.clone(),
            source_software: parse_switch_software(&server.software),
            target_version: entry,
            software: target_software,
            java,
            modrinth_base: self.modrinth_base.clone(),
            records: self.install_records(&server.id),
        };
        let report = node.migrate_server(request).map_err(|error| {
            PanelError::BadRequest(format!("The switch of {} failed: {error}", server.name))
        })?;
        let old_software = server.software.clone();
        let old_version = server.version.clone();
        self.store
            .update(&mut |data| {
                let Some(cfg) = data.config.find_mut(&server.id) else {
                    return Err(format!("{} is no longer configured.", server.name));
                };
                cfg.software = target_software.label().to_string();
                cfg.version = report.target_version.clone();
                if !report.target_jar.trim().is_empty() {
                    cfg.jar = report.target_jar.clone();
                }
                cfg.launch_args = report.target_launch_args.clone();
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        if let Some(dir) = &self.data_dir {
            migration::save_report(&migration::report_path(dir, &server.id), &report)
                .map_err(|error| PanelError::Internal(format!("{error:#}")))?;
        }
        for record in &report.updated_records {
            self.save_install_record(&server.id, record.clone());
        }
        self.record_audit(
            &user,
            audit::action::CONFIG_CHANGE,
            &server.name,
            &format!(
                "Switched from {} {} to {} {} in the web panel; safety backup at {}",
                if old_software.is_empty() {
                    "unknown software"
                } else {
                    &old_software
                },
                if old_version.is_empty() {
                    "unknown version"
                } else {
                    &old_version
                },
                target_software.label(),
                report.target_version,
                report.backup.display()
            ),
        )?;
        Ok(SwitchResultView {
            ok: true,
            id: server.id.clone(),
            name: server.name.clone(),
            software: target_software.label().to_string(),
            version: report.target_version.clone(),
            report: switch_report_view(&report),
        })
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct OnlinePlayerView {
    pub name: String,
    pub joined: String,
}

/// One join the running server refused because the player is not whitelisted.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct RefusedJoinView {
    pub name: String,
    /// Only set when the server's own profile line carried a UUID.
    pub uuid: Option<String>,
    /// The server log time (HH:MM:SS) of the latest attempt.
    pub at: String,
    /// The exact refusal text the server wrote.
    pub reason: String,
    /// How many times this player was refused in this session.
    pub attempts: u32,
    /// The server's own rejection text for the last requested whitelist add.
    pub error: Option<String>,
}

/// Tail of `logs/latest.log` loaded into the web panel console.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ConsoleHistoryView {
    pub lines: Vec<ConsoleLine>,
    /// Plain hint when no lines were added, such as a missing or empty log.
    pub note: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct WorldInfo {
    pub name: String,
    pub active: bool,
    pub has_level_data: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ServerOverview {
    pub id: String,
    pub name: String,
    pub node_id: String,
    pub software: String,
    pub version: String,
    pub folder: String,
    pub jar: String,
    pub status: String,
    pub status_label: String,
    pub running: bool,
    pub active: bool,
    pub access: String,
    pub can_control: bool,
    pub can_settings: bool,
    pub can_manage: bool,
    pub port: u16,
    pub motd: String,
    pub level_name: String,
    pub max_players: u32,
    pub memory_min_mb: u32,
    pub memory_max_mb: u32,
    pub cpu_cores: u32,
    pub disk_limit_mb: u64,
    pub resource: ResourceUsageView,
    pub java_path: String,
    pub java_major: Option<u32>,
    pub online_count: Option<u32>,
    pub online_players: Vec<OnlinePlayerView>,
    pub worlds: Vec<WorldInfo>,
    pub has_icon: bool,
    /// Plain-language crash explanation for a stopped server, when present.
    pub crash: Option<CrashView>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct PropertiesView {
    pub port: u16,
    pub motd: String,
    pub max_players: u32,
    pub level_name: String,
    pub difficulty: String,
    pub gamemode: String,
    pub online_mode: bool,
    pub pvp: bool,
    pub white_list: bool,
    pub allow_flight: bool,
    pub view_distance: u32,
    pub simulation_distance: u32,
    pub spawn_protection: u32,
    pub player_idle_timeout: u32,
    pub enforce_whitelist: bool,
    pub hardcore: bool,
    pub allow_nether: bool,
    pub enable_command_block: bool,
    pub force_gamemode: bool,
    pub spawn_monsters: bool,
    pub generate_structures: bool,
    pub level_seed: String,
    pub level_type: String,
    /// SHA-256 of the raw server.properties file this copy was read from. The
    /// Files tab sends it back before a raw save or delete so an edit made in
    /// the meantime is refused, like the desktop Settings copy check.
    pub raw_hash: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct PropertiesUpdate {
    pub port: Option<u16>,
    pub motd: Option<String>,
    pub max_players: Option<u32>,
    pub level_name: Option<String>,
    pub difficulty: Option<String>,
    pub gamemode: Option<String>,
    pub online_mode: Option<bool>,
    pub pvp: Option<bool>,
    pub white_list: Option<bool>,
    pub allow_flight: Option<bool>,
    pub view_distance: Option<u32>,
    pub simulation_distance: Option<u32>,
    pub spawn_protection: Option<u32>,
    pub player_idle_timeout: Option<u32>,
    pub enforce_whitelist: Option<bool>,
    pub hardcore: Option<bool>,
    pub allow_nether: Option<bool>,
    pub enable_command_block: Option<bool>,
    pub force_gamemode: Option<bool>,
    pub spawn_monsters: Option<bool>,
    pub generate_structures: Option<bool>,
    pub level_seed: Option<String>,
    pub level_type: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct JavaOptionView {
    pub path: String,
    pub version: Option<String>,
    pub major: Option<u32>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct StartupView {
    pub memory_min_mb: u32,
    pub memory_max_mb: u32,
    pub jvm_args: String,
    pub server_args: String,
    pub launch_args: String,
    pub jar: String,
    pub java_path: String,
    pub java_major: Option<u32>,
    pub runtime_java: Option<String>,
    pub runtime_major: Option<u32>,
    pub java_options: Vec<JavaOptionView>,
    pub auto_restart: bool,
    pub eula_accepted: bool,
    pub cpu_cores: u32,
    pub disk_limit_mb: u64,
    pub limit_warnings: Vec<String>,
    /// Pro mode keeps the user's jar, folder and launch command.
    pub pro_mode: bool,
    /// Full custom launch arguments after the Java executable.
    pub pro_launch_override: String,
    /// Display-only launch command preview; None when the command is invalid.
    pub command_preview: Option<String>,
    /// Non-blocking warnings for the Pro launch, matching the desktop card.
    pub pro_warnings: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct StartupUpdate {
    pub memory_min_mb: Option<u32>,
    pub memory_max_mb: Option<u32>,
    pub cpu_cores: Option<u32>,
    pub disk_limit_mb: Option<u64>,
    pub jvm_args: Option<String>,
    pub server_args: Option<String>,
    pub launch_args: Option<String>,
    pub jar: Option<String>,
    pub java_path: Option<String>,
    pub auto_restart: Option<bool>,
    pub pro_mode: Option<bool>,
    pub pro_launch_override: Option<String>,
    /// Clears the custom launch and restores Crafthost's fixed launch defaults
    /// before the other fields are applied, like the desktop reset button.
    pub reset_launch: Option<bool>,
}

/// Where a server should go when it is moved to another node.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct MoveServerInput {
    pub node_id: String,
    pub folder: String,
}

/// Result of moving one stopped server to another node.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct MoveServerView {
    pub id: String,
    pub name: String,
    pub node_id: String,
    pub folder: String,
    pub files: usize,
    pub bytes: u64,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct PlayersView {
    pub online: Vec<OnlinePlayerView>,
    pub online_count: Option<u32>,
    /// Players who tried to join but are not whitelisted. Empty while stopped.
    pub refused: Vec<RefusedJoinView>,
    pub whitelist: Vec<Value>,
    pub ops: Vec<Value>,
    pub banned_players: Vec<Value>,
    pub banned_ips: Vec<Value>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ModFileView {
    pub name: String,
    pub base_name: String,
    pub title: String,
    pub version: String,
    pub source: String,
    pub update_hint: String,
    pub disabled: bool,
    pub size: u64,
    pub modified: Option<u64>,
}

/// Update hint for one installed Modrinth file.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ModUpdateView {
    pub file_name: String,
    pub hint: String,
    pub latest_version: String,
    /// Project slug and newer compatible version id for the one-click Update
    /// button. Both are empty when no update is available.
    pub slug: String,
    pub version_id: String,
    /// Content category key (`mods` or `plugins`) for the install request.
    pub kind: String,
}

/// Update hints for the installed plugins and mods of one server.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ModUpdatesView {
    pub updates: Vec<ModUpdateView>,
}

/// Name of one server after a rename from the web panel.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ServerNameView {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ModsView {
    pub folder: String,
    pub folder_exists: bool,
    pub can_control: bool,
    pub content_kinds: Vec<String>,
    pub files: Vec<ModFileView>,
}

/// One Modrinth search hit as shown in the panel browser.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ModrinthHitView {
    pub slug: String,
    pub title: String,
    pub description: String,
    pub author: String,
    pub downloads: u64,
    pub icon_url: String,
    pub latest_version: String,
    /// ISO timestamp of the last Modrinth update (recency).
    pub updated: String,
    /// File that matches this server's loader and Minecraft version.
    pub matched_file: String,
    pub categories: Vec<String>,
}

/// One required dependency of an installable version.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ModrinthDependencyView {
    pub project_id: String,
    pub slug: String,
    pub title: String,
    pub version_id: String,
    pub version_number: String,
    pub game_version: String,
    pub filename: String,
    pub size: u64,
    pub error: String,
}

/// One page of Modrinth results for a server and content category.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ModrinthSearchView {
    pub kind: String,
    pub kinds: Vec<String>,
    pub query: String,
    pub sort: String,
    pub offset: usize,
    pub limit: usize,
    pub total_hits: u64,
    pub server_version: String,
    pub can_control: bool,
    pub hits: Vec<ModrinthHitView>,
}

/// One installable version of a Modrinth project.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ModrinthVersionView {
    pub version_id: String,
    pub version_number: String,
    pub game_version: String,
    pub filename: String,
    pub size: u64,
    pub relation: String,
    pub exact: bool,
    /// True only when loader, Minecraft version and file type match.
    pub installable: bool,
    /// Clear reason when the version cannot be installed; empty otherwise.
    pub reason: String,
    /// Required dependencies resolved for this server.
    pub dependencies: Vec<ModrinthDependencyView>,
}

/// Version choices for one project relative to the server version.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ModrinthVersionsView {
    pub slug: String,
    pub kind: String,
    pub server_version: String,
    /// `client_only` or `has_server_part`, the same classification the desktop
    /// browser uses for modpacks and shaders.
    pub server_part: String,
    pub choices: Vec<ModrinthVersionView>,
}

/// Result of one Modrinth install into a local server folder.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ModrinthInstallView {
    pub installed: String,
    pub folder: String,
    pub file_name: String,
    pub version_number: String,
    pub dependencies_installed: Vec<String>,
    pub backup_file: String,
}

/// Warnings collected when the server last started.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ContentWarningsView {
    pub server_id: String,
    pub checked_at: Option<u64>,
    pub warnings: Vec<crate::content_check::ContentWarning>,
}

/// Per-server task list with the short recent-runs result list.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct TasksView {
    pub server_id: String,
    pub can_control: bool,
    pub can_settings: bool,
    pub running: bool,
    pub max_tasks: usize,
    pub tasks: Vec<schedule::ScheduledTask>,
    pub recent_runs: Vec<schedule::TaskRun>,
}

/// Replacement task list sent by the panel. Timers and history stay owned by
/// the scheduler; only kind, command, timing and the enabled switch are read.
#[derive(Clone, Debug, Deserialize)]
pub struct TasksUpdate {
    #[serde(default)]
    pub tasks: Vec<schedule::ScheduledTask>,
}

/// Release notes for one version as shown in the panel's What's new dialog.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ReleaseNotesView {
    pub version: String,
    pub items: Vec<String>,
}

/// One active automatic theme as shown in the panel's appearance row.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct AppearanceThemeView {
    pub id: String,
    pub label: String,
    pub period: String,
    pub forced: bool,
}

/// One saved normal theme choice.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct AppearanceSchemeView {
    pub id: String,
    pub label: String,
}

/// One change the user can request for the appearance settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AppearanceChange {
    /// New saved base theme (Amber or Classic).
    pub scheme: Option<crate::theme::ColorScheme>,
    /// Turn the currently active optional automatic theme back on.
    pub automatic: bool,
    /// New position of the master switch for optional automatic themes.
    pub auto_themes: Option<bool>,
    /// Switch one optional automatic theme on or off.
    pub theme_toggle: Option<(crate::theme::ColorScheme, bool)>,
}

/// One optional automatic theme in the panel's appearance picker.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct AppearanceThemeOptionView {
    pub id: String,
    pub label: String,
    pub period: String,
    pub enabled: bool,
    pub active: bool,
}

/// Theme state for the panel's appearance picker.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct AppearanceView {
    pub configured: crate::theme::ColorScheme,
    pub effective: crate::theme::ColorScheme,
    pub forced: bool,
    pub auto_themes: bool,
    pub active: Option<AppearanceThemeView>,
    pub disabled: Option<AppearanceThemeView>,
    pub schemes: Vec<AppearanceSchemeView>,
    pub themes: Vec<AppearanceThemeOptionView>,
    pub schedule: String,
}

fn appearance_theme_view(theme: crate::theme::ThemeMatch) -> AppearanceThemeView {
    AppearanceThemeView {
        id: theme.scheme.as_str().to_string(),
        label: theme.label().to_string(),
        period: theme.period.phrase(),
        forced: theme.forced,
    }
}

fn appearance_view(data: &PanelData) -> AppearanceView {
    let resolved = crate::theme::resolve_theme(
        data.config.color_scheme,
        data.config.auto_themes.0,
        &data.config.disabled_auto_themes,
    );
    let today = crate::theme::today();
    let themes = crate::theme::optional_themes()
        .into_iter()
        .map(|spec| AppearanceThemeOptionView {
            id: spec.scheme.as_str().to_string(),
            label: spec.label().to_string(),
            period: spec.period.phrase(),
            enabled: !data.config.disabled_auto_themes.contains(&spec.scheme),
            active: spec.period.contains(today),
        })
        .collect();
    AppearanceView {
        configured: resolved.configured,
        effective: resolved.effective,
        forced: resolved.active.is_some_and(|theme| theme.forced),
        auto_themes: data.config.auto_themes.0,
        active: resolved.active.map(appearance_theme_view),
        disabled: resolved.disabled.map(appearance_theme_view),
        schemes: crate::theme::ColorScheme::ALL
            .iter()
            .map(|scheme| AppearanceSchemeView {
                id: scheme.as_str().to_string(),
                label: scheme.label().to_string(),
            })
            .collect(),
        themes,
        schedule: crate::theme::automatic_schedule_text(),
    }
}

/// Panel version and the compiled release notes.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct AboutView {
    pub version: String,
    pub is_beta: bool,
    pub channel: crate::update::Channel,
    pub appearance: AppearanceView,
    pub notes: Vec<ReleaseNotesView>,
}

/// Result of checking the public Crafthost release manifest.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct UpdateView {
    pub current_version: String,
    pub latest_version: String,
    pub newer: bool,
    pub download_url: String,
    pub page_url: String,
    pub channel: crate::update::Channel,
    pub is_beta: bool,
    pub latest_is_beta: bool,
    /// Newest files for every device and platform in the checked feed.
    pub downloads: Vec<crate::update::PlatformDownloads>,
}

/// Saved panel update channel.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ChannelView {
    pub channel: crate::update::Channel,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct WorldsView {
    pub active: String,
    pub worlds: Vec<WorldInfo>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct JoinView {
    pub address: String,
    pub local: bool,
    pub reachable: bool,
    pub error: Option<String>,
    pub motd: Option<String>,
    pub version: Option<String>,
    pub protocol: Option<i32>,
    pub players_online: Option<u32>,
    pub players_max: Option<u32>,
    pub latency_ms: Option<u128>,
    /// Address a friend on the same network can use, when the local node has
    /// one. Empty for remote nodes and machines with no LAN address.
    pub lan_address: Option<String>,
    /// Port players connect to, read from `server.properties`.
    pub port: u16,
}

fn validate_entry_name(name: &str) -> Result<String, PanelError> {
    let name = name.trim();
    files::validate_name(name).map_err(PanelError::BadRequest)?;
    if name.len() > 255 {
        return Err(PanelError::BadRequest("That name is too long.".to_string()));
    }
    Ok(name.to_string())
}

fn validate_player_name(name: &str) -> Result<String, PanelError> {
    let name = name.trim();
    if name.is_empty()
        || name.len() > 16
        || !name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
    {
        return Err(PanelError::BadRequest(
            "Enter a player name with 1 to 16 letters, digits or underscores.".to_string(),
        ));
    }
    Ok(name.to_string())
}

fn validate_world_name(name: &str) -> Result<String, PanelError> {
    let name = name.trim();
    if name.is_empty() || name.len() > 64 {
        return Err(PanelError::BadRequest(
            "Enter a world folder name.".to_string(),
        ));
    }
    files::validate_name(name).map_err(PanelError::BadRequest)?;
    Ok(name.to_string())
}

fn read_json_list(
    node: &dyn Node,
    server: &ServerConfig,
    file: &str,
) -> Result<(String, Vec<Value>), PanelError> {
    match node.read_file(&server.dir, Path::new(file)) {
        Ok(text) => {
            if text.trim().is_empty() {
                return Ok((text, Vec::new()));
            }
            let value: Value = serde_json::from_str(&text)
                .map_err(|_| PanelError::Internal(format!("{file} is not valid JSON.")))?;
            match value {
                Value::Array(items) => Ok((text, items)),
                _ => Err(PanelError::Internal(format!(
                    "{file} does not contain a JSON list."
                ))),
            }
        }
        Err(_) => Ok((String::new(), Vec::new())),
    }
}

fn write_json_list(
    node: &dyn Node,
    server: &ServerConfig,
    file: &str,
    items: &[Value],
) -> Result<(), PanelError> {
    let text = serde_json::to_string_pretty(items)
        .map_err(|error| PanelError::Internal(format!("could not encode {file}: {error}")))?;
    let bytes = text.as_bytes();
    let now = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let upload_id = format!("{now:016x}{:08x}", std::process::id());
    node.upload_file_chunk(FileUploadRequest {
        root: server.dir.clone(),
        relative: PathBuf::from(file),
        upload_id,
        offset: 0,
        data: base64::engine::general_purpose::STANDARD.encode(bytes),
        total: bytes.len() as u64,
        last: true,
    })
    .map_err(PanelError::BadRequest)?;
    Ok(())
}

/// Reads one bounded byte range of `logs/latest.log` through the node, so a
/// large log file is never loaded whole.
fn read_log_chunk(
    node: &dyn Node,
    server: &ServerConfig,
    offset: u64,
    max_bytes: u32,
) -> Result<Vec<u8>, PanelError> {
    let chunk = node
        .download_file_chunk(
            &server.dir,
            Path::new("logs").join("latest.log").as_path(),
            offset,
            max_bytes,
        )
        .map_err(|error| {
            PanelError::Unavailable(format!("Could not read logs/latest.log: {error}"))
        })?;
    base64::engine::general_purpose::STANDARD
        .decode(chunk.data.as_bytes())
        .map_err(|_| PanelError::Internal("The node sent an invalid log chunk.".to_string()))
}

fn banned_command(verb: &str, target: &str, reason: &str) -> String {
    if reason.is_empty() {
        format!("{verb} {target}")
    } else {
        format!("{verb} {target} {reason}")
    }
}

/// Waits briefly for the running server to rewrite its player-list JSON file
/// after a console command. The command itself is already delivered; the wait
/// only makes the response show the new list without a second browser reload.
fn wait_for_player_list_entry(
    node: &dyn Node,
    server: &ServerConfig,
    file: &str,
    key: &dyn Fn(&Value) -> String,
    target: &str,
    present: bool,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        let found = read_json_list(node, server, file)
            .map(|(_, items)| {
                items
                    .iter()
                    .any(|item| key(item).eq_ignore_ascii_case(target))
            })
            .unwrap_or(false);
        if found == present || std::time::Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

fn now_rfc3339() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%d %H:%M:%S +00:00")
        .to_string()
}

/// Maps a stored pairing-code status to the view the web panel shows. The raw
/// code is present only while the in-memory offer exists.
fn pairing_code_view(
    offer: Option<&crate::node::IssuedPanelPairing>,
    status: crate::node::PanelPairingStatus,
) -> PairingCodeView {
    let (state, remaining_secs) = match status {
        crate::node::PanelPairingStatus::Active { remaining_secs } => ("active", remaining_secs),
        crate::node::PanelPairingStatus::Used => ("used", 0),
        crate::node::PanelPairingStatus::Expired => ("expired", 0),
        crate::node::PanelPairingStatus::Missing => ("missing", 0),
    };
    match offer {
        Some(offer) => PairingCodeView {
            has_code: true,
            state: state.to_string(),
            display_code: offer.display_code(),
            expires_at: offer.expires_at,
            remaining_secs,
        },
        None => PairingCodeView {
            state: "idle".to_string(),
            ..Default::default()
        },
    }
}

/// Reads the saved node connection of this computer for the web panel.
fn node_role_view(dir: &Path, running: bool) -> Result<NodeRoleView, PanelError> {
    let settings = crate::node::NodeAgentSettings::load(dir).map_err(PanelError::Internal)?;
    Ok(match settings {
        Some(settings) => NodeRoleView {
            paired: true,
            name: settings.name,
            panel_url: settings.panel_url,
            node_id: settings.node_id,
            running,
        },
        None => NodeRoleView::default(),
    })
}

fn collect_worlds(node: &dyn Node, server: &ServerConfig, active: &str) -> Vec<WorldInfo> {
    let entries = match node.list_files(&server.dir, Path::new("")) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    let mut worlds = Vec::new();
    for entry in entries {
        if entry.kind != EntryKind::Directory {
            continue;
        }
        let has_level_data = node
            .list_files(&server.dir, Path::new(&entry.name))
            .map(|children| children.iter().any(|child| child.name == "level.dat"))
            .unwrap_or(false);
        if !has_level_data {
            continue;
        }
        worlds.push(WorldInfo {
            active: entry.name == active,
            name: entry.name,
            has_level_data,
        });
    }
    worlds.sort_by(|left, right| {
        right
            .active
            .cmp(&left.active)
            .then_with(|| left.name.cmp(&right.name))
    });
    worlds
}

impl PanelService {
    /// Summary for the server overview tab: state, properties, players,
    /// runtime and world folders in one permission-checked read.
    pub fn server_overview(
        &self,
        user_id: &str,
        server_id: &str,
    ) -> Result<ServerOverview, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, access) = self.server_view(&data, user_id, server_id)?;
        let node = self.node_for(&server)?;
        let status = node.status(&server.id);
        let properties = Self::read_properties(node.as_ref(), &server);
        let (online_players, online_count) = if status.is_active() {
            match node.execute(NodeRequest::Players {
                server_id: server.id.clone(),
            }) {
                Ok(NodeReply::Players {
                    players,
                    online_count,
                    ..
                }) => (
                    players
                        .into_iter()
                        .map(|player| OnlinePlayerView {
                            name: player.name,
                            joined: player.joined,
                        })
                        .collect(),
                    online_count,
                ),
                _ => (Vec::new(), None),
            }
        } else {
            (Vec::new(), Some(0))
        };
        let runtime = node.server_java_runtime(&server);
        let resource = self.resource_usage_view(node.as_ref(), &server);
        if resource.ram_warning || resource.disk_warning {
            let now = crate::player_peaks::now_unix();
            let mut preview = data.config.clone();
            let alerts = crate::notify::resource_alerts(
                &mut preview,
                now,
                &server.id,
                &server.name,
                server.memory_max_mb,
                resource.ram_used_bytes,
                server.disk_limit_mb,
                resource.disk_used_bytes,
            );
            if !alerts.is_empty() {
                let server_id = server.id.clone();
                let server_name = server.name.clone();
                let memory_max_mb = server.memory_max_mb;
                let disk_limit_mb = server.disk_limit_mb;
                let ram_bytes = resource.ram_used_bytes;
                let disk_bytes = resource.disk_used_bytes;
                let _ = self.store.update(&mut |data| {
                    crate::notify::resource_alerts(
                        &mut data.config,
                        now,
                        &server_id,
                        &server_name,
                        memory_max_mb,
                        ram_bytes,
                        disk_limit_mb,
                        disk_bytes,
                    );
                    Ok(())
                });
            }
        }
        let worlds = collect_worlds(node.as_ref(), &server, &properties.level_name());
        let has_icon = node
            .list_files(&server.dir, Path::new(""))
            .map(|entries| entries.iter().any(|entry| entry.name == "server-icon.png"))
            .unwrap_or(false);
        let crash = if status.is_active() {
            None
        } else {
            node.crash_explanation(&server.dir)
                .map(|explanation: CrashExplanation| CrashView {
                    title: explanation.title,
                    what_happened: explanation.what_happened,
                    what_to_do: explanation.what_to_do,
                })
        };
        Ok(ServerOverview {
            id: server.id.clone(),
            name: server.name.clone(),
            node_id: server.node_id.clone(),
            software: server.software.clone(),
            version: server.version.clone(),
            folder: path_display(&server.dir),
            jar: server.jar.clone(),
            status: status_key(status).to_string(),
            status_label: status.label().to_string(),
            running: status_is_running(status),
            active: status.is_active(),
            access: access_label(access).to_string(),
            can_control: access.can_control(),
            can_settings: access.can_settings(),
            can_manage: access.can_manage(),
            port: properties.port(),
            motd: plain_property_value(&properties.get_or("motd", "A Minecraft Server")),
            level_name: properties.level_name(),
            max_players: properties.get_u32("max-players", 20).max(1),
            memory_min_mb: server.memory_min_mb,
            memory_max_mb: server.memory_max_mb,
            cpu_cores: server.cpu_cores,
            disk_limit_mb: server.disk_limit_mb,
            resource,
            java_path: server.java_path.clone(),
            java_major: runtime.map(|info| info.manifest.major),
            online_count,
            online_players,
            worlds,
            has_icon,
            crash,
        })
    }

    /// Force-stops one server after checking control access.
    pub fn kill_server(&self, user_id: &str, server_id: &str) -> Result<ActionView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        self.ensure_actions_available(&server)?;
        let _lock = self.lock_action(&server.id)?;
        let node = self.node_for(&server)?;
        if !node.status(&server.id).is_active() {
            return Err(PanelError::Conflict(format!(
                "{} is not running.",
                server.name
            )));
        }
        node.kill(&server.id).map_err(PanelError::Unavailable)?;
        self.record_audit(
            &user,
            audit::action::SERVER_KILL,
            &server.name,
            "Force stop requested from the web panel",
        )?;
        let status = node.status(&server.id);
        Ok(ActionView {
            ok: true,
            message: format!("Force stop requested for {}.", server.name),
            status: status_key(status).to_string(),
            status_label: status.label().to_string(),
            running: status_is_running(status),
            active: status.is_active(),
        })
    }

    /// Stops and starts one server again after checking control access.
    pub fn restart_server(&self, user_id: &str, server_id: &str) -> Result<ActionView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        self.ensure_actions_available(&server)?;
        let _lock = self.lock_action(&server.id)?;
        let node = self.node_for(&server)?;
        if !node.status(&server.id).is_active() {
            return self.start_on_node(&server, &user, node.as_ref());
        }
        self.record_audit(
            &user,
            audit::action::SERVER_RESTART,
            &server.name,
            "Restart requested from the web panel",
        )?;
        match node.stop(&server.id) {
            StopOutcome::Sent => {}
            StopOutcome::NotRunning => {}
            StopOutcome::Failed(error) => return Err(PanelError::Unavailable(error)),
        }
        for _ in 0..80 {
            if !node.status(&server.id).is_active() {
                return self.start_on_node(&server, &user, node.as_ref());
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        Err(PanelError::Conflict(format!(
            "{} is still stopping. Press Start once it has stopped.",
            server.name
        )))
    }

    /// Sends one console command to a running server.
    pub fn send_command(
        &self,
        user_id: &str,
        server_id: &str,
        command: &str,
    ) -> Result<ActionView, PanelError> {
        let command = command.trim();
        if command.is_empty() {
            return Err(PanelError::BadRequest(
                "Enter a console command.".to_string(),
            ));
        }
        if command.len() > 1000 || command.chars().any(|c| c.is_control()) {
            return Err(PanelError::BadRequest(
                "The console command is too long or contains a line break.".to_string(),
            ));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        self.ensure_actions_available(&server)?;
        let node = self.node_for(&server)?;
        let status = node.status(&server.id);
        if status != Status::Running {
            return Err(PanelError::Conflict(format!(
                "{} is not online and ready for console commands.",
                server.name
            )));
        }
        if !node.send(&server.id, command) {
            return Err(PanelError::Unavailable(
                "The server did not accept the command.".to_string(),
            ));
        }
        self.record_audit(
            &user,
            audit::action::CONFIG_CHANGE,
            &server.name,
            &format!("Command sent from the web panel: {command}"),
        )?;
        Ok(ActionView {
            ok: true,
            message: format!("Command sent to {}.", server.name),
            status: status_key(status).to_string(),
            status_label: status.label().to_string(),
            running: status_is_running(status),
            active: status.is_active(),
        })
    }

    /// Creates one folder inside the server folder.
    pub fn create_folder(
        &self,
        user_id: &str,
        server_id: &str,
        parent: &str,
        name: &str,
    ) -> Result<String, PanelError> {
        let name = validate_entry_name(name)?;
        let parent = safe_relative_path(parent)?;
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        let path = node
            .create_folder(&server.dir, &parent, &name)
            .map_err(map_file_error)?;
        self.record_audit(
            &user,
            audit::action::FILE_MKDIR,
            &server.name,
            &format!("Created folder {} from the web panel", path_display(&path)),
        )?;
        Ok(path_display(&path))
    }

    /// Extracts an uploaded ZIP archive into a folder inside the server folder.
    /// Operator access and above may change files; a damaged archive or an
    /// entry path outside the server folder is refused by the node.
    pub fn extract_zip(
        &self,
        user_id: &str,
        server_id: &str,
        relative: &str,
        destination: &str,
    ) -> Result<ExtractView, PanelError> {
        let relative_path = safe_relative_path(relative)?;
        if relative_path.as_os_str().is_empty() {
            return Err(PanelError::BadRequest(
                "Choose a ZIP file to extract.".to_string(),
            ));
        }
        let destination_path = safe_relative_path(destination)?;
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        let result = node
            .extract_zip(&server.dir, &relative_path, &destination_path)
            .map_err(map_file_error)?;
        let destination_display = path_display(&result.destination);
        self.record_audit(
            &user,
            audit::action::FILE_EXTRACT,
            &server.name,
            &format!(
                "Extracted {} to {} from the web panel",
                path_display(&relative_path),
                if destination_display.is_empty() {
                    "/".to_string()
                } else {
                    destination_display.clone()
                }
            ),
        )?;
        Ok(ExtractView {
            path: destination_display,
            entries: result.entries,
            bytes: result.bytes,
        })
    }

    /// Renames one file or folder inside the server folder.
    pub fn rename_entry(
        &self,
        user_id: &str,
        server_id: &str,
        relative: &str,
        new_name: &str,
    ) -> Result<String, PanelError> {
        let relative_path = safe_relative_path(relative)?;
        if relative_path.as_os_str().is_empty() {
            return Err(PanelError::BadRequest(
                "Choose a file or folder to rename.".to_string(),
            ));
        }
        let new_name = validate_entry_name(new_name)?;
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        let path = node
            .rename_entry(&server.dir, &relative_path, &new_name)
            .map_err(map_file_error)?;
        self.record_audit(
            &user,
            audit::action::FILE_RENAME,
            &server.name,
            &format!(
                "Renamed {} to {} from the web panel",
                path_display(&relative_path),
                new_name
            ),
        )?;
        Ok(path_display(&path))
    }

    /// Deletes one file or folder inside the server folder. Folders are removed
    /// recursively; only Admin and Owner access may delete.
    pub fn delete_entry(
        &self,
        user_id: &str,
        server_id: &str,
        relative: &str,
        props_hash: Option<&str>,
    ) -> Result<(), PanelError> {
        let relative_path = safe_relative_path(relative)?;
        if relative_path.as_os_str().is_empty() {
            return Err(PanelError::BadRequest(
                "Choose a file or folder to delete.".to_string(),
            ));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_delete(&server, access)?;
        let node = self.node_for(&server)?;
        if files::is_server_properties(&relative_path) {
            check_properties_hash(node.as_ref(), &server, props_hash, PROPS_DELETE_CONFLICT)?;
        }
        node.delete_file(&server.dir, &relative_path)
            .map_err(map_file_error)?;
        self.record_audit(
            &user,
            audit::action::FILE_DELETE,
            &server.name,
            &format!(
                "Deleted {} from the web panel",
                path_display(&relative_path)
            ),
        )?;
        Ok(())
    }

    /// Copies one plugin or mod from a path on the node into plugins/ or mods/,
    /// like the desktop Files tab. The source path and its size limit are checked
    /// on the node, so the same code works for a remote server. An existing
    /// destination is only replaced after the user confirms it.
    pub fn install_file(
        &self,
        user_id: &str,
        server_id: &str,
        source: &str,
        destination: &str,
        overwrite: bool,
    ) -> Result<FileInstallView, PanelError> {
        let destination = match destination.trim().to_ascii_lowercase().as_str() {
            "plugins" => crate::files::InstallDestination::Plugins,
            "mods" => crate::files::InstallDestination::Mods,
            _ => {
                return Err(PanelError::BadRequest(
                    "Choose plugins or mods as the install folder.".to_string(),
                ))
            }
        };
        let source = source.trim().trim_matches('"');
        if source.is_empty() {
            return Err(PanelError::BadRequest(
                "Enter the path to a .jar (or .zip for mods).".to_string(),
            ));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        if node.status(&server.id).is_active() {
            return Err(PanelError::Conflict(
                "Stop the server before installing plugins or mods.".to_string(),
            ));
        }
        let source_path = PathBuf::from(source);
        let raw_name = source_path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                PanelError::BadRequest("Enter a source file path with a file name.".to_string())
            })?;
        let name = crate::files::sanitize_install_name(raw_name)
            .map_err(|error| PanelError::BadRequest(error.to_string()))?;
        let extension = Path::new(&name)
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("");
        if !destination.accepts(extension) {
            let error = crate::files::InstallError::UnsupportedType {
                name: name.clone(),
                destination,
            };
            return Err(PanelError::BadRequest(error.to_string()));
        }
        let relative = crate::files::destination_relative(destination, &name)
            .map_err(|error| PanelError::BadRequest(error.to_string()))?;
        let exists = node
            .list_files(&server.dir, Path::new(destination.folder()))
            .map(|entries| {
                entries
                    .iter()
                    .any(|entry| entry.kind == EntryKind::File && entry.name == name)
            })
            .unwrap_or(false);
        if exists && !overwrite {
            return Err(PanelError::Conflict(format!(
                "{} already exists. Confirm replacing it.",
                path_display(&relative)
            )));
        }
        node.install_file(InstallFileRequest {
            root: server.dir.clone(),
            source: source_path,
            relative: relative.clone(),
            destination,
            overwrite,
        })
        .map_err(map_file_error)?;
        let display = path_display(&relative);
        self.record_audit(
            &user,
            audit::action::FILE_EDIT,
            &server.name,
            &format!(
                "Installed {name} into {} from the web panel",
                destination.folder()
            ),
        )?;
        Ok(FileInstallView {
            path: display,
            name,
            destination: destination.folder().to_string(),
            replaced: overwrite && exists,
        })
    }

    fn motd_view(value: &str) -> MotdView {
        let (line1, line2) = crate::motd::first_two_lines(value);
        MotdView {
            motd: value.to_string(),
            warnings: crate::motd::warnings(value),
            line1_len: crate::motd::visible_len(&line1),
            line2_len: crate::motd::visible_len(&line2),
            line_limit: crate::motd::LINE_LIMIT,
        }
    }

    /// Reads the MOTD with § codes and real line breaks for the Settings
    /// editor, using the same decoding as the desktop Server list card.
    pub fn motd(&self, user_id: &str, server_id: &str) -> Result<MotdView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let node = self.node_for(&server)?;
        let (_, properties) = server_properties_state(node.as_ref(), &server);
        let value = crate::motd::decode(&properties.get_or("motd", "A Minecraft Server"));
        Ok(Self::motd_view(&value))
    }

    /// Saves only the MOTD into server.properties, keeping every other key and
    /// comment, like the desktop Server list card. Control access is enough.
    pub fn update_motd(
        &self,
        user_id: &str,
        server_id: &str,
        value: &str,
    ) -> Result<MotdView, PanelError> {
        if value.len() > 4000 || value.contains('\0') {
            return Err(PanelError::BadRequest(
                "The MOTD is too long or has an invalid character.".to_string(),
            ));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        let (_, mut properties) = server_properties_state(node.as_ref(), &server);
        properties.set("motd", crate::motd::encode(value));
        // A malformed file with more than one motd key is reduced to one, the
        // same cleanup motd::save_to does on the desktop path.
        let mut seen = false;
        properties.lines.retain(|line| match line {
            crate::minecraft::PropLine::Entry(key, _) if key == "motd" => {
                if seen {
                    false
                } else {
                    seen = true;
                    true
                }
            }
            _ => true,
        });
        node.write_properties(&server.dir, &properties)
            .map_err(PanelError::BadRequest)?;
        self.record_audit(
            &user,
            audit::action::CONFIG_CHANGE,
            &server.name,
            "Edited the server MOTD from the web panel",
        )?;
        Ok(Self::motd_view(value))
    }

    /// Reads server-icon.png through the node for the Settings preview and the
    /// server header. A missing icon is a 404, not an empty image.
    pub fn icon(&self, user_id: &str, server_id: &str) -> Result<Vec<u8>, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let node = self.node_for(&server)?;
        if !icon_present(node.as_ref(), &server) {
            return Err(PanelError::NotFound(
                "This server has no server icon yet.".to_string(),
            ));
        }
        let relative = Path::new(SERVER_ICON_FILE);
        let mut bytes = Vec::new();
        let mut offset = 0u64;
        loop {
            let chunk = node
                .download_file_chunk(
                    &server.dir,
                    relative,
                    offset,
                    files::TRANSFER_CHUNK_BYTES as u32,
                )
                .map_err(map_file_error)?;
            let part = base64::engine::general_purpose::STANDARD
                .decode(chunk.data.as_bytes())
                .map_err(|_| {
                    PanelError::Internal("The node returned invalid icon data.".to_string())
                })?;
            if part.is_empty() {
                break;
            }
            offset += part.len() as u64;
            bytes.extend_from_slice(&part);
            if chunk.eof {
                break;
            }
        }
        if !bytes.starts_with(PNG_SIGNATURE) {
            return Err(PanelError::BadRequest(
                "server-icon.png is not a PNG file.".to_string(),
            ));
        }
        Ok(bytes)
    }

    /// Accepts an image the browser already cropped to 64×64, converts it with
    /// the same server_icon rules as the desktop and writes server-icon.png
    /// through the node in bounded chunks. Control access is enough.
    pub fn update_icon(
        &self,
        user_id: &str,
        server_id: &str,
        data: &str,
    ) -> Result<IconView, PanelError> {
        let panel_data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&panel_data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data.trim().as_bytes())
            .map_err(|_| PanelError::BadRequest("The icon data is not valid.".to_string()))?;
        let prepared = crate::server_icon::prepare_bytes(&bytes).map_err(PanelError::BadRequest)?;
        let node = self.node_for(&server)?;
        let nonce = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let upload_id = format!("{nonce:016x}{:08x}", std::process::id());
        let total = prepared.png.len() as u64;
        let mut offset = 0u64;
        while offset < total {
            let end = (offset as usize + files::TRANSFER_CHUNK_BYTES).min(prepared.png.len());
            let last = end == prepared.png.len();
            node.upload_file_chunk(FileUploadRequest {
                root: server.dir.clone(),
                relative: PathBuf::from(SERVER_ICON_FILE),
                upload_id: upload_id.clone(),
                offset,
                total,
                data: base64::engine::general_purpose::STANDARD
                    .encode(&prepared.png[offset as usize..end]),
                last,
            })
            .map_err(map_file_error)?;
            offset = end as u64;
        }
        self.record_audit(
            &user,
            audit::action::CONFIG_CHANGE,
            &server.name,
            "Saved server-icon.png from the web panel",
        )?;
        Ok(IconView { has_icon: true })
    }

    /// Removes server-icon.png through the node. A missing icon is not an
    /// error, like the desktop Remove icon button.
    pub fn remove_icon(&self, user_id: &str, server_id: &str) -> Result<IconView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        if icon_present(node.as_ref(), &server) {
            node.delete_file(&server.dir, Path::new(SERVER_ICON_FILE))
                .map_err(map_file_error)?;
            self.record_audit(
                &user,
                audit::action::CONFIG_CHANGE,
                &server.name,
                "Removed server-icon.png from the web panel",
            )?;
        }
        Ok(IconView { has_icon: false })
    }
}

const SERVER_ICON_FILE: &str = "server-icon.png";
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Same conflict texts as the desktop Files tab (src/ui/files.rs), with the
/// panel's own next step: the Files editor reloads when the file is reopened.
const PROPS_CONFLICT: &str = "server.properties differs from the copy Settings is holding. Save or reload it in Settings, then reopen this file.";
const PROPS_DELETE_CONFLICT: &str = "server.properties differs from the copy Settings is holding. Save or reload it in Settings before deleting this file.";

/// Reads the raw server.properties text once so the Settings view and its
/// SHA-256 come from the same copy.
fn server_properties_state(node: &dyn Node, server: &ServerConfig) -> (String, Properties) {
    let raw = node
        .read_file(&server.dir, Path::new("server.properties"))
        .unwrap_or_default();
    let properties = Properties::from_text(&raw);
    (minecraft::sha256_hex(raw.as_bytes()), properties)
}

/// Refuses a raw Files tab write or delete while server.properties on the node
/// differs from the Settings copy the browser sent back as `held_hash`. No
/// hash means no Settings copy was loaded, so nothing can conflict.
fn check_properties_hash(
    node: &dyn Node,
    server: &ServerConfig,
    held_hash: Option<&str>,
    conflict: &str,
) -> Result<(), PanelError> {
    let Some(held) = held_hash.filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    let current = node
        .read_file(&server.dir, Path::new("server.properties"))
        .unwrap_or_default();
    if minecraft::sha256_hex(current.as_bytes()) != held {
        return Err(PanelError::Conflict(conflict.to_string()));
    }
    Ok(())
}

fn icon_present(node: &dyn Node, server: &ServerConfig) -> bool {
    node.list_files(&server.dir, Path::new(""))
        .map(|entries| {
            entries
                .iter()
                .any(|entry| entry.kind == EntryKind::File && entry.name == SERVER_ICON_FILE)
        })
        .unwrap_or(false)
}

/// The Pro launch override is free text with spaces, quotes and line breaks.
/// It is stored as typed apart from outer whitespace.
fn clean_launch_override(value: &str) -> Result<String, PanelError> {
    let value = value.trim().to_string();
    if value.len() > 4096 {
        return Err(PanelError::BadRequest(
            "The custom launch command is too long.".to_string(),
        ));
    }
    if value.chars().any(|c| c == '\0' || c == '\n' || c == '\r') {
        return Err(PanelError::BadRequest(
            "The custom launch command must be one line.".to_string(),
        ));
    }
    Ok(value)
}

/// Minecraft writes `:` and other special characters with a backslash escape
/// (`level-type=minecraft\:normal`, `motd=Hello\: world`). The panel shows and
/// accepts the plain value. `\n` and `\t` stay escaped because the settings form
/// edits one line.
fn plain_property_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some(':') => out.push(':'),
            Some('=') => out.push('='),
            Some('#') => out.push('#'),
            Some('!') => out.push('!'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn plain_level_type(value: &str) -> String {
    plain_property_value(value).trim().to_string()
}

impl PanelService {
    fn properties_view(properties: &Properties, raw_hash: String) -> PropertiesView {
        PropertiesView {
            port: properties.port(),
            motd: plain_property_value(&properties.get_or("motd", "A Minecraft Server")),
            max_players: properties.get_u32("max-players", 20).max(1),
            level_name: properties.level_name(),
            difficulty: properties.get_or("difficulty", "normal"),
            gamemode: properties.get_or("gamemode", "survival"),
            online_mode: properties.get_bool("online-mode", true),
            pvp: properties.get_bool("pvp", true),
            white_list: properties.get_bool("white-list", false),
            allow_flight: properties.get_bool("allow-flight", false),
            view_distance: properties.get_u32("view-distance", 10),
            simulation_distance: properties.get_u32("simulation-distance", 10),
            spawn_protection: properties.get_u32("spawn-protection", 16),
            player_idle_timeout: properties.get_u32("player-idle-timeout", 0),
            enforce_whitelist: properties.get_bool("enforce-whitelist", false),
            hardcore: properties.get_bool("hardcore", false),
            allow_nether: properties.get_bool("allow-nether", true),
            enable_command_block: properties.get_bool("enable-command-block", false),
            force_gamemode: properties.get_bool("force-gamemode", false),
            spawn_monsters: properties.get_bool("spawn-monsters", true),
            generate_structures: properties.get_bool("generate-structures", true),
            level_seed: properties.get_or("level-seed", ""),
            level_type: plain_level_type(&properties.get_or("level-type", "minecraft:normal")),
            raw_hash,
        }
    }

    /// Reads the common server.properties fields for the settings form.
    pub fn properties(&self, user_id: &str, server_id: &str) -> Result<PropertiesView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let node = self.node_for(&server)?;
        let (raw_hash, properties) = server_properties_state(node.as_ref(), &server);
        Ok(Self::properties_view(&properties, raw_hash))
    }

    /// Applies validated server.properties changes and records the edit.
    pub fn update_properties(
        &self,
        user_id: &str,
        server_id: &str,
        update: PropertiesUpdate,
    ) -> Result<PropertiesView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_settings(&server, access)?;
        let node = self.node_for(&server)?;
        let (_, mut properties) = server_properties_state(node.as_ref(), &server);
        if let Some(port) = update.port {
            if port == 0 {
                return Err(PanelError::BadRequest(
                    "The port must be between 1 and 65535.".to_string(),
                ));
            }
            properties.set("server-port", port.to_string());
        }
        if let Some(motd) = update.motd {
            let motd = motd.trim();
            if motd.len() > 2000 || motd.chars().any(|c| c.is_control()) {
                return Err(PanelError::BadRequest(
                    "The MOTD is too long or has a line break.".to_string(),
                ));
            }
            properties.set("motd", motd.to_string());
        }
        if let Some(max) = update.max_players {
            if !(1..=10000).contains(&max) {
                return Err(PanelError::BadRequest(
                    "Max players must be between 1 and 10000.".to_string(),
                ));
            }
            properties.set("max-players", max.to_string());
        }
        if let Some(level) = update.level_name {
            let level = validate_world_name(&level)?;
            properties.set("level-name", level);
        }
        if let Some(difficulty) = update.difficulty {
            let value = difficulty.to_ascii_lowercase();
            if !["peaceful", "easy", "normal", "hard"].contains(&value.as_str()) {
                return Err(PanelError::BadRequest(
                    "Choose peaceful, easy, normal or hard.".to_string(),
                ));
            }
            properties.set("difficulty", value);
        }
        if let Some(gamemode) = update.gamemode {
            let value = gamemode.to_ascii_lowercase();
            if !["survival", "creative", "adventure", "spectator"].contains(&value.as_str()) {
                return Err(PanelError::BadRequest(
                    "Choose survival, creative, adventure or spectator.".to_string(),
                ));
            }
            properties.set("gamemode", value);
        }
        for (key, value) in [
            ("online-mode", update.online_mode),
            ("pvp", update.pvp),
            ("white-list", update.white_list),
            ("allow-flight", update.allow_flight),
            ("enforce-whitelist", update.enforce_whitelist),
            ("hardcore", update.hardcore),
            ("allow-nether", update.allow_nether),
            ("enable-command-block", update.enable_command_block),
            ("force-gamemode", update.force_gamemode),
            ("spawn-monsters", update.spawn_monsters),
            ("generate-structures", update.generate_structures),
        ] {
            if let Some(value) = value {
                properties.set_bool(key, value);
            }
        }
        if let Some(protection) = update.spawn_protection {
            if protection > 64 {
                return Err(PanelError::BadRequest(
                    "Spawn protection must be between 0 and 64.".to_string(),
                ));
            }
            properties.set("spawn-protection", protection.to_string());
        }
        if let Some(timeout) = update.player_idle_timeout {
            if timeout > 1440 {
                return Err(PanelError::BadRequest(
                    "Idle kick must be between 0 and 1440 minutes.".to_string(),
                ));
            }
            properties.set("player-idle-timeout", timeout.to_string());
        }
        if let Some(seed) = update.level_seed {
            let seed = seed.trim();
            if seed.len() > 256 || seed.chars().any(char::is_control) {
                return Err(PanelError::BadRequest(
                    "The level seed is too long or has a line break.".to_string(),
                ));
            }
            properties.set("level-seed", seed.to_string());
        }
        if let Some(level_type) = update.level_type {
            let level_type = plain_level_type(&level_type);
            if level_type.is_empty()
                || level_type.len() > 64
                || !level_type
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, ':' | '_' | '-' | '.'))
            {
                return Err(PanelError::BadRequest(
                    "Choose a level type such as minecraft:normal, flat or amplified.".to_string(),
                ));
            }
            properties.set("level-type", level_type.to_string());
        }
        if let Some(distance) = update.view_distance {
            if !(3..=32).contains(&distance) {
                return Err(PanelError::BadRequest(
                    "View distance must be between 3 and 32.".to_string(),
                ));
            }
            properties.set("view-distance", distance.to_string());
        }
        if let Some(distance) = update.simulation_distance {
            if !(3..=32).contains(&distance) {
                return Err(PanelError::BadRequest(
                    "Simulation distance must be between 3 and 32.".to_string(),
                ));
            }
            properties.set("simulation-distance", distance.to_string());
        }
        // Match the desktop app: a running server keeps its whitelist state in
        // memory and rewrites server.properties when it handles the command.
        // Send the command first and wait for its reply, then write the saved
        // file so the server's earlier rewrite cannot overwrite these edits.
        if node.status(&server.id) == Status::Running {
            let command = if properties.get_bool("white-list", false) {
                "whitelist on"
            } else {
                "whitelist off"
            };
            if node.send_and_wait(&server.id, command).is_none() {
                let _ = node.send(&server.id, command);
            }
        }
        node.write_properties(&server.dir, &properties)
            .map_err(PanelError::BadRequest)?;
        self.record_audit(
            &user,
            audit::action::CONFIG_CHANGE,
            &server.name,
            "Edited server.properties from the web panel",
        )?;
        let (raw_hash, properties) = server_properties_state(node.as_ref(), &server);
        Ok(Self::properties_view(&properties, raw_hash))
    }
}

impl PanelService {
    fn host_for_server(
        &self,
        node: &dyn Node,
        server: &ServerConfig,
    ) -> crate::limits::HostResources {
        if server.is_local_node(&self.nodes.local_node_id()) {
            crate::limits::HostResources::local_for(&server.dir)
        } else {
            let stats = node.node_stats();
            crate::limits::HostResources {
                ram_total_mb: stats.memory_total_bytes.map(|bytes| bytes / (1024 * 1024)),
                cpu_cores: stats.cpu_cores,
                disk_free_mb: stats.disk_free_bytes.map(|bytes| bytes / (1024 * 1024)),
            }
        }
    }

    fn resource_usage_view(&self, node: &dyn Node, server: &ServerConfig) -> ResourceUsageView {
        let usage = node.server_usage(&server.id, &server.dir);
        let host = self.host_for_server(node, server);
        let warnings = crate::limits::validate_limits(
            server.memory_min_mb,
            server.memory_max_mb,
            server.cpu_cores,
            server.disk_limit_mb,
            &host,
        )
        .unwrap_or_default();
        let ram_percent = usage
            .ram_bytes
            .and_then(|used| crate::limits::usage_percent(used, u64::from(server.memory_max_mb)));
        let disk_percent = usage
            .disk_bytes
            .and_then(|used| crate::limits::usage_percent(used, server.disk_limit_mb));
        ResourceUsageView {
            ram_limit_mb: server.memory_max_mb,
            cpu_cores: server.cpu_cores,
            disk_limit_mb: server.disk_limit_mb,
            ram_used_bytes: usage.ram_bytes,
            disk_used_bytes: usage.disk_bytes,
            ram_percent,
            disk_percent,
            ram_warning: crate::limits::is_warning_percent(ram_percent),
            disk_warning: crate::limits::is_warning_percent(disk_percent),
            disk_near_limit: crate::limits::disk_near_limit(usage.disk_bytes, server.disk_limit_mb),
            warnings,
        }
    }

    fn node_server_usage(
        &self,
        node: Option<&dyn Node>,
        servers: &[ServerConfig],
        node_id: &str,
    ) -> NodeServerUsageView {
        let local_id = self.nodes.local_node_id();
        let assigned: Vec<&ServerConfig> = servers
            .iter()
            .filter(|server| {
                let assigned = server.node_id.trim();
                assigned == node_id || (node_id == local_id && assigned.is_empty())
            })
            .collect();
        let ram_limit_mb: u64 = assigned
            .iter()
            .map(|server| u64::from(server.memory_max_mb))
            .sum();
        let disk_limit_mb: u64 = assigned.iter().map(|server| server.disk_limit_mb).sum();
        let mut ram_used = 0u64;
        let mut disk_used = 0u64;
        let mut ram_known = false;
        let mut disk_known = false;
        if let Some(node) = node {
            for server in &assigned {
                let usage = node.server_usage(&server.id, &server.dir);
                if let Some(bytes) = usage.ram_bytes {
                    ram_used = ram_used.saturating_add(bytes);
                    ram_known = true;
                }
                if let Some(bytes) = usage.disk_bytes {
                    disk_used = disk_used.saturating_add(bytes);
                    disk_known = true;
                }
            }
        }
        let ram_percent = ram_known
            .then(|| crate::limits::usage_percent(ram_used, ram_limit_mb))
            .flatten();
        let disk_percent = disk_known
            .then(|| crate::limits::usage_percent(disk_used, disk_limit_mb))
            .flatten();
        let ram_warning = crate::limits::is_warning_percent(ram_percent);
        let disk_warning = crate::limits::is_warning_percent(disk_percent);
        NodeServerUsageView {
            ram_used_bytes: ram_known.then_some(ram_used),
            ram_limit_bytes: ram_limit_mb.saturating_mul(1024 * 1024),
            disk_used_bytes: disk_known.then_some(disk_used),
            disk_limit_bytes: disk_limit_mb.saturating_mul(1024 * 1024),
            ram_percent,
            disk_percent,
            ram_warning,
            disk_warning,
            resource_warning: ram_warning || disk_warning,
        }
    }

    fn startup_view(
        &self,
        node: &dyn Node,
        server: &ServerConfig,
        servers: &[ServerConfig],
    ) -> StartupView {
        let host = self.host_for_server(node, server);
        let limit_warnings = crate::limits::validate_limits(
            server.memory_min_mb,
            server.memory_max_mb,
            server.cpu_cores,
            server.disk_limit_mb,
            &host,
        )
        .unwrap_or_default();
        let runtime = node.server_java_runtime(server);
        let java_options: Vec<JavaOptionView> = node
            .scan_java(servers)
            .into_iter()
            .map(|install| JavaOptionView {
                major: install.major(),
                path: install.path,
                version: install.version,
            })
            .collect();
        // The display preview names the Java executable the same way the
        // desktop Pro card does: a configured path, the verified per-server
        // runtime, or a clear unresolved placeholder.
        let preview_java = if !server.java_path.trim().is_empty() {
            server.java_path.clone()
        } else if let Some(info) = &runtime {
            info.java.to_string_lossy().into_owned()
        } else {
            "java (unresolved until a runtime is installed)".to_string()
        };
        let preview_major = runtime
            .as_ref()
            .filter(|info| {
                info.java
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&preview_java)
            })
            .map(|info| info.manifest.major)
            .or_else(|| {
                java_options
                    .iter()
                    .find(|option| option.path.eq_ignore_ascii_case(&preview_java))
                    .and_then(|option| option.major)
            });
        let command_preview =
            crate::runtime::command_preview(&preview_java, server, preview_major).ok();
        let runtime_major = runtime.as_ref().map(|info| info.manifest.major);
        let runtime_java = runtime.map(|info| info.java.to_string_lossy().into_owned());
        let java_major = runtime_major;
        StartupView {
            memory_min_mb: server.memory_min_mb,
            memory_max_mb: server.memory_max_mb,
            jvm_args: server.jvm_args.clone(),
            server_args: server.server_args.clone(),
            launch_args: server.launch_args.clone(),
            jar: server.jar.clone(),
            java_path: server.java_path.clone(),
            java_major,
            runtime_java,
            runtime_major,
            java_options,
            auto_restart: server.auto_restart,
            eula_accepted: node
                .read_file(&server.dir, Path::new("eula.txt"))
                .map(|text| eula_text_accepted(&text))
                .unwrap_or(false),
            cpu_cores: server.cpu_cores,
            disk_limit_mb: server.disk_limit_mb,
            limit_warnings,
            pro_mode: server.pro_mode,
            pro_launch_override: server.pro_launch_override.clone(),
            command_preview,
            pro_warnings: crate::pro::warnings(server),
        }
    }

    /// Renames one server after the same name checks the desktop wizard uses.
    pub fn update_server_name(
        &self,
        user_id: &str,
        server_id: &str,
        name: &str,
    ) -> Result<ServerNameView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_settings(&server, access)?;
        let name = name.trim().to_string();
        if let Some(problem) = wizard::name_problem(&name) {
            return Err(PanelError::BadRequest(problem));
        }
        let old_name = server.name.clone();
        self.store
            .update(&mut |data| {
                let Some(target) = data.config.find_mut(server_id) else {
                    return Err("That server is no longer in the list.".to_string());
                };
                target.name = name.clone();
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        self.record_audit(
            &user,
            audit::action::CONFIG_CHANGE,
            &name,
            &format!("Renamed server {old_name} to {name} from the web panel"),
        )?;
        Ok(ServerNameView {
            id: server_id.to_string(),
            name,
        })
    }

    /// Moves one stopped server to another node. The panel lists every file on
    /// the current node, copies it in chunks through the target node and only
    /// then changes the server record. Folder names and node access follow the
    /// same rules as server creation.
    pub fn move_server_to_node(
        &self,
        user_id: &str,
        server_id: &str,
        input: MoveServerInput,
    ) -> Result<MoveServerView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can move a server to another node.".to_string(),
            ));
        }
        let server = data.config.find(server_id).cloned().ok_or_else(|| {
            PanelError::NotFound("That server is no longer in the list.".to_string())
        })?;
        let local_id = self.nodes.local_node_id();
        let target_id = {
            let raw = input.node_id.trim();
            if raw.is_empty() || raw == crate::node::LOCAL_NODE_ID || raw == local_id {
                local_id.clone()
            } else {
                raw.to_string()
            }
        };
        let current_id = if server.is_local_node(&local_id) {
            local_id.clone()
        } else {
            server.node_id.trim().to_string()
        };
        if target_id == current_id {
            return Err(PanelError::BadRequest(
                "That server already runs on this node.".to_string(),
            ));
        }
        let folder = input.folder.trim().to_string();
        let target_dir = PathBuf::from(&folder);
        if let Some(problem) = wizard::node_folder_problem(&target_dir) {
            return Err(PanelError::BadRequest(problem));
        }
        let source = self.node_for(&server)?;
        let target = self
            .nodes
            .node_for_id(&target_id)
            .map_err(PanelError::Unavailable)?;
        source.health().map_err(|error| {
            PanelError::Unavailable(format!("The current node is offline: {error}"))
        })?;
        target.health().map_err(|error| {
            PanelError::Unavailable(format!("The target node is offline: {error}"))
        })?;
        if source.status(&server.id).is_active() {
            return Err(PanelError::Conflict(format!(
                "Stop {} before moving it to another node.",
                server.name
            )));
        }

        // Read the source tree first and refuse oversized files before any
        // target folder is created.
        let mut dirs: Vec<PathBuf> = Vec::new();
        let mut files: Vec<(PathBuf, u64)> = Vec::new();
        Self::collect_move_tree(
            source.as_ref(),
            &server.dir,
            Path::new(""),
            &mut dirs,
            &mut files,
        )
        .map_err(PanelError::Internal)?;
        if let Some((relative, _size)) = files
            .iter()
            .find(|(_, size)| *size > files::MAX_TRANSFER_BYTES)
        {
            return Err(PanelError::BadRequest(format!(
                "{} is larger than the {} MiB move limit. Move that file by hand.",
                relative.display(),
                files::MAX_TRANSFER_BYTES / (1024 * 1024)
            )));
        }
        target
            .ensure_server_folder(&target_dir)
            .map_err(PanelError::BadRequest)?;
        for dir in &dirs {
            let parent = dir.parent().unwrap_or_else(|| Path::new(""));
            let name = dir
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            target
                .create_folder(&target_dir, parent, &name)
                .map_err(PanelError::Internal)?;
        }
        let mut bytes = 0u64;
        for (index, (relative, _size)) in files.iter().enumerate() {
            let upload_id = Self::move_upload_id(index as u64, relative);
            let mut offset = 0u64;
            loop {
                let chunk = source
                    .download_file_chunk(
                        &server.dir,
                        relative,
                        offset,
                        files::TRANSFER_CHUNK_BYTES as u32,
                    )
                    .map_err(PanelError::Internal)?;
                let last = chunk.eof;
                let next = target
                    .upload_file_chunk(FileUploadRequest {
                        root: target_dir.clone(),
                        relative: relative.clone(),
                        upload_id: upload_id.clone(),
                        offset: chunk.offset,
                        total: chunk.total,
                        data: chunk.data,
                        last,
                    })
                    .map_err(PanelError::Internal)?;
                if last {
                    bytes += chunk.total;
                    break;
                }
                if next <= offset {
                    return Err(PanelError::Internal(format!(
                        "The copy of {} stopped before the end.",
                        relative.display()
                    )));
                }
                offset = next;
            }
        }
        let file_count = files.len();

        let node_label = data
            .nodes
            .iter()
            .find(|record| record.id == target_id)
            .map(|record| record.name.clone())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| {
                if target_id == local_id {
                    "This computer".to_string()
                } else {
                    target_id.clone()
                }
            });
        let new_node_id = if target_id == local_id {
            String::new()
        } else {
            target_id.clone()
        };
        self.store
            .update(&mut |data| {
                let Some(target_server) = data.config.find_mut(server_id) else {
                    return Err("That server is no longer in the list.".to_string());
                };
                target_server.node_id = new_node_id.clone();
                target_server.dir = target_dir.clone();
                // An explicit Java path from the old node rarely exists on the
                // new node; automatic selection picks the right runtime there.
                target_server.java_path.clear();
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        let detail = format!(
            "Moved {} to node {} ({}), {} files, {} KiB",
            server.name,
            node_label,
            target_dir.display(),
            file_count,
            bytes / 1024
        );
        self.record_audit(&user, audit::action::CONFIG_CHANGE, &server.name, &detail)?;
        Ok(MoveServerView {
            id: server.id.clone(),
            name: server.name.clone(),
            node_id: target_id,
            folder,
            files: file_count,
            bytes,
            message: format!(
                "{} moved to {}. Start it there when you are ready.",
                server.name, node_label
            ),
        })
    }

    pub(crate) fn collect_move_tree(
        source: &dyn Node,
        root: &Path,
        relative: &Path,
        dirs: &mut Vec<PathBuf>,
        files: &mut Vec<(PathBuf, u64)>,
    ) -> Result<(), String> {
        for entry in source.list_files(root, relative)? {
            match entry.kind {
                EntryKind::Directory => {
                    dirs.push(entry.relative.clone());
                    Self::collect_move_tree(source, root, &entry.relative, dirs, files)?;
                }
                EntryKind::File => {
                    if entry.name == "session.lock" {
                        continue;
                    }
                    files.push((entry.relative, entry.size));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn move_upload_id(index: u64, relative: &Path) -> String {
        let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ index;
        for byte in relative.to_string_lossy().bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("{hash:016x}{:016x}", index ^ 0x9e37_79b9_7f4a_7c15)
    }

    /// Reads memory, JVM/server arguments, jar and Java choices for one server.
    pub fn startup(&self, user_id: &str, server_id: &str) -> Result<StartupView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let node = self.node_for(&server)?;
        Ok(self.startup_view(node.as_ref(), &server, &data.config.servers))
    }

    /// Validates and saves startup fields in the central panel document.
    pub fn update_startup(
        &self,
        user_id: &str,
        server_id: &str,
        update: StartupUpdate,
    ) -> Result<StartupView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_settings(&server, access)?;
        let node = self.node_for(&server)?;
        let current = self.startup_view(node.as_ref(), &server, &data.config.servers);
        // Reset first, then apply the fields sent with the same request, so
        // the reset button can post only its flag.
        let mut base = server.clone();
        if update.reset_launch == Some(true) {
            crate::pro::reset_to_defaults(&mut base);
        }
        let memory_min = update.memory_min_mb.unwrap_or(base.memory_min_mb);
        let memory_max = update.memory_max_mb.unwrap_or(base.memory_max_mb);
        let cpu_cores = update.cpu_cores.unwrap_or(base.cpu_cores);
        let disk_limit_mb = update.disk_limit_mb.unwrap_or(base.disk_limit_mb);
        let host = self.host_for_server(node.as_ref(), &server);
        crate::limits::validate_limits(memory_min, memory_max, cpu_cores, disk_limit_mb, &host)
            .map_err(PanelError::BadRequest)?;
        let clean_arg = |value: String, label: &str| -> Result<String, PanelError> {
            let value = value.trim().to_string();
            if value.len() > 4096 || value.chars().any(|c| c == '\0' || c == '\n' || c == '\r') {
                return Err(PanelError::BadRequest(format!(
                    "{label} is too long or has a line break."
                )));
            }
            Ok(value)
        };
        let jvm_args = update
            .jvm_args
            .map(|value| clean_arg(value, "JVM arguments"))
            .transpose()?
            .unwrap_or(base.jvm_args.clone());
        let server_args = update
            .server_args
            .map(|value| clean_arg(value, "Server arguments"))
            .transpose()?
            .unwrap_or(base.server_args.clone());
        let launch_args = update
            .launch_args
            .map(|value| clean_arg(value, "Launch arguments"))
            .transpose()?
            .unwrap_or(base.launch_args.clone());
        let pro_mode = update.pro_mode.unwrap_or(base.pro_mode);
        let pro_launch_override = match update.pro_launch_override {
            Some(value) => clean_launch_override(&value)?,
            None => base.pro_launch_override.clone(),
        };
        let mut jar = base.jar.clone();
        if let Some(value) = update.jar {
            if pro_mode {
                // Pro keeps the user's own jar path, which may be absolute or
                // outside the server folder. Start preflights it instead.
                let value = value.trim().to_string();
                if value.len() > 1024 || value.chars().any(|c| c == '\0' || c == '\n' || c == '\r')
                {
                    return Err(PanelError::BadRequest(
                        "The server jar path is too long or has a line break.".to_string(),
                    ));
                }
                jar = value;
            } else {
                let relative = safe_relative_path(value.trim())?;
                if relative.as_os_str().is_empty() {
                    return Err(PanelError::BadRequest(
                        "Enter the server jar file name.".to_string(),
                    ));
                }
                let is_jar = relative
                    .extension()
                    .map(|ext| ext.eq_ignore_ascii_case("jar"))
                    .unwrap_or(false);
                if !is_jar {
                    return Err(PanelError::BadRequest(
                        "The server jar must end with .jar.".to_string(),
                    ));
                }
                let parent = relative.parent().unwrap_or_else(|| Path::new(""));
                let file_name = relative
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let entries = node
                    .list_files(&server.dir, parent)
                    .map_err(map_file_error)?;
                if !entries
                    .iter()
                    .any(|entry| entry.kind == EntryKind::File && entry.name == file_name)
                {
                    return Err(PanelError::BadRequest(format!(
                        "{file_name} does not exist in the server folder."
                    )));
                }
                jar = path_display(&relative);
            }
        }
        let auto_restart = update.auto_restart.unwrap_or(base.auto_restart);
        let mut java_path = base.java_path.clone();
        if let Some(value) = update.java_path {
            let value = value.trim().to_string();
            if !value.is_empty() {
                let known = current
                    .java_options
                    .iter()
                    .any(|option| option.path == value)
                    || current.runtime_java.as_deref() == Some(value.as_str())
                    || current.java_path == value
                    || base.java_path == value;
                if !known {
                    return Err(PanelError::BadRequest(
                        "Choose a Java runtime that the node reported.".to_string(),
                    ));
                }
            }
            java_path = value;
        }
        self.store
            .update(&mut |data| {
                let Some(target) = data.config.find_mut(server_id) else {
                    return Err("That server is no longer in the list.".to_string());
                };
                target.memory_min_mb = memory_min;
                target.memory_max_mb = memory_max;
                target.cpu_cores = cpu_cores;
                target.disk_limit_mb = disk_limit_mb;
                target.jvm_args = jvm_args.clone();
                target.server_args = server_args.clone();
                target.launch_args = launch_args.clone();
                target.jar = jar.clone();
                target.java_path = java_path.clone();
                target.auto_restart = auto_restart;
                target.pro_mode = pro_mode;
                target.pro_launch_override = pro_launch_override.clone();
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        self.record_audit(
            &user,
            audit::action::CONFIG_CHANGE,
            &server.name,
            "Edited startup settings from the web panel",
        )?;
        let refreshed = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&refreshed, user_id, server_id)?;
        Ok(self.startup_view(node.as_ref(), &server, &refreshed.config.servers))
    }

    /// Downloads or copies a verified Java runtime for one server.
    pub fn install_java(
        &self,
        user_id: &str,
        server_id: &str,
        major: u32,
    ) -> Result<StartupView, PanelError> {
        if ![8, 17, 21, 25].contains(&major) {
            return Err(PanelError::BadRequest(
                "Choose Java 8, 17, 21 or 25.".to_string(),
            ));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_settings(&server, access)?;
        let node = self.node_for(&server)?;
        let mut last_note = String::new();
        node.install_java(
            InstallJavaRequest {
                server: Some(server.clone()),
                servers: data.config.servers.clone(),
                major,
                api_base: "https://api.adoptium.net/v3".to_string(),
            },
            &AtomicBool::new(false),
            &mut |_fraction, note| last_note = note.to_string(),
        )
        .map_err(|error| {
            PanelError::Unavailable(if last_note.is_empty() {
                error
            } else {
                format!("{error} ({last_note})")
            })
        })?;
        self.record_audit(
            &user,
            audit::action::CONFIG_CHANGE,
            &server.name,
            &format!("Installed Java {major} from the web panel"),
        )?;
        Ok(self.startup_view(node.as_ref(), &server, &data.config.servers))
    }
}

impl PanelService {
    /// Online players plus the server's whitelist, ops and ban lists.
    pub fn players(&self, user_id: &str, server_id: &str) -> Result<PlayersView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let node = self.node_for(&server)?;
        let status = node.status(&server.id);
        let (online, online_count, refused) = if status.is_active() {
            match node.execute(NodeRequest::Players {
                server_id: server.id.clone(),
            }) {
                Ok(NodeReply::Players {
                    players,
                    online_count,
                    refused,
                }) => (
                    players
                        .into_iter()
                        .map(|player| OnlinePlayerView {
                            name: player.name,
                            joined: player.joined,
                        })
                        .collect(),
                    online_count,
                    refused,
                ),
                _ => (Vec::new(), None, Vec::new()),
            }
        } else {
            (Vec::new(), Some(0), Vec::new())
        };
        // A refused player may still be online (for example after an OP or a
        // whitelist toggle). Never label a name as refused while it is online.
        let refused = refused
            .into_iter()
            .filter(|entry| {
                !online
                    .iter()
                    .any(|player| player.name.eq_ignore_ascii_case(&entry.name))
            })
            .map(|entry| RefusedJoinView {
                name: entry.name,
                uuid: entry.uuid,
                at: entry.at,
                reason: entry.reason,
                attempts: entry.attempts,
                error: entry.error,
            })
            .collect();
        let (_, whitelist) = read_json_list(node.as_ref(), &server, "whitelist.json")?;
        let (_, ops) = read_json_list(node.as_ref(), &server, "ops.json")?;
        let (_, banned_players) = read_json_list(node.as_ref(), &server, "banned-players.json")?;
        let (_, banned_ips) = read_json_list(node.as_ref(), &server, "banned-ips.json")?;
        Ok(PlayersView {
            online,
            online_count,
            refused,
            whitelist,
            ops,
            banned_players,
            banned_ips,
        })
    }

    /// Returns the 64x64 PNG head image for one player. A cached face from the
    /// shared desktop cache is used when present; otherwise Mojang is asked
    /// once and the face is cached. A view-only account may load heads for a
    /// server it can view.
    pub fn player_head(
        &self,
        user_id: &str,
        server_id: &str,
        name: &str,
    ) -> Result<Vec<u8>, PanelError> {
        let name = validate_player_name(name)?;
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (_server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let cache_dir = self
            .data_dir
            .as_ref()
            .map(|dir| dir.join("player-faces"))
            .unwrap_or_else(crate::model::player_faces_dir);
        let cache = crate::player_skin::SkinCache::new(cache_dir);
        let face = match cache.load(&name) {
            Some(cached) => cached.face,
            None => {
                let fetched = (self.face_fetcher)(&name).map_err(|_| {
                    PanelError::NotFound("No head image is available for that player.".to_string())
                })?;
                if !fetched.face.is_visible() {
                    return Err(PanelError::NotFound(
                        "No head image is available for that player.".to_string(),
                    ));
                }
                let _ = cache.store(&name, &fetched.uuid, &fetched.face);
                fetched.face
            }
        };
        crate::player_skin::encode_face_png(&face).ok_or_else(|| {
            PanelError::Internal("The player head image could not be encoded.".to_string())
        })
    }

    /// Loads the tail of the server's own `logs/latest.log` for the console.
    /// The file is read through the node, so servers on remote nodes load
    /// their own log too.
    pub fn console_history(
        &self,
        user_id: &str,
        server_id: &str,
    ) -> Result<ConsoleHistoryView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let node = self.node_for(&server)?;
        let missing_note = "No logs/latest.log yet - start the server once to create it.";
        let entries = node
            .list_files(&server.dir, Path::new("logs"))
            .map_err(|_| PanelError::NotFound(missing_note.to_string()))?;
        let Some(entry) = entries
            .iter()
            .find(|entry| entry.kind == EntryKind::File && entry.name == "latest.log")
        else {
            return Ok(ConsoleHistoryView {
                lines: Vec::new(),
                note: Some(missing_note.to_string()),
            });
        };
        if entry.size == 0 {
            return Ok(ConsoleHistoryView {
                lines: Vec::new(),
                note: Some("logs/latest.log is empty.".to_string()),
            });
        }
        // Read only the final LOG_TAIL_BYTES, like the desktop app. The byte
        // before the window tells whether its first line was cut in half.
        let start = entry.size.saturating_sub(crate::runtime::LOG_TAIL_BYTES);
        let discard_partial_first = if start > 0 {
            let previous = read_log_chunk(node.as_ref(), &server, start - 1, 1)?;
            previous.first() != Some(&b'\n')
        } else {
            false
        };
        let bytes = read_log_chunk(
            node.as_ref(),
            &server,
            start,
            crate::runtime::LOG_TAIL_BYTES as u32,
        )?;
        let text = String::from_utf8_lossy(&bytes);
        let streaming = node.status(&server.id).is_active();
        let lines = crate::runtime::tail_lines(
            &text,
            crate::runtime::LOG_TAIL_LINES,
            discard_partial_first,
            streaming,
        );
        if lines.is_empty() {
            let note = if streaming {
                "The server is still writing logs/latest.log. Try again in a moment."
            } else {
                "logs/latest.log is empty."
            };
            return Ok(ConsoleHistoryView {
                lines: Vec::new(),
                note: Some(note.to_string()),
            });
        }
        Ok(ConsoleHistoryView {
            lines: lines
                .into_iter()
                .map(|text| ConsoleLine {
                    seq: 0,
                    kind: crate::runtime::classify(&text),
                    text,
                })
                .collect(),
            note: None,
        })
    }

    /// Adds or removes one entry in a whitelist, ops or ban list. The JSON
    /// files keep Minecraft's own format, so changes work in the desktop app
    /// and on a running server too.
    #[allow(clippy::too_many_arguments)]
    pub fn update_player_list(
        &self,
        user_id: &str,
        server_id: &str,
        list: &str,
        action: &str,
        name: &str,
        reason: &str,
        level: Option<u32>,
    ) -> Result<PlayersView, PanelError> {
        let (file, label) = match list {
            "whitelist" => ("whitelist.json", "whitelist"),
            "ops" => ("ops.json", "operators"),
            "banned-players" => ("banned-players.json", "player bans"),
            "banned-ips" => ("banned-ips.json", "IP bans"),
            _ => return Err(PanelError::BadRequest("Unknown player list.".to_string())),
        };
        if action != "add" && action != "remove" {
            return Err(PanelError::BadRequest("Choose add or remove.".to_string()));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        let (_, mut items) = read_json_list(node.as_ref(), &server, file)?;
        let reason = reason.trim();
        if reason.len() > 200 || reason.chars().any(|c| c.is_control()) {
            return Err(PanelError::BadRequest(
                "The reason is too long or has a line break.".to_string(),
            ));
        }
        let key = |item: &Value| -> String {
            if list == "banned-ips" {
                item.get("ip")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            } else {
                item.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            }
        };
        let target = if list == "banned-ips" {
            let ip = name.trim();
            ip.parse::<std::net::IpAddr>().map_err(|_| {
                PanelError::BadRequest("Enter a valid IP address, such as 203.0.113.5.".to_string())
            })?;
            ip.to_string()
        } else {
            validate_player_name(name)?
        };
        let running = node.status(&server.id) == Status::Running;
        let online_mode =
            Self::read_properties(node.as_ref(), &server).get_bool("online-mode", true);
        // A running server keeps its player lists in memory. Match the desktop
        // app: use the server's own commands while it is online, edit the
        // JSON file while it is stopped, and only edit whitelist.json directly
        // in offline mode before reloading the live whitelist.
        let live_command = if running {
            match (list, action) {
                ("whitelist", "add") if online_mode => Some(format!("whitelist add {target}")),
                ("whitelist", "remove") if online_mode => {
                    Some(format!("whitelist remove {target}"))
                }
                ("whitelist", _) => Some("whitelist reload".to_string()),
                ("ops", "add") => Some(format!("op {target}")),
                ("ops", "remove") => Some(format!("deop {target}")),
                ("banned-players", "add") => Some(banned_command("ban", &target, reason)),
                ("banned-players", "remove") => Some(format!("pardon {target}")),
                ("banned-ips", "add") => Some(banned_command("ban-ip", &target, reason)),
                ("banned-ips", "remove") => Some(format!("pardon-ip {target}")),
                _ => None,
            }
        } else {
            None
        };
        let write_file = match (&live_command, list, online_mode) {
            (Some(_), "whitelist", false) => true,
            (Some(_), _, _) => false,
            _ => true,
        };
        if action == "add" {
            if items
                .iter()
                .any(|item| key(item).eq_ignore_ascii_case(&target))
            {
                return Err(PanelError::Conflict(format!(
                    "{target} is already in the {label}."
                )));
            }
            let entry = match list {
                "whitelist" => json!({
                    "uuid": crate::minecraft::offline_uuid(&target),
                    "name": target,
                }),
                "ops" => {
                    let level = level.unwrap_or(4);
                    if !(1..=4).contains(&level) {
                        return Err(PanelError::BadRequest(
                            "Operator level must be 1 to 4.".to_string(),
                        ));
                    }
                    json!({
                        "uuid": crate::minecraft::offline_uuid(&target),
                        "name": target,
                        "level": level,
                        "bypassesPlayerLimit": false,
                    })
                }
                "banned-players" => json!({
                    "uuid": crate::minecraft::offline_uuid(&target),
                    "name": target,
                    "created": now_rfc3339(),
                    "source": "Web panel",
                    "expires": "forever",
                    "reason": reason,
                }),
                _ => json!({
                    "ip": target,
                    "created": now_rfc3339(),
                    "source": "Web panel",
                    "expires": "forever",
                    "reason": reason,
                }),
            };
            items.push(entry);
        } else {
            let before = items.len();
            items.retain(|item| !key(item).eq_ignore_ascii_case(&target));
            if items.len() == before {
                return Err(PanelError::NotFound(format!(
                    "{target} is not in the {label}."
                )));
            }
        }
        if write_file {
            write_json_list(node.as_ref(), &server, file, &items)?;
        }
        if let Some(command) = &live_command {
            if !node.send(&server.id, command) {
                return Err(PanelError::Unavailable(format!(
                    "The running server did not accept the {label} change. Check the server console."
                )));
            }
            if !write_file {
                wait_for_player_list_entry(
                    node.as_ref(),
                    &server,
                    file,
                    &key,
                    &target,
                    action == "add",
                );
            }
        }
        self.record_audit(
            &user,
            audit::action::CONFIG_CHANGE,
            &server.name,
            &format!("{action} {target} in {file} from the web panel"),
        )?;
        self.players(user_id, server_id)
    }
}

impl PanelService {
    fn mod_folder(folder: Option<&str>, software: &str) -> Result<String, PanelError> {
        match folder.unwrap_or("") {
            "plugins" => Ok("plugins".to_string()),
            "mods" => Ok("mods".to_string()),
            "" => {
                let modded = matches!(software, "Fabric" | "Quilt" | "Forge" | "NeoForge");
                Ok(if modded { "mods" } else { "plugins" }.to_string())
            }
            _ => Err(PanelError::BadRequest(
                "Choose plugins or mods.".to_string(),
            )),
        }
    }

    fn parse_content_kind(raw: &str) -> Result<ContentKind, PanelError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "mods" | "mod" => Ok(ContentKind::Mods),
            "plugins" | "plugin" => Ok(ContentKind::Plugins),
            "datapacks" | "data_packs" | "data-packs" => Ok(ContentKind::DataPacks),
            "resourcepacks" | "resource_packs" | "resource-packs" => Ok(ContentKind::ResourcePacks),
            "modpacks" | "modpack" => Ok(ContentKind::Modpacks),
            "shaders" | "shader" => Ok(ContentKind::Shaders),
            _ => Err(PanelError::BadRequest(
                "Choose mods, plugins, data packs, resource packs, modpacks or shaders."
                    .to_string(),
            )),
        }
    }

    fn parse_content_sort(raw: &str) -> Result<Sort, PanelError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "relevance" => Ok(Sort::Relevance),
            "downloads" => Ok(Sort::Downloads),
            "newest" => Ok(Sort::Newest),
            "updated" => Ok(Sort::Updated),
            _ => Err(PanelError::BadRequest(
                "Choose relevance, downloads, newest or updated as the sort order.".to_string(),
            )),
        }
    }

    fn installable_kinds(software: &str) -> Vec<ContentKind> {
        ContentKind::available_for(software)
            .into_iter()
            .filter(|kind| kind.server_installable())
            .collect()
    }

    /// Categories the browser shows, including client-side modpacks and shaders
    /// so the panel can explain them the same way the desktop app does.
    fn browse_kinds(software: &str) -> Vec<ContentKind> {
        ContentKind::available_for(software)
    }

    fn modrinth_kind(
        server: &ServerConfig,
        raw: Option<&str>,
    ) -> Result<(ContentKind, Vec<ContentKind>), PanelError> {
        let kinds = Self::browse_kinds(&server.software);
        let requested = raw.map(str::trim).filter(|value| !value.is_empty());
        let kind = match requested {
            Some(value) => Self::parse_content_kind(value)?,
            None => {
                let default = ContentKind::default_for(&server.software);
                if kinds.contains(&default) {
                    default
                } else {
                    kinds.first().copied().unwrap_or(ContentKind::DataPacks)
                }
            }
        };
        if !kinds.contains(&kind) {
            return Err(PanelError::BadRequest(format!(
                "{} are not available for {} servers.",
                kind.label(),
                server.software
            )));
        }
        Ok((kind, kinds))
    }

    fn modrinth_install_kind(kind: ContentKind) -> Result<InstallContentKind, PanelError> {
        match kind {
            ContentKind::Mods => Ok(InstallContentKind::Mods),
            ContentKind::Plugins => Ok(InstallContentKind::Plugins),
            ContentKind::DataPacks => Ok(InstallContentKind::DataPacks),
            ContentKind::ResourcePacks => Ok(InstallContentKind::ResourcePacks),
            ContentKind::Modpacks => Ok(InstallContentKind::Modpacks),
            ContentKind::Shaders => Err(PanelError::BadRequest(
                "That content is client-side and cannot be installed on a server.".to_string(),
            )),
        }
    }

    fn modrinth_download_url(url: &str) -> bool {
        let url = url.trim();
        url.starts_with("https://")
            || url.starts_with("http://127.0.0.1:")
            || url.starts_with("http://localhost:")
            || url.starts_with("http://[::1]:")
    }

    /// File that matches this server's loader and Minecraft version, or a clear
    /// fallback label when the project has no exact build.
    fn modrinth_matched_file(
        &self,
        kind: ContentKind,
        software: &str,
        server_version: &str,
        slug: &str,
    ) -> String {
        let loader = kind.default_loader(software).unwrap_or_default();
        let versions = match content_source::project_versions(&self.modrinth_base, slug) {
            Ok(versions) => versions,
            Err(_) => return "No compatible file".to_string(),
        };
        let nearest =
            content_source::nearest_versions_for(kind, &versions, &loader, server_version.trim());
        match nearest.chosen {
            Some(choice)
                if choice.exact
                    && content_source::compatibility_error(
                        kind,
                        software,
                        server_version,
                        &choice.version,
                    )
                    .is_none() =>
            {
                choice.file.filename
            }
            _ => "No compatible file".to_string(),
        }
    }

    fn modrinth_error(context: &str, error: anyhow::Error) -> PanelError {
        PanelError::Unavailable(format!("{context}: {error:#}"))
    }

    /// Searches Modrinth for content that fits the server software and version.
    /// The available category keys are returned with the page so the browser
    /// can show only folders this server can load.
    #[allow(clippy::too_many_arguments)]
    pub fn search_modrinth(
        &self,
        user_id: &str,
        server_id: &str,
        kind_key: Option<&str>,
        query: &str,
        sort_key: &str,
        offset: usize,
    ) -> Result<ModrinthSearchView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, access) = self.server_view(&data, user_id, server_id)?;
        let (kind, kinds) = Self::modrinth_kind(&server, kind_key)?;
        let sort = Self::parse_content_sort(sort_key)?;
        let mut request = SearchRequest::new(kind);
        request.query = query.trim().chars().take(120).collect();
        request.sort = sort;
        request.offset = offset.min(10_000);
        request.limit = 20;
        request.game_version = Some(server.version.trim())
            .filter(|version| !version.is_empty())
            .map(str::to_string);
        request.loader = kind.default_loader(&server.software);
        let page = content_source::search(&self.modrinth_base, &request)
            .map_err(|error| Self::modrinth_error("Could not search Modrinth", error))?;
        let hits = page
            .hits
            .into_iter()
            .map(|hit| {
                let matched_file =
                    self.modrinth_matched_file(kind, &server.software, &server.version, &hit.slug);
                ModrinthHitView {
                    slug: hit.slug,
                    title: hit.title,
                    description: hit.description,
                    author: hit.author,
                    downloads: hit.downloads,
                    icon_url: hit.icon_url,
                    latest_version: hit.latest_version,
                    updated: hit.date_updated,
                    matched_file,
                    categories: hit.categories,
                }
            })
            .collect();
        Ok(ModrinthSearchView {
            kind: kind.key().to_string(),
            kinds: kinds.iter().map(|kind| kind.key().to_string()).collect(),
            query: request.query,
            sort: sort.index().to_string(),
            offset: page.offset,
            limit: page.limit,
            total_hits: page.total_hits,
            server_version: server.version,
            can_control: access.can_control(),
            hits,
        })
    }

    /// Reads the Modrinth versions of one project and keeps the best exact,
    /// older and newer choices for the server's Minecraft version.
    pub fn modrinth_versions(
        &self,
        user_id: &str,
        server_id: &str,
        kind_key: Option<&str>,
        slug: &str,
    ) -> Result<ModrinthVersionsView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let (kind, _kinds) = Self::modrinth_kind(&server, kind_key)?;
        let slug = slug.trim();
        if slug.is_empty() {
            return Err(PanelError::BadRequest(
                "Choose a Modrinth project first.".to_string(),
            ));
        }
        let versions = content_source::project_versions(&self.modrinth_base, slug)
            .map_err(|error| Self::modrinth_error("Could not read Modrinth versions", error))?;
        let project = content_source::project_info(&self.modrinth_base, slug)
            .map_err(|error| Self::modrinth_error("Could not read Modrinth project", error))?;
        let part = content_source::server_part(kind, &project, &versions);
        let server_part = match part {
            content_source::ServerPart::ClientOnly => "client_only",
            content_source::ServerPart::HasServerPart => "has_server_part",
        }
        .to_string();
        let loader = kind.default_loader(&server.software).unwrap_or_default();
        let nearest =
            content_source::nearest_versions_for(kind, &versions, &loader, server.version.trim());
        let mut choices = Vec::new();
        if part == content_source::ServerPart::HasServerPart {
            for choice in [nearest.chosen, nearest.older, nearest.newer]
                .into_iter()
                .flatten()
            {
                if choices
                    .iter()
                    .any(|item: &ModrinthVersionView| item.version_id == choice.version.id)
                {
                    continue;
                }
                let reason = content_source::compatibility_error(
                    kind,
                    &server.software,
                    &server.version,
                    &choice.version,
                );
                let installable = reason.is_none();
                let mut dependencies = Vec::new();
                if installable && matches!(kind, ContentKind::Mods | ContentKind::Plugins) {
                    for dep in content_source::resolve_required(
                        &self.modrinth_base,
                        kind,
                        &choice.version,
                        &server.software,
                        &server.version,
                    ) {
                        let error = dep.error.clone().unwrap_or_default();
                        let (version_id, version_number, game_version, filename, size) =
                            match &dep.choice {
                                Some(dep_choice) => (
                                    dep_choice.version.id.clone(),
                                    dep_choice.version.version_number.clone(),
                                    dep_choice.game_version.clone(),
                                    dep_choice.file.filename.clone(),
                                    dep_choice.file.size,
                                ),
                                None => (
                                    dep.version_id.clone().unwrap_or_default(),
                                    String::new(),
                                    String::new(),
                                    String::new(),
                                    0,
                                ),
                            };
                        dependencies.push(ModrinthDependencyView {
                            project_id: dep.project_id,
                            slug: dep.slug,
                            title: dep.title,
                            version_id,
                            version_number,
                            game_version,
                            filename,
                            size,
                            error,
                        });
                    }
                }
                choices.push(ModrinthVersionView {
                    version_id: choice.version.id.clone(),
                    version_number: choice.version.version_number.clone(),
                    game_version: choice.game_version.clone(),
                    filename: choice.file.filename.clone(),
                    size: choice.file.size,
                    relation: choice.relation.label().to_string(),
                    exact: choice.exact,
                    installable,
                    reason: reason.unwrap_or_default(),
                    dependencies,
                });
            }
        }
        Ok(ModrinthVersionsView {
            slug: slug.to_string(),
            kind: kind.key().to_string(),
            server_version: server.version,
            server_part,
            choices,
        })
    }

    /// Downloads one Modrinth version and installs it into the server folder.
    /// Loader and Minecraft version must match exactly. Before anything is
    /// written an automatic before-install backup is created; required
    /// dependencies are offered and, with `with_dependencies`, installed too.
    #[allow(clippy::too_many_arguments)]
    pub fn install_modrinth(
        &self,
        user_id: &str,
        server_id: &str,
        kind_key: Option<&str>,
        slug: &str,
        version_id: &str,
        overwrite: bool,
        with_dependencies: bool,
    ) -> Result<ModrinthInstallView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let (kind, _kinds) = Self::modrinth_kind(&server, kind_key)?;
        let install_kind = Self::modrinth_install_kind(kind)?;
        let slug = slug.trim();
        let version_id = version_id.trim();
        if slug.is_empty() || version_id.is_empty() {
            return Err(PanelError::BadRequest(
                "Choose a Modrinth project and version first.".to_string(),
            ));
        }
        let project = content_source::project_info(&self.modrinth_base, slug)
            .map_err(|error| Self::modrinth_error("Could not read Modrinth project", error))?;
        let versions = content_source::project_versions(&self.modrinth_base, slug)
            .map_err(|error| Self::modrinth_error("Could not read Modrinth versions", error))?;
        let part = content_source::server_part(kind, &project, &versions);
        if kind == ContentKind::Modpacks && part == content_source::ServerPart::ClientOnly {
            return Err(PanelError::BadRequest(
                "This modpack is client-side and has no server part to install.".to_string(),
            ));
        }
        if kind != ContentKind::Modpacks
            && kind != ContentKind::ResourcePacks
            && project.is_client_only()
        {
            return Err(PanelError::BadRequest(
                "This project is client-side and cannot be installed on a server.".to_string(),
            ));
        }
        let loader = kind.default_loader(&server.software).unwrap_or_default();
        let nearest =
            content_source::nearest_versions_for(kind, &versions, &loader, server.version.trim());
        let choice = [
            nearest.chosen.as_ref(),
            nearest.older.as_ref(),
            nearest.newer.as_ref(),
        ]
        .into_iter()
        .flatten()
        .find(|choice| choice.version.id == version_id)
        .ok_or_else(|| {
            PanelError::BadRequest(
                "That version is not compatible with this server's Minecraft version and loader. No file was installed."
                    .to_string(),
            )
        })?;
        if let Some(reason) = content_source::compatibility_error(
            kind,
            &server.software,
            &server.version,
            &choice.version,
        ) {
            return Err(PanelError::BadRequest(format!(
                "That version is not compatible with this server: {reason} No file was installed."
            )));
        }
        let version = choice.version.clone();
        let file = choice.file.clone();
        let game_version = choice.game_version.clone();
        if !Self::modrinth_download_url(&file.url) {
            return Err(PanelError::BadRequest(
                "Modrinth returned a download address that is not secure.".to_string(),
            ));
        }
        let file_name = content_install::sanitize_install_name(&file.filename)
            .map_err(PanelError::BadRequest)?;
        let required = if matches!(kind, ContentKind::Mods | ContentKind::Plugins) {
            content_source::resolve_required(
                &self.modrinth_base,
                kind,
                &version,
                &server.software,
                &server.version,
            )
        } else {
            Vec::new()
        };
        if with_dependencies {
            if let Some(failed) = required
                .iter()
                .find(|dependency| dependency.choice.is_none())
            {
                let label = if failed.title.trim().is_empty() {
                    failed.slug.as_str()
                } else {
                    failed.title.as_str()
                };
                let reason = failed
                    .error
                    .clone()
                    .unwrap_or_else(|| "no compatible build is available".to_string());
                return Err(PanelError::BadRequest(format!(
                    "Cannot install {slug}: required dependency {label} cannot be installed: {reason} No file was installed."
                )));
            }
        }
        let required_dependencies: Vec<content_install::RequiredDependency> = required
            .iter()
            .map(|dependency| content_install::RequiredDependency {
                project_id: dependency.project_id.clone(),
                version_id: dependency.version_id.clone(),
                slug: dependency.slug.clone(),
                title: dependency.title.clone(),
            })
            .collect();
        let record = |file_name: String| content_install::InstallRecord {
            project_id: project.project_id.clone(),
            slug: project.slug.clone(),
            title: if project.title.trim().is_empty() {
                slug.to_string()
            } else {
                project.title.clone()
            },
            version_id: version.id.clone(),
            version_number: version.version_number.clone(),
            game_version: game_version.clone(),
            loader: version.loaders.join("/"),
            kind: install_kind,
            file_name,
            installed_at_unix: content_install::now_unix(),
            required_dependencies: required_dependencies.clone(),
        };
        let node = self.node_for(&server)?;
        if node.status(&server.id).is_active() {
            return Err(PanelError::Conflict(
                "Stop the server before installing content.".to_string(),
            ));
        }
        let existing_records = self.install_records(server_id);
        let dependencies_to_install: Vec<&content_source::ResolvedDependency> = if with_dependencies
        {
            required
                .iter()
                .filter(|dependency| {
                    dependency.choice.is_some()
                        && !existing_records.iter().any(|record| {
                            record.kind == install_kind
                                && (record.project_id == dependency.project_id
                                    || record.slug.eq_ignore_ascii_case(&dependency.slug))
                        })
                })
                .collect()
        } else {
            Vec::new()
        };
        let properties = Self::read_properties(node.as_ref(), &server);
        let backup_file = node
            .create_backup(BackupCreateRequest {
                server_dir: server.dir.clone(),
                context: ArchiveContext {
                    server_id: server.id.clone(),
                    server_name: server.name.clone(),
                    minecraft_version: server.version.clone(),
                    loader: server.software.clone(),
                },
                level: properties.level_name(),
                world_only: false,
                reason: Reason::BeforeInstall,
            })
            .map_err(|error| {
                PanelError::Unavailable(format!(
                    "Could not write the automatic backup before install: {error}. No file was installed."
                ))
            })?
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !server.is_local_node(&self.nodes.local_node_id()) {
            let result = node
                .install_modrinth(ModrinthInstallRequest {
                    server_dir: server.dir.clone(),
                    kind: install_kind,
                    slug: slug.to_string(),
                    version_id: version_id.to_string(),
                    overwrite,
                    api_base: self.modrinth_base.clone(),
                })
                .map_err(map_remote_install_error)?;
            self.save_install_record(server_id, record(result.file_name.clone()));
            let mut dependencies_installed = Vec::new();
            for dependency in &dependencies_to_install {
                let Some(dep_choice) = dependency.choice.as_ref() else {
                    continue;
                };
                let dep_result = node
                    .install_modrinth(ModrinthInstallRequest {
                        server_dir: server.dir.clone(),
                        kind: install_kind,
                        slug: dependency.slug.clone(),
                        version_id: dep_choice.version.id.clone(),
                        overwrite: false,
                        api_base: self.modrinth_base.clone(),
                    })
                    .map_err(map_remote_install_error)?;
                self.save_install_record(
                    server_id,
                    content_install::InstallRecord {
                        project_id: dependency.project_id.clone(),
                        slug: dependency.slug.clone(),
                        title: dependency.title.clone(),
                        version_id: dep_choice.version.id.clone(),
                        version_number: dep_choice.version.version_number.clone(),
                        game_version: dep_choice.game_version.clone(),
                        loader: dep_choice.version.loaders.join("/"),
                        kind: install_kind,
                        file_name: dep_result.file_name.clone(),
                        installed_at_unix: content_install::now_unix(),
                        required_dependencies: Vec::new(),
                    },
                );
                dependencies_installed.push(format!(
                    "{} {} into {}/{}",
                    dependency.title,
                    dep_result.version_number,
                    dep_result.folder,
                    dep_result.file_name
                ));
            }
            let dep_note = if dependencies_installed.is_empty() {
                String::new()
            } else {
                format!(
                    " with {} required dependencies",
                    dependencies_installed.len()
                )
            };
            self.record_audit(
                &user,
                audit::action::CONTENT_INSTALL,
                &server.name,
                &format!(
                    "Installed {slug} {} into {}/{}{dep_note}",
                    result.version_number, result.folder, result.file_name
                ),
            )?;
            return Ok(ModrinthInstallView {
                installed: result.installed,
                folder: result.folder,
                file_name: result.file_name,
                version_number: result.version_number,
                dependencies_installed,
                backup_file,
            });
        }
        let world = if install_kind == InstallContentKind::DataPacks {
            Self::read_properties(node.as_ref(), &server)
                .level_name()
                .to_string()
        } else {
            String::new()
        };
        let temp = std::env::temp_dir().join(format!(
            "crafthost-panel-content-{}-{}.tmp",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let cancel = AtomicBool::new(false);
        let downloaded = minecraft::download_to_limited_cancellable(
            &file.url,
            &temp,
            Some(content_install::MAX_INSTALL_BYTES),
            &cancel,
            &mut |_fraction, _note| {},
        );
        if let Err(error) = downloaded {
            let _ = fs::remove_file(&temp);
            return Err(PanelError::Unavailable(format!(
                "Could not download {file_name} from Modrinth: {error:#}"
            )));
        }
        if install_kind == InstallContentKind::Modpacks {
            let mut download = |url: &str, target: &Path| {
                if !crate::mrpack::is_allowed_download_url(url) {
                    return Err(
                        "the modpack returned a download address that is not secure".to_string()
                    );
                }
                minecraft::download_to_limited_cancellable(
                    url,
                    target,
                    Some(content_install::MAX_INSTALL_BYTES),
                    &cancel,
                    &mut |_, _| {},
                )
                .map_err(|error| format!("{error:#}"))
            };
            let result = crate::mrpack::install_mrpack(
                &temp,
                &server.dir,
                overwrite,
                &cancel,
                &mut |_fraction, _note| {},
                &mut download,
            );
            let _ = fs::remove_file(&temp);
            result.map_err(PanelError::BadRequest)?;
            self.save_install_record(server_id, record(file_name.clone()));
            self.store
                .update(&mut |data| {
                    data.audit.push(AuditEntry::new(
                        user.username.clone(),
                        user.id.clone(),
                        audit::action::CONTENT_INSTALL,
                        server.name.clone(),
                        format!("Installed server part of {slug} {}", version.version_number),
                    ));
                    Ok(())
                })
                .map_err(PanelError::Internal)?;
            return Ok(ModrinthInstallView {
                installed: format!("server part of {slug} {}", version.version_number),
                folder: "server folder".to_string(),
                file_name,
                version_number: version.version_number,
                dependencies_installed: Vec::new(),
                backup_file,
            });
        }
        let installed = content_install::install_file(
            &temp,
            &server.dir,
            install_kind,
            &world,
            &file_name,
            overwrite,
        );
        let _ = fs::remove_file(&temp);
        let target = installed.map_err(PanelError::BadRequest)?;
        let folder = target
            .parent()
            .and_then(|parent| parent.strip_prefix(&server.dir).ok())
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        self.save_install_record(server_id, record(file_name.clone()));
        let mut dependencies_installed = Vec::new();
        for dependency in &dependencies_to_install {
            let Some(dep_choice) = dependency.choice.as_ref() else {
                continue;
            };
            let dep_name = content_install::sanitize_install_name(&dep_choice.file.filename)
                .map_err(PanelError::BadRequest)?;
            let dep_temp = std::env::temp_dir().join(format!(
                "crafthost-panel-dependency-{}-{}.tmp",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ));
            let downloaded = minecraft::download_to_limited_cancellable(
                &dep_choice.file.url,
                &dep_temp,
                Some(content_install::MAX_INSTALL_BYTES),
                &cancel,
                &mut |_fraction, _note| {},
            );
            if let Err(error) = downloaded {
                let _ = fs::remove_file(&dep_temp);
                return Err(PanelError::Unavailable(format!(
                    "Could not download required dependency {dep_name} from Modrinth: {error:#}"
                )));
            }
            let dep_installed = content_install::install_file(
                &dep_temp,
                &server.dir,
                install_kind,
                &world,
                &dep_name,
                false,
            );
            let _ = fs::remove_file(&dep_temp);
            let dep_target = dep_installed.map_err(PanelError::BadRequest)?;
            let dep_folder = dep_target
                .parent()
                .and_then(|parent| parent.strip_prefix(&server.dir).ok())
                .map(|path| path.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            self.save_install_record(
                server_id,
                content_install::InstallRecord {
                    project_id: dependency.project_id.clone(),
                    slug: dependency.slug.clone(),
                    title: dependency.title.clone(),
                    version_id: dep_choice.version.id.clone(),
                    version_number: dep_choice.version.version_number.clone(),
                    game_version: dep_choice.game_version.clone(),
                    loader: dep_choice.version.loaders.join("/"),
                    kind: install_kind,
                    file_name: dep_name.clone(),
                    installed_at_unix: content_install::now_unix(),
                    required_dependencies: Vec::new(),
                },
            );
            dependencies_installed.push(format!(
                "{} {} into {dep_folder}/{dep_name}",
                dependency.title, dep_choice.version.version_number
            ));
        }
        let dep_note = if dependencies_installed.is_empty() {
            String::new()
        } else {
            format!(
                " with {} required dependencies",
                dependencies_installed.len()
            )
        };
        self.store
            .update(&mut |data| {
                data.audit.push(AuditEntry::new(
                    user.username.clone(),
                    user.id.clone(),
                    audit::action::CONTENT_INSTALL,
                    server.name.clone(),
                    format!(
                        "Installed {slug} {} into {folder}/{file_name}{dep_note}",
                        version.version_number
                    ),
                ));
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        Ok(ModrinthInstallView {
            installed: format!("{} {}", slug, version.version_number),
            folder,
            file_name,
            version_number: version.version_number,
            dependencies_installed,
            backup_file,
        })
    }

    /// Lists plugin or mod jar files with their enabled state.
    pub fn mods(
        &self,
        user_id: &str,
        server_id: &str,
        folder: Option<&str>,
    ) -> Result<ModsView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, access) = self.server_view(&data, user_id, server_id)?;
        let folder = Self::mod_folder(folder, &server.software)?;
        let node = self.node_for(&server)?;
        let root = node
            .list_files(&server.dir, Path::new(""))
            .map_err(map_file_error)?;
        let folder_exists = root
            .iter()
            .any(|entry| entry.kind == EntryKind::Directory && entry.name == folder);
        if !folder_exists {
            return Ok(ModsView {
                folder,
                folder_exists: false,
                can_control: access.can_control(),
                content_kinds: Self::browse_kinds(&server.software)
                    .iter()
                    .map(|kind| kind.key().to_string())
                    .collect(),
                files: Vec::new(),
            });
        }
        let entries = node
            .list_files(&server.dir, Path::new(&folder))
            .map_err(map_file_error)?;
        let records = self.install_records(server_id);
        let record_kind = if folder == "mods" {
            InstallContentKind::Mods
        } else {
            InstallContentKind::Plugins
        };
        let mut files = Vec::new();
        for entry in entries {
            if entry.kind != EntryKind::File {
                continue;
            }
            let lower = entry.name.to_ascii_lowercase();
            let (base_name, disabled) = {
                let bytes = entry.name.as_bytes();
                let strip = bytes.len().saturating_sub(".disabled".len());
                let has_suffix = lower.ends_with(".disabled")
                    && bytes
                        .get(strip..)
                        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(b".disabled"));
                if has_suffix {
                    match entry.name.get(..strip) {
                        Some(base) => (base.to_string(), true),
                        None => (entry.name.clone(), false),
                    }
                } else {
                    (entry.name.clone(), false)
                }
            };
            let lower_base = base_name.to_ascii_lowercase();
            if !(lower_base.ends_with(".jar") || lower_base.ends_with(".zip")) {
                continue;
            }
            let modified = entry
                .modified
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs());
            let record = records.iter().find(|record| {
                record.kind == record_kind
                    && (record.file_name.eq_ignore_ascii_case(&entry.name)
                        || record.file_name.eq_ignore_ascii_case(&base_name))
            });
            let title = record
                .map(|record| record.title.trim())
                .filter(|title| !title.is_empty())
                .unwrap_or(&base_name)
                .to_string();
            let version = record
                .map(|record| record.version_number.trim())
                .filter(|version| !version.is_empty())
                .unwrap_or("Unknown")
                .to_string();
            let source = if record.is_some() {
                "Modrinth".to_string()
            } else {
                "Local file".to_string()
            };
            let update_hint = if record.is_some() {
                "Not checked".to_string()
            } else {
                "Local file".to_string()
            };
            files.push(ModFileView {
                name: entry.name,
                base_name,
                title,
                version,
                source,
                update_hint,
                disabled,
                size: entry.size,
                modified,
            });
        }
        files.sort_by_key(|file| file.base_name.to_lowercase());
        Ok(ModsView {
            folder,
            folder_exists: true,
            can_control: access.can_control(),
            content_kinds: Self::installable_kinds(&server.software)
                .iter()
                .map(|kind| kind.key().to_string())
                .collect(),
            files,
        })
    }

    /// Checks installed Modrinth plugins and mods for a newer compatible build.
    /// A network failure is reported per row so the installed list still works.
    pub fn mod_updates(
        &self,
        user_id: &str,
        server_id: &str,
    ) -> Result<ModUpdatesView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let mut updates = Vec::new();
        for record in self.install_records(server_id) {
            let kind = match record.kind {
                InstallContentKind::Mods => ContentKind::Mods,
                InstallContentKind::Plugins => ContentKind::Plugins,
                _ => continue,
            };
            let loader = kind.default_loader(&server.software).unwrap_or_default();
            let (hint, latest_version, version_id) =
                match content_source::project_versions(&self.modrinth_base, &record.slug) {
                    Ok(versions) => {
                        let nearest = content_source::nearest_versions_for(
                            kind,
                            &versions,
                            &loader,
                            server.version.trim(),
                        );
                        match nearest.chosen {
                            Some(choice)
                                if choice.exact
                                    && content_source::compatibility_error(
                                        kind,
                                        &server.software,
                                        &server.version,
                                        &choice.version,
                                    )
                                    .is_none() =>
                            {
                                if choice.version.id == record.version_id {
                                    (
                                        "Up to date".to_string(),
                                        choice.version.version_number,
                                        String::new(),
                                    )
                                } else {
                                    (
                                        format!(
                                            "Update available: {}",
                                            choice.version.version_number
                                        ),
                                        choice.version.version_number,
                                        choice.version.id,
                                    )
                                }
                            }
                            _ => (
                                "No compatible version found".to_string(),
                                String::new(),
                                String::new(),
                            ),
                        }
                    }
                    Err(_) => (
                        "Update check unavailable".to_string(),
                        String::new(),
                        String::new(),
                    ),
                };
            updates.push(ModUpdateView {
                file_name: record.file_name,
                hint,
                latest_version,
                slug: record.slug,
                version_id,
                kind: kind.key().to_string(),
            });
        }
        Ok(ModUpdatesView { updates })
    }

    /// Enables or disables one plugin/mod by adding or removing `.disabled`.
    pub fn set_mod_enabled(
        &self,
        user_id: &str,
        server_id: &str,
        folder: &str,
        name: &str,
        enabled: bool,
    ) -> Result<ModsView, PanelError> {
        let folder = Self::mod_folder(Some(folder), "")?;
        if name.contains(['/', '\\']) || name == "." || name == ".." {
            return Err(PanelError::BadRequest(
                "That file is not inside the plugin or mod folder.".to_string(),
            ));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        if node.status(&server.id).is_active() {
            return Err(PanelError::Conflict(
                "Stop the server before changing content files.".to_string(),
            ));
        }
        let entries = node
            .list_files(&server.dir, Path::new(&folder))
            .map_err(map_file_error)?;
        if !entries
            .iter()
            .any(|entry| entry.kind == EntryKind::File && entry.name == name)
        {
            return Err(PanelError::NotFound(format!(
                "{name} is no longer in the {folder} folder."
            )));
        }
        let base = name.strip_suffix(".disabled").unwrap_or(name);
        let target = if enabled {
            base.to_string()
        } else {
            format!("{base}.disabled")
        };
        if target == name {
            return self.mods(user_id, server_id, Some(&folder));
        }
        if entries.iter().any(|entry| entry.name == target) {
            return Err(PanelError::Conflict(format!("{target} already exists.")));
        }
        let relative = PathBuf::from(&folder).join(name);
        node.rename_entry(&server.dir, &relative, &target)
            .map_err(map_file_error)?;
        self.record_audit(
            &user,
            audit::action::FILE_RENAME,
            &server.name,
            &format!(
                "{} {} in {folder} from the web panel",
                if enabled { "Enabled" } else { "Disabled" },
                base
            ),
        )?;
        self.mods(user_id, server_id, Some(&folder))
    }

    /// Deletes one plugin/mod file.
    pub fn delete_mod(
        &self,
        user_id: &str,
        server_id: &str,
        folder: &str,
        name: &str,
    ) -> Result<ModsView, PanelError> {
        let folder = Self::mod_folder(Some(folder), "")?;
        if name.contains(['/', '\\']) || name == "." || name == ".." {
            return Err(PanelError::BadRequest(
                "That file is not inside the plugin or mod folder.".to_string(),
            ));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        if node.status(&server.id).is_active() {
            return Err(PanelError::Conflict(
                "Stop the server before changing content files.".to_string(),
            ));
        }
        let entries = node
            .list_files(&server.dir, Path::new(&folder))
            .map_err(map_file_error)?;
        if !entries
            .iter()
            .any(|entry| entry.kind == EntryKind::File && entry.name == name)
        {
            return Err(PanelError::NotFound(format!(
                "{name} is no longer in the {folder} folder."
            )));
        }
        let relative = PathBuf::from(&folder).join(name);
        node.delete_file(&server.dir, &relative)
            .map_err(map_file_error)?;
        self.forget_install_record(server_id, &folder, name);
        self.record_audit(
            &user,
            audit::action::FILE_DELETE,
            &server.name,
            &format!("Deleted {folder}/{name} from the web panel"),
        )?;
        self.mods(user_id, server_id, Some(&folder))
    }

    /// Lists world folders and the active level-name.
    pub fn worlds(&self, user_id: &str, server_id: &str) -> Result<WorldsView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let node = self.node_for(&server)?;
        let properties = Self::read_properties(node.as_ref(), &server);
        let active = properties.level_name();
        let worlds = collect_worlds(node.as_ref(), &server, &active);
        Ok(WorldsView { active, worlds })
    }

    /// Switches level-name to an existing world folder that has level.dat.
    pub fn switch_world(
        &self,
        user_id: &str,
        server_id: &str,
        level_name: &str,
    ) -> Result<WorldsView, PanelError> {
        let level_name = validate_world_name(level_name)?;
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        let mut properties = Self::read_properties(node.as_ref(), &server);
        let worlds = collect_worlds(node.as_ref(), &server, &properties.level_name());
        let Some(world) = worlds.iter().find(|world| world.name == level_name) else {
            return Err(PanelError::NotFound(format!(
                "The world folder {level_name} does not exist."
            )));
        };
        if !world.has_level_data {
            return Err(PanelError::BadRequest(format!(
                "{level_name} has no level.dat and is not a Minecraft world."
            )));
        }
        properties.set("level-name", level_name.clone());
        node.write_properties(&server.dir, &properties)
            .map_err(PanelError::BadRequest)?;
        self.record_audit(
            &user,
            audit::action::CONFIG_CHANGE,
            &server.name,
            &format!("Switched level-name to {level_name} from the web panel"),
        )?;
        self.worlds(user_id, server_id)
    }
}

impl PanelService {
    /// Reads the persisted backup, restart and command schedules for a server.
    pub fn schedules(&self, user_id: &str, server_id: &str) -> Result<ServerSchedules, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (_server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        Ok(data.config.schedules(server_id))
    }

    /// Validates and replaces a server's schedule policy. Timers are owned by
    /// the shared scheduler; this call never invents a next-run time.
    pub fn update_schedules(
        &self,
        user_id: &str,
        server_id: &str,
        mut next: ServerSchedules,
    ) -> Result<ServerSchedules, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_settings(&server, access)?;
        let bad = |message: &str| PanelError::BadRequest(message.to_string());
        if next.backup.interval_minutes > 7 * 24 * 60 {
            return Err(bad("Backup interval cannot be more than 10080 minutes."));
        }
        if let Some(daily) = next.backup.daily {
            if daily.hour > 23 || daily.minute > 59 {
                return Err(bad("Backup time must be a valid hour and minute."));
            }
        }
        if !(1..=1000).contains(&next.backup.retention) {
            return Err(bad("Backup retention must be between 1 and 1000."));
        }
        if next.backup.retention_days > 3650 {
            return Err(bad("Backup retention days cannot be more than 3650."));
        }
        match &next.restart.mode {
            schedule::RestartMode::Off => {}
            schedule::RestartMode::EveryHours { hours } => {
                if *hours == 0 || *hours > 24 * 30 {
                    return Err(bad("Restart interval must be 1 to 720 hours."));
                }
            }
            schedule::RestartMode::Daily { hour, minute } => {
                if *hour > 23 || *minute > 59 {
                    return Err(bad("Restart time must be a valid hour and minute."));
                }
            }
        }
        if next.restart.warn_seconds.len() > 12
            || next
                .restart
                .warn_seconds
                .iter()
                .any(|seconds| *seconds == 0 || *seconds > 86_400)
        {
            return Err(bad(
                "Restart warnings must be 1 to 86400 seconds, at most 12 values.",
            ));
        }
        next.restart
            .warn_seconds
            .sort_by(|left, right| right.cmp(left));
        next.restart.warn_seconds.dedup();
        if next.commands.len() > schedule::MAX_COMMAND_TASKS {
            return Err(bad("A server can have at most 8 scheduled commands."));
        }
        let mut max_id = next.commands.iter().map(|task| task.id).max().unwrap_or(0);
        let mut seen: Vec<u64> = Vec::new();
        for task in &mut next.commands {
            task.command = task.command.trim().to_string();
            if task.command.is_empty()
                || task.command.len() > 1000
                || task.command.chars().any(|c| c.is_control())
            {
                return Err(bad(
                    "Scheduled commands need 1 to 1000 characters without a line break.",
                ));
            }
            match &task.mode {
                schedule::CommandMode::EveryMinutes { minutes } => {
                    if *minutes == 0 || *minutes > 10_080 {
                        return Err(bad("Command interval must be 1 to 10080 minutes."));
                    }
                }
                schedule::CommandMode::Daily { hour, minute } => {
                    if *hour > 23 || *minute > 59 {
                        return Err(bad("Command time must be a valid hour and minute."));
                    }
                }
            }
            if task.id == 0 || seen.contains(&task.id) {
                max_id += 1;
                task.id = max_id;
            }
            seen.push(task.id);
        }
        let previous = data.config.schedules.get(server_id);
        next.backup.next_run = previous.backup.next_run;
        next.backup.last_run = previous.backup.last_run;
        next.restart.next_run = previous.restart.next_run;
        next.restart.warned = previous.restart.warned;
        next.restart.last_run = previous.restart.last_run;
        for task in &mut next.commands {
            if let Some(old) = previous.commands.iter().find(|old| old.id == task.id) {
                task.next_run = old.next_run;
                task.last_run = old.last_run.clone();
            } else {
                task.next_run = None;
                task.last_run = None;
            }
        }
        let mut schedules = data.config.schedules.clone();
        schedules.replace(server_id, next);
        let replacement = schedules.get(server_id);
        self.store
            .update(&mut |data| {
                data.config.schedules = schedules.clone();
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        self.record_audit(
            &user,
            audit::action::CONFIG_CHANGE,
            &server.name,
            "Edited schedules from the web panel",
        )?;
        Ok(replacement)
    }

    /// Lists a server's timed tasks and the short recent-runs result list.
    pub fn tasks(&self, user_id: &str, server_id: &str) -> Result<TasksView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, access) = self.server_view(&data, user_id, server_id)?;
        let running = self
            .node_for(&server)
            .ok()
            .is_some_and(|node| node.status(&server.id) == Status::Running);
        let schedules = data.config.schedules(server_id);
        Ok(TasksView {
            server_id: server.id,
            can_control: access.can_control(),
            can_settings: access.can_settings(),
            running,
            max_tasks: schedule::MAX_TASKS,
            tasks: schedules.tasks,
            recent_runs: schedules.task_runs,
        })
    }

    /// Validates and replaces a server's task list. Timers and history are
    /// owned by the shared scheduler; this call never invents a next run.
    pub fn update_tasks(
        &self,
        user_id: &str,
        server_id: &str,
        update: TasksUpdate,
    ) -> Result<TasksView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_settings(&server, access)?;
        let bad = |message: &str| PanelError::BadRequest(message.to_string());
        if update.tasks.len() > schedule::MAX_TASKS {
            return Err(bad("A server can have at most 20 timed tasks."));
        }
        let mut tasks = update.tasks;
        for task in &mut tasks {
            match &task.schedule {
                schedule::TaskSchedule::EveryMinutes { minutes } => {
                    if *minutes == 0 || *minutes > 10_080 {
                        return Err(bad("Task interval must be 1 to 10080 minutes."));
                    }
                }
                schedule::TaskSchedule::Daily { hour, minute } => {
                    if *hour > 23 || *minute > 59 {
                        return Err(bad("Task time must be a valid hour and minute."));
                    }
                }
            }
            if task.kind == schedule::TaskKind::Command {
                task.command = task.command.trim().to_string();
                if task.command.is_empty()
                    || task.command.len() > 1000
                    || task.command.chars().any(|c| c.is_control())
                {
                    return Err(bad(
                        "A command task needs 1 to 1000 characters without a line break.",
                    ));
                }
            } else {
                task.command.clear();
            }
        }
        let mut next = data.config.schedules(server_id);
        next.tasks = tasks;
        let mut schedules = data.config.schedules.clone();
        schedules.replace(server_id, next);
        let replacement = schedules.get(server_id);
        self.store
            .update(&mut |data| {
                data.config.schedules = schedules.clone();
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        self.record_audit(
            &user,
            audit::action::CONFIG_CHANGE,
            &server.name,
            "Edited tasks from the web panel",
        )?;
        let running = self
            .node_for(&server)
            .ok()
            .is_some_and(|node| node.status(&server.id) == Status::Running);
        Ok(TasksView {
            server_id: server.id,
            can_control: access.can_control(),
            can_settings: access.can_settings(),
            running,
            max_tasks: schedule::MAX_TASKS,
            tasks: replacement.tasks,
            recent_runs: replacement.task_runs,
        })
    }

    /// Runs one task once by hand from the panel after the UI confirmation.
    /// The timer stays unchanged; the result lands in the audit log and the
    /// recent-runs list.
    pub fn run_task_now(
        &self,
        user_id: &str,
        server_id: &str,
        task_id: u64,
    ) -> Result<schedule::TaskRun, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        self.ensure_actions_available(&server)?;
        let task = data
            .config
            .schedules(server_id)
            .tasks
            .into_iter()
            .find(|task| task.id == task_id)
            .ok_or_else(|| PanelError::NotFound("That task no longer exists.".to_string()))?;
        if task.kind == schedule::TaskKind::Command && task.command.trim().is_empty() {
            return Err(PanelError::BadRequest(
                "Enter a command for this task first.".to_string(),
            ));
        }
        let node = self.node_for(&server)?;
        if node.status(&server.id) != Status::Running {
            return Err(PanelError::Conflict(format!(
                "{} is not running. Start it before running a task.",
                server.name
            )));
        }
        let now = schedule::unix_now();
        let (outcome, detail) = self.execute_task(&server, node.as_ref(), &task);
        self.record_task_result(
            &server,
            &task,
            now,
            outcome,
            detail,
            true,
            &user.username,
            &user.id,
        )
    }

    /// Runs a task action on the node and returns the observed outcome.
    fn execute_task(
        &self,
        server: &ServerConfig,
        node: &dyn Node,
        task: &schedule::ScheduledTask,
    ) -> (schedule::RunOutcome, String) {
        match task.kind {
            schedule::TaskKind::Command => {
                let _lock = match self.lock_action(&server.id) {
                    Ok(lock) => lock,
                    Err(error) => {
                        return (
                            schedule::RunOutcome::Aborted,
                            format!("Command skipped: {}", error.message()),
                        )
                    }
                };
                if node.status(&server.id) != Status::Running {
                    return (
                        schedule::RunOutcome::Aborted,
                        "Command skipped: the server is not running".to_string(),
                    );
                }
                let command = task.command.trim().to_string();
                if node.send(&server.id, &command) {
                    (
                        schedule::RunOutcome::Success,
                        format!("Command sent: {command}"),
                    )
                } else {
                    (
                        schedule::RunOutcome::Failed,
                        format!("Not sent: {command} (the server did not accept console input)"),
                    )
                }
            }
            schedule::TaskKind::Restart => {
                let _lock = match self.lock_action(&server.id) {
                    Ok(lock) => lock,
                    Err(error) => {
                        return (
                            schedule::RunOutcome::Aborted,
                            format!("Restart skipped: {}", error.message()),
                        )
                    }
                };
                if node.status(&server.id) != Status::Running {
                    return (
                        schedule::RunOutcome::Aborted,
                        "Restart skipped: the server is not running".to_string(),
                    );
                }
                match self.restart_for_task(server, node) {
                    Ok(()) => (
                        schedule::RunOutcome::Success,
                        "Restart requested; relaunch not observed".to_string(),
                    ),
                    Err(reason) => (schedule::RunOutcome::Failed, reason),
                }
            }
            schedule::TaskKind::Backup => {
                if node.status(&server.id) != Status::Running {
                    return (
                        schedule::RunOutcome::Aborted,
                        "Backup skipped: the server is not running".to_string(),
                    );
                }
                let policy = self
                    .store
                    .load()
                    .map(|data| data.config.schedules(&server.id).backup)
                    .unwrap_or_default();
                let (outcome, detail, _removed) = self.execute_scheduled_backup(
                    server,
                    policy.retention.max(1),
                    policy.retention_days,
                );
                (outcome, detail)
            }
        }
    }

    /// Stops a running server and starts it again with the normal launch
    /// settings. Used only by a timed or manual restart task.
    fn restart_for_task(&self, server: &ServerConfig, node: &dyn Node) -> Result<(), String> {
        match node.stop(&server.id) {
            StopOutcome::Sent | StopOutcome::NotRunning => {}
            StopOutcome::Failed(error) => return Err(format!("Restart failed: {error}")),
        }
        for _ in 0..80 {
            if !node.status(&server.id).is_active() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if node.status(&server.id).is_active() {
            return Err("Restart failed: the server is still stopping".to_string());
        }
        let properties = Self::read_properties(node, server);
        let (java, java_major) = Self::resolve_java(node, server)?;
        let request = StartRequest {
            config: server.clone(),
            java,
            java_major,
            port: properties.port(),
        };
        node.start(request)?;
        self.refresh_content_warnings(server, node);
        Ok(())
    }

    /// Saves one task result in the short history and the audit log.
    #[allow(clippy::too_many_arguments)]
    fn record_task_result(
        &self,
        server: &ServerConfig,
        task: &schedule::ScheduledTask,
        at: i64,
        outcome: schedule::RunOutcome,
        detail: String,
        manual: bool,
        actor: &str,
        actor_id: &str,
    ) -> Result<schedule::TaskRun, PanelError> {
        let label = schedule::task_label(task.kind, &task.command);
        let audit_detail = format!(
            "{label}{}: {} - {detail}",
            if manual { " (manual)" } else { "" },
            outcome.label()
        );
        let entry = AuditEntry::new(
            actor.to_string(),
            actor_id.to_string(),
            audit::action::TASK_RUN,
            server.name.clone(),
            audit_detail,
        );
        let mut recorded = schedule::TaskRun::default();
        self.store
            .update(&mut |data| {
                data.config.schedules.record_task(
                    &server.id,
                    task.id,
                    at,
                    outcome,
                    detail.clone(),
                    manual,
                );
                if matches!(
                    outcome,
                    schedule::RunOutcome::Failed | schedule::RunOutcome::Warning
                ) {
                    let title = if outcome == schedule::RunOutcome::Failed {
                        format!("Task failed: {}", server.name)
                    } else {
                        format!("Task finished with warnings: {}", server.name)
                    };
                    crate::notify::push(
                        &mut data.config,
                        at,
                        crate::notify::NotificationKind::Task,
                        &server.id,
                        &server.name,
                        &title,
                        &format!("{label}: {} - {detail}", outcome.label()),
                        &format!("task-{}-{}-{}", server.id, task.id, at / 60),
                    );
                }
                if let Some(last) = data.config.schedules(&server.id).task_runs.last().cloned() {
                    recorded = last;
                }
                data.audit.push(entry.clone());
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        Ok(recorded)
    }

    /// Detects crashed servers with automatic restart enabled and starts them
    /// again once. The wait mirrors the desktop app; one attempt is made per
    /// crash until the server runs or is stopped cleanly.
    pub fn run_due_restarts(&self, now: i64) -> Result<usize, PanelError> {
        const RESTART_DELAY_SECONDS: i64 = 8;
        type Event = (
            crate::notify::NotificationKind,
            String,
            String,
            String,
            String,
            String,
        );
        let data = self.store.load().map_err(PanelError::Internal)?;
        let mut states = data.auto_restarts.clone();
        let mut events: Vec<Event> = Vec::new();
        let mut audits: Vec<AuditEntry> = Vec::new();
        let mut started = 0usize;

        for server in data.config.servers.iter() {
            if !server.auto_restart {
                states.remove(&server.id);
                continue;
            }
            let Ok(node) = self.node_for(server) else {
                continue;
            };
            if self.nodes.action_unavailable_reason(server).is_some() {
                continue;
            }
            if node.status(&server.id) != Status::StoppedUnexpectedly {
                states.remove(&server.id);
                continue;
            }
            let entry = states.entry(server.id.clone()).or_default();
            if !entry.crash_notified {
                entry.crash_notified = true;
                entry.restart_at = Some(now + RESTART_DELAY_SECONDS);
                events.push((
                    crate::notify::NotificationKind::Crash,
                    server.id.clone(),
                    server.name.clone(),
                    format!("Server crashed: {}", server.name),
                    "The server stopped unexpectedly. Automatic restart is on; Crafthost tries again in a few seconds.".to_string(),
                    format!("crash-{}-{now}", server.id),
                ));
            }
            if entry.attempted {
                continue;
            }
            if entry.restart_at.is_some_and(|at| now < at) {
                continue;
            }
            entry.attempted = true;
            entry.restart_at = None;
            let attempt = (|| -> Result<(), String> {
                let properties = Self::read_properties(node.as_ref(), server);
                let (java, java_major) = Self::resolve_java(node.as_ref(), server)?;
                node.start(StartRequest {
                    config: server.clone(),
                    java,
                    java_major,
                    port: properties.port(),
                })?;
                self.refresh_content_warnings(server, node.as_ref());
                Ok(())
            })();
            match attempt {
                Ok(()) => {
                    started += 1;
                    events.push((
                        crate::notify::NotificationKind::Restart,
                        server.id.clone(),
                        server.name.clone(),
                        format!("Server restarted automatically: {}", server.name),
                        "The crash was detected and the server was started again.".to_string(),
                        format!("auto-restart-{}-{now}", server.id),
                    ));
                    audits.push(AuditEntry::new(
                        "Auto-restart".to_string(),
                        "system".to_string(),
                        audit::action::SERVER_START,
                        server.name.clone(),
                        "Started automatically after a crash".to_string(),
                    ));
                }
                Err(reason) => {
                    events.push((
                        crate::notify::NotificationKind::Crash,
                        server.id.clone(),
                        server.name.clone(),
                        format!("Automatic restart failed: {}", server.name),
                        format!(
                            "The server stopped unexpectedly and could not be started again: {reason}"
                        ),
                        format!("restart-failed-{}-{now}", server.id),
                    ));
                }
            }
        }

        if states != data.auto_restarts || !events.is_empty() || !audits.is_empty() {
            self.store
                .update(&mut |data| {
                    data.auto_restarts = states.clone();
                    for (kind, id, name, title, detail, key) in events.clone() {
                        crate::notify::push(
                            &mut data.config,
                            now,
                            kind,
                            &id,
                            &name,
                            &title,
                            &detail,
                            &key,
                        );
                    }
                    data.audit.extend(audits.clone());
                    Ok(())
                })
                .map_err(PanelError::Internal)?;
        }
        Ok(started)
    }

    /// Runs due tasks from the unified task list while the panel is open.
    /// Command, restart and backup tasks all execute here and record their
    /// result in the audit log and recent-runs list. Returns the number of due
    /// tasks that were executed.
    pub fn run_due_tasks(&self, now: i64) -> Result<usize, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let mut statuses = Vec::new();
        for server in &data.config.servers {
            let running = self
                .node_for(server)
                .ok()
                .is_some_and(|node| node.status(&server.id) == Status::Running);
            statuses.push((server.id.clone(), running));
        }
        let mut schedules = data.config.schedules.clone();
        let tick = schedules.advance_tasks(now, &statuses);
        if tick.changed {
            self.store
                .update(&mut |data| {
                    data.config.schedules = schedules.clone();
                    Ok(())
                })
                .map_err(PanelError::Internal)?;
        }
        let mut count = 0;
        for action in tick.actions {
            let schedule::ScheduleAction::Task {
                server_id,
                task_id,
                kind,
                ..
            } = action
            else {
                continue;
            };
            let Ok(data) = self.store.load() else {
                continue;
            };
            let Some(server) = data.config.find(&server_id).cloned() else {
                continue;
            };
            let Some(task) = data
                .config
                .schedules(&server_id)
                .tasks
                .into_iter()
                .find(|task| task.id == task_id)
            else {
                continue;
            };
            let node = match self.node_for(&server) {
                Ok(node) => node,
                Err(error) => {
                    let _ = self.record_task_result(
                        &server,
                        &task,
                        now,
                        schedule::RunOutcome::Failed,
                        format!("Task failed: {}", error.message()),
                        false,
                        "Scheduler",
                        "system",
                    );
                    count += 1;
                    continue;
                }
            };
            let (outcome, detail) = if task.kind == kind {
                self.execute_task(&server, node.as_ref(), &task)
            } else {
                (
                    schedule::RunOutcome::Aborted,
                    "Task skipped: the task changed while it was due".to_string(),
                )
            };
            let _ = self.record_task_result(
                &server,
                &task,
                now,
                outcome,
                detail,
                false,
                "Scheduler",
                "system",
            );
            count += 1;
        }
        Ok(count)
    }

    /// Reports the local server address and performs a read-only status ping
    /// for local-node servers. It never starts a game client.
    pub fn join_info(&self, user_id: &str, server_id: &str) -> Result<JoinView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let node = self.node_for(&server)?;
        let properties = Self::read_properties(node.as_ref(), &server);
        let port = properties.port();
        let local = server.node_id.trim().is_empty()
            || server.node_id.trim() == crate::node::LOCAL_NODE_ID
            || server.node_id.trim() == self.nodes.local_node_id();
        if !local {
            // A remote server listens on its node machine, not on this
            // computer. Name that node's address when it is known; the status
            // ping still runs only from this computer to a local server.
            let node_address = data
                .nodes
                .iter()
                .find(|record| record.id == server.node_id.trim())
                .map(|record| record.address.trim().to_string())
                .unwrap_or_default();
            let host = node_address
                .strip_prefix("https://")
                .or_else(|| node_address.strip_prefix("http://"))
                .unwrap_or(&node_address);
            let host = host.split('/').next().unwrap_or("");
            return Ok(JoinView {
                address: crate::join::address_for(host, port).unwrap_or_default(),
                local: false,
                reachable: false,
                error: Some("The status check runs only for servers on the local node. Use this server's public address or tunnel for remote nodes.".to_string()),
                motd: None,
                version: None,
                protocol: None,
                players_online: None,
                players_max: None,
                latency_ms: None,
                lan_address: None,
                port,
            });
        }
        // A server bound to one interface is reached on that address, like the
        // desktop Test join tab. Wildcard binds use loopback on this computer.
        let bound = properties.get_or("server-ip", "");
        let host = match bound.trim() {
            "" | "0.0.0.0" | "::" => "127.0.0.1",
            host => host,
        };
        let address = crate::join::address_for(host, port).unwrap_or_default();
        let lan_address =
            crate::join::lan_address().and_then(|lan| crate::join::address_for(&lan, port));
        let running = node.status(&server.id).is_active();
        if !running {
            return Ok(JoinView {
                address,
                local: true,
                reachable: false,
                error: Some(format!(
                    "{} is not running. Start the server, then check its status.",
                    server.name
                )),
                motd: None,
                version: None,
                protocol: None,
                players_online: None,
                players_max: None,
                latency_ms: None,
                lan_address,
                port,
            });
        }
        match crate::status::check(&address) {
            Ok(status) => Ok(JoinView {
                address,
                local: true,
                reachable: true,
                error: None,
                motd: Some(status.motd),
                version: status.version_name,
                protocol: status.protocol,
                players_online: status.players_online,
                players_max: status.players_max,
                latency_ms: Some(status.latency_ms),
                lan_address,
                port,
            }),
            Err(error) => Ok(JoinView {
                address,
                local: true,
                reachable: false,
                error: Some(error.to_string()),
                motd: None,
                version: None,
                protocol: None,
                players_online: None,
                players_max: None,
                latency_ms: None,
                lan_address,
                port,
            }),
        }
    }
}

fn valid_backup_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.contains(['/', '\\', ':', '\0'])
        && name != "."
        && name != ".."
        && name.ends_with(".zip")
}

fn eula_text_accepted(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim();
        line.starts_with("eula=") && line.ends_with("true")
    })
}

fn accept_eula_text(existing: &str) -> String {
    let mut found = false;
    let mut out = String::new();
    for line in existing.lines() {
        if line.trim_start().starts_with("eula=") {
            out.push_str("eula=true\n");
            found = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !found {
        if out.is_empty() {
            out.push_str(
                "# eula.txt - by setting eula=true you agree to https://aka.ms/MinecraftEULA\n",
            );
        }
        out.push_str("eula=true\n");
    }
    out
}

fn canonical_dir(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn same_folder(one: &Path, other: &Path) -> bool {
    canonical_dir(one) == canonical_dir(other)
}

fn map_remote_delete_error(error: String) -> PanelError {
    if error.contains("refusing") || error.contains("not a folder") || error.contains("no folder") {
        PanelError::BadRequest(error)
    } else {
        PanelError::Unavailable(error)
    }
}

fn map_remote_install_error(error: String) -> PanelError {
    if error.contains("Choose a Modrinth")
        || error.contains("no longer listed")
        || error.contains("no downloadable file")
        || error.contains("client-side")
        || error.contains("already exists")
        || error.contains("not the right archive")
        || error.contains("larger than")
        || error.contains("not a valid JAR")
        || error.contains("not a file")
    {
        PanelError::BadRequest(error)
    } else {
        PanelError::Unavailable(error)
    }
}

/// Refuse a hard delete that would remove Crafthost's own data or a root.
fn validate_delete_target(dir: &Path) -> Result<(), PanelError> {
    if dir.as_os_str().is_empty() {
        return Err(PanelError::BadRequest(
            "The server has no folder configured, so nothing was deleted.".to_string(),
        ));
    }
    if !dir.exists() {
        return Ok(());
    }
    if !dir.is_dir() {
        return Err(PanelError::BadRequest(format!(
            "{} is not a folder, so it was not deleted.",
            dir.display()
        )));
    }
    let target = canonical_dir(dir);
    let data = canonical_dir(&crate::model::data_dir());
    if target.parent().is_none() {
        return Err(PanelError::BadRequest(format!(
            "Refusing to delete the filesystem root {}.",
            dir.display()
        )));
    }
    if target == data || data.starts_with(&target) {
        return Err(PanelError::BadRequest(format!(
            "Refusing to delete {} because it contains Crafthost's settings and runtime cache.",
            dir.display()
        )));
    }
    if std::env::current_dir()
        .ok()
        .is_some_and(|current| canonical_dir(&current) == target)
    {
        return Err(PanelError::BadRequest(format!(
            "Refusing to delete the current working folder {}.",
            dir.display()
        )));
    }
    Ok(())
}

fn remove_path_if_present(path: &Path) -> Result<(), PanelError> {
    if !path.exists() {
        return Ok(());
    }
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        PanelError::Unavailable(format!("Could not inspect {}: {error}", path.display()))
    })?;
    if metadata.file_type().is_symlink() {
        return Err(PanelError::BadRequest(format!(
            "Refusing to follow the link at {} while deleting.",
            path.display()
        )));
    }
    let removed = if metadata.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    removed.map_err(|error| {
        PanelError::Unavailable(format!("Could not delete {}: {error}", path.display()))
    })?;
    if path.exists() {
        return Err(PanelError::Unavailable(format!(
            "{} is still present after deletion.",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_relative_path_accepts_normal_nested_names() {
        assert_eq!(safe_relative_path("").unwrap(), PathBuf::new());
        assert_eq!(
            safe_relative_path("plugins/config.yml").unwrap(),
            PathBuf::from("plugins").join("config.yml")
        );
        assert_eq!(
            safe_relative_path("world/region").unwrap(),
            PathBuf::from("world").join("region")
        );
    }

    #[test]
    fn safe_relative_path_rejects_traversal_and_absolute_paths() {
        for bad in [
            "..",
            "../secret.txt",
            "plugins/../../secret.txt",
            "a/./b",
            "/etc/passwd",
            "C:/Windows/win.ini",
            "C:\\Windows\\win.ini",
            "..\\secret.txt",
            "a//b",
            "a/",
            "null\0byte",
        ] {
            let error = safe_relative_path(bad).unwrap_err();
            assert_eq!(error.status(), 400, "{bad}");
        }
    }

    use crate::model::AppConfig;
    use crate::users::{hash_password, Role, ServerShare, ShareLevel, UserAccount};

    struct ParityScratch(PathBuf);

    impl ParityScratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "crafthost-panel-parity-{name}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for ParityScratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn parity_fixture(name: &str) -> (ParityScratch, PanelService, Arc<MemoryPanelStore>) {
        let root = ParityScratch::new(name);
        let server_dir = root.path().join("server");
        for folder in ["world", "world_two", "plugins"] {
            std::fs::create_dir_all(server_dir.join(folder)).unwrap();
        }
        std::fs::write(server_dir.join("world").join("level.dat"), b"world").unwrap();
        std::fs::write(server_dir.join("world_two").join("level.dat"), b"world2").unwrap();
        std::fs::write(server_dir.join("plugins").join("sample.jar"), b"jar").unwrap();
        std::fs::write(server_dir.join("server.jar"), b"jar").unwrap();
        std::fs::write(
            server_dir.join("server.properties"),
            "server-port=25570\nlevel-name=world\nmotd=Hello\nmax-players=20\ndifficulty=normal\ngamemode=survival\nonline-mode=true\npvp=true\nwhite-list=false\nallow-flight=false\nview-distance=10\nsimulation-distance=10\n",
        )
        .unwrap();
        let hash = hash_password("secret-pass").unwrap();
        let owner = UserAccount {
            id: "u-owner".to_string(),
            username: "owner".to_string(),
            role: Role::Owner,
            password_hash: hash.clone(),
            created_at: 1,
            disabled: false,
            totp_secret: String::new(),
            must_change_password: false,
            recovery_code_hashes: Vec::new(),
        };
        let viewer = UserAccount {
            id: "u-viewer".to_string(),
            username: "viewer".to_string(),
            role: Role::User,
            password_hash: hash,
            created_at: 1,
            disabled: false,
            totp_secret: String::new(),
            must_change_password: false,
            recovery_code_hashes: Vec::new(),
        };
        let mut server = ServerConfig::new("Survival", server_dir);
        server.id = "s1".to_string();
        server.owner = owner.id.clone();
        server.software = "Paper".to_string();
        server.version = "1.21.4".to_string();
        server.jar = "server.jar".to_string();
        let data = PanelData {
            users: vec![owner, viewer],
            config: AppConfig {
                servers: vec![server],
                shares: vec![ServerShare {
                    server_id: "s1".to_string(),
                    user_id: "u-viewer".to_string(),
                    access: ShareLevel::View,
                }],
                ..Default::default()
            },
            ..Default::default()
        };
        let store = Arc::new(MemoryPanelStore::new(data));
        let ctx = egui::Context::default();
        let node: Arc<dyn Node> = Arc::new(crate::node::LocalNode::new(
            &ctx,
            crate::node::NodeIdentity::local_default(),
            root.path().join("state"),
        ));
        let service = PanelService::new(store.clone(), Arc::new(LocalNodes::new(node)));
        (root, service, store)
    }

    struct RemoteTestNodes {
        node: Arc<dyn Node>,
    }

    impl ServerNodes for RemoteTestNodes {
        fn node_for(&self, _server: &ServerConfig) -> Result<Arc<dyn Node>, String> {
            Ok(Arc::clone(&self.node))
        }

        fn node_for_id(&self, _node_id: &str) -> Result<Arc<dyn Node>, String> {
            Ok(Arc::clone(&self.node))
        }

        fn local_node_id(&self) -> String {
            "local".to_string()
        }
    }

    struct RemoteModrinthStub {
        base: String,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl RemoteModrinthStub {
        fn start() -> Self {
            use std::io::{Read, Write};
            let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            let jar = b"PK\x03\x04panel-remote-plugin".to_vec();
            let version_body = format!(
                r#"[{{"id":"ver-1","name":"Release 1.0","version_number":"1.0","version_type":"release","game_versions":["1.21.4"],"loaders":["paper"],"date_published":"2026-01-01T00:00:00Z","environment":"server_only","files":[{{"url":"http://127.0.0.1:{port}/files/remote-plugin.jar","filename":"remote-plugin.jar","primary":true,"size":{}}}]}}]"#,
                jar.len()
            );
            let handle = std::thread::spawn(move || {
                for _ in 0..4 {
                    let (mut stream, _) = listener.accept().unwrap();
                    stream
                        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                        .unwrap();
                    let mut request = Vec::new();
                    let mut buffer = [0u8; 4096];
                    loop {
                        let read = stream.read(&mut buffer).unwrap_or(0);
                        if read == 0 {
                            break;
                        }
                        request.extend_from_slice(&buffer[..read]);
                        if request.windows(4).any(|window| window == b"\r\n\r\n") {
                            break;
                        }
                    }
                    let path = String::from_utf8_lossy(&request)
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("")
                        .to_string();
                    let (content, content_type) = if path
                        .starts_with("/project/test-plugin/version")
                    {
                        (version_body.as_bytes().to_vec(), "application/json")
                    } else if path.starts_with("/project/test-plugin") {
                        (
                                br#"{"id":"p1","slug":"test-plugin","title":"Test Plugin","server_side":"required","project_type":"plugin"}"#.to_vec(),
                                "application/json",
                            )
                    } else if path == "/files/remote-plugin.jar" {
                        (jar.clone(), "application/java-archive")
                    } else {
                        (b"{}".to_vec(), "application/json")
                    };
                    let head = format!(
                        "HTTP/1.1 200 Stub\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        content.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&content);
                    let _ = stream.flush();
                }
            });
            Self {
                base: format!("http://127.0.0.1:{port}"),
                handle: Some(handle),
            }
        }
    }

    #[test]
    fn remote_modrinth_install_and_hard_delete_run_on_the_node() {
        use crate::node::LocalNode;
        let root = ParityScratch::new("remote-node");
        let node_dir = root.path().join("node");
        let server_dir = node_dir.join("servers").join("remote");
        std::fs::create_dir_all(&server_dir).unwrap();
        std::fs::write(server_dir.join("server.properties"), "level-name=world\n").unwrap();
        std::fs::write(server_dir.join("server.jar"), b"jar").unwrap();
        let hash = hash_password("secret-pass").unwrap();
        let owner = UserAccount {
            id: "u-owner".to_string(),
            username: "owner".to_string(),
            role: Role::Owner,
            password_hash: hash,
            created_at: 1,
            disabled: false,
            totp_secret: String::new(),
            must_change_password: false,
            recovery_code_hashes: Vec::new(),
        };
        let mut server = ServerConfig::new("Remote", server_dir.clone());
        server.id = "s1".to_string();
        server.owner = owner.id.clone();
        server.node_id = "node-1".to_string();
        server.software = "Paper".to_string();
        server.version = "1.21.4".to_string();
        let data = PanelData {
            users: vec![owner],
            config: AppConfig {
                servers: vec![server],
                ..Default::default()
            },
            ..Default::default()
        };
        let store = Arc::new(MemoryPanelStore::new(data));
        let local = Arc::new(LocalNode::with_data_root(
            &egui::Context::default(),
            crate::node::NodeIdentity::local_default(),
            node_dir.clone(),
            node_dir.clone(),
        ));
        let mut stub = RemoteModrinthStub::start();
        let service = PanelService::new(store.clone(), Arc::new(RemoteTestNodes { node: local }))
            .with_modrinth_base(stub.base.clone());
        let installed = service
            .install_modrinth(
                "u-owner",
                "s1",
                Some("plugins"),
                "test-plugin",
                "ver-1",
                false,
                false,
            )
            .unwrap();
        assert_eq!(installed.folder, "plugins");
        assert_eq!(installed.file_name, "remote-plugin.jar");
        assert!(server_dir
            .join("plugins")
            .join("remote-plugin.jar")
            .is_file());
        stub.handle.take().unwrap().join().unwrap();
        service.delete_server("u-owner", "s1", false).unwrap();
        assert!(!server_dir.exists());
        assert!(store.snapshot().config.find("s1").is_none());
        assert!(store
            .snapshot()
            .audit
            .iter()
            .any(|entry| entry.action == audit::action::SERVER_DELETE));
    }

    #[test]
    fn overview_and_properties_enforce_control_access() {
        let (root, service, _store) = parity_fixture("overview");
        let overview = service.server_overview("u-viewer", "s1").unwrap();
        assert_eq!(overview.port, 25570);
        assert_eq!(overview.motd, "Hello");
        assert_eq!(overview.worlds.len(), 2);
        assert!(overview
            .worlds
            .iter()
            .any(|world| world.name == "world" && world.active));
        assert_eq!(overview.access, "viewer");
        assert!(!overview.can_control);
        let read = service.properties("u-viewer", "s1").unwrap();
        assert_eq!(read.max_players, 20);
        let forbidden = service
            .update_properties(
                "u-viewer",
                "s1",
                PropertiesUpdate {
                    motd: Some("Nope".to_string()),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert_eq!(forbidden.status(), 403);
        let updated = service
            .update_properties(
                "u-owner",
                "s1",
                PropertiesUpdate {
                    motd: Some("New MOTD".to_string()),
                    max_players: Some(30),
                    white_list: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(updated.motd, "New MOTD");
        assert_eq!(updated.max_players, 30);
        assert!(updated.white_list);
        let text =
            std::fs::read_to_string(root.path().join("server").join("server.properties")).unwrap();
        assert!(text.contains("motd=New MOTD"));
        assert!(text.contains("max-players=30"));
        assert!(text.contains("white-list=true"));
        let bad = service
            .update_properties(
                "u-owner",
                "s1",
                PropertiesUpdate {
                    port: Some(0),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert_eq!(bad.status(), 400);
    }

    #[test]
    fn disk_full_file_errors_explain_how_to_recover() {
        let error = map_file_error(
            "Could not write the upload for world.zip: There is not enough space on the disk. (os error 112)"
                .to_string(),
        );
        assert_eq!(error.status(), 400);
        assert!(
            error
                .message()
                .ends_with("The storage is full. Free some space and try again."),
            "missing disk hint in: {}",
            error.message()
        );
    }

    #[test]
    fn file_operations_are_checked_and_audited() {
        let (root, service, store) = parity_fixture("files");
        let server_dir = root.path().join("server");
        let created = service
            .create_folder("u-owner", "s1", "", "configs")
            .unwrap();
        assert_eq!(created, "configs");
        assert!(server_dir.join("configs").is_dir());
        let renamed = service
            .rename_entry("u-owner", "s1", "configs", "settings")
            .unwrap();
        assert_eq!(renamed, "settings");
        assert!(server_dir.join("settings").is_dir());
        std::fs::write(server_dir.join("temp.txt"), b"temp").unwrap();
        service
            .delete_entry("u-owner", "s1", "temp.txt", None)
            .unwrap();
        assert!(!server_dir.join("temp.txt").exists());
        let forbidden = service
            .create_folder("u-viewer", "s1", "", "nope")
            .unwrap_err();
        assert_eq!(forbidden.status(), 403);
        let traversal = service
            .rename_entry("u-owner", "s1", "../escape", "nope")
            .unwrap_err();
        assert_eq!(traversal.status(), 400);
        let audit = store.snapshot().audit;
        assert!(audit
            .iter()
            .any(|entry| entry.action == audit::action::FILE_RENAME));
        assert!(audit
            .iter()
            .any(|entry| entry.action == audit::action::FILE_DELETE));
    }

    #[test]
    fn file_manager_rights_extraction_and_audit_are_enforced() {
        use crate::users::{ServerMember, ServerRole};
        use base64::Engine as _;
        use std::io::Write as _;

        let (root, service, store) = parity_fixture("file-rights");
        let server_dir = root.path().join("server");
        std::fs::write(server_dir.join("plugins/config.yml"), "motd: Hello\n").unwrap();
        let hash = hash_password("secret-pass").unwrap();
        store
            .update(&mut |data| {
                for username in ["operator", "admin"] {
                    data.users.push(UserAccount {
                        id: format!("u-{username}"),
                        username: username.to_string(),
                        role: Role::User,
                        password_hash: hash.clone(),
                        created_at: 1,
                        disabled: false,
                        totp_secret: String::new(),
                        must_change_password: false,
                        recovery_code_hashes: Vec::new(),
                    });
                }
                for (user_id, role) in [
                    ("u-operator", ServerRole::Operator),
                    ("u-admin", ServerRole::Admin),
                ] {
                    data.config.members.push(ServerMember {
                        server_id: "s1".to_string(),
                        user_id: user_id.to_string(),
                        role,
                        added_at: 0,
                        added_by: "test".to_string(),
                    });
                }
                Ok(())
            })
            .unwrap();

        let zip_path = server_dir.join("pack.zip");
        {
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
            for (name, data) in [
                ("config.yml", b"motd: Hi\n".as_slice()),
                ("mods/example.jar", b"jar".as_slice()),
            ] {
                writer
                    .start_file(name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                writer.write_all(data).unwrap();
            }
            writer.finish().unwrap();
        }
        std::fs::write(server_dir.join("broken.zip"), b"not a zip").unwrap();

        // Viewer may read and download but cannot change files.
        assert_eq!(
            service
                .read_file("u-viewer", "s1", "plugins/config.yml")
                .unwrap()
                .text,
            "motd: Hello\n"
        );
        assert_eq!(
            service
                .write_file(
                    "u-viewer",
                    "s1",
                    "plugins/config.yml",
                    "motd: Hello\n",
                    "hacked",
                    None
                )
                .unwrap_err()
                .status(),
            403
        );
        assert_eq!(
            service
                .create_folder("u-viewer", "s1", "", "nope")
                .unwrap_err()
                .status(),
            403
        );
        assert_eq!(
            service
                .extract_zip("u-viewer", "s1", "pack.zip", "viewer-out")
                .unwrap_err()
                .status(),
            403
        );
        assert_eq!(
            service
                .delete_entry("u-viewer", "s1", "plugins/config.yml", None)
                .unwrap_err()
                .status(),
            403
        );

        // Operator may change, upload, rename, create folders and extract.
        service
            .write_file(
                "u-operator",
                "s1",
                "plugins/config.yml",
                "motd: Hello\n",
                "motd: Changed\n",
                None,
            )
            .unwrap();
        service
            .upload_file(
                "u-operator",
                "s1",
                "plugins/new.txt",
                "0123456789abcdef",
                0,
                5,
                &base64::engine::general_purpose::STANDARD.encode(b"hello"),
                true,
            )
            .unwrap();
        assert_eq!(
            service
                .create_folder("u-operator", "s1", "", "configs")
                .unwrap(),
            "configs"
        );
        assert_eq!(
            service
                .rename_entry("u-operator", "s1", "configs", "settings")
                .unwrap(),
            "settings"
        );
        let extracted = service
            .extract_zip("u-operator", "s1", "pack.zip", "extracted")
            .unwrap();
        assert_eq!(extracted.path, "extracted");
        assert_eq!(extracted.entries, 2);
        assert_eq!(
            std::fs::read(server_dir.join("extracted/config.yml")).unwrap(),
            b"motd: Hi\n"
        );
        let delete_error = service
            .delete_entry("u-operator", "s1", "extracted", None)
            .unwrap_err();
        assert_eq!(delete_error.status(), 403);
        assert!(
            delete_error
                .message()
                .contains("does not allow deleting files"),
            "{}",
            delete_error.message()
        );
        assert!(server_dir.join("extracted").is_dir());
        let broken = service
            .extract_zip("u-operator", "s1", "broken.zip", "broken-out")
            .unwrap_err();
        assert_eq!(broken.status(), 400);
        assert!(
            broken.message().contains("damaged or not a ZIP file"),
            "{}",
            broken.message()
        );

        // Admin may delete files and whole folders recursively.
        service
            .delete_entry("u-admin", "s1", "extracted", None)
            .unwrap();
        assert!(!server_dir.join("extracted").exists());
        service
            .delete_entry("u-admin", "s1", "plugins/new.txt", None)
            .unwrap();
        assert!(!server_dir.join("plugins/new.txt").exists());

        std::fs::create_dir_all(server_dir.join("old/region")).unwrap();
        std::fs::write(server_dir.join("old/region/r.mca"), b"r").unwrap();
        service.delete_entry("u-owner", "s1", "old", None).unwrap();
        assert!(!server_dir.join("old").exists());

        let audit = store.snapshot().audit;
        for action in [
            audit::action::FILE_EDIT,
            audit::action::FILE_UPLOAD,
            audit::action::FILE_MKDIR,
            audit::action::FILE_RENAME,
            audit::action::FILE_EXTRACT,
            audit::action::FILE_DELETE,
        ] {
            assert!(
                audit.iter().any(|entry| entry.action == action),
                "missing audit action {action}"
            );
        }
        let server_text = server_dir.to_string_lossy().to_string();
        for entry in audit
            .iter()
            .filter(|entry| entry.action.starts_with("file_"))
        {
            assert!(
                !entry.detail.contains(&server_text),
                "audit detail leaks absolute path: {}",
                entry.detail
            );
        }
        assert!(audit
            .iter()
            .any(|entry| entry.action == audit::action::FILE_EXTRACT
                && entry.detail.contains("pack.zip")
                && entry.detail.contains("extracted")));
    }

    #[test]
    fn player_lists_validate_names_and_keep_minecraft_format() {
        let (root, service, _store) = parity_fixture("players");
        let server_dir = root.path().join("server");
        let view = service
            .update_player_list("u-owner", "s1", "whitelist", "add", "Alex", "", None)
            .unwrap();
        assert_eq!(view.whitelist.len(), 1);
        assert_eq!(view.whitelist[0]["name"], "Alex");
        assert!(view.whitelist[0]["uuid"].as_str().unwrap().len() == 36);
        let duplicate = service
            .update_player_list("u-owner", "s1", "whitelist", "add", "alex", "", None)
            .unwrap_err();
        assert_eq!(duplicate.status(), 409);
        let ops = service
            .update_player_list("u-owner", "s1", "ops", "add", "Alex", "", Some(3))
            .unwrap();
        assert_eq!(ops.ops.len(), 1);
        assert_eq!(ops.ops[0]["level"], 3);
        let banned = service
            .update_player_list(
                "u-owner",
                "s1",
                "banned-players",
                "add",
                "Griefer",
                "Griefing",
                None,
            )
            .unwrap();
        assert_eq!(banned.banned_players.len(), 1);
        assert_eq!(banned.banned_players[0]["reason"], "Griefing");
        let ips = service
            .update_player_list(
                "u-owner",
                "s1",
                "banned-ips",
                "add",
                "203.0.113.7",
                "Spam",
                None,
            )
            .unwrap();
        assert_eq!(ips.banned_ips.len(), 1);
        assert_eq!(ips.banned_ips[0]["ip"], "203.0.113.7");
        assert!(server_dir.join("whitelist.json").is_file());
        assert!(server_dir.join("banned-ips.json").is_file());
        let bad_ip = service
            .update_player_list("u-owner", "s1", "banned-ips", "add", "not-an-ip", "", None)
            .unwrap_err();
        assert_eq!(bad_ip.status(), 400);
        let bad_name = service
            .update_player_list("u-owner", "s1", "whitelist", "add", "bad name!", "", None)
            .unwrap_err();
        assert_eq!(bad_name.status(), 400);
        let forbidden = service
            .update_player_list("u-viewer", "s1", "whitelist", "remove", "Alex", "", None)
            .unwrap_err();
        assert_eq!(forbidden.status(), 403);
        let removed = service
            .update_player_list("u-owner", "s1", "whitelist", "remove", "Alex", "", None)
            .unwrap();
        assert!(removed.whitelist.is_empty());
    }

    #[test]
    fn mods_worlds_startup_schedules_and_join_work() {
        let (root, service, _store) = parity_fixture("features");
        let server_dir = root.path().join("server");
        let mods = service.mods("u-viewer", "s1", None).unwrap();
        assert_eq!(mods.folder, "plugins");
        assert_eq!(mods.files.len(), 1);
        assert_eq!(mods.files[0].base_name, "sample.jar");
        assert!(!mods.can_control);
        let forbidden = service
            .set_mod_enabled("u-viewer", "s1", "plugins", "sample.jar", false)
            .unwrap_err();
        assert_eq!(forbidden.status(), 403);
        let disabled = service
            .set_mod_enabled("u-owner", "s1", "plugins", "sample.jar", false)
            .unwrap();
        assert!(disabled.files[0].disabled);
        assert!(server_dir
            .join("plugins")
            .join("sample.jar.disabled")
            .is_file());
        let enabled = service
            .set_mod_enabled("u-owner", "s1", "plugins", "sample.jar.disabled", true)
            .unwrap();
        assert!(!enabled.files[0].disabled);

        let unicode_name = format!("{}.jar.disabled", "İ".repeat(10));
        fs::write(server_dir.join("plugins").join(&unicode_name), b"jar").unwrap();
        let unicode_mods = service.mods("u-viewer", "s1", None).unwrap();
        let unicode_mod = unicode_mods
            .files
            .iter()
            .find(|file| file.name == unicode_name)
            .expect("the unicode mod is listed");
        assert!(unicode_mod.disabled);
        assert_eq!(unicode_mod.base_name, format!("{}.jar", "İ".repeat(10)));

        let worlds = service.worlds("u-viewer", "s1").unwrap();
        assert_eq!(worlds.active, "world");
        let switched = service.switch_world("u-owner", "s1", "world_two").unwrap();
        assert_eq!(switched.active, "world_two");
        let missing = service
            .switch_world("u-owner", "s1", "missing")
            .unwrap_err();
        assert_eq!(missing.status(), 404);

        let startup = service.startup("u-viewer", "s1").unwrap();
        assert_eq!(startup.jar, "server.jar");
        let startup = service
            .update_startup(
                "u-owner",
                "s1",
                StartupUpdate {
                    memory_min_mb: Some(512),
                    memory_max_mb: Some(2048),
                    jvm_args: Some("-XX:+UseG1GC".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(startup.memory_min_mb, 512);
        assert_eq!(startup.memory_max_mb, 2048);
        assert_eq!(startup.jvm_args, "-XX:+UseG1GC");
        let bad_memory = service
            .update_startup(
                "u-owner",
                "s1",
                StartupUpdate {
                    memory_min_mb: Some(4096),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert_eq!(bad_memory.status(), 400);
        let bad_jar = service
            .update_startup(
                "u-owner",
                "s1",
                StartupUpdate {
                    jar: Some("missing.jar".to_string()),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert_eq!(bad_jar.status(), 400);
        let bad_java = service
            .update_startup(
                "u-owner",
                "s1",
                StartupUpdate {
                    java_path: Some("/bin/sh".to_string()),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert_eq!(bad_java.status(), 400);

        let mut next = service.schedules("u-owner", "s1").unwrap();
        next.backup.interval_minutes = 60;
        next.backup.retention = 3;
        next.backup.daily = Some(schedule::DailyAt {
            hour: 4,
            minute: 30,
        });
        next.restart.mode = schedule::RestartMode::EveryHours { hours: 6 };
        next.restart.warn_seconds = vec![300, 60, 10];
        next.commands = vec![schedule::CommandTask {
            id: 0,
            command: "say hello".to_string(),
            mode: schedule::CommandMode::EveryMinutes { minutes: 30 },
            next_run: None,
            last_run: None,
        }];
        let saved = service.update_schedules("u-owner", "s1", next).unwrap();
        assert_eq!(saved.backup.interval_minutes, 60);
        assert_eq!(saved.backup.retention, 3);
        assert_eq!(saved.commands.len(), 1);
        assert!(saved.commands[0].id > 0);
        let mut bad = service.schedules("u-owner", "s1").unwrap();
        bad.backup.interval_minutes = 99_999;
        assert_eq!(
            service
                .update_schedules("u-owner", "s1", bad)
                .unwrap_err()
                .status(),
            400
        );
        let forbidden = service
            .update_schedules(
                "u-viewer",
                "s1",
                service.schedules("u-viewer", "s1").unwrap(),
            )
            .unwrap_err();
        assert_eq!(forbidden.status(), 403);

        let join = service.join_info("u-viewer", "s1").unwrap();
        assert!(join.local);
        assert!(!join.reachable);
        assert!(join.error.unwrap_or_default().contains("not running"));
    }

    struct HealthProbeNodes {
        local: Arc<dyn Node>,
        replies: std::sync::Mutex<std::collections::VecDeque<Result<NodeHealthInfo, String>>>,
        probes: std::sync::atomic::AtomicUsize,
    }

    impl ServerNodes for HealthProbeNodes {
        fn node_for(&self, _server: &ServerConfig) -> Result<Arc<dyn Node>, String> {
            Ok(Arc::clone(&self.local))
        }

        fn node_for_id(&self, _node_id: &str) -> Result<Arc<dyn Node>, String> {
            Ok(Arc::clone(&self.local))
        }

        fn local_node_id(&self) -> String {
            "local".to_string()
        }

        fn probe_node(&self, _node_id: &str) -> Result<NodeHealthInfo, String> {
            self.probes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.replies
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop_front()
                .unwrap_or_else(|| Err("no probe reply queued".to_string()))
        }
    }

    fn panel_owner() -> UserAccount {
        UserAccount {
            id: "u-owner".to_string(),
            username: "owner".to_string(),
            role: Role::Owner,
            password_hash: hash_password("secret-pass").unwrap(),
            created_at: 1,
            disabled: false,
            totp_secret: String::new(),
            must_change_password: false,
            recovery_code_hashes: Vec::new(),
        }
    }

    struct TwoNodeRegistry {
        local: Arc<dyn Node>,
        remote: Arc<dyn Node>,
    }

    impl ServerNodes for TwoNodeRegistry {
        fn node_for(&self, server: &ServerConfig) -> Result<Arc<dyn Node>, String> {
            if server.node_id.trim().is_empty() || server.node_id.trim() == "local" {
                Ok(Arc::clone(&self.local))
            } else {
                Ok(Arc::clone(&self.remote))
            }
        }

        fn node_for_id(&self, node_id: &str) -> Result<Arc<dyn Node>, String> {
            if node_id.trim().is_empty() || node_id.trim() == "local" {
                Ok(Arc::clone(&self.local))
            } else if node_id.trim() == "node-1" {
                Ok(Arc::clone(&self.remote))
            } else {
                Err(format!("The node {node_id} is not enrolled."))
            }
        }

        fn local_node_id(&self) -> String {
            "local".to_string()
        }
    }

    #[test]
    fn moving_a_stopped_server_copies_files_to_the_target_node_and_updates_the_record() {
        use crate::node::NodeRecord;
        let root = ParityScratch::new("panel-move-server");
        let source_dir = root.path().join("source");
        std::fs::create_dir_all(source_dir.join("world").join("region")).unwrap();
        std::fs::write(source_dir.join("server.jar"), b"jar-bytes").unwrap();
        std::fs::write(source_dir.join("eula.txt"), b"eula=true").unwrap();
        std::fs::write(source_dir.join("world").join("level.dat"), b"level-data").unwrap();
        std::fs::write(
            source_dir.join("world").join("region").join("r.0.0.mca"),
            b"region-bytes",
        )
        .unwrap();
        std::fs::write(source_dir.join("session.lock"), b"locked").unwrap();

        let mut server = ServerConfig::new("Move Me", source_dir.clone());
        server.id = "s1".to_string();
        server.owner = "u-owner".to_string();
        server.java_path = "C:\\old\\java.exe".to_string();
        let record = NodeRecord {
            id: "node-1".to_string(),
            name: "Build box".to_string(),
            address: "https://node.example.test:38412".to_string(),
            certificate_fingerprint: "ab".repeat(32),
            agent_version: "0.4.8".to_string(),
            protocol_version: 1,
            last_seen: 100,
            status: NodeStatus::Online,
            ..Default::default()
        };
        let mut viewer = panel_owner();
        viewer.id = "u-viewer".to_string();
        viewer.username = "viewer".to_string();
        viewer.role = Role::User;
        let data = PanelData {
            users: vec![panel_owner(), viewer],
            nodes: vec![record],
            config: crate::model::AppConfig {
                servers: vec![server],
                ..Default::default()
            },
            ..Default::default()
        };
        let store = Arc::new(MemoryPanelStore::new(data));
        let ctx = egui::Context::default();
        let local: Arc<dyn Node> = Arc::new(crate::node::LocalNode::new(
            &ctx,
            crate::node::NodeIdentity::local_default(),
            root.path().join("state-a"),
        ));
        let remote: Arc<dyn Node> = Arc::new(crate::node::LocalNode::new(
            &ctx,
            crate::node::NodeIdentity::local_default(),
            root.path().join("state-b"),
        ));
        let nodes = Arc::new(TwoNodeRegistry { local, remote });
        let service = PanelService::new(store.clone(), nodes);
        let target = root.path().join("target");

        // Normal users cannot move a server.
        let forbidden = service
            .move_server_to_node(
                "u-viewer",
                "s1",
                MoveServerInput {
                    node_id: "node-1".to_string(),
                    folder: target.to_string_lossy().into_owned(),
                },
            )
            .unwrap_err();
        assert_eq!(forbidden.status(), 403);

        let moved = service
            .move_server_to_node(
                "u-owner",
                "s1",
                MoveServerInput {
                    node_id: "node-1".to_string(),
                    folder: target.to_string_lossy().into_owned(),
                },
            )
            .unwrap();
        assert_eq!(moved.node_id, "node-1");
        assert_eq!(moved.files, 4, "session.lock is skipped");
        assert_eq!(moved.bytes, 9 + 9 + 10 + 12);
        assert!(moved.message.contains("Build box"), "{}", moved.message);
        assert_eq!(
            std::fs::read(target.join("server.jar")).unwrap(),
            b"jar-bytes"
        );
        assert_eq!(
            std::fs::read(target.join("world").join("level.dat")).unwrap(),
            b"level-data"
        );
        assert_eq!(
            std::fs::read(target.join("world").join("region").join("r.0.0.mca")).unwrap(),
            b"region-bytes"
        );
        assert!(!target.join("session.lock").exists());
        let saved = store.snapshot();
        let cfg = saved.config.find("s1").unwrap();
        assert_eq!(cfg.node_id, "node-1");
        assert_eq!(cfg.dir, target);
        assert!(cfg.java_path.is_empty());
        assert!(saved.audit.iter().any(|entry| {
            entry.detail.contains("Moved Move Me to node Build box")
                && entry.detail.contains("4 files")
        }));

        // Moving to the same node is refused with a clear message.
        let same = service
            .move_server_to_node(
                "u-owner",
                "s1",
                MoveServerInput {
                    node_id: "node-1".to_string(),
                    folder: target.to_string_lossy().into_owned(),
                },
            )
            .unwrap_err();
        assert_eq!(same.status(), 400);
        assert!(same.message().contains("already runs on this node"));

        // A non-empty target folder is refused and the record stays unchanged.
        let busy = root.path().join("busy");
        std::fs::create_dir_all(&busy).unwrap();
        std::fs::write(busy.join("foreign.txt"), b"keep").unwrap();
        let refused = service
            .move_server_to_node(
                "u-owner",
                "s1",
                MoveServerInput {
                    node_id: String::new(),
                    folder: busy.to_string_lossy().into_owned(),
                },
            )
            .unwrap_err();
        assert_eq!(refused.status(), 400);
        assert!(refused.message().contains("not empty"));
        assert_eq!(
            store.snapshot().config.find("s1").unwrap().node_id,
            "node-1"
        );

        // Move back home works the same way in the other direction.
        let home = root.path().join("home-again");
        let back = service
            .move_server_to_node(
                "u-owner",
                "s1",
                MoveServerInput {
                    node_id: String::new(),
                    folder: home.to_string_lossy().into_owned(),
                },
            )
            .unwrap();
        assert_eq!(back.node_id, "local");
        assert_eq!(store.snapshot().config.find("s1").unwrap().node_id, "");
        assert_eq!(
            std::fs::read(home.join("world").join("level.dat")).unwrap(),
            b"level-data"
        );
    }

    #[test]
    fn missing_java_message_names_the_startup_install_button() {
        let message = missing_java_message("Survival");
        assert!(message.starts_with("Survival needs Java"), "{message}");
        assert!(message.contains("Startup tab"), "{message}");
        assert!(message.contains("Install Java"), "{message}");
        assert!(message.contains("desktop app"), "{message}");
    }

    #[test]
    fn panel_health_saves_status_last_seen_and_agent_version_and_uses_backoff() {
        use crate::node::NodeRecord;
        let root = ParityScratch::new("panel-node-health");
        let record = NodeRecord {
            id: "node-1".to_string(),
            name: "Build box".to_string(),
            address: "https://node.example.test:38412".to_string(),
            certificate_fingerprint: "ab".repeat(32),
            agent_version: "0.3.7".to_string(),
            protocol_version: 1,
            last_seen: 100,
            status: NodeStatus::Offline,
            ..Default::default()
        };
        let data = PanelData {
            users: vec![panel_owner()],
            nodes: vec![record],
            ..Default::default()
        };
        let store = Arc::new(MemoryPanelStore::new(data));
        let ctx = egui::Context::default();
        let local: Arc<dyn Node> = Arc::new(crate::node::LocalNode::new(
            &ctx,
            crate::node::NodeIdentity::local_default(),
            root.path().join("state"),
        ));
        let nodes = Arc::new(HealthProbeNodes {
            local,
            replies: std::sync::Mutex::new(std::collections::VecDeque::new()),
            probes: std::sync::atomic::AtomicUsize::new(0),
        });
        nodes.replies.lock().unwrap().push_back(Ok(NodeHealthInfo {
            agent_version: "0.4.1".to_string(),
            protocol_version: crate::node::PROTOCOL_VERSION,
        }));
        let service = PanelService::new(store.clone(), nodes.clone());

        service.refresh_node_health().unwrap();
        let saved = store.load().unwrap().nodes[0].clone();
        assert_eq!(saved.status, NodeStatus::Online);
        assert!(saved.last_seen > 100);
        assert_eq!(saved.agent_version, "0.4.1");
        assert_eq!(nodes.probes.load(std::sync::atomic::Ordering::SeqCst), 1);
        // An immediate follow-up is gated by the interval, not probed again.
        let views = service.list_nodes("u-owner").unwrap();
        let remote = views.iter().find(|view| view.id == "node-1").unwrap();
        assert_eq!(remote.status, "online");
        assert_eq!(remote.agent_version, "0.4.1");
        assert_eq!(remote.last_seen, saved.last_seen);
        assert_eq!(nodes.probes.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Make the node due again, then let the next probe fail.
        service.node_health.record_failure_at("node-1", "reset", 1);
        nodes
            .replies
            .lock()
            .unwrap()
            .push_back(Err("timeout".to_string()));
        service.refresh_node_health().unwrap();
        let saved_after_failure = store.load().unwrap().nodes[0].clone();
        assert_eq!(saved_after_failure.status, NodeStatus::Offline);
        assert_eq!(
            saved_after_failure.last_seen, saved.last_seen,
            "the last successful timestamp is kept while offline"
        );
        assert_eq!(saved_after_failure.agent_version, "0.4.1");
        assert_eq!(nodes.probes.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(
            service.node_health.probe_backoff("node-1"),
            std::time::Duration::from_secs(2)
        );
    }

    #[test]
    fn node_management_checks_capacity_connection_outcomes_and_rights() {
        let root = ParityScratch::new("node-capacity");
        let make_user = |id: &str, username: &str, role: Role| UserAccount {
            id: id.to_string(),
            username: username.to_string(),
            role,
            password_hash: hash_password("secret-pass").unwrap(),
            created_at: 1,
            disabled: false,
            totp_secret: String::new(),
            must_change_password: false,
            recovery_code_hashes: Vec::new(),
        };
        let data = PanelData {
            users: vec![
                panel_owner(),
                make_user("u-admin", "admin", Role::Admin),
                make_user("u-operator", "operator", Role::User),
            ],
            nodes: vec![crate::node::NodeRecord {
                id: "node-1".to_string(),
                name: "Build box".to_string(),
                address: "https://build.test".to_string(),
                port: 38412,
                total_ram_mb: 4000,
                total_disk_mb: 20000,
                max_servers: 1,
                ..Default::default()
            }],
            config: AppConfig::default(),
            ..Default::default()
        };
        let store = Arc::new(MemoryPanelStore::new(data));
        let ctx = egui::Context::default();
        let local: Arc<dyn Node> = Arc::new(crate::node::LocalNode::new(
            &ctx,
            crate::node::NodeIdentity::local_default(),
            root.path().join("state"),
        ));
        let nodes = Arc::new(HealthProbeNodes {
            local,
            replies: std::sync::Mutex::new(std::collections::VecDeque::new()),
            probes: std::sync::atomic::AtomicUsize::new(0),
        });
        let service = PanelService::new(store.clone(), nodes.clone());

        let create_input = NodeInput {
            node_id: String::new(),
            name: "Second".to_string(),
            address: "https://second.test".to_string(),
            port: 38413,
            token: String::new(),
            total_ram_mb: 1000,
            total_disk_mb: 0,
            max_servers: 0,
        };
        let denied = service
            .create_node("u-operator", create_input.clone())
            .unwrap_err();
        assert_eq!(denied.status(), 403);
        let created = service.create_node("u-admin", create_input).unwrap();
        let second_id = created.node_id.clone();
        assert!(created.token.is_some());
        let update_input = NodeInput {
            node_id: second_id.clone(),
            name: "Second edited".to_string(),
            address: "https://second.test:38413".to_string(),
            port: 0,
            token: String::new(),
            total_ram_mb: 1000,
            total_disk_mb: 0,
            max_servers: 0,
        };
        let denied_update = service
            .update_node("u-operator", update_input.clone())
            .unwrap_err();
        assert_eq!(denied_update.status(), 403);
        let updated = service.update_node("u-owner", update_input).unwrap();
        assert_eq!(updated.name, "Second edited");
        assert!(updated.token.is_none());
        let denied_test = service
            .test_node_connection("u-operator", &second_id)
            .unwrap_err();
        assert_eq!(denied_test.status(), 403);
        let denied_remove = service.remove_node("u-operator", &second_id).unwrap_err();
        assert_eq!(denied_remove.status(), 403);

        let preflight = |memory_mb: u32| PreflightInput {
            node_id: "node-1".to_string(),
            name: "Remote Server".to_string(),
            software: "Paper".to_string(),
            version: "1.21.4".to_string(),
            port: 25590,
            memory_mb,
            folder: "/srv/remote-server".to_string(),
            players: Some(20),
            accept_eula: Some(true),
        };
        let ok = service
            .preflight_server("u-owner", preflight(2048))
            .unwrap();
        assert!(ok.can_create, "{:?}", ok.findings);

        let mut assigned = ServerConfig::new("Remote", root.path().join("remote"));
        assigned.id = "s-remote".to_string();
        assigned.owner = "u-owner".to_string();
        assigned.node_id = "node-1".to_string();
        assigned.memory_max_mb = 2048;
        store
            .update(&mut |data| {
                data.config.servers.push(assigned.clone());
                Ok(())
            })
            .unwrap();
        let maxed = service
            .preflight_server("u-owner", preflight(2048))
            .unwrap();
        assert!(!maxed.can_create);
        let capacity = maxed
            .findings
            .iter()
            .find(|finding| finding.title == "Node capacity")
            .expect("node capacity finding");
        assert!(
            capacity.detail.contains("maximum of 1 servers"),
            "{}",
            capacity.detail
        );

        let update_build = NodeInput {
            node_id: "node-1".to_string(),
            name: "Build box".to_string(),
            address: "https://build.test".to_string(),
            port: 38412,
            token: String::new(),
            total_ram_mb: 4000,
            total_disk_mb: 20000,
            max_servers: 2,
        };
        service.update_node("u-admin", update_build).unwrap();
        let too_much_ram = service
            .preflight_server("u-owner", preflight(2048))
            .unwrap();
        assert!(!too_much_ram.can_create);
        assert!(
            too_much_ram
                .findings
                .iter()
                .any(|finding| finding.title == "Node capacity"
                    && finding.detail.contains("only 1952 MB free RAM")),
            "{:?}",
            too_much_ram.findings
        );
        let fits = service
            .preflight_server("u-owner", preflight(1024))
            .unwrap();
        assert!(fits.can_create, "{:?}", fits.findings);

        let views = service.list_nodes("u-owner").unwrap();
        let view = views.iter().find(|view| view.id == "node-1").unwrap();
        assert_eq!(view.assigned_servers, 1);
        assert_eq!(view.max_servers, 2);
        assert_eq!(view.free_ram_mb, Some(1952));
        assert_eq!(view.free_disk_mb, Some(9760));
        assert!(!view.can_remove);
        assert!(view
            .remove_blocked_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("still has 1 server")));

        nodes.replies.lock().unwrap().extend([
            Err("request timed out".to_string()),
            Err("the node rejected the panel token".to_string()),
            Err("node protocol version 2 does not match panel protocol 1".to_string()),
            Ok(NodeHealthInfo {
                agent_version: "0.4.5".to_string(),
                protocol_version: 99,
            }),
            Ok(NodeHealthInfo {
                agent_version: "0.4.5".to_string(),
                protocol_version: crate::node::PROTOCOL_VERSION,
            }),
        ]);
        let timeout = service.test_node_connection("u-owner", "node-1").unwrap();
        assert_eq!(timeout.result, "timeout");
        assert_eq!(timeout.message, "Timed out");
        let wrong = service.test_node_connection("u-owner", "node-1").unwrap();
        assert_eq!(wrong.result, "wrong_token");
        assert_eq!(wrong.message, "Token is wrong");
        let mismatch = service.test_node_connection("u-owner", "node-1").unwrap();
        assert_eq!(mismatch.result, "version_mismatch");
        assert_eq!(mismatch.message, "Version does not match");
        let protocol = service.test_node_connection("u-owner", "node-1").unwrap();
        assert_eq!(protocol.result, "version_mismatch");
        let reachable = service.test_node_connection("u-admin", "node-1").unwrap();
        assert_eq!(reachable.result, "reachable");
        assert_eq!(reachable.message, "Reachable");
        assert!(reachable.last_contact > 0);

        let blocked = service.remove_node("u-owner", "node-1").unwrap_err();
        assert_eq!(blocked.status(), 400);
        assert!(blocked.message().contains("still has 1 server"));
        store
            .update(&mut |data| {
                data.config.servers.retain(|server| server.id != "s-remote");
                Ok(())
            })
            .unwrap();
        service.remove_node("u-owner", "node-1").unwrap();
        let actions: Vec<String> = store
            .snapshot()
            .audit
            .iter()
            .map(|entry| entry.action.clone())
            .collect();
        for expected in [
            audit::action::NODE_ADD,
            audit::action::NODE_EDIT,
            audit::action::NODE_TEST,
            audit::action::NODE_REMOVE,
        ] {
            assert!(
                actions.contains(&expected.to_string()),
                "missing {expected}"
            );
        }
    }

    #[test]
    fn panel_shows_untracked_live_process_and_refuses_a_duplicate_start() {
        let root = ParityScratch::new("panel-untracked");
        let server_dir = root.path().join("server");
        std::fs::create_dir_all(&server_dir).unwrap();
        let mut server = ServerConfig::new("Survival", server_dir.clone());
        server.id = "s1".to_string();
        server.owner = "u-owner".to_string();
        let data = PanelData {
            users: vec![panel_owner()],
            config: AppConfig {
                servers: vec![server],
                ..Default::default()
            },
            ..Default::default()
        };
        let state_root = root.path().join("server-state");
        let pid = std::process::id();
        let start = crate::process_state::process_start_time(pid).unwrap();
        let alive = crate::process_state::ServerProcessState::new(
            "s1",
            "Survival",
            &server_dir,
            &server_dir.join("server.jar"),
            pid,
            start,
            25565,
            1024,
            2048,
        );
        crate::process_state::write_in(&state_root, &alive).unwrap();
        let store = Arc::new(MemoryPanelStore::new(data));
        let ctx = egui::Context::default();
        let local = Arc::new(crate::node::LocalNode::new(
            &ctx,
            crate::node::NodeIdentity::local_default(),
            state_root,
        ));
        let service = PanelService::new(store, Arc::new(LocalNodes::new(local)));
        let servers = service.list_servers("u-owner").unwrap();
        let summary = &servers[0];
        assert_eq!(summary.status, "running_untracked");
        assert_eq!(summary.status_label, "running (untracked)");
        assert!(summary.running);
        assert!(summary.active);
        let conflict = service.start_server("u-owner", "s1").unwrap_err();
        assert_eq!(conflict.status(), 409);
        assert!(
            conflict.message().contains("already running"),
            "{conflict:?}"
        );
    }

    #[test]
    fn dashboard_peaks_keep_the_highest_value_and_ignore_missing_samples() {
        let mut tracker = DashboardPeakTracker::default();
        let first = tracker.observe_node("node-1", Some(20.0), Some(1024));
        assert_eq!(first.cpu_percent, Some(20.0));
        assert_eq!(first.memory_used_bytes, Some(1024));
        // A lower reading is shown as the current value elsewhere, but the
        // peak keeps the earlier high value.
        let lower = tracker.observe_node("node-1", Some(4.0), Some(512));
        assert_eq!(lower.cpu_percent, Some(20.0));
        assert_eq!(lower.memory_used_bytes, Some(1024));
        // Missing readings change neither the value nor the peak.
        let ignored = tracker.observe_node("node-1", None, None);
        assert_eq!(ignored.cpu_percent, Some(20.0));
        assert_eq!(ignored.memory_used_bytes, Some(1024));
        let higher = tracker.observe_node("node-1", Some(35.5), Some(2048));
        assert_eq!(higher.cpu_percent, Some(35.5));
        assert_eq!(higher.memory_used_bytes, Some(2048));
        assert_eq!(tracker.node_peaks("node-1").cpu_percent, Some(35.5));
        assert_eq!(tracker.node_peaks("node-2").cpu_percent, None);

        let total = tracker.observe_total(Some(70.0), Some(4096));
        assert_eq!(total.cpu_percent, Some(70.0));
        let total_lower = tracker.observe_total(Some(10.0), Some(1024));
        assert_eq!(total_lower.cpu_percent, Some(70.0));
        assert_eq!(total_lower.memory_used_bytes, Some(4096));

        // A new tracker starts empty again, like a restarted panel process.
        let restarted = DashboardPeakTracker::default();
        assert_eq!(restarted.node_peaks("node-1").cpu_percent, None);
    }

    #[test]
    fn dashboard_counts_visible_servers_and_hides_host_load_from_viewers() {
        let (_root, service, _store) = parity_fixture("dashboard-view");
        let owner = service.dashboard("u-owner").unwrap();
        assert!(owner.can_view_host);
        assert_eq!(owner.servers_total, 1);
        assert_eq!(owner.servers_running, 0);
        assert_eq!(owner.servers_offline, 0);
        assert_eq!(owner.nodes_total, 1);
        assert_eq!(owner.nodes_online, 1);
        assert_eq!(owner.nodes.len(), 1);
        assert!(owner.nodes[0].local);
        assert_eq!(owner.nodes[0].servers_total, 1);
        assert_eq!(owner.nodes[0].servers_running, 0);

        // A normal user sees only the servers shared with them and no host
        // load, because the Nodes page is limited to owners and admins.
        let viewer = service.dashboard("u-viewer").unwrap();
        assert!(!viewer.can_view_host);
        assert_eq!(viewer.servers_total, 1);
        assert!(viewer.nodes.is_empty());
        assert_eq!(viewer.cpu_percent, None);
        assert_eq!(viewer.cpu_peak_percent, None);
        assert_eq!(viewer.memory_used_bytes, None);
        assert_eq!(viewer.disk_free_bytes, None);

        // An outsider has no share and sees no server count.
        let unknown = service.dashboard("u-missing");
        assert!(unknown.is_err());
    }
}
