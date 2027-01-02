//! playit.gg account linking, agent management and per-server tunnels.
//!
//! The agent is playit's own program. Crafthost downloads the official release,
//! verifies the SHA-256 GitHub publishes for that asset, starts it as a child,
//! and talks to the Agent-Key API for addresses. Windows protects the account
//! secret with DPAPI; Linux uses the desktop keyring (Secret Service) and falls
//! back to a 0600 file when no keyring is available. The agent only ever
//! receives a short-lived, user-scoped secret file whose path (never the
//! secret) is on its command line.

use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{json, Value};

use crate::minecraft;
use crate::model;
use crate::secret_store::{LoadedSecret, SecretLocation};

const AGENT_VERSION_MARKER: &str = "agent-version";
const MAX_AGENT_BYTES: u64 = 64 * 1024 * 1024;
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const CLAIM_POLL: Duration = Duration::from_secs(2);
const CLAIM_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const ADDRESS_TIMEOUT: Duration = Duration::from_secs(25);
const FALLBACK_ADDRESS_GRACE: Duration = Duration::from_secs(5);
use crate::version::{PLAYIT_CLAIM_VERSION as CLAIM_VERSION, PLAYIT_USER_AGENT as USER_AGENT};

#[derive(Clone, Debug)]
pub struct Paths {
    pub root: PathBuf,
    pub release_api: String,
}

impl Default for Paths {
    fn default() -> Self {
        Self {
            root: model::data_dir().join("playit"),
            release_api: "https://api.github.com/repos/playit-cloud/playit-agent/releases/latest"
                .to_string(),
        }
    }
}

impl Paths {
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            release_api: "https://api.github.com/repos/playit-cloud/playit-agent/releases/latest"
                .to_string(),
        }
    }

    pub fn agent_path(&self) -> PathBuf {
        self.root.join(crate::platform::playit::agent_file_name())
    }

    fn secret_marker_path(&self) -> PathBuf {
        self.root.join(crate::platform::playit::secret_file_name())
    }

    fn version_path(&self) -> PathBuf {
        self.root.join(AGENT_VERSION_MARKER)
    }

    fn log_path(&self) -> PathBuf {
        self.root.join("agent.log")
    }

    fn registry_path(&self) -> PathBuf {
        self.root.join("tunnels.json")
    }
}

#[derive(Clone, Debug)]
pub struct Api {
    pub base: String,
}

impl Default for Api {
    fn default() -> Self {
        Self {
            base: "https://api.playit.gg".to_string(),
        }
    }
}

impl Api {
    pub fn at(base: impl Into<String>) -> Self {
        Self { base: base.into() }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ClaimPhase {
    #[default]
    Idle,
    Installing,
    WaitingForUserVisit,
    WaitingForUser,
    Exchanging,
    Linked,
    Error,
}

impl ClaimPhase {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Idle => "Ready",
            Self::Installing => "Downloading the playit.gg agent",
            Self::WaitingForUserVisit => "Open the claim link",
            Self::WaitingForUser => "Waiting for approval on playit.gg",
            Self::Exchanging => "Finishing account linking",
            Self::Linked => "Linked",
            Self::Error => "Setup failed",
        }
    }

    pub fn is_waiting(&self) -> bool {
        matches!(
            self,
            Self::Installing | Self::WaitingForUserVisit | Self::WaitingForUser | Self::Exchanging
        )
    }
}

#[derive(Clone, Debug, Default)]
pub struct ClaimProgress {
    pub phase: ClaimPhase,
    pub code: Option<String>,
    pub percent: f32,
    pub note: String,
}

/// A secret returned by a finished playit.gg claim, with the store that holds
/// it so the app can show the one-time fallback notice when needed.
pub struct LinkedSecret {
    pub secret: String,
    pub location: SecretLocation,
}

pub struct Setup {
    pub open: bool,
    pub progress: Arc<Mutex<ClaimProgress>>,
    pub result: Arc<Mutex<Option<Result<LinkedSecret, String>>>>,
    pub cancel: Arc<AtomicBool>,
    /// Invalidates an older setup worker after cancel or re-link. A worker may
    /// only publish progress/result for the attempt that started it.
    generation: Arc<AtomicU64>,
    result_generation: Arc<AtomicU64>,
    pub active: bool,
    /// Claim code whose browser page was already opened automatically.
    pub claim_opened: Option<String>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            open: false,
            progress: Arc::new(Mutex::new(ClaimProgress::default())),
            result: Arc::new(Mutex::new(None)),
            cancel: Arc::new(AtomicBool::new(false)),
            generation: Arc::new(AtomicU64::new(0)),
            result_generation: Arc::new(AtomicU64::new(0)),
            active: false,
            claim_opened: None,
        }
    }
}

impl Setup {
    pub fn progress(&self) -> ClaimProgress {
        self.progress.lock().map(|p| p.clone()).unwrap_or_default()
    }
}

/// playit's create refusal for an unverified email. It is a warning, not a
/// terminal tunnel error: an existing tunnel still works, and the user can
/// open the verification page and press Check again.
pub fn is_verification_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    error.contains("RequiresVerifiedAccount")
        || lower.contains("requires a verified email")
        || lower.contains("requires verified email")
}

/// What playit.gg says about the linked account. The app shows this as a
/// warning only: an unverified account can still have a working tunnel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AccountState {
    /// The account has not been linked on this Windows user yet.
    #[default]
    NotLinked,
    /// Linked, but playit.gg has not answered the account probe yet.
    Unknown,
    /// Linked, but playit.gg says the email is not verified (or the account is
    /// still a guest).
    EmailNotVerified,
    /// Linked and verified, but the account has no tunnel yet.
    NoTunnel,
    /// Linked and at least one tunnel exists on the account.
    TunnelPresent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountInfo {
    /// playit's `permissions.account_status` value.
    pub status: String,
    /// `None` when the tunnel list could not be read. The account status is
    /// still useful, so a list failure must not hide an unverified email.
    pub tunnel_count: Option<usize>,
}

/// One install-wide playit account/agent. The secret never appears in debug
/// output or logs.
pub struct Playit {
    pub paths: Paths,
    pub api: Api,
    secret: Option<String>,
    pub secret_error: Option<String>,
    /// Where the loaded or linked playit secret is stored.
    pub secret_location: Option<SecretLocation>,
    pub agent: Option<Agent>,
    pub setup: Setup,
    /// Last successful account probe. `None` means not checked yet.
    pub account: Option<AccountInfo>,
    pub account_error: Option<String>,
    account_result: Arc<Mutex<Option<Result<AccountInfo, String>>>>,
    account_running: bool,
    account_probe_at: Option<Instant>,
}

impl Default for Playit {
    fn default() -> Self {
        Self::new(Paths::default(), Api::default())
    }
}

impl Playit {
    pub fn new(paths: Paths, api: Api) -> Self {
        cleanup_stale_handoffs(&paths);
        let (secret, secret_error, secret_location) = match load_secret(&paths) {
            Ok(Some(loaded)) => (Some(loaded.value), None, Some(loaded.location)),
            Ok(None) => (None, None, None),
            Err(error) => (None, Some(error), None),
        };
        Self {
            paths,
            api,
            secret,
            secret_error,
            secret_location,
            agent: None,
            setup: Setup::default(),
            account: None,
            account_error: None,
            account_result: Arc::new(Mutex::new(None)),
            account_running: false,
            account_probe_at: None,
        }
    }

    pub fn linked(&self) -> bool {
        self.secret.is_some()
    }

    pub fn secret(&self) -> Option<&str> {
        self.secret.as_deref()
    }

    #[doc(hidden)]
    pub fn set_secret_for_test(&mut self, secret: &str) {
        self.secret = Some(secret.to_string());
        self.secret_location = Some(SecretLocation::PrivateFile);
        self.secret_error = None;
        self.account = None;
        self.account_error = None;
    }

    /// Starts one background account probe. It asks playit for the account
    /// status and the account-wide tunnel list, so the UI can tell "not
    /// linked", "email not verified", "no tunnel" and "tunnel present" apart.
    pub fn probe_account(&mut self) {
        if self.account_running
            || !self.linked()
            || self
                .account_probe_at
                .is_some_and(|at| at.elapsed() < Duration::from_secs(30))
        {
            return;
        }
        let Some(secret) = self.secret.clone() else {
            return;
        };
        let api = self.api.clone();
        let slot = self.account_result.clone();
        self.account_running = true;
        self.account_probe_at = Some(Instant::now());
        self.account_error = None;
        std::thread::spawn(move || {
            let result = account_info(&api, &secret);
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(result);
            }
        });
    }

    /// Takes a finished account probe. Returns whether the state changed.
    pub fn poll_account(&mut self) -> bool {
        if !self.account_running {
            return false;
        }
        let result = self
            .account_result
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        let Some(result) = result else {
            return false;
        };
        self.account_running = false;
        match result {
            Ok(info) => {
                self.account = Some(info);
                self.account_error = None;
            }
            Err(error) => self.account_error = Some(error),
        }
        true
    }

    /// Re-probes the account immediately. The normal probe has a 30-second
    /// throttle; the Check again button must bypass it so a just-opened
    /// verification link is reflected without a wait.
    pub fn check_account_now(&mut self) {
        self.account_probe_at = None;
        self.probe_account();
    }

    pub fn account_state(&self) -> AccountState {
        if !self.linked() {
            return AccountState::NotLinked;
        }
        let Some(info) = &self.account else {
            return AccountState::Unknown;
        };
        let status = info.status.trim().to_ascii_lowercase();
        if matches!(
            status.as_str(),
            "email_not_verified" | "email-not-verified" | "guest" | "unverified"
        ) {
            return AccountState::EmailNotVerified;
        }
        match info.tunnel_count {
            Some(0) => AccountState::NoTunnel,
            Some(_) => AccountState::TunnelPresent,
            None => AccountState::Unknown,
        }
    }

    pub fn agent_installed(&self) -> bool {
        self.paths.agent_path().is_file()
    }

    pub fn begin_setup(&mut self) {
        if self.setup.active {
            return;
        }
        let paths = self.paths.clone();
        let api = self.api.clone();
        let existing = self.secret.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let generation = self.setup.generation.clone();
        let attempt = generation.fetch_add(1, Ordering::SeqCst) + 1;
        let progress = Arc::new(Mutex::new(ClaimProgress {
            phase: ClaimPhase::Installing,
            percent: 0.01,
            note: "Preparing the official playit.gg agent".to_string(),
            code: None,
        }));
        let result = Arc::new(Mutex::new(None));
        self.setup.open = true;
        self.setup.active = true;
        self.setup.claim_opened = None;
        self.setup.cancel = cancel.clone();
        self.setup.progress = progress.clone();
        self.setup.result = result.clone();
        let worker_progress = progress.clone();
        let worker_cancel = cancel.clone();
        let worker_generation = generation.clone();
        let worker_result_generation = self.setup.result_generation.clone();
        std::thread::spawn(move || {
            let outcome = prepare_and_link(&paths, &api, existing, &worker_cancel, &mut |update| {
                if worker_generation.load(Ordering::SeqCst) == attempt {
                    if let Ok(mut slot) = worker_progress.lock() {
                        *slot = update;
                    }
                }
            });
            if worker_generation.load(Ordering::SeqCst) != attempt {
                return;
            }
            if let Ok(mut slot) = worker_progress.lock() {
                match &outcome {
                    Ok(_) => {
                        slot.phase = ClaimPhase::Linked;
                        slot.percent = 1.0;
                        slot.note = format!(
                            "playit.gg is linked for {}.",
                            crate::platform::account_scope()
                        );
                    }
                    Err(error) => {
                        slot.phase = ClaimPhase::Error;
                        slot.note = error.clone();
                    }
                }
            }
            if let Ok(mut slot) = result.lock() {
                worker_result_generation.store(attempt, Ordering::SeqCst);
                *slot = Some(outcome);
            }
        });
    }

    /// Applies a finished claim/install worker to the live state. Returns a
    /// message when a toast is warranted.
    pub fn poll_setup(&mut self) -> Option<Result<(), String>> {
        let result = self
            .setup
            .result
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        let result = result?;
        if self.setup.result_generation.load(Ordering::SeqCst)
            != self.setup.generation.load(Ordering::SeqCst)
        {
            return None;
        }
        let was_cancelled = self.setup.cancel.load(Ordering::SeqCst);
        self.setup.active = false;
        match result {
            Ok(linked) => {
                self.secret = Some(linked.secret);
                self.secret_location = Some(linked.location);
                self.secret_error = None;
                self.account = None;
                self.account_error = None;
                if let Ok(mut progress) = self.setup.progress.lock() {
                    progress.phase = ClaimPhase::Linked;
                    progress.percent = 1.0;
                    progress.note = format!(
                        "playit.gg is linked for {}.",
                        crate::platform::account_scope()
                    );
                }
                Some(Ok(()))
            }
            Err(error) if was_cancelled => {
                // Closing the dialog is not a setup failure worth toasting.
                let _ = error;
                None
            }
            Err(error) => {
                if let Ok(mut progress) = self.setup.progress.lock() {
                    progress.phase = ClaimPhase::Error;
                    progress.note = error.clone();
                }
                Some(Err(error))
            }
        }
    }

    pub fn cancel_setup(&mut self) {
        self.setup.cancel.store(true, Ordering::SeqCst);
        self.setup.generation.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut result) = self.setup.result.lock() {
            *result = None;
        }
        self.setup.active = false;
        if let Ok(mut progress) = self.setup.progress.lock() {
            if progress.phase.is_waiting() {
                progress.phase = ClaimPhase::Error;
                progress.note =
                    "Playit.gg setup was cancelled. You can retry when ready.".to_string();
            }
        }
    }

    pub fn ensure_agent(&mut self) -> Result<(), String> {
        if let Some(agent) = self.agent.as_mut() {
            if agent.is_running() {
                return Ok(());
            }
            let error = agent
                .error()
                .unwrap_or_else(|| "the playit.gg agent stopped".to_string());
            self.agent = None;
            return Err(error);
        }
        let secret = self.secret.clone().ok_or_else(|| {
            "playit.gg is not linked yet. Open Test join and click Set up playit.gg.".to_string()
        })?;
        if !self.agent_installed() {
            return Err(
                "the playit.gg agent is not installed yet. Open Set up playit.gg and finish setup."
                    .to_string(),
            );
        }
        // Known playit agent issue: on IPv4-only networks the agent can dial
        // the IPv6 control address first and never complete the UDP data
        // channel. Ask playit to use IPv4 only on this agent when the host has
        // no IPv6 route. This is best effort and never blocks a working agent.
        match ensure_ipv4_control(&self.api, &secret) {
            Ok(true) => {
                crate::applog::info("playit.gg routing set to IPv4-only for this network");
            }
            Ok(false) => {}
            Err(error) => {
                crate::applog::info(&format!("playit.gg routing check skipped: {error}"));
            }
        }
        self.agent = Some(Agent::start(&self.paths, &secret)?);
        Ok(())
    }

    pub fn stop_agent(&mut self) {
        if let Some(mut agent) = self.agent.take() {
            agent.stop();
        }
    }

    /// Forgets the saved account and removes the installed agent so the next
    /// claim downloads the current release. Used when a key was revoked or the
    /// agent is too old to manage tunnels.
    pub fn unlink(&mut self) {
        self.stop_agent();
        let _ = clear_secret(&self.paths);
        let _ = fs::remove_file(self.paths.agent_path());
        let _ = fs::remove_file(self.paths.version_path());
        self.secret = None;
        self.secret_location = None;
        self.secret_error = None;
        self.account = None;
        self.account_error = None;
        self.account_probe_at = None;
    }

    /// Saves the last known public address and tunnel ids for one server. This
    /// is the server's playit state file: it survives Stop, app exit and a
    /// crash, and it is never used to delete the tunnel. The ids are not
    /// secret; the account secret stays in the DPAPI marker.
    pub fn remember_tunnels(&self, server_id: &str, tunnels: &ServerTunnels) {
        let ids = tunnels
            .primary
            .iter()
            .chain(tunnels.fallback.iter())
            .chain(tunnels.bedrock.iter())
            .chain(tunnels.packs.iter())
            .map(|tunnel| tunnel.id.clone())
            .collect::<Vec<_>>();
        let address = tunnels
            .primary
            .as_ref()
            .map(|tunnel| tunnel.address.clone())
            .unwrap_or_default();
        let mut state = read_registry(&self.paths);
        state.insert(
            server_id.to_string(),
            json!({ "address": address, "tunnel_ids": ids }),
        );
        write_registry(&self.paths, &state);
    }

    /// The last address this server had, even while it is stopped.
    pub fn last_address(&self, server_id: &str) -> Option<String> {
        read_registry(&self.paths)
            .get(server_id)
            .and_then(|value| value.get("address"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|address| !address.is_empty())
            .map(str::to_string)
    }

    pub fn clear_tunnel_registry(&self) {
        let _ = fs::remove_file(self.paths.registry_path());
    }
}

