//! Optional public tunnel for inviting friends without router work.
//!
//! Desktop uses playit.gg (`playit.rs`). Pinggy is the Android-only relay:
//! Android has no playit agent, so Crafthost offers Pinggy there through an
//! embedded pure-Rust SSH client (`russh`). No account, no system `ssh`
//! program and no downloaded third-party executable are needed. The relay is
//! opt-in and only runs while the server is running. Pinggy's free session
//! currently expires after about 60 minutes and the public address changes
//! between sessions; the UI states both.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PINGGY_USER: &str = "tcp@free.pinggy.io";
/// Pinggy's free relay currently drops a session after about an hour. Stop a
/// little early so the app can reconnect before players hit the dead address.
pub const PINGGY_SESSION: Duration = Duration::from_secs(60 * 60);

/// Whether playit.gg publishes a local agent for this platform. Android has no
/// playit agent, so the app offers Pinggy there instead of a broken claim flow.
pub fn playit_supported() -> bool {
    crate::platform::playit::asset_name().is_some()
}

/// Pinggy is offered only on Android. Windows and Linux use playit.gg.
pub fn pinggy_supported() -> bool {
    cfg!(target_os = "android")
}
const PINGGY_RECONNECT_AFTER: Duration = Duration::from_secs(58 * 60);
const PINGGY_WARN_BEFORE: Duration = Duration::from_secs(10 * 60);

/// Production launches the system SSH client. Tests replace this boundary with
/// a local child process that prints the same address line, so the lifecycle is
/// real without depending on the public relay.
pub type Launcher = Arc<dyn Fn(u16) -> Result<Child, String> + Send + Sync>;

pub fn production_launcher() -> Launcher {
    Arc::new(launch)
}

/// Which SSH transport carries a Pinggy tunnel: a child process in tests (or
/// the legacy system SSH client) or the embedded pure-Rust SSH client that
/// works on every platform, including Android where no `ssh` binary exists.
enum Backend {
    Process(Child),
    Embedded {
        stop: Arc<AtomicBool>,
        done: Arc<AtomicBool>,
    },
}

/// One tunnel process and the public address it announced. Dropping the tunnel
/// kills the child even if the app is closed abruptly while the server is up.
pub struct Tunnel {
    backend: Backend,
    port: u16,
    started: Instant,
    public: Arc<Mutex<Option<String>>>,
    error: Arc<Mutex<Option<String>>>,
}

impl Tunnel {
    pub fn start(port: u16, launcher: &Launcher) -> Result<Self, String> {
        let mut child = launcher(port)?;
        let public = Arc::new(Mutex::new(None));
        let error = Arc::new(Mutex::new(None));
        if let Some(stdout) = child.stdout.take() {
            read_stream(stdout, public.clone(), error.clone());
        }
        if let Some(stderr) = child.stderr.take() {
            read_stream(stderr, public.clone(), error.clone());
        }
        let mut tunnel = Self {
            backend: Backend::Process(child),
            port,
            started: Instant::now(),
            public,
            error,
        };
        tunnel.wait_for_address()?;
        Ok(tunnel)
    }

