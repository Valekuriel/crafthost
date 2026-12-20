//! HTTPS node agent listener.
//!
//! The agent serves the enrollment endpoint (`POST /v1/enroll`) and the
//! authenticated node protocol (`POST /v1/rpc`). Enrollment accepts either a
//! pairing offer created with `crafthost node pair` or a one-time join token
//! configured in the node's `node_token` file. The listener binds only the
//! address the caller gives it, adds no firewall rule and opens no second port.

use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use rustls::{ServerConfig, ServerConnection, StreamOwned};

use crate::node::enroll::{
    accept_panel_enrollment, save_node_enrollment, EnrollmentRequest, EnrollmentResponse,
    NodeAccess,
};
use crate::node::identity::NodeIdentity;
use crate::node::pairing::{accept_panel_pairing, PairingOffers};
use crate::node::tls::{self, TlsIdentity};
use crate::node::token::{hash_matches, NodeToken};
use crate::node::wire::{
    encode_http_response, handle_authorized_http_request, parse_error_status, parse_http_request,
    HttpResponse, WireResponse, ENROLL_PATH, MAX_HTTP_BODY, PROTOCOL_VERSION, RPC_PATH,
};
use crate::node::LocalNode;
use crate::schedule;

const ACCEPT_PAUSE: Duration = Duration::from_millis(20);
const IO_TIMEOUT: Duration = Duration::from_secs(15);

/// Running HTTPS node agent. Dropping it stops the accept loop.
pub struct NodeAgentServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

struct EnrollmentState {
    access: NodeAccess,
    node_token: NodeToken,
}

struct AgentState {
    local: Arc<LocalNode>,
    data_dir: PathBuf,
    identity: NodeIdentity,
    tls_identity: TlsIdentity,
    tls_config: Arc<ServerConfig>,
    enrollment: Mutex<EnrollmentState>,
}

impl NodeAgentServer {
    /// Loads the node access data and token from `data_dir` and starts the
    /// pinned-TLS listener on `bind:port`. Pass a loopback address to keep the
    /// agent local; an explicit reachable address lets other machines enroll.
    pub fn start(
        local: Arc<LocalNode>,
        data_dir: PathBuf,
        identity: NodeIdentity,
        tls_identity: TlsIdentity,
        bind: IpAddr,
        port: u16,
    ) -> Result<Self, String> {
        let tls_config = tls::server_config(&tls_identity)?;
        let access = NodeAccess::load(&data_dir)?;
        let node_token = NodeToken::load_or_create(&data_dir)?;
        let addr = SocketAddr::new(bind, port);
        let listener = TcpListener::bind(addr).map_err(|error| {
            if error.kind() == std::io::ErrorKind::AddrInUse {
                format!("port {} on {} is already in use", addr.port(), addr.ip())
            } else {
                format!("could not bind the node agent on {addr}: {error}")
            }
        })?;
        let bound = listener
            .local_addr()
            .map_err(|error| format!("could not read the node agent address: {error}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|error| format!("could not configure the node agent listener: {error}"))?;
        let state = Arc::new(AgentState {
            local,
            data_dir,
            identity,
            tls_identity,
            tls_config,
            enrollment: Mutex::new(EnrollmentState { access, node_token }),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let loop_stop = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("crafthost-node-agent".to_string())
            .spawn(move || accept_loop(listener, state, loop_stop))
            .map_err(|error| format!("could not start the node agent thread: {error}"))?;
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

impl Drop for NodeAgentServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn accept_loop(listener: TcpListener, state: Arc<AgentState>, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                let state = Arc::clone(&state);
                let _ = thread::Builder::new()
                    .name("crafthost-node-agent-conn".to_string())
                    .spawn(move || handle_connection(stream, state));
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_PAUSE);
            }
            Err(_) => thread::sleep(ACCEPT_PAUSE),
        }
    }
}

fn handle_connection(stream: TcpStream, state: Arc<AgentState>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let Ok(connection) = ServerConnection::new(Arc::clone(&state.tls_config)) else {
        return;
    };
    let mut tls = StreamOwned::new(connection, stream);
    let response = match read_http_request(&mut tls) {
        Ok(raw) => handle_raw_request(&state, &raw),
        Err(response) => response,
    };
    let _ = tls.write_all(&response);
    let _ = tls.flush();
    tls.conn.send_close_notify();
    let _ = tls.flush();
}

/// Reads one HTTP request from the TLS stream. The client keeps the connection
/// open until it gets the response, so the read stops at Content-Length.
fn read_http_request(stream: &mut impl Read) -> Result<Vec<u8>, Vec<u8>> {
    let limit = MAX_HTTP_BODY + 64 * 1024 + 1;
    let mut raw = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let read = stream
            .read(&mut buffer)
            .map_err(|_| encode_http_response(&json_error(400, "invalid HTTP request")))?;
        if read == 0 {
            break;
        }
        raw.extend_from_slice(&buffer[..read]);
        if raw.len() > limit {
            return Err(encode_http_response(&json_error(
                413,
                "HTTP request is too large",
            )));
        }
        if let Some(head_end) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&raw[..head_end + 4]);
            let length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    if name.eq_ignore_ascii_case("content-length") {
                        value.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            if raw.len() >= head_end + 4 + length {
                return Ok(raw);
            }
        }
    }
    if raw.is_empty() {
        return Err(encode_http_response(&json_error(400, "empty HTTP request")));
    }
    Ok(raw)
}