/// A per-run playit agent child. Dropping it kills the relay process.
pub struct Agent {
    child: Child,
    secret_path: PathBuf,
    /// The agent's stderr is read by a monitor thread. Keeping its last line
    /// lets a later exit (including playit's "over the agent limit" message)
    /// reach the UI instead of only reporting a process status.
    stderr: Arc<Mutex<Option<String>>>,
}

impl Agent {
    pub fn start(paths: &Paths, secret: &str) -> Result<Self, String> {
        fs::create_dir_all(&paths.root)
            .map_err(|error| format!("could not create the playit folder: {error}"))?;
        let agent_path = paths.agent_path();
        if !agent_path.is_file() {
            return Err("the playit.gg agent is not installed".to_string());
        }
        let secret_path = paths.root.join(format!(
            ".agent-secret-{}-{}.toml",
            std::process::id(),
            random_claim_code()
        ));
        #[cfg(target_os = "linux")]
        let mut file = {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&secret_path)
                .map_err(|error| format!("could not prepare the playit agent secret: {error}"))?
        };
        #[cfg(not(target_os = "linux"))]
        let mut file = fs::File::create(&secret_path)
            .map_err(|error| format!("could not prepare the playit agent secret: {error}"))?;
        // The agent's own format. The file lives in the per-user app data
        // folder (Windows profile ACL or Linux 0600 secret), and is removed
        // after a short grace period, on drop, or on the next start if the
        // process crashed during the handoff.
        if let Err(error) = writeln!(file, "secret_key = \"{}\"", secret) {
            let _ = fs::remove_file(&secret_path);
            return Err(format!(
                "could not prepare the playit agent secret: {error}"
            ));
        }
        if let Err(error) = file.sync_all() {
            let _ = fs::remove_file(&secret_path);
            return Err(format!(
                "could not prepare the playit agent secret: {error}"
            ));
        }
        drop(file);
        let socket = crate::platform::playit::agent_socket(&paths.root, std::process::id());
        let mut command = Command::new(&agent_path);
        command
            .arg("--secret-path")
            .arg(&secret_path)
            .arg("--socket-path")
            .arg(&socket)
            .arg("--log-path")
            .arg(paths.log_path())
            // The playit daemon currently reads its secret file, not this
            // variable. Supplying it as well keeps the secret off the command
            // line for wrappers/agent versions that accept the documented
            // SECRET_KEY environment.
            .env("SECRET_KEY", secret)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                let _ = fs::remove_file(&secret_path);
                return Err(format!("could not start the playit.gg agent: {error}"));
            }
        };
        // Catch the common immediate failures (bad secret/path) before the UI
        // reports the tunnel as connected.
        std::thread::sleep(Duration::from_millis(250));
        if let Ok(Some(status)) = child.try_wait() {
            let _ = fs::remove_file(&secret_path);
            let mut detail = String::new();
            if let Some(mut stderr) = child.stderr.take() {
                let _ = stderr.read_to_string(&mut detail);
            }
            let detail = detail
                .lines()
                .last()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(|line| format!(": {line}"))
                .unwrap_or_default();
            return Err(format!(
                "the playit.gg agent exited immediately with {status}{detail}. Check the playit log."
            ));
        }
        let error = Arc::new(Mutex::new(None));
        if let Some(stderr) = child.stderr.take() {
            let slot = error.clone();
            std::thread::spawn(move || {
                let mut text = String::new();
                let mut reader = std::io::BufReader::new(stderr);
                let _ = reader.read_to_string(&mut text);
                if !text.trim().is_empty() {
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(text.lines().last().unwrap_or("").trim().to_string());
                    }
                }
            });
        }
        let agent = Self {
            child,
            secret_path,
            stderr: error,
        };
        // Let playit read the handoff file, then remove the plaintext copy.
        let cleanup = agent.secret_path.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(3));
            let _ = fs::remove_file(cleanup);
        });
        Ok(agent)
    }

    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn error(&mut self) -> Option<String> {
        match self.child.try_wait() {
            Ok(Some(status)) => {
                let detail = self
                    .stderr
                    .lock()
                    .ok()
                    .and_then(|slot| slot.clone())
                    .filter(|line| !line.trim().is_empty());
                Some(match detail {
                    Some(detail) => {
                        format!("the playit.gg agent exited with {status}: {detail}")
                    }
                    None => format!("the playit.gg agent exited with {status}"),
                })
            }
            Err(error) => Some(format!("could not check the playit.gg agent: {error}")),
            Ok(None) => None,
        }
    }

    pub fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.secret_path);
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A crash during the three-second handoff window must not leave a plaintext
/// secret behind. Startup removes old handoff files; the active app's own file
/// is recent and remains until the agent has read it.
fn cleanup_stale_handoffs(paths: &Paths) {
    let Ok(entries) = fs::read_dir(&paths.root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(".agent-secret-") || !name.ends_with(".toml") {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .map(|age| age > Duration::from_secs(10 * 60))
            .unwrap_or(true);
        if old {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[derive(Clone, Debug)]
pub struct PublicTunnel {
    pub id: String,
    pub address: String,
}

#[derive(Clone, Debug, Default)]
pub struct ServerTunnels {
    pub primary: Option<PublicTunnel>,
    pub fallback: Option<PublicTunnel>,
    /// Optional raw UDP Bedrock companion for a Geyser Java server.
    pub bedrock: Option<PublicTunnel>,
    /// Optional raw TCP tunnel for Crafthost's merged resource-pack host.
    pub packs: Option<PublicTunnel>,
    pub warning: Option<String>,
}

/// The playit.gg tunnel types Crafthost can request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TunnelKind {
    /// playit's free game-specific tunnel. It speaks the Minecraft Java
    /// protocol and gives a `name.joinmc.link` address without a public port.
    MinecraftJava,
    /// An arbitrary TCP port; playit's plan decides whether it is allowed.
    RawTcp,
    /// An arbitrary UDP port for Bedrock/Geyser or another UDP service. The
    /// raw-ports schema accepts `udp`; the plan decides whether the account
    /// may create it, so Crafthost does not block it preemptively.
    RawUdp,
}

/// Whether the saved software label is a Minecraft Java game server. Proxies,
/// Bedrock/unknown imported folders and anything else deliberately return
/// false: a Java tunnel must not be silently used for a non-Java port.
pub fn is_java_game_server(software: &str) -> bool {
    crate::loader::ServerFlavor::from_software(software).is_some_and(|flavor| !flavor.is_proxy())
}

/// Bedrock is a UDP protocol, so it is never a candidate for Crafthost's TCP
/// invite tunnels even when a folder was imported with a Bedrock label.
pub fn is_bedrock_server(software: &str) -> bool {
    software.to_ascii_lowercase().contains("bedrock")
}

/// The local port a playit tunnel points at. Raw UDP always uses the explicit
/// Bedrock/UDP port; Java and raw TCP use the server's actual listen port.
pub fn local_port(cfg: &crate::model::ServerConfig, server_port: u16) -> u16 {
    if cfg.playit_tunnel == crate::model::PlayitTunnel::RawUdp {
        cfg.bedrock_port
    } else {
        server_port
    }
}

/// Resolve the saved choice against the server's detected software.
pub fn tunnel_kind_for(
    software: &str,
    choice: crate::model::PlayitTunnel,
) -> Result<TunnelKind, String> {
    let java = is_java_game_server(software);
    match choice {
        crate::model::PlayitTunnel::RawTcp => Ok(TunnelKind::RawTcp),
        crate::model::PlayitTunnel::RawUdp => Ok(TunnelKind::RawUdp),
        crate::model::PlayitTunnel::MinecraftJava if java => Ok(TunnelKind::MinecraftJava),
        crate::model::PlayitTunnel::Auto if java => Ok(TunnelKind::MinecraftJava),
        crate::model::PlayitTunnel::MinecraftJava | crate::model::PlayitTunnel::Auto => {
            let what = crate::loader::ServerFlavor::from_software(software)
                .map(|flavor| flavor.label().to_string())
                .unwrap_or_else(|| {
                    if software.trim().is_empty() {
                        "unknown software".to_string()
                    } else {
                        software.trim().to_string()
                    }
                });
            let remedy = if is_bedrock_server(software) {
                "Bedrock uses UDP. Choose Raw UDP (plan-checked by playit) for this server's Bedrock port; the free Java TCP tunnel cannot carry it."
            } else {
                "Choose Raw TCP or Raw UDP (plan-checked by playit, matching this server's listener)."
            };
            Err(format!(
                "playit.gg's free Minecraft Java tunnel cannot serve {what}. It only forwards the \
                 Minecraft Java game protocol. {remedy}"
            ))
        }
    }
}

#[derive(Debug, Deserialize)]
struct Envelope {
    status: String,
    data: Value,
}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Deserialize)]
struct ReleaseAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
    #[serde(default)]
    size: u64,
}

#[derive(Debug, Deserialize)]
struct RunData {
    #[serde(default)]
    agent_id: String,
    #[serde(default)]
    permissions: Permissions,
}

#[derive(Debug, Default, Deserialize)]
struct Permissions {
    #[serde(default)]
    has_premium: bool,
    /// `guest`, `email_not_verified` (also seen as `email-not-verified`) or
    /// `verified`. Kept as text so a new playit value is shown, not guessed.
    #[serde(default)]
    account_status: String,
}

#[derive(Debug, Deserialize)]
struct ApiTunnel {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    connect_addresses: Vec<ConnectAddress>,
    #[serde(default)]
    display_address: String,
    #[serde(default)]
    tunnel_type: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    port_allocation_requests: Vec<PortAllocationRequest>,
    /// Playit's own terminal reasons, such as `AgentOverLimit` or
    /// `TunnelDisabled`. They are authoritative; do not replace them with a
    /// guessed plan message.
    #[serde(default, deserialize_with = "deserialize_null_default")]
    offline_reasons: Vec<String>,
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Deserialize)]
struct PortAllocationRequest {
    #[serde(default)]
    status: String,
}

/// The older `/tunnels/list` endpoint is the account-wide view: it includes
/// playit's actual allowed/claimed port counts and the agent-over-limit flag.
/// The `/v1/tunnels/list` response used for addresses does not include either.
#[derive(Debug, Default, Deserialize)]
struct AccountSnapshot {
    #[serde(default)]
    tunnels: Vec<AccountTunnel>,
    #[serde(default)]
    tcp_alloc: AllocatedPorts,
    #[serde(default)]
    udp_alloc: AllocatedPorts,
}

#[derive(Debug, Default, Deserialize)]
struct AccountTunnel {
    #[serde(default)]
    agent_over_limit: bool,
}

#[derive(Debug, Default, Deserialize)]
struct AllocatedPorts {
    #[serde(default)]
    allowed: u32,
    #[serde(default)]
    claimed: u32,
}

#[derive(Debug, Deserialize)]
struct ConnectAddress {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    value: Value,
}

#[derive(Clone, Debug)]
pub struct ListedTunnel {
    pub id: String,
    pub name: String,
    pub address: String,
    pub tunnel_type: Option<String>,
    pub allocation_statuses: Vec<String>,
    pub offline_reasons: Vec<String>,
}

fn post(api: &Api, path: &str, secret: Option<&str>, body: &Value) -> Result<Value, String> {
    let url = format!("{}{}", api.base.trim_end_matches('/'), path);
    let mut request = ureq::post(&url)
        .config()
        .timeout_global(Some(HTTP_TIMEOUT))
        .timeout_connect(Some(HTTP_TIMEOUT))
        .http_status_as_error(false)
        .build()
        .header("User-Agent", USER_AGENT)
        .header("Content-Type", "application/json");
    if let Some(secret) = secret {
        request = request.header("Authorization", &format!("Agent-Key {secret}"));
    }
    let mut response = request
        .send(body.to_string())
        .map_err(|error| format!("could not reach playit.gg: {error}"))?;
    let status = response.status();
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|error| format!("could not read playit.gg's response: {error}"))?;
    let envelope: Envelope = serde_json::from_str(&text).map_err(|_| {
        if status == 429 {
            "playit.gg is rate-limiting requests. Wait a minute, then retry.".to_string()
        } else {
            format!("unexpected response from playit.gg (HTTP {status})")
        }
    })?;
    match envelope.status.as_str() {
        "success" => Ok(envelope.data),
        "fail" => {
            let code = envelope.data.as_str().unwrap_or("unknown error");
            Err(format!(
                "{} [playit API: HTTP {status}, {}]",
                api_error(code, false),
                text.trim()
            ))
        }
        "error" => {
            let message = envelope
                .data
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            Err(format!(
                "{} [playit API: HTTP {status}, {}]",
                api_error(message, true),
                text.trim()
            ))
        }
        other => Err(format!("unexpected playit.gg response status {other}")),
    }
}