    /// Starts Pinggy through the embedded SSH client. This is the production
    /// path on every platform so Windows, Linux and Android run the same code
    /// and do not depend on an installed `ssh` program.
    pub fn start_embedded(port: u16) -> Result<Self, String> {
        let public = Arc::new(Mutex::new(None));
        let error = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let worker_public = public.clone();
        let worker_error = error.clone();
        let worker_stop = stop.clone();
        let worker_done = done.clone();
        std::thread::spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    if let Ok(mut slot) = worker_error.lock() {
                        *slot = Some(format!("could not start the tunnel runtime: {error}"));
                    }
                    worker_done.store(true, Ordering::SeqCst);
                    return;
                }
            };
            runtime.block_on(run_embedded(port, worker_public, worker_error, worker_stop));
            worker_done.store(true, Ordering::SeqCst);
        });
        let mut tunnel = Self {
            backend: Backend::Embedded { stop, done },
            port,
            started: Instant::now(),
            public,
            error,
        };
        tunnel.wait_for_address()?;
        Ok(tunnel)
    }

    fn wait_for_address(&mut self) -> Result<(), String> {
        // The SSH session is spawned immediately, but the relay address arrives
        // asynchronously. Bound that wait so a connected-but-silent SSH session
        // becomes a retryable error instead of an endless "Connecting...".
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if self.public_address().is_some() {
                return Ok(());
            }
            if !self.is_running() {
                return Err(self
                    .error()
                    .unwrap_or_else(|| "the tunnel stopped before publishing an address".into()));
            }
            if let Some(error) = self.error() {
                self.stop();
                return Err(error);
            }
            if Instant::now() >= deadline {
                self.stop();
                return Err(
                    "timed out waiting for the public address; check the network, then retry"
                        .to_string(),
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn started(&self) -> Instant {
        self.started
    }

    pub fn expires_in(&self) -> Duration {
        PINGGY_SESSION.saturating_sub(self.started.elapsed())
    }

    /// Pinggy will be replaced before its free session dies. This is separate
    /// from a crashed SSH process, which is reported as an error instead.
    pub fn needs_reconnect(&self) -> bool {
        self.started.elapsed() >= PINGGY_RECONNECT_AFTER
    }

    pub fn expiry_warning(&self) -> Option<Duration> {
        let left = self.expires_in();
        (left <= PINGGY_WARN_BEFORE).then_some(left)
    }

    /// Test/UI fixture hook: make an otherwise real fake tunnel look old.
    #[doc(hidden)]
    pub fn backdate(&mut self, age: Duration) {
        self.started = Instant::now().checked_sub(age).unwrap_or_else(Instant::now);
    }

    pub fn public_address(&self) -> Option<String> {
        self.public.lock().ok().and_then(|slot| slot.clone())
    }

    pub fn error(&self) -> Option<String> {
        self.error.lock().ok().and_then(|slot| slot.clone())
    }

    pub fn is_running(&mut self) -> bool {
        match &mut self.backend {
            Backend::Process(child) => match child.try_wait() {
                Ok(None) => true,
                Ok(Some(status)) => {
                    if let Ok(mut slot) = self.error.lock() {
                        if slot.is_none() {
                            *slot = Some(format!("the tunnel exited with {status}"));
                        }
                    }
                    false
                }
                Err(error) => {
                    if let Ok(mut slot) = self.error.lock() {
                        *slot = Some(format!("could not check the tunnel: {error}"));
                    }
                    false
                }
            },
            Backend::Embedded { stop, done } => {
                !stop.load(Ordering::SeqCst) && !done.load(Ordering::SeqCst)
            }
        }
    }

    pub fn stop(&mut self) {
        match &mut self.backend {
            Backend::Process(child) => {
                let _ = child.kill();
                let _ = child.wait();
            }
            Backend::Embedded { stop, .. } => {
                stop.store(true, Ordering::SeqCst);
            }
        }
        if let Ok(mut slot) = self.public.lock() {
            *slot = None;
        }
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.stop();
    }
}

fn read_stream(
    stream: impl std::io::Read + Send + 'static,
    public: Arc<Mutex<Option<String>>>,
    error: Arc<Mutex<Option<String>>>,
) {
    std::thread::spawn(move || {
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            if let Some(address) = parse_address(&line) {
                if let Ok(mut slot) = public.lock() {
                    *slot = Some(address);
                }
            } else {
                let lower = line.to_ascii_lowercase();
                if lower.contains("error")
                    || lower.contains("failed")
                    || lower.contains("permission denied")
                {
                    if let Ok(mut slot) = error.lock() {
                        *slot = Some(line.trim().to_string());
                    }
                }
            }
        }
    });
}

/// Pinggy prints lines such as `tcp://abc.a.pinggy.link:40527`. Minecraft wants
/// `host:port`, so keep the parser free of process state and strip the scheme.
pub fn parse_address(line: &str) -> Option<String> {
    let marker = "tcp://";
    let start = line.find(marker)? + marker.len();
    let rest = line[start..].trim();
    let endpoint: String = rest
        .chars()
        .take_while(|ch| !ch.is_whitespace() && !matches!(ch, '"' | '\'' | ',' | ')'))
        .collect();
    let (host, port) = endpoint.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    if host.is_empty() || port == 0 || !is_pinggy_host(host) {
        return None;
    }
    Some(format!("{host}:{port}"))
}

/// Only accept the relay domains Pinggy actually uses. A malformed or
/// unexpected line must not be shown to the user as a public server address.
fn is_pinggy_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    [".pinggy.link", ".pinggy-free.link", ".pinggy.io"]
        .iter()
        .any(|suffix| host.ends_with(suffix))
}

fn ssh_program() -> String {
    if cfg!(windows) {
        let bundled = Path::new(r"C:\Windows\System32\OpenSSH\ssh.exe");
        if bundled.is_file() {
            return bundled.to_string_lossy().into_owned();
        }
    }
    "ssh".to_string()
}

