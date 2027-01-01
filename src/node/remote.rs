//! Client-side path for a server that runs on an enrolled remote node.
//!
//! [`RemoteNode`] implements the same [`Node`] trait as the local and loopback
//! nodes, but sends the job over the authenticated [`NodeTransport`]. Every
//! request and reply goes through the versioned wire protocol, so callers do
//! not need a second server-control path.

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::backup::RestoreOutcome;
use crate::node::enroll::{reply_from_wire, NodeTarget, NodeTransport};
use crate::node::wire::{reply_matches, WireOperation, WireRequest};
use crate::node::{Node, NodeReply, NodeRequest, ProvisionRequest, ProvisionResult};
use crate::schedule;

/// Last contact information for one enrolled node. `online` is `None` until
/// the panel has contacted the node in this app session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodeContact {
    pub online: Option<bool>,
    /// Last successful answer (unix seconds).
    pub last_contact: i64,
    /// Last check attempt, successful or not (unix seconds).
    pub last_attempt: i64,
    /// When the node was first observed offline. This is the last successful
    /// contact when one exists, otherwise the first failed check.
    pub offline_since: i64,
    pub last_error: Option<String>,
    /// Consecutive failed probes. A success resets this to zero.
    pub failures: u32,
    /// Agent version reported by the last health reply.
    pub agent_version: String,
    pub protocol_version: u32,
}

/// Shared health tracker updated by remote node calls and node probes.
#[derive(Default)]
pub struct NodeHealth {
    inner: Mutex<HashMap<String, NodeContact>>,
}

impl NodeHealth {
    pub fn contact(&self, node_id: &str) -> Option<NodeContact> {
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(node_id)
            .cloned()
    }

    pub fn record_success(&self, node_id: &str, at: i64) {
        let mut state = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let previous = state.get(node_id).cloned().unwrap_or_default();
        state.insert(
            node_id.to_string(),
            NodeContact {
                online: Some(true),
                last_contact: at,
                last_attempt: at,
                offline_since: 0,
                last_error: None,
                failures: 0,
                agent_version: previous.agent_version,
                protocol_version: previous.protocol_version,
            },
        );
    }

    /// Records a successful health reply and keeps the reported agent version.
    pub fn record_health_success(
        &self,
        node_id: &str,
        at: i64,
        info: &crate::node::NodeHealthInfo,
    ) {
        self.record_success(node_id, at);
        let mut state = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(entry) = state.get_mut(node_id) {
            entry.agent_version = info.agent_version.clone();
            entry.protocol_version = info.protocol_version;
        }
    }

    pub fn record_failure(&self, node_id: &str, error: &str) {
        self.record_failure_at(node_id, error, schedule::unix_now());
    }

    pub fn record_failure_at(&self, node_id: &str, error: &str, at: i64) {
        let mut state = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let entry = state.entry(node_id.to_string()).or_default();
        if entry.online != Some(false) {
            entry.offline_since = if entry.last_contact > 0 {
                entry.last_contact
            } else {
                at
            };
        }
        entry.online = Some(false);
        entry.last_attempt = at;
        entry.last_error = Some(error.to_string());
        entry.failures = entry.failures.saturating_add(1);
    }

    /// Delay before the next automatic probe after failures: 1s, 2s, 5s, 10s
    /// and at most 30s. Healthy nodes are checked every five seconds.
    pub fn probe_backoff(&self, node_id: &str) -> Duration {
        let failures = self
            .contact(node_id)
            .map(|contact| contact.failures)
            .unwrap_or(0);
        let secs = match failures {
            0 => 5,
            1 => 1,
            2 => 2,
            3 => 5,
            4 => 10,
            _ => 30,
        };
        Duration::from_secs(secs)
    }

    /// True when the node is due for a periodic health check at `now` (unix
    /// seconds). Failed nodes use the reconnect backoff; healthy nodes use the
    /// normal five-second cadence.
    pub fn is_probe_due(&self, node_id: &str, now: i64) -> bool {
        let Some(contact) = self.contact(node_id) else {
            return true;
        };
        if contact.last_attempt <= 0 {
            return true;
        }
        now.saturating_sub(contact.last_attempt) >= self.probe_backoff(node_id).as_secs() as i64
    }