fn json_error(status: u16, message: &str) -> HttpResponse {
    let message = crate::redact::text(message);
    let body = serde_json::to_vec(&WireResponse::error(&message))
        .unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
    HttpResponse {
        status,
        headers: Vec::new(),
        body,
    }
}

fn handle_raw_request(state: &AgentState, raw: &[u8]) -> Vec<u8> {
    let request = match parse_http_request(raw) {
        Ok(request) => request,
        Err(error) => {
            return encode_http_response(&json_error(
                parse_error_status(&error),
                &format!("invalid HTTP request: {error}"),
            ));
        }
    };
    if request.method != "POST" {
        return encode_http_response(&json_error(
            404,
            &format!("unknown node endpoint {} {}", request.method, request.path),
        ));
    }
    match request.path.as_str() {
        ENROLL_PATH => handle_enroll(state, &request.body),
        RPC_PATH => {
            let (panel_token_hash, node_token) = {
                let enrollment = state
                    .enrollment
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                (
                    enrollment.access.panel_token_hash.clone(),
                    enrollment.node_token.clone(),
                )
            };
            handle_authorized_http_request(
                state.local.as_ref(),
                &panel_token_hash,
                &node_token,
                raw,
            )
        }
        _ => encode_http_response(&json_error(
            404,
            &format!("unknown node endpoint POST {}", request.path),
        )),
    }
}

fn enrollment_response(response: EnrollmentResponse) -> Vec<u8> {
    let body = serde_json::to_vec(&response).unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
    encode_http_response(&HttpResponse {
        status: 200,
        headers: Vec::new(),
        body,
    })
}

fn enrollment_error(message: impl Into<String>) -> Vec<u8> {
    enrollment_response(EnrollmentResponse {
        protocol_version: PROTOCOL_VERSION,
        ok: false,
        node: None,
        error: Some(message.into()),
    })
}

