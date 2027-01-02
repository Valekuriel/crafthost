//! Discord bot for Crafthost.
//!
//! The bot reads its commands and switches from the signed content package
//! (`data/discord_bot.json`). The bot token is kept in the platform secret
//! store, never in the config file, the package or logs. The bot opens one
//! outbound Gateway WebSocket with only the `GUILDS` intent, handles slash
//! commands and answers through the Discord interaction callback endpoint.
//!
//! Official references:
//! - <https://discord.com/developers/docs/events/gateway>
//! - <https://discord.com/developers/docs/interactions/receiving-and-responding>
//! - <https://discord.com/developers/docs/reference#authentication>
//! - <https://discord.com/developers/docs/topics/rate-limits>

#[cfg(not(any(target_os = "android", target_os = "linux")))]
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
#[cfg(not(target_os = "android"))]
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::content_packages::{DiscordBotCommand, DiscordBotContent, DiscordBotFeatures};
use crate::secret_store::{LoadedSecret, SecretLocation};

pub const DEFAULT_GATEWAY_URL: &str = "wss://gateway.discord.gg/?v=10&encoding=json";
pub const DEFAULT_API_BASE: &str = "https://discord.com/api/v10";
/// `GUILDS` is the only intent the bot needs. No privileged intent is used.
pub const GUILDS_INTENT: u64 = 1 << 0;
/// Permissions that allow starting or stopping a server from Discord.
pub const ADMINISTRATOR: u64 = 1 << 3;
pub const MANAGE_GUILD: u64 = 1 << 5;
const MAX_RESPONSE_CHARS: usize = 1900;
const TASK_TIMEOUT: Duration = Duration::from_secs(15);

// ---------------------------------------------------------------- settings

/// Saved bot preferences. The token itself lives in the platform secret store.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct DiscordBotSettings {
    /// Empty runs the bot for this Crafthost computer. A paired node id hands
    /// the token to that node, which runs the bot for its own servers.
    pub target_node_id: String,
    /// Optional Application ID entered in settings. When empty, the signed
    /// content package manifest supplies the ID for the invite link.
    #[serde(default)]
    pub application_id: String,
}

/// App-side bot state. The token input is cleared after saving and the saved
/// token is only shown as a masked hint.
pub struct DiscordBotUi {
    pub token_present: bool,
    pub token_hint: String,
    /// Where the saved token lives, when it has been loaded or saved in this run.
    pub storage: Option<SecretLocation>,
    pub token_input: String,
    pub status: BotStatus,
    pub worker: Option<BotWorker>,
    pub control_rx: Option<Receiver<BotControlRequest>>,
    pub error: Option<String>,
    pub node_message: Option<String>,
    /// Endpoints are settable in tests; production uses the Discord defaults.
    pub gateway_url: String,
    pub api_base: String,
    /// Node that currently holds the handed-off token. Empty means local.
    pub handed_to_node: String,
    /// Content used by the settings card in tests. Production reads the
    /// active signed content package or the built-in manifest.
    pub content_override: Option<crate::content_packages::DiscordBotContent>,
}

impl Default for DiscordBotUi {
    fn default() -> Self {
        Self {
            token_present: false,
            token_hint: String::new(),
            storage: None,
            token_input: String::new(),
            status: BotStatus::Offline,
            worker: None,
            control_rx: None,
            error: None,
            node_message: None,
            gateway_url: DEFAULT_GATEWAY_URL.to_string(),
            api_base: DEFAULT_API_BASE.to_string(),
            handed_to_node: String::new(),
            content_override: None,
        }
    }
}

// ---------------------------------------------------------------- manifest

/// Built-in manifest used when the installed content package has no
/// `data/discord_bot.json`. A signed package manifest replaces it.
pub fn default_content() -> DiscordBotContent {
    DiscordBotContent {
        schema: 1,
        name: "Crafthost".to_string(),
        description: "Shows Crafthost server status in Discord.".to_string(),
        commands: vec![
            DiscordBotCommand {
                name: "status".to_string(),
                description: "Show the server status and player count.".to_string(),
            },
            DiscordBotCommand {
                name: "address".to_string(),
                description: "Show the public server address.".to_string(),
            },
            DiscordBotCommand {
                name: "start".to_string(),
                description: "Start a Crafthost server.".to_string(),
            },
            DiscordBotCommand {
                name: "stop".to_string(),
                description: "Stop a Crafthost server.".to_string(),
            },
        ],
        features: DiscordBotFeatures {
            status_message: true,
            webhook_events: false,
        },
        application_id: String::new(),
    }
}

/// The active package manifest, or the built-in manifest when none is set.
pub fn active_content() -> DiscordBotContent {
    crate::content_packages::active_discord_bot().unwrap_or_else(default_content)
}

/// Checks a numeric Application ID from the Discord Developer Portal. An
/// empty value clears the manual override and falls back to the content
/// package manifest. The error never repeats unexpected input.
pub fn validate_application_id(value: &str) -> Result<String, String> {
    let id = value.trim();
    if id.is_empty() {
        return Ok(String::new());
    }
    if id.len() > 25 || !id.chars().all(|c| c.is_ascii_digit()) {
        return Err(
            "Enter the numeric Application ID (1 to 25 digits) from the Discord Developer Portal."
                .to_string(),
        );
    }
    Ok(id.to_string())
}

/// Official Discord bot invite link. The bot needs the `bot` scope to join a
/// server and `applications.commands` so its slash commands can be registered.
/// `permissions=2048` is Send Messages, which the ephemeral replies use.
/// Returns `None` when there is no valid numeric application id.
pub fn invite_url(application_id: &str) -> Option<String> {
    let id = validate_application_id(application_id).ok()?;
    if id.is_empty() {
        return None;
    }
    Some(format!(
        "https://discord.com/oauth2/authorize?client_id={id}&scope=bot%20applications.commands&permissions=2048"
    ))
}

