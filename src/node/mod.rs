//! One node interface for everything that controls a server.
//!
//! The desktop app and the headless node agent use the same trait. Local mode
//! runs [`LocalNode`] in process; the loopback agent and client use a private
//! token over `127.0.0.1` only. Remote transports can implement the same trait
//! later without touching the panel.

pub mod agent;
pub mod agent_loop;
pub mod cleanup;
pub mod client;
pub mod connect;
pub mod content;
pub mod discovery;
pub mod enroll;
pub mod heartbeat;
pub mod identity;
pub mod local;
pub mod nodes;
pub mod pair_gateway;
pub mod pairing;
pub mod protocol;
pub mod provision;
pub mod remote;
pub mod server;
pub mod stats;
pub mod tls;
pub mod token;
pub mod wire;

#[cfg(test)]
mod tests;

pub use agent::NodeAgentServer;
pub use agent_loop::{
    loopback_panel_fingerprint, resolve_token, run_agent, AgentBackend, AgentConfig,
    AgentTransport, HttpAgentTransport, ResolvedToken, SystemBackend, DEFAULT_PANEL_URL,
    ENV_NODE_TOKEN,
};
pub use client::LoopbackClient;
pub use connect::{
    connect_manual, default_device_name, pair_with_code, pair_with_offers, save_pairing_result,
    start_pairing_agent, NodeAgentSettings, NodePairingResult, RunningPairingAgent,
};
pub use discovery::{discover_panels, ordered_urls, DiscoveryReply, DiscoveryResponder};
pub use enroll::{
    accept_node_offer, accept_panel_enrollment, classify_probe_error, enroll_node_to_panel,
    enroll_panel_to_node, finish_node_outbound_enrollment, health_request,
    panel_enrollment_request, reply_from_wire, save_node_enrollment, test_request,
    verify_node_response_token, EnrolledNode, EnrollmentRequest, EnrollmentResponse,
    IssuedJoinToken, JoinTokens, NodeAccess, NodeEnrollmentResult, NodeProbeOutcome, NodeTarget,
    NodeTransport, TlsNodeTransport, DEFAULT_JOIN_TTL_SECS, JOIN_TOKENS_FILE, NODE_ACCESS_FILE,
};
pub use heartbeat::{
    HeartbeatError, NodeHeartbeatRequest, NodeHeartbeatResponse, NodeOfflineRequest,
    NodeOfflineResponse, NodeRegisterRequest, NodeRegisterResponse, NODE_HEARTBEAT_PATH,
    NODE_OFFLINE_PATH, NODE_REGISTER_PATH,
};
pub use identity::{load_or_create as ensure_identity, NodeIdentity};
pub use local::LocalNode;
pub use nodes::{
    address_has_port, endpoint_for, NodeRecord, NodeRegistry, NodeStatus, LOCAL_NODE_ID,
    NODES_FILE, NODE_HEARTBEAT_SECONDS, NODE_HEARTBEAT_TIMEOUT_SECONDS,
};
pub use pair_gateway::PairingGateway;
pub use pairing::{
    accept_panel_pairing, enroll_panel_with_pairing, format_pairing_code, generate_pairing_code,
    normalize_pairing_code, pairing_join_token, register_pairing_token_node, IssuedPairing,
    IssuedPanelPairing, PairNodeRequest, PairNodeResponse, PairingInput, PairingLimiter,
    PairingOffer, PairingOffers, PanelPairingCode, PanelPairingCodes, PanelPairingStatus,
    NODE_PAIR_PATH, PAIRING_FILE, PAIRING_LOCK_SECS, PAIRING_MAX_FAILURES, PAIRING_TTL_SECS,
    PAIR_GATEWAY_PORT, PANEL_PAIRING_FILE,
};
pub use protocol::{
    BackupCreateRequest, BackupPruneRequest, BackupRestoreRequest, CleanupJavaRequest, ConsoleLine,
    FileChunk, FileUploadRequest, InstallFileRequest, InstallJavaRequest, MigrateRequest,
    ModrinthInstallRequest, ModrinthInstallResult, NodeHealthInfo, NodeReply, NodeRequest,
    NodeStats, ProvisionRequest, ProvisionResult, ServerUsageInfo, StartRequest,
    CONSOLE_REPLAY_LINES,
};
pub use remote::{NodeContact, NodeHealth, RemoteNode};
pub use server::{NodeServer, DEFAULT_NODE_PORT};
pub use tls::{
    certificate_fingerprint, client_config, fingerprint_matches, normalize_fingerprint,
    server_config, validate_endpoint, validate_remote_endpoint, Endpoint, TlsIdentity,
};
pub use token::{NodeToken, NODE_TOKEN_FILE};
pub use wire::{
    WireOperation, WireRequest, WireResponse, ENROLL_PATH, NODE_TOKEN_HEADER, PANEL_TOKEN_HEADER,
    PROTOCOL_VERSION, RPC_PATH,
};

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::backup::{BackupInfo, BackupRunOutcome, Created, RestoreOutcome};
use crate::crash::CrashExplanation;
use crate::files::FileEntry;
use crate::java_cleanup::CleanupReport;
use crate::java_runtime::{RuntimeEntry, RuntimeInfo};
use crate::migration::Report;
use crate::minecraft::JavaInstall;
use crate::model::ServerConfig;
use crate::runtime::{Runtime, Status, StopOutcome};
use crate::schedule::{RestartResult, RunOutcome, ScheduleAction, Scheduler, ServerSchedules};