    pub fn snapshot(&self) -> HashMap<String, NodeContact> {
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

/// A [`Node`] implementation that sends all supported operations to one remote
/// node over its pinned TLS transport.
pub struct RemoteNode {
    node_id: String,
    health: Arc<NodeHealth>,
    transport: Arc<dyn NodeTransport>,
    target: NodeTarget,
    node_token_hash: String,
    panel_token: String,
}

impl RemoteNode {
    pub fn new(
        node_id: impl Into<String>,
        health: Arc<NodeHealth>,
        transport: Arc<dyn NodeTransport>,
        target: NodeTarget,
        node_token_hash: impl Into<String>,
        panel_token: impl Into<String>,
    ) -> Self {
        Self {
            node_id: node_id.into(),
            health,
            transport,
            target,
            node_token_hash: node_token_hash.into(),
            panel_token: panel_token.into(),
        }
    }

    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    fn operation(request: NodeRequest) -> Result<WireOperation, String> {
        match request {
            NodeRequest::Health => Ok(WireOperation::Health),
            NodeRequest::Start(request) => Ok(WireOperation::Start(request)),
            NodeRequest::Stop { server_id } => Ok(WireOperation::Stop { server_id }),
            NodeRequest::Kill { server_id } => Ok(WireOperation::Kill { server_id }),
            NodeRequest::Command { server_id, command } => {
                Ok(WireOperation::Command { server_id, command })
            }
            NodeRequest::CommandAndWait { server_id, command } => {
                Ok(WireOperation::CommandAndWait { server_id, command })
            }
            NodeRequest::Status { server_id } => Ok(WireOperation::Status { server_id }),
            NodeRequest::Console {
                server_id,
                after_seq,
            } => Ok(WireOperation::Console {
                server_id,
                after_seq,
            }),
            NodeRequest::Players { server_id } => Ok(WireOperation::Players { server_id }),
            NodeRequest::ListFiles { root, relative } => {
                Ok(WireOperation::FileList { root, relative })
            }
            NodeRequest::ReadFile { root, relative } => {
                Ok(WireOperation::FileRead { root, relative })
            }
            NodeRequest::WriteFile {
                root,
                relative,
                original,
                text,
            } => Ok(WireOperation::FileWrite {
                root,
                relative,
                original,
                text,
            }),
            NodeRequest::WriteProperties { dir, properties } => {
                Ok(WireOperation::WriteProperties { dir, properties })
            }
            NodeRequest::CreateFolder {
                root,
                relative,
                name,
            } => Ok(WireOperation::CreateFolder {
                root,
                relative,
                name,
            }),
            NodeRequest::RenameEntry {
                root,
                relative,
                new_name,
            } => Ok(WireOperation::RenameEntry {
                root,
                relative,
                new_name,
            }),
            NodeRequest::DeleteFile { root, relative } => {
                Ok(WireOperation::DeleteFile { root, relative })
            }
            NodeRequest::ExtractZip {
                root,
                relative,
                destination,
            } => Ok(WireOperation::ExtractZip {
                root,
                relative,
                destination,
            }),
            NodeRequest::InstallFile(request) => Ok(WireOperation::InstallFile(request)),
            NodeRequest::InstallModrinth(request) => Ok(WireOperation::InstallModrinth(request)),
            NodeRequest::FileDownload {
                root,
                relative,
                offset,
                max_bytes,
            } => Ok(WireOperation::FileDownload {
                root,
                relative,
                offset,
                max_bytes,
            }),
            NodeRequest::FileUpload(request) => Ok(WireOperation::FileUpload(request)),
            NodeRequest::Provision(request) => Ok(WireOperation::Provision(request)),
            NodeRequest::MigrateServer(request) => Ok(WireOperation::MigrateServer(request)),
            NodeRequest::CrashExplanation { server_dir } => {
                Ok(WireOperation::CrashExplanation { server_dir })
            }
            NodeRequest::DeleteServerFolder { server_dir } => {
                Ok(WireOperation::DeleteServerFolder { server_dir })
            }
            NodeRequest::EnsureServerFolder { dir } => {
                Ok(WireOperation::EnsureServerFolder { dir })
            }
            NodeRequest::NodeStats => Ok(WireOperation::NodeStats),
            NodeRequest::ServerUsage {
                server_id,
                server_dir,
            } => Ok(WireOperation::ServerUsage {
                server_id,
                server_dir,
            }),
            NodeRequest::ListBackups { server_dir } => Ok(WireOperation::BackupList { server_dir }),
            NodeRequest::CreateBackup(request) => Ok(WireOperation::BackupCreate(request)),
            NodeRequest::RestoreBackup(request) => Ok(WireOperation::BackupRestore(request)),
            NodeRequest::DeleteBackup { path } => Ok(WireOperation::DeleteBackup { path }),
            NodeRequest::PruneBackups(request) => Ok(WireOperation::PruneBackups(request)),
            NodeRequest::DiscordBotConfigure {
                token,
                content,
                servers,
                addresses,
            } => Ok(WireOperation::DiscordBotConfigure {
                token,
                content,
                servers,
                addresses,
            }),
            _ => Err("this operation is only available on the local node".to_string()),
        }
    }
}

impl RemoteNode {
    fn call_operation(
        &self,
        operation: &WireOperation,
        progress: &mut dyn FnMut(f32, &str),
    ) -> Result<NodeReply, String> {
        let wire_request = WireRequest::new(operation.clone());
        let response = match self.transport.call_with_progress(
            &self.target,
            &self.node_token_hash,
            &self.panel_token,
            &wire_request,
            progress,
        ) {
            Ok(response) => response,
            Err(error) => {
                self.health.record_failure(&self.node_id, &error);
                return Err(error);
            }
        };
        if !response.ok {
            // The node answered through its authenticated protocol, so it is
            // online; only the requested operation failed.
            self.health
                .record_success(&self.node_id, schedule::unix_now());
            return Err(response
                .error
                .unwrap_or_else(|| "the node request failed".to_string()));
        }
        let reply = match reply_from_wire(response) {
            Ok(reply) => reply,
            Err(error) => {
                self.health.record_failure(&self.node_id, &error);
                return Err(error);
            }
        };
        if !reply_matches(operation, &reply) {
            let error = "the remote node returned an unexpected reply".to_string();
            self.health.record_failure(&self.node_id, &error);
            return Err(error);
        }
        self.health
            .record_success(&self.node_id, schedule::unix_now());
        Ok(reply)
    }
}

impl Node for RemoteNode {
    fn execute(&self, request: NodeRequest) -> Result<NodeReply, String> {
        let operation = Self::operation(request)?;
        self.call_operation(&operation, &mut |_, _| {})
    }

    fn restore_backup_with_progress(
        &self,
        request: crate::node::BackupRestoreRequest,
        progress: &mut dyn FnMut(f32, &str),
    ) -> Result<RestoreOutcome, String> {
        progress(0.05, "Contacting the node");
        let operation = WireOperation::BackupRestore(request);
        let reply = self.call_operation(&operation, progress)?;
        match reply {
            NodeReply::Restored(outcome) => {
                progress(1.0, "Restore finished");
                Ok(outcome)
            }
            _ => Err("the remote node returned an unexpected restore reply".to_string()),
        }
    }

    fn provision(
        &self,
        request: ProvisionRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32, &str),
    ) -> Result<ProvisionResult, String> {
        let _ = cancel;
        progress(0.05, "Contacting the node");
        let operation = WireOperation::Provision(request);
        let reply = self.call_operation(&operation, progress)?;
        match reply {
            NodeReply::Provisioned(result) => {
                progress(1.0, "Server folder ready");
                Ok(result)
            }
            _ => Err("the remote node returned an unexpected provisioning reply".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loader::ServerFlavor;
    use crate::node::enroll::{EnrollmentRequest, EnrollmentResponse, NodeTarget, NodeTransport};
    use crate::node::wire::WireResponse;
    use crate::node::{ConsoleLine, FileChunk, FileUploadRequest, NodeStats};
    use std::collections::VecDeque;
    use std::path::Path;
    use std::sync::Arc;

    #[test]
    fn node_health_backs_off_after_failures_and_resets_on_success() {
        let health = NodeHealth::default();
        assert_eq!(health.probe_backoff("node-1"), Duration::from_secs(5));
        health.record_failure_at("node-1", "timeout", 100);
        assert_eq!(health.probe_backoff("node-1"), Duration::from_secs(1));
        assert_eq!(health.contact("node-1").unwrap().offline_since, 100);
        health.record_failure_at("node-1", "timeout", 101);
        assert_eq!(health.probe_backoff("node-1"), Duration::from_secs(2));
        assert_eq!(
            health.contact("node-1").unwrap().offline_since,
            100,
            "repeated failures must keep the first offline time"
        );
        health.record_failure_at("node-1", "timeout", 103);
        assert_eq!(health.probe_backoff("node-1"), Duration::from_secs(5));
        health.record_failure_at("node-1", "timeout", 108);
        assert_eq!(health.probe_backoff("node-1"), Duration::from_secs(10));
        health.record_failure_at("node-1", "timeout", 118);
        assert_eq!(health.probe_backoff("node-1"), Duration::from_secs(30));
        health.record_failure_at("node-1", "timeout", 148);
        assert_eq!(health.probe_backoff("node-1"), Duration::from_secs(30));
        assert_eq!(health.contact("node-1").unwrap().failures, 6);
        health.record_health_success(
            "node-1",
            160,
            &crate::node::NodeHealthInfo {
                agent_version: "0.4.1".to_string(),
                protocol_version: 1,
            },
        );
        let contact = health.contact("node-1").unwrap();
        assert_eq!(contact.failures, 0);
        assert_eq!(contact.online, Some(true));
        assert_eq!(contact.last_contact, 160);
        assert_eq!(contact.offline_since, 0);
        assert_eq!(contact.agent_version, "0.4.1");
        assert_eq!(health.probe_backoff("node-1"), Duration::from_secs(5));
    }

    #[test]
    fn node_health_keeps_the_last_success_as_offline_since() {
        let health = NodeHealth::default();
        health.record_success("node-1", 1_000);
        health.record_failure_at("node-1", "timeout", 1_010);
        let contact = health.contact("node-1").unwrap();
        assert_eq!(contact.online, Some(false));
        assert_eq!(contact.last_contact, 1_000);
        assert_eq!(contact.offline_since, 1_000);
        assert!(health.contact("node-1").unwrap().last_attempt >= 1_010);
        assert!(!health.is_probe_due("node-1", 1_010));
        assert!(health.is_probe_due("node-1", 1_011));
    }

    #[derive(Default)]
    struct QueueTransport {
        calls: Mutex<Vec<WireOperation>>,
        replies: Mutex<VecDeque<Result<WireResponse, String>>>,
    }

    impl QueueTransport {
        fn push(&self, reply: Result<WireResponse, String>) {
            self.replies.lock().unwrap().push_back(reply);
        }
        fn calls(&self) -> Vec<WireOperation> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl NodeTransport for QueueTransport {
        fn enroll(
            &self,
            _target: &NodeTarget,
            _request: &EnrollmentRequest,
        ) -> Result<EnrollmentResponse, String> {
            Err("not used".to_string())
        }

        fn call(
            &self,
            _target: &NodeTarget,
            _node_token_hash: &str,
            _panel_token: &str,
            request: &WireRequest,
        ) -> Result<WireResponse, String> {
            self.calls.lock().unwrap().push(request.operation.clone());
            self.replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err("no scripted reply".to_string()))
        }
    }

    fn target() -> NodeTarget {
        NodeTarget {
            address: "https://node.example.test:38412".to_string(),
            certificate_fingerprint: "ab".repeat(32),
        }
    }

    fn remote(transport: Arc<QueueTransport>, health: Arc<NodeHealth>) -> RemoteNode {
        RemoteNode::new("node-1", health, transport, target(), "hash", "panel")
    }

    #[test]
    fn remote_node_routes_console_players_files_and_backups_and_tracks_health() {
        let transport = Arc::new(QueueTransport::default());
        let health = Arc::new(NodeHealth::default());
        let node = remote(Arc::clone(&transport), Arc::clone(&health));
        transport.push(Ok(WireResponse::ok(NodeReply::Status(
            crate::runtime::Status::Running,
        ))));
        assert!(matches!(
            node.execute(NodeRequest::Status {
                server_id: "srv".to_string()
            })
            .unwrap(),
            NodeReply::Status(crate::runtime::Status::Running)
        ));
        let contact = health.contact("node-1").unwrap();
        assert_eq!(contact.online, Some(true));
        assert!(contact.last_contact > 0);

        transport.push(Ok(WireResponse::ok(NodeReply::Console {
            lines: vec![ConsoleLine {
                seq: 7,
                kind: crate::runtime::LogKind::Info,
                text: "hello".to_string(),
            }],
            cursor: 7,
            reset: false,
        })));
        assert!(matches!(
            node.execute(NodeRequest::Console {
                server_id: "srv".to_string(),
                after_seq: 5,
            })
            .unwrap(),
            NodeReply::Console { cursor: 7, .. }
        ));
        transport.push(Ok(WireResponse::ok(NodeReply::Players {
            players: vec![crate::runtime::Player {
                name: "Steve".to_string(),
                joined: "12:00:00".to_string(),
            }],
            online_count: Some(1),
            refused: Vec::new(),
        })));
        assert!(matches!(
            node.execute(NodeRequest::Players {
                server_id: "srv".to_string()
            })
            .unwrap(),
            NodeReply::Players { .. }
        ));
        transport.push(Ok(WireResponse::ok(NodeReply::Files(Vec::new()))));
        assert!(node
            .list_files(std::path::Path::new("/srv"), std::path::Path::new(""))
            .is_ok());
        transport.push(Ok(WireResponse::ok(NodeReply::Path(
            std::path::PathBuf::from("/srv/plugins"),
        ))));
        assert!(node
            .create_folder(
                std::path::Path::new("/srv"),
                std::path::Path::new(""),
                "plugins"
            )
            .is_ok());
        transport.push(Ok(WireResponse::ok(NodeReply::Backups(Vec::new()))));
        assert!(node
            .list_backups(std::path::Path::new("/srv"))
            .unwrap()
            .is_empty());
        transport.push(Ok(WireResponse::ok(NodeReply::Unit)));
        assert!(node
            .delete_backup(std::path::Path::new("/srv/backups/a.zip"))
            .is_ok());

        let calls = transport.calls();
        assert_eq!(calls.len(), 7);
        assert!(matches!(&calls[0], WireOperation::Status { server_id } if server_id == "srv"));
        assert!(matches!(
            &calls[1],
            WireOperation::Console {
                server_id,
                after_seq: 5
            } if server_id == "srv"
        ));
        assert!(matches!(&calls[2], WireOperation::Players { .. }));
        assert!(matches!(&calls[3], WireOperation::FileList { .. }));
        assert!(matches!(&calls[4], WireOperation::CreateFolder { .. }));
        assert!(matches!(&calls[5], WireOperation::BackupList { .. }));
        assert!(matches!(&calls[6], WireOperation::DeleteBackup { .. }));
    }

    #[test]
    fn remote_application_errors_keep_the_node_online_and_transport_errors_mark_it_offline() {
        let transport = Arc::new(QueueTransport::default());
        let health = Arc::new(NodeHealth::default());
        let node = remote(Arc::clone(&transport), Arc::clone(&health));
        transport.push(Ok(WireResponse::error("no such file")));
        let error = node
            .read_file(
                std::path::Path::new("/srv"),
                std::path::Path::new("missing"),
            )
            .unwrap_err();
        assert!(error.contains("no such file"), "{error}");
        let contact = health.contact("node-1").unwrap();
        assert_eq!(contact.online, Some(true));
        assert_eq!(contact.last_error, None);

        transport.push(Err("connection refused".to_string()));
        node.execute(NodeRequest::Status {
            server_id: "srv".to_string(),
        })
        .unwrap_err();
        let contact = health.contact("node-1").unwrap();
        assert_eq!(contact.online, Some(false));
        assert_eq!(contact.last_error.as_deref(), Some("connection refused"));
    }

    #[test]
    fn remote_node_refuses_local_only_operations_without_calling_the_transport() {
        let transport = Arc::new(QueueTransport::default());
        let health = Arc::new(NodeHealth::default());
        let node = remote(Arc::clone(&transport), health);
        let error = node.execute(NodeRequest::Identity).unwrap_err();
        assert!(error.contains("local node"), "{error}");
        assert!(transport.calls().is_empty());
    }

    #[test]
    fn remote_node_maps_chunked_files_stats_and_provisioning() {
        let transport = Arc::new(QueueTransport::default());
        let health = Arc::new(NodeHealth::default());
        let node = remote(Arc::clone(&transport), Arc::clone(&health));
        transport.push(Ok(WireResponse::ok(NodeReply::FileChunk(FileChunk {
            offset: 0,
            total: 3,
            data: "YWJj".to_string(),
            eof: true,
        }))));
        let chunk = node
            .download_file_chunk(Path::new("/srv"), Path::new("a.txt"), 0, 1024)
            .unwrap();
        assert_eq!(chunk.total, 3);
        assert!(chunk.eof);
        transport.push(Ok(WireResponse::ok(NodeReply::FileWritten(3))));
        let size = node
            .upload_file_chunk(FileUploadRequest {
                root: Path::new("/srv").to_path_buf(),
                relative: Path::new("a.txt").to_path_buf(),
                upload_id: "0123456789abcdef".to_string(),
                offset: 0,
                total: 3,
                data: "YWJj".to_string(),
                last: true,
            })
            .unwrap();
        assert_eq!(size, 3);
        transport.push(Ok(WireResponse::ok(NodeReply::Stats(NodeStats {
            cpu_percent: Some(5.0),
            memory_used_bytes: Some(1),
            memory_total_bytes: Some(2),
            disk_free_bytes: Some(3),
            disk_total_bytes: Some(9),
            cpu_cores: Some(4),
        }))));
        assert_eq!(node.node_stats().disk_free_bytes, Some(3));
        transport.push(Ok(WireResponse::ok(NodeReply::Provisioned(
            ProvisionResult {
                server_id: "srv".to_string(),
                dir: Path::new("/srv/new").to_path_buf(),
                software: ServerFlavor::Paper,
                version: "1.21.4".to_string(),
                jar: "server.jar".to_string(),
                port: 25565,
                memory_mb: 2048,
                launch_args: String::new(),
            },
        ))));
        let mut progress = Vec::new();
        let result = node
            .provision(
                ProvisionRequest {
                    server_id: "srv".to_string(),
                    name: "New".to_string(),
                    dir: Path::new("/srv/new").to_path_buf(),
                    software: ServerFlavor::Paper,
                    version: "1.21.4".to_string(),
                    port: 25565,
                    memory_mb: 2048,
                    players: 20,
                    motd: "New".to_string(),
                    accept_eula: true,
                },
                &AtomicBool::new(false),
                &mut |fraction, message| progress.push((fraction, message.to_string())),
            )
            .unwrap();
        assert_eq!(result.port, 25565);
        assert!(progress
            .iter()
            .any(|(fraction, message)| *fraction == 0.05 && message == "Contacting the node"));
        assert!(progress
            .iter()
            .any(|(fraction, message)| *fraction == 1.0 && message == "Server folder ready"));
        let calls = transport.calls();
        assert_eq!(calls.len(), 4);
        assert!(matches!(&calls[0], WireOperation::FileDownload { .. }));
        assert!(matches!(&calls[1], WireOperation::FileUpload(_)));
        assert!(matches!(&calls[2], WireOperation::NodeStats));
        assert!(matches!(&calls[3], WireOperation::Provision(_)));
    }
}