// ------------------------------------------------------------- token store

/// Trims the token and checks its basic shape. The error never repeats the
/// token text.
pub fn validate_token(token: &str) -> Result<String, String> {
    let token = token.trim();
    if token.len() < 30
        || token.len() > 200
        || token.chars().any(|c| c.is_whitespace() || c.is_control())
        || !token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
    {
        return Err("Enter a valid Discord bot token.".to_string());
    }
    Ok(token.to_string())
}

/// Masked hint for the UI, for example `Bot ••••abcd`. The token is never
/// shown in full again after saving.
pub fn token_hint(token: &str) -> String {
    let tail: String = token
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("Bot ••••{tail}")
}

#[cfg(not(target_os = "android"))]
fn secret_path(dir: &Path) -> PathBuf {
    dir.join("secrets").join(if cfg!(windows) {
        "discord_token.dpapi"
    } else {
        "discord_token"
    })
}

/// Saves the bot token in the platform secret store. Windows uses DPAPI for
/// the current user; Linux uses the desktop keyring (Secret Service) and falls
/// back to a 0600 file when no keyring is available; Android uses an
/// app-private file encrypted with an Android Keystore key.
pub fn save_token(dir: &Path, token: &str) -> Result<SecretLocation, String> {
    let token = validate_token(token)?;
    #[cfg(target_os = "android")]
    {
        let _ = dir;
        crate::android::discord_token_save(&token)?;
        Ok(SecretLocation::PlatformStore)
    }
    #[cfg(target_os = "linux")]
    {
        crate::secret_store::save_with_keyring(
            &secret_path(dir),
            "discord-token",
            &token,
            &crate::secret_store::LinuxKeyring,
        )
    }
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    {
        let path = secret_path(dir);
        let protected = protect_secret(token.as_bytes())?;
        crate::secret_store::write_private_file(&path, &protected)
            .map_err(|error| format!("Could not save the Discord token: {error}"))?;
        Ok(if cfg!(windows) {
            SecretLocation::PlatformStore
        } else {
            SecretLocation::PrivateFile
        })
    }
}

/// Loads the saved token. `None` means no token is saved.
pub fn load_token(dir: &Path) -> Result<Option<LoadedSecret>, String> {
    #[cfg(target_os = "android")]
    {
        let _ = dir;
        Ok(
            crate::android::discord_token_load()?.map(|value| LoadedSecret {
                value,
                location: SecretLocation::PlatformStore,
            }),
        )
    }
    #[cfg(target_os = "linux")]
    {
        let loaded = crate::secret_store::load_with_keyring(
            &secret_path(dir),
            "discord-token",
            &crate::secret_store::LinuxKeyring,
        )?;
        let Some(mut loaded) = loaded else {
            return Ok(None);
        };
        validate_token(&loaded.value)
            .map_err(|_| "The saved Discord token is damaged. Replace it.".to_string())?;
        loaded.value = loaded.value.trim().to_string();
        Ok(Some(loaded))
    }
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    {
        let path = secret_path(dir);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("Could not read the saved Discord token: {error}")),
        };
        let plain = unprotect_secret(&bytes)?;
        let token = String::from_utf8(plain)
            .map_err(|_| "The saved Discord token is damaged. Replace it.".to_string())?;
        let token = validate_token(&token)
            .map_err(|_| "The saved Discord token is damaged. Replace it.".to_string())?;
        Ok(Some(LoadedSecret {
            value: token,
            location: if cfg!(windows) {
                SecretLocation::PlatformStore
            } else {
                SecretLocation::PrivateFile
            },
        }))
    }
}

/// Removes the saved token from the platform secret store.
pub fn clear_token(dir: &Path) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = dir;
        crate::android::discord_token_clear()
    }
    #[cfg(target_os = "linux")]
    {
        crate::secret_store::clear_with_keyring(
            &secret_path(dir),
            "discord-token",
            &crate::secret_store::LinuxKeyring,
        )
        .map_err(|error| format!("Could not remove the Discord token: {error}"))
    }
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    {
        let path = secret_path(dir);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("Could not remove the Discord token: {error}")),
        }
    }
}

#[cfg(windows)]
fn protect_secret(bytes: &[u8]) -> Result<Vec<u8>, String> {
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
        return Err("Windows DPAPI could not encrypt the Discord token.".to_string());
    }
    let result =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe {
        LocalFree(output.pbData as *mut std::ffi::c_void);
    }
    Ok(result)
}

#[cfg(windows)]
fn unprotect_secret(bytes: &[u8]) -> Result<Vec<u8>, String> {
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
        return Err(
            "Windows DPAPI could not decrypt the Discord token. Replace it in Crafthost settings."
                .to_string(),
        );
    }
    let result =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe {
        LocalFree(output.pbData as *mut std::ffi::c_void);
    }
    Ok(result)
}

#[cfg(not(any(windows, target_os = "android", target_os = "linux")))]
fn protect_secret(bytes: &[u8]) -> Result<Vec<u8>, String> {
    Ok(bytes.to_vec())
}

#[cfg(not(any(windows, target_os = "android", target_os = "linux")))]
fn unprotect_secret(bytes: &[u8]) -> Result<Vec<u8>, String> {
    Ok(bytes.to_vec())
}

// -------------------------------------------------------------- commands

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BotAction {
    Status { server: Option<String> },
    Address { server: Option<String> },
    Start { server: Option<String> },
    Stop { server: Option<String> },
}

