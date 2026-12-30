//! Token-only node registration and heartbeat HTTP payloads.
//!
//! The panel exposes small JSON endpoints. A node sends its token with each
//! request; no session, cookie or listening port is needed. The panel stores
//! only the token hash. Registration returns the heartbeat interval, and the
//! regular heartbeat carries the server list and the current load.

use std::fmt;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub const NODE_REGISTER_PATH: &str = "/api/nodes/register";
pub const NODE_HEARTBEAT_PATH: &str = "/api/nodes/heartbeat";
pub const NODE_OFFLINE_PATH: &str = "/api/nodes/offline";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRegisterRequest {
    pub token: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub agent_version: String,
    /// Human platform label such as `Windows`, `Linux` or `Android`. Older
    /// nodes leave it empty.
    #[serde(default)]
    pub platform: String,
}

impl NodeRegisterRequest {
    pub fn new(token: &str, name: &str, agent_version: &str) -> Self {
        Self {
            token: token.to_string(),
            name: name.to_string(),
            agent_version: agent_version.to_string(),
            platform: crate::node::platform_label().to_string(),
        }
    }

    pub fn with_platform(mut self, platform: &str) -> Self {
        self.platform = platform.trim().chars().take(32).collect();
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRegisterResponse {
    pub ok: bool,
    pub node_id: String,
    pub name: String,
    pub heartbeat_seconds: u32,
    pub timeout_seconds: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeHeartbeatRequest {
    pub token: String,
    #[serde(default)]
    pub server_count: u32,
    #[serde(default)]
    pub servers: Vec<String>,
    #[serde(default)]
    pub cpu_percent: Option<f32>,
    #[serde(default)]
    pub memory_used_bytes: Option<u64>,
    #[serde(default)]
    pub memory_total_bytes: Option<u64>,
    #[serde(default)]
    pub disk_free_bytes: Option<u64>,
    #[serde(default)]
    pub disk_total_bytes: Option<u64>,
}

impl NodeHeartbeatRequest {
    pub fn new(token: &str) -> Self {
        Self {
            token: token.to_string(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeHeartbeatResponse {
    pub ok: bool,
    pub node_id: String,
    pub heartbeat_seconds: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeOfflineRequest {
    pub token: String,
}

impl NodeOfflineRequest {
    pub fn new(token: &str) -> Self {
        Self {
            token: token.to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeOfflineResponse {
    pub ok: bool,
    pub node_id: String,
}

/// Failure from one node heartbeat request. The agent keeps the reason so it
/// can print a clear console line and decide whether to keep retrying.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeartbeatError {
    /// The panel address cannot be used before any network request.
    BadPanelUrl(String),
    /// HTTP 401: wrong, rotated or expired token.
    Unauthorized(String),
    /// HTTP 403: the node is disabled on the panel.
    Forbidden(String),
    /// Any other HTTP error status from the panel.
    Server { status: u16, message: String },
    /// The panel could not be reached or closed the connection.
    Network(String),
    /// The panel answered with a body that is not the expected JSON.
    InvalidResponse(String),
}

impl fmt::Display for HeartbeatError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadPanelUrl(message)
            | Self::Unauthorized(message)
            | Self::Forbidden(message)
            | Self::Network(message)
            | Self::InvalidResponse(message) => formatter.write_str(message),
            Self::Server { status, message } => {
                write!(
                    formatter,
                    "The panel answered with HTTP {status}: {message}"
                )
            }
        }
    }
}

impl std::error::Error for HeartbeatError {}

/// Accepts only HTTPS panel addresses and loopback HTTP for local panels.
/// The panel already listens on loopback; remote access must use TLS through
/// the operator's HTTPS endpoint.
/// Turns a socket-level connection failure into a clear message. A missing
/// panel service must not surface as a bare OS error number in the agent log.
fn reach_failure(action: &str, panel_base: &str, detail: &dyn fmt::Display) -> HeartbeatError {
    let raw = detail.to_string();
    let lower = raw.to_ascii_lowercase();
    let no_listener = lower.contains("10061")
        || lower.contains("10054")
        || lower.contains("os error 111")
        || lower.contains("connection refused")
        || lower.contains("actively refused")
        || lower.contains("verweigerte");
    if no_listener {
        HeartbeatError::Network(format!(
            "Could not reach the panel to {action} at {panel_base}: no panel service is listening there. Start the Crafthost panel (crafthost-panel) on the panel computer or use the panel URL shown in Crafthost; the node keeps retrying."
        ))
    } else {
        HeartbeatError::Network(format!(
            "Could not reach the panel to {action} at {panel_base}: {raw}"
        ))
    }
}

pub fn validate_panel_url(panel_base: &str) -> Result<String, String> {
    let base = panel_base.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("The panel address is empty. Use https://host:port.".to_string());
    }
    if base.starts_with("https://") {
        if base.len() <= "https://".len() {
            return Err("The panel address is incomplete. Use https://host:port.".to_string());
        }
        return Ok(base.to_string());
    }
    let loopback_http = ["http://127.0.0.1:", "http://localhost:", "http://[::1]:"]
        .iter()
        .any(|prefix| base.starts_with(prefix) && base.len() > prefix.len());
    if loopback_http {
        return Ok(base.to_string());
    }
    Err(format!(
        "The panel address {base} is not allowed. Use https://host:port, or loopback http://127.0.0.1:port for a panel on this computer."
    ))
}

/// Registers this node with a panel over HTTP(S) using only its token.
pub fn register(
    panel_base: &str,
    request: &NodeRegisterRequest,
) -> Result<NodeRegisterResponse, HeartbeatError> {
    post_json(
        panel_base,
        NODE_REGISTER_PATH,
        request,
        "register the node",
        None,
    )
}

pub(crate) fn register_with_pin(
    panel_base: &str,
    request: &NodeRegisterRequest,
    pin: Option<&str>,
) -> Result<NodeRegisterResponse, HeartbeatError> {
    post_json(
        panel_base,
        NODE_REGISTER_PATH,
        request,
        "register the node",
        pin,
    )
}

/// Sends one heartbeat with the server list and current load.
pub fn send_heartbeat(
    panel_base: &str,
    request: &NodeHeartbeatRequest,
) -> Result<NodeHeartbeatResponse, HeartbeatError> {
    post_json(
        panel_base,
        NODE_HEARTBEAT_PATH,
        request,
        "send the heartbeat",
        None,
    )
}

pub(crate) fn heartbeat_with_pin(
    panel_base: &str,
    request: &NodeHeartbeatRequest,
    pin: Option<&str>,
) -> Result<NodeHeartbeatResponse, HeartbeatError> {
    post_json(
        panel_base,
        NODE_HEARTBEAT_PATH,
        request,
        "send the heartbeat",
        pin,
    )
}

/// Tells the panel this node is going offline right now.
pub fn send_offline(
    panel_base: &str,
    request: &NodeOfflineRequest,
) -> Result<NodeOfflineResponse, HeartbeatError> {
    post_json(
        panel_base,
        NODE_OFFLINE_PATH,
        request,
        "report the node offline",
        None,
    )
}

pub(crate) fn offline_with_pin(
    panel_base: &str,
    request: &NodeOfflineRequest,
    pin: Option<&str>,
) -> Result<NodeOfflineResponse, HeartbeatError> {
    post_json(
        panel_base,
        NODE_OFFLINE_PATH,
        request,
        "report the node offline",
        pin,
    )
}

fn post_json<B: Serialize, T: DeserializeOwned>(
    panel_base: &str,
    path: &str,
    body: &B,
    action: &str,
    pin: Option<&str>,
) -> Result<T, HeartbeatError> {
    let base = validate_panel_url(panel_base).map_err(HeartbeatError::BadPanelUrl)?;
    let payload = serde_json::to_string(body).map_err(|error| {
        HeartbeatError::InvalidResponse(format!("Could not encode the node request: {error}"))
    })?;
    let (status, text) = if let Some(pin) = pin.filter(|_| base.starts_with("https://")) {
        let endpoint =
            crate::node::tls::validate_endpoint(&base, pin).map_err(HeartbeatError::BadPanelUrl)?;
        let response = crate::node::tls::post_http(
            &endpoint,
            path,
            &[
                ("User-Agent", crate::version::USER_AGENT),
                ("Content-Type", "application/json"),
            ],
            payload.as_bytes(),
        )
        .map_err(|error| reach_failure(action, &base, &error))?;
        (
            response.status,
            String::from_utf8_lossy(&response.body).into_owned(),
        )
    } else {
        let url = format!("{base}{path}");
        let mut response = ureq::post(&url)
            .config()
            .timeout_connect(Some(REQUEST_TIMEOUT))
            .timeout_recv_response(Some(REQUEST_TIMEOUT))
            .timeout_global(Some(REQUEST_TIMEOUT))
            .http_status_as_error(false)
            .build()
            .header("User-Agent", crate::version::USER_AGENT)
            .header("Content-Type", "application/json")
            .send(payload)
            .map_err(|error| reach_failure(action, &base, &error))?;
        let status = response.status().as_u16();
        let text = response.body_mut().read_to_string().map_err(|error| {
            HeartbeatError::Network(format!(
                "Could not read the panel response to {action}: {error}"
            ))
        })?;
        (status, text)
    };
    if !(200..300).contains(&status) {
        let message = serde_json::from_str::<PanelErrorBody>(&text)
            .ok()
            .and_then(|body| body.error)
            .filter(|error| !error.trim().is_empty())
            .unwrap_or_else(|| format!("The panel answered with HTTP {status}."));
        return Err(match status {
            401 => HeartbeatError::Unauthorized(message),
            403 => HeartbeatError::Forbidden(message),
            _ => HeartbeatError::Server { status, message },
        });
    }
    serde_json::from_str(&text).map_err(|error| {
        HeartbeatError::InvalidResponse(format!(
            "The panel gave an unexpected answer to {action}: {error}"
        ))
    })
}

#[derive(Deserialize)]
struct PanelErrorBody {
    #[serde(default)]
    error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn stub(replies: Vec<(u16, String)>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for (status, reply) in replies {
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
                    if let Some(head_end) =
                        request.windows(4).position(|window| window == b"\r\n\r\n")
                    {
                        let head = String::from_utf8_lossy(&request[..head_end + 4]);
                        let length = head
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        if request.len() >= head_end + 4 + length {
                            break;
                        }
                    }
                }
                seen.push(String::from_utf8_lossy(&request).to_string());
                let head = format!(
                    "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    reply.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(reply.as_bytes());
                let _ = stream.flush();
            }
            seen
        });
        (format!("http://127.0.0.1:{port}"), handle)
    }

    #[test]
    fn register_heartbeat_and_offline_reach_the_expected_paths_with_the_token() {
        let (base, handle) = stub(vec![
            (
                200,
                r#"{"ok":true,"node_id":"node-1","name":"Phone","heartbeat_seconds":30,"timeout_seconds":90}"#.to_string(),
            ),
            (
                200,
                r#"{"ok":true,"node_id":"node-1","heartbeat_seconds":30}"#.to_string(),
            ),
            (200, r#"{"ok":true,"node_id":"node-1"}"#.to_string()),
        ]);
        let registered = register(
            &base,
            &NodeRegisterRequest::new(&"aa".repeat(32), "Phone", "0.4.3"),
        )
        .unwrap();
        assert_eq!(registered.node_id, "node-1");
        assert_eq!(registered.heartbeat_seconds, 30);
        let mut beat = NodeHeartbeatRequest::new(&"aa".repeat(32));
        beat.server_count = 2;
        beat.servers = vec!["Survival".to_string(), "Creative".to_string()];
        beat.cpu_percent = Some(12.5);
        beat.memory_used_bytes = Some(512);
        beat.memory_total_bytes = Some(2048);
        let answered = send_heartbeat(&base, &beat).unwrap();
        assert!(answered.ok);
        let offline = send_offline(&base, &NodeOfflineRequest::new(&"aa".repeat(32))).unwrap();
        assert!(offline.ok);
        let seen = handle.join().unwrap();
        assert!(seen[0].starts_with("POST /api/nodes/register"));
        assert!(seen[0].contains(&"aa".repeat(32)));
        assert!(seen[1].starts_with("POST /api/nodes/heartbeat"));
        assert!(seen[1].contains("\"server_count\":2"));
        assert!(seen[1].contains("Survival"));
        assert!(seen[1].contains("\"cpu_percent\":12.5"));
        assert!(seen[2].starts_with("POST /api/nodes/offline"));
        assert!(seen[2].contains(&"aa".repeat(32)));
    }

    #[test]
    fn http_statuses_map_to_clear_error_classes() {
        let (base, handle) = stub(vec![
            (
                401,
                r#"{"error":"The node token has expired."}"#.to_string(),
            ),
            (403, r#"{"error":"This node is disabled."}"#.to_string()),
            (500, r#"{"error":"boom"}"#.to_string()),
        ]);
        let request = NodeRegisterRequest::new(&"aa".repeat(32), "Node", "");
        let expired = register(&base, &request).unwrap_err();
        assert_eq!(
            expired,
            HeartbeatError::Unauthorized("The node token has expired.".to_string())
        );
        let disabled = register(&base, &request).unwrap_err();
        assert!(matches!(disabled, HeartbeatError::Forbidden(_)));
        let server = register(&base, &request).unwrap_err();
        assert!(matches!(server, HeartbeatError::Server { status: 500, .. }));
        let seen = handle.join().unwrap();
        assert_eq!(seen.len(), 3);
    }

    #[test]
    fn missing_panel_listener_is_reported_without_an_os_error_number() {
        let error = reach_failure(
            "register the node",
            "https://127.0.0.1:8443",
            &"could not connect to https://127.0.0.1:8443: connection refused (os error 10061)",
        );
        let text = error.to_string();
        assert!(!text.contains("10061"), "{text}");
        assert!(!text.contains("os error"), "{text}");
        assert!(text.contains("no panel service is listening"), "{text}");
        assert!(text.contains("https://127.0.0.1:8443"), "{text}");
    }

    #[test]
    fn plain_remote_http_is_refused_before_any_request() {
        let error = register(
            "http://192.168.1.5:8080",
            &NodeRegisterRequest::new("token", "Node", ""),
        )
        .unwrap_err();
        assert!(matches!(error, HeartbeatError::BadPanelUrl(_)));
        assert!(error.to_string().contains("https://"), "{error}");
        assert!(!validate_panel_url("http://example.test:8443").is_ok());
        assert!(validate_panel_url("https://panel.example.test:8443/").is_ok());
        assert!(validate_panel_url("http://127.0.0.1:8443").is_ok());
    }
}
