//! Outbound node agent loop for the simple token mode.
//!
//! The agent opens no local port. It registers once with the panel over HTTPS
//! (or loopback HTTP), sends a heartbeat every 30 seconds with the local server
//! list and load, and retries with exponential backoff when a request fails.
//! A clean stop sends the offline request at once. The token is never written
//! to the console or logs.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::node::heartbeat::{
    self, HeartbeatError, NodeHeartbeatRequest, NodeHeartbeatResponse, NodeOfflineRequest,
    NodeOfflineResponse, NodeRegisterRequest, NodeRegisterResponse,
};
use crate::node::protocol::NodeStats;
use crate::node::token::{valid_token, NODE_TOKEN_FILE};
use crate::node::NODE_HEARTBEAT_SECONDS;

pub const ENV_NODE_TOKEN: &str = "CRAFTHOST_NODE_TOKEN";
pub const DEFAULT_PANEL_URL: &str = "https://127.0.0.1:8443";

#[derive(Clone, Debug)]
pub struct AgentConfig {
    pub panel_url: String,
    pub token: String,
    pub name: String,
    pub agent_version: String,
    pub heartbeat_interval: Duration,
    pub retry_initial: Duration,
    pub retry_max: Duration,
}

impl AgentConfig {
    pub fn new(panel_url: &str, token: &str, name: &str) -> Self {
        Self {
            panel_url: panel_url.to_string(),
            token: token.to_string(),
            name: name.to_string(),
            agent_version: crate::version::VERSION.to_string(),
            heartbeat_interval: Duration::from_secs(NODE_HEARTBEAT_SECONDS as u64),
            retry_initial: Duration::from_secs(1),
            retry_max: Duration::from_secs(5 * 60),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedToken {
    pub token: String,
    /// Where the token came from. Never contains the token value.
    pub source: String,
}

/// Resolves the node token from an explicit argument, the environment, or the
/// token file. The error messages name the source but never print a token.
pub fn resolve_token(
    cli_token: Option<&str>,
    env_token: Option<&str>,
    token_file: Option<&Path>,
    data_dir: &Path,
) -> Result<ResolvedToken, String> {
    if let Some(token) = cli_token {
        return checked_token(token, "the --token argument");
    }
    if let Some(token) = env_token {
        return checked_token(token, ENV_NODE_TOKEN);
    }
    let path = token_file
        .map(Path::to_path_buf)
        .unwrap_or_else(|| data_dir.join(NODE_TOKEN_FILE));
    let text = std::fs::read_to_string(&path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            format!(
                "No node token found at {}. Copy the token from the panel into this file, set {ENV_NODE_TOKEN}, or pass --token.",
                path.display()
            )
        } else {
            format!("Could not read the node token file {}: {error}", path.display())
        }
    })?;
    checked_token(&text, &format!("the token file {}", path.display()))
}

fn checked_token(value: &str, source: &str) -> Result<ResolvedToken, String> {
    let token = value.trim();
    if !valid_token(token) {
        return Err(format!(
            "The node token from {source} is not valid. Use 64 hex characters."
        ));
    }
    Ok(ResolvedToken {
        token: token.to_string(),
        source: source.to_string(),
    })
}

/// Returns the SHA-256 fingerprint of the local panel certificate when the
/// panel address is loopback HTTPS. The panel keeps its self-signed
/// certificate in `panel_tls_cert.der` in the data folder; pinning that exact
/// certificate keeps loopback TLS working without a public CA. Remote HTTPS
/// addresses return `None` and use the normal system trust store.
pub fn loopback_panel_fingerprint(
    panel_url: &str,
    data_dir: &Path,
) -> Result<Option<String>, String> {
    let lower = panel_url.trim().to_ascii_lowercase();
    let loopback_https = lower.starts_with("https://127.0.0.1:")
        || lower.starts_with("https://localhost:")
        || lower.starts_with("https://[::1]:");
    if !loopback_https {
        return Ok(None);
    }
    let path = data_dir.join("panel_tls_cert.der");
    let certificate = std::fs::read(&path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            format!(
                "The panel uses loopback HTTPS, but {} was not found. Start the panel once on this computer to create its certificate, or use the panel's https:// proxy address.",
                path.display()
            )
        } else {
            format!("Could not read the panel certificate {}: {error}", path.display())
        }
    })?;
    Ok(Some(crate::node::certificate_fingerprint(&certificate)))
}