impl BotAction {
    pub fn wants_control(&self) -> bool {
        matches!(self, BotAction::Start { .. } | BotAction::Stop { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InteractionOption {
    pub name: String,
    pub value: String,
}

/// Parses a slash command name and its options against the manifest commands.
pub fn parse_command(
    content: &DiscordBotContent,
    name: &str,
    options: &[InteractionOption],
) -> Result<BotAction, String> {
    if !content.commands.iter().any(|command| command.name == name) {
        return Err("This command is not enabled by the installed content package.".to_string());
    }
    let mut server = None;
    for option in options {
        if option.name == "server" {
            let value = option.value.trim();
            if !value.is_empty() {
                server = Some(value.chars().take(80).collect::<String>());
            }
        }
    }
    match name {
        "status" => Ok(BotAction::Status { server }),
        "address" => Ok(BotAction::Address { server }),
        "start" => Ok(BotAction::Start { server }),
        "stop" => Ok(BotAction::Stop { server }),
        _ => Err("This command is not supported by this Crafthost version.".to_string()),
    }
}

/// Network control requests from the bot thread go through this boundary. The
/// desktop app answers on the UI thread so server actions use the same checks
/// as a click in the window.
pub trait BotControl: Send + Sync {
    fn handle(&self, action: BotAction, allowed_control: bool, actor: &str) -> String;
}

pub struct BotControlRequest {
    pub action: BotAction,
    pub allowed_control: bool,
    pub actor: String,
    pub reply: Sender<String>,
}

/// Sends control requests to the app frame loop and waits for the answer.
pub struct ChannelControl {
    sender: Sender<BotControlRequest>,
}

impl ChannelControl {
    pub fn new(sender: Sender<BotControlRequest>) -> Self {
        Self { sender }
    }
}

impl BotControl for ChannelControl {
    fn handle(&self, action: BotAction, allowed_control: bool, actor: &str) -> String {
        let (reply, receiver) = mpsc::channel();
        if self
            .sender
            .send(BotControlRequest {
                action,
                allowed_control,
                actor: actor.to_string(),
                reply,
            })
            .is_err()
        {
            return "Crafthost is not running right now. Try again when the app is open."
                .to_string();
        }
        receiver
            .recv_timeout(TASK_TIMEOUT)
            .unwrap_or_else(|_| "Crafthost did not answer in time. Try again.".to_string())
    }
}

// ---------------------------------------------------------------- status

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BotStatus {
    Offline,
    Connecting,
    Online { username: String },
    Reconnecting { attempt: u32, reason: String },
    Error { message: String },
}

impl BotStatus {
    /// Short English label for the settings card.
    pub fn label(&self) -> String {
        match self {
            BotStatus::Offline => "Offline".to_string(),
            BotStatus::Connecting => "Connecting...".to_string(),
            BotStatus::Online { username } => format!("Online as {username}"),
            BotStatus::Reconnecting { attempt, .. } => {
                format!("Reconnecting (attempt {attempt})...")
            }
            BotStatus::Error { message } => format!("Error: {message}"),
        }
    }

    pub fn detail(&self) -> Option<&str> {
        match self {
            BotStatus::Reconnecting { reason, .. } => Some(reason),
            _ => None,
        }
    }
}

fn set_status(slot: &Arc<Mutex<BotStatus>>, status: BotStatus) {
    if let Ok(mut guard) = slot.lock() {
        *guard = status;
    }
}

// --------------------------------------------------------------- worker

/// Running bot worker. Dropping it stops the connection.
pub struct BotWorker {
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<BotStatus>>,
    join: Option<JoinHandle<()>>,
}

impl BotWorker {
    /// Starts the outbound Gateway connection in a background thread.
    pub fn start(
        token: String,
        content: DiscordBotContent,
        control: Arc<dyn BotControl>,
        gateway_url: &str,
        api_base: &str,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(BotStatus::Connecting));
        let thread_stop = Arc::clone(&stop);
        let thread_status = Arc::clone(&status);
        let gateway_url = gateway_url.to_string();
        let api_base = api_base.to_string();
        let join = thread::Builder::new()
            .name("crafthost-discord".to_string())
            .spawn(move || {
                run_worker(
                    token,
                    content,
                    control,
                    gateway_url,
                    api_base,
                    thread_stop,
                    thread_status,
                );
            })
            .ok();
        Self { stop, status, join }
    }

    pub fn status(&self) -> BotStatus {
        self.status
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or(BotStatus::Offline)
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for BotWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn sleep_interruptible(stop: &AtomicBool, duration: Duration) {
    let start = Instant::now();
    while start.elapsed() < duration && !stop.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(100));
    }
}

#[derive(Default)]
struct GatewaySession {
    session_id: String,
    resume_url: String,
    last_seq: Option<u64>,
}

enum SessionEnd {
    Reconnect { resumable: bool, reason: String },
    Fatal(String),
}

fn run_worker(
    token: String,
    content: DiscordBotContent,
    control: Arc<dyn BotControl>,
    gateway_url: String,
    api_base: String,
    stop: Arc<AtomicBool>,
    status: Arc<Mutex<BotStatus>>,
) {
    let mut session = GatewaySession::default();
    let mut attempt: u32 = 0;
    let mut was_ready = false;
    while !stop.load(Ordering::SeqCst) {
        if attempt == 0 && !was_ready {
            set_status(&status, BotStatus::Connecting);
        }
        let url = if gateway_url == DEFAULT_GATEWAY_URL && !session.resume_url.is_empty() {
            normalize_resume_url(&session.resume_url)
        } else {
            gateway_url.clone()
        };
        let result = run_session(
            &url,
            &token,
            &content,
            control.as_ref(),
            &api_base,
            &stop,
            &status,
            &mut session,
            &mut was_ready,
        );
        if stop.load(Ordering::SeqCst) {
            break;
        }
        match result {
            Ok(())
            | Err(SessionEnd::Reconnect {
                resumable: true, ..
            }) => {
                attempt = attempt.saturating_add(1);
                let reason = match result {
                    Ok(()) => "connection closed".to_string(),
                    Err(SessionEnd::Reconnect { reason, .. }) => reason,
                    _ => String::new(),
                };
                set_status(
                    &status,
                    BotStatus::Reconnecting {
                        attempt,
                        reason: sanitize_error(&reason),
                    },
                );
                let backoff = Duration::from_secs(match attempt {
                    0 | 1 => 1,
                    2 => 2,
                    3 => 4,
                    4 => 8,
                    5 => 16,
                    _ => 30,
                });
                sleep_interruptible(&stop, backoff);
            }
            Err(SessionEnd::Reconnect {
                resumable: false,
                reason,
            }) => {
                session = GatewaySession::default();
                attempt = attempt.saturating_add(1);
                set_status(
                    &status,
                    BotStatus::Reconnecting {
                        attempt,
                        reason: sanitize_error(&reason),
                    },
                );
                sleep_interruptible(&stop, Duration::from_secs(1));
            }
            Err(SessionEnd::Fatal(message)) => {
                set_status(&status, BotStatus::Error { message });
                break;
            }
        }
    }
    set_status(&status, BotStatus::Offline);
}

fn normalize_resume_url(url: &str) -> String {
    if url.contains('?') {
        url.to_string()
    } else {
        format!("{}/?v=10&encoding=json", url.trim_end_matches('/'))
    }
}

fn sanitize_error(text: &str) -> String {
    let cleaned = text.split_whitespace().collect::<Vec<_>>().join(" ");
    cleaned.chars().take(180).collect()
}

#[allow(clippy::too_many_arguments)]
fn run_session(
    url: &str,
    token: &str,
    content: &DiscordBotContent,
    control: &dyn BotControl,
    api_base: &str,
    stop: &AtomicBool,
    status: &Arc<Mutex<BotStatus>>,
    session: &mut GatewaySession,
    was_ready: &mut bool,
) -> Result<(), SessionEnd> {
    let mut ws = WebSocket::connect(url).map_err(|error| SessionEnd::Reconnect {
        resumable: true,
        reason: error,
    })?;
    ws.set_read_timeout(Duration::from_millis(500));
    let mut heartbeat_interval: Option<Duration> = None;
    let mut next_heartbeat: Option<Instant> = None;
    let mut awaiting_ack = false;
    let mut ack_at = Instant::now();
    loop {
        if stop.load(Ordering::SeqCst) {
            let _ = ws.close();
            return Ok(());
        }
        let now = Instant::now();
        if let Some(next) = next_heartbeat {
            if now >= next {
                if awaiting_ack && now.duration_since(ack_at) > Duration::from_secs(15) {
                    let _ = ws.close();
                    return Err(SessionEnd::Reconnect {
                        resumable: true,
                        reason: "heartbeat was not acknowledged".to_string(),
                    });
                }
                send_json(&mut ws, &json!({"op": 1, "d": session.last_seq})).map_err(|error| {
                    SessionEnd::Reconnect {
                        resumable: true,
                        reason: error,
                    }
                })?;
                awaiting_ack = true;
                ack_at = now;
                let interval = heartbeat_interval.unwrap_or(Duration::from_secs(41));
                next_heartbeat = Some(now + interval);
            }
        }
        let frame = match ws.read_frame() {
            Ok(Some(frame)) => frame,
            Ok(None) => continue,
            Err(WsReadError::Closed(code, reason)) => {
                if is_fatal_close(code) {
                    return Err(SessionEnd::Fatal(close_message(code)));
                }
                return Err(SessionEnd::Reconnect {
                    resumable: true,
                    reason: format!("gateway closed the connection ({code} {reason})"),
                });
            }
            Err(WsReadError::Io(error)) => {
                return Err(SessionEnd::Reconnect {
                    resumable: true,
                    reason: format!("gateway connection lost: {error}"),
                });
            }
            Err(WsReadError::Protocol(error)) => {
                return Err(SessionEnd::Fatal(format!(
                    "gateway protocol error: {error}"
                )));
            }
        };
        let value: Value = match serde_json::from_str(&frame) {
            Ok(value) => value,
            Err(_) => continue,
        };
        if let Some(seq) = value.get("s").and_then(|seq| seq.as_u64()) {
            session.last_seq = Some(seq);
        }
        let op = value.get("op").and_then(|op| op.as_u64()).unwrap_or(0);
        match op {
            10 => {
                let millis = value
                    .pointer("/d/heartbeat_interval")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(41_250)
                    .clamp(100, 300_000);
                let interval = Duration::from_millis(millis);
                heartbeat_interval = Some(interval);
                next_heartbeat = Some(Instant::now() + interval);
                let identify = if session.session_id.is_empty() {
                    json!({
                        "op": 2,
                        "d": {
                            "token": token,
                            "intents": GUILDS_INTENT,
                            "properties": {
                                "os": std::env::consts::OS,
                                "browser": "crafthost",
                                "device": "crafthost"
                            }
                        }
                    })
                } else {
                    json!({
                        "op": 6,
                        "d": {
                            "token": token,
                            "session_id": session.session_id,
                            "seq": session.last_seq
                        }
                    })
                };
                send_json(&mut ws, &identify).map_err(|error| SessionEnd::Reconnect {
                    resumable: true,
                    reason: error,
                })?;
            }
            0 => {
                let event = value.get("t").and_then(|name| name.as_str()).unwrap_or("");
                match event {
                    "READY" => {
                        let username = value
                            .pointer("/d/user/username")
                            .and_then(|name| name.as_str())
                            .unwrap_or("Crafthost")
                            .to_string();
                        if let Some(id) = value.pointer("/d/session_id").and_then(|id| id.as_str())
                        {
                            session.session_id = id.to_string();
                        }
                        if let Some(url) = value
                            .pointer("/d/resume_gateway_url")
                            .and_then(|url| url.as_str())
                        {
                            session.resume_url = url.to_string();
                        }
                        let application_id = value
                            .pointer("/d/application/id")
                            .and_then(|id| id.as_str())
                            .unwrap_or(&content.application_id)
                            .to_string();
                        set_status(
                            status,
                            BotStatus::Online {
                                username: username.clone(),
                            },
                        );
                        *was_ready = true;
                        if !application_id.is_empty() {
                            if let Err(error) =
                                register_commands(api_base, &application_id, token, content)
                            {
                                crate::applog::info(&format!(
                                    "Discord command registration failed: {}",
                                    sanitize_error(&error)
                                ));
                            }
                        }
                    }
                    "INTERACTION_CREATE" => {
                        if let Some(interaction) = parse_interaction(&value) {
                            handle_interaction(interaction, token, content, control, api_base);
                        }
                    }
                    _ => {}
                }
            }
            11 => {
                awaiting_ack = false;
            }
            1 => {
                send_json(&mut ws, &json!({"op": 1, "d": session.last_seq})).map_err(|error| {
                    SessionEnd::Reconnect {
                        resumable: true,
                        reason: error,
                    }
                })?;
            }
            7 => {
                let _ = ws.close();
                return Err(SessionEnd::Reconnect {
                    resumable: true,
                    reason: "Discord asked the bot to reconnect".to_string(),
                });
            }
            9 => {
                let resumable = value
                    .get("d")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                return Err(SessionEnd::Reconnect {
                    resumable,
                    reason: "Discord closed the session; reconnecting".to_string(),
                });
            }
            _ => {}
        }
    }
}

fn is_fatal_close(code: u16) -> bool {
    matches!(code, 4004 | 4010 | 4011 | 4012 | 4013 | 4014)
}

fn close_message(code: u16) -> String {
    match code {
        4004 => "Discord rejected the bot token (401 Unauthorized). Reset the token in the Discord Developer Portal and replace it in Crafthost settings.".to_string(),
        4010 => "The bot token or command setup is not valid for this connection.".to_string(),
        4011 => "Discord says the bot is too large and needs sharding.".to_string(),
        4012 => "The bot sent an invalid Gateway version.".to_string(),
        4013 => "Discord rejected the Gateway intents. Crafthost only needs GUILDS; leave privileged intents off.".to_string(),
        4014 => "Discord rejected the Gateway intents. Crafthost only needs GUILDS; turn off Presence, Server Members and Message Content intents.".to_string(),
        _ => format!("Discord closed the connection ({code})."),
    }
}

#[derive(Debug, Clone)]
struct Interaction {
    id: String,
    token: String,
    command: String,
    options: Vec<InteractionOption>,
    permissions: u64,
    actor: String,
}

fn parse_interaction(value: &Value) -> Option<Interaction> {
    let d = value.get("d")?;
    let id = d.get("id")?.as_str()?.to_string();
    let token = d.get("token")?.as_str()?.to_string();
    let command = d.pointer("/data/name")?.as_str()?.to_string();
    let options = d
        .pointer("/data/options")
        .and_then(|options| options.as_array())
        .map(|options| {
            options
                .iter()
                .filter_map(|option| {
                    Some(InteractionOption {
                        name: option.get("name")?.as_str()?.to_string(),
                        value: option.get("value")?.as_str()?.to_string(),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let permissions = d
        .get("member")
        .and_then(|member| member.get("permissions"))
        .and_then(|permissions| permissions.as_str())
        .and_then(|permissions| permissions.parse::<u64>().ok())
        .unwrap_or(0);
    let actor = d
        .pointer("/member/user/username")
        .or_else(|| d.pointer("/user/username"))
        .and_then(|name| name.as_str())
        .unwrap_or("Discord user")
        .to_string();
    Some(Interaction {
        id,
        token,
        command,
        options,
        permissions,
        actor,
    })
}

fn can_control(permissions: u64) -> bool {
    permissions & (ADMINISTRATOR | MANAGE_GUILD) != 0
}

fn handle_interaction(
    interaction: Interaction,
    bot_token: &str,
    content: &DiscordBotContent,
    control: &dyn BotControl,
    api_base: &str,
) {
    let (content_text, ephemeral) =
        match parse_command(content, &interaction.command, &interaction.options) {
            Ok(action) => {
                let allowed = !action.wants_control() || can_control(interaction.permissions);
                if action.wants_control() && !allowed {
                    (
                        "You need the Manage Server permission to start or stop a server."
                            .to_string(),
                        true,
                    )
                } else {
                    let reply = control.handle(action, allowed, &interaction.actor);
                    let reply = if reply.trim().is_empty() {
                        "Crafthost finished the request but returned no text.".to_string()
                    } else {
                        reply
                    };
                    (truncate_reply(&reply), false)
                }
            }
            Err(error) => (error, true),
        };
    let body = if ephemeral {
        json!({"type": 4, "data": {"content": content_text, "flags": 64}})
    } else {
        json!({"type": 4, "data": {"content": content_text}})
    };
    let url = format!(
        "{}/interactions/{}/{}/callback",
        api_base.trim_end_matches('/'),
        interaction.id,
        interaction.token
    );
    if let Err(error) = discord_request("POST", &url, Some(bot_token), &body.to_string()) {
        crate::applog::info(&format!(
            "Discord interaction reply failed: {}",
            sanitize_error(&error)
        ));
    }
}

fn truncate_reply(text: &str) -> String {
    if text.chars().count() <= MAX_RESPONSE_CHARS {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(MAX_RESPONSE_CHARS - 3).collect();
        out.push_str("...");
        out
    }
}

/// Registers the slash commands from the content manifest for this bot
/// application. Discord replaces the command list on each call.
pub fn register_commands(
    api_base: &str,
    application_id: &str,
    bot_token: &str,
    content: &DiscordBotContent,
) -> Result<(), String> {
    let commands: Vec<Value> = content
        .commands
        .iter()
        .map(|command| {
            json!({
                "name": command.name,
                "description": command.description,
                "type": 1,
                "options": [{
                    "type": 3,
                    "name": "server",
                    "description": "Server name or id. Leave empty for all servers.",
                    "required": false
                }]
            })
        })
        .collect();
    let url = format!(
        "{}/applications/{}/commands",
        api_base.trim_end_matches('/'),
        application_id
    );
    discord_request(
        "PUT",
        &url,
        Some(bot_token),
        &Value::Array(commands).to_string(),
    )
    .map(|_| ())
}

fn discord_request(
    method: &str,
    url: &str,
    bot_token: Option<&str>,
    body: &str,
) -> Result<String, String> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        let builder = if method == "PUT" {
            ureq::put(url)
        } else {
            ureq::post(url)
        };
        let mut request = builder
            .config()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(Duration::from_secs(20)))
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build()
            .header(
                "User-Agent",
                "DiscordBot (https://crafthost.app, 0.5.1-beta.2)",
            )
            .header("Content-Type", "application/json");
        if let Some(token) = bot_token {
            request = request.header("Authorization", &format!("Bot {token}"));
        }
        let mut response = request
            .send(body)
            .map_err(|error| format!("could not reach Discord: {error}"))?;
        let status = response.status().as_u16();
        let retry_header = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<f64>().ok())
            .or_else(|| {
                response
                    .headers()
                    .get("x-ratelimit-reset-after")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<f64>().ok())
            });
        let text = response
            .body_mut()
            .with_config()
            .limit(256 * 1024)
            .read_to_string()
            .unwrap_or_default();
        if status == 429 && attempt <= 2 {
            let wait = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|value| value.get("retry_after").and_then(|v| v.as_f64()))
                .or(retry_header)
                .unwrap_or(1.0)
                .clamp(0.1, 30.0);
            thread::sleep(Duration::from_secs_f64(wait));
            continue;
        }
        if (200..300).contains(&status) {
            return Ok(text);
        }
        let hint = match status {
            401 => "Discord rejected the bot token (401 Unauthorized). Check the token in Crafthost settings.",
            403 => "Discord says the bot is missing permissions (403 Forbidden).",
            429 => "Discord rate limit is still active.",
            _ => "Discord did not accept the request.",
        };
        return Err(format!("{hint} (HTTP {status})"));
    }
}

// -------------------------------------------------------------- websocket

enum WsReadError {
    Closed(u16, String),
    Io(std::io::Error),
    Protocol(String),
}

enum WsStream {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for WsStream {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        match self {
            WsStream::Plain(stream) => stream.read(buffer),
            WsStream::Tls(stream) => stream.read(buffer),
        }
    }
}

impl Write for WsStream {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        match self {
            WsStream::Plain(stream) => stream.write(buffer),
            WsStream::Tls(stream) => stream.write(buffer),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            WsStream::Plain(stream) => stream.flush(),
            WsStream::Tls(stream) => stream.flush(),
        }
    }
}

struct WebSocket {
    stream: WsStream,
    buffer: Vec<u8>,
    fragments: String,
}

impl WebSocket {
    fn connect(url: &str) -> Result<Self, String> {
        let parsed = parse_ws_url(url)?;
        let address = (parsed.host.as_str(), parsed.port);
        let tcp = TcpStream::connect_timeout(
            &{
                use std::net::ToSocketAddrs;
                address
                    .to_socket_addrs()
                    .map_err(|error| format!("could not resolve gateway host: {error}"))?
                    .next()
                    .ok_or_else(|| "gateway host has no address".to_string())?
            },
            Duration::from_secs(10),
        )
        .map_err(|error| format!("could not connect to the gateway: {error}"))?;
        tcp.set_nodelay(true).ok();
        let _ = tcp.set_read_timeout(Some(Duration::from_secs(15)));
        let _ = tcp.set_write_timeout(Some(Duration::from_secs(10)));
        let mut stream = if parsed.tls {
            let mut roots = rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let config = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|error| format!("could not configure TLS: {error}"))?
                .with_root_certificates(roots)
                .with_no_client_auth();
            let server_name = rustls::pki_types::ServerName::try_from(parsed.host.clone())
                .map_err(|_| "gateway host name is not valid".to_string())?;
            let connection = rustls::ClientConnection::new(Arc::new(config), server_name)
                .map_err(|error| format!("could not start TLS: {error}"))?;
            WsStream::Tls(Box::new(rustls::StreamOwned::new(connection, tcp)))
        } else {
            WsStream::Plain(tcp)
        };
        let mut nonce = [0u8; 16];
        use ring::rand::SecureRandom;
        ring::rand::SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| "could not create the WebSocket key".to_string())?;
        let key = base64::engine::general_purpose::STANDARD.encode(nonce);
        let host_header = if parsed.port == 443 && parsed.tls || parsed.port == 80 && !parsed.tls {
            parsed.host.clone()
        } else {
            format!("{}:{}", parsed.host, parsed.port)
        };
        let request = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\nUser-Agent: Crafthost/0.5.1-beta.2\r\n\r\n",
            parsed.path, host_header, key
        );
        stream
            .write_all(request.as_bytes())
            .map_err(|error| format!("could not send the WebSocket handshake: {error}"))?;
        stream
            .flush()
            .map_err(|error| format!("could not send the WebSocket handshake: {error}"))?;
        let mut raw = Vec::new();
        let mut byte = [0u8; 1];
        while !raw.ends_with(b"\r\n\r\n") {
            let read = stream
                .read(&mut byte)
                .map_err(|error| format!("could not read the WebSocket handshake: {error}"))?;
            if read == 0 {
                return Err("the gateway closed the connection during the handshake".to_string());
            }
            raw.push(byte[0]);
            if raw.len() > 32 * 1024 {
                return Err("the gateway handshake is too large".to_string());
            }
        }
        let head = String::from_utf8_lossy(&raw);
        let mut lines = head.lines();
        let status_line = lines.next().unwrap_or("");
        if !status_line.contains(" 101 ") {
            return Err(format!("the gateway refused the WebSocket: {status_line}"));
        }
        let expected = websocket_accept(&key);
        let accept = lines
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("sec-websocket-accept")
                    .then(|| value.trim().to_string())
            })
            .unwrap_or_default();
        if accept != expected {
            return Err("the gateway handshake answer is not valid".to_string());
        }
        Ok(Self {
            stream,
            buffer: Vec::new(),
            fragments: String::new(),
        })
    }

    fn set_read_timeout(&self, timeout: Duration) {
        let tcp = match &self.stream {
            WsStream::Plain(stream) => stream,
            WsStream::Tls(stream) => stream.get_ref(),
        };
        let _ = tcp.set_read_timeout(Some(timeout));
    }

    fn close(&mut self) -> Result<(), String> {
        let payload = 1000u16.to_be_bytes();
        self.write_frame(0x8, &payload)
    }

    fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), String> {
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | opcode);
        let length = payload.len();
        if length < 126 {
            frame.push(0x80 | length as u8);
        } else if length <= u16::MAX as usize {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(length as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(length as u64).to_be_bytes());
        }
        use ring::rand::SecureRandom;
        let mut mask = [0u8; 4];
        ring::rand::SystemRandom::new()
            .fill(&mut mask)
            .map_err(|_| "could not mask the WebSocket frame".to_string())?;
        frame.extend_from_slice(&mask);
        for (index, byte) in payload.iter().enumerate() {
            frame.push(byte ^ mask[index % 4]);
        }
        self.stream
            .write_all(&frame)
            .map_err(|error| format!("could not send to the gateway: {error}"))?;
        self.stream
            .flush()
            .map_err(|error| format!("could not send to the gateway: {error}"))
    }

    /// Reads one complete text message. `Ok(None)` means no message was ready
    /// before the short read timeout, so the caller can send heartbeats.
    fn read_frame(&mut self) -> Result<Option<String>, WsReadError> {
        loop {
            if let Some(message) = self.take_message()? {
                return Ok(Some(message));
            }
            let mut chunk = [0u8; 4096];
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    return Err(WsReadError::Closed(0, "connection closed".to_string()));
                }
                Ok(read) => self.buffer.extend_from_slice(&chunk[..read]),
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(None);
                }
                Err(error) => return Err(WsReadError::Io(error)),
            }
            if self.buffer.len() > 2 * 1024 * 1024 {
                return Err(WsReadError::Protocol(
                    "gateway message is too large".to_string(),
                ));
            }
        }
    }

    fn take_message(&mut self) -> Result<Option<String>, WsReadError> {
        loop {
            if self.buffer.len() < 2 {
                return Ok(None);
            }
            let first = self.buffer[0];
            let second = self.buffer[1];
            let fin = first & 0x80 != 0;
            let opcode = first & 0x0f;
            let masked = second & 0x80 != 0;
            let mut length = (second & 0x7f) as usize;
            let mut offset = 2;
            if length == 126 {
                if self.buffer.len() < 4 {
                    return Ok(None);
                }
                length = u16::from_be_bytes([self.buffer[2], self.buffer[3]]) as usize;
                offset = 4;
            } else if length == 127 {
                if self.buffer.len() < 10 {
                    return Ok(None);
                }
                let mut bytes = [0u8; 8];
                bytes.copy_from_slice(&self.buffer[2..10]);
                length = u64::from_be_bytes(bytes) as usize;
                offset = 10;
            }
            let mask_offset = offset;
            if masked {
                offset += 4;
            }
            if self.buffer.len() < offset + length {
                return Ok(None);
            }
            let mut payload = self.buffer[offset..offset + length].to_vec();
            if masked {
                let mask = [
                    self.buffer[mask_offset],
                    self.buffer[mask_offset + 1],
                    self.buffer[mask_offset + 2],
                    self.buffer[mask_offset + 3],
                ];
                for (index, byte) in payload.iter_mut().enumerate() {
                    *byte ^= mask[index % 4];
                }
            }
            self.buffer.drain(..offset + length);
            match opcode {
                0x9 => {
                    self.write_frame(0xA, &payload)
                        .map_err(WsReadError::Protocol)?;
                    continue;
                }
                0xA => continue,
                0x8 => {
                    let code = if payload.len() >= 2 {
                        u16::from_be_bytes([payload[0], payload[1]])
                    } else {
                        1000
                    };
                    let reason =
                        String::from_utf8_lossy(payload.get(2..).unwrap_or_default()).to_string();
                    return Err(WsReadError::Closed(code, reason));
                }
                0x1 | 0x2 => {
                    let text = String::from_utf8_lossy(&payload).to_string();
                    if fin {
                        return Ok(Some(text));
                    }
                    self.fragments = text;
                }
                0x0 => {
                    let text = String::from_utf8_lossy(&payload).to_string();
                    self.fragments.push_str(&text);
                    if fin {
                        return Ok(Some(std::mem::take(&mut self.fragments)));
                    }
                }
                _ => continue,
            }
        }
    }
}

