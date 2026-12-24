//! Node-side pairing client and the saved connection to a main computer.
//!
//! On the device that should become a node, the owner enters the short code
//! shown on the main computer. This module finds the main computer on the
//! local network, redeems the code over pinned TLS, stores the returned node
//! token and starts the outbound agent in-process. No listening port is opened
//! on the node.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::node::agent_loop::{resolve_token, AgentConfig, HttpAgentTransport, SystemBackend};
use crate::node::discovery::{ordered_urls, DiscoveryReply};
use crate::node::pairing::{
    normalize_pairing_code, PairNodeRequest, PairNodeResponse, NODE_PAIR_PATH, PAIR_GATEWAY_PORT,
};
use crate::node::tls::{self, validate_remote_endpoint};
use crate::node::token::{valid_token, NodeToken};

pub const NODE_AGENT_SETTINGS_FILE: &str = "node_agent.json";
const SEARCH_TIMEOUT: Duration = Duration::from_millis(1500);
const REQUEST_TIMEOUT: Duration = Duration::from_millis(2500);
const INVALID_CODE: &str = "That pairing code is not valid or has expired.";

/// Saved connection of this device to its main computer. The token itself is
/// kept in `node_token`; this file holds the panel URL and pinned fingerprint.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeAgentSettings {
    pub panel_url: String,
    pub panel_fingerprint: String,
    pub name: String,
    pub node_id: String,
}

impl NodeAgentSettings {
    pub fn load(dir: &Path) -> Result<Option<Self>, String> {
        let path = dir.join(NODE_AGENT_SETTINGS_FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("could not read {}: {error}", path.display())),
        };
        let settings: Self = serde_json::from_str(&text)
            .map_err(|error| format!("could not read {}: {error}", path.display()))?;
        if settings.panel_url.trim().is_empty() {
            return Err(format!("{} is incomplete", path.display()));
        }
        Ok(Some(settings))
    }

    pub fn save(&self, dir: &Path) -> Result<(), String> {
        crate::node::nodes::write_json(&dir.join(NODE_AGENT_SETTINGS_FILE), self)
    }

    pub fn clear(dir: &Path) -> Result<(), String> {
        let path = dir.join(NODE_AGENT_SETTINGS_FILE);
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("could not remove {}: {error}", path.display())),
        }
    }
}

/// Result of a successful pairing, shown on the node device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodePairingResult {
    pub panel_url: String,
    pub node_id: String,
    pub name: String,
    pub platform: String,
    pub settings: NodeAgentSettings,
}

/// Friendly default name for the "Connect as node" form.
pub fn default_device_name() -> String {
    if cfg!(target_os = "android") {
        return "Android phone".to_string();
    }
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(name) = std::env::var(key) {
            let name = name.trim();
            if !name.is_empty() {
                return name.chars().take(48).collect();
            }
        }
    }
    "This computer".to_string()
}

/// Finds the main computer on the local network and redeems the code there.
pub fn pair_with_code(code: &str, name: &str, dir: &Path) -> Result<NodePairingResult, String> {
    validate_code_input(code)?;
    let replies = crate::node::discovery::discover_panels(PAIR_GATEWAY_PORT, SEARCH_TIMEOUT);
    if replies.is_empty() {
        return Err(
            "No main computer with an active pairing code was found on this network. Create a code on the main computer, keep both devices on the same network, and try again."
                .to_string(),
        );
    }
    pair_with_offers(&replies, code, name, dir)
}

fn validate_code_input(code: &str) -> Result<String, String> {
    let trimmed = code.trim();
    if trimmed.is_empty() {
        return Err("Enter the pairing code shown on the main computer.".to_string());
    }
    normalize_pairing_code(trimmed).ok_or_else(|| {
        "That pairing code is not valid. It has 8 characters, for example ABCD-EFGH.".to_string()
    })
}

/// Redeems the code against one or more discovered main computers. The first
/// reachable gateway wins; a clear server message for a wrong, used or
/// expired code is returned at once.
pub fn pair_with_offers(
    offers: &[DiscoveryReply],
    code: &str,
    name: &str,
    dir: &Path,
) -> Result<NodePairingResult, String> {
    let normalized = validate_code_input(code)?;
    let identity = crate::node::ensure_identity(dir)
        .map_err(|error| format!("could not load the node identity: {error}"))?;
    let platform = crate::node::platform_label().to_string();
    let name = name.trim();
    let name = if name.is_empty() {
        default_device_name()
    } else {
        name.chars().take(64).collect()
    };
    let mut last_error: Option<String> = None;
    for offer in offers {
        let fingerprint = match tls::normalize_fingerprint(&offer.fingerprint) {
            Ok(fingerprint) => fingerprint,
            Err(_) => continue,
        };
        for url in ordered_urls(offer) {
            let endpoint = match validate_remote_endpoint(&url, &fingerprint) {
                Ok(endpoint) => endpoint,
                Err(error) => {
                    last_error = Some(error);
                    continue;
                }
            };
            let request = PairNodeRequest {
                code: normalized.clone(),
                node_id: identity.id.clone(),
                name: name.clone(),
                platform: platform.clone(),
                agent_version: crate::version::VERSION.to_string(),
                panel_url: url.clone(),
            };
            let body = serde_json::to_vec(&request)
                .map_err(|error| format!("could not encode the pairing request: {error}"))?;
            let response = match tls::request_http_with_timeout(
                &endpoint,
                "POST",
                NODE_PAIR_PATH,
                &[
                    ("User-Agent", crate::version::USER_AGENT),
                    ("Content-Type", "application/json"),
                ],
                &body,
                REQUEST_TIMEOUT,
            ) {
                Ok(response) => response,
                Err(error) => {
                    last_error = Some(error);
                    continue;
                }
            };
            let text = String::from_utf8_lossy(&response.body).into_owned();
            if !(200..300).contains(&response.status) {
                let message = serde_json::from_str::<ErrorBody>(&text)
                    .ok()
                    .and_then(|body| body.error)
                    .filter(|error| !error.trim().is_empty())
                    .unwrap_or_else(|| INVALID_CODE.to_string());
                return Err(message);
            }
            let paired: PairNodeResponse = serde_json::from_str(&text).map_err(|error| {
                format!("The main computer gave an unexpected pairing answer: {error}")
            })?;
            if !paired.ok || paired.node_id.trim().is_empty() || !valid_token(&paired.token) {
                return Err(
                    "The main computer refused the pairing. Create a new code and try again."
                        .to_string(),
                );
            }
            let settings = NodeAgentSettings {
                panel_url: url.clone(),
                panel_fingerprint: fingerprint.clone(),
                name: paired.name.clone(),
                node_id: paired.node_id.clone(),
            };
            save_pairing_result(dir, &paired.token, &settings)?;
            return Ok(NodePairingResult {
                panel_url: url,
                node_id: paired.node_id,
                name: paired.name,
                platform,
                settings,
            });
        }
    }
    Err(format!(
        "Could not reach the main computer over the local network. {}",
        last_error
            .unwrap_or_else(|| "Check that both devices are on the same network.".to_string())
    ))
}

