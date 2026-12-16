//! Loopback client for the node interface.

use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::backup::RestoreOutcome;
use crate::node::local::LocalNode;
use crate::node::protocol::{
    InstallJavaRequest, NodeEnvelope, NodeMessage, NodeReply, NodeRequest, ProvisionRequest,
    ProvisionResult,
};
use crate::node::token::NodeToken;
use crate::node::Node;
use crate::runtime::Runtime;

static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

enum TokenState {
    Valid(NodeToken),
    Missing,
}

pub struct LoopbackClient {
    addr: SocketAddr,
    token: TokenState,
    backend: Option<Arc<LocalNode>>,
}

impl LoopbackClient {
    /// Connects only to a loopback address. Remote addresses are refused until
    /// the future authenticated transport exists.
    pub fn connect(addr: SocketAddr, token: NodeToken) -> Result<Self, String> {
        Self::validate_addr(addr)?;
        Ok(Self {
            addr,
            token: TokenState::Valid(token),
            backend: None,
        })
    }

    /// Creates a client with no token, used by the missing-token unit test.
    pub fn without_token(addr: SocketAddr) -> Result<Self, String> {
        Self::validate_addr(addr)?;
        Ok(Self {
            addr,
            token: TokenState::Missing,
            backend: None,
        })
    }

    /// Loopback client used by the desktop app. Runtime handles registered by
    /// the app are also attached to the embedded local node.
    pub fn embedded(
        addr: SocketAddr,
        token: NodeToken,
        backend: Arc<LocalNode>,
    ) -> Result<Self, String> {
        Self::validate_addr(addr)?;
        Ok(Self {
            addr,
            token: TokenState::Valid(token),
            backend: Some(backend),
        })
    }

    fn validate_addr(addr: SocketAddr) -> Result<(), String> {
        if !matches!(addr.ip(), IpAddr::V4(ip) if ip == std::net::Ipv4Addr::LOCALHOST) {
            return Err("the local node client only connects to 127.0.0.1".to_string());
        }
        Ok(())
    }

    fn token_value(&self) -> &str {
        match &self.token {
            TokenState::Valid(token) => token.as_str(),
            TokenState::Missing => "",
        }
    }

    fn open(&self, envelope: &NodeEnvelope) -> Result<TcpStream, String> {
        let mut stream = TcpStream::connect(self.addr)
            .map_err(|error| format!("could not connect to the local node: {error}"))?;
        stream
            .set_nodelay(true)
            .map_err(|error| format!("could not configure the node connection: {error}"))?;
        let line = serde_json::to_string(envelope)
            .map_err(|error| format!("could not encode the node request: {error}"))?;
        stream
            .write_all(line.as_bytes())
            .and_then(|()| stream.write_all(b"\n"))
            .and_then(|()| stream.flush())
            .map_err(|error| format!("could not send the node request: {error}"))?;
        Ok(stream)
    }

    fn read_result(stream: TcpStream) -> Result<NodeReply, String> {
        let reader = BufReader::new(stream);
        for line in reader.lines() {
            let line = line.map_err(|error| format!("could not read the node reply: {error}"))?;
            let message: NodeMessage = serde_json::from_str(&line)
                .map_err(|error| format!("the local node sent an invalid reply: {error}"))?;
            match message {
                NodeMessage::Progress { .. } => continue,
                NodeMessage::Result { ok, reply, error } => {
                    if ok {
                        return reply
                            .map(|reply| *reply)
                            .ok_or_else(|| "the node returned no reply".to_string());
                    }
                    return Err(error.unwrap_or_else(|| "the node request failed".to_string()));
                }
            }
        }
        Err("the node closed the connection without a reply".to_string())
    }