fn api_error(code: &str, generic: bool) -> String {
    if let Some(message) = plan_refusal(code, None) {
        return message;
    }
    match code {
        "RegionRequiresPlayitPremium" | "PublicPortRequiresPlayitPremium" => {
            "playit.gg requires Premium for that region or public port. Crafthost only asks for the free global region and an automatic port.".to_string()
        }
        "RegionNotSupported" => {
            "playit.gg does not support the requested region. Crafthost asks for the free global region; retry.".to_string()
        }
        "TunnelTypeBlockedOnRegion" => {
            "playit.gg blocks this tunnel type in the selected region. Crafthost asks for the free global region; retry.".to_string()
        }
        "EndpointDoesNotSupportProtocol" => {
            "playit.gg's selected endpoint does not support this tunnel protocol. Retry.".to_string()
        }
        "PortAllocDoesNotMatchPortDetails" => {
            "playit.gg's port allocation does not match the requested tunnel details. Delete an unused Crafthost tunnel at playit.gg, then retry.".to_string()
        }
        "PortAllocCurrentlyAssigned" => {
            "playit.gg says that port allocation is already assigned. Crafthost asks for an automatic port; retry.".to_string()
        }
        "InvalidSoftwareDescription" => {
            "playit.gg rejected the tunnel's software description. Crafthost sends 'Minecraft' for raw TCP and 'Minecraft Bedrock' for raw UDP; retry.".to_string()
        }
        "DedicatedIpNotFound" | "InvalidIpHostname" | "FirewallNotFound" => {
            "playit.gg rejected a dedicated-IP or firewall setting that Crafthost does not request. Retry.".to_string()
        }
        "InvalidGatewayId" | "GatewayAlreadyHasTunnelType" | "GatewayDoesNotSupportTunnelType" => {
            "playit.gg rejected a gateway setting that Crafthost does not use (it creates an agent tunnel). Retry.".to_string()
        }
        "RequiresVerifiedAccount" => {
            "playit.gg asks for email verification before it adds a new tunnel. Open the verification page in the dashboard, then press Check again. The server and the invite option keep running.".to_string()
        }
        "TunnelNameIsNotAscii" => {
            "playit.gg rejected the tunnel name because it was not plain ASCII. Crafthost sanitizes names; retry setup if this persists.".to_string()
        }
        "TunnelNameTooLong" => {
            "playit.gg rejected the tunnel name because it was longer than 60 characters.".to_string()
        }
        "AgentNotFound" | "InvalidAgentId" => {
            "playit.gg no longer knows this agent. Use Re-link playit.gg in Test join to link the account again.".to_string()
        }
        "AgentVersionTooOld" => {
            "the playit.gg agent is too old. Use Re-link playit.gg in Test join to reinstall the current agent."
                .to_string()
        }
        "TunnelNotFound" => "that playit.gg tunnel no longer exists.".to_string(),
        "InvalidAgentKey" => {
            "playit.gg rejected the saved account secret. Use Re-link playit.gg in Test join to link the account again.".to_string()
        }
        "UserRejected" => "the playit.gg claim was declined in the browser. Click Retry to request a new code.".to_string(),
        "CodeExpired" => "the playit.gg claim code expired. Click Retry for a new one.".to_string(),
        "CodeNotFound" | "NotSetup" => {
            "playit.gg lost this claim. Click Retry to start a fresh claim.".to_string()
        }
        "NotAccepted" => "playit.gg has not approved the claim yet; still waiting.".to_string(),
        "InvalidCode" => "playit.gg rejected the claim code. Click Retry.".to_string(),
        "VersionTextTooLong" => "playit.gg rejected Crafthost's agent version label.".to_string(),
        "InvalidTunnelConfig" | "InvalidPortCount" => {
            "playit.gg rejected the tunnel configuration. Check the selected tunnel type and local port, then try again.".to_string()
        }
        "ScopeNotAllowed" => "this playit.gg agent key is not allowed to manage tunnels.".to_string(),
        _ if generic => format!("playit.gg returned an error: {code}"),
        _ => format!("playit.gg refused the request: {code}"),
    }
}

/// Playit's own plan refusals. `RequiresPlayitPremium` is the documented
/// create error; `AccountPortLimitReached`, `RanOutOfPorts` and the related
/// values are port-allocation statuses; `AgentOverLimit` is an agent/tunnel
/// offline reason. Keep the exact code in every message so the user can match
/// it with playit's account page instead of seeing a guessed "Premium" claim.
fn plan_refusal(code: &str, counts: Option<(u32, u32)>) -> Option<String> {
    let message = match code {
        "RequiresPlayitPremium" => {
            "playit.gg refused the tunnel: RequiresPlayitPremium. Raw tunnels such as raw TCP or \
             raw UDP can require Premium; a supported game tunnel such as Minecraft Java is normally \
             free. Use the Minecraft Java tunnel where it applies, or upgrade playit.gg to Premium."
                .to_string()
        }
        "AccountPortLimitReached" => match counts {
            Some((claimed, allowed)) => format!(
                "playit.gg refused the tunnel: AccountPortLimitReached. This account has claimed \
                 {claimed} of {allowed} port allocations. Delete an unused tunnel at playit.gg or increase the \
                 port allocation, then retry."
            ),
            None => "playit.gg refused the tunnel: AccountPortLimitReached. Delete an unused tunnel at \
                     playit.gg or increase the port allocation, then retry."
                .to_string(),
        },
        "RanOutOfPorts" => "playit.gg refused the tunnel: RanOutOfPorts. No public ports are \
                            available in the selected region right now. Try again later or delete an \
                            unused tunnel."
            .to_string(),
        "PortAllocNotFound" => "playit.gg refused the tunnel: PortAllocNotFound. No public port \
                                allocation was available. Try again later or delete an unused tunnel."
            .to_string(),
        "AllocInvalid" => "playit.gg refused the tunnel: AllocInvalid. Refresh the playit.gg account \
                           page or retry the setup."
            .to_string(),
        "NoPortsAvailableOnIp" => "playit.gg refused the tunnel: NoPortsAvailableOnIp. That public \
                                   address has no free ports. Try again later or delete an unused tunnel."
            .to_string(),
        "PublicPortNotAvailable" => "playit.gg refused the tunnel: PublicPortNotAvailable. The \
                                     requested public port is not available. Crafthost requests an \
                                     automatic port; retry to ask playit for another one."
            .to_string(),
        "OverPortLimit" => "playit.gg disabled the tunnel: OverPortLimit. This account is over its \
                           port allocation. Delete an unused tunnel at playit.gg or increase the port \
                           allocation, then retry."
            .to_string(),
        "AgentOverLimit" => agent_over_limit_message("AgentOverLimit"),
        "AgentDisabledOverLimit" => agent_over_limit_message("AgentDisabledOverLimit"),
        "AgentDisabled" => "playit.gg disabled the tunnel: AgentDisabled. Re-link playit.gg in Test \
                           join, then retry."
            .to_string(),
        "TunnelDisabled" => "playit.gg disabled this tunnel: TunnelDisabled. Enable it on playit.gg or \
                             delete it and click Retry."
            .to_string(),
        "OriginNotSet" => "playit.gg reported OriginNotSet for this tunnel. Re-link playit.gg and retry."
            .to_string(),
        _ => return None,
    };
    Some(message)
}

fn agent_over_limit_message(code: &str) -> String {
    format!(
        "playit.gg reported {code}. This account is over the agent limit. Delete an unused agent at \
         playit.gg or upgrade the account, then the service will retry."
    )
}

fn public_address(tunnel: &ApiTunnel) -> Option<String> {
    let java_tunnel = tunnel.tunnel_type.as_deref() == Some("minecraft-java");
    let preferred = ["domain", "auto", "addr4", "addr6"];
    for kind in preferred {
        for address in &tunnel.connect_addresses {
            if address.kind != kind {
                continue;
            }
            if let Some(value) = address.value.get("address").and_then(Value::as_str) {
                let value = value.trim();
                if value.chars().any(char::is_whitespace) {
                    continue;
                }
                // A Minecraft Java tunnel publishes a hostname whose SRV
                // record carries the actual public port, so no port is
                // required. Raw TCP/UDP must still have a usable host:port.
                let usable = if java_tunnel {
                    !value.is_empty()
                } else {
                    value.rsplit_once(':').is_some_and(|(host, port)| {
                        !host.is_empty()
                            && port.parse::<u16>().map(|port| port > 0).unwrap_or(false)
                    })
                };
                if usable {
                    return Some(value.to_string());
                }
            }
        }
    }
    let display = tunnel.display_address.trim();
    if !display.is_empty() {
        // Some playit responses only have the display string. A raw tunnel
        // still needs host:port; never put a portless Java hostname into a
        // UDP/TCP copy button.
        let usable = if java_tunnel {
            true
        } else {
            display.rsplit_once(':').is_some_and(|(host, port)| {
                !host.is_empty() && port.parse::<u16>().is_ok_and(|port| port > 0)
            })
        };
        if usable {
            return Some(display.to_string());
        }
    }
    None
}

fn list_all(api: &Api, secret: &str) -> Result<Vec<ListedTunnel>, String> {
    let data = post(api, "/v1/tunnels/list", Some(secret), &json!({}))?;
    let tunnels = data
        .get("tunnels")
        .and_then(Value::as_array)
        .ok_or_else(|| "playit.gg returned an unexpected tunnel list".to_string())?;
    Ok(tunnels
        .iter()
        .filter_map(|value| {
            let tunnel: ApiTunnel = serde_json::from_value(value.clone()).ok()?;
            Some(ListedTunnel {
                id: tunnel.id.clone(),
                name: tunnel.name.clone(),
                address: public_address(&tunnel).unwrap_or_default(),
                tunnel_type: tunnel.tunnel_type.clone(),
                allocation_statuses: tunnel
                    .port_allocation_requests
                    .iter()
                    .map(|request| request.status.clone())
                    .filter(|status| !status.is_empty())
                    .collect(),
                offline_reasons: tunnel.offline_reasons.clone(),
            })
        })
        .collect())
}

fn account_snapshot(api: &Api, secret: &str) -> Option<AccountSnapshot> {
    post(
        api,
        "/tunnels/list",
        Some(secret),
        &json!({"tunnel_id": null, "agent_id": null}),
    )
    .ok()
    .and_then(|data| serde_json::from_value(data).ok())
}

fn rundata(api: &Api, secret: &str) -> Result<RunData, String> {
    let data = post(api, "/v1/agents/rundata", Some(secret), &json!({}))?;
    serde_json::from_value(data)
        .map_err(|error| format!("unexpected playit.gg agent data: {error}"))
}

#[derive(Debug, Default, Deserialize)]
struct RoutingStatus {
    #[serde(default)]
    disable_ip6: bool,
    #[serde(default)]
    targets6: Vec<String>,
}

fn host_has_ipv6_route(target: &str) -> bool {
    let Ok(address) = target.parse::<std::net::Ipv6Addr>() else {
        return false;
    };
    let Ok(socket) = std::net::UdpSocket::bind("[::]:0") else {
        return false;
    };
    socket.connect((address, 5525)).is_ok()
}

/// Playit's IPv6 control address can fail on hosts without an IPv6 route while
/// the IPv4 fallback still works. When that is the case, ask playit to route
/// this agent over IPv4 only before the agent starts. Returns whether the
/// setting was changed.
fn ensure_ipv4_control(api: &Api, secret: &str) -> Result<bool, String> {
    let data = post(api, "/agents/routing/get", Some(secret), &json!({}))?;
    let routing: RoutingStatus = serde_json::from_value(data)
        .map_err(|error| format!("unexpected playit.gg routing data: {error}"))?;
    if routing.disable_ip6 || routing.targets6.is_empty() {
        return Ok(false);
    }
    if routing
        .targets6
        .iter()
        .any(|target| host_has_ipv6_route(target))
    {
        return Ok(false);
    }
    let agent_id = rundata(api, secret)?.agent_id;
    if agent_id.trim().is_empty() {
        return Err("playit.gg did not return an agent id".to_string());
    }
    post(
        api,
        "/agents/routing/set",
        Some(secret),
        &json!({
            "agent_id": agent_id,
            "routing": { "type": "Automatic", "details": null },
            "disable_ip6": true,
        }),
    )?;
    Ok(true)
}

fn account_info(api: &Api, secret: &str) -> Result<AccountInfo, String> {
    let run = rundata(api, secret)?;
    let tunnel_count = list_all(api, secret).ok().map(|tunnels| tunnels.len());
    Ok(AccountInfo {
        status: run.permissions.account_status,
        tunnel_count,
    })
}

pub fn claim_setup(api: &Api, code: &str) -> Result<String, String> {
    let data = post(
        api,
        "/claim/setup",
        None,
        &json!({
            "code": code,
            "agent_type": "self-managed",
            "version": CLAIM_VERSION,
        }),
    )?;
    data.as_str()
        .map(str::to_string)
        .ok_or_else(|| "playit.gg returned an unexpected claim status".to_string())
}

pub fn claim_exchange(api: &Api, code: &str) -> Result<String, String> {
    let data = post(api, "/claim/exchange", None, &json!({ "code": code }))?;
    data.get("secret_key")
        .and_then(Value::as_str)
        .filter(|secret| !secret.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "playit.gg did not return an agent secret".to_string())
}

/// Sanitize a server name into playit's ASCII-only tunnel namespace. The API
/// rejects names outside ASCII (`TunnelNameIsNotAscii`) and longer than 60.
pub fn tunnel_name(server_id: &str, name: &str, fallback: bool) -> String {
    tunnel_name_with_suffix(server_id, name, if fallback { " fallback" } else { "" })
}

/// The raw UDP companion gets its own name so `/tunnels/list` can find and
/// reuse it alongside the Java primary and fallback.
fn tunnel_name_bedrock(server_id: &str, name: &str) -> String {
    tunnel_name_with_suffix(server_id, name, " Bedrock")
}

/// A separate raw TCP tunnel carries Crafthost's merged resource pack.
fn tunnel_name_packs(server_id: &str, name: &str) -> String {
    tunnel_name_with_suffix(server_id, name, " Packs")
}

fn tunnel_name_with_suffix(server_id: &str, name: &str, suffix: &str) -> String {
    let mut cleaned: String = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | ' ') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let id_tail: String = server_id
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .take(8)
        .collect();
    let prefix = format!("Crafthost {id_tail}{suffix} ");
    let room = 60usize.saturating_sub(prefix.len());
    let mut title: String = cleaned.chars().take(room).collect();
    title = title.trim_matches([' ', '-']).to_string();
    if title.chars().count() < 3 {
        title = "Minecraft".to_string();
    }
    format!("{prefix}{title}")
}

fn reset_claim_progress(
    progress: &mut dyn FnMut(ClaimProgress),
    phase: ClaimPhase,
    code: Option<&str>,
    percent: f32,
    note: impl Into<String>,
) {
    progress(ClaimProgress {
        phase,
        code: code.map(str::to_string),
        percent,
        note: note.into(),
    });
}