pub trait AgentTransport: Send + Sync {
    fn register(
        &self,
        panel_url: &str,
        request: &NodeRegisterRequest,
    ) -> Result<NodeRegisterResponse, HeartbeatError>;
    fn heartbeat(
        &self,
        panel_url: &str,
        request: &NodeHeartbeatRequest,
    ) -> Result<NodeHeartbeatResponse, HeartbeatError>;
    fn offline(
        &self,
        panel_url: &str,
        request: &NodeOfflineRequest,
    ) -> Result<NodeOfflineResponse, HeartbeatError>;
}

#[derive(Clone, Debug, Default)]
pub struct HttpAgentTransport {
    panel_fingerprint: Option<String>,
}

impl HttpAgentTransport {
    pub fn new() -> Self {
        Self::default()
    }

    /// Pins the exact panel certificate for loopback HTTPS. Remote HTTPS
    /// addresses leave this empty and use the system trust store.
    pub fn with_panel_fingerprint(panel_fingerprint: Option<String>) -> Self {
        Self { panel_fingerprint }
    }
}

impl AgentTransport for HttpAgentTransport {
    fn register(
        &self,
        panel_url: &str,
        request: &NodeRegisterRequest,
    ) -> Result<NodeRegisterResponse, HeartbeatError> {
        heartbeat::register_with_pin(panel_url, request, self.panel_fingerprint.as_deref())
    }

    fn heartbeat(
        &self,
        panel_url: &str,
        request: &NodeHeartbeatRequest,
    ) -> Result<NodeHeartbeatResponse, HeartbeatError> {
        heartbeat::heartbeat_with_pin(panel_url, request, self.panel_fingerprint.as_deref())
    }

    fn offline(
        &self,
        panel_url: &str,
        request: &NodeOfflineRequest,
    ) -> Result<NodeOfflineResponse, HeartbeatError> {
        heartbeat::offline_with_pin(panel_url, request, self.panel_fingerprint.as_deref())
    }
}

pub trait AgentBackend: Send + Sync {
    fn server_names(&self) -> Vec<String>;
    fn stats(&self) -> NodeStats;
}

/// Reads the local server list from the Crafthost store and measures CPU and
/// RAM with the platform APIs.
pub struct SystemBackend {
    data_dir: PathBuf,
}

impl SystemBackend {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
        }
    }
}