fn websocket_accept(key: &str) -> String {
    let mut input = key.as_bytes().to_vec();
    input.extend_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, &input);
    base64::engine::general_purpose::STANDARD.encode(digest.as_ref())
}

struct WsUrl {
    tls: bool,
    host: String,
    port: u16,
    path: String,
}

fn parse_ws_url(url: &str) -> Result<WsUrl, String> {
    let (tls, rest) = if let Some(rest) = url.strip_prefix("wss://") {
        (true, rest)
    } else if let Some(rest) = url.strip_prefix("ws://") {
        (false, rest)
    } else {
        return Err("the Discord gateway URL must start with wss://".to_string());
    };
    let (authority, path) = match rest.split_once('/') {
        Some((authority, rest)) => (authority, format!("/{rest}")),
        None => (rest, "/".to_string()),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !host.contains(']') || host.ends_with(']') => (
            host.trim_matches(['[', ']']).to_string(),
            port.parse::<u16>()
                .map_err(|_| "the gateway port is not valid".to_string())?,
        ),
        _ => (authority.to_string(), if tls { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err("the Discord gateway URL has no host".to_string());
    }
    Ok(WsUrl {
        tls,
        host,
        port,
        path,
    })
}

fn send_json(ws: &mut WebSocket, value: &Value) -> Result<(), String> {
    ws.write_frame(0x1, value.to_string().as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-discord-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn commands_follow_the_manifest_and_read_the_server_option() {
        let content = default_content();
        let options = vec![InteractionOption {
            name: "server".to_string(),
            value: "  Survival ".to_string(),
        }];
        assert_eq!(
            parse_command(&content, "status", &options).unwrap(),
            BotAction::Status {
                server: Some("Survival".to_string())
            }
        );
        assert_eq!(
            parse_command(&content, "start", &[]).unwrap(),
            BotAction::Start { server: None }
        );
        assert!(parse_command(&content, "restart", &[]).is_err());
        let mut limited = content.clone();
        limited.commands.retain(|command| command.name == "status");
        assert!(parse_command(&limited, "start", &[]).is_err());
    }

    #[test]
    fn control_permission_needs_manage_server_or_administrator() {
        assert!(!can_control(0));
        assert!(can_control(MANAGE_GUILD));
        assert!(can_control(ADMINISTRATOR));
        assert!(BotAction::Start { server: None }.wants_control());
        assert!(!BotAction::Status { server: None }.wants_control());
    }

    #[test]
    fn token_validation_and_hint_never_expose_the_token() {
        let token = "fake-test-token.for-crafthost-tests.0123456789";
        assert!(validate_token(token).is_ok());
        assert!(validate_token("short").is_err());
        assert!(validate_token("bad token with spaces and more text").is_err());
        let hint = token_hint(token);
        assert_eq!(hint, "Bot ••••6789");
        assert!(!hint.contains("fake-test-token"));
    }

    #[test]
    fn token_round_trip_uses_the_secret_store_and_clear_removes_it() {
        let dir = scratch("vault");
        assert_eq!(load_token(&dir).unwrap(), None);
        let token = "fake-test-token.for-crafthost-tests.0123456789";
        let location = save_token(&dir, token).unwrap();
        let loaded = load_token(&dir).unwrap().expect("saved token");
        assert_eq!(loaded.value, token);
        assert_eq!(loaded.location, location);
        #[cfg(windows)]
        {
            let raw = fs::read(secret_path(&dir)).unwrap();
            assert!(!raw
                .windows(token.len())
                .any(|window| window == token.as_bytes()));
        }
        #[cfg(target_os = "linux")]
        {
            // Unit tests run with the real keyring disabled, so the fallback
            // file path is exercised here and reported to the caller.
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(location, SecretLocation::FileFallback);
            assert!(location.fallback_notice().is_some());
            let mode = fs::metadata(secret_path(&dir))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        clear_token(&dir).unwrap();
        assert_eq!(load_token(&dir).unwrap(), None);
        clear_token(&dir).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn invite_url_needs_a_numeric_application_id_and_both_scopes() {
        let url = invite_url("123456789012345678").expect("valid id");
        assert_eq!(
            url,
            "https://discord.com/oauth2/authorize?client_id=123456789012345678&scope=bot%20applications.commands&permissions=2048"
        );
        assert!(url.contains("scope=bot%20applications.commands"));
        assert!(invite_url("").is_none());
        assert!(invite_url("abc").is_none());
        assert!(invite_url("12345678901234567890123456").is_none());
    }

    #[test]
    fn application_id_validation_trims_digits_clears_empty_and_rejects_text() {
        assert_eq!(
            validate_application_id(" 1588898321450410036 ").unwrap(),
            "1588898321450410036"
        );
        assert_eq!(validate_application_id("  ").unwrap(), "");
        let error = validate_application_id("Crafthost Test").unwrap_err();
        assert!(error.contains("numeric Application ID"), "{error}");
        assert!(validate_application_id("12345678901234567890123456").is_err());
    }

    #[test]
    fn fatal_gateway_errors_explain_token_and_intents() {
        let token = close_message(4004);
        assert!(token.contains("401 Unauthorized"), "{token}");
        assert!(token.contains("Reset the token"), "{token}");
        let intents = close_message(4014);
        assert!(intents.contains("GUILDS"), "{intents}");
        assert!(intents.contains("turn off"), "{intents}");
    }

    #[test]
    fn websocket_accept_matches_the_rfc_example() {
        assert_eq!(
            websocket_accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }
}