/// Human-readable platform label for node lists and pairing requests.
pub fn platform_label() -> &'static str {
    if cfg!(target_os = "android") {
        "Android"
    } else if cfg!(windows) {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else {
        "Unknown"
    }
}

/// The single control interface used by every server-running code path.
///
/// Implementations only need [`Node::execute`] for request/response work.
/// Implementations that can report Java download progress and accept a cancel
/// flag override [`Node::install_java`]; the loopback client streams progress
/// and sends a cancel request, while a local node calls the runtime directly.
pub trait Node: Send + Sync {
    fn execute(&self, request: NodeRequest) -> Result<NodeReply, String>;

    /// Registers an in-process runtime handle for a server. The loopback client
    /// forwards this to its embedded local node; a standalone or future remote
    /// node has no app runtime to attach.
    fn attach_runtime(&self, _server_id: &str, _runtime: Runtime) {}

    /// Updates the identity of an embedded local node after the app loads its
    /// persisted node record. Remote clients ignore this.
    fn set_identity(&self, _identity: NodeIdentity) {}

    fn install_java(
        &self,
        request: InstallJavaRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32, &str),
    ) -> Result<PathBuf, String> {
        let _ = (cancel, progress);
        expect(
            self.execute(NodeRequest::InstallJava(request))?,
            |reply| match reply {
                NodeReply::JavaPath(path) => Some(path),
                _ => None,
            },
        )
    }

    fn identity(&self) -> NodeIdentity {
        match self.execute(NodeRequest::Identity) {
            Ok(NodeReply::Identity(identity)) => identity,
            _ => NodeIdentity::local_default(),
        }
    }

    /// Cheap liveness and agent-version check. It does not touch server
    /// runtimes, files, statistics or schedules.
    fn health(&self) -> Result<NodeHealthInfo, String> {
        expect(self.execute(NodeRequest::Health)?, |reply| match reply {
            NodeReply::Health(info) => Some(info),
            _ => None,
        })
    }

    fn start(&self, request: StartRequest) -> Result<(), String> {
        expect(self.execute(NodeRequest::Start(request))?, |reply| {
            matches!(reply, NodeReply::Unit).then_some(())
        })
    }

    fn stop(&self, server_id: &str) -> StopOutcome {
        match self.execute(NodeRequest::Stop {
            server_id: server_id.to_string(),
        }) {
            Ok(NodeReply::Stopped(outcome)) => outcome,
            Ok(_) => StopOutcome::Failed("unexpected node reply".to_string()),
            Err(error) => StopOutcome::Failed(error),
        }
    }

    fn kill(&self, server_id: &str) -> Result<(), String> {
        expect(
            self.execute(NodeRequest::Kill {
                server_id: server_id.to_string(),
            })?,
            |reply| matches!(reply, NodeReply::Unit).then_some(()),
        )
    }

    fn send(&self, server_id: &str, command: &str) -> bool {
        matches!(
            self.execute(NodeRequest::Command {
                server_id: server_id.to_string(),
                command: command.to_string(),
            }),
            Ok(NodeReply::Delivered(true))
        )
    }

    fn send_and_wait(&self, server_id: &str, command: &str) -> Option<bool> {
        match self.execute(NodeRequest::CommandAndWait {
            server_id: server_id.to_string(),
            command: command.to_string(),
        }) {
            Ok(NodeReply::Confirmed(result)) => result,
            _ => None,
        }
    }

    fn status(&self, server_id: &str) -> Status {
        match self.execute(NodeRequest::Status {
            server_id: server_id.to_string(),
        }) {
            Ok(NodeReply::Status(status)) => status,
            _ => Status::Stopped,
        }
    }

    fn list_files(&self, root: &Path, relative: &Path) -> Result<Vec<FileEntry>, String> {
        expect(
            self.execute(NodeRequest::ListFiles {
                root: root.to_path_buf(),
                relative: relative.to_path_buf(),
            })?,
            |reply| match reply {
                NodeReply::Files(entries) => Some(entries),
                _ => None,
            },
        )
    }

    fn read_file(&self, root: &Path, relative: &Path) -> Result<String, String> {
        expect(
            self.execute(NodeRequest::ReadFile {
                root: root.to_path_buf(),
                relative: relative.to_path_buf(),
            })?,
            |reply| match reply {
                NodeReply::Text(text) => Some(text),
                _ => None,
            },
        )
    }

    fn write_file(
        &self,
        root: &Path,
        relative: &Path,
        original: &str,
        text: &str,
    ) -> Result<(), String> {
        expect(
            self.execute(NodeRequest::WriteFile {
                root: root.to_path_buf(),
                relative: relative.to_path_buf(),
                original: original.to_string(),
                text: text.to_string(),
            })?,
            |reply| matches!(reply, NodeReply::Unit).then_some(()),
        )
    }

    fn write_properties(
        &self,
        dir: &Path,
        properties: &crate::minecraft::Properties,
    ) -> Result<(), String> {
        expect(
            self.execute(NodeRequest::WriteProperties {
                dir: dir.to_path_buf(),
                properties: properties.clone(),
            })?,
            |reply| matches!(reply, NodeReply::Unit).then_some(()),
        )
    }

    fn create_folder(&self, root: &Path, relative: &Path, name: &str) -> Result<PathBuf, String> {
        expect(
            self.execute(NodeRequest::CreateFolder {
                root: root.to_path_buf(),
                relative: relative.to_path_buf(),
                name: name.to_string(),
            })?,
            |reply| match reply {
                NodeReply::Path(path) => Some(path),
                _ => None,
            },
        )
    }

    fn rename_entry(
        &self,
        root: &Path,
        relative: &Path,
        new_name: &str,
    ) -> Result<PathBuf, String> {
        expect(
            self.execute(NodeRequest::RenameEntry {
                root: root.to_path_buf(),
                relative: relative.to_path_buf(),
                new_name: new_name.to_string(),
            })?,
            |reply| match reply {
                NodeReply::Path(path) => Some(path),
                _ => None,
            },
        )
    }

    fn delete_file(&self, root: &Path, relative: &Path) -> Result<(), String> {
        expect(
            self.execute(NodeRequest::DeleteFile {
                root: root.to_path_buf(),
                relative: relative.to_path_buf(),
            })?,
            |reply| matches!(reply, NodeReply::Unit).then_some(()),
        )
    }

    fn extract_zip(
        &self,
        root: &Path,
        relative: &Path,
        destination: &Path,
    ) -> Result<crate::files::ZipExtractResult, String> {
        expect(
            self.execute(NodeRequest::ExtractZip {
                root: root.to_path_buf(),
                relative: relative.to_path_buf(),
                destination: destination.to_path_buf(),
            })?,
            |reply| match reply {
                NodeReply::Extracted(result) => Some(result),
                _ => None,
            },
        )
    }

    fn install_file(&self, request: InstallFileRequest) -> Result<(), String> {
        expect(self.execute(NodeRequest::InstallFile(request))?, |reply| {
            matches!(reply, NodeReply::Unit).then_some(())
        })
    }

    /// Downloads and installs one Modrinth version on the node. Only
    /// identifiers and options cross the node boundary.
    fn install_modrinth(
        &self,
        request: ModrinthInstallRequest,
    ) -> Result<ModrinthInstallResult, String> {
        expect(
            self.execute(NodeRequest::InstallModrinth(request))?,
            |reply| match reply {
                NodeReply::ModrinthInstalled(result) => Some(result),
                _ => None,
            },
        )
    }

    /// Deletes one server folder on the node after checking it is inside the
    /// node's own data folder.
    fn delete_server_folder(&self, server_dir: &Path) -> Result<(), String> {
        expect(
            self.execute(NodeRequest::DeleteServerFolder {
                server_dir: server_dir.to_path_buf(),
            })?,
            |reply| matches!(reply, NodeReply::Unit).then_some(()),
        )
    }

    /// Creates a new or empty folder on the node for a server move.
    fn ensure_server_folder(&self, dir: &Path) -> Result<(), String> {
        expect(
            self.execute(NodeRequest::EnsureServerFolder {
                dir: dir.to_path_buf(),
            })?,
            |reply| matches!(reply, NodeReply::Unit).then_some(()),
        )
    }

    /// Reads one bounded chunk of a file through the node. Path checks and
    /// size limits run on the node boundary.
    fn download_file_chunk(
        &self,
        root: &Path,
        relative: &Path,
        offset: u64,
        max_bytes: u32,
    ) -> Result<FileChunk, String> {
        expect(
            self.execute(NodeRequest::FileDownload {
                root: root.to_path_buf(),
                relative: relative.to_path_buf(),
                offset,
                max_bytes,
            })?,
            |reply| match reply {
                NodeReply::FileChunk(chunk) => Some(chunk),
                _ => None,
            },
        )
    }

    /// Writes one chunk of a chunked upload through the node. The node checks
    /// the path, the declared size and the chunk order before writing.
    fn upload_file_chunk(&self, request: FileUploadRequest) -> Result<u64, String> {
        expect(
            self.execute(NodeRequest::FileUpload(request))?,
            |reply| match reply {
                NodeReply::FileWritten(size) => Some(size),
                _ => None,
            },
        )
    }

    /// Creates a server on the node. The node does the folder setup and jar
    /// download and reports progress; cancellation stops the download.
    fn provision(
        &self,
        request: ProvisionRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32, &str),
    ) -> Result<ProvisionResult, String> {
        let _ = (cancel, progress);
        expect(
            self.execute(NodeRequest::Provision(request))?,
            |reply| match reply {
                NodeReply::Provisioned(result) => Some(result),
                _ => None,
            },
        )
    }

    /// Switches one stopped server's software or version on the node and
    /// returns the switch report. The node writes the backup and changes only
    /// the server folder.
    fn migrate_server(&self, request: MigrateRequest) -> Result<Report, String> {
        expect(
            self.execute(NodeRequest::MigrateServer(request))?,
            |reply| match reply {
                NodeReply::Migrated(report) => Some(*report),
                _ => None,
            },
        )
    }

    /// Explains a crash found in the server folder, when one exists.
    fn crash_explanation(&self, server_dir: &Path) -> Option<CrashExplanation> {
        match self.execute(NodeRequest::CrashExplanation {
            server_dir: server_dir.to_path_buf(),
        }) {
            Ok(NodeReply::Crash(explanation)) => explanation,
            _ => None,
        }
    }

    /// Current RAM use and folder size of one server.
    fn server_usage(&self, server_id: &str, server_dir: &Path) -> ServerUsageInfo {
        match self.execute(NodeRequest::ServerUsage {
            server_id: server_id.to_string(),
            server_dir: server_dir.to_path_buf(),
        }) {
            Ok(NodeReply::ServerUsage(usage)) => usage,
            _ => ServerUsageInfo::default(),
        }
    }

    /// Live disk, memory and CPU for this node.
    fn node_stats(&self) -> NodeStats {
        match self.execute(NodeRequest::NodeStats) {
            Ok(NodeReply::Stats(stats)) => stats,
            _ => NodeStats::default(),
        }
    }

    fn list_backups(&self, server_dir: &Path) -> Result<Vec<BackupInfo>, String> {
        expect(
            self.execute(NodeRequest::ListBackups {
                server_dir: server_dir.to_path_buf(),
            })?,
            |reply| match reply {
                NodeReply::Backups(backups) => Some(backups),
                _ => None,
            },
        )
    }

    fn create_backup(&self, request: BackupCreateRequest) -> Result<Created, String> {
        expect(
            self.execute(NodeRequest::CreateBackup(request))?,
            |reply| match reply {
                NodeReply::BackupCreated(created) => Some(created),
                _ => None,
            },
        )
    }

    fn restore_backup(&self, request: BackupRestoreRequest) -> Result<RestoreOutcome, String> {
        expect(
            self.execute(NodeRequest::RestoreBackup(request))?,
            |reply| match reply {
                NodeReply::Restored(outcome) => Some(outcome),
                _ => None,
            },
        )
    }

    /// Restores a backup with progress events. The node keeps a before-restore
    /// undo copy before replacing the world. Implementations that stream
    /// progress override this; the default keeps the plain request path.
    fn restore_backup_with_progress(
        &self,
        request: BackupRestoreRequest,
        progress: &mut dyn FnMut(f32, &str),
    ) -> Result<RestoreOutcome, String> {
        let _ = progress;
        self.restore_backup(request)
    }

    fn delete_backup(&self, path: &Path) -> Result<(), String> {
        expect(
            self.execute(NodeRequest::DeleteBackup {
                path: path.to_path_buf(),
            })?,
            |reply| matches!(reply, NodeReply::Unit).then_some(()),
        )
    }

    fn prune_backups(&self, request: BackupPruneRequest) -> Result<BackupRunOutcome, String> {
        expect(
            self.execute(NodeRequest::PruneBackups(request))?,
            |reply| match reply {
                NodeReply::PruneOutcome(outcome) => Some(outcome),
                _ => None,
            },
        )
    }

    fn scan_java(&self, servers: &[ServerConfig]) -> Vec<JavaInstall> {
        match self.execute(NodeRequest::ScanJava {
            servers: servers.to_vec(),
        }) {
            Ok(NodeReply::JavaInstalls(installs)) => installs,
            _ => Vec::new(),
        }
    }

    fn java_inventory(&self, servers: &[ServerConfig]) -> Vec<RuntimeEntry> {
        match self.execute(NodeRequest::JavaInventory {
            servers: servers.to_vec(),
        }) {
            Ok(NodeReply::JavaEntries(entries)) => entries,
            _ => Vec::new(),
        }
    }

    fn server_java_runtime(&self, server: &ServerConfig) -> Option<RuntimeInfo> {
        match self.execute(NodeRequest::ServerJavaRuntime {
            server: server.clone(),
        }) {
            Ok(NodeReply::JavaRuntime(info)) => info,
            _ => None,
        }
    }

    fn inspect_java(&self, root: &Path, major: Option<u32>) -> Option<RuntimeInfo> {
        match self.execute(NodeRequest::InspectJava {
            root: root.to_path_buf(),
            major,
        }) {
            Ok(NodeReply::JavaRuntime(info)) => info,
            _ => None,
        }
    }

    fn verify_java(&self, root: &Path, major: Option<u32>) -> Result<RuntimeInfo, String> {
        self.verify_java_with(root, major, false)
    }

    fn verify_java_quick(&self, root: &Path, major: Option<u32>) -> Result<RuntimeInfo, String> {
        self.verify_java_with(root, major, true)
    }

    fn verify_java_with(
        &self,
        root: &Path,
        major: Option<u32>,
        quick: bool,
    ) -> Result<RuntimeInfo, String> {
        expect(
            self.execute(NodeRequest::VerifyJava {
                root: root.to_path_buf(),
                major,
                quick,
            })?,
            |reply| match reply {
                NodeReply::VerifiedJava(info) => Some(info),
                _ => None,
            },
        )
    }

    fn all_server_java_runtimes(&self, servers: &[ServerConfig]) -> Vec<(String, RuntimeInfo)> {
        match self.execute(NodeRequest::AllServerJavaRuntimes {
            servers: servers.to_vec(),
        }) {
            Ok(NodeReply::ServerJavaRuntimes(entries)) => entries,
            _ => Vec::new(),
        }
    }

    fn shared_java_runtimes(&self) -> Vec<RuntimeInfo> {
        match self.execute(NodeRequest::SharedJavaRuntimes) {
            Ok(NodeReply::SharedJavaRuntimes(entries)) => entries,
            _ => Vec::new(),
        }
    }

    fn shared_unverified_java(&self) -> Vec<crate::java_runtime::UnverifiedCache> {
        match self.execute(NodeRequest::SharedUnverifiedJava) {
            Ok(NodeReply::SharedUnverifiedJava(entries)) => entries,
            _ => Vec::new(),
        }
    }

    fn remove_shared_java(&self, major: u32) -> Result<u64, String> {
        expect(
            self.execute(NodeRequest::RemoveSharedJava { major })?,
            |reply| match reply {
                NodeReply::Bytes(bytes) => Some(bytes),
                _ => None,
            },
        )
    }

    fn remove_server_java(&self, server: &ServerConfig) -> Result<u64, String> {
        expect(
            self.execute(NodeRequest::RemoveServerJava {
                server: server.clone(),
            })?,
            |reply| match reply {
                NodeReply::Bytes(bytes) => Some(bytes),
                _ => None,
            },
        )
    }

    fn normalize_schedules(&self, schedules: Scheduler, now: i64) -> (Scheduler, bool) {
        let fallback = schedules.clone();
        match self.execute(NodeRequest::NormalizeSchedules { schedules, now }) {
            Ok(NodeReply::Schedules {
                schedules, changed, ..
            }) => (schedules, changed),
            _ => (fallback, false),
        }
    }

    fn replace_schedule(&self, schedules: Scheduler, id: &str, next: ServerSchedules) -> Scheduler {
        match self.execute(NodeRequest::ReplaceSchedule {
            schedules,
            id: id.to_string(),
            next,
        }) {
            Ok(NodeReply::Schedules { schedules, .. }) => schedules,
            _ => Scheduler::default(),
        }
    }

    fn advance_schedules(
        &self,
        schedules: Scheduler,
        now: i64,
        statuses: &[(String, bool)],
    ) -> (Scheduler, Vec<ScheduleAction>) {
        let fallback = schedules.clone();
        match self.execute(NodeRequest::AdvanceSchedules {
            schedules,
            now,
            statuses: statuses.to_vec(),
        }) {
            Ok(NodeReply::Schedules {
                schedules, actions, ..
            }) => (schedules, actions),
            _ => (fallback, Vec::new()),
        }
    }

    fn record_backup_schedule(
        &self,
        schedules: Scheduler,
        id: &str,
        at: i64,
        outcome: RunOutcome,
        detail: String,
    ) -> Scheduler {
        let fallback = schedules.clone();
        match self.execute(NodeRequest::RecordBackupSchedule {
            schedules,
            id: id.to_string(),
            at,
            outcome,
            detail,
        }) {
            Ok(NodeReply::Schedules { schedules, .. }) => schedules,
            _ => fallback,
        }
    }

    fn record_restart_schedule(
        &self,
        schedules: Scheduler,
        id: &str,
        at: i64,
        result: RestartResult,
    ) -> Scheduler {
        let fallback = schedules.clone();
        match self.execute(NodeRequest::RecordRestartSchedule {
            schedules,
            id: id.to_string(),
            at,
            result,
        }) {
            Ok(NodeReply::Schedules { schedules, .. }) => schedules,
            _ => fallback,
        }
    }

    fn record_command_schedule(
        &self,
        schedules: Scheduler,
        id: &str,
        task_id: u64,
        at: i64,
        outcome: RunOutcome,
        detail: String,
    ) -> Scheduler {
        let fallback = schedules.clone();
        match self.execute(NodeRequest::RecordCommandSchedule {
            schedules,
            id: id.to_string(),
            task_id,
            at,
            outcome,
            detail,
        }) {
            Ok(NodeReply::Schedules { schedules, .. }) => schedules,
            _ => fallback,
        }
    }

    fn cleanup_java(&self, request: CleanupJavaRequest) -> Result<CleanupReport, String> {
        expect(
            self.execute(NodeRequest::CleanupJava(request))?,
            |reply| match reply {
                NodeReply::Cleanup(report) => Some(report),
                _ => None,
            },
        )
    }
}

pub(crate) fn expect<T>(
    reply: NodeReply,
    extract: impl FnOnce(NodeReply) -> Option<T>,
) -> Result<T, String> {
    extract(reply).ok_or_else(|| "the node returned an unexpected reply".to_string())
}