fn install_agent(
    paths: &Paths,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(ClaimProgress),
    percent_base: f32,
) -> Result<String, String> {
    if paths.agent_path().is_file() {
        return Ok(fs::read_to_string(paths.version_path()).unwrap_or_else(|_| "installed".into()));
    }
    let release: Release = ureq::get(&paths.release_api)
        .config()
        .timeout_global(Some(HTTP_TIMEOUT))
        .timeout_connect(Some(HTTP_TIMEOUT))
        .build()
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|error| format!("could not reach the playit.gg release feed: {error}"))?
        .body_mut()
        .read_json()
        .map_err(|error| format!("unexpected playit.gg release metadata: {error}"))?;
    let wanted = crate::platform::playit::asset_name().ok_or_else(|| {
        "playit.gg is not supported on this system. The feature is hidden because the vendor has \
         no agent build for this platform."
            .to_string()
    })?;
    let asset = release
        .assets
        .iter()
        .find(|asset| asset.name == wanted)
        .ok_or_else(|| format!("the latest playit.gg release has no {wanted} asset"))?;
    let digest = asset
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .filter(|digest| digest.len() == 64)
        .ok_or_else(|| {
            "the playit.gg release did not publish a SHA-256 checksum; refusing to run it"
                .to_string()
        })?
        .to_ascii_lowercase();
    if asset.size > MAX_AGENT_BYTES {
        return Err("the playit.gg agent download is unexpectedly large".to_string());
    }
    fs::create_dir_all(&paths.root)
        .map_err(|error| format!("could not create the playit folder: {error}"))?;
    let staged = paths.root.join(".playitd.download");
    let _ = fs::remove_file(&staged);
    reset_claim_progress(
        progress,
        ClaimPhase::Installing,
        None,
        percent_base,
        format!(
            "Downloading playit.gg agent {} from GitHub",
            release.tag_name
        ),
    );
    let mut last = 0.0f32;
    minecraft::download_to_limited_cancellable(
        &asset.browser_download_url,
        &staged,
        Some(MAX_AGENT_BYTES),
        cancel,
        &mut |fraction, note| {
            let percent = percent_base + fraction * (0.32 - percent_base.min(0.32));
            if fraction - last > 0.05 || fraction >= 1.0 {
                last = fraction;
                reset_claim_progress(progress, ClaimPhase::Installing, None, percent, note);
            }
        },
    )
    .map_err(|error| format!("could not download the playit.gg agent: {error}"))?;
    reset_claim_progress(
        progress,
        ClaimPhase::Installing,
        None,
        0.33,
        "Checking the agent checksum",
    );
    let bytes = fs::read(&staged)
        .map_err(|error| format!("could not read the downloaded playit.gg agent: {error}"))?;
    let actual = minecraft::sha256_hex(&bytes);
    if actual != digest {
        let _ = fs::remove_file(&staged);
        return Err(format!(
            "playit.gg agent checksum mismatch: expected {digest}, got {actual}"
        ));
    }
    #[cfg(windows)]
    if !bytes.starts_with(b"MZ") {
        let _ = fs::remove_file(&staged);
        return Err("the downloaded playit.gg agent is not a Windows executable".to_string());
    }
    if let Err(error) = fs::rename(&staged, paths.agent_path()) {
        let _ = fs::remove_file(&staged);
        return Err(format!("could not install the playit.gg agent: {error}"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(paths.agent_path(), fs::Permissions::from_mode(0o755));
    }
    let _ = fs::write(paths.version_path(), &release.tag_name);
    reset_claim_progress(
        progress,
        ClaimPhase::Installing,
        None,
        0.4,
        format!("playit.gg agent {} installed", release.tag_name),
    );
    Ok(release.tag_name)
}

/// Download/verify/install the agent (if needed), then run the one-time claim,
/// exchange it for a secret and persist that secret with DPAPI. If `existing`
/// is present this only repairs/install the agent and leaves linking alone.
fn prepare_and_link(
    paths: &Paths,
    api: &Api,
    existing: Option<String>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(ClaimProgress),
) -> Result<LinkedSecret, String> {
    install_agent(paths, cancel, progress, 0.02)?;
    if let Some(secret) = existing {
        if cancel.load(Ordering::SeqCst) {
            return Err("playit.gg setup was cancelled.".to_string());
        }
        let location = save_secret(paths, &secret)?;
        reset_claim_progress(
            progress,
            ClaimPhase::Linked,
            None,
            1.0,
            "The agent is installed and playit.gg is linked.",
        );
        return Ok(LinkedSecret { secret, location });
    }

    let code = random_claim_code();
    reset_claim_progress(
        progress,
        ClaimPhase::WaitingForUserVisit,
        Some(&code),
        0.4,
        "Open the claim link, sign in to playit.gg, and approve this computer.",
    );
    let started = Instant::now();
    let mut accepted = false;
    let mut transient_errors = 0u32;
    while started.elapsed() < CLAIM_TIMEOUT {
        if cancel.load(Ordering::SeqCst) {
            return Err("playit.gg setup was cancelled.".to_string());
        }
        match claim_setup(api, &code) {
            Ok(state) => {
                transient_errors = 0;
                match state.as_str() {
                    "WaitingForUserVisit" => reset_claim_progress(
                        progress,
                        ClaimPhase::WaitingForUserVisit,
                        Some(&code),
                        0.45,
                        "Waiting for you to open the claim link.",
                    ),
                    "WaitingForUser" => reset_claim_progress(
                        progress,
                        ClaimPhase::WaitingForUser,
                        Some(&code),
                        0.55,
                        "Waiting for you to approve Crafthost on playit.gg.",
                    ),
                    "UserAccepted" => {
                        accepted = true;
                        break;
                    }
                    "UserRejected" => {
                        return Err(api_error("UserRejected", false));
                    }
                    other => {
                        return Err(format!("playit.gg returned claim state {other}"));
                    }
                }
            }
            Err(error) => {
                transient_errors += 1;
                if transient_errors >= 3 {
                    return Err(format!("{error} (claim polling stopped after 3 failures)"));
                }
                reset_claim_progress(
                    progress,
                    ClaimPhase::WaitingForUserVisit,
                    Some(&code),
                    0.45,
                    format!("Temporary network error: {error}. Retrying..."),
                );
            }
        }
        std::thread::sleep(CLAIM_POLL);
    }
    if !accepted {
        return Err(
            "playit.gg was not confirmed within 10 minutes. Click Retry for a new claim code."
                .to_string(),
        );
    }

    reset_claim_progress(
        progress,
        ClaimPhase::Exchanging,
        Some(&code),
        0.7,
        "Approved. Exchanging the claim for this computer's agent secret...",
    );
    let mut exchange_tries = 0;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err("playit.gg setup was cancelled.".to_string());
        }
        match claim_exchange(api, &code) {
            Ok(secret) => {
                if cancel.load(Ordering::SeqCst) {
                    return Err("playit.gg setup was cancelled.".to_string());
                }
                let location = save_secret(paths, &secret)?;
                reset_claim_progress(
                    progress,
                    ClaimPhase::Linked,
                    Some(&code),
                    1.0,
                    format!(
                        "playit.gg is linked for {}.",
                        crate::platform::account_scope()
                    ),
                );
                return Ok(LinkedSecret { secret, location });
            }
            Err(error) if error.contains("not approved the claim yet") => {
                exchange_tries += 1;
                if exchange_tries >= 10 {
                    return Err(
                        "playit.gg approved the claim but did not release the secret. Click Retry."
                            .to_string(),
                    );
                }
                std::thread::sleep(Duration::from_secs(1));
            }
            Err(error) => return Err(error),
        }
    }
}

/// Starts/reuses no processes. It returns the tunnels and their public
/// addresses. An existing Crafthost tunnel for this server is reused by name
/// and only its local port is updated, so the public address stays the same.
/// Nothing is deleted here: Stop only stops the agent, and the next Start finds
/// the same tunnel again.
#[allow(clippy::too_many_arguments)]
pub fn start_server_tunnels(
    api: &Api,
    secret: &str,
    server_id: &str,
    name: &str,
    port: u16,
    kind: TunnelKind,
    fallback: bool,
    cancel: &AtomicBool,
) -> Result<ServerTunnels, String> {
    start_server_tunnels_with_bedrock(
        api, secret, server_id, name, port, kind, fallback, None, cancel,
    )
}

/// Start the normal tunnel plus an optional raw UDP companion on `bedrock`.
/// The companion is only requested when the caller explicitly opted in; a
/// refusal is returned as a warning and never takes down the primary address.
#[allow(clippy::too_many_arguments)]
pub fn start_server_tunnels_with_bedrock(
    api: &Api,
    secret: &str,
    server_id: &str,
    name: &str,
    port: u16,
    kind: TunnelKind,
    fallback: bool,
    bedrock: Option<u16>,
    cancel: &AtomicBool,
) -> Result<ServerTunnels, String> {
    let run = rundata(api, secret)?;
    if run.agent_id.trim().is_empty() {
        return Err("playit.gg did not report this agent's id".to_string());
    }
    let existing = list_all(api, secret)?;
    let primary_name = tunnel_name(server_id, name, false);
    let fallback_name = tunnel_name(server_id, name, true);
    let bedrock_name = tunnel_name_bedrock(server_id, name);
    let primary_exists = existing.iter().any(|tunnel| tunnel.name == primary_name);

    // `/tunnels/list` returns playit's actual allowed/claimed TCP ports and
    // the account's AgentOverLimit flag. Do not guess a fixed free tunnel
    // count: the documented free allowance is four *ports*, and a raw TCP
    // tunnel consumes one port. If playit does not return this view, let the
    // create/allocation response below report its own refusal.
    let mut fallback = fallback;
    let mut slot_warning = None;
    if !primary_exists
        && run.permissions.has_premium
        && matches!(kind, TunnelKind::RawTcp | TunnelKind::RawUdp)
    {
        if let Some(snapshot) = account_snapshot(api, secret) {
            if snapshot
                .tunnels
                .iter()
                .any(|tunnel| tunnel.agent_over_limit)
            {
                return Err(agent_over_limit_message("AgentOverLimit"));
            }
            let alloc = if kind == TunnelKind::RawUdp {
                &snapshot.udp_alloc
            } else {
                &snapshot.tcp_alloc
            };
            let allowed = alloc.allowed;
            let claimed = alloc.claimed;
            if allowed > 0 {
                let available = allowed.saturating_sub(claimed);
                if available == 0 {
                    return Err(plan_refusal("AccountPortLimitReached", Some((claimed, allowed)))
                        .unwrap_or_else(|| {
                            "playit.gg refused the tunnel: AccountPortLimitReached. Delete an unused \
                             tunnel at playit.gg or increase the port allocation, then retry."
                                .to_string()
                        }));
                }
                let fallback_exists = existing.iter().any(|tunnel| tunnel.name == fallback_name);
                if fallback && !fallback_exists && available < 2 {
                    fallback = false;
                    slot_warning = Some(format!(
                        "The primary address will be created, but playit.gg reports only {available} of \
                         {allowed} {} ports available; there is no room for the fallback. Delete a tunnel \
                         at playit.gg or increase the port allocation, then retry.",
                        if kind == TunnelKind::RawUdp { "UDP" } else { "TCP" }
                    ));
                }
            }
        }
    }

    let primary_id = match existing.iter().find(|tunnel| tunnel.name == primary_name) {
        Some(tunnel) => {
            update_tunnel_port(api, secret, &tunnel.id, &run.agent_id, port)?;
            tunnel.id.clone()
        }
        None => create_tunnel(api, secret, &run.agent_id, &primary_name, port, kind)?,
    };
    if cancel.load(Ordering::SeqCst) {
        // Keep the tunnel: the next Start reuses it instead of asking playit
        // for a new address.
        return Err("tunnel setup was cancelled".to_string());
    }
    let mut bedrock_id = None;
    let mut bedrock_warning = None;
    if let Some(bedrock_port) = bedrock {
        // A raw UDP primary already *is* the Bedrock tunnel; do not create the
        // same listener twice. The companion exists for Geyser Java servers
        // that want to keep their free Java address.
        if kind != TunnelKind::RawUdp {
            let existing_bedrock = existing.iter().find(|tunnel| tunnel.name == bedrock_name);
            let result = match existing_bedrock {
                Some(tunnel) => {
                    update_tunnel_port(api, secret, &tunnel.id, &run.agent_id, bedrock_port)
                        .map(|()| tunnel.id.clone())
                }
                None => create_tunnel(
                    api,
                    secret,
                    &run.agent_id,
                    &bedrock_name,
                    bedrock_port,
                    TunnelKind::RawUdp,
                ),
            };
            match result {
                Ok(id) => bedrock_id = Some(id),
                Err(error) => {
                    bedrock_warning = Some(format!(
                        "The {} address can still work, but playit.gg could not add the Bedrock UDP tunnel: {error}",
                        if kind == TunnelKind::RawTcp {
                            "raw TCP"
                        } else {
                            "Java"
                        }
                    ));
                }
            }
        }
    }
    if cancel.load(Ordering::SeqCst) {
        return Err("tunnel setup was cancelled".to_string());
    }
    let fallback_id = if fallback {
        let existing_fallback = existing.iter().find(|tunnel| tunnel.name == fallback_name);
        let result = match existing_fallback {
            Some(tunnel) => update_tunnel_port(api, secret, &tunnel.id, &run.agent_id, port)
                .map(|()| tunnel.id.clone()),
            None => create_tunnel(api, secret, &run.agent_id, &fallback_name, port, kind),
        };
        match result {
            Ok(id) => Some(id),
            Err(error) => {
                let mut tunnels = wait_for_addresses_with_bedrock(
                    api,
                    secret,
                    &primary_id,
                    None,
                    bedrock_id.as_deref(),
                    cancel,
                    slot_warning.clone().or(Some(error.clone())),
                    bedrock_warning.clone(),
                )?;
                tunnels.warning = join_warnings(
                    tunnels.warning,
                    Some(format!(
                        "The primary address is live, but the fallback could not be created: {error}"
                    )),
                );
                return Ok(tunnels);
            }
        }
    } else {
        None
    };
    wait_for_addresses_with_bedrock(
        api,
        secret,
        &primary_id,
        fallback_id.as_deref(),
        bedrock_id.as_deref(),
        cancel,
        slot_warning,
        bedrock_warning,
    )
}