fn launch(port: u16) -> Result<Child, String> {
    // Accept and remember Pinggy's host key on first use instead of disabling
    // host-key checking entirely.
    let known_hosts = std::env::temp_dir().join("crafthost-pinggy-known_hosts");
    let mut command = Command::new(ssh_program());
    command.args([
        "-T",
        "-p",
        "443",
        "-o",
        "StrictHostKeyChecking=accept-new",
        "-o",
        &format!("UserKnownHostsFile={}", known_hosts.to_string_lossy()),
        "-o",
        "ConnectTimeout=15",
        "-o",
        "ServerAliveInterval=30",
        "-o",
        "ServerAliveCountMax=3",
        "-o",
        "ExitOnForwardFailure=yes",
        "-o",
        "PubkeyAuthentication=no",
        "-o",
        "PreferredAuthentications=password",
        "-o",
        "NumberOfPasswordPrompts=1",
        "-R",
        &format!("0:127.0.0.1:{port}"),
        PINGGY_USER,
    ]);
    if cfg!(windows) {
        // Pinggy documents a blank password for unauthenticated tunnels. Windows
        // OpenSSH refuses to read it from a pipe, but its askpass hook accepts a
        // tiny local helper that prints a newline.
        let askpass = std::env::temp_dir().join("crafthost-pinggy-askpass.bat");
        std::fs::write(&askpass, "@echo off\r\necho.\r\n")
            .map_err(|error| format!("could not prepare the SSH password helper: {error}"))?;
        command
            .env("SSH_ASKPASS", &askpass)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env("DISPLAY", ":0");
    } else {
        command.args(["-o", "PreferredAuthentications=none"]);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not start the SSH tunnel client: {error}"))
}

const PINGGY_HOST: &str = "free.pinggy.io";
const PINGGY_PORT: u16 = 443;
const PINGGY_SSH_USER: &str = "tcp";

/// Embedded SSH client for Pinggy's free TCP relay. It works on Windows,
/// Linux and Android, where no system `ssh` program is available.
struct PinggyHandler {
    local_port: u16,
    known_hosts: PathBuf,
    error: Arc<Mutex<Option<String>>>,
}

impl russh::client::Handler for PinggyHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let key = server_public_key.public_key();
        let fingerprint = key.fingerprint(russh::keys::HashAlg::Sha256).to_string();
        let stored = std::fs::read_to_string(&self.known_hosts)
            .ok()
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty());
        if let Some(stored) = stored {
            if stored != fingerprint {
                if let Ok(mut slot) = self.error.lock() {
                    *slot = Some(format!(
                        "Pinggy's SSH server key changed (known {stored}, got {fingerprint}); refusing the tunnel."
                    ));
                }
                return Ok(false);
            }
        } else {
            let _ = std::fs::write(&self.known_hosts, format!("{fingerprint}\n"));
        }
        Ok(true)
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<russh::client::Msg>,
        _connected_address: &str,
        _connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: russh::client::ChannelOpenHandle,
        _session: &mut russh::client::Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        let local_port = self.local_port;
        tokio::spawn(async move {
            match tokio::net::TcpStream::connect(("127.0.0.1", local_port)).await {
                Ok(mut local) => {
                    let mut remote = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut local, &mut remote).await;
                }
                Err(_) => {
                    let _ = channel.close().await;
                }
            }
        });
        Ok(())
    }
}

fn set_error(error: &Arc<Mutex<Option<String>>>, text: String) {
    if let Ok(mut slot) = error.lock() {
        if slot.is_none() {
            *slot = Some(text);
        }
    }
}

async fn run_embedded(
    port: u16,
    public: Arc<Mutex<Option<String>>>,
    error: Arc<Mutex<Option<String>>>,
    stop: Arc<AtomicBool>,
) {
    if let Err(message) = embedded_session(port, &public, &error, &stop).await {
        if !stop.load(Ordering::SeqCst) {
            set_error(&error, message);
        }
    }
    if let Ok(mut slot) = public.lock() {
        *slot = None;
    }
}