fn handle_enroll(state: &AgentState, body: &[u8]) -> Vec<u8> {
    let request: EnrollmentRequest = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(error) => {
            return enrollment_error(format!("invalid enrollment request: {error}"));
        }
    };
    let matched_fingerprint = tls::normalize_fingerprint(&request.certificate_fingerprint)
        .is_ok_and(|fingerprint| fingerprint == state.tls_identity.fingerprint);
    if !matched_fingerprint {
        return enrollment_error("the node certificate fingerprint does not match this node");
    }
    let mut enrollment = state
        .enrollment
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let now = schedule::unix_now();
    let mut offers = match PairingOffers::load(&state.data_dir) {
        Ok(offers) => offers,
        Err(error) => return enrollment_error(error),
    };
    let offer_matches = offers
        .offers
        .iter()
        .any(|offer| hash_matches(&offer.join_token_hash, &request.join_token));
    let (result, pairing_used) = if offer_matches {
        match accept_panel_pairing(&mut offers, &request, &state.identity, now) {
            Ok(result) => (result, true),
            Err(error) => return enrollment_error(error),
        }
    } else {
        let expected = match NodeToken::load_or_create(&state.data_dir) {
            Ok(token) => token,
            Err(error) => return enrollment_error(error),
        };
        match accept_panel_enrollment(&request, &state.identity, expected.as_str()) {
            Ok(result) => (result, false),
            Err(error) => return enrollment_error(error),
        }
    };
    if let Err(error) = save_node_enrollment(&state.data_dir, &result) {
        return enrollment_error(error);
    }
    if pairing_used {
        if let Err(error) = offers.save(&state.data_dir) {
            return enrollment_error(error);
        }
    }
    enrollment.access = result.access.clone();
    enrollment.node_token = result.node_token.clone();
    enrollment_response(result.response)
}