/// Creates or reuses the raw TCP tunnel for the merged pack host. It is
/// optional: a failure leaves the game address working and is shown as a
/// warning. The tunnel keeps its address across Starts.
pub fn start_pack_tunnel(
    api: &Api,
    secret: &str,
    server_id: &str,
    name: &str,
    port: u16,
) -> Result<PublicTunnel, String> {
    let run = rundata(api, secret)?;
    if run.agent_id.trim().is_empty() {
        return Err("playit.gg did not report this agent's id".to_string());
    }
    let existing = list_all(api, secret)?;
    let pack_name = tunnel_name_packs(server_id, name);
    let id = match existing.iter().find(|tunnel| tunnel.name == pack_name) {
        Some(tunnel) => {
            update_tunnel_port(api, secret, &tunnel.id, &run.agent_id, port)?;
            tunnel.id.clone()
        }
        None => create_tunnel(
            api,
            secret,
            &run.agent_id,
            &pack_name,
            port,
            TunnelKind::RawTcp,
        )?,
    };
    let started = Instant::now();
    while started.elapsed() < ADDRESS_TIMEOUT {
        if let Ok(tunnels) = list_all(api, secret) {
            if let Some(tunnel) = public_tunnel(&tunnels, &id) {
                return Ok(tunnel);
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    Err(
        "playit.gg created the resource-pack tunnel but did not publish an address in time. \
         The local network link still works."
            .to_string(),
    )
}

#[cfg(test)]
fn wait_for_addresses_with_timeout(
    api: &Api,
    secret: &str,
    primary_id: &str,
    fallback_id: Option<&str>,
    cancel: &AtomicBool,
    fallback_error: Option<String>,
    timeout: Duration,
) -> Result<ServerTunnels, String> {
    wait_for_addresses_with_bedrock_timeout(
        api,
        secret,
        primary_id,
        fallback_id,
        None,
        cancel,
        fallback_error,
        None,
        timeout,
    )
}

#[allow(clippy::too_many_arguments)]
fn wait_for_addresses_with_bedrock(
    api: &Api,
    secret: &str,
    primary_id: &str,
    fallback_id: Option<&str>,
    bedrock_id: Option<&str>,
    cancel: &AtomicBool,
    fallback_error: Option<String>,
    bedrock_error: Option<String>,
) -> Result<ServerTunnels, String> {
    wait_for_addresses_with_bedrock_timeout(
        api,
        secret,
        primary_id,
        fallback_id,
        bedrock_id,
        cancel,
        fallback_error,
        bedrock_error,
        ADDRESS_TIMEOUT,
    )
}

#[allow(clippy::too_many_arguments)]
fn wait_for_addresses_with_bedrock_timeout(
    api: &Api,
    secret: &str,
    primary_id: &str,
    fallback_id: Option<&str>,
    bedrock_id: Option<&str>,
    cancel: &AtomicBool,
    fallback_error: Option<String>,
    bedrock_error: Option<String>,
    timeout: Duration,
) -> Result<ServerTunnels, String> {
    let started = Instant::now();
    let mut last: Option<Vec<ListedTunnel>> = None;
    let mut primary_seen: Option<Instant> = None;
    let mut fallback_id = fallback_id;
    let mut bedrock_id = bedrock_id;
    let mut fallback_refusal: Option<String> = None;
    let mut bedrock_refusal: Option<String> = None;
    while started.elapsed() < timeout {
        if cancel.load(Ordering::SeqCst) {
            return Err("tunnel setup was cancelled".to_string());
        }
        match list_all(api, secret) {
            Ok(tunnels) => {
                if let Some(tunnel) = tunnels.iter().find(|tunnel| tunnel.id == primary_id) {
                    if let Some(refusal) = tunnel_refusal(tunnel) {
                        return Err(refusal);
                    }
                }
                if let Some(id) = fallback_id {
                    if let Some(tunnel) = tunnels.iter().find(|tunnel| tunnel.id == id) {
                        if let Some(refusal) = tunnel_refusal(tunnel) {
                            // A failed optional fallback must not take the
                            // working primary down with it. Keep the tunnel on
                            // disk so the next Start can reuse its address, and
                            // keep playit's exact reason for the warning.
                            fallback_id = None;
                            fallback_refusal = Some(format!(
                                "The primary address is live, but playit.gg refused the fallback: {refusal}"
                            ));
                        }
                    }
                }
                if let Some(id) = bedrock_id {
                    if let Some(tunnel) = tunnels.iter().find(|tunnel| tunnel.id == id) {
                        if let Some(refusal) = tunnel_refusal(tunnel) {
                            // The Bedrock companion is optional. A refusal must
                            // leave the Java address live and surface playit's
                            // exact reason instead of failing the whole setup.
                            // The tunnel stays for the next Start.
                            bedrock_id = None;
                            bedrock_refusal = Some(format!(
                                "The primary address is live, but playit.gg refused the Bedrock UDP tunnel: {refusal}"
                            ));
                        }
                    }
                }
                let primary = public_tunnel(&tunnels, primary_id);
                let fallback = fallback_id.and_then(|id| public_tunnel(&tunnels, id));
                let bedrock = bedrock_id.and_then(|id| public_tunnel(&tunnels, id));
                if let Some(primary) = primary {
                    let fallback_ready = fallback_id.is_none() || fallback.is_some();
                    let bedrock_ready = bedrock_id.is_none() || bedrock.is_some();
                    if fallback_ready && bedrock_ready {
                        return Ok(ServerTunnels {
                            primary: Some(primary),
                            fallback,
                            bedrock,
                            packs: None,
                            warning: join_warnings(
                                join_warnings(fallback_refusal.clone(), bedrock_refusal.clone()),
                                join_warnings(fallback_error.clone(), bedrock_error.clone()),
                            ),
                        });
                    }
                    let seen = *primary_seen.get_or_insert_with(Instant::now);
                    if seen.elapsed() >= FALLBACK_ADDRESS_GRACE {
                        break;
                    }
                }
                last = Some(tunnels);
            }
            Err(error) if started.elapsed() < Duration::from_secs(4) => {
                let _ = error;
            }
            Err(error) => return Err(error),
        }
        // playit rate-limits aggressive polling; one second is still snappy
        // enough for the address to appear without spending the account's
        // request budget.
        std::thread::sleep(Duration::from_secs(1));
    }
    let last = last.unwrap_or_default();
    if let Some(primary) = public_tunnel(&last, primary_id) {
        // The optional fallback must never take the working primary address
        // down with it. Leave the half-created tunnels in place so the next
        // Start can reuse their addresses, and tell the user.
        let bedrock = bedrock_id.and_then(|id| public_tunnel(&last, id));
        let fallback_warning = fallback_refusal.or_else(|| {
            fallback_id.map(|_| {
                "The primary address is live, but the fallback tunnel did not publish an address in time. It stays saved for the next Start; try enabling it again later."
                    .to_string()
            })
        });
        let bedrock_warning = bedrock_refusal.or_else(|| {
            (bedrock_id.is_some() && bedrock.is_none()).then(|| {
                "The primary address is live, but the Bedrock UDP tunnel did not publish an address in time. It stays saved for the next Start; try again later."
                    .to_string()
            })
        });
        return Ok(ServerTunnels {
            primary: Some(primary),
            fallback: None,
            bedrock,
            packs: None,
            warning: join_warnings(
                join_warnings(fallback_warning, bedrock_warning),
                bedrock_error,
            ),
        });
    }
    let ids = last
        .iter()
        .map(|tunnel| tunnel.id.as_str())
        .collect::<Vec<_>>();
    let missing = format!(" (last response had {ids:?})");
    Err(format!(
        "playit.gg created the tunnel but did not publish an address within 25 seconds{missing}. \
         Check playit.gg, then click Retry."
    ))
}

fn join_warnings(first: Option<String>, second: Option<String>) -> Option<String> {
    match (first, second) {
        (Some(first), Some(second)) => Some(format!("{first} {second}")),
        (Some(first), None) => Some(first),
        (None, Some(second)) => Some(second),
        (None, None) => None,
    }
}

fn tunnel_refusal(tunnel: &ListedTunnel) -> Option<String> {
    for status in &tunnel.allocation_statuses {
        if status == "Pending" {
            continue;
        }
        return Some(plan_refusal(status, None).unwrap_or_else(|| {
            format!("playit.gg refused the tunnel: {status}. Check playit.gg, then click Retry.")
        }));
    }
    for reason in &tunnel.offline_reasons {
        // These two are normal while the public allocation is still being
        // published. Agent/account refusals are terminal and are returned now.
        if matches!(
            reason.as_str(),
            "PublicAllocationPending" | "PublicAllocationMissing"
        ) {
            continue;
        }
        return Some(plan_refusal(reason, None).unwrap_or_else(|| {
            format!("playit.gg disabled the tunnel: {reason}. Check playit.gg, then click Retry.")
        }));
    }
    None
}

fn public_tunnel(tunnels: &[ListedTunnel], id: &str) -> Option<PublicTunnel> {
    tunnels
        .iter()
        .find(|tunnel| tunnel.id == id)
        .filter(|tunnel| !tunnel.address.is_empty())
        .map(|tunnel| PublicTunnel {
            id: tunnel.id.clone(),
            address: tunnel.address.clone(),
        })
}

pub fn create_tunnel(
    api: &Api,
    secret: &str,
    agent_id: &str,
    name: &str,
    port: u16,
    kind: TunnelKind,
) -> Result<String, String> {
    let protocol = match kind {
        TunnelKind::MinecraftJava => json!({
            "type": "tunnel-type",
            "details": "minecraft-java"
        }),
        TunnelKind::RawTcp => json!({
            "type": "raw-ports",
            "details": {
                "port_type": "tcp",
                "port_count": 1,
                "software_description": "Minecraft"
            }
        }),
        TunnelKind::RawUdp => json!({
            "type": "raw-ports",
            "details": {
                "port_type": "udp",
                "port_count": 1,
                "software_description": "Minecraft Bedrock"
            }
        }),
    };
    let body = json!({
        "name": name,
        "protocol": protocol,
        "origin": {
            "type": "agent",
            "data": {
                "agent_id": agent_id,
                "config": {
                    "fields": [
                        {"name": "local_ip", "value": "127.0.0.1"},
                        {"name": "local_port", "value": port.to_string()}
                    ]
                }
            }
        },
        "endpoint": {"type": "region", "details": {"region": "global", "port": null}},
        "enabled": true
    });
    let data = post(api, "/v1/tunnels/create", Some(secret), &body)?;
    data.get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "playit.gg did not return a tunnel id".to_string())
}

/// Points an existing tunnel at the current local port. Reusing the tunnel is
/// what keeps the public address stable across server starts.
fn update_tunnel_port(
    api: &Api,
    secret: &str,
    id: &str,
    agent_id: &str,
    port: u16,
) -> Result<(), String> {
    post(
        api,
        "/tunnels/update",
        Some(secret),
        &json!({
            "tunnel_id": id,
            "local_ip": "127.0.0.1",
            "local_port": port,
            "agent_id": agent_id,
            "enabled": true,
        }),
    )
    .map(|_| ())
}

pub fn delete_tunnel(api: &Api, secret: &str, id: &str) -> Result<(), String> {
    match post(
        api,
        "/tunnels/delete",
        Some(secret),
        &json!({ "tunnel_id": id }),
    ) {
        Ok(_) => Ok(()),
        // Already gone is the desired state.
        Err(error) if error.contains("no longer exists") => Ok(()),
        Err(error) => Err(error),
    }
}

/// Best-effort cleanup for an explicit account re-link. Normal Stop never
/// calls this: the tunnel and its address must survive for the next Start.
pub fn delete_tunnels(api: &Api, secret: &str, ids: &[String]) -> bool {
    let mut all = true;
    for id in ids {
        if delete_tunnel(api, secret, id).is_err() {
            all = false;
        }
    }
    all
}

fn read_registry(paths: &Paths) -> serde_json::Map<String, Value> {
    fs::read_to_string(paths.registry_path())
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

fn write_registry(paths: &Paths, registry: &serde_json::Map<String, Value>) {
    let _ = fs::create_dir_all(&paths.root);
    if let Ok(text) = serde_json::to_string(registry) {
        let _ = fs::write(paths.registry_path(), text);
    }
}

fn random_claim_code() -> String {
    let mut bytes = [0u8; 5];
    #[cfg(windows)]
    {
        use windows_sys::Win32::Security::Cryptography::{
            BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        };
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                bytes.as_mut_ptr(),
                bytes.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status < 0 {
            fill_fallback(&mut bytes);
        }
    }
    #[cfg(not(windows))]
    {
        fill_fallback(&mut bytes);
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn fill_fallback(bytes: &mut [u8; 5]) {
    use std::sync::atomic::AtomicU64;
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let nonce = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let digest =
        minecraft::sha256_hex(format!("{nanos}:{nonce}:{}", std::process::id()).as_bytes());
    if let Ok(raw) = hex_decode(&digest[..10]) {
        bytes.copy_from_slice(&raw);
    }
}

fn hex_decode(text: &str) -> Result<Vec<u8>, ()> {
    if !text.len().is_multiple_of(2) {
        return Err(());
    }
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&text[index..index + 2], 16).map_err(|_| ()))
        .collect()
}

/// Windows uses DPAPI for the current user. Linux uses the desktop keyring
/// (Secret Service) and falls back to a 0600 file when no keyring is
/// available.
pub fn save_secret(paths: &Paths, secret: &str) -> Result<SecretLocation, String> {
    #[cfg(target_os = "linux")]
    {
        return crate::secret_store::save_with_keyring(
            &paths.secret_marker_path(),
            "playit-secret",
            secret,
            &crate::secret_store::LinuxKeyring,
        );
    }
    #[cfg(not(target_os = "linux"))]
    {
        fs::create_dir_all(&paths.root)
            .map_err(|error| format!("could not create the playit folder: {error}"))?;
        let protected = protect(secret.as_bytes())?;
        crate::secret_store::write_private_file(&paths.secret_marker_path(), &protected)
            .map_err(|error| format!("could not save the playit secret: {error}"))?;
        Ok(if cfg!(windows) {
            SecretLocation::PlatformStore
        } else {
            SecretLocation::PrivateFile
        })
    }
}

fn load_secret(paths: &Paths) -> Result<Option<LoadedSecret>, String> {
    #[cfg(target_os = "linux")]
    {
        return crate::secret_store::load_with_keyring(
            &paths.secret_marker_path(),
            "playit-secret",
            &crate::secret_store::LinuxKeyring,
        )
        .map_err(|error| format!("could not read the saved playit secret: {error}"));
    }
    #[cfg(not(target_os = "linux"))]
    {
        let path = paths.secret_marker_path();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(format!(
                    "could not read the saved playit secret at {}: {error}",
                    path.display()
                ))
            }
        };
        let plain = unprotect(&bytes)?;
        let value = String::from_utf8(plain)
            .map_err(|_| "the saved playit secret is not valid UTF-8".to_string())?;
        Ok(Some(LoadedSecret {
            value,
            location: if cfg!(windows) {
                SecretLocation::PlatformStore
            } else {
                SecretLocation::PrivateFile
            },
        }))
    }
}

fn clear_secret(paths: &Paths) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        return crate::secret_store::clear_with_keyring(
            &paths.secret_marker_path(),
            "playit-secret",
            &crate::secret_store::LinuxKeyring,
        );
    }
    #[cfg(not(target_os = "linux"))]
    {
        match fs::remove_file(paths.secret_marker_path()) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("could not remove the saved playit secret: {error}")),
        }
    }
}

