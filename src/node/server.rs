//! Loopback-only node listener.
//!
//! The bind path accepts only `127.0.0.1`; every other address is rejected
//! before any bind call is made. The listener never adds a firewall rule.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::node::local::LocalNode;
use crate::node::protocol::{NodeEnvelope, NodeMessage, NodeRequest};
use crate::node::token::NodeToken;
use crate::node::Node;

pub const DEFAULT_NODE_PORT: u16 = 38412;
const ACCEPT_PAUSE: Duration = Duration::from_millis(20);

pub struct NodeServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

struct ServerState {
    local: Arc<LocalNode>,
    token: NodeToken,
    cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

impl NodeServer {
    /// Binds the node listener on `127.0.0.1` only and starts its accept loop.
    pub fn start(local: Arc<LocalNode>, token: NodeToken, port: u16) -> Result<Self, String> {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        Self::start_with(local, token, addr, TcpListener::bind)
    }

    /// Bind seam used by the guard test. A non-loopback address is rejected
    /// before `binder` is called.
    fn start_with<F>(
        local: Arc<LocalNode>,
        token: NodeToken,
        addr: SocketAddr,
        binder: F,
    ) -> Result<Self, String>
    where
        F: FnOnce(SocketAddr) -> std::io::Result<TcpListener>,
    {
        if addr.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) {
            return Err(
                "the node agent only listens on the loopback address 127.0.0.1".to_string(),
            );
        }
        let listener = binder(addr)
            .map_err(|error| format!("could not bind the node listener on {addr}: {error}"))?;
        let bound = listener
            .local_addr()
            .map_err(|error| format!("could not read the node listener address: {error}"))?;
        if bound.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) {
            return Err("the node listener is not bound to 127.0.0.1".to_string());
        }
        listener
            .set_nonblocking(true)
            .map_err(|error| format!("could not configure the node listener: {error}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let state = Arc::new(ServerState {
            local,
            token,
            cancels: Mutex::new(HashMap::new()),
        });
        let loop_stop = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("crafthost-node".to_string())
            .spawn(move || accept_loop(listener, state, loop_stop))
            .map_err(|error| format!("could not start the node listener thread: {error}"))?;
        Ok(Self {
            addr: bound,
            stop,
            thread: Some(thread),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Keeps the foreground `crafthost node` process alive until it is stopped.
    pub fn wait_forever(self) -> ! {
        loop {
            thread::park();
        }
    }
}

impl Drop for NodeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn accept_loop(listener: TcpListener, state: Arc<ServerState>, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                let state = Arc::clone(&state);
                let _ = thread::Builder::new()
                    .name("crafthost-node-conn".to_string())
                    .spawn(move || handle_connection(stream, state));
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_PAUSE);
            }
            Err(_) => {
                thread::sleep(ACCEPT_PAUSE);
            }
        }
    }
}

fn write_message(stream: &mut TcpStream, message: &NodeMessage) {
    if let Ok(line) = serde_json::to_string(message) {
        let _ = stream.write_all(line.as_bytes());
        let _ = stream.write_all(b"\n");
        let _ = stream.flush();
    }
}

