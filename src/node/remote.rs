//! Client-side path for a server that runs on an enrolled remote node.
//!
//! [`RemoteNode`] implements the same [`Node`] trait as the local and loopback
//! nodes, but sends the job over the authenticated [`NodeTransport`]. Every
//! request and reply goes through the versioned wire protocol, so callers do
//! not need a second server-control path.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::node::enroll::{reply_from_wire, NodeTarget, NodeTransport};
use crate::node::wire::{reply_matches, WireOperation, WireRequest};
use crate::node::{Node, NodeReply, NodeRequest};
use crate::schedule;

/// Last contact information for one enrolled node. `online` is `None` until
/// the panel has contacted the node in this app session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodeContact {
    pub online: Option<bool>,
    pub last_contact: i64,
    pub last_error: Option<String>,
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
        state.insert(
            node_id.to_string(),
            NodeContact {
                online: Some(true),
                last_contact: at,
                last_error: None,
            },
        );
    }

    pub fn record_failure(&self, node_id: &str, error: &str) {
        let mut state = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let entry = state.entry(node_id.to_string()).or_default();
        entry.online = Some(false);
        entry.last_error = Some(error.to_string());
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
            NodeRequest::InstallFile(request) => Ok(WireOperation::InstallFile(request)),
            NodeRequest::ListBackups { server_dir } => Ok(WireOperation::BackupList { server_dir }),
            NodeRequest::CreateBackup(request) => Ok(WireOperation::BackupCreate(request)),
            NodeRequest::RestoreBackup(request) => Ok(WireOperation::BackupRestore(request)),
            NodeRequest::DeleteBackup { path } => Ok(WireOperation::DeleteBackup { path }),
            NodeRequest::PruneBackups(request) => Ok(WireOperation::PruneBackups(request)),
            _ => Err("this operation is only available on the local node".to_string()),
        }
    }
}

impl Node for RemoteNode {
    fn execute(&self, request: NodeRequest) -> Result<NodeReply, String> {
        let operation = Self::operation(request)?;
        let wire_request = WireRequest::new(operation.clone());
        let response = match self.transport.call(
            &self.target,
            &self.node_token_hash,
            &self.panel_token,
            &wire_request,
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
        if !reply_matches(&operation, &reply) {
            let error = "the remote node returned an unexpected reply".to_string();
            self.health.record_failure(&self.node_id, &error);
            return Err(error);
        }
        self.health
            .record_success(&self.node_id, schedule::unix_now());
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::enroll::{EnrollmentRequest, EnrollmentResponse, NodeTarget, NodeTransport};
    use crate::node::wire::WireResponse;
    use crate::node::ConsoleLine;
    use std::collections::VecDeque;
    use std::sync::Arc;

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
}