    fn stream_request(
        &self,
        request: NodeRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32, &str),
    ) -> Result<NodeReply, String> {
        let request_id = format!(
            "{}-{}",
            std::process::id(),
            NEXT_REQUEST_ID.fetch_add(1, Ordering::SeqCst)
        );
        let envelope = NodeEnvelope {
            token: self.token_value().to_string(),
            request_id: Some(request_id.clone()),
            cancel: None,
            request: Some(request),
        };
        let stream = self.open(&envelope)?;
        let read_stream = stream
            .try_clone()
            .map_err(|error| format!("could not read the node stream: {error}"))?;
        let (sender, receiver) = mpsc::channel::<NodeMessage>();
        thread::spawn(move || {
            let reader = BufReader::new(read_stream);
            for line in reader.lines() {
                let Ok(line) = line else {
                    break;
                };
                let Ok(message) = serde_json::from_str::<NodeMessage>(&line) else {
                    break;
                };
                let is_result = matches!(message, NodeMessage::Result { .. });
                if sender.send(message).is_err() || is_result {
                    break;
                }
            }
        });
        let mut cancel_sent = false;
        loop {
            if cancel.load(Ordering::SeqCst) && !cancel_sent {
                cancel_sent = true;
                self.send_cancel(&request_id);
            }
            match receiver.recv_timeout(Duration::from_millis(50)) {
                Ok(NodeMessage::Progress { fraction, message }) => progress(fraction, &message),
                Ok(NodeMessage::Result { ok, reply, error }) => {
                    if ok {
                        return reply
                            .map(|reply| *reply)
                            .ok_or_else(|| "the node returned no reply".to_string());
                    }
                    return Err(error.unwrap_or_else(|| "the node request failed".to_string()));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("the node closed the connection without a reply".to_string());
                }
            }
        }
    }

    fn send_cancel(&self, request_id: &str) {
        let envelope = NodeEnvelope {
            token: self.token_value().to_string(),
            request_id: None,
            cancel: Some(request_id.to_string()),
            request: None,
        };
        let Ok(mut stream) = TcpStream::connect(self.addr) else {
            return;
        };
        let Ok(line) = serde_json::to_string(&envelope) else {
            return;
        };
        let _ = stream.write_all(line.as_bytes());
        let _ = stream.write_all(b"\n");
        let _ = stream.flush();
    }
}

impl Node for LoopbackClient {
    fn set_identity(&self, identity: crate::node::NodeIdentity) {
        if let Some(backend) = &self.backend {
            backend.set_identity(identity);
        }
    }

    fn attach_runtime(&self, server_id: &str, runtime: Runtime) {
        if let Some(backend) = &self.backend {
            backend.attach_runtime(server_id, runtime);
        }
    }

    fn execute(&self, request: NodeRequest) -> Result<NodeReply, String> {
        let envelope = NodeEnvelope {
            token: self.token_value().to_string(),
            request_id: None,
            cancel: None,
            request: Some(request),
        };
        let stream = self.open(&envelope)?;
        Self::read_result(stream)
    }

    fn install_java(
        &self,
        request: InstallJavaRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32, &str),
    ) -> Result<PathBuf, String> {
        let reply = self.stream_request(NodeRequest::InstallJava(request), cancel, progress)?;
        match reply {
            NodeReply::JavaPath(path) => Ok(path),
            _ => Err("the node returned an unexpected Java reply".to_string()),
        }
    }

    fn restore_backup_with_progress(
        &self,
        request: crate::node::BackupRestoreRequest,
        progress: &mut dyn FnMut(f32, &str),
    ) -> Result<RestoreOutcome, String> {
        let cancel = AtomicBool::new(false);
        let reply = self.stream_request(NodeRequest::RestoreBackup(request), &cancel, progress)?;
        match reply {
            NodeReply::Restored(outcome) => Ok(outcome),
            _ => Err("the node returned an unexpected restore reply".to_string()),
        }
    }

    fn provision(
        &self,
        request: ProvisionRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32, &str),
    ) -> Result<ProvisionResult, String> {
        let reply = self.stream_request(NodeRequest::Provision(request), cancel, progress)?;
        match reply {
            NodeReply::Provisioned(result) => Ok(result),
            _ => Err("the node returned an unexpected provisioning reply".to_string()),
        }
    }
}