async fn embedded_session(
    port: u16,
    public: &Arc<Mutex<Option<String>>>,
    error: &Arc<Mutex<Option<String>>>,
    stop: &Arc<AtomicBool>,
) -> Result<(), String> {
    let known_hosts = crate::platform::temp_dir().join("crafthost-pinggy-known_host_v2");
    let mut config = russh::client::Config::default();
    config.nodelay = true;
    config.keepalive_interval = Some(Duration::from_secs(30));
    let handler = PinggyHandler {
        local_port: port,
        known_hosts,
        error: error.clone(),
    };
    let mut handle = tokio::time::timeout(
        Duration::from_secs(20),
        russh::client::connect(Arc::new(config), (PINGGY_HOST, PINGGY_PORT), handler),
    )
    .await
    .map_err(|_| "timed out connecting to Pinggy".to_string())?
    .map_err(|err| format!("could not connect to Pinggy: {err}"))?;
    let auth = tokio::time::timeout(
        Duration::from_secs(15),
        handle.authenticate_none(PINGGY_SSH_USER),
    )
    .await
    .map_err(|_| "timed out signing in to Pinggy".to_string())?
    .map_err(|err| format!("Pinggy SSH sign-in failed: {err}"))?;
    if !auth.success() {
        let fallback = tokio::time::timeout(
            Duration::from_secs(15),
            handle.authenticate_password(PINGGY_SSH_USER, ""),
        )
        .await
        .map_err(|_| "timed out signing in to Pinggy".to_string())?
        .map_err(|err| format!("Pinggy SSH sign-in failed: {err}"))?;
        if !fallback.success() {
            return Err("Pinggy refused the SSH sign-in for the free tunnel.".to_string());
        }
    }
    let _allocated = tokio::time::timeout(
        Duration::from_secs(15),
        handle.tcpip_forward("127.0.0.1", 0),
    )
    .await
    .map_err(|_| "timed out asking Pinggy for a public port".to_string())?
    .map_err(|err| format!("Pinggy refused the remote forwarding request: {err}"))?;
    let mut channel = tokio::time::timeout(Duration::from_secs(15), handle.channel_open_session())
        .await
        .map_err(|_| "timed out opening the Pinggy session".to_string())?
        .map_err(|err| format!("could not open the Pinggy session: {err}"))?;
    tokio::time::timeout(Duration::from_secs(10), channel.request_shell(false))
        .await
        .map_err(|_| "timed out starting the Pinggy session".to_string())?
        .map_err(|err| format!("could not start the Pinggy session: {err}"))?;
    let mut buffer = Vec::new();
    let mut published = false;
    loop {
        if stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        match tokio::time::timeout(Duration::from_millis(200), channel.wait()).await {
            Ok(Some(russh::ChannelMsg::Data { data }))
            | Ok(Some(russh::ChannelMsg::ExtendedData { data, .. })) => {
                buffer.extend_from_slice(&data);
                if buffer.len() > 64 * 1024 {
                    let start = buffer.len() - 32 * 1024;
                    buffer.drain(..start);
                }
                let text = String::from_utf8_lossy(&buffer);
                if let Some(address) = parse_address(&text) {
                    if let Ok(mut slot) = public.lock() {
                        *slot = Some(address);
                    }
                    published = true;
                    buffer.clear();
                } else {
                    for line in text.lines() {
                        let lower = line.to_ascii_lowercase();
                        if lower.contains("error")
                            || lower.contains("failed")
                            || lower.contains("permission denied")
                            || lower.contains("too many")
                            || lower.contains("limit reached")
                        {
                            return Err(line.trim().to_string());
                        }
                    }
                }
            }
            Ok(Some(russh::ChannelMsg::Eof)) | Ok(Some(russh::ChannelMsg::Close)) | Ok(None) => {
                return Err(if published {
                    "the Pinggy tunnel closed".to_string()
                } else {
                    "the tunnel stopped before publishing an address".to_string()
                });
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pinggy_tcp_addresses_and_ignores_noise() {
        assert_eq!(
            parse_address("tcp://abc.a.pinggy.link:40527"),
            Some("abc.a.pinggy.link:40527".to_string())
        );
        assert_eq!(
            parse_address("Your tunnel is tcp://abc.a.pinggy.link:40527 (free)"),
            Some("abc.a.pinggy.link:40527".to_string())
        );
        assert_eq!(parse_address("tcp://abc.a.pinggy.link:0"), None);
        assert_eq!(
            parse_address("tcp://abc.run.pinggy-free.link:40527"),
            Some("abc.run.pinggy-free.link:40527".to_string())
        );
        assert_eq!(parse_address("tcp://evil.example:40527"), None);
        assert_eq!(parse_address("tcp://pinggy.link.evil.example:40527"), None);
        assert_eq!(parse_address("https://abc.a.pinggy.link"), None);
        assert_eq!(parse_address("starting local tunnel"), None);
    }

    fn fake_launcher() -> Launcher {
        Arc::new(|_port| {
            #[cfg(windows)]
            {
                Command::new("powershell.exe")
                    .args([
                        "-NoProfile",
                        "-Command",
                        "Write-Output 'tcp://fake.a.pinggy.link:45678'; Start-Sleep -Seconds 5",
                    ])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(|error| error.to_string())
            }
            #[cfg(not(windows))]
            {
                Command::new("sh")
                    .args(["-c", "echo tcp://fake.a.pinggy.link:45678; sleep 5"])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(|error| error.to_string())
            }
        })
    }

    #[test]
    fn tunnel_starts_reports_address_and_stops() {
        let launcher = fake_launcher();
        let mut tunnel = Tunnel::start(25565, &launcher).expect("fake tunnel");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while tunnel.public_address().is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert_eq!(
            tunnel.public_address().as_deref(),
            Some("fake.a.pinggy.link:45678")
        );
        assert!(tunnel.is_running());
        tunnel.stop();
        assert!(tunnel.public_address().is_none());
        assert!(!tunnel.is_running());
    }

    #[test]
    fn a_failed_tunnel_launch_reports_a_message() {
        let launcher: Launcher = Arc::new(|_| Err("no client".to_string()));
        assert!(Tunnel::start(25565, &launcher).is_err());
    }

    #[test]
    fn pinggy_session_warns_and_reconnects_before_the_hour_is_up() {
        let launcher = fake_launcher();
        let mut tunnel = Tunnel::start(25565, &launcher).expect("fake tunnel");
        assert!(tunnel.expiry_warning().is_none());
        assert!(!tunnel.needs_reconnect());
        tunnel.backdate(Duration::from_secs(52 * 60));
        assert!(tunnel.expiry_warning().is_some());
        assert!(!tunnel.needs_reconnect());
        tunnel.backdate(Duration::from_secs(59 * 60));
        assert!(tunnel.needs_reconnect());
        assert!(tunnel.expires_in() <= Duration::from_secs(2 * 60));
        tunnel.stop();
    }

    #[test]
    #[ignore = "connects to the real free.pinggy.io relay with the system SSH client"]
    fn live_pinggy_connects_and_stops() {
        let launcher = production_launcher();
        let mut tunnel = Tunnel::start(25565, &launcher).expect("real tunnel launch");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while tunnel.public_address().is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let address = tunnel.public_address().expect("public tunnel address");
        assert!(address.contains(".pinggy"));
        println!("live tunnel address: {address}");
        tunnel.stop();
    }

    #[test]
    #[ignore = "opens a real public Pinggy TCP relay through the embedded SSH client and round-trips bytes"]
    fn live_embedded_pinggy_carries_tcp_to_loopback() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};

        let listener = TcpListener::bind("127.0.0.1:0").expect("loopback listener");
        let local_port = listener.local_addr().expect("listener address").port();
        let echo = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4];
                if stream.read_exact(&mut buf).is_ok() {
                    let _ = stream.write_all(&buf);
                }
            }
        });

        let mut tunnel = Tunnel::start_embedded(local_port).expect("real embedded tunnel");
        let deadline = Instant::now() + Duration::from_secs(30);
        while tunnel.public_address().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        let address = tunnel.public_address().expect("public tunnel address");
        println!("embedded public address under test: {address}");
        let mut stream = TcpStream::connect(&address).expect("connect through the public relay");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("read timeout");
        stream.write_all(b"ping").expect("write through relay");
        let mut reply = [0u8; 4];
        stream.read_exact(&mut reply).expect("read through relay");
        assert_eq!(&reply, b"ping");
        tunnel.stop();
        let _ = echo.join();
    }

    #[test]
    #[ignore = "opens a real public Pinggy TCP relay and round-trips bytes through it"]
    fn live_pinggy_carries_tcp_to_loopback() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};

        let listener = TcpListener::bind("127.0.0.1:0").expect("loopback listener");
        let local_port = listener.local_addr().expect("listener address").port();
        let echo = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4];
                if stream.read_exact(&mut buf).is_ok() {
                    let _ = stream.write_all(&buf);
                }
            }
        });

        let mut tunnel = Tunnel::start(local_port, &production_launcher()).expect("real tunnel");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while tunnel.public_address().is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let address = tunnel.public_address().expect("public tunnel address");
        println!("public address under test: {address}");
        let mut stream = TcpStream::connect(&address).expect("connect through the public relay");
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .expect("read timeout");
        stream.write_all(b"ping").expect("write through relay");
        let mut reply = [0u8; 4];
        stream.read_exact(&mut reply).expect("read through relay");
        assert_eq!(&reply, b"ping");
        tunnel.stop();
        let _ = echo.join();
    }
}
