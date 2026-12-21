//! Token-only node registration and heartbeat HTTP payloads.
//!
//! The panel exposes two small JSON endpoints. A node sends its token with
//! each request; no session, cookie or extra port is needed. The panel stores
//! only the token hash. Registration returns the heartbeat interval, and the
//! regular heartbeat carries the server list and the current load.

use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub const NODE_REGISTER_PATH: &str = "/api/nodes/register";
pub const NODE_HEARTBEAT_PATH: &str = "/api/nodes/heartbeat";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRegisterRequest {
    pub token: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub agent_version: String,
}

impl NodeRegisterRequest {
    pub fn new(token: &str, name: &str, agent_version: &str) -> Self {
        Self {
            token: token.to_string(),
            name: name.to_string(),
            agent_version: agent_version.to_string(),
        }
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

/// Registers this node with a panel over HTTP(S) using only its token.
pub fn register(
    panel_base: &str,
    request: &NodeRegisterRequest,
) -> Result<NodeRegisterResponse, String> {
    post_json(panel_base, NODE_REGISTER_PATH, request, "register the node")
}

/// Sends one heartbeat with the server list and current load.
pub fn send_heartbeat(
    panel_base: &str,
    request: &NodeHeartbeatRequest,
) -> Result<NodeHeartbeatResponse, String> {
    post_json(
        panel_base,
        NODE_HEARTBEAT_PATH,
        request,
        "send the heartbeat",
    )
}

fn post_json<B: Serialize, T: DeserializeOwned>(
    panel_base: &str,
    path: &str,
    body: &B,
    action: &str,
) -> Result<T, String> {
    let base = panel_base.trim().trim_end_matches('/');
    if !(base.starts_with("https://")
        || base.starts_with("http://127.0.0.1:")
        || base.starts_with("http://localhost:")
        || base.starts_with("http://[::1]:"))
    {
        return Err("The panel address must start with https://.".to_string());
    }
    let url = format!("{base}{path}");
    let payload = serde_json::to_string(body)
        .map_err(|error| format!("Could not encode the node request: {error}"))?;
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
        .map_err(|error| format!("Could not reach the panel to {action}: {error}"))?;
    let status = response.status().as_u16();
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|error| format!("Could not read the panel response to {action}: {error}"))?;
    if !(200..300).contains(&status) {
        let message = serde_json::from_str::<PanelErrorBody>(&text)
            .ok()
            .and_then(|body| body.error)
            .filter(|error| !error.trim().is_empty())
            .unwrap_or_else(|| format!("The panel answered with HTTP {status}."));
        return Err(format!("The panel refused to {action}: {message}"));
    }
    serde_json::from_str(&text)
        .map_err(|error| format!("The panel gave an unexpected answer to {action}: {error}"))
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

    #[test]
    fn register_and_heartbeat_reach_the_expected_paths_with_the_token() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for _ in 0..2 {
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
                let text = String::from_utf8_lossy(&request).to_string();
                let first = text.lines().next().unwrap_or("").to_string();
                let body = text
                    .split_once("\r\n\r\n")
                    .map(|(_, body)| body.to_string())
                    .unwrap_or_default();
                let reply = if first.starts_with("POST /api/nodes/register") {
                    r#"{"ok":true,"node_id":"node-1","name":"Phone","heartbeat_seconds":30,"timeout_seconds":90}"#
                } else {
                    r#"{"ok":true,"node_id":"node-1","heartbeat_seconds":30}"#
                };
                seen.push((first, body));
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    reply.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(reply.as_bytes());
                let _ = stream.flush();
            }
            seen
        });
        let base = format!("http://127.0.0.1:{port}");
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
        let seen = handle.join().unwrap();
        assert!(seen[0].0.starts_with("POST /api/nodes/register"));
        assert!(seen[0].1.contains(&"aa".repeat(32)));
        assert!(seen[1].0.starts_with("POST /api/nodes/heartbeat"));
        assert!(seen[1].1.contains("\"server_count\":2"));
        assert!(seen[1].1.contains("Survival"));
        assert!(seen[1].1.contains("\"cpu_percent\":12.5"));
    }

    #[test]
    fn plain_remote_http_is_refused_before_any_request() {
        let error = register(
            "http://192.168.1.5:8080",
            &NodeRegisterRequest::new("token", "Node", ""),
        )
        .unwrap_err();
        assert!(error.contains("https://"), "{error}");
    }
}