#[cfg(windows)]
fn protect(bytes: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &input,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(format!(
            "Windows DPAPI could not encrypt the playit secret (error {})",
            std::io::Error::last_os_error()
        ));
    }
    let result =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe {
        LocalFree(output.pbData as *mut std::ffi::c_void);
    }
    Ok(result)
}

#[cfg(windows)]
fn unprotect(bytes: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(format!(
            "Windows DPAPI could not decrypt the saved playit secret (error {}). Link the account again.",
            std::io::Error::last_os_error()
        ));
    }
    let result =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe {
        LocalFree(output.pbData as *mut std::ffi::c_void);
    }
    Ok(result)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn protect(bytes: &[u8]) -> Result<Vec<u8>, String> {
    Ok(bytes.to_vec())
}

#[cfg(not(any(windows, target_os = "linux")))]
fn unprotect(bytes: &[u8]) -> Result<Vec<u8>, String> {
    Ok(bytes.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn reply(stream: &mut std::net::TcpStream, code: u16, body: &str) {
        let reason = if code == 200 { "OK" } else { "Bad Request" };
        let header = format!(
            "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(header.as_bytes()).unwrap();
        stream.write_all(body.as_bytes()).unwrap();
    }

    fn read_request(stream: &mut std::net::TcpStream) -> String {
        let mut request = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let read = stream.read(&mut buffer).unwrap_or(0);
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                let text = String::from_utf8_lossy(&request);
                let length = text
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(str::trim)
                            .and_then(|value| value.parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                if request.len() >= length + text.find("\r\n\r\n").unwrap() + 4 {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&request).to_string()
    }

    #[test]
    fn claim_code_is_ascii_hex_and_names_are_safe() {
        let code = random_claim_code();
        assert_eq!(code.len(), 10);
        assert!(code.chars().all(|ch| ch.is_ascii_hexdigit()));
        let name = tunnel_name("s123456789", "Valekuriel W\u{00f6}rld", false);
        assert!(name.is_ascii());
        assert!(name.len() <= 60);
        assert!(name.starts_with("Crafthost s1234567 "));
        assert!(name.contains("Valekuriel"));
        let fallback = tunnel_name("s123456789", "x", true);
        assert!(fallback.contains("fallback"));
        let socket =
            crate::platform::playit::agent_socket(std::path::Path::new("/tmp/crafthost"), 7);
        if cfg!(windows) {
            assert_eq!(socket, "@crafthost-playit-7");
        } else {
            assert!(socket.ends_with(".agent-7.sock"), "{socket}");
        }
    }

    #[test]
    fn plan_limit_and_premium_errors_are_explicit() {
        let agent = api_error("AgentOverLimit", false);
        assert!(agent.contains("AgentOverLimit"));
        assert!(agent.contains("over the agent limit"));
        assert!(!agent.contains("2 agents"));
        let disabled = api_error("AgentDisabledOverLimit", false);
        assert!(disabled.contains("AgentDisabledOverLimit"));
        assert!(disabled.contains("over the agent limit"));
        assert!(api_error("OverPortLimit", false).contains("OverPortLimit"));
        let premium = api_error("RequiresPlayitPremium", false);
        assert!(premium.contains("RequiresPlayitPremium"));
        assert!(premium.contains("Raw tunnels such as raw TCP"));
        assert!(!premium.contains("may need Premium"));
        let port_limit = api_error("AccountPortLimitReached", false);
        assert!(port_limit.contains("AccountPortLimitReached"));
        assert!(!port_limit.contains("4 tunnels"));
        let exact = plan_refusal("AccountPortLimitReached", Some((4, 4))).unwrap();
        assert!(exact.contains("claimed 4 of 4 port allocations"));
        assert!(plan_refusal("RanOutOfPorts", None)
            .unwrap()
            .contains("RanOutOfPorts"));
        assert!(plan_refusal("NoPortsAvailableOnIp", None)
            .unwrap()
            .contains("NoPortsAvailableOnIp"));
        assert!(api_error("TunnelNameIsNotAscii", false).contains("ASCII"));
        assert!(api_error("TunnelTypeBlockedOnRegion", false).contains("blocks this tunnel type"));
        assert!(api_error("EndpointDoesNotSupportProtocol", false).contains("endpoint"));
        assert!(api_error("InvalidSoftwareDescription", false).contains("software description"));
        assert!(api_error("PortAllocDoesNotMatchPortDetails", false).contains("does not match"));
        assert!(api_error("PortAllocCurrentlyAssigned", false).contains("already assigned"));
        assert!(api_error("RegionNotSupported", false).contains("requested region"));
        assert!(api_error("SomeNewCode", false).contains("SomeNewCode"));
    }

    #[test]
    fn saved_secret_roundtrips_and_is_protected_for_the_platform() {
        let root = std::env::temp_dir().join(format!(
            "crafthost-playit-secret-{}-{}",
            std::process::id(),
            random_claim_code()
        ));
        let _ = fs::remove_dir_all(&root);
        let paths = Paths::at(&root);
        let secret = "ab".repeat(32);
        let location = save_secret(&paths, &secret).unwrap();
        let stored = fs::read(paths.secret_marker_path()).unwrap();
        #[cfg(target_os = "linux")]
        assert_eq!(location, SecretLocation::FileFallback);
        #[cfg(windows)]
        assert_eq!(location, SecretLocation::PlatformStore);
        #[cfg(windows)]
        assert!(
            !stored
                .windows(secret.len())
                .any(|window| window == secret.as_bytes()),
            "DPAPI output must not contain the plaintext secret"
        );
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(stored, secret.as_bytes());
            let mode = fs::metadata(paths.secret_marker_path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "the secret must be owner-only");
        }
        let loaded = load_secret(&paths).unwrap().expect("saved secret");
        assert_eq!(loaded.value, secret);
        assert_eq!(loaded.location, location);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unlink_removes_the_saved_secret_and_installed_agent() {
        let root = std::env::temp_dir().join(format!(
            "crafthost-playit-unlink-{}-{}",
            std::process::id(),
            random_claim_code()
        ));
        let _ = fs::remove_dir_all(&root);
        let paths = Paths::at(&root);
        fs::create_dir_all(&root).unwrap();
        save_secret(&paths, "ab").unwrap();
        fs::write(paths.agent_path(), b"MZ agent").unwrap();
        let mut playit = Playit::new(paths.clone(), Api::default());
        assert!(playit.linked());
        playit.unlink();
        assert!(!playit.linked());
        assert!(!playit.agent_installed());
        assert!(!paths.secret_marker_path().exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tunnel_ids_and_the_last_address_are_saved_without_the_secret() {
        let root = std::env::temp_dir().join(format!(
            "crafthost-playit-registry-{}-{}",
            std::process::id(),
            random_claim_code()
        ));
        let _ = fs::remove_dir_all(&root);
        let paths = Paths::at(&root);
        let playit = Playit::new(paths.clone(), Api::default());
        let tunnels = ServerTunnels {
            primary: Some(PublicTunnel {
                id: "primary-id".to_string(),
                address: "primary.joinmc.link:25565".to_string(),
            }),
            fallback: Some(PublicTunnel {
                id: "fallback-id".to_string(),
                address: "fallback.joinmc.link:25565".to_string(),
            }),
            bedrock: None,
            packs: None,
            warning: None,
        };
        playit.remember_tunnels("server-1", &tunnels);
        let stored = fs::read_to_string(paths.registry_path()).unwrap();
        assert!(stored.contains("primary-id"));
        assert!(stored.contains("fallback-id"));
        assert!(!stored.contains("secret"));
        assert_eq!(
            playit.last_address("server-1").as_deref(),
            Some("primary.joinmc.link:25565")
        );
        let reloaded = Playit::new(Paths::at(&root), Api::default());
        assert_eq!(
            reloaded.last_address("server-1").as_deref(),
            Some("primary.joinmc.link:25565")
        );
        playit.clear_tunnel_registry();
        assert!(!paths.registry_path().exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_finished_setup_from_an_old_generation_is_discarded() {
        let root = std::env::temp_dir().join(format!(
            "crafthost-playit-generation-{}-{}",
            std::process::id(),
            random_claim_code()
        ));
        let _ = fs::remove_dir_all(&root);
        let mut playit = Playit::new(Paths::at(&root), Api::default());
        playit.setup.active = true;
        playit.setup.generation.store(2, Ordering::SeqCst);
        playit.setup.result_generation.store(1, Ordering::SeqCst);
        *playit.setup.result.lock().unwrap() = Some(Ok(LinkedSecret {
            secret: "old-secret".to_string(),
            location: SecretLocation::PrivateFile,
        }));
        assert!(playit.poll_setup().is_none());
        assert!(!playit.linked());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn agent_download_is_staged_hash_checked_and_installed() {
        let bytes = b"MZfake-playit-agent".to_vec();
        let expected = bytes.clone();
        let digest = minecraft::sha256_hex(&bytes);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let release = format!(
            r#"{{"tag_name":"v9.9.9","assets":[{{"name":"{}","browser_download_url":"http://127.0.0.1:{port}/agent.exe","digest":"sha256:{digest}","size":{}}}]}}"#,
            crate::platform::playit::asset_name().expect("the test platform has an agent asset"),
            bytes.len()
        );
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                if request.contains("/agent.exe") {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    );
                    stream.write_all(header.as_bytes()).unwrap();
                    stream.write_all(&bytes).unwrap();
                } else {
                    reply(&mut stream, 200, &release);
                }
            }
        });
        let root = std::env::temp_dir().join(format!(
            "crafthost-playit-agent-{}-{}",
            std::process::id(),
            random_claim_code()
        ));
        let _ = fs::remove_dir_all(&root);
        let mut paths = Paths::at(&root);
        paths.release_api = format!("http://127.0.0.1:{port}/latest");
        let cancel = AtomicBool::new(false);
        let version = install_agent(&paths, &cancel, &mut |_| {}, 0.01).unwrap();
        assert_eq!(version, "v9.9.9");
        assert_eq!(fs::read(paths.agent_path()).unwrap(), expected);
        assert_eq!(fs::read_to_string(paths.version_path()).unwrap(), "v9.9.9");
        assert!(!paths.root.join(".playitd.download").exists());
        server.join().unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn claim_setup_and_exchange_use_the_documented_shapes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_thread = seen.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                seen_thread.lock().unwrap().push(request.clone());
                let body = if request.contains("/claim/setup") {
                    r#"{"status":"success","data":"WaitingForUser"}"#
                } else {
                    r#"{"status":"success","data":{"secret_key":"secret-value"}}"#
                };
                reply(&mut stream, 200, body);
            }
        });
        let api = Api::at(format!("http://127.0.0.1:{port}"));
        assert_eq!(claim_setup(&api, "abc123").unwrap(), "WaitingForUser");
        assert_eq!(claim_exchange(&api, "abc123").unwrap(), "secret-value");
        server.join().unwrap();
        let requests = seen.lock().unwrap();
        assert!(requests[0].contains("self-managed"));
        assert!(requests[0].contains("abc123"));
        assert!(requests[1].contains("/claim/exchange"));
    }

    #[test]
    fn tunnel_create_body_matches_playit_and_reads_addresses() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_thread = seen.clone();
        let server = std::thread::spawn(move || {
            // create, list
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                seen_thread.lock().unwrap().push(request.clone());
                if request.contains("/v1/tunnels/create") {
                    reply(
                        &mut stream,
                        200,
                        r#"{"status":"success","data":{"id":"tunnel-1"}}"#,
                    );
                } else {
                    reply(
                        &mut stream,
                        200,
                        r#"{"status":"success","data":{"tunnels":[{"id":"tunnel-1","name":"Minecraft","connect_addresses":[{"type":"auto","value":{"address":"abc.joinmc.link:24565"}}]}]}}"#,
                    );
                }
            }
        });
        let api = Api::at(format!("http://127.0.0.1:{port}"));
        let id = create_tunnel(
            &api,
            "secret",
            "agent-1",
            "Crafthost s1 Minecraft",
            25565,
            TunnelKind::RawTcp,
        )
        .unwrap();
        assert_eq!(id, "tunnel-1");
        let tunnels = list_all(&api, "secret").unwrap();
        assert_eq!(tunnels[0].address, "abc.joinmc.link:24565");
        server.join().unwrap();
        let requests = seen.lock().unwrap();
        let create = &requests[0];
        assert!(create
            .to_ascii_lowercase()
            .contains("authorization: agent-key secret"));
        assert!(create.contains("raw-ports"));
        assert!(create.contains("25565"));
        assert!(create.contains("global"));
    }

    #[test]
    fn raw_tcp_free_refusal_comes_from_playits_create_response() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_thread = seen.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                seen_thread.lock().unwrap().push(request.clone());
                let body = if request.contains("/v1/agents/rundata") {
                    r#"{"status":"success","data":{"agent_id":"agent-1","permissions":{"has_premium":false}}}"#
                } else if request.contains("/v1/tunnels/list") {
                    r#"{"status":"success","data":{"tunnels":[]}}"#
                } else {
                    r#"{"status":"fail","data":"RequiresPlayitPremium"}"#
                };
                let code = if request.contains("/v1/tunnels/create") {
                    400
                } else {
                    200
                };
                reply(&mut stream, code, body);
            }
        });
        let api = Api::at(format!("http://127.0.0.1:{port}"));
        let error = start_server_tunnels(
            &api,
            "secret",
            "s1",
            "Server",
            25565,
            TunnelKind::RawTcp,
            false,
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(error.contains("RequiresPlayitPremium"));
        assert!(error.contains("Raw tunnels such as raw TCP"));
        assert!(error.contains("HTTP 400"));
        assert!(error.contains("{\"status\":\"fail\",\"data\":\"RequiresPlayitPremium\"}"));
        assert!(!error.contains("4 tunnels"));
        server.join().unwrap();
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert!(requests
            .iter()
            .any(|request| request.contains("/v1/tunnels/create")));
    }

    #[test]
    fn a_free_raw_udp_primary_survives_the_full_start_path() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_thread = seen.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                seen_thread.lock().unwrap().push(request.clone());
                let body = if request.contains("/v1/agents/rundata") {
                    r#"{"status":"success","data":{"agent_id":"agent-1","permissions":{"has_premium":false}}}"#
                } else if request.contains("/v1/tunnels/create") {
                    r#"{"status":"success","data":{"id":"udp-1"}}"#
                } else if request.contains("/v1/tunnels/list") {
                    if !request.contains("tunnel") {
                        r#"{"status":"success","data":{"tunnels":[]}}"#
                    } else {
                        r#"{"status":"success","data":{"tunnels":[{"id":"udp-1","name":"Bedrock","tunnel_type":"raw","connect_addresses":[{"type":"auto","value":{"address":"calm-bedrock.joinmc.link:24566"}}]}]}}"#
                    }
                } else {
                    r#"{"status":"success","data":{"tunnels":[]}}"#
                };
                reply(&mut stream, 200, body);
            }
        });
        let api = Api::at(format!("http://127.0.0.1:{port}"));
        let tunnels = start_server_tunnels(
            &api,
            "secret",
            "s1",
            "Bedrock",
            19132,
            TunnelKind::RawUdp,
            false,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            tunnels
                .primary
                .as_ref()
                .map(|tunnel| tunnel.address.as_str()),
            Some("calm-bedrock.joinmc.link:24566")
        );
        assert!(tunnels.fallback.is_none());
        assert!(tunnels.bedrock.is_none());
        server.join().unwrap();
        let requests = seen.lock().unwrap();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.contains("/v1/tunnels/create"))
                .count(),
            1
        );
        let create = requests
            .iter()
            .find(|request| request.contains("/v1/tunnels/create"))
            .unwrap();
        assert!(create.contains("\"port_type\":\"udp\""));
        assert!(create.contains("\"19132\""));
    }

    #[test]
    fn a_raw_display_address_without_a_port_is_not_published() {
        let raw: ApiTunnel = serde_json::from_value(json!({
            "display_address": "portless.joinmc.link",
            "tunnel_type": "raw"
        }))
        .unwrap();
        assert_eq!(public_address(&raw), None);
        let raw_with_port: ApiTunnel = serde_json::from_value(json!({
            "display_address": "calm-bedrock.joinmc.link:24566",
            "tunnel_type": "raw"
        }))
        .unwrap();
        assert_eq!(
            public_address(&raw_with_port).as_deref(),
            Some("calm-bedrock.joinmc.link:24566")
        );
        let java: ApiTunnel = serde_json::from_value(json!({
            "display_address": "quiet-forest.joinmc.link",
            "tunnel_type": "minecraft-java"
        }))
        .unwrap();
        assert_eq!(
            public_address(&java).as_deref(),
            Some("quiet-forest.joinmc.link")
        );
    }

    #[test]
    fn the_raw_udp_listener_uses_the_explicit_bedrock_port() {
        let mut cfg = crate::model::ServerConfig {
            bedrock_port: 19133,
            playit_tunnel: crate::model::PlayitTunnel::RawUdp,
            ..Default::default()
        };
        assert_eq!(local_port(&cfg, 25565), 19133);
        cfg.playit_tunnel = crate::model::PlayitTunnel::RawTcp;
        assert_eq!(local_port(&cfg, 25565), 25565);
        cfg.playit_tunnel = crate::model::PlayitTunnel::Auto;
        assert_eq!(local_port(&cfg, 25565), 25565);
    }

    #[test]
    fn raw_udp_create_uses_the_documented_port_type_and_public_address() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_thread = seen.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                seen_thread.lock().unwrap().push(request.clone());
                let body = if request.contains("/v1/tunnels/create") {
                    r#"{"status":"success","data":{"id":"udp-1"}}"#
                } else {
                    r#"{"status":"success","data":{"tunnels":[{"id":"udp-1","name":"Bedrock","connect_addresses":[{"type":"auto","value":{"address":"calm-bedrock.joinmc.link:24566"}}]}]}}"#
                };
                reply(&mut stream, 200, body);
            }
        });
        let api = Api::at(format!("http://127.0.0.1:{port}"));
        let id = create_tunnel(
            &api,
            "secret",
            "agent-1",
            "Crafthost s1 Bedrock",
            19132,
            TunnelKind::RawUdp,
        )
        .unwrap();
        assert_eq!(id, "udp-1");
        let tunnels = list_all(&api, "secret").unwrap();
        assert_eq!(tunnels[0].address, "calm-bedrock.joinmc.link:24566");
        server.join().unwrap();
        let requests = seen.lock().unwrap();
        let create = &requests[0];
        assert!(create.contains("raw-ports"));
        assert!(create.contains("\"port_type\":\"udp\""));
        assert!(create.contains("\"software_description\":\"Minecraft Bedrock\""));
        assert!(create.contains("19132"));
        assert!(!create.contains("\"port_type\":\"tcp\""));
    }

    #[test]
    fn raw_udp_free_refusal_comes_from_playits_create_response() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_thread = seen.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                seen_thread.lock().unwrap().push(request.clone());
                let body = if request.contains("/v1/agents/rundata") {
                    r#"{"status":"success","data":{"agent_id":"agent-1","permissions":{"has_premium":false}}}"#
                } else if request.contains("/v1/tunnels/list") {
                    r#"{"status":"success","data":{"tunnels":[]}}"#
                } else {
                    r#"{"status":"fail","data":"RequiresPlayitPremium"}"#
                };
                let code = if request.contains("/v1/tunnels/create") {
                    400
                } else {
                    200
                };
                reply(&mut stream, code, body);
            }
        });
        let api = Api::at(format!("http://127.0.0.1:{port}"));
        let error = start_server_tunnels(
            &api,
            "secret",
            "s1",
            "Bedrock",
            19132,
            TunnelKind::RawUdp,
            false,
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(error.contains("RequiresPlayitPremium"));
        assert!(error.contains("HTTP 400"));
        assert!(error.contains("{\"status\":\"fail\",\"data\":\"RequiresPlayitPremium\"}"));
        server.join().unwrap();
        let requests = seen.lock().unwrap();
        assert!(requests
            .iter()
            .any(|request| request.contains("\"port_type\":\"udp\"")));
    }

    #[test]
    fn a_refused_bedrock_companion_keeps_the_java_address_live() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_thread = seen.clone();
        let server = std::thread::spawn(move || {
            let mut creates = 0;
            for _ in 0..5 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                seen_thread.lock().unwrap().push(request.clone());
                let body = if request.contains("/v1/agents/rundata") {
                    r#"{"status":"success","data":{"agent_id":"agent-1","permissions":{"has_premium":false}}}"#
                        .to_string()
                } else if request.contains("/v1/tunnels/create") {
                    creates += 1;
                    if request.contains("raw-ports") {
                        r#"{"status":"fail","data":"RequiresPlayitPremium"}"#.to_string()
                    } else {
                        r#"{"status":"success","data":{"id":"java-1"}}"#.to_string()
                    }
                } else if creates == 0 {
                    r#"{"status":"success","data":{"tunnels":[]}}"#.to_string()
                } else {
                    r#"{"status":"success","data":{"tunnels":[{"id":"java-1","name":"Java","tunnel_type":"minecraft-java","connect_addresses":[{"type":"auto","value":{"address":"quiet-forest.joinmc.link"}}]}]}}"#.to_string()
                };
                let code = if request.contains("raw-ports") {
                    400
                } else {
                    200
                };
                reply(&mut stream, code, &body);
            }
        });
        let api = Api::at(format!("http://127.0.0.1:{port}"));
        let tunnels = start_server_tunnels_with_bedrock(
            &api,
            "secret",
            "s1",
            "Server",
            25565,
            TunnelKind::MinecraftJava,
            false,
            Some(19132),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            tunnels
                .primary
                .as_ref()
                .map(|tunnel| tunnel.address.as_str()),
            Some("quiet-forest.joinmc.link")
        );
        assert!(tunnels.bedrock.is_none());
        let warning = tunnels.warning.unwrap_or_default();
        assert!(warning.contains("RequiresPlayitPremium"));
        assert!(warning.contains("HTTP 400"));
        assert!(warning.contains("Bedrock UDP tunnel"));
        server.join().unwrap();
    }

    #[test]
    fn a_java_server_can_keep_java_and_add_a_raw_udp_bedrock_companion() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_thread = seen.clone();
        let server = std::thread::spawn(move || {
            let mut creates = 0;
            for _ in 0..6 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                seen_thread.lock().unwrap().push(request.clone());
                let body = if request.contains("/v1/agents/rundata") {
                    r#"{"status":"success","data":{"agent_id":"agent-1","permissions":{"has_premium":false}}}"#
                        .to_string()
                } else if request.contains("/v1/tunnels/create") {
                    creates += 1;
                    if request.contains("raw-ports") {
                        r#"{"status":"success","data":{"id":"udp-1"}}"#.to_string()
                    } else if creates == 1 {
                        r#"{"status":"success","data":{"id":"java-1"}}"#.to_string()
                    } else {
                        r#"{"status":"success","data":{"id":"java-2"}}"#.to_string()
                    }
                } else if creates == 0 {
                    r#"{"status":"success","data":{"tunnels":[]}}"#.to_string()
                } else {
                    r#"{"status":"success","data":{"tunnels":[{"id":"java-1","name":"Java","tunnel_type":"minecraft-java","connect_addresses":[{"type":"auto","value":{"address":"quiet-forest.joinmc.link"}}]},{"id":"java-2","name":"Java fallback","tunnel_type":"minecraft-java","connect_addresses":[{"type":"auto","value":{"address":"calm-river.joinmc.link"}}]},{"id":"udp-1","name":"Bedrock","tunnel_type":"raw","connect_addresses":[{"type":"auto","value":{"address":"calm-bedrock.joinmc.link:24566"}}]}]}}"#.to_string()
                };
                reply(&mut stream, 200, &body);
            }
        });
        let api = Api::at(format!("http://127.0.0.1:{port}"));
        let tunnels = start_server_tunnels_with_bedrock(
            &api,
            "secret",
            "s1",
            "Server",
            25565,
            TunnelKind::MinecraftJava,
            true,
            Some(19132),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            tunnels
                .primary
                .as_ref()
                .map(|tunnel| tunnel.address.as_str()),
            Some("quiet-forest.joinmc.link")
        );
        assert_eq!(
            tunnels
                .bedrock
                .as_ref()
                .map(|tunnel| tunnel.address.as_str()),
            Some("calm-bedrock.joinmc.link:24566")
        );
        assert_eq!(
            tunnels
                .fallback
                .as_ref()
                .map(|tunnel| tunnel.address.as_str()),
            Some("calm-river.joinmc.link")
        );
        assert_eq!(tunnels.warning, None);
        server.join().unwrap();
        let requests = seen.lock().unwrap();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.contains("/v1/tunnels/create"))
                .count(),
            3
        );
        let companion = requests
            .iter()
            .find(|request| request.contains("raw-ports"))
            .expect("the Bedrock companion must use raw-ports");
        assert!(companion.contains("\"port_type\":\"udp\""));
        assert!(companion.contains("\"local_port\""));
        assert!(companion.contains("\"19132\""));
        assert!(companion.contains("Crafthost s1 Bedrock"));
    }

    #[test]
    fn minecraft_java_create_uses_the_documented_tunnel_type_and_portless_address() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_thread = seen.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                seen_thread.lock().unwrap().push(request.clone());
                let body = if request.contains("/v1/tunnels/create") {
                    r#"{"status":"success","data":{"id":"java-1"}}"#
                } else {
                    r#"{"status":"success","data":{"tunnels":[{"id":"java-1","name":"Minecraft","tunnel_type":"minecraft-java","connect_addresses":[{"type":"auto","value":{"address":"quiet-forest.joinmc.link"}}]}]}}"#
                };
                reply(&mut stream, 200, body);
            }
        });
        let api = Api::at(format!("http://127.0.0.1:{port}"));
        let id = create_tunnel(
            &api,
            "secret",
            "agent-1",
            "Crafthost s1 Minecraft",
            25565,
            TunnelKind::MinecraftJava,
        )
        .unwrap();
        assert_eq!(id, "java-1");
        let tunnels = list_all(&api, "secret").unwrap();
        assert_eq!(tunnels[0].address, "quiet-forest.joinmc.link");
        server.join().unwrap();
        let requests = seen.lock().unwrap();
        let create = &requests[0];
        assert!(create.contains("\"type\":\"tunnel-type\""));
        assert!(create.contains("\"details\":\"minecraft-java\""));
        assert!(create.contains("local_ip"));
        assert!(create.contains("local_port"));
        assert!(create.contains("\"region\":\"global\""));
        assert!(!create.contains("raw-ports"));
    }

    #[test]
    fn a_java_server_can_create_a_second_java_address_as_its_fallback() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_thread = seen.clone();
        let server = std::thread::spawn(move || {
            let mut creates = 0;
            for _ in 0..5 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                seen_thread.lock().unwrap().push(request.clone());
                let body = if request.contains("/v1/agents/rundata") {
                    r#"{"status":"success","data":{"agent_id":"agent-1","permissions":{"has_premium":false}}}"#
                        .to_string()
                } else if request.contains("/v1/tunnels/create") {
                    creates += 1;
                    format!(r#"{{"status":"success","data":{{"id":"java-{creates}"}}}}"#)
                } else if creates == 0 {
                    r#"{"status":"success","data":{"tunnels":[]}}"#.to_string()
                } else {
                    r#"{"status":"success","data":{"tunnels":[{"id":"java-1","name":"Primary","tunnel_type":"minecraft-java","connect_addresses":[{"type":"auto","value":{"address":"quiet-forest.joinmc.link"}}]},{"id":"java-2","name":"Fallback","tunnel_type":"minecraft-java","connect_addresses":[{"type":"auto","value":{"address":"calm-river.joinmc.link"}}]}]}}"#.to_string()
                };
                reply(&mut stream, 200, &body);
            }
        });
        let api = Api::at(format!("http://127.0.0.1:{port}"));
        let tunnels = start_server_tunnels(
            &api,
            "secret",
            "s1",
            "Server",
            25565,
            TunnelKind::MinecraftJava,
            true,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(tunnels.primary.unwrap().address, "quiet-forest.joinmc.link");
        assert_eq!(tunnels.fallback.unwrap().address, "calm-river.joinmc.link");
        assert_eq!(tunnels.warning, None);
        server.join().unwrap();
        let requests = seen.lock().unwrap();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.contains("/v1/tunnels/create"))
                .count(),
            2
        );
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.contains("\"details\":\"minecraft-java\""))
                .count(),
            2
        );
        assert!(!requests.iter().any(|request| request.contains("raw-ports")));
    }

    #[test]
    fn java_tunnel_kind_is_only_auto_selected_for_java_game_servers() {
        for software in ["Vanilla", "Paper", "Fabric", "Forge", "NeoForge", "Purpur"] {
            assert!(
                is_java_game_server(software),
                "{software} is a Java game server"
            );
            assert_eq!(
                tunnel_kind_for(software, crate::model::PlayitTunnel::Auto),
                Ok(TunnelKind::MinecraftJava)
            );
            assert_eq!(
                tunnel_kind_for(software, crate::model::PlayitTunnel::MinecraftJava),
                Ok(TunnelKind::MinecraftJava)
            );
        }
        for software in ["Velocity", "BungeeCord", "Bedrock", ""] {
            assert!(!is_java_game_server(software));
            assert!(
                tunnel_kind_for(software, crate::model::PlayitTunnel::Auto).is_err(),
                "{software} must not silently get a Java tunnel"
            );
            assert!(
                tunnel_kind_for(software, crate::model::PlayitTunnel::MinecraftJava).is_err(),
                "{software} must not be downgraded to a Java tunnel"
            );
        }
        assert_eq!(
            tunnel_kind_for("Paper", crate::model::PlayitTunnel::RawTcp),
            Ok(TunnelKind::RawTcp)
        );
        assert_eq!(
            tunnel_kind_for("Velocity", crate::model::PlayitTunnel::RawTcp),
            Ok(TunnelKind::RawTcp)
        );
        assert_eq!(
            tunnel_kind_for("Bedrock", crate::model::PlayitTunnel::RawUdp),
            Ok(TunnelKind::RawUdp)
        );
        assert_eq!(
            tunnel_kind_for("Paper", crate::model::PlayitTunnel::RawUdp),
            Ok(TunnelKind::RawUdp)
        );
        let error = tunnel_kind_for("Velocity", crate::model::PlayitTunnel::Auto).unwrap_err();
        assert!(error.contains("cannot serve Velocity"));
        assert!(error.contains("Raw TCP"));
        assert!(!error.contains("Pinggy"));
        assert!(is_bedrock_server("Bedrock"));
        assert!(!is_bedrock_server("Paper"));
        let error = tunnel_kind_for("Bedrock", crate::model::PlayitTunnel::Auto).unwrap_err();
        assert!(error.contains("Bedrock uses UDP"));
        assert!(error.contains("Choose Raw UDP"));
        assert!(!error.contains("Choose Raw TCP"));
    }

    #[test]
    fn an_existing_tunnel_is_reused_and_only_its_local_port_is_updated() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_thread = seen.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                seen_thread.lock().unwrap().push(request.clone());
                let body = if request.contains("/v1/agents/rundata") {
                    r#"{"status":"success","data":{"agent_id":"agent-1","permissions":{"has_premium":false}}}"#
                } else if request.contains("/tunnels/update") {
                    r#"{"status":"success","data":null}"#
                } else if request.contains("/v1/tunnels/list") {
                    r#"{"status":"success","data":{"tunnels":[{"id":"stable-1","name":"Crafthost s1 Server","tunnel_type":"minecraft-java","connect_addresses":[{"type":"auto","value":{"address":"quiet-forest.joinmc.link"}}]}]}}"#
                } else {
                    r#"{"status":"success","data":null}"#
                };
                reply(&mut stream, 200, body);
            }
        });
        let api = Api::at(format!("http://127.0.0.1:{port}"));
        let tunnels = start_server_tunnels(
            &api,
            "secret",
            "s1",
            "Server",
            25566,
            TunnelKind::MinecraftJava,
            false,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            tunnels
                .primary
                .as_ref()
                .map(|tunnel| tunnel.address.as_str()),
            Some("quiet-forest.joinmc.link")
        );
        server.join().unwrap();
        let requests = seen.lock().unwrap();
        assert!(!requests
            .iter()
            .any(|request| request.contains("/v1/tunnels/create")));
        assert!(!requests
            .iter()
            .any(|request| request.contains("/tunnels/delete")));
        let update = requests
            .iter()
            .find(|request| request.contains("/tunnels/update"))
            .expect("the existing tunnel must be updated");
        assert!(update.contains("stable-1"));
        assert!(update.contains("\"local_port\":25566"));
        assert!(update.contains("\"agent_id\":\"agent-1\""));
    }

    #[test]
    fn account_probe_reads_the_permission_status_and_tunnel_count() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                let body = if request.contains("/v1/agents/rundata") {
                    r#"{"status":"success","data":{"agent_id":"agent-1","permissions":{"has_premium":false,"account_status":"email_not_verified"}}}"#
                } else {
                    r#"{"status":"success","data":{"tunnels":[]}}"#
                };
                reply(&mut stream, 200, body);
            }
        });
        let api = Api::at(format!("http://127.0.0.1:{port}"));
        let info = account_info(&api, "secret").unwrap();
        assert_eq!(info.status, "email_not_verified");
        assert_eq!(info.tunnel_count, Some(0));
        server.join().unwrap();
    }

    #[test]
    fn account_state_distinguishes_unverified_no_tunnel_and_tunnel_present() {
        let root = std::env::temp_dir().join(format!(
            "crafthost-playit-account-{}-{}",
            std::process::id(),
            random_claim_code()
        ));
        let _ = fs::remove_dir_all(&root);
        let mut playit = Playit::new(Paths::at(&root), Api::default());
        assert_eq!(playit.account_state(), AccountState::NotLinked);
        playit.set_secret_for_test("secret");
        assert_eq!(playit.account_state(), AccountState::Unknown);
        playit.account = Some(AccountInfo {
            status: "email_not_verified".to_string(),
            tunnel_count: Some(0),
        });
        assert_eq!(playit.account_state(), AccountState::EmailNotVerified);
        playit.account = Some(AccountInfo {
            status: "verified".to_string(),
            tunnel_count: Some(0),
        });
        assert_eq!(playit.account_state(), AccountState::NoTunnel);
        playit.account = Some(AccountInfo {
            status: "verified".to_string(),
            tunnel_count: Some(1),
        });
        assert_eq!(playit.account_state(), AccountState::TunnelPresent);
        playit.account = Some(AccountInfo {
            status: "verified".to_string(),
            tunnel_count: None,
        });
        assert_eq!(playit.account_state(), AccountState::Unknown);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_free_java_server_creates_the_java_tunnel_without_a_preemptive_paywall() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_thread = seen.clone();
        let server = std::thread::spawn(move || {
            let mut created = false;
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                seen_thread.lock().unwrap().push(request.clone());
                let body = if request.contains("/v1/agents/rundata") {
                    r#"{"status":"success","data":{"agent_id":"agent-1","permissions":{"has_premium":false}}}"#
                } else if request.contains("/v1/tunnels/create") {
                    created = true;
                    r#"{"status":"success","data":{"id":"primary"}}"#
                } else if request.contains("/v1/tunnels/list") && !created {
                    r#"{"status":"success","data":{"tunnels":[]}}"#
                } else if request.contains("/v1/tunnels/list") {
                    r#"{"status":"success","data":{"tunnels":[{"id":"primary","name":"Crafthost s1 Server","tunnel_type":"minecraft-java","connect_addresses":[{"type":"auto","value":{"address":"quiet-forest.joinmc.link"}}]}]}}"#
                } else {
                    r#"{"status":"success","data":null}"#
                };
                reply(&mut stream, 200, body);
            }
        });
        let api = Api::at(format!("http://127.0.0.1:{port}"));
        let tunnels = start_server_tunnels(
            &api,
            "secret",
            "s1",
            "Server",
            25565,
            TunnelKind::MinecraftJava,
            false,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            tunnels
                .primary
                .as_ref()
                .map(|tunnel| tunnel.address.as_str()),
            Some("quiet-forest.joinmc.link")
        );
        server.join().unwrap();
        let requests = seen.lock().unwrap();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.contains("/v1/tunnels/create"))
                .count(),
            1
        );
        assert!(requests
            .iter()
            .any(|request| request.contains("minecraft-java")));
        assert!(!requests
            .iter()
            .any(|request| request.contains("RequiresPlayitPremium")));
    }

    #[test]
    fn fallback_is_skipped_with_a_clear_message_when_one_slot_remains() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut list_calls = 0;
            for _ in 0..5 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                let body = if request.contains("/v1/agents/rundata") {
                    r#"{"status":"success","data":{"agent_id":"agent-1","permissions":{"has_premium":true}}}"#.to_string()
                } else if request.contains("/v1/tunnels/list") {
                    list_calls += 1;
                    if list_calls == 1 {
                        r#"{"status":"success","data":{"tunnels":[]}}"#.to_string()
                    } else {
                        r#"{"status":"success","data":{"tunnels":[{"id":"primary","name":"Crafthost new","connect_addresses":[{"type":"auto","value":{"address":"primary.joinmc.link:25565"}}]}]}}"#.to_string()
                    }
                } else if request.contains("POST /tunnels/list") {
                    r#"{"status":"success","data":{"tunnels":[],"tcp_alloc":{"allowed":16,"claimed":15,"desired":16}}}"#.to_string()
                } else if request.contains("/v1/tunnels/create") {
                    r#"{"status":"success","data":{"id":"primary"}}"#.to_string()
                } else {
                    r#"{"status":"success","data":null}"#.to_string()
                };
                reply(&mut stream, 200, &body);
            }
        });
        let api = Api::at(format!("http://127.0.0.1:{port}"));
        let tunnels = start_server_tunnels(
            &api,
            "secret",
            "s1",
            "Server",
            25565,
            TunnelKind::RawTcp,
            true,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            tunnels.primary.as_ref().map(|t| t.address.as_str()),
            Some("primary.joinmc.link:25565")
        );
        assert!(tunnels.fallback.is_none());
        assert!(tunnels
            .warning
            .as_deref()
            .unwrap_or_default()
            .contains("only 1 of 16 TCP ports available"));
        server.join().unwrap();
    }

    #[test]
    fn account_port_limit_uses_playits_allocations_and_keeps_the_exact_code() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_thread = seen.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                seen_thread.lock().unwrap().push(request.clone());
                let body = if request.contains("/v1/agents/rundata") {
                    r#"{"status":"success","data":{"agent_id":"agent-1","permissions":{"has_premium":true}}}"#
                } else if request.contains("/v1/tunnels/list") {
                    r#"{"status":"success","data":{"tunnels":[]}}"#
                } else {
                    r#"{"status":"success","data":{"tunnels":[],"tcp_alloc":{"allowed":16,"claimed":16,"desired":16}}}"#
                };
                reply(&mut stream, 200, body);
            }
        });
        let api = Api::at(format!("http://127.0.0.1:{port}"));
        let error = start_server_tunnels(
            &api,
            "secret",
            "s1",
            "Server",
            25565,
            TunnelKind::RawTcp,
            false,
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(error.contains("AccountPortLimitReached"));
        assert!(error.contains("claimed 16 of 16 port allocations"));
        assert!(!error.contains("4 tunnels"));
        server.join().unwrap();
        assert!(!seen
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.contains("/v1/tunnels/create")));
    }

    #[test]
    fn account_agent_limit_uses_playits_own_reason() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_thread = seen.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                seen_thread.lock().unwrap().push(request.clone());
                let body = if request.contains("/v1/agents/rundata") {
                    r#"{"status":"success","data":{"agent_id":"agent-1","permissions":{"has_premium":true}}}"#
                } else if request.contains("/v1/tunnels/list") {
                    r#"{"status":"success","data":{"tunnels":[]}}"#
                } else {
                    r#"{"status":"success","data":{"tunnels":[{"agent_over_limit":true}],"tcp_alloc":{"allowed":16,"claimed":1,"desired":1}}}"#
                };
                reply(&mut stream, 200, body);
            }
        });
        let api = Api::at(format!("http://127.0.0.1:{port}"));
        let error = start_server_tunnels(
            &api,
            "secret",
            "s1",
            "Server",
            25565,
            TunnelKind::RawTcp,
            false,
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(error.contains("AgentOverLimit"));
        assert!(error.contains("This account is over the agent limit"));
        assert!(!error.contains("2 agents"));
        server.join().unwrap();
        assert!(!seen
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.contains("/v1/tunnels/create")));
    }

    #[test]
    fn an_over_limit_agent_does_not_lose_its_old_tunnels_first() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_thread = seen.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                seen_thread.lock().unwrap().push(request.clone());
                let body = if request.contains("/v1/agents/rundata") {
                    r#"{"status":"success","data":{"agent_id":"agent-1","permissions":{"has_premium":true}}}"#
                } else if request.contains("/v1/tunnels/list") {
                    r#"{"status":"success","data":{"tunnels":[{"id":"stale","name":"Crafthost s1 Old"}]}}"#
                } else {
                    r#"{"status":"success","data":{"tunnels":[{"agent_over_limit":true}],"tcp_alloc":{"allowed":16,"claimed":1,"desired":1}}}"#
                };
                reply(&mut stream, 200, body);
            }
        });
        let api = Api::at(format!("http://127.0.0.1:{port}"));
        let error = start_server_tunnels(
            &api,
            "secret",
            "s1",
            "Server",
            25565,
            TunnelKind::RawTcp,
            false,
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(error.contains("AgentOverLimit"));
        server.join().unwrap();
        let requests = seen.lock().unwrap();
        assert!(!requests
            .iter()
            .any(|request| request.contains("/tunnels/delete")));
    }

    #[test]
    fn no_public_ports_from_the_list_response_is_surfaced_without_waiting() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_request(&mut stream);
            reply(
                &mut stream,
                200,
                r#"{"status":"success","data":{"tunnels":[{"id":"primary","name":"primary","port_allocation_requests":[{"status":"RanOutOfPorts"}]}]}}"#,
            );
        });
        let api = Api::at(format!("http://127.0.0.1:{port}"));
        let error = wait_for_addresses_with_timeout(
            &api,
            "secret",
            "primary",
            None,
            &AtomicBool::new(false),
            None,
            Duration::from_secs(10),
        )
        .unwrap_err();
        assert!(error.contains("RanOutOfPorts"));
        assert!(error.contains("No public ports are available"));
        server.join().unwrap();
    }

    #[test]
    fn a_create_refusal_keeps_playits_http_status_and_json_body() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream);
            assert!(request.contains("/v1/tunnels/create"));
            reply(
                &mut stream,
                400,
                r#"{"status":"fail","data":"RequiresPlayitPremium"}"#,
            );
        });
        let api = Api::at(format!("http://127.0.0.1:{port}"));
        let error = create_tunnel(
            &api,
            "secret",
            "agent-1",
            "Crafthost s1 Server",
            25565,
            TunnelKind::RawTcp,
        )
        .unwrap_err();
        assert!(error.contains("HTTP 400"));
        assert!(error.contains("{\"status\":\"fail\",\"data\":\"RequiresPlayitPremium\"}"));
        server.join().unwrap();
    }

    #[test]
    fn a_fallback_without_an_address_keeps_the_primary_and_keeps_the_fallback() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_thread = seen.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..1 {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                seen_thread.lock().unwrap().push(request.clone());
                if request.contains("/v1/tunnels/list") {
                    reply(
                        &mut stream,
                        200,
                        r#"{"status":"success","data":{"tunnels":[{"id":"primary","name":"primary","connect_addresses":[{"type":"auto","value":{"address":"primary.joinmc.link:25565"}}]}]}}"#,
                    );
                } else {
                    reply(&mut stream, 200, r#"{"status":"success","data":null}"#);
                }
            }
        });
        let api = Api::at(format!("http://127.0.0.1:{port}"));
        let tunnels = wait_for_addresses_with_timeout(
            &api,
            "secret",
            "primary",
            Some("fallback"),
            &AtomicBool::new(false),
            None,
            Duration::from_millis(50),
        )
        .unwrap();
        assert_eq!(
            tunnels
                .primary
                .as_ref()
                .map(|tunnel| tunnel.address.as_str()),
            Some("primary.joinmc.link:25565")
        );
        assert!(tunnels.fallback.is_none());
        assert!(tunnels
            .warning
            .as_deref()
            .unwrap_or_default()
            .contains("did not publish an address"));
        server.join().unwrap();
        let requests = seen.lock().unwrap();
        assert!(!requests
            .iter()
            .any(|request| request.contains("/tunnels/delete")));
    }
}