#[derive(Deserialize)]
struct ErrorBody {
    #[serde(default)]
    error: Option<String>,
}

/// Connects this device to a main computer with a panel address and node
/// token typed by hand. No discovery or pairing gateway is used. A loopback
/// HTTPS address pins the local panel certificate; a remote HTTPS address uses
/// the normal system trust store. The token is saved for later starts.
pub fn connect_manual(
    panel_url: &str,
    token: &str,
    name: &str,
    dir: &Path,
) -> Result<NodePairingResult, String> {
    let url = panel_url.trim().trim_end_matches('/').to_string();
    if url.is_empty() {
        return Err(
            "Enter the address of the main computer, for example https://127.0.0.1:8443."
                .to_string(),
        );
    }
    let lower = url.to_ascii_lowercase();
    let is_https = lower.starts_with("https://");
    let is_loopback_http = lower.starts_with("http://127.0.0.1:")
        || lower.starts_with("http://localhost:")
        || lower.starts_with("http://[::1]:");
    if !is_https && !is_loopback_http {
        return Err(
            "Use the https:// address of the main computer. Plain http is only allowed on this computer (127.0.0.1)."
                .to_string(),
        );
    }
    let token = token.trim();
    if !valid_token(token) {
        return Err(
            "That node token is not valid. Copy the 64-character token from the Nodes dialog on the main computer."
                .to_string(),
        );
    }
    let identity = crate::node::ensure_identity(dir)
        .map_err(|error| format!("could not load the node identity: {error}"))?;
    let platform = crate::node::platform_label().to_string();
    let name = name.trim();
    let name: String = if name.is_empty() {
        default_device_name()
    } else {
        name.chars().take(64).collect()
    };
    let fingerprint = crate::node::loopback_panel_fingerprint(&url, dir)?.unwrap_or_default();
    let settings = NodeAgentSettings {
        panel_url: url.clone(),
        panel_fingerprint: fingerprint,
        name: name.clone(),
        node_id: identity.id,
    };
    save_pairing_result(dir, token, &settings)?;
    Ok(NodePairingResult {
        panel_url: url,
        node_id: settings.node_id.clone(),
        name,
        platform,
        settings,
    })
}

/// Stores the long-lived node token and the panel settings after pairing.
pub fn save_pairing_result(
    dir: &Path,
    token: &str,
    settings: &NodeAgentSettings,
) -> Result<(), String> {
    if !valid_token(token) {
        return Err("the main computer returned an invalid node token".to_string());
    }
    NodeToken::store(dir, token)?;
    settings.save(dir)
}

/// In-process outbound agent started after pairing. Dropping the handle stops
/// retrying and makes the agent report offline when the panel is reachable.
pub struct RunningPairingAgent {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl RunningPairingAgent {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for RunningPairingAgent {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // The thread wakes every 100 ms and finishes the offline request on
        // its own. Do not block the UI thread on a network timeout here.
        self.thread.take();
    }
}

/// Starts the outbound heartbeat agent in a background thread using the saved
/// token and pinned panel certificate.
pub fn start_pairing_agent(
    settings: &NodeAgentSettings,
    data_dir: &Path,
) -> Result<RunningPairingAgent, String> {
    if settings.panel_url.trim().is_empty() {
        return Err("this device is not paired with a main computer yet".to_string());
    }
    let token = resolve_token(None, None, None, data_dir)
        .map_err(|error| format!("could not load the node token: {error}"))?;
    let config = AgentConfig::new(&settings.panel_url, &token.token, &settings.name);
    let pin = (!settings.panel_fingerprint.trim().is_empty())
        .then(|| settings.panel_fingerprint.clone());
    let transport = HttpAgentTransport::with_panel_fingerprint(pin);
    let backend = SystemBackend::new(data_dir);
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    crate::platform::install_shutdown_handler();
    let thread = std::thread::Builder::new()
        .name("crafthost-node-agent".to_string())
        .spawn(move || {
            let mut out = std::io::sink();
            match crate::node::run_agent(&config, &transport, &backend, &thread_stop, &mut out) {
                Ok(()) => {}
                Err(error) => crate::applog::info(&format!(
                    "Node agent stopped: {}",
                    crate::redact::text(&error)
                )),
            }
        })
        .map_err(|error| format!("could not start the node agent thread: {error}"))?;
    Ok(RunningPairingAgent {
        stop,
        thread: Some(thread),
    })
}