impl AgentBackend for SystemBackend {
    fn server_names(&self) -> Vec<String> {
        crate::panel::load_config_from(&self.data_dir)
            .map(|config| {
                config
                    .servers
                    .into_iter()
                    .map(|server| server.name)
                    .filter(|name| !name.trim().is_empty())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn stats(&self) -> NodeStats {
        let (cpu_percent, memory_used_bytes, memory_total_bytes) =
            crate::node::stats::system_sample();
        NodeStats {
            cpu_percent,
            memory_used_bytes,
            memory_total_bytes,
            disk_free_bytes: None,
            disk_total_bytes: None,
            cpu_cores: None,
        }
    }
}

/// Runs the agent until `stop` is set or the platform shutdown handler fires.
/// Request failures never end the loop; the agent retries with backoff.
pub fn run_agent(
    config: &AgentConfig,
    transport: &dyn AgentTransport,
    backend: &dyn AgentBackend,
    stop: &Arc<AtomicBool>,
    out: &mut dyn Write,
) -> Result<(), String> {
    let panel = heartbeat::validate_panel_url(&config.panel_url)?;
    say(
        out,
        &format!("Crafthost node agent ({}) starting.", config.name),
    );
    say(out, &format!("Panel: {panel}"));
    say(
        out,
        &format!(
            "Heartbeat: every {}s, offline after {}s. No local port is opened.",
            config.heartbeat_interval.as_secs().max(1),
            crate::node::NODE_HEARTBEAT_TIMEOUT_SECONDS
        ),
    );
    let register = NodeRegisterRequest::new(&config.token, &config.name, &config.agent_version);
    let mut backoff = config.retry_initial;
    let mut stopped = false;
    loop {
        if stop_requested(stop) {
            stopped = true;
            break;
        }
        match transport.register(&panel, &register) {
            Ok(response) => {
                say(
                    out,
                    &format!(
                        "Registered with the panel as {} ({}).",
                        response.name, response.node_id
                    ),
                );
                backoff = config.retry_initial;
                break;
            }
            Err(error) => {
                let line = failure_line("Registration", &error);
                say(
                    out,
                    &format!("{line} Retrying in {}.", duration_label(backoff)),
                );
                if wait_for(stop, backoff) {
                    stopped = true;
                    break;
                }
                backoff = next_backoff(backoff, config.retry_max);
            }
        }
    }
    if !stopped {
        let mut heartbeat = NodeHeartbeatRequest::new(&config.token);
        let mut next_wait = Duration::ZERO;
        loop {
            if wait_for(stop, next_wait) {
                break;
            }
            let servers = backend.server_names();
            let stats = backend.stats();
            heartbeat.servers = servers.clone();
            heartbeat.server_count = servers.len() as u32;
            heartbeat.cpu_percent = stats.cpu_percent;
            heartbeat.memory_used_bytes = stats.memory_used_bytes;
            heartbeat.memory_total_bytes = stats.memory_total_bytes;
            match transport.heartbeat(&panel, &heartbeat) {
                Ok(_) => {
                    if backoff != config.retry_initial {
                        say(out, "Panel connection restored.");
                    }
                    backoff = config.retry_initial;
                    say(
                        out,
                        &format!(
                            "Heartbeat sent: {} server(s), CPU {}, memory {}.",
                            heartbeat.server_count,
                            cpu_label(stats.cpu_percent),
                            memory_label(stats.memory_used_bytes, stats.memory_total_bytes)
                        ),
                    );
                    next_wait = config.heartbeat_interval;
                }
                Err(error) => {
                    let line = failure_line("Heartbeat", &error);
                    say(
                        out,
                        &format!("{line} Retrying in {}.", duration_label(backoff)),
                    );
                    next_wait = backoff;
                    backoff = next_backoff(backoff, config.retry_max);
                }
            }
        }
    }
    match transport.offline(&panel, &NodeOfflineRequest::new(&config.token)) {
        Ok(response) => say(
            out,
            &format!("Node reported offline to the panel ({}).", response.node_id),
        ),
        Err(error) => say(
            out,
            &format!("Node stopped, but could not report offline to the panel: {error}"),
        ),
    }
    Ok(())
}

fn say(out: &mut dyn Write, line: &str) {
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn stop_requested(stop: &AtomicBool) -> bool {
    stop.load(Ordering::SeqCst) || crate::platform::shutdown_requested()
}

/// Waits for `duration`, but wakes up quickly when shutdown is requested.
fn wait_for(stop: &AtomicBool, duration: Duration) -> bool {
    let deadline = Instant::now() + duration;
    loop {
        if stop_requested(stop) {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let left = deadline.saturating_duration_since(now);
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
}

fn next_backoff(current: Duration, max: Duration) -> Duration {
    let doubled = current.saturating_mul(2);
    if doubled.is_zero() {
        Duration::from_millis(1)
    } else {
        doubled.min(max)
    }
}

fn duration_label(duration: Duration) -> String {
    if duration < Duration::from_secs(1) {
        format!("{}ms", duration.as_millis().max(1))
    } else {
        format!("{}s", duration.as_secs())
    }
}

fn failure_line(action: &str, error: &HeartbeatError) -> String {
    match error {
        HeartbeatError::Unauthorized(message) => format!(
            "{action} rejected: {message} The node token is expired or rotated; copy the current token from the panel and restart this node."
        ),
        HeartbeatError::Forbidden(message) => format!(
            "{action} refused: {message} Enable this node in the panel, then wait for the next retry."
        ),
        HeartbeatError::BadPanelUrl(message) => format!("{action} failed: {message}"),
        HeartbeatError::Server { status, message } => format!(
            "{action} failed: the panel answered with HTTP {status}: {message}"
        ),
        HeartbeatError::Network(message)
        | HeartbeatError::InvalidResponse(message) => format!("{action} failed: {message}"),
    }
}

fn cpu_label(cpu: Option<f32>) -> String {
    cpu.map(|value| format!("{value:.0}%"))
        .unwrap_or_else(|| "n/a".to_string())
}

fn memory_label(used: Option<u64>, total: Option<u64>) -> String {
    match (used, total) {
        (Some(used), Some(total)) => format!("{} / {}", format_bytes(used), format_bytes(total)),
        (None, Some(total)) => format!("? / {}", format_bytes(total)),
        _ => "n/a".to_string(),
    }
}

fn format_bytes(bytes: u64) -> String {
    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else {
        format!("{:.0} MiB", bytes as f64 / MIB as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn token() -> String {
        "ab".repeat(32)
    }

    struct FakeTransport {
        state: Mutex<Vec<String>>,
        register_failures: Mutex<Vec<HeartbeatError>>,
        heartbeat_failures: Mutex<Vec<HeartbeatError>>,
        stop_after_registers: Option<usize>,
        stop_after_heartbeats: Option<usize>,
        stop: Option<Arc<AtomicBool>>,
        last_heartbeat: Mutex<Option<NodeHeartbeatRequest>>,
    }

    impl FakeTransport {
        fn new() -> Self {
            Self {
                state: Mutex::new(Vec::new()),
                register_failures: Mutex::new(Vec::new()),
                heartbeat_failures: Mutex::new(Vec::new()),
                stop_after_registers: None,
                stop_after_heartbeats: None,
                stop: None,
                last_heartbeat: Mutex::new(None),
            }
        }

        fn calls(&self) -> Vec<String> {
            self.state.lock().unwrap().clone()
        }
    }

    impl AgentTransport for FakeTransport {
        fn register(
            &self,
            _panel_url: &str,
            request: &NodeRegisterRequest,
        ) -> Result<NodeRegisterResponse, HeartbeatError> {
            self.state.lock().unwrap().push("register".to_string());
            assert_eq!(request.token, token());
            let sent = self
                .state
                .lock()
                .unwrap()
                .iter()
                .filter(|call| *call == "register")
                .count();
            if self.stop_after_registers.is_some_and(|limit| sent >= limit) {
                if let Some(stop) = &self.stop {
                    stop.store(true, Ordering::SeqCst);
                }
            }
            if let Some(error) = self.register_failures.lock().unwrap().pop() {
                return Err(error);
            }
            Ok(NodeRegisterResponse {
                ok: true,
                node_id: "node-1".to_string(),
                name: "Phone".to_string(),
                heartbeat_seconds: 30,
                timeout_seconds: 90,
            })
        }

        fn heartbeat(
            &self,
            _panel_url: &str,
            request: &NodeHeartbeatRequest,
        ) -> Result<NodeHeartbeatResponse, HeartbeatError> {
            self.state.lock().unwrap().push("heartbeat".to_string());
            *self.last_heartbeat.lock().unwrap() = Some(request.clone());
            if let Some(error) = self.heartbeat_failures.lock().unwrap().pop() {
                return Err(error);
            }
            let sent = self
                .state
                .lock()
                .unwrap()
                .iter()
                .filter(|call| *call == "heartbeat")
                .count();
            if self
                .stop_after_heartbeats
                .is_some_and(|limit| sent >= limit)
            {
                if let Some(stop) = &self.stop {
                    stop.store(true, Ordering::SeqCst);
                }
            }
            Ok(NodeHeartbeatResponse {
                ok: true,
                node_id: "node-1".to_string(),
                heartbeat_seconds: 30,
            })
        }

        fn offline(
            &self,
            _panel_url: &str,
            request: &NodeOfflineRequest,
        ) -> Result<NodeOfflineResponse, HeartbeatError> {
            self.state.lock().unwrap().push("offline".to_string());
            assert_eq!(request.token, token());
            Ok(NodeOfflineResponse {
                ok: true,
                node_id: "node-1".to_string(),
            })
        }
    }

    struct FakeBackend;

    impl AgentBackend for FakeBackend {
        fn server_names(&self) -> Vec<String> {
            vec!["Survival".to_string(), "Creative".to_string()]
        }

        fn stats(&self) -> NodeStats {
            NodeStats {
                cpu_percent: Some(12.5),
                memory_used_bytes: Some(512 * 1024 * 1024),
                memory_total_bytes: Some(8 * 1024 * 1024 * 1024),
                disk_free_bytes: None,
                disk_total_bytes: None,
                cpu_cores: None,
            }
        }
    }

    fn test_config() -> AgentConfig {
        let mut config = AgentConfig::new("https://panel.example.test:8443", &token(), "Phone");
        config.heartbeat_interval = Duration::from_millis(5);
        config.retry_initial = Duration::from_millis(1);
        config.retry_max = Duration::from_millis(8);
        config
    }

    #[test]
    fn agent_registers_sends_load_and_reports_offline_on_stop() {
        let stop = Arc::new(AtomicBool::new(false));
        let mut transport = FakeTransport::new();
        transport.stop_after_heartbeats = Some(1);
        transport.stop = Some(Arc::clone(&stop));
        let mut out = Vec::new();
        run_agent(&test_config(), &transport, &FakeBackend, &stop, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("No local port is opened."), "{text}");
        assert!(
            text.contains("Registered with the panel as Phone (node-1)."),
            "{text}"
        );
        assert!(
            text.contains("Heartbeat sent: 2 server(s), CPU 12%, memory 512 MiB / 8.0 GiB."),
            "{text}"
        );
        assert!(
            text.contains("Node reported offline to the panel (node-1)."),
            "{text}"
        );
        assert!(
            !text.contains(&token()),
            "the token must never reach the console"
        );
        let calls = transport.calls();
        assert_eq!(calls.first().map(String::as_str), Some("register"));
        assert_eq!(calls.last().map(String::as_str), Some("offline"));
        let heartbeat = transport.last_heartbeat.lock().unwrap().clone().unwrap();
        assert_eq!(heartbeat.server_count, 2);
        assert_eq!(heartbeat.servers, vec!["Survival", "Creative"]);
        assert_eq!(heartbeat.cpu_percent, Some(12.5));
        assert_eq!(heartbeat.memory_used_bytes, Some(512 * 1024 * 1024));
        assert_eq!(heartbeat.memory_total_bytes, Some(8 * 1024 * 1024 * 1024));
    }

    #[test]
    fn panel_outage_retries_with_backoff_and_recovers() {
        let stop = Arc::new(AtomicBool::new(false));
        let mut transport = FakeTransport::new();
        transport.register_failures = Mutex::new(vec![
            HeartbeatError::Network("connection refused".to_string()),
            HeartbeatError::Network("connection refused".to_string()),
        ]);
        transport.stop_after_heartbeats = Some(1);
        transport.stop = Some(Arc::clone(&stop));
        let mut out = Vec::new();
        run_agent(&test_config(), &transport, &FakeBackend, &stop, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("Registration failed"), "{text}");
        assert!(text.contains("Retrying in 1ms."), "{text}");
        assert!(text.contains("Retrying in 2ms."), "{text}");
        assert!(text.contains("Registered with the panel"), "{text}");
        assert!(text.contains("Heartbeat sent"), "{text}");
        let calls = transport.calls();
        assert_eq!(calls.iter().filter(|call| *call == "register").count(), 3);
        assert_eq!(calls.iter().filter(|call| *call == "offline").count(), 1);
    }

    #[test]
    fn expired_token_prints_a_clear_message_and_keeps_retrying() {
        let stop = Arc::new(AtomicBool::new(false));
        let expired = HeartbeatError::Unauthorized(
            "The node token has expired. Rotate the token in the panel and start the node again."
                .to_string(),
        );
        let transport = FakeTransport {
            register_failures: Mutex::new(vec![expired.clone(), expired]),
            stop_after_registers: Some(2),
            stop: Some(Arc::clone(&stop)),
            ..FakeTransport::new()
        };
        let mut out = Vec::new();
        run_agent(&test_config(), &transport, &FakeBackend, &stop, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("Registration rejected"), "{text}");
        assert!(text.contains("expired or rotated"), "{text}");
        assert!(text.contains("Retrying in"), "{text}");
        assert!(!text.contains(&token()), "{text}");
        let calls = transport.calls();
        assert_eq!(
            calls.iter().filter(|call| *call == "register").count(),
            2,
            "{calls:?}"
        );
        assert_eq!(calls.last().map(String::as_str), Some("offline"));
    }

    #[test]
    fn disabled_node_prints_a_clear_message_and_keeps_retrying() {
        let stop = Arc::new(AtomicBool::new(false));
        let forbidden = HeartbeatError::Forbidden("This node is disabled.".to_string());
        let transport = FakeTransport {
            register_failures: Mutex::new(vec![forbidden.clone(), forbidden]),
            stop_after_registers: Some(2),
            stop: Some(Arc::clone(&stop)),
            ..FakeTransport::new()
        };
        let mut out = Vec::new();
        run_agent(&test_config(), &transport, &FakeBackend, &stop, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains("Registration refused: This node is disabled."),
            "{text}"
        );
        assert!(text.contains("Enable this node in the panel"), "{text}");
        assert!(text.contains("Retrying in 1ms."), "{text}");
        let calls = transport.calls();
        assert_eq!(
            calls.iter().filter(|call| *call == "register").count(),
            2,
            "{calls:?}"
        );
        assert_eq!(calls.last().map(String::as_str), Some("offline"));
    }

    #[test]
    fn wrong_panel_address_is_refused_before_any_request() {
        let stop = Arc::new(AtomicBool::new(false));
        let transport = FakeTransport::new();
        let mut config = test_config();
        config.panel_url = "http://192.168.1.5:8443".to_string();
        let mut out = Vec::new();
        let error = run_agent(&config, &transport, &FakeBackend, &stop, &mut out).unwrap_err();
        assert!(error.contains("https://"), "{error}");
        assert!(error.contains("http://192.168.1.5:8443"), "{error}");
        assert!(transport.calls().is_empty());
        assert!(!String::from_utf8(out).unwrap().contains(&token()));
    }

    #[test]
    fn node_restart_registers_again_and_reports_offline_each_time() {
        for _ in 0..2 {
            let stop = Arc::new(AtomicBool::new(false));
            let mut transport = FakeTransport::new();
            transport.stop_after_heartbeats = Some(1);
            transport.stop = Some(Arc::clone(&stop));
            let mut out = Vec::new();
            run_agent(&test_config(), &transport, &FakeBackend, &stop, &mut out).unwrap();
            let text = String::from_utf8(out).unwrap();
            assert!(text.contains("Registered with the panel"), "{text}");
            let calls = transport.calls();
            assert_eq!(calls.first().map(String::as_str), Some("register"));
            assert_eq!(calls.last().map(String::as_str), Some("offline"));
        }
    }

    #[test]
    fn token_resolution_prefers_argument_then_environment_then_file() {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-agent-token-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("node_token");
        let file_token = "cd".repeat(32);
        std::fs::write(&file, format!("{file_token}\n")).unwrap();
        let cli_token = "ab".repeat(32);
        let env_token = "ef".repeat(32);

        let resolved =
            resolve_token(Some(&cli_token), Some(&env_token), Some(&file), &dir).unwrap();
        assert_eq!(resolved.token, cli_token);
        assert_eq!(resolved.source, "the --token argument");
        let resolved = resolve_token(None, Some(&env_token), Some(&file), &dir).unwrap();
        assert_eq!(resolved.token, env_token);
        assert_eq!(resolved.source, ENV_NODE_TOKEN);
        let resolved = resolve_token(None, None, Some(&file), &dir).unwrap();
        assert_eq!(resolved.token, file_token);
        assert!(resolved.source.contains("node_token"));
        let default_file = resolve_token(None, None, None, &dir).unwrap();
        assert_eq!(default_file.token, file_token);

        let bad = resolve_token(Some("not-a-token"), None, None, &dir).unwrap_err();
        assert!(bad.contains("64 hex characters"), "{bad}");
        assert!(!bad.contains("not-a-token"), "{bad}");

        let missing_dir = dir.join("missing");
        let missing = resolve_token(None, None, None, &missing_dir).unwrap_err();
        assert!(missing.contains("No node token found"), "{missing}");
        assert!(missing.contains("CRAFTHOST_NODE_TOKEN"), "{missing}");
        let wrong_file = dir.join("bad_token");
        std::fs::write(&wrong_file, "secret-but-not-hex").unwrap();
        let bad_file = resolve_token(None, None, Some(&wrong_file), &dir).unwrap_err();
        assert!(bad_file.contains("64 hex characters"), "{bad_file}");
        assert!(!bad_file.contains("secret-but-not-hex"), "{bad_file}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn loopback_https_uses_the_local_panel_certificate_as_pin() {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-agent-pin-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let identity =
            crate::node::TlsIdentity::load_or_create(&dir, "panel", "crafthost-panel").unwrap();
        assert_eq!(
            loopback_panel_fingerprint("https://127.0.0.1:8443", &dir).unwrap(),
            Some(identity.fingerprint.clone())
        );
        assert_eq!(
            loopback_panel_fingerprint("https://localhost:8443/", &dir).unwrap(),
            Some(identity.fingerprint)
        );
        assert_eq!(
            loopback_panel_fingerprint("https://panel.example.test", &dir).unwrap(),
            None
        );
        assert_eq!(
            loopback_panel_fingerprint("http://127.0.0.1:8443", &dir).unwrap(),
            None
        );
        let empty = dir.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let missing = loopback_panel_fingerprint("https://127.0.0.1:8443", &empty).unwrap_err();
        assert!(missing.contains("panel_tls_cert.der"), "{missing}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn http_transport_reaches_local_panel_over_pinned_https() {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-agent-https-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (record, token) =
            crate::node::NodeRecord::new_token_node("node-phone", "Phone", "192.168.1.20:38412");
        let data = crate::panel::PanelData {
            nodes: vec![record],
            ..Default::default()
        };
        crate::panel::save_to(&dir, &data).unwrap();
        let server = crate::panel_web::start_panel_auto(dir.clone()).unwrap();
        server.wait_ready(Duration::from_secs(5)).unwrap();
        let url = server.url();
        let pin = loopback_panel_fingerprint(&url, &dir).unwrap();
        assert!(pin.is_some());
        let transport = HttpAgentTransport::with_panel_fingerprint(pin);
        let registered = transport
            .register(
                &url,
                &NodeRegisterRequest::new(&token, "Phone", crate::version::VERSION),
            )
            .unwrap();
        assert_eq!(registered.node_id, "node-phone");
        assert_eq!(registered.heartbeat_seconds, 30);
        let mut beat = NodeHeartbeatRequest::new(&token);
        beat.server_count = 1;
        beat.servers = vec!["Survival".to_string()];
        beat.cpu_percent = Some(5.0);
        beat.memory_used_bytes = Some(100);
        beat.memory_total_bytes = Some(200);
        assert!(transport.heartbeat(&url, &beat).unwrap().ok);
        let stored = crate::panel::load_nodes_from(&dir).unwrap().nodes[0].clone();
        assert_eq!(stored.status, crate::node::NodeStatus::Online);
        assert_eq!(stored.server_count, 1);
        assert_eq!(stored.cpu_percent, Some(5.0));
        assert!(
            transport
                .offline(&url, &NodeOfflineRequest::new(&token))
                .unwrap()
                .ok
        );
        let stored = crate::panel::load_nodes_from(&dir).unwrap().nodes[0].clone();
        assert_eq!(stored.status, crate::node::NodeStatus::Offline);
        drop(server);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn system_backend_lists_local_servers_and_reads_platform_load() {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-agent-backend-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let server_dir = dir.join("servers/survival");
        std::fs::create_dir_all(&server_dir).unwrap();
        let mut server = crate::model::ServerConfig::new("Survival", server_dir.clone());
        server.id = "s1".to_string();
        server.owner = "u-owner".to_string();
        let data = crate::panel::PanelData {
            config: crate::model::AppConfig {
                servers: vec![server],
                ..Default::default()
            },
            ..Default::default()
        };
        crate::panel::save_to(&dir, &data).unwrap();
        let backend = SystemBackend::new(&dir);
        assert_eq!(backend.server_names(), vec!["Survival"]);
        let stats = backend.stats();
        if let (Some(used), Some(total)) = (stats.memory_used_bytes, stats.memory_total_bytes) {
            assert!(total > 0 && used <= total);
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