/// True when the agent has a saved panel access record in `data_dir`.
pub fn agent_is_enrolled(data_dir: &Path) -> bool {
    NodeAccess::load(data_dir)
        .map(|access| !access.panel_token_hash.is_empty())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content_install::InstallContentKind;
    use crate::node::enroll::{
        enroll_panel_to_node, IssuedJoinToken, JoinTokens, NodeTarget, NodeTransport,
        TlsNodeTransport,
    };
    use crate::node::nodes::NodeRegistry;
    use crate::node::pairing::{enroll_panel_with_pairing, PAIRING_TTL_SECS};
    use crate::node::protocol::ModrinthInstallRequest;
    use crate::node::remote::{NodeHealth, RemoteNode};
    use crate::node::Node;
    use std::fs;
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;

    static NEXT: AtomicUsize = AtomicUsize::new(1);

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-agent-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn identity(name: &str) -> NodeIdentity {
        NodeIdentity {
            id: "node-agent-test".to_string(),
            name: name.to_string(),
        }
    }

    fn start_agent(
        dir: &Path,
        identity: NodeIdentity,
    ) -> (NodeAgentServer, TlsIdentity, Arc<LocalNode>) {
        let tls_identity = TlsIdentity::load_or_create(dir, "node", "crafthost-node").unwrap();
        let local = Arc::new(LocalNode::with_data_root(
            &egui::Context::default(),
            identity.clone(),
            dir.to_path_buf(),
            dir.to_path_buf(),
        ));
        let server = NodeAgentServer::start(
            Arc::clone(&local),
            dir.to_path_buf(),
            identity,
            tls_identity.clone(),
            "127.0.0.1".parse().unwrap(),
            0,
        )
        .unwrap();
        (server, tls_identity, local)
    }

    fn target(server: &NodeAgentServer, tls: &TlsIdentity) -> NodeTarget {
        NodeTarget {
            address: format!("https://{}", server.local_addr()),
            certificate_fingerprint: tls.fingerprint.clone(),
        }
    }

    #[test]
    fn pairing_link_over_https_serves_rpc_and_remote_delete_and_modrinth() {
        let node_dir = scratch("pair");
        let node_identity = identity("Build machine");
        let (server, tls, _local) = start_agent(&node_dir, node_identity.clone());
        let now = schedule::unix_now();
        let mut offers = PairingOffers::load(&node_dir).unwrap();
        let issued = offers
            .issue(
                &node_identity,
                &format!("https://{}", server.local_addr()),
                server.local_addr().port(),
                &tls.fingerprint,
                now,
                PAIRING_TTL_SECS,
            )
            .unwrap();
        offers.save(&node_dir).unwrap();
        let link = issued.pairing_link().unwrap();

        let panel_token = NodeToken::from_value(&"aa".repeat(32));
        let panel_fingerprint = "cd".repeat(32);
        let mut registry = NodeRegistry::default();
        let mut panel_offers = PairingOffers::default();
        let record = enroll_panel_with_pairing(
            &TlsNodeTransport,
            &mut registry,
            &mut panel_offers,
            &panel_token,
            &panel_fingerprint,
            &link,
            now + 1,
        )
        .unwrap();
        assert_eq!(record.id, node_identity.id);
        assert_eq!(record.name, "Build machine");
        assert_eq!(record.certificate_fingerprint, tls.fingerprint);
        let saved_offers = PairingOffers::load(&node_dir).unwrap();
        assert!(saved_offers.offers[0].used_at.is_some());
        assert!(agent_is_enrolled(&node_dir));

        let target = target(&server, &tls);
        let mut root_server = fs::canonicalize(&node_dir).unwrap();
        root_server.push("servers");
        root_server.push("survival");
        fs::create_dir_all(root_server.join("world")).unwrap();
        fs::write(root_server.join("server.properties"), "motd=Node\n").unwrap();
        let remote = RemoteNode::new(
            record.id.clone(),
            Arc::new(NodeHealth::default()),
            Arc::new(TlsNodeTransport),
            target.clone(),
            record.token_hash.clone(),
            panel_token.as_str().to_string(),
        );
        assert_eq!(remote.status("survival"), crate::runtime::Status::Stopped);
        assert_eq!(
            remote
                .read_file(&root_server, Path::new("server.properties"))
                .unwrap(),
            "motd=Node\n"
        );

        // Remote Modrinth install: the node downloads and installs itself.
        let (base, handle) = modrinth_stub();
        let result = remote
            .install_modrinth(ModrinthInstallRequest {
                server_dir: root_server.clone(),
                kind: InstallContentKind::Mods,
                slug: "test-mod".to_string(),
                version_id: "ver-1".to_string(),
                overwrite: false,
                api_base: base,
            })
            .unwrap();
        handle.join().unwrap();
        assert_eq!(result.folder, "mods");
        assert_eq!(result.file_name, "agent-mod.jar");
        assert!(root_server.join("mods").join("agent-mod.jar").is_file());

        // Remote delete removes the folder inside the node data folder.
        remote.delete_server_folder(&root_server).unwrap();
        assert!(!root_server.exists());

        // Outside the data folder is refused by the node.
        let outside = scratch("outside");
        fs::create_dir_all(outside.join("keep")).unwrap();
        let error = remote
            .delete_server_folder(&outside.join("keep"))
            .unwrap_err();
        assert!(error.contains("not inside the node data folder"), "{error}");
        assert!(outside.join("keep").is_dir());
        let _ = fs::remove_dir_all(outside);
        drop(server);
        drop(remote);
        let _ = fs::remove_dir_all(node_dir);
    }

    #[test]
    fn manual_join_token_enrolls_through_the_https_endpoint() {
        let node_dir = scratch("manual");
        let node_identity = identity("Manual node");
        let mut tokens = JoinTokens::default();
        let issued: IssuedJoinToken = tokens.issue(schedule::unix_now(), 600).unwrap();
        NodeToken::store(&node_dir, &"88".repeat(32)).unwrap();
        let (server, tls, _local) = start_agent(&node_dir, node_identity.clone());
        let panel_token = NodeToken::from_value(&"12".repeat(32));
        let panel_fingerprint = "34".repeat(32);
        let mut registry = NodeRegistry::default();

        let wrong = enroll_panel_to_node(
            &TlsNodeTransport,
            &mut registry,
            &mut tokens.clone(),
            &panel_token,
            &panel_fingerprint,
            "Wrong token node",
            &format!("https://{}", server.local_addr()),
            &tls.fingerprint,
            &issued.token,
            schedule::unix_now(),
        )
        .unwrap_err();
        assert!(wrong.contains("does not match this node"), "{wrong}");

        // The manual path reads the configured node token from disk, so an
        // operator can place the issued token on the node without a restart.
        NodeToken::store(&node_dir, &issued.token).unwrap();
        let record = enroll_panel_to_node(
            &TlsNodeTransport,
            &mut registry,
            &mut tokens,
            &panel_token,
            &panel_fingerprint,
            "Manual node",
            &format!("https://{}", server.local_addr()),
            &tls.fingerprint,
            &issued.token,
            schedule::unix_now(),
        )
        .unwrap();
        assert_eq!(record.id, node_identity.id);
        assert_eq!(record.name, "Manual node");
        assert!(agent_is_enrolled(&node_dir));

        // The node token returned on RPC is the promoted join token.
        let remote = RemoteNode::new(
            record.id.clone(),
            Arc::new(NodeHealth::default()),
            Arc::new(TlsNodeTransport),
            target(&server, &tls),
            record.token_hash.clone(),
            panel_token.as_str().to_string(),
        );
        assert_eq!(remote.status("none"), crate::runtime::Status::Stopped);
        drop(server);
        drop(remote);
        let _ = fs::remove_dir_all(node_dir);
    }

    #[test]
    fn wrong_panel_token_is_refused_and_plain_requests_do_not_enroll() {
        let node_dir = scratch("auth");
        let node_identity = identity("Auth node");
        let (server, tls, _local) = start_agent(&node_dir, node_identity);
        let target = target(&server, &tls);
        let request = crate::node::test_request();
        let response = TlsNodeTransport
            .call(&target, &"00".repeat(32), &"11".repeat(32), &request)
            .unwrap_err();
        assert!(
            response.contains("unauthorized") || response.contains("node token"),
            "{response}"
        );
        let error = TlsNodeTransport
            .enroll(
                &target,
                &EnrollmentRequest {
                    protocol_version: PROTOCOL_VERSION,
                    join_token: "22".repeat(32),
                    panel_token: "33".repeat(32),
                    node_id: String::new(),
                    node_name: "Auth node".to_string(),
                    address: target.address.clone(),
                    agent_version: crate::version::VERSION.to_string(),
                    certificate_fingerprint: tls.fingerprint.clone(),
                    panel_certificate_fingerprint: "44".repeat(32),
                },
            )
            .unwrap_err();
        assert!(error.contains("does not match this node"), "{error}");
        drop(server);
        let _ = fs::remove_dir_all(node_dir);
    }

    fn modrinth_stub() -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let jar = b"PK\x03\x04agent-test-mod".to_vec();
        let version_body = format!(
            r#"[{{"id":"ver-1","name":"Release 1.0","version_number":"1.0","version_type":"release","game_versions":["1.21.4"],"loaders":["fabric"],"date_published":"2026-01-01T00:00:00Z","environment":"server_only","files":[{{"url":"http://127.0.0.1:{port}/files/mod.jar","filename":"agent-mod.jar","primary":true,"size":{}}}]}}]"#,
            jar.len()
        );
        let handle = std::thread::spawn(move || {
            for index in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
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
                let (body, content_type) = if path.starts_with("/project/test-mod/version") {
                    (version_body.as_bytes().to_vec(), "application/json")
                } else if path == "/files/mod.jar" && index == 1 {
                    (jar.clone(), "application/java-archive")
                } else {
                    (b"{}".to_vec(), "application/json")
                };
                let head = format!(
                    "HTTP/1.1 200 Stub\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        (format!("http://127.0.0.1:{port}"), handle)
    }
}
