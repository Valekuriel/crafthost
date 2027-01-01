//! JSON-line protocol types shared by the loopback client and node agent.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::backup::{
    ArchiveContext, BackupInfo, BackupRunOutcome, Created, Reason, RestoreOutcome, Retention,
};
use crate::content_install::InstallContentKind;
use crate::crash::CrashExplanation;
use crate::files::{FileEntry, InstallDestination, ZipExtractResult};
use crate::java_cleanup::CleanupReport;
use crate::java_runtime::{RuntimeEntry, RuntimeInfo};
use crate::loader::ServerFlavor;
use crate::migration::{Report, Software};
use crate::minecraft::VersionEntry;
use crate::minecraft::{JavaInstall, Properties};
use crate::model::ServerConfig;
use crate::node::identity::NodeIdentity;
use crate::runtime::{LogKind, Player, Status, StopOutcome};
use crate::schedule::{RestartResult, RunOutcome, ScheduleAction, Scheduler, ServerSchedules};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct StartRequest {
    pub config: ServerConfig,
    pub java: String,
    pub java_major: Option<u32>,
    pub port: u16,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstallFileRequest {
    pub root: PathBuf,
    pub source: PathBuf,
    pub relative: PathBuf,
    pub destination: InstallDestination,
    pub overwrite: bool,
}

/// One chunked upload request. `data` is base64 so the payload stays JSON.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileUploadRequest {
    pub root: PathBuf,
    pub relative: PathBuf,
    pub upload_id: String,
    pub offset: u64,
    pub total: u64,
    pub data: String,
    pub last: bool,
}

/// One chunked download reply. `data` is base64 of the requested byte range.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileChunk {
    pub offset: u64,
    pub total: u64,
    pub data: String,
    pub eof: bool,
}

/// Server creation request handled entirely by the node: folder, settings and
/// the server jar download. The panel registers the server only after this
/// succeeds.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProvisionRequest {
    pub server_id: String,
    pub name: String,
    pub dir: PathBuf,
    pub software: ServerFlavor,
    pub version: String,
    pub port: u16,
    pub memory_mb: u32,
    pub players: u32,
    pub motd: String,
    pub accept_eula: bool,
}

/// Result of a successful node-side server creation.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProvisionResult {
    pub server_id: String,
    pub dir: PathBuf,
    pub software: ServerFlavor,
    pub version: String,
    pub jar: String,
    pub port: u16,
    pub memory_mb: u32,
    /// Loader launch arguments relative to the server folder. Empty for a
    /// normal `-jar` launch.
    #[serde(default)]
    pub launch_args: String,
}

/// One software or Minecraft-version switch handled by the node. The node
/// writes the backup and changes only the server folder; the panel stores the
/// returned report and install records in its own data folder.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MigrateRequest {
    pub dir: PathBuf,
    pub jar_name: String,
    pub source_version: String,
    /// Software the server used before the switch. Missing in older requests,
    /// which then treat the source loader as unknown and check content safely.
    #[serde(default)]
    pub source_software: Option<Software>,
    pub target_version: VersionEntry,
    pub software: Software,
    pub java: Option<String>,
    pub modrinth_base: String,
    #[serde(default)]
    pub records: Vec<crate::content_install::InstallRecord>,
}

/// One Modrinth install handled by the node: the node resolves the project
/// version, downloads the file and places it in the server folder. The panel
/// sends only identifiers and options, never file bytes or a download URL.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModrinthInstallRequest {
    pub server_dir: PathBuf,
    pub kind: InstallContentKind,
    pub slug: String,
    pub version_id: String,
    pub overwrite: bool,
    #[serde(default = "default_modrinth_base")]
    pub api_base: String,
}

fn default_modrinth_base() -> String {
    "https://api.modrinth.com/v2".to_string()
}

/// Result of one node-side Modrinth install.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModrinthInstallResult {
    pub installed: String,
    pub folder: String,
    pub file_name: String,
    pub version_number: String,
}

/// Live capacity of one node, used by admins to pick a machine with free
/// disk, memory and CPU. Missing values mean the platform could not report
/// that metric.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct NodeStats {
    pub cpu_percent: Option<f32>,
    pub memory_used_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    pub disk_free_bytes: Option<u64>,
    #[serde(default)]
    pub disk_total_bytes: Option<u64>,
    #[serde(default)]
    pub cpu_cores: Option<u32>,
}