fn handle_connection(stream: TcpStream, state: Arc<ServerState>) {
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let envelope: NodeEnvelope = match serde_json::from_str(&line) {
        Ok(envelope) => envelope,
        Err(_) => {
            write_message(&mut writer, &NodeMessage::error("invalid node request"));
            return;
        }
    };
    if !state.token.verify(&envelope.token) {
        write_message(&mut writer, &NodeMessage::error("unauthorized"));
        return;
    }
    if let Some(cancel_id) = envelope.cancel {
        let flag = state
            .cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&cancel_id)
            .cloned();
        if let Some(flag) = flag {
            flag.store(true, Ordering::SeqCst);
        }
        write_message(&mut writer, &NodeMessage::ok(crate::node::NodeReply::Unit));
        return;
    }
    let Some(request) = envelope.request else {
        write_message(&mut writer, &NodeMessage::error("missing node request"));
        return;
    };

    if let NodeRequest::InstallJava(request) = request {
        let cancel = Arc::new(AtomicBool::new(false));
        let request_id = envelope.request_id;
        if let Some(id) = &request_id {
            state
                .cancels
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.clone(), Arc::clone(&cancel));
        }
        let mut progress_writer = match writer.try_clone() {
            Ok(stream) => stream,
            Err(error) => {
                write_message(
                    &mut writer,
                    &NodeMessage::error(format!("could not prepare the node response: {error}")),
                );
                return;
            }
        };
        let result =
            state
                .local
                .install_java(request, cancel.as_ref(), &mut |fraction, message| {
                    write_message(
                        &mut progress_writer,
                        &NodeMessage::Progress {
                            fraction,
                            message: message.to_string(),
                        },
                    );
                });
        if let Some(id) = request_id {
            state
                .cancels
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
        }
        match result {
            Ok(path) => write_message(
                &mut writer,
                &NodeMessage::ok(crate::node::NodeReply::JavaPath(path)),
            ),
            Err(error) => write_message(&mut writer, &NodeMessage::error(error)),
        }
        return;
    }

    if let NodeRequest::RestoreBackup(request) = request {
        let mut progress_writer = match writer.try_clone() {
            Ok(stream) => stream,
            Err(error) => {
                write_message(
                    &mut writer,
                    &NodeMessage::error(format!("could not prepare the node response: {error}")),
                );
                return;
            }
        };
        let result = state
            .local
            .restore_backup_with_progress(request, &mut |fraction, message| {
                write_message(
                    &mut progress_writer,
                    &NodeMessage::Progress {
                        fraction,
                        message: message.to_string(),
                    },
                );
            });
        match result {
            Ok(outcome) => write_message(
                &mut writer,
                &NodeMessage::ok(crate::node::NodeReply::Restored(outcome)),
            ),
            Err(error) => write_message(&mut writer, &NodeMessage::error(error)),
        }
        return;
    }

    if let NodeRequest::Provision(request) = request {
        let cancel = Arc::new(AtomicBool::new(false));
        let request_id = envelope.request_id;
        if let Some(id) = &request_id {
            state
                .cancels
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.clone(), Arc::clone(&cancel));
        }
        let mut progress_writer = match writer.try_clone() {
            Ok(stream) => stream,
            Err(error) => {
                write_message(
                    &mut writer,
                    &NodeMessage::error(format!("could not prepare the node response: {error}")),
                );
                return;
            }
        };
        let result = state
            .local
            .provision(request, cancel.as_ref(), &mut |fraction, message| {
                write_message(
                    &mut progress_writer,
                    &NodeMessage::Progress {
                        fraction,
                        message: message.to_string(),
                    },
                );
            });
        if let Some(id) = request_id {
            state
                .cancels
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
        }
        match result {
            Ok(provisioned) => write_message(
                &mut writer,
                &NodeMessage::ok(crate::node::NodeReply::Provisioned(provisioned)),
            ),
            Err(error) => write_message(&mut writer, &NodeMessage::error(error)),
        }
        return;
    }

    match state.local.execute(request) {
        Ok(reply) => write_message(&mut writer, &NodeMessage::ok(reply)),
        Err(error) => write_message(&mut writer, &NodeMessage::error(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn non_loopback_bind_is_rejected_before_any_bind_attempt() {
        let ctx = egui::Context::default();
        let local = Arc::new(LocalNode::new(
            &ctx,
            crate::node::NodeIdentity::local_default(),
            std::env::temp_dir().join("crafthost-node-bind-test"),
        ));
        for addr in ["0.0.0.0:0", "192.168.1.20:0", "[::]:0", "[::1]:0"] {
            let attempted = AtomicBool::new(false);
            let result = NodeServer::start_with(
                Arc::clone(&local),
                NodeToken::from_value(&"a".repeat(64)),
                addr.parse().unwrap(),
                |_| {
                    attempted.store(true, Ordering::SeqCst);
                    Err(std::io::Error::other("must not be called"))
                },
            );
            assert!(result.is_err(), "{addr} must be rejected");
            assert!(
                !attempted.load(Ordering::SeqCst),
                "{addr} must not reach the bind call"
            );
        }
    }

    #[test]
    fn loopback_bind_uses_127_0_0_1_only() {
        let ctx = egui::Context::default();
        let local = Arc::new(LocalNode::new(
            &ctx,
            crate::node::NodeIdentity::local_default(),
            std::env::temp_dir().join("crafthost-node-bind-ok"),
        ));
        let server = NodeServer::start(local, NodeToken::from_value(&"b".repeat(64)), 0)
            .expect("bind loopback");
        assert_eq!(server.local_addr().ip().to_string(), "127.0.0.1");
        assert_ne!(server.local_addr().port(), 0);
    }
}