/// Current CPU, RAM and folder size of one server, plus its live player
/// count and uptime. Older nodes omit the newer fields; the defaults keep
/// them working and the app shows `n/a` for values that were not sent.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ServerUsageInfo {
    pub ram_bytes: Option<u64>,
    pub disk_bytes: Option<u64>,
    #[serde(default)]
    pub cpu_percent: Option<f32>,
    #[serde(default)]
    pub players_online: Option<u32>,
    #[serde(default)]
    pub uptime_seconds: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupCreateRequest {
    pub server_dir: PathBuf,
    pub context: ArchiveContext,
    pub level: String,
    pub world_only: bool,
    pub reason: Reason,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupRestoreRequest {
    pub server_dir: PathBuf,
    pub archive: PathBuf,
    pub context: ArchiveContext,
    pub level: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupPruneRequest {
    pub server_dir: PathBuf,
    pub retention: Retention,
    pub now: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstallJavaRequest {
    pub server: Option<ServerConfig>,
    pub servers: Vec<ServerConfig>,
    pub major: u32,
    pub api_base: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CleanupJavaRequest {
    pub servers: Vec<crate::java_cleanup::CleanupServer>,
    pub cache_dir: PathBuf,
    pub next_minecraft: Option<String>,
    pub next_java: Option<u32>,
    pub automatic: bool,
}

/// Answer to the cheap health probe. It reports the running agent build and
/// protocol version without touching servers, files or the scheduler.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeHealthInfo {
    pub agent_version: String,
    pub protocol_version: u32,
}

/// Lines kept on the node for a reconnecting panel. This is a short replay
/// buffer, not the full server log.
pub const CONSOLE_REPLAY_LINES: usize = 200;

/// One console line returned by the node's console replay buffer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsoleLine {
    pub seq: u64,
    pub kind: LogKind,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum NodeRequest {
    Identity,
    /// Cheap liveness and version check with no filesystem or server work.
    Health,
    Start(StartRequest),
    Stop {
        server_id: String,
    },
    Kill {
        server_id: String,
    },
    Command {
        server_id: String,
        command: String,
    },
    CommandAndWait {
        server_id: String,
        command: String,
    },
    Status {
        server_id: String,
    },
    ServerUsage {
        server_id: String,
        server_dir: PathBuf,
    },
    /// Returns console lines after `after_seq`. Zero asks for the replay tail.
    Console {
        server_id: String,
        after_seq: u64,
    },
    Players {
        server_id: String,
    },
    ListFiles {
        root: PathBuf,
        relative: PathBuf,
    },
    ReadFile {
        root: PathBuf,
        relative: PathBuf,
    },
    WriteFile {
        root: PathBuf,
        relative: PathBuf,
        original: String,
        text: String,
    },
    WriteProperties {
        dir: PathBuf,
        properties: Properties,
    },
    CreateFolder {
        root: PathBuf,
        relative: PathBuf,
        name: String,
    },
    RenameEntry {
        root: PathBuf,
        relative: PathBuf,
        new_name: String,
    },
    DeleteFile {
        root: PathBuf,
        relative: PathBuf,
    },
    ExtractZip {
        root: PathBuf,
        relative: PathBuf,
        destination: PathBuf,
    },
    InstallFile(InstallFileRequest),
    InstallModrinth(ModrinthInstallRequest),
    FileDownload {
        root: PathBuf,
        relative: PathBuf,
        offset: u64,
        max_bytes: u32,
    },
    FileUpload(FileUploadRequest),
    Provision(ProvisionRequest),
    MigrateServer(MigrateRequest),
    CrashExplanation {
        server_dir: PathBuf,
    },
    DeleteServerFolder {
        server_dir: PathBuf,
    },
    /// Creates a new or empty target folder on this node before a server move.
    EnsureServerFolder {
        dir: PathBuf,
    },
    NodeStats,
    ListBackups {
        server_dir: PathBuf,
    },
    CreateBackup(BackupCreateRequest),
    RestoreBackup(BackupRestoreRequest),
    DeleteBackup {
        path: PathBuf,
    },
    PruneBackups(BackupPruneRequest),
    ScanJava {
        servers: Vec<ServerConfig>,
    },
    JavaInventory {
        servers: Vec<ServerConfig>,
    },
    ServerJavaRuntime {
        server: ServerConfig,
    },
    InstallJava(InstallJavaRequest),
    RemoveSharedJava {
        major: u32,
    },
    RemoveServerJava {
        server: ServerConfig,
    },
    InspectJava {
        root: PathBuf,
        major: Option<u32>,
    },
    VerifyJava {
        root: PathBuf,
        major: Option<u32>,
        quick: bool,
    },
    AllServerJavaRuntimes {
        servers: Vec<ServerConfig>,
    },
    SharedJavaRuntimes,
    SharedUnverifiedJava,
    NormalizeSchedules {
        schedules: Scheduler,
        now: i64,
    },
    ReplaceSchedule {
        schedules: Scheduler,
        id: String,
        next: ServerSchedules,
    },
    AdvanceSchedules {
        schedules: Scheduler,
        now: i64,
        statuses: Vec<(String, bool)>,
    },
    RecordBackupSchedule {
        schedules: Scheduler,
        id: String,
        at: i64,
        outcome: RunOutcome,
        detail: String,
    },
    RecordRestartSchedule {
        schedules: Scheduler,
        id: String,
        at: i64,
        result: RestartResult,
    },
    RecordCommandSchedule {
        schedules: Scheduler,
        id: String,
        task_id: u64,
        at: i64,
        outcome: RunOutcome,
        detail: String,
    },
    CleanupJava(CleanupJavaRequest),
    /// Hands the Discord bot token to a node, or clears it when `token` is
    /// `None`. The node keeps the token in its platform secret store and runs
    /// one bot for the listed servers.
    DiscordBotConfigure {
        token: Option<String>,
        content: crate::content_packages::DiscordBotContent,
        servers: Vec<ServerConfig>,
        addresses: Vec<(String, String)>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum NodeReply {
    Identity(NodeIdentity),
    Health(NodeHealthInfo),
    Unit,
    Stopped(StopOutcome),
    Delivered(bool),
    Confirmed(Option<bool>),
    Status(Status),
    ServerUsage(ServerUsageInfo),
    Console {
        lines: Vec<ConsoleLine>,
        cursor: u64,
        reset: bool,
    },
    Players {
        players: Vec<Player>,
        online_count: Option<u32>,
        /// Join attempts the server refused because the player is not on the
        /// whitelist. Older nodes omit the field; the default keeps them working.
        #[serde(default)]
        refused: Vec<crate::runtime::RefusedJoin>,
    },
    Files(Vec<FileEntry>),
    Text(String),
    Path(PathBuf),
    FileChunk(FileChunk),
    FileWritten(u64),
    Extracted(ZipExtractResult),
    Provisioned(ProvisionResult),
    Migrated(Box<Report>),
    Crash(Option<CrashExplanation>),
    ModrinthInstalled(ModrinthInstallResult),
    Stats(NodeStats),
    Backups(Vec<BackupInfo>),
    BackupCreated(Created),
    Restored(RestoreOutcome),
    PruneOutcome(BackupRunOutcome),
    JavaInstalls(Vec<JavaInstall>),
    JavaEntries(Vec<RuntimeEntry>),
    JavaRuntime(Option<RuntimeInfo>),
    JavaPath(PathBuf),
    VerifiedJava(RuntimeInfo),
    ServerJavaRuntimes(Vec<(String, RuntimeInfo)>),
    SharedJavaRuntimes(Vec<RuntimeInfo>),
    SharedUnverifiedJava(Vec<crate::java_runtime::UnverifiedCache>),
    Bytes(u64),
    Schedules {
        schedules: Scheduler,
        changed: bool,
        actions: Vec<ScheduleAction>,
    },
    Cleanup(CleanupReport),
}

/// One request line on the loopback connection. `cancel` names a running
/// request id and is handled on a second authenticated connection.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct NodeEnvelope {
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub cancel: Option<String>,
    #[serde(default)]
    pub request: Option<NodeRequest>,
}

/// One server-to-client line. Java installation streams progress events before
/// the final result.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(crate) enum NodeMessage {
    Progress {
        fraction: f32,
        message: String,
    },
    Result {
        ok: bool,
        #[serde(default)]
        reply: Option<Box<NodeReply>>,
        #[serde(default)]
        error: Option<String>,
    },
}

impl NodeMessage {
    pub(crate) fn ok(reply: NodeReply) -> Self {
        Self::Result {
            ok: true,
            reply: Some(Box::new(reply)),
            error: None,
        }
    }

    pub(crate) fn error(message: impl Into<String>) -> Self {
        Self::Result {
            ok: false,
            reply: None,
            error: Some(message.into()),
        }
    }
}
