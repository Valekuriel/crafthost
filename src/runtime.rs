use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::minecraft;
use crate::model::ServerConfig;
use crate::process_state::{self, ServerProcessState};
use crate::theme;

pub const MAX_LOGS: usize = 6000;
pub const VISIBLE_LOGS: usize = 1200;
/// A whitelist command rewrites server.properties from the server's own
/// in-memory copy. A saved file must wait for that write to finish.
const WHITELIST_REPLY_TIMEOUT: Duration = Duration::from_secs(1);
/// A whitelist add can need a Mojang profile lookup. The UI stays responsive
/// and reports an unanswered request after this long instead of waiting in a
/// blocked frame.
const WHITELIST_ADD_TIMEOUT: Duration = Duration::from_secs(5);
/// How many lines "Load latest.log" appends to the console.
pub const LOG_TAIL_LINES: usize = 1000;
/// Only the final part of a server log is read, so a large or still-growing
/// file cannot stall the UI thread or balloon memory.
pub(crate) const LOG_TAIL_BYTES: u64 = 512 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Status {
    Stopped,
    /// The saved process was gone on the next start, or it exited while the
    /// app was attached. It is not running, and the reason stays visible.
    StoppedUnexpectedly,
    Starting,
    Running,
    /// A live process found on disk after a restart, without an attached
    /// runtime handle. It counts as running so it is never started twice.
    RunningUntracked,
    Stopping,
}

impl Status {
    pub fn label(&self) -> &'static str {
        match self {
            Status::Stopped => "Offline",
            Status::StoppedUnexpectedly => "Stopped unexpectedly",
            Status::Starting => "Starting",
            Status::Running => "Online",
            Status::RunningUntracked => "running (untracked)",
            Status::Stopping => "Stopping",
        }
    }

    pub fn color(&self) -> egui::Color32 {
        match self {
            Status::Stopped => theme::muted(),
            Status::StoppedUnexpectedly => theme::red(),
            Status::Starting => theme::accent(),
            Status::Running => theme::accent(),
            Status::RunningUntracked => theme::accent(),
            Status::Stopping => theme::accent(),
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Status::Starting | Status::Running | Status::RunningUntracked | Status::Stopping
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LogKind {
    Info,
    Warn,
    Error,
    System,
    Command,
}

#[derive(Clone)]
pub struct LogLine {
    pub text: String,
    pub kind: LogKind,
    /// Monotonic within this runtime. Multiverse result tracking uses it instead
    /// of a visible-cache index, which stops advancing once the cache is full.
    pub seq: u64,
    /// True for old output appended by "Load latest.log". Imported blocks sit
    /// below the live output, so they must not define the live file frontier.
    pub history: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Player {
    pub name: String,
    pub joined: String,
}

/// One join that the server refused because the player is not whitelisted.
/// This is session data owned by the runtime: it is never written to
/// config.json, survives tab switches and repaints, and disappears when the
/// server entry is deleted.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RefusedJoin {
    pub name: String,
    /// Only set when the server's own profile line carried a UUID.
    pub uuid: Option<String>,
    /// The server log time (HH:MM:SS) of the latest attempt.
    pub at: String,
    /// The exact refusal text the server wrote.
    pub reason: String,
    /// How many times this player was refused in this session.
    pub attempts: u32,
    /// The server's own rejection text for the last requested whitelist add.
    pub error: Option<String>,
}

/// One in-flight `whitelist add`. The server's reply decides whether the
/// refused entry moves to the whitelist list or keeps an error.
#[derive(Clone, Debug)]
pub struct PendingWhitelistAdd {
    pub name: String,
    pub since: Instant,
}

/// A live player name is one token. Chat prefixes and other rendered text must
/// never be mistaken for a player that a command can target.
pub fn one_token_player_name(name: &str) -> bool {
    !name.is_empty() && !name.chars().any(char::is_whitespace)
}

/// A name that can be sent from a one-click row as one literal player.
/// Minecraft treats a leading `@` as a target selector, so `whitelist add @a`
/// would add every online player. Such a name may be shown, but its buttons
/// stay disabled.
pub fn targetable_player_name(name: &str) -> bool {
    one_token_player_name(name) && !name.trim_start().starts_with('@')
}

/// Reads the server's own `list` reply. Vanilla, Paper and most proxies use
/// `There are N of a max of M players online: A, B`; BungeeCord omits the max.
/// An empty name list is a real zero, not an unknown count.
pub fn parse_list_names(text: &str) -> Option<Vec<String>> {
    let message = log_message(text).trim();
    let lower = message.to_ascii_lowercase();
    if !lower.starts_with("there are ") {
        return None;
    }
    let marker = "players online:";
    let index = lower.find(marker)?;
    let names = message[index + marker.len()..].trim();
    Some(
        names
            .split(',')
            .map(str::trim)
            .filter(|name| one_token_player_name(name))
            .map(str::to_string)
            .collect(),
    )
}

/// The exact server replies to `whitelist on/off`. Chat lines and plugin text
/// can contain the same words, so they must not confirm the command.
fn whitelist_reply(text: &str) -> bool {
    let message = log_message(text);
    matches!(
        message.trim().to_ascii_lowercase().as_str(),
        "whitelist is now turned on"
            | "whitelist is now turned off"
            | "whitelist is already turned on"
            | "whitelist is already turned off"
            | "turned on the whitelist"
            | "turned off the whitelist"
    )
}

/// The server's own message, without its `[time] [thread/INFO]:` prefix.
fn log_message(text: &str) -> &str {
    text.rsplit_once("]: ").map_or(text, |(_, message)| message)
}

/// Lower-cases and folds every `white-list` / `white list` spelling into the
/// command's own `whitelist` word.
fn normalize_whitelist_text(text: &str) -> String {
    text.to_ascii_lowercase()
        .replace("white-list", "whitelist")
        .replace("white list", "whitelist")
}

/// Vanilla says "white-listed"; Spigot and Paper say "whitelisted" and may
/// append their configured text. Normalising the separator covers every
/// shipped wording without a flavour-specific pattern.
fn whitelist_refusal(message: &str) -> bool {
    normalize_whitelist_text(message).contains("not whitelisted on this server")
}

/// Reads the server's own refusal line. Vanilla logs a profile object
/// (`Disconnecting com.mojang.authlib.GameProfile@...[id=...,name=...]`); Paper and
/// offline servers can log the bare name (`Disconnecting Alex (...)`). The
/// separate `... lost connection: ...` echo deliberately does not match: it would
/// count one attempt twice.
pub fn parse_refused_join(text: &str) -> Option<RefusedJoin> {
    let message = log_message(text);
    if !whitelist_refusal(message) {
        return None;
    }
    let rest = message.strip_prefix("Disconnecting ")?;
    let (who, tail) = rest.split_once(" (")?;
    let (_, reason) = tail.split_once("): ")?;
    let reason = reason.trim();
    if reason.is_empty() {
        return None;
    }
    let (name, uuid) = refused_identity(who)?;
    Some(RefusedJoin {
        name,
        uuid,
        at: log_time(text).unwrap_or_else(|| chrono::Local::now().format("%H:%M:%S").to_string()),
        reason: reason.to_string(),
        attempts: 1,
        error: None,
    })
}

fn refused_identity(who: &str) -> Option<(String, Option<String>)> {
    if who.starts_with("com.mojang.authlib.GameProfile@") {
        let name = profile_field(who, "name")?;
        if !one_token_player_name(&name) {
            return None;
        }
        let uuid = profile_field(who, "id").filter(|value| looks_like_uuid(value));
        return Some((name, uuid));
    }
    if !one_token_player_name(who.trim()) {
        return None;
    }
    Some((who.trim().to_string(), None))
}

/// Reads `key=value` from a `GameProfile[...]` rendering. The value ends at the
/// next field separator, so `properties={...}` can safely contain commas inside
/// its own braces only after the fields we need.
fn profile_field(profile: &str, key: &str) -> Option<String> {
    let marker = format!("{key}=");
    let start = profile.find(&marker)? + marker.len();
    let rest = &profile[start..];
    let end = rest.find([',', ']']).unwrap_or(rest.len());
    let value = rest[..end].trim();
    (!value.is_empty()).then(|| value.to_string())
}

fn looks_like_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// The leading `[HH:MM:SS]` every server line carries. Anything else falls
/// back to the local clock, so a stripped or unusual log still gets a time.
fn log_time(text: &str) -> Option<String> {
    let inside = text.strip_prefix('[')?.split_once(']')?.0;
    let bytes = inside.as_bytes();
    let shaped = bytes.len() == 8
        && bytes[2] == b':'
        && bytes[5] == b':'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 2 | 5) || byte.is_ascii_digit());
    shaped.then(|| inside.to_string())
}

/// Keeps one row per player, with the latest attempt and an honest count.
/// The running server's refusal is live evidence that the name is not on its
/// whitelist. Even when `whitelist.json` already lists the name (for example
/// after a reload that did not reach the server), the refusal wins: drop the
/// stale list entry and show the row so the owner can add the player again.
fn record_refused_join(inner: &mut Inner, join: RefusedJoin) {
    inner
        .whitelisted
        .retain(|name| !name.eq_ignore_ascii_case(&join.name));
    if let Some(existing) = inner
        .refused
        .iter_mut()
        .find(|entry| entry.name.eq_ignore_ascii_case(&join.name))
    {
        existing.name = join.name;
        if join.uuid.is_some() {
            existing.uuid = join.uuid;
        }
        existing.at = join.at;
        existing.reason = join.reason;
        existing.attempts = existing.attempts.saturating_add(1);
        existing.error = None;
        return;
    }
    inner.refused_notice = Some(join.name.clone());
    inner.refused.push(join);
}

/// Parses `Added <name> to the whitelist` and `Removed <name> from the
/// whitelist`. Both vanilla and Paper answer in this shape. The name is sliced
/// out of the original message, so its casing is preserved.
fn whitelist_list_change(text: &str, verb: &str, preposition: &str) -> Option<String> {
    let message = log_message(text).trim();
    let lower = message.to_ascii_lowercase();
    let prefix = format!("{verb} ");
    let rest = lower.strip_prefix(&prefix)?;
    let suffix = format!(" {preposition} the whitelist");
    let other = format!(" {preposition} the white-list");
    let name_len = rest
        .strip_suffix(&suffix)
        .or_else(|| rest.strip_suffix(&other))?
        .len();
    let name = message.get(prefix.len()..prefix.len() + name_len)?.trim();
    one_token_player_name(name).then(|| name.to_string())
}

enum WhitelistAddReply {
    AlreadyWhitelisted,
    Rejected(String),
}

/// A success reply is handled by `whitelist_list_change`, which also carries
/// the player's name. This helper only reads the replies that cannot be tied
/// to the added name.
fn whitelist_add_reply(text: &str) -> Option<WhitelistAddReply> {
    let message = log_message(text).trim();
    // Player chat and emotes can contain any of these words; they must never
    // settle a console command.
    if message.starts_with('<') || message.starts_with('*') || message.contains("System chat:") {
        return None;
    }
    let lower = normalize_whitelist_text(message);
    let reply = lower.trim_end_matches(['.', '!']).trim();
    if matches!(
        reply,
        "player is already whitelisted"
            | "that player is already whitelisted"
            | "this player is already whitelisted"
    ) {
        return Some(WhitelistAddReply::AlreadyWhitelisted);
    }
    let does_not_exist = matches!(reply, "that player does not exist" | "no player was found")
        || (reply.starts_with("player ") && reply.ends_with(" does not exist"));
    // The server asks Mojang for a profile even when the console command is
    // used on a server whose online mode is on. A name with no account gets
    // this reply; the app must say what the user needs, not repeat the HTTP
    // wording or wait for the add to time out.
    let missing_profile = reply.starts_with("couldn't find any profile with name ")
        || reply.starts_with("could not find any profile with name ");
    if missing_profile {
        return Some(WhitelistAddReply::Rejected(
            "That name needs a real Minecraft account. Online mode cannot whitelist a name with no Minecraft profile."
                .to_string(),
        ));
    }
    if does_not_exist
        || reply.starts_with("could not add ")
        || reply.starts_with("unable to add ")
        || reply.starts_with("failed to add ")
        || reply == "you do not have permission to use this command"
        || reply == "unknown command"
        || reply.starts_with("unknown command. type")
        || reply.starts_with("usage:")
    {
        return Some(WhitelistAddReply::Rejected(message.to_string()));
    }
    None
}

/// How long an unanswered add command stays in the ambiguity check. A stale
/// entry must not block a later reply forever.
const WHITELIST_ADD_TRACK_AGE: Duration = Duration::from_secs(15);

fn remove_outstanding_whitelist_add(inner: &mut Inner, name: &str) {
    inner
        .outstanding_whitelist_adds
        .retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
}

/// Tracks every `whitelist add` sent through this runtime, including the ones
/// typed in the console. Unnamed replies (`already whitelisted`, `does not
/// exist`) cannot name their command, so they are only trusted when this is
/// the single outstanding add.
fn note_whitelist_add_command(inner: &mut Inner, command: &str) {
    inner
        .outstanding_whitelist_adds
        .retain(|(_, since)| since.elapsed() < WHITELIST_ADD_TRACK_AGE);
    let command = command.trim().trim_start_matches('/');
    let lower = command.to_ascii_lowercase();
    if !lower.starts_with("whitelist add ") {
        return;
    }
    let name = command["whitelist add ".len()..].trim();
    if !one_token_player_name(name)
        || inner
            .outstanding_whitelist_adds
            .iter()
            .any(|(existing, _)| existing.eq_ignore_ascii_case(name))
    {
        return;
    }
    inner
        .outstanding_whitelist_adds
        .push((name.to_string(), Instant::now()));
}

fn only_whitelist_add_outstanding(inner: &mut Inner, name: &str) -> bool {
    inner
        .outstanding_whitelist_adds
        .retain(|(_, since)| since.elapsed() < WHITELIST_ADD_TRACK_AGE);
    let mut names = inner
        .outstanding_whitelist_adds
        .iter()
        .map(|(existing, _)| existing);
    names
        .next()
        .is_some_and(|only| only.eq_ignore_ascii_case(name))
        && names.next().is_none()
}

/// Marks a player as whitelisted, moves the refused row out of the list, and
/// settles the in-flight request when it belongs to that player.
fn settle_whitelist_add(inner: &mut Inner, name: &str) {
    remove_outstanding_whitelist_add(inner, name);
    if !inner.whitelisted.iter().any(|existing| existing == name) {
        inner
            .whitelisted
            .retain(|existing| !existing.eq_ignore_ascii_case(name));
        inner.whitelisted.push(name.to_string());
        inner
            .whitelisted
            .sort_by_key(|existing| existing.to_ascii_lowercase());
    }
    inner
        .refused
        .retain(|entry| !entry.name.eq_ignore_ascii_case(name));
    if inner
        .whitelist_add
        .as_ref()
        .is_some_and(|pending| pending.name.eq_ignore_ascii_case(name))
    {
        inner.whitelist_add = None;
    }
    if inner
        .refused_notice
        .as_ref()
        .is_some_and(|notice| notice.eq_ignore_ascii_case(name))
    {
        inner.refused_notice = None;
    }
}

/// Keeps the refused row and stores the server's own error text.
fn reject_whitelist_add(inner: &mut Inner, message: &str) {
    let Some(pending) = inner.whitelist_add.take() else {
        return;
    };
    let has_refused_row = inner
        .refused
        .iter()
        .any(|entry| entry.name.eq_ignore_ascii_case(&pending.name));
    remove_outstanding_whitelist_add(inner, &pending.name);
    if let Some(entry) = inner
        .refused
        .iter_mut()
        .find(|entry| entry.name.eq_ignore_ascii_case(&pending.name))
    {
        entry.error = Some(message.to_string());
    }
    // A refused row already shows the error in place; only a moderation add
    // with no such row needs the one-time toast.
    if !has_refused_row {
        inner.whitelist_error = Some(message.to_string());
    }
}

/// Drops a request whose reply window was closed by another command. Without
/// this, a later "already whitelisted" line for a different player could move
/// the wrong row and hide the failure this feature exists to surface.
fn cancel_pending_whitelist_add(inner: &mut Inner, reason: &str) {
    let Some(pending) = inner.whitelist_add.take() else {
        return;
    };
    remove_outstanding_whitelist_add(inner, &pending.name);
    if let Some(entry) = inner
        .refused
        .iter_mut()
        .find(|entry| entry.name.eq_ignore_ascii_case(&pending.name))
    {
        entry.error = Some(reason.to_string());
    }
}

/// Re-reads the whitelist file before recording a refusal so the visible list
/// stays current. Refused rows are live server evidence and are not dropped
/// here; `record_refused_join` removes the refused name from the list instead.
fn sync_whitelist_file(inner: &mut Inner) {
    let Some(cfg) = inner.started_with.as_ref() else {
        return;
    };
    let Some(names) = minecraft::whitelist_names(&cfg.dir) else {
        // An unreadable or malformed file is not proof that the list is empty.
        return;
    };
    if names != inner.whitelisted {
        inner.whitelisted = names;
    }
}

fn retain_unwhitelisted(inner: &mut Inner) {
    let whitelisted = inner.whitelisted.clone();
    inner.refused.retain(|entry| {
        !whitelisted
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&entry.name))
    });
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum StopOutcome {
    /// The console accepted the graceful-stop command.
    Sent,
    /// The runtime was already inactive when the stop reached it.
    NotRunning,
    /// The stop command could not be delivered; the runtime state was left
    /// untouched so a later attempt can still stop the process.
    Failed(String),
}

pub struct Inner {
    pub logs: VecDeque<LogLine>,
    /// One full line buffer per outstanding world send. It is removed as soon
    /// as the app has settled the command, so result capture has no fixed size.
    pub captures: HashMap<u64, Vec<LogLine>>,
    pub next_capture_id: u64,
    pub status: Status,
    pub players: Vec<Player>,
    /// The server's own status ping count. `None` means unknown, not zero.
    pub online_count: Option<u32>,
    pub online_count_at: Option<Instant>,
    /// Join attempts refused by the whitelist in this session.
    pub refused: Vec<RefusedJoin>,
    /// Names known to be on the whitelist, seeded from whitelist.json.
    pub whitelisted: Vec<String>,
    /// A `whitelist add` whose reply has not arrived yet.
    pub whitelist_add: Option<PendingWhitelistAdd>,
    /// The latest rejected whitelist add, for a one-time toast. The refused
    /// row also keeps its own error when that row exists.
    pub whitelist_error: Option<String>,
    /// Name of a newly refused join, for a one-time toast. Cleared when the
    /// UI takes it or the player is added to the whitelist.
    pub refused_notice: Option<String>,
    /// Whitelist add commands sent through this runtime whose reply has not
    /// been seen. An unnamed reply is only trusted when exactly one is left.
    pub outstanding_whitelist_adds: Vec<(String, Instant)>,
    pub crashed: bool,
    pub user_stopped: bool,
    pub exit_note: Option<String>,
    pub started_at: Option<Instant>,
    pub stopped_at: Option<Instant>,
    pub child: Option<Child>,
    /// A detached process reattached after an app restart. It has no child
    /// handle in this runtime; Stop uses its console command channel when one
    /// exists, and only falls back to terminating the recorded PID otherwise.
    pub server_process: Option<ServerProcessState>,
    pub external: bool,
    /// Wall-clock launch time, used for uptime after a reattach. `started_at`
    /// (an Instant) cannot be reconstructed from a saved file.
    pub started_unix_ms: Option<u64>,
    /// A trait object so tests can capture what the queue sends without a JVM.
    pub stdin: Option<Box<dyn Write + Send>>,
    /// Config the current/last process was launched with.
    pub started_with: Option<ServerConfig>,
    /// Bumped on every launch and kill so an older waiter thread cannot start
    /// watching a child that replaced the one it was created for.
    pub generation: u64,
    pub next_log_seq: u64,
    /// A remote node owns this server. There is no local child process, and
    /// commands and state come from the node client instead of stdin.
    pub remote: bool,
    /// True while skipping the stack of a known harmless hardware-report
    /// warning (OSHI has no provider on Android).
    suppress_benign_startup_stack: bool,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            logs: VecDeque::new(),
            captures: HashMap::new(),
            next_capture_id: 1,
            status: Status::Stopped,
            players: Vec::new(),
            online_count: None,
            online_count_at: None,
            refused: Vec::new(),
            whitelisted: Vec::new(),
            whitelist_add: None,
            whitelist_error: None,
            refused_notice: None,
            outstanding_whitelist_adds: Vec::new(),
            crashed: false,
            user_stopped: false,
            exit_note: None,
            started_at: None,
            stopped_at: None,
            child: None,
            server_process: None,
            external: false,
            started_unix_ms: None,
            stdin: None,
            started_with: None,
            generation: 0,
            // Start at 1 so `last_log_seq() == 0` means "nothing logged yet"
            // and a zero cursor includes the very first line.
            next_log_seq: 1,
            remote: false,
            suppress_benign_startup_stack: false,
        }
    }
}

/// Process state shared between the UI thread and the reader/waiter threads.
pub struct Shared {
    inner: Mutex<Inner>,
    rev: AtomicU64,
    ctx: Mutex<Option<egui::Context>>,
    /// Number of real child processes force-killed. Used by delete tests to
    /// distinguish the graceful branch from the force branch.
    kills: AtomicUsize,
}

impl Shared {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner::default()),
            rev: AtomicU64::new(1),
            ctx: Mutex::new(None),
            kills: AtomicUsize::new(0),
        })
    }

    pub fn set_ctx(&self, ctx: &egui::Context) {
        if let Ok(mut g) = self.ctx.lock() {
            *g = Some(ctx.clone());
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn rev(&self) -> u64 {
        self.rev.load(Ordering::SeqCst)
    }

    pub fn kill_count(&self) -> usize {
        self.kills.load(Ordering::SeqCst)
    }

    pub fn bump(&self) {
        self.rev.fetch_add(1, Ordering::SeqCst);
        if let Ok(g) = self.ctx.lock() {
            if let Some(ctx) = g.as_ref() {
                ctx.request_repaint();
            }
        }
    }

    pub fn push(&self, kind: LogKind, text: impl Into<String>) {
        let text = text.into();
        let mut g = self.lock();
        push_line(
            &mut g,
            LogLine {
                text,
                kind,
                seq: 0,
                history: false,
            },
        );
        drop(g);
        self.bump();
    }

    /// Appends output from the server process and reacts to the events it reports.
    /// It is public so tests can drive the same path a real JVM uses.
    pub fn ingest(&self, raw: &str) {
        let text = strip_ansi(raw);
        let mut g = self.lock();
        if g.suppress_benign_startup_stack {
            if text.trim().is_empty() || is_benign_stack_continuation(&text) {
                return;
            }
            g.suppress_benign_startup_stack = false;
        }
        if is_benign_hardware_report_warning(&text) {
            g.suppress_benign_startup_stack = true;
            return;
        }
        if is_benign_raw_warning(&text) {
            return;
        }
        let kind = classify(&text);

        // BungeeCord has no "Done (" line; it is ready when the proxy's
        // listener is up. Without this its console would stay disabled forever.
        let ready = text.contains("Done (")
            || text.contains("Server is now running")
            || (text.contains("Listening on")
                && g.started_with
                    .as_ref()
                    .is_some_and(|cfg| cfg.software == minecraft::SOFTWARE_BUNGEECORD));
        if g.status == Status::Starting && ready {
            g.status = Status::Running;
        }
        if (text.contains("Stopping the server") || text.contains("Stopping server"))
            && g.status.is_active()
        {
            g.status = Status::Stopping;
        }
        if let Some((_, msg)) = text.rsplit_once("]: ") {
            if let Some(names) = parse_list_names(msg) {
                // The server's own list is authoritative for names and count.
                g.players = names
                    .iter()
                    .map(|name| Player {
                        name: name.clone(),
                        joined: chrono::Local::now().format("%H:%M:%S").to_string(),
                    })
                    .collect();
                g.online_count = Some(names.len() as u32);
                g.online_count_at = Some(Instant::now());
            } else if let Some(name) = msg.strip_suffix(" joined the game") {
                let name = name.trim();
                if one_token_player_name(name) && !g.players.iter().any(|p| p.name == name) {
                    g.players.push(Player {
                        name: name.to_string(),
                        joined: chrono::Local::now().format("%H:%M:%S").to_string(),
                    });
                }
                g.online_count = Some(g.players.len() as u32);
                g.online_count_at = Some(Instant::now());
            } else if let Some(name) = msg.strip_suffix(" left the game") {
                let name = name.trim();
                g.players.retain(|p| p.name != name);
                g.online_count = Some(g.players.len() as u32);
                g.online_count_at = Some(Instant::now());
            }
        }

        if let Some(join) = parse_refused_join(&text) {
            sync_whitelist_file(&mut g);
            record_refused_join(&mut g, join);
        }
        // Successful add/remove replies also keep the visible whitelist list
        // honest when the owner uses the console by hand.
        if let Some(name) = whitelist_list_change(&text, "added", "to") {
            settle_whitelist_add(&mut g, &name);
        } else if let Some(name) = whitelist_list_change(&text, "removed", "from") {
            g.whitelisted
                .retain(|existing| !existing.eq_ignore_ascii_case(&name));
        }
        if let Some(pending) = g.whitelist_add.as_ref().map(|pending| pending.name.clone()) {
            // These replies do not name their command. Trust one only when it
            // is the sole outstanding add; otherwise a reply to an earlier
            // console add could settle the wrong refused row.
            if only_whitelist_add_outstanding(&mut g, &pending) {
                match whitelist_add_reply(&text) {
                    Some(WhitelistAddReply::AlreadyWhitelisted) => {
                        settle_whitelist_add(&mut g, &pending);
                    }
                    Some(WhitelistAddReply::Rejected(message)) => {
                        reject_whitelist_add(&mut g, &message);
                    }
                    None => {}
                }
            }
        }

        push_line(
            &mut g,
            LogLine {
                text,
                kind,
                seq: 0,
                history: false,
            },
        );
        drop(g);
        self.bump();
    }
}

fn push_line(inner: &mut Inner, mut line: LogLine) {
    line.seq = inner.next_log_seq;
    line.history = false;
    inner.next_log_seq = inner.next_log_seq.wrapping_add(1);
    for lines in inner.captures.values_mut() {
        lines.push(line.clone());
    }
    buffer_line(inner, line);
}

/// Appends old output that was read from a log file. It advances the log
/// sequence so ordering stays monotonic, but it deliberately does not feed
/// command captures: an old `Created world` line must never be mistaken for
/// the reply to a command sent now.
fn push_history_line(inner: &mut Inner, mut line: LogLine) {
    line.seq = inner.next_log_seq;
    line.history = true;
    inner.next_log_seq = inner.next_log_seq.wrapping_add(1);
    buffer_line(inner, line);
}

fn buffer_line(inner: &mut Inner, line: LogLine) {
    inner.logs.push_back(line);
    while inner.logs.len() > MAX_LOGS {
        inner.logs.pop_front();
    }
}

/// Brings the visible log cache in line with the shared buffer. The common
/// case is one or a few new lines at the end, so only those lines are cloned.
/// A clear, replacement log or a changed sequence falls back to the tail copy.
fn sync_cached_logs(cache: &mut Vec<LogLine>, shared: &VecDeque<LogLine>) {
    let Some(old_tail) = cache.last().map(|line| line.seq) else {
        let skip = shared.len().saturating_sub(VISIBLE_LOGS);
        *cache = shared.iter().skip(skip).cloned().collect();
        return;
    };
    let Some(new_tail) = shared.back().map(|line| line.seq) else {
        cache.clear();
        return;
    };
    if new_tail == old_tail {
        return;
    }
    if new_tail > old_tail {
        let mut suffix: Vec<&LogLine> = Vec::new();
        let mut found_old_tail = false;
        for line in shared.iter().rev() {
            if line.seq == old_tail {
                found_old_tail = true;
                break;
            }
            if line.seq < old_tail {
                break;
            }
            suffix.push(line);
        }
        if found_old_tail {
            if suffix.len() >= VISIBLE_LOGS {
                cache.clear();
                for line in suffix.iter().take(VISIBLE_LOGS).rev() {
                    cache.push((*line).clone());
                }
            } else {
                for line in suffix.iter().rev() {
                    cache.push((*line).clone());
                }
                if cache.len() > VISIBLE_LOGS {
                    let excess = cache.len() - VISIBLE_LOGS;
                    cache.drain(0..excess);
                }
            }
            return;
        }
    }
    let skip = shared.len().saturating_sub(VISIBLE_LOGS);
    *cache = shared.iter().skip(skip).cloned().collect();
}

/// Follows a server's own log while the app only has the detached process.
/// The tail already imported by `reattach` sets the starting offset, so old
/// lines are never shown twice. A rotated (shorter) file restarts at zero.
/// Starts the hidden bridge process. It receives the write end of the server's
/// stdin as its own stdout and forwards commands from the spool folder, so the
/// pipe stays open after the CLI that started the server exits.
fn wait_for_hosted_pid(control: &Path, child: &mut std::process::Child) -> Result<u32, String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(error) = process_state::read_console_launch_error(control) {
            return Err(error);
        }
        if let Some(pid) = process_state::read_console_pid(control) {
            if pid == 0 {
                return Err(
                    "Could not launch Java: the server host reported no process id.".to_string(),
                );
            }
            return Ok(pid);
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!(
                "Could not launch Java: the server host exited ({status})."
            ));
        }
        if Instant::now() >= deadline {
            return Err(
                "Could not launch Java: timed out waiting for the server process.".to_string(),
            );
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn spawn_console_helper(helper: &Path, control: &Path) -> std::io::Result<std::process::Child> {
    let mut cmd = std::process::Command::new(helper);
    cmd.arg("__server-host")
        .arg(control)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    // On Windows the parent's stdout/stderr pipe handles (for example a shell
    // pipeline or command substitution) are inheritable. The long-lived host
    // must not keep them open after the CLI exits, or `crafthost start | ...`
    // would hang until the server stops.
    #[cfg(windows)]
    let saved = make_standard_handles_non_inheritable();
    let result = cmd.spawn();
    #[cfg(windows)]
    restore_standard_handle_inheritance(&saved);
    result
}

#[cfg(windows)]
fn make_standard_handles_non_inheritable() -> Vec<(windows_sys::Win32::Foundation::HANDLE, u32)> {
    use windows_sys::Win32::Foundation::{
        GetHandleInformation, SetHandleInformation, HANDLE_FLAG_INHERIT,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    let mut saved = Vec::new();
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        let handle = unsafe { GetStdHandle(which) };
        if handle.is_null() {
            continue;
        }
        let mut flags = 0u32;
        if unsafe { GetHandleInformation(handle, &mut flags) } != 0
            && (flags & HANDLE_FLAG_INHERIT) != 0
            && unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } != 0
        {
            saved.push((handle, flags));
        }
    }
    saved
}

#[cfg(windows)]
fn restore_standard_handle_inheritance(saved: &[(windows_sys::Win32::Foundation::HANDLE, u32)]) {
    use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT};
    for (handle, flags) in saved {
        let _ = unsafe { SetHandleInformation(*handle, HANDLE_FLAG_INHERIT, *flags) };
    }
}

fn spawn_external_watcher(
    shared: Arc<Shared>,
    state: ServerProcessState,
    generation: u64,
    state_root: PathBuf,
) {
    std::thread::spawn(move || {
        let mut offset = std::fs::metadata(&state.log_path)
            .map(|meta| meta.len())
            .unwrap_or(0);
        let mut partial = Vec::new();
        loop {
            std::thread::sleep(Duration::from_millis(500));
            {
                let g = shared.lock();
                if g.generation != generation || !g.external {
                    return;
                }
            }
            read_new_log_lines(&state.log_path, &mut offset, &mut partial, |line| {
                shared.ingest(&line);
            });
            if process_state::is_alive(&state) {
                continue;
            }
            // One last read catches output written between the poll and exit.
            read_new_log_lines(&state.log_path, &mut offset, &mut partial, |line| {
                shared.ingest(&line);
            });
            let mut g = shared.lock();
            if g.generation != generation || !g.external {
                return;
            }
            let stopped_by_user = g.user_stopped;
            g.external = false;
            g.server_process = None;
            g.started_unix_ms = None;
            g.stopped_at = Some(Instant::now());
            g.players.clear();
            g.online_count = None;
            g.online_count_at = None;
            g.whitelist_add = None;
            g.outstanding_whitelist_adds.clear();
            g.generation = g.generation.wrapping_add(1);
            if stopped_by_user {
                g.status = Status::Stopped;
                g.crashed = false;
                g.exit_note = Some("the server was stopped from Crafthost".to_string());
                push_line(
                    &mut g,
                    LogLine {
                        text: "Server stopped.".to_string(),
                        kind: LogKind::System,
                        seq: 0,
                        history: false,
                    },
                );
            } else {
                g.status = Status::StoppedUnexpectedly;
                g.crashed = true;
                g.exit_note = Some("the process exited while Crafthost was attached".to_string());
                push_line(
                    &mut g,
                    LogLine {
                        text: "Server stopped unexpectedly (the process exited).".to_string(),
                        kind: LogKind::Error,
                        seq: 0,
                        history: false,
                    },
                );
            }
            process_state::remove_in(&state_root, &state.id);
            process_state::remove_control_in(&state_root, &state.id);
            drop(g);
            shared.bump();
            return;
        }
    });
}

fn read_new_log_lines(
    path: &Path,
    offset: &mut u64,
    partial: &mut Vec<u8>,
    mut emit: impl FnMut(String),
) {
    use std::fs::File;
    use std::io::{Read, Seek, SeekFrom};

    let Ok(mut file) = File::open(path) else {
        return;
    };
    let len = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    if len < *offset {
        *offset = 0;
        partial.clear();
    }
    if len == *offset {
        return;
    }
    if file.seek(SeekFrom::Start(*offset)).is_err() {
        return;
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return;
    }
    *offset = offset.saturating_add(bytes.len() as u64);
    partial.extend_from_slice(&bytes);
    while let Some(position) = partial.iter().position(|byte| *byte == b'\n') {
        let line: Vec<u8> = partial.drain(..=position).collect();
        let text = String::from_utf8_lossy(&line[..line.len().saturating_sub(1)])
            .trim_end_matches('\r')
            .to_string();
        if !text.is_empty() {
            emit(text);
        }
    }
    // A corrupt or endless line must not grow memory without bound.
    if partial.len() > 64 * 1024 {
        partial.clear();
    }
}

/// Reads the last `max_lines` lines of a server log without loading the whole
/// file. Only the final [`LOG_TAIL_BYTES`] are read; a line cut by the seek is
/// discarded so the first line is always complete. When
/// `require_terminated_last` is set (the server may still be writing), a final
/// line without its newline is left for a later read instead of importing a
/// possibly truncated event.
pub fn read_log_tail(
    path: &Path,
    max_lines: usize,
    require_terminated_last: bool,
) -> std::io::Result<Vec<String>> {
    use std::fs::File;
    use std::io::{Read, Seek, SeekFrom};

    if max_lines == 0 {
        return Ok(Vec::new());
    }
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let start = len.saturating_sub(LOG_TAIL_BYTES);
    let mut discard_partial_first = false;
    if start > 0 {
        // The window may begin exactly between two lines. Only a fragment must
        // be discarded; a byte before a clean line start leaves a whole line.
        file.seek(SeekFrom::Start(start - 1))?;
        let mut previous = [0u8; 1];
        file.read_exact(&mut previous)?;
        discard_partial_first = previous[0] != b'\n';
        file.seek(SeekFrom::Start(start))?;
    }
    let mut bytes = Vec::new();
    file.take(LOG_TAIL_BYTES).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let discard_unterminated_last =
        require_terminated_last && !text.is_empty() && !text.ends_with('\n');
    Ok(filter_benign_log_noise(tail_lines(
        &text,
        max_lines,
        discard_partial_first,
        discard_unterminated_last,
    )))
}

pub(crate) fn tail_lines(
    text: &str,
    max_lines: usize,
    discard_partial_first: bool,
    discard_unterminated_last: bool,
) -> Vec<String> {
    if max_lines == 0 {
        return Vec::new();
    }
    // Keep one spare line when the last one will be dropped, so the bound still
    // yields `max_lines` complete lines.
    let capacity = if discard_unterminated_last {
        max_lines.saturating_add(1)
    } else {
        max_lines
    };
    let mut lines = text.lines();
    if discard_partial_first {
        lines.next();
    }
    // Keep only the requested tail while scanning. Collecting every line in
    // the window first would allocate one String per line before discarding
    // almost all of them.
    let mut tail: VecDeque<&str> = VecDeque::with_capacity(capacity.min(2_048));
    for line in lines {
        if tail.len() == capacity {
            tail.pop_front();
        }
        tail.push_back(line);
    }
    if discard_unterminated_last {
        tail.pop_back();
    }
    tail.into_iter().map(str::to_string).collect()
}

/// A capture can contain user echoes interleaved with the server's replies. If
/// our exact command echo was seen, any later unknown-command reply belongs to
/// the pending app command; otherwise an unrecognized `/mv` would wait for the
/// five-minute timeout.
fn command_rejected_in<'a>(lines: impl Iterator<Item = &'a LogLine>, command: &str) -> bool {
    let expected = format!("> {}", command.trim().trim_start_matches('/'));
    let mut saw_echo = false;
    for line in lines {
        if line.kind == LogKind::Command && line.text.trim() == expected {
            saw_echo = true;
        }
        let lower = line.text.to_ascii_lowercase();
        if saw_echo
            && (lower.contains("unknown or incomplete command")
                || lower.contains("unknown command. type"))
        {
            return true;
        }
    }
    false
}

pub(crate) fn classify(text: &str) -> LogKind {
    let lower = text.to_ascii_lowercase();
    if lower.contains("/error")
        || lower.contains("/fatal")
        || lower.contains("exception")
        || lower.contains("caused by:")
        || lower.starts_with("error")
    {
        LogKind::Error
    } else if lower.contains("/warn") || lower.contains("warn]") || lower.contains("[warning]") {
        LogKind::Warn
    } else {
        LogKind::Info
    }
}

/// True for a known harmless hardware-report warning. The bundled OSHI
/// provider has no backend on Android (bionic lacks utmpx), so Minecraft's
/// startup report logs a warning and a long stack trace. The server continues
/// normally; hiding this block keeps the console readable.
/// Lowercase ASCII letters and digits only, so color codes, control bytes or
/// odd spacing around a known harmless message cannot hide it.
fn normalized_ascii(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn is_benign_hardware_report_warning(text: &str) -> bool {
    // Match the message itself, not only the logger prefix: Paper colorizes
    // the `[minecraft/SystemReport]` part on Android and some terminals send
    // control bytes inside it. The two message texts are unique to Minecraft's
    // harmless OSHI report warning.
    let normalized = normalized_ascii(text);
    normalized.contains("failedretrievinginfoforgroup")
        || normalized.contains("failedtogetsysteminfofor")
}

/// True for a known harmless single-line startup warning that must not look
/// like a failure to the user. Real error lines never match these exact texts.
fn is_benign_raw_warning(text: &str) -> bool {
    let normalized = normalized_ascii(text);
    normalized.contains("symbolnotfoundsetutxent")
        || normalized.contains("advancedterminalfeaturesarenotavailable")
        || normalized.contains("unabletocreateasystemterminal")
        || normalized.contains("butthecheckwasskipped")
        || normalized.contains("failedtofindausablehardwareaddress")
        || normalized.contains("didnotfindudevlibrary")
        || normalized.contains("didnotfindudisks")
        || normalized.contains("didnotjnaclasses")
}

/// Lines that belong to the stack trace following a harmless hardware-report
/// warning. Anything else ends the skipped block and is shown normally.
fn is_benign_stack_continuation(text: &str) -> bool {
    let text = text.trim();
    let normalized = normalized_ascii(text);
    text.starts_with("at ")
        || normalized.starts_with("attransformer")
        || normalized.starts_with("at")
        || normalized.starts_with("java")
        || normalized.contains("oshi")
        || normalized.starts_with("causedby")
        || normalized.starts_with("suppressed")
        || (text.starts_with("... ") && text.ends_with(" more"))
        || normalized == "more"
        || normalized.starts_with("transformeraudit")
        || normalized.starts_with("reason")
        || normalized.starts_with("netminecraft")
        || normalized.contains("nosysteminfoproviderfound")
}

/// Removes only the known harmless startup warning blocks from a list of log
/// lines, for the live console and for loaded `latest.log` tails. Every other
/// line, including all real errors, is kept.
pub(crate) fn filter_benign_log_noise(lines: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(lines.len());
    let mut suppress = false;
    for text in lines {
        if suppress {
            if text.trim().is_empty() || is_benign_stack_continuation(&text) {
                continue;
            }
            suppress = false;
        }
        if is_benign_hardware_report_warning(&text) {
            suppress = true;
            continue;
        }
        if is_benign_raw_warning(&text) {
            continue;
        }
        out.push(text);
    }
    out
}

fn strip_ansi(text: &str) -> String {
    if !text.contains('\u{1b}') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            // CSI: parameter and intermediate bytes, then one final byte.
            Some('[') => {
                for c in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&c) {
                        break;
                    }
                }
            }
            // OSC: ends at BEL or ST (ESC \\); a stray line break also ends it
            // so an unterminated sequence cannot swallow later log lines.
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{07}' || c == '\n' {
                        break;
                    }
                    if c == '\u{1b}' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            // DCS, SOS, PM and APC end only at ST.
            Some('P' | 'X' | '^' | '_') => {
                while let Some(c) = chars.next() {
                    if c == '\n' {
                        break;
                    }
                    if c == '\u{1b}' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            // Other escapes: optional intermediate bytes, then one final byte.
            Some(c) if ('\u{20}'..='\u{2f}').contains(&c) => {
                for c in chars.by_ref() {
                    if !('\u{20}'..='\u{2f}').contains(&c) {
                        break;
                    }
                }
            }
            // A two-byte escape or a lone ESC at the end of the input.
            _ => {}
        }
    }
    out
}

/// Snapshot the UI reads each frame, refreshed only when the underlying state changes.
pub struct Cache {
    pub status: Status,
    pub logs: Vec<LogLine>,
    pub players: Vec<Player>,
    pub online_count: Option<u32>,
    pub online_count_at: Option<Instant>,
    pub refused: Vec<RefusedJoin>,
    pub whitelisted: Vec<String>,
    pub whitelist_add: Option<String>,
    pub crashed: bool,
    pub exit_note: Option<String>,
    pub started_at: Option<Instant>,
    pub started_unix_ms: Option<u64>,
    pub stopped_at: Option<Instant>,
    pub external: bool,
}

/// The exact argument list handed to Java. Pro mode can replace the whole
/// list; it is split into arguments, never passed to a shell. Forge/NeoForge
/// use the installer-generated args file instead of `-jar` in normal mode.
pub(crate) fn launch_arguments(
    cfg: &ServerConfig,
    java_major: Option<u32>,
) -> Result<Vec<String>, String> {
    if cfg.pro_mode && !cfg.pro_launch_override.trim().is_empty() {
        let args = crate::pro::split_arguments(&cfg.pro_launch_override)?;
        if args.is_empty() {
            return Err("The Pro launch command is empty.".to_string());
        }
        return Ok(args);
    }
    let mut args = vec![
        format!("-Xms{}M", cfg.memory_min_mb),
        format!("-Xmx{}M", cfg.memory_max_mb),
        "-Dfile.encoding=UTF-8".to_string(),
    ];
    if cfg.cpu_cores > 0 {
        let cores = cfg.cpu_cores.clamp(1, crate::limits::MAX_CPU_CORES);
        args.push(format!("-XX:ActiveProcessorCount={cores}"));
    }
    if minecraft::supports_native_access(java_major) {
        args.push(minecraft::NATIVE_ACCESS_FLAG.to_string());
    }
    if java_major.is_some_and(|major| major >= 24) {
        // Java 24+ warns about sun.misc.Unsafe memory access used by the
        // bundled Log4j. The flag allows the same access without the warning.
        args.push("--sun-misc-unsafe-memory-access=allow".to_string());
        // Forge and NeoForge load JNA and Netty in their own dynamic module
        // layer. Their module names cannot be listed in --enable-native-access
        // (the VM does not know them yet), so allow native access globally on
        // Java 24+, where this option exists. Older Java never printed it.
        args.push("--illegal-native-access=allow".to_string());
    }
    #[cfg(target_os = "android")]
    {
        // Android has no writable /tmp shared by every app; temp files go into
        // the server folder so Java's io and native libraries can use them.
        args.push(format!(
            "-Djava.io.tmpdir={}",
            cfg.dir.join(".crafthost-tmp").display()
        ));
        // Netty's BSD/macOS kqueue transport cannot load on Android. Disabling
        // native transport probing makes Netty use NIO without the failed
        // kqueue initialization stack trace in the server console.
        args.push("-Dio.netty.transport.noNative=true".to_string());
        // The Android OpenJDK build reports a version like 25.0.5-internal.
        // Paper, its forks and Spigot refuse such builds in Main.java even
        // though they run normally, unless this Paper switch skips the check.
        if matches!(
            cfg.software.as_str(),
            minecraft::SOFTWARE_PAPER
                | minecraft::SOFTWARE_SPIGOT
                | minecraft::SOFTWARE_BUKKIT
                | minecraft::SOFTWARE_PURPUR
                | minecraft::SOFTWARE_PUFFERFISH
                | minecraft::SOFTWARE_LEAF
                | minecraft::SOFTWARE_FOLIA
        ) {
            args.push("-DPaper.IgnoreJavaVersion=true".to_string());
        }
    }
    args.extend(cfg.jvm_args.split_whitespace().map(str::to_string));
    if cfg.launch_args.trim().is_empty() {
        args.push("-jar".to_string());
        args.push(cfg.jar.clone());
    } else {
        args.push(format!("@{}", cfg.launch_args));
    }
    args.extend(cfg.server_args.split_whitespace().map(str::to_string));
    Ok(args)
}

/// Builds the exact process command used for a start. The Java executable is
/// always a real path argument; nothing is assembled into a shell string.
pub(crate) fn launch_command(
    java: &str,
    cfg: &ServerConfig,
    java_major: Option<u32>,
) -> Result<std::process::Command, String> {
    if cfg.software == minecraft::SOFTWARE_PUMPKIN {
        let binary = cfg.dir.join(&cfg.jar);
        if !binary.is_file() {
            return Err(format!(
                "{} was not found in the server folder.",
                binary.display()
            ));
        }
        let mut cmd = std::process::Command::new(&binary);
        cmd.current_dir(&cfg.dir);
        return Ok(cmd);
    }
    let args = launch_arguments(cfg, java_major)?;
    #[cfg(target_os = "android")]
    {
        let _ = std::fs::create_dir_all(cfg.dir.join(".crafthost-tmp"));
    }
    let mut cmd = minecraft::command(java);
    cmd.args(args).current_dir(&cfg.dir);
    Ok(cmd)
}

fn quote_for_display(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_string();
    }
    if arg.chars().any(char::is_whitespace) || arg.contains('"') {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        arg.to_string()
    }
}

/// The display preview users see in Pro settings. This is only a display
/// string with approximate quoting; launching always uses the argument list
/// above and never a shell string.
pub fn command_preview(
    java: &str,
    cfg: &ServerConfig,
    java_major: Option<u32>,
) -> Result<String, String> {
    if cfg.software == minecraft::SOFTWARE_PUMPKIN {
        return Ok(quote_for_display(
            &cfg.dir.join(&cfg.jar).display().to_string(),
        ));
    }
    let args = launch_arguments(cfg, java_major)?;
    let mut text = quote_for_display(java);
    for arg in args {
        text.push(' ');
        text.push_str(&quote_for_display(&arg));
    }
    Ok(text)
}

/// The exact line written to the server log when a start begins. It uses the
/// same preview as the Pro settings and the command that is actually spawned,
/// so RAM and CPU limits are visible in the start line and in the log.
pub(crate) fn command_log_line(java: &str, cfg: &ServerConfig, java_major: Option<u32>) -> String {
    command_preview(java, cfg, java_major)
        .unwrap_or_else(|error| format!("Could not build the launch command: {error}"))
}

pub struct Runtime {
    pub shared: Arc<Shared>,
    cached_rev: u64,
    pub cache: Cache,
    /// One in-flight server-list ping for the Players tab. It runs off the UI
    /// thread so a slow or silent server cannot freeze a frame.
    player_probe: Option<PlayerProbe>,
    /// When the last probe started. This throttles the status ping to once per
    /// five seconds instead of one request per repaint.
    player_probe_at: Option<Instant>,
    /// Where this runtime writes the detached-process description. Tests use a
    /// scratch folder; production uses the app data folder's `server-state`.
    state_root: PathBuf,
    /// Path to the Crafthost executable used for the detached console bridge.
    /// CLI sessions set this so a later `crafthost stop` can send the normal
    /// `stop` command instead of killing the JVM. Tests and the desktop app
    /// leave it unset and keep the direct stdin writer.
    console_helper: Option<PathBuf>,
    /// Shared with cheap mirror handles. Only the last handle clears the shared
    /// process state on drop, so a node mirror never detaches the app's runtime.
    lifetime: Arc<()>,
}

struct PlayerProbe {
    receiver: Receiver<Option<u32>>,
    started: Instant,
    port: u16,
}

impl Drop for Runtime {
    fn drop(&mut self) {
        if Arc::strong_count(&self.lifetime) > 1 {
            return;
        }
        // Stop this runtime's watcher and waiter threads. A real JVM is NOT
        // killed: surviving an app close is the point of the state file.
        let mut g = self.shared.lock();
        g.generation = g.generation.wrapping_add(1);
        g.external = false;
        g.server_process = None;
    }
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            status: Status::Stopped,
            logs: Vec::new(),
            players: Vec::new(),
            online_count: None,
            online_count_at: None,
            refused: Vec::new(),
            whitelisted: Vec::new(),
            whitelist_add: None,
            crashed: false,
            exit_note: None,
            started_at: None,
            started_unix_ms: None,
            stopped_at: None,
            external: false,
        }
    }
}

impl Runtime {
    pub fn new(ctx: &egui::Context) -> Self {
        #[cfg(test)]
        let state_root =
            std::env::temp_dir().join(format!("crafthost-runtime-state-{}", std::process::id()));
        #[cfg(not(test))]
        let state_root = process_state::state_dir();
        Self::with_state_dir(ctx, state_root)
    }

    /// The app always uses the real data folder. Unit tests use a scratch
    /// folder so a fake launch never writes into the owner's profile.
    pub fn with_state_dir(ctx: &egui::Context, state_root: PathBuf) -> Self {
        let shared = Shared::new();
        shared.set_ctx(ctx);
        Self {
            shared,
            cached_rev: 0,
            cache: Cache::default(),
            player_probe: None,
            player_probe_at: None,
            state_root,
            console_helper: None,
            lifetime: Arc::new(()),
        }
    }

    pub fn set_console_helper(&mut self, helper: Option<PathBuf>) {
        self.console_helper = helper;
    }

    /// A second handle on the same process state, used by the local node so it
    /// can control processes the app still owns. Dropping the mirror leaves the
    /// app's runtime untouched.
    pub fn mirror(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            cached_rev: 0,
            cache: Cache::default(),
            player_probe: None,
            player_probe_at: None,
            state_root: self.state_root.clone(),
            console_helper: self.console_helper.clone(),
            lifetime: Arc::clone(&self.lifetime),
        }
    }

    pub fn refresh(&mut self) {
        self.expire_whitelist_add();
        let rev = self.shared.rev();
        if rev == self.cached_rev {
            return;
        }
        self.cached_rev = rev;
        let g = self.shared.lock();
        self.cache.status = g.status;
        self.cache.players = g.players.clone();
        self.cache.online_count = g.online_count;
        self.cache.online_count_at = g.online_count_at;
        self.cache.refused = g.refused.clone();
        self.cache.whitelisted = g.whitelisted.clone();
        self.cache.whitelist_add = g.whitelist_add.as_ref().map(|pending| pending.name.clone());
        self.cache.crashed = g.crashed;
        self.cache.exit_note = g.exit_note.clone();
        self.cache.started_at = g.started_at;
        self.cache.started_unix_ms = g.started_unix_ms;
        self.cache.stopped_at = g.stopped_at;
        self.cache.external = g.external;
        sync_cached_logs(&mut self.cache.logs, &g.logs);
    }

    /// Forces the next Players frame to ask the server again instead of
    /// waiting for the periodic probe.
    pub fn request_player_probe(&mut self) {
        self.player_probe = None;
        self.player_probe_at = None;
    }

    /// Polls or starts one Minecraft Server List Ping. The ping gives the
    /// server's own online count even when this runtime has no console stdin
    /// (a reattached server). A failed ping leaves the count unknown, never 0.
    pub fn probe_players(&mut self, port: u16) {
        if !self.cache.status.is_active() {
            self.player_probe = None;
            self.player_probe_at = None;
            return;
        }
        let probe_state = self.player_probe.as_ref().map(|probe| {
            if probe.port != port {
                None
            } else {
                Some((probe.receiver.try_recv(), probe.started.elapsed()))
            }
        });
        match probe_state {
            Some(None) => self.player_probe = None,
            Some(Some((Ok(count), _))) => {
                self.player_probe = None;
                self.set_online_count(count);
            }
            Some(Some((Err(TryRecvError::Empty), elapsed))) => {
                if elapsed < Duration::from_secs(5) {
                    return;
                }
                self.player_probe = None;
            }
            Some(Some((Err(TryRecvError::Disconnected), _))) => {
                self.player_probe = None;
                self.set_online_count(None);
            }
            None => {}
        }
        if self.cache.status != Status::Running {
            return;
        }
        if self
            .player_probe_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(5))
        {
            return;
        }
        self.player_probe_at = Some(Instant::now());
        let (tx, rx) = mpsc::channel();
        let address = format!("127.0.0.1:{port}");
        std::thread::spawn(move || {
            let count = crate::status::check(&address)
                .ok()
                .and_then(|status| status.players_online);
            let _ = tx.send(count);
        });
        self.player_probe = Some(PlayerProbe {
            receiver: rx,
            started: Instant::now(),
            port,
        });
    }

    fn set_online_count(&mut self, count: Option<u32>) {
        {
            let mut g = self.shared.lock();
            g.online_count = count;
            g.online_count_at = count.map(|_| Instant::now());
        }
        self.shared.bump();
        self.refresh();
    }

    pub fn status(&self) -> Status {
        self.cache.status
    }

    /// Sequence of the newest log line, including lines that already fell out
    /// of the visible cache. Zero means no log line exists yet.
    pub fn last_log_seq(&self) -> u64 {
        let g = self.shared.lock();
        g.next_log_seq.saturating_sub(1)
    }

    /// Starts a command-scoped capture at the current log position. The caller
    /// gets the capture id and the sequence before the command echo; every later
    /// line is retained for this command until `end_capture`, regardless of the
    /// ordinary 6,000-line buffer.
    pub fn begin_capture(&self) -> (u64, u64) {
        let mut g = self.shared.lock();
        let id = g.next_capture_id;
        g.next_capture_id = g.next_capture_id.wrapping_add(1);
        let after_seq = g.next_log_seq.saturating_sub(1);
        g.captures.insert(id, Vec::new());
        (id, after_seq)
    }

    pub fn end_capture(&self, id: u64) {
        self.shared.lock().captures.remove(&id);
    }

    /// Scans one command's retained lines. This is the result path used by the
    /// app, so console churn cannot evict a reply before it is read.
    pub fn scan_capture<T>(
        &self,
        id: u64,
        after_seq: u64,
        scan: impl FnMut(&LogLine) -> Option<T>,
    ) -> Option<T> {
        let g = self.shared.lock();
        g.captures
            .get(&id)?
            .iter()
            .filter(|line| line.seq > after_seq)
            .find_map(scan)
    }

    /// Fallback for manually restored command state that has no capture id.
    /// Real sends always use a capture.
    pub fn scan_since<T>(
        &self,
        after_seq: u64,
        scan: impl FnMut(&LogLine) -> Option<T>,
    ) -> Option<T> {
        let g = self.shared.lock();
        g.logs
            .iter()
            .filter(|line| line.seq > after_seq)
            .find_map(scan)
    }

    pub fn command_rejected_in_capture(&self, id: u64, command: &str) -> bool {
        let g = self.shared.lock();
        let Some(lines) = g.captures.get(&id) else {
            return false;
        };
        command_rejected_in(lines.iter(), command)
    }

    /// Fallback for manually restored command state that has no capture id.
    pub fn command_rejected_since(&self, after_seq: u64, command: &str) -> bool {
        let g = self.shared.lock();
        command_rejected_in(g.logs.iter().filter(|line| line.seq > after_seq), command)
    }

    /// Authoritative status, without waiting for the next frame's cache refresh.
    pub fn live_status(&self) -> Status {
        self.shared.lock().status
    }

    /// OS id of the server process, if one is attached or reattached.
    pub fn pid(&self) -> Option<u32> {
        let g = self.shared.lock();
        g.child
            .as_ref()
            .map(Child::id)
            .or_else(|| g.server_process.as_ref().map(|state| state.pid))
    }

    /// True when this runtime adopted a process started by an earlier app
    /// session. Such a server has no stdin, so console input is unavailable
    /// until it is restarted from Crafthost.
    pub fn is_reattached(&self) -> bool {
        self.shared.lock().external
    }

    pub fn can_accept_commands(&self) -> bool {
        let g = self.shared.lock();
        g.stdin.is_some() || (g.remote && g.status.is_active())
    }

    /// Marks a runtime as a display mirror for a server on a remote node.
    pub fn set_remote(&mut self, remote: bool) {
        let mut g = self.shared.lock();
        if g.remote != remote {
            g.remote = remote;
            drop(g);
            self.shared.bump();
        }
    }

    pub fn is_remote(&self) -> bool {
        self.shared.lock().remote
    }

    /// Applies the status reported by a remote node without changing the local
    /// display log or player list.
    pub fn apply_remote_status(&mut self, status: Status) {
        let mut g = self.shared.lock();
        g.remote = true;
        g.status = status;
        g.crashed = status == Status::StoppedUnexpectedly;
        if status == Status::StoppedUnexpectedly {
            g.exit_note =
                Some("the remote node reported that the server stopped unexpectedly".to_string());
        } else if !status.is_active() {
            g.exit_note = None;
            g.child = None;
            g.stdin = None;
            g.server_process = None;
            g.external = false;
        }
        drop(g);
        self.shared.bump();
        self.refresh();
    }

    /// Applies console lines from a remote node. A reset frame replaces the
    /// local mirror first, so a node restart or a skipped tail starts clean.
    pub fn apply_remote_console(&mut self, lines: &[crate::node::ConsoleLine], reset: bool) {
        if reset {
            let mut g = self.shared.lock();
            g.remote = true;
            g.logs.clear();
            g.players.clear();
            g.online_count = None;
            g.online_count_at = None;
            drop(g);
        }
        {
            let mut g = self.shared.lock();
            g.remote = true;
        }
        for line in lines {
            self.shared.ingest(&line.text);
        }
        self.shared.bump();
        self.refresh();
    }

    /// Replaces the mirrored player list with the list from the node.
    pub fn apply_remote_players(&mut self, players: Vec<Player>, online_count: Option<u32>) {
        let mut g = self.shared.lock();
        g.remote = true;
        g.players = players;
        if let Some(count) = online_count {
            g.online_count = Some(count);
        } else {
            g.online_count = Some(g.players.len() as u32);
        }
        g.online_count_at = Some(Instant::now());
        drop(g);
        self.shared.bump();
        self.refresh();
    }

    /// Config the current/last process was launched with (not the current draft).
    pub fn started_with(&self) -> Option<ServerConfig> {
        self.shared.lock().started_with.clone()
    }

    pub fn uptime_secs(&self) -> Option<u64> {
        if !self.cache.status.is_active() {
            return None;
        }
        if let Some(started) = self.cache.started_unix_ms {
            return Some(
                process_state::unix_ms()
                    .saturating_sub(started)
                    .checked_div(1000)
                    .unwrap_or(0),
            );
        }
        self.cache.started_at.map(|t| t.elapsed().as_secs())
    }

    pub fn start(
        &self,
        cfg: &ServerConfig,
        java: &str,
        java_major: Option<u32>,
        port: u16,
    ) -> Result<(), String> {
        {
            let g = self.shared.lock();
            if g.status.is_active() {
                return Err("This server is already running.".to_string());
            }
        }

        crate::pro::preflight(cfg)?;
        if !cfg.has_launch_target() {
            return Err(format!(
                "{} was not found in the server folder.",
                if cfg.launch_args.trim().is_empty() {
                    cfg.jar_path().display().to_string()
                } else {
                    cfg.dir.join(&cfg.launch_args).display().to_string()
                }
            ));
        }

        if cfg.software == minecraft::SOFTWARE_PUMPKIN {
            let _ = std::fs::create_dir_all(cfg.dir.join("logs"));
        }
        let mut cmd = launch_command(java, cfg, java_major)?;
        let control = process_state::control_dir_in(&self.state_root, &cfg.id);
        let helper = self.console_helper.clone();
        let mut child;
        let pid;
        if let Some(helper_path) = &helper {
            let _ = std::fs::remove_dir_all(&control);
            if let Err(error) = std::fs::create_dir_all(&control) {
                return Err(format!(
                    "Could not create the server console channel ({}): {error}",
                    control.display()
                ));
            }
            let launch = process_state::ConsoleLaunch {
                program: cmd.get_program().to_string_lossy().into_owned(),
                args: cmd
                    .get_args()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect(),
                cwd: cmd.get_current_dir().map(|dir| dir.to_path_buf()),
            };
            if let Err(error) =
                process_state::write_console_launch_in(&self.state_root, &cfg.id, &launch)
            {
                process_state::remove_control_in(&self.state_root, &cfg.id);
                return Err(format!("Could not prepare the server launch ({error})."));
            }
            child = match spawn_console_helper(helper_path, &control) {
                Ok(child) => child,
                Err(error) => {
                    process_state::remove_control_in(&self.state_root, &cfg.id);
                    return Err(format!("Could not start the server console host: {error}"));
                }
            };
            match wait_for_hosted_pid(&control, &mut child) {
                Ok(hosted_pid) => pid = hosted_pid,
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    process_state::remove_control_in(&self.state_root, &cfg.id);
                    return Err(error);
                }
            }
        } else {
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let program = if cfg.software == minecraft::SOFTWARE_PUMPKIN {
                cfg.jar.as_str()
            } else {
                java
            };
            child = cmd
                .spawn()
                .map_err(|e| format!("Could not launch server ({program}): {e}"))?;
            pid = child.id();
        }

        // A bare PID is not an identity: Windows reuses PIDs. Record the exact
        // process creation time before the JVM can outlive this app. A process
        // that already exited (for example a bad command) needs no reattach
        // file; its waiter reports the exit.
        let mut start_time = None;
        for _ in 0..20 {
            if let Some(time) = process_state::process_start_time(pid) {
                start_time = Some(time);
                break;
            }
            if child.try_wait().ok().flatten().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let state = start_time.map(|start_time| {
            ServerProcessState::new(
                &cfg.id,
                &cfg.name,
                &cfg.dir,
                &cfg.jar_path(),
                pid,
                start_time,
                port,
                cfg.memory_min_mb,
                cfg.memory_max_mb,
            )
        });
        if let Some(state) = &state {
            if let Err(error) = process_state::write_in(&self.state_root, state) {
                if helper.is_some() {
                    let _ = process_state::terminate(state);
                } else {
                    let _ = child.kill();
                }
                let _ = child.wait();
                process_state::remove_control_in(&self.state_root, &cfg.id);
                return Err(format!(
                    "Could not save the server state ({error}). The server was stopped."
                ));
            }
        }

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let console_writer: Option<Box<dyn Write + Send>> = if helper.is_some() {
            Some(Box::new(process_state::ControlWriter::new(
                self.state_root.clone(),
                &cfg.id,
            )))
        } else {
            child
                .stdin
                .take()
                .map(|stdin| Box::new(stdin) as Box<dyn Write + Send>)
        };

        let generation;
        {
            let mut g = self.shared.lock();
            g.stdin = console_writer;
            g.child = Some(child);
            g.server_process = state;
            g.external = false;
            g.status = Status::Starting;
            g.crashed = false;
            g.user_stopped = false;
            g.exit_note = None;
            g.started_at = Some(Instant::now());
            g.started_unix_ms = Some(process_state::unix_ms());
            g.stopped_at = None;
            g.started_with = Some(cfg.clone());
            g.generation = g.generation.wrapping_add(1);
            generation = g.generation;
            g.players.clear();
            g.online_count = None;
            g.online_count_at = None;
            // The whitelist file is the server's own source of truth. Read it
            // on every launch so a player added while stopped is not offered
            // for whitelisting again. A malformed file keeps the known list.
            if let Some(names) = minecraft::whitelist_names(&cfg.dir) {
                g.whitelisted = names;
                retain_unwhitelisted(&mut g);
            }
            // A request from the previous process cannot be answered now.
            g.whitelist_add = None;
            g.outstanding_whitelist_adds.clear();
            // A new process replaces latest.log. Output left from the previous
            // run must not anchor the new run's file tail.
            for line in g.logs.iter_mut() {
                line.history = true;
            }
            let cmd_line = command_log_line(java, cfg, java_major);
            push_line(
                &mut g,
                LogLine {
                    text: cmd_line,
                    kind: LogKind::System,
                    seq: 0,
                    history: false,
                },
            );
        }
        self.shared.bump();
        self.shared
            .push(LogKind::System, format!("Launching \"{}\" ...", cfg.name));
        let state_root = self.state_root.clone();

        if let Some(stdout) = stdout {
            let shared = self.shared.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    shared.ingest(&line);
                }
            });
        }
        if let Some(stderr) = stderr {
            let shared = self.shared.clone();
            std::thread::spawn(move || {
                let mut suppress_report = false;
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    let text = strip_ansi(&line);
                    if suppress_report {
                        if text.trim().is_empty() || is_benign_stack_continuation(&text) {
                            continue;
                        }
                        suppress_report = false;
                    }
                    // Raw JVM/JLine startup warnings and hardware-report
                    // failures are not server errors. Real error lines stay.
                    if is_benign_hardware_report_warning(&text) {
                        suppress_report = true;
                        continue;
                    }
                    if is_benign_raw_warning(&text) {
                        continue;
                    }
                    shared.push(LogKind::Error, text);
                }
            });
        }

        let shared = self.shared.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(250));
            let mut g = shared.lock();
            if g.generation != generation {
                break;
            }
            let Some(child) = g.child.as_mut() else {
                break;
            };
            match child.try_wait() {
                Ok(Some(status)) => {
                    g.child = None;
                    g.stdin = None;
                    g.external = false;
                    g.started_unix_ms = None;
                    if let Some(saved) = g.server_process.take() {
                        // The app saw this exit, clean or not, so it owns the
                        // report now. A file left for the next start would
                        // repeat the same news.
                        process_state::remove_in(&state_root, &saved.id);
                        process_state::remove_control_in(&state_root, &saved.id);
                    }
                    g.stopped_at = Some(Instant::now());
                    g.players.clear();
                    g.online_count = None;
                    g.online_count_at = None;
                    g.whitelist_add = None;
                    g.outstanding_whitelist_adds.clear();
                    let crashed = !g.user_stopped && !status.success();
                    g.crashed = crashed;
                    if crashed {
                        g.status = Status::StoppedUnexpectedly;
                    } else {
                        g.status = Status::Stopped;
                    }
                    g.exit_note = Some(match status.code() {
                        Some(code) => format!("process exited with code {code}"),
                        None => "process was terminated".to_string(),
                    });
                    let (text, kind) = if crashed {
                        (
                            format!(
                                "Server stopped unexpectedly ({}).",
                                g.exit_note.clone().unwrap_or_default()
                            ),
                            LogKind::Error,
                        )
                    } else {
                        ("Server stopped.".to_string(), LogKind::System)
                    };
                    push_line(
                        &mut g,
                        LogLine {
                            text,
                            kind,
                            seq: 0,
                            history: false,
                        },
                    );
                    drop(g);
                    shared.bump();
                    break;
                }
                Ok(None) => {}
                Err(_) => {
                    g.child = None;
                    g.stdin = None;
                    g.external = false;
                    g.started_unix_ms = None;
                    if let Some(saved) = g.server_process.take() {
                        process_state::remove_in(&state_root, &saved.id);
                        process_state::remove_control_in(&state_root, &saved.id);
                    }
                    g.status = Status::Stopped;
                    g.outstanding_whitelist_adds.clear();
                    drop(g);
                    shared.bump();
                    break;
                }
            }
        });

        Ok(())
    }

    /// Returns whether the command reached a live server's stdin. The typed
    /// text is written unchanged; only the display echo drops a leading slash.
    pub fn send(&self, command: &str) -> bool {
        if command.trim().is_empty() {
            return false;
        }
        self.write_command(command).0
    }

    /// Writes the exact typed text and appends its display echo. The returned
    /// sequence is the echo's position, so a waiter can ignore older output.
    fn write_command(&self, command: &str) -> (bool, u64) {
        self.write_command_inner(command, false)
    }

    /// `keep_whitelist_add` is true only for the add command itself. Every
    /// other console command starts a new reply window, so a later line can
    /// never be mistaken for the answer to an older whitelist request.
    fn write_command_inner(&self, command: &str, keep_whitelist_add: bool) -> (bool, u64) {
        let mut g = self.shared.lock();
        let delivered = if let Some(stdin) = g.stdin.as_mut() {
            writeln!(stdin, "{command}").is_ok() && stdin.flush().is_ok()
        } else {
            false
        };
        let echo_seq = g.next_log_seq;
        push_line(
            &mut g,
            LogLine {
                text: format!("> {}", command.trim().trim_start_matches('/')),
                kind: LogKind::Command,
                seq: 0,
                history: false,
            },
        );
        if delivered {
            // Only a command the server actually received can own the reply
            // window. A failed write must leave an older request pending.
            if !keep_whitelist_add {
                cancel_pending_whitelist_add(
                    &mut g,
                    "Another console command was sent before the server answered the whitelist add.",
                );
            }
            note_whitelist_add_command(&mut g, command);
        }
        drop(g);
        self.shared.bump();
        if !delivered {
            self.shared
                .push(LogKind::Warn, "No running server accepted that command.");
        }
        (delivered, echo_seq)
    }

    /// Sends `whitelist on/off` and waits for the server's reply. Returns
    /// `Some(true)` when the server confirmed it, `Some(false)` when it did
    /// not answer before the deadline, and `None` when stdin was unavailable.
    /// The caller writes server.properties only after a confirmation, because
    /// the command itself replaces the file from the JVM's in-memory copy.
    pub fn send_whitelist_and_wait(&self, command: &str) -> Option<bool> {
        let (capture, _) = self.begin_capture();
        let (delivered, echo_seq) = self.write_command(command);
        let confirmed = delivered && {
            let deadline = Instant::now() + WHITELIST_REPLY_TIMEOUT;
            loop {
                let answered = self
                    .scan_capture(capture, echo_seq, |line| {
                        (line.kind != LogKind::Command && whitelist_reply(&line.text)).then_some(())
                    })
                    .is_some();
                if answered {
                    break true;
                }
                if Instant::now() >= deadline || !self.shared.lock().status.is_active() {
                    break false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        self.end_capture(capture);
        delivered.then_some(confirmed)
    }

    /// Takes the latest rejected whitelist add once, so the UI can show a
    /// toast even when the name has no refused-join row.
    pub fn take_whitelist_error(&self) -> Option<String> {
        self.shared.lock().whitelist_error.take()
    }

    /// Seeds the session view of the whitelist from the server's own
    /// `whitelist.json` (read by the caller). Refused rows stay because they
    /// are live server evidence; use `confirm_whitelisted` after a successful
    /// reload or add reply to move a player out of the refused list.
    pub fn observe_whitelist(&self, names: Vec<String>) {
        let mut g = self.shared.lock();
        let changed = g.whitelisted != names;
        g.whitelisted = names;
        drop(g);
        // Seeding at app startup must not wake an otherwise idle window.
        if changed {
            self.shared.bump();
        }
    }

    /// Marks one player as confirmed on the running server's whitelist and
    /// removes its refused row. Used after an offline add reload is delivered.
    pub fn confirm_whitelisted(&self, name: &str) {
        let mut g = self.shared.lock();
        settle_whitelist_add(&mut g, name);
        drop(g);
        self.shared.bump();
    }

    /// Takes the newest refused-join name once, for a one-time toast.
    pub fn take_refused_notice(&self) -> Option<String> {
        self.shared.lock().refused_notice.take()
    }

    /// Asks the live server to whitelist one player. The command goes through
    /// the same console writer as `send`; the server's own reply, read by
    /// `ingest`, decides whether the refused row moves to the whitelist list
    /// or keeps the real rejection text. No file is edited directly and the
    /// whitelist-enabled property is never touched.
    pub fn request_whitelist_add(&self, name: &str) -> Result<(), String> {
        let name = name.trim();
        if !targetable_player_name(name) {
            return Err("That name cannot be sent as one player command.".to_string());
        }
        let mut g = self.shared.lock();
        if g.status != Status::Running {
            return Err("Start the server before changing players.".to_string());
        }
        if g.whitelist_add.is_some() {
            return Err("Wait for the previous whitelist add to finish.".to_string());
        }
        // Already on the list with no live refusal: no command is needed.
        // If the server refused this name, the list is stale and the command
        // must still go out so the running server can accept the player.
        let has_refused_row = g
            .refused
            .iter()
            .any(|entry| entry.name.eq_ignore_ascii_case(name));
        if !has_refused_row && g.whitelisted.iter().any(|existing| existing == name) {
            drop(g);
            self.shared.bump();
            return Ok(());
        }
        if let Some(entry) = g
            .refused
            .iter_mut()
            .find(|entry| entry.name.eq_ignore_ascii_case(name))
        {
            entry.error = None;
        }
        g.whitelist_add = Some(PendingWhitelistAdd {
            name: name.to_string(),
            since: Instant::now(),
        });
        drop(g);
        if !self
            .write_command_inner(&format!("whitelist add {name}"), true)
            .0
        {
            let mut g = self.shared.lock();
            if g.whitelist_add
                .as_ref()
                .is_some_and(|pending| pending.name.eq_ignore_ascii_case(name))
            {
                g.whitelist_add = None;
            }
            let has_refused_row = g
                .refused
                .iter()
                .any(|entry| entry.name.eq_ignore_ascii_case(name));
            if let Some(entry) = g
                .refused
                .iter_mut()
                .find(|entry| entry.name.eq_ignore_ascii_case(name))
            {
                entry.error = Some("No running server accepted that command.".to_string());
            }
            if !has_refused_row {
                g.whitelist_error = Some("No running server accepted that command.".to_string());
            }
            drop(g);
            self.shared.bump();
            return Err("No running server accepted that command.".to_string());
        }
        self.shared.bump();
        Ok(())
    }

    /// A server that never answers must not leave the row stuck on "Adding".
    /// The runtime owns this deadline, so a repaint or tab switch cannot lose
    /// it and no frame blocks while waiting.
    fn expire_whitelist_add(&self) {
        let expired = {
            let g = self.shared.lock();
            g.whitelist_add
                .as_ref()
                .filter(|pending| pending.since.elapsed() >= WHITELIST_ADD_TIMEOUT)
                .map(|pending| pending.name.clone())
        };
        let Some(name) = expired else {
            return;
        };
        let mut g = self.shared.lock();
        if !g
            .whitelist_add
            .as_ref()
            .is_some_and(|pending| pending.name.eq_ignore_ascii_case(&name))
        {
            return;
        }
        g.whitelist_add = None;
        remove_outstanding_whitelist_add(&mut g, &name);
        let has_refused_row = g
            .refused
            .iter()
            .any(|entry| entry.name.eq_ignore_ascii_case(&name));
        if let Some(entry) = g
            .refused
            .iter_mut()
            .find(|entry| entry.name.eq_ignore_ascii_case(&name))
        {
            entry.error =
                Some("The server did not answer the whitelist add. Check the console.".to_string());
        }
        if !has_refused_row {
            g.whitelist_error =
                Some("The server did not answer the whitelist add. Check the console.".to_string());
        }
        drop(g);
        self.shared.bump();
    }

    pub fn stop(&self) -> StopOutcome {
        let mut g = self.shared.lock();
        // This check is deliberately under the same lock as the write and
        // transition. A server that stopped after the caller's earlier status
        // check is reported as NotRunning, never as an accepted stop.
        if !g.status.is_active() {
            return StopOutcome::NotRunning;
        }
        // BungeeCord shuts down with `end`, not the Bukkit/Vanilla `stop`.
        let stop_command = if g
            .started_with
            .as_ref()
            .is_some_and(|cfg| cfg.software == minecraft::SOFTWARE_BUNGEECORD)
        {
            "end"
        } else {
            "stop"
        };
        if let Some(state) = g.server_process.clone().filter(|_| g.external) {
            let control = process_state::control_dir_in(&self.state_root, &state.id);
            if control.is_dir() {
                if let Err(error) = process_state::send_control_command_in(
                    &self.state_root,
                    &state.id,
                    stop_command,
                ) {
                    drop(g);
                    self.shared.bump();
                    return StopOutcome::Failed(format!(
                        "could not send stop to the reattached server: {error}"
                    ));
                }
                g.user_stopped = true;
                cancel_pending_whitelist_add(
                    &mut g,
                    "The server is stopping before answering the whitelist add.",
                );
                g.outstanding_whitelist_adds.clear();
                g.status = Status::Stopping;
                push_line(
                    &mut g,
                    LogLine {
                        text: format!("Sending {stop_command} command ..."),
                        kind: LogKind::System,
                        seq: 0,
                        history: false,
                    },
                );
                drop(g);
                self.shared.bump();
                return StopOutcome::Sent;
            }
            // A server started before the console bridge existed has no
            // command channel; keep the old stop path for that case.
            g.user_stopped = true;
            drop(g);
            let stopped = process_state::terminate(&state);
            let mut g = self.shared.lock();
            if !stopped {
                g.user_stopped = false;
                g.status = Status::Running;
                drop(g);
                self.shared.bump();
                return StopOutcome::Failed(
                    "could not stop the reattached server process; it is still running".to_string(),
                );
            }
            // The watcher must not report this intentional stop as a crash.
            g.generation = g.generation.wrapping_add(1);
            g.external = false;
            g.server_process = None;
            g.stdin = None;
            g.started_unix_ms = None;
            g.status = Status::Stopped;
            g.crashed = false;
            g.stopped_at = Some(Instant::now());
            g.exit_note = Some("the server was stopped from Crafthost".to_string());
            g.players.clear();
            g.online_count = None;
            g.online_count_at = None;
            g.whitelist_add = None;
            g.outstanding_whitelist_adds.clear();
            process_state::remove_in(&self.state_root, &state.id);
            process_state::remove_control_in(&self.state_root, &state.id);
            push_line(
                &mut g,
                LogLine {
                    text: "Server process stopped.".to_string(),
                    kind: LogKind::System,
                    seq: 0,
                    history: false,
                },
            );
            drop(g);
            self.shared.bump();
            return StopOutcome::Sent;
        }
        g.user_stopped = true;
        // Write the real graceful-stop command even when a test has no child
        // process behind the stdin recorder. Production normally has a child
        // here; a simulated/headless runtime still gets the protocol bytes.
        let write = if let Some(stdin) = g.stdin.as_mut() {
            writeln!(stdin, "{stop_command}")
                .and_then(|_| stdin.flush())
                .map_err(|error| format!("could not send stop to the server console: {error}"))
        } else if g.child.is_none() {
            // Synthetic/headless state with nothing to signal; transition below.
            Ok(())
        } else {
            Err("could not send stop: the server console is unavailable".to_string())
        };
        if let Err(error) = write {
            g.user_stopped = false;
            drop(g);
            self.shared.bump();
            return StopOutcome::Failed(error);
        }
        // Only a stop that was actually delivered closes the reply window.
        cancel_pending_whitelist_add(
            &mut g,
            "The server is stopping before answering the whitelist add.",
        );
        g.outstanding_whitelist_adds.clear();
        if g.child.is_none() {
            // Nothing to signal: do not get stuck in "Stopping".
            g.status = Status::Stopped;
            g.stopped_at = Some(Instant::now());
            g.whitelist_add = None;
            drop(g);
            self.shared.bump();
            return StopOutcome::Sent;
        }
        g.status = Status::Stopping;
        push_line(
            &mut g,
            LogLine {
                text: format!("Sending {stop_command} command ..."),
                kind: LogKind::System,
                seq: 0,
                history: false,
            },
        );
        drop(g);
        self.shared.bump();
        StopOutcome::Sent
    }

    /// Kills the process and waits for it: the panel is back in the stopped
    /// state immediately and no child survives this call.
    pub fn kill(&self) {
        let mut g = self.shared.lock();
        if let Some(state) = g.server_process.clone().filter(|_| g.external) {
            g.user_stopped = true;
            drop(g);
            let stopped = process_state::terminate(&state);
            let mut g = self.shared.lock();
            if !stopped {
                g.user_stopped = false;
                drop(g);
                self.shared
                    .push(LogKind::Error, "Could not stop the server process.");
                return;
            }
            g.generation = g.generation.wrapping_add(1);
            g.external = false;
            g.server_process = None;
            g.stdin = None;
            g.started_unix_ms = None;
            g.status = Status::Stopped;
            g.crashed = false;
            g.stopped_at = Some(Instant::now());
            g.exit_note = Some("the server was killed from Crafthost".to_string());
            g.players.clear();
            g.online_count = None;
            g.online_count_at = None;
            g.whitelist_add = None;
            g.outstanding_whitelist_adds.clear();
            process_state::remove_in(&self.state_root, &state.id);
            process_state::remove_control_in(&self.state_root, &state.id);
            push_line(
                &mut g,
                LogLine {
                    text: "Process killed.".to_string(),
                    kind: LogKind::Warn,
                    seq: 0,
                    history: false,
                },
            );
            drop(g);
            self.shared.bump();
            return;
        }
        g.user_stopped = true;
        // The waiter for this child must not mistake a later launch for its own.
        g.generation = g.generation.wrapping_add(1);
        // The waiter will not run for this generation, so this path owns the
        // state file it would otherwise remove.
        if let Some(saved) = g.server_process.take() {
            if self.console_helper.is_some() {
                // The child handle belongs to the console host; the JVM is the
                // recorded server PID and must be stopped with it.
                let _ = process_state::terminate(&saved);
            }
            process_state::remove_in(&self.state_root, &saved.id);
            process_state::remove_control_in(&self.state_root, &saved.id);
        }
        if let Some(mut child) = g.child.take() {
            self.shared.kills.fetch_add(1, Ordering::SeqCst);
            g.stdin = None;
            let _ = child.kill();
            let _ = child.wait();
            g.status = Status::Stopped;
            g.stopped_at = Some(Instant::now());
            g.players.clear();
            g.online_count = None;
            g.online_count_at = None;
            g.whitelist_add = None;
            g.outstanding_whitelist_adds.clear();
            push_line(
                &mut g,
                LogLine {
                    text: "Process killed.".to_string(),
                    kind: LogKind::Warn,
                    seq: 0,
                    history: false,
                },
            );
        } else if g.status.is_active() {
            g.status = Status::Stopped;
            g.stopped_at = Some(Instant::now());
        }
        // No process may leave a stale player list behind.
        g.players.clear();
        g.online_count = None;
        g.online_count_at = None;
        g.whitelist_add = None;
        g.outstanding_whitelist_adds.clear();
        drop(g);
        self.shared.bump();
    }

    /// Adopts a process that is still running after Crafthost closed. The
    /// caller has already checked the PID and start time. The last log lines
    /// come back and new lines are followed from the file. Stop sends `stop`
    /// through the console spool when the CLI host created one, so the server
    /// saves and exits normally; older sessions without a channel fall back to
    /// terminating the recorded PID.
    pub fn reattach(&mut self, cfg: &ServerConfig, state: &ServerProcessState) {
        let generation;
        {
            let mut g = self.shared.lock();
            g.status = Status::Running;
            g.crashed = false;
            g.user_stopped = false;
            g.exit_note = None;
            g.started_at = None;
            g.started_unix_ms = Some(state.started_unix_ms);
            g.stopped_at = None;
            g.started_with = Some(cfg.clone());
            g.external = true;
            g.server_process = Some(state.clone());
            g.generation = g.generation.wrapping_add(1);
            generation = g.generation;
            g.players.clear();
            g.online_count = None;
            g.online_count_at = None;
            g.whitelist_add = None;
            g.outstanding_whitelist_adds.clear();
            if let Some(names) = minecraft::whitelist_names(&cfg.dir) {
                g.whitelisted = names;
            }
        }
        self.shared.push(
            LogKind::System,
            format!(
                "Reattached to {} (PID {}) from an earlier Crafthost session.",
                cfg.name, state.pid
            ),
        );
        match read_log_tail(&state.log_path, 400, true) {
            Ok(lines) => self.import_log("latest.log before reattach", &lines),
            Err(_) => self.shared.push(
                LogKind::Warn,
                "The reattached server has no readable latest.log yet.",
            ),
        }
        if let Some(address) = &state.tunnel {
            self.shared.push(
                LogKind::System,
                format!(
                    "Last known public address: {address} (the relay is not running until it is started again)."
                ),
            );
        }
        self.shared.push(
            LogKind::System,
            "Console input is unavailable for a reattached server. Stop and start it from Crafthost to type commands.",
        );
        spawn_external_watcher(
            self.shared.clone(),
            state.clone(),
            generation,
            self.state_root.clone(),
        );
        self.refresh();
    }

    /// A saved process that is gone. Its last log lines are loaded and the
    /// status says plainly that it did not stop normally.
    pub fn recover_stopped(
        &mut self,
        cfg: &ServerConfig,
        state: &ServerProcessState,
        reason: &str,
    ) {
        let lines = read_log_tail(&state.log_path, 60, false).unwrap_or_default();
        {
            let mut g = self.shared.lock();
            g.status = Status::StoppedUnexpectedly;
            g.crashed = true;
            g.user_stopped = false;
            g.exit_note = Some(reason.to_string());
            g.started_at = None;
            g.started_unix_ms = None;
            g.stopped_at = Some(Instant::now());
            g.started_with = Some(cfg.clone());
            g.external = false;
            g.server_process = None;
            g.players.clear();
            g.online_count = None;
            g.online_count_at = None;
            g.whitelist_add = None;
            g.outstanding_whitelist_adds.clear();
            push_line(
                &mut g,
                LogLine {
                    text: format!(
                        "{} stopped unexpectedly while Crafthost was closed: {reason}.",
                        cfg.name
                    ),
                    kind: LogKind::Error,
                    seq: 0,
                    history: false,
                },
            );
        }
        self.shared.bump();
        if !lines.is_empty() {
            self.import_log("last lines before the app restarted", &lines);
        }
        self.refresh();
    }

    /// Keeps the saved tunnel address current without making it a reason to
    /// rewrite the state on every frame.
    pub fn note_tunnel_address(&self, address: Option<String>) {
        let Some(address) = address else {
            return;
        };
        let mut g = self.shared.lock();
        let Some(state) = g.server_process.as_mut() else {
            return;
        };
        if state.tunnel.as_deref() == Some(address.as_str()) {
            return;
        }
        state.tunnel = Some(address);
        let saved = state.clone();
        drop(g);
        let _ = process_state::write_in(&self.state_root, &saved);
    }

    pub fn clear_logs(&self) {
        let mut g = self.shared.lock();
        g.logs.clear();
        drop(g);
        self.shared.bump();
    }

    /// Appends history read from the server's own log file. The system header
    /// separates it from live output, and the import is read-only: it neither
    /// changes the runtime status nor replays old join/leave events.
    pub fn import_log(&self, source: &str, lines: &[String]) {
        let lines = filter_benign_log_noise(lines.to_vec());
        if lines.is_empty() {
            return;
        }
        let mut g = self.shared.lock();
        push_history_line(
            &mut g,
            LogLine {
                text: format!(
                    "--- {}: {} line{} ---",
                    source,
                    lines.len(),
                    if lines.len() == 1 { "" } else { "s" }
                ),
                kind: LogKind::System,
                seq: 0,
                history: false,
            },
        );
        for text in lines {
            push_history_line(
                &mut g,
                LogLine {
                    kind: classify(&text),
                    text,
                    seq: 0,
                    history: false,
                },
            );
        }
        drop(g);
        self.shared.bump();
    }

    pub fn forget_crash(&self) {
        let mut g = self.shared.lock();
        g.crashed = false;
        drop(g);
        self.shared.bump();
    }
}

#[cfg(test)]
mod log_tests {
    use super::*;

    #[test]
    fn log_tail_returns_only_the_requested_recent_lines() {
        let dir =
            std::env::temp_dir().join(format!("crafthost-log-tail-main-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("latest.log");
        let body: String = (0..1_200).map(|i| format!("line {i}\n")).collect();
        std::fs::write(&path, body).unwrap();

        let lines = read_log_tail(&path, 100, false).unwrap();
        assert_eq!(lines.len(), 100);
        assert_eq!(lines.first().map(String::as_str), Some("line 1100"));
        assert_eq!(lines.last().map(String::as_str), Some("line 1199"));
        assert!(
            read_log_tail(&path, 0, false).unwrap().is_empty(),
            "a zero line limit must import nothing"
        );
        assert_eq!(
            read_log_tail(&path, 5_000, false).unwrap().len(),
            1_200,
            "asking for more lines than the file has returns the whole log"
        );

        std::fs::write(&path, "").unwrap();
        assert!(read_log_tail(&path, 10, false).unwrap().is_empty());

        let missing = dir.join("missing.log");
        assert_eq!(
            read_log_tail(&missing, 10, false).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn log_tail_keeps_a_complete_line_when_the_window_starts_exactly_on_it() {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-log-tail-boundary-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("latest.log");
        // Every line is exactly 64 bytes, so a 512 KiB window from the end of
        // 20,000 lines starts exactly at line 11,808.
        let body: String = (0..20_000)
            .map(|i| format!("line {i:05} {}\n", "x".repeat(52)))
            .collect();
        assert_eq!(body.len(), 20_000 * 64);
        std::fs::write(&path, body).unwrap();

        let lines = read_log_tail(&path, 10_000, false).unwrap();
        assert_eq!(
            lines.len(),
            8_192,
            "a window that starts on a line boundary must keep that whole line"
        );
        assert!(
            lines[0].starts_with("line 11808 "),
            "the line at the exact window start must not be discarded: {:?}",
            lines[0]
        );
        assert!(lines.last().unwrap().starts_with("line 19999 "));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn log_tail_leaves_an_unterminated_final_line_while_the_server_is_writing() {
        let dir =
            std::env::temp_dir().join(format!("crafthost-log-tail-partial-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("latest.log");
        std::fs::write(&path, "first line\nsecond line\nthird line").unwrap();

        let complete = read_log_tail(&path, 10, true).unwrap();
        assert_eq!(
            complete,
            vec!["first line".to_string(), "second line".to_string()],
            "a line whose newline has not been written yet must wait"
        );
        assert_eq!(
            read_log_tail(&path, 10, false).unwrap().len(),
            3,
            "a stopped server may load the same text as a complete line"
        );
        // The spare line keeps the cap filled with complete lines.
        assert_eq!(
            read_log_tail(&path, 2, true).unwrap(),
            vec!["first line".to_string(), "second line".to_string()]
        );

        std::fs::write(&path, "first line\nsecond line\nthird line\n").unwrap();
        assert_eq!(
            read_log_tail(&path, 10, true)
                .unwrap()
                .last()
                .map(String::as_str),
            Some("third line"),
            "the line becomes importable once its newline arrives"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn log_tail_replaces_invalid_utf8_instead_of_failing() {
        let dir =
            std::env::temp_dir().join(format!("crafthost-log-tail-utf8-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("latest.log");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"first line\n");
        bytes.extend_from_slice(&[0xFF, 0xFE, b'\n']);
        bytes.extend_from_slice(b"third line\n");
        std::fs::write(&path, bytes).unwrap();

        let lines = read_log_tail(&path, 10, false).unwrap();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "first line");
        assert_eq!(lines[2], "third line");
        assert!(
            lines[1].contains('\u{FFFD}'),
            "invalid bytes must be replaced, not reject the whole log: {:?}",
            lines[1]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn log_tail_reads_a_bounded_complete_tail_of_a_large_crlf_log() {
        let dir =
            std::env::temp_dir().join(format!("crafthost-log-tail-large-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("latest.log");
        let body: String = (0..20_000)
            .map(|i| format!("line {i} ................\r\n"))
            .collect();
        assert!(
            body.len() as u64 > LOG_TAIL_BYTES,
            "this test needs a log larger than the bounded read"
        );
        std::fs::write(&path, body).unwrap();

        let lines = read_log_tail(&path, 50, false).unwrap();
        assert_eq!(lines.len(), 50);
        assert!(
            lines.iter().all(|line| line.starts_with("line ")),
            "a line cut by the seek must be discarded, got {:?}",
            lines.first()
        );
        assert!(
            lines.iter().all(|line| !line.ends_with('\r')),
            "CRLF line endings must not leave a carriage return"
        );
        assert!(
            lines.last().unwrap().starts_with("line 19999 "),
            "the newest line must be the final line of the file"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn whitelist_confirmation_requires_the_exact_server_reply() {
        for reply in [
            "[Server thread/INFO]: Whitelist is now turned off",
            "[Server thread/INFO]: Whitelist is now turned on",
            "[Server thread/INFO]: Whitelist is already turned off",
            "[Server thread/INFO]: Turned off the whitelist",
        ] {
            assert!(whitelist_reply(reply), "{reply:?} must confirm the command");
        }
        assert!(
            !whitelist_reply("[Server thread/INFO]: <Alex> Whitelist is now turned off"),
            "a player chat line must not confirm a console command"
        );
        assert!(!whitelist_reply("Someone said whitelist is now turned off"));
    }

    const VANILLA_REFUSAL: &str = "[20:52:25] [Server thread/INFO]: Disconnecting com.mojang.authlib.GameProfile@57dff0eb[id=6e2001c6-ae2c-4cb9-8508-bd7813fd3b72,name=dotMonkey,properties={textures=[com.mojang.authlib.properties.Property@4b79c5c4]},legacy=false] (/192.168.1.13:50343): You are not white-listed on this server!";
    const VANILLA_ECHO: &str = "[20:52:25] [Server thread/INFO]: com.mojang.authlib.GameProfile@57dff0eb[id=6e2001c6-ae2c-4cb9-8508-bd7813fd3b72,name=dotMonkey,properties={textures=[com.mojang.authlib.properties.Property@4b79c5c4]},legacy=false] (/192.168.1.13:50343) lost connection: You are not white-listed on this server!";
    const PAPER_REFUSAL: &str = "[17:21:19] [Server thread/INFO]: Disconnecting ServerSmoocher41 (/123.45.678.90:33292): You are not whitelisted on this server. Contact the server administrator if you believe this is in error.";

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "closed",
            ))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    struct RecordingWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for RecordingWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn running_runtime_with_refusal(name: &str) -> (Runtime, Arc<Mutex<Vec<u8>>>) {
        let ctx = egui::Context::default();
        let runtime = Runtime::new(&ctx);
        let sent = Arc::new(Mutex::new(Vec::new()));
        let mut g = runtime.shared.lock();
        g.status = Status::Running;
        g.stdin = Some(Box::new(RecordingWriter(sent.clone())));
        g.refused.push(RefusedJoin {
            name: name.to_string(),
            uuid: None,
            at: "12:00:00".to_string(),
            reason: "You are not whitelisted on this server!".to_string(),
            attempts: 1,
            error: None,
        });
        drop(g);
        (runtime, sent)
    }

    #[test]
    fn refused_join_reads_the_vanilla_profile_line() {
        let join = parse_refused_join(VANILLA_REFUSAL).expect("vanilla refusal");
        assert_eq!(join.name, "dotMonkey");
        assert_eq!(
            join.uuid.as_deref(),
            Some("6e2001c6-ae2c-4cb9-8508-bd7813fd3b72"),
            "the UUID comes from the server's own profile object"
        );
        assert_eq!(join.at, "20:52:25");
        assert_eq!(join.reason, "You are not white-listed on this server!");
        assert_eq!(join.attempts, 1);
        assert!(join.error.is_none());
    }

    #[test]
    fn refused_join_reads_the_paper_plain_name_line() {
        let join = parse_refused_join(PAPER_REFUSAL).expect("paper refusal");
        assert_eq!(join.name, "ServerSmoocher41");
        assert!(
            join.uuid.is_none(),
            "a line without a profile object must not invent a UUID"
        );
        assert_eq!(join.at, "17:21:19");
        assert!(join.reason.contains("Contact the server administrator"));
    }

    #[test]
    fn refused_join_ignores_other_disconnects() {
        assert!(parse_refused_join(
            "[12:00:00] [Server thread/INFO]: Disconnecting Alex (/127.0.0.1:1): You are banned from this server!"
        )
        .is_none());
        assert!(
            parse_refused_join("[12:00:00] [Server thread/INFO]: Alex joined the game").is_none()
        );
    }

    #[test]
    fn the_servers_list_reply_sets_names_and_a_known_count() {
        assert_eq!(
            parse_list_names(
                "[12:00:00] [Server thread/INFO]: There are 2 of a max of 20 players online: Alex, Steve"
            ),
            Some(vec!["Alex".to_string(), "Steve".to_string()])
        );
        assert_eq!(
            parse_list_names(
                "[12:00:00] [Server thread/INFO]: There are 0 of a max of 20 players online:"
            ),
            Some(Vec::new())
        );
        assert_eq!(
            parse_list_names("[12:00:00] [Server thread/INFO]: There are 1 players online: Alex"),
            Some(vec!["Alex".to_string()])
        );
        assert!(parse_list_names("[12:00:00] [Server thread/INFO]: <Alex> hello").is_none());

        let ctx = egui::Context::default();
        let mut runtime = Runtime::new(&ctx);
        runtime.shared.lock().status = Status::Running;
        runtime.shared.ingest(
            "[12:00:00] [Server thread/INFO]: There are 2 of a max of 20 players online: Alex, Steve",
        );
        runtime.refresh();
        assert_eq!(runtime.cache.online_count, Some(2));
        assert_eq!(runtime.cache.players.len(), 2);
        runtime
            .shared
            .ingest("[12:00:01] [Server thread/INFO]: There are 0 of a max of 20 players online:");
        runtime.refresh();
        assert_eq!(runtime.cache.online_count, Some(0));
        assert!(runtime.cache.players.is_empty());
    }

    #[test]
    fn a_stopped_runtime_has_an_unknown_player_count_not_zero() {
        let ctx = egui::Context::default();
        let mut runtime = Runtime::new(&ctx);
        runtime.refresh();
        assert_eq!(runtime.cache.online_count, None);
    }

    #[test]
    fn the_lost_connection_echo_does_not_count_twice() {
        let ctx = egui::Context::default();
        let runtime = Runtime::new(&ctx);
        runtime.shared.ingest(VANILLA_REFUSAL);
        runtime.shared.ingest(VANILLA_ECHO);
        let g = runtime.shared.lock();
        assert_eq!(g.refused.len(), 1);
        assert_eq!(g.refused[0].attempts, 1);
    }

    #[test]
    fn repeated_refusals_keep_the_latest_attempt_and_a_count() {
        let ctx = egui::Context::default();
        let runtime = Runtime::new(&ctx);
        runtime.shared.ingest(VANILLA_REFUSAL);
        runtime
            .shared
            .ingest(&VANILLA_REFUSAL.replace("[20:52:25]", "[20:53:26]"));
        let g = runtime.shared.lock();
        assert_eq!(g.refused.len(), 1);
        assert_eq!(g.refused[0].attempts, 2);
        assert_eq!(g.refused[0].at, "20:53:26");
        assert_eq!(
            g.refused[0].uuid.as_deref(),
            Some("6e2001c6-ae2c-4cb9-8508-bd7813fd3b72")
        );
    }

    #[test]
    fn a_refusal_wins_over_a_stale_whitelist_entry() {
        let ctx = egui::Context::default();
        let runtime = Runtime::new(&ctx);
        runtime
            .shared
            .lock()
            .whitelisted
            .push("DOTMONKEY".to_string());
        runtime.shared.ingest(VANILLA_REFUSAL);
        let g = runtime.shared.lock();
        assert_eq!(
            g.refused.len(),
            1,
            "the running server's refusal must show even when the list says whitelisted"
        );
        assert_eq!(g.refused[0].name, "dotMonkey");
        assert!(
            g.whitelisted.is_empty(),
            "the stale whitelist entry must be removed so the two lists agree"
        );
    }

    #[test]
    fn confirming_a_whitelist_entry_replaces_a_case_variant_without_duplicates() {
        let runtime = Runtime::new(&egui::Context::default());
        runtime
            .shared
            .lock()
            .whitelisted
            .push("crafthosttest".to_string());
        runtime.confirm_whitelisted("CrafthostTest");
        let g = runtime.shared.lock();
        assert_eq!(g.whitelisted, vec!["CrafthostTest".to_string()]);
    }

    #[test]
    fn refused_join_reads_the_short_info_prefix_line() {
        let line = "[22:19:22 INFO]: Disconnecting CrafthostTest (/127.0.0.1:59071): You are not whitelisted on this server!";
        let join = parse_refused_join(line).expect("short prefix refusal");
        assert_eq!(join.name, "CrafthostTest");
        assert_eq!(join.reason, "You are not whitelisted on this server!");
        assert!(join.uuid.is_none());
    }

    #[test]
    fn a_confirmed_whitelist_add_moves_the_player_to_the_whitelist() {
        let (mut runtime, sent) = running_runtime_with_refusal("Alex");
        runtime.request_whitelist_add("Alex").expect("command sent");
        assert_eq!(
            String::from_utf8(sent.lock().unwrap().clone()).unwrap(),
            "whitelist add Alex\n"
        );
        runtime
            .shared
            .ingest("[12:00:05] [Server thread/INFO]: Added Alex to the whitelist");
        runtime.refresh();
        assert!(runtime.cache.refused.is_empty());
        assert_eq!(runtime.cache.whitelisted, vec!["Alex".to_string()]);
        assert!(runtime.cache.whitelist_add.is_none());

        runtime
            .shared
            .ingest("[12:00:06] [Server thread/INFO]: Removed Alex from the whitelist");
        runtime.refresh();
        assert!(runtime.cache.whitelisted.is_empty());
    }

    #[test]
    fn a_rejected_whitelist_add_keeps_the_row_and_shows_the_server_error() {
        let (mut runtime, _sent) = running_runtime_with_refusal("Ghost");
        runtime
            .request_whitelist_add("Ghost")
            .expect("command sent");
        runtime
            .shared
            .ingest("[12:00:05] [Server thread/INFO]: That player does not exist");
        runtime.refresh();
        assert_eq!(runtime.cache.refused.len(), 1);
        assert_eq!(
            runtime.cache.refused[0].error.as_deref(),
            Some("That player does not exist")
        );
        assert!(runtime.cache.whitelist_add.is_none());
        assert!(runtime.cache.whitelisted.is_empty());
    }

    #[test]
    fn a_missing_mojang_profile_gets_a_plain_account_error() {
        let (mut runtime, _sent) = running_runtime_with_refusal("crafthosttest");
        runtime.shared.lock().refused.clear();
        runtime.shared.bump();
        runtime
            .request_whitelist_add("crafthosttest")
            .expect("command sent");
        runtime.shared.ingest(
            "[12:00:05] [Server thread/WARN]: Couldn't find any profile with name crafthosttest",
        );
        runtime.refresh();
        assert!(runtime.cache.refused.is_empty());
        assert!(
            runtime
                .take_whitelist_error()
                .is_some_and(|error| error.contains("real Minecraft account")),
            "a moderation add with no refused row still needs a plain error"
        );
    }

    #[test]
    fn an_already_whitelisted_reply_still_moves_the_row() {
        let (mut runtime, _sent) = running_runtime_with_refusal("Alex");
        runtime.request_whitelist_add("Alex").expect("command sent");
        runtime
            .shared
            .ingest("[12:00:05] [Server thread/INFO]: Player is already whitelisted");
        runtime.refresh();
        assert!(runtime.cache.refused.is_empty());
        assert_eq!(runtime.cache.whitelisted, vec!["Alex".to_string()]);
    }

    #[test]
    fn an_emote_cannot_settle_a_whitelist_add() {
        let (mut runtime, _sent) = running_runtime_with_refusal("Alex");
        runtime.request_whitelist_add("Alex").expect("command sent");
        runtime
            .shared
            .ingest("[12:00:05] [Server thread/INFO]: * Alex Player is already whitelisted");
        runtime.refresh();
        assert_eq!(runtime.cache.refused.len(), 1);
        assert!(runtime.cache.whitelisted.is_empty());
        assert_eq!(runtime.cache.whitelist_add.as_deref(), Some("Alex"));
    }

    #[test]
    fn a_reply_to_an_earlier_console_add_does_not_settle_a_new_row() {
        let (mut runtime, _sent) = running_runtime_with_refusal("Ghost");
        // Sent by hand before the row click; its unnamed reply is still in
        // flight when the Ghost request starts.
        runtime.send("whitelist add Alex");
        runtime
            .request_whitelist_add("Ghost")
            .expect("command sent");
        runtime
            .shared
            .ingest("[12:00:05] [Server thread/INFO]: Player is already whitelisted");
        runtime.refresh();
        assert_eq!(runtime.cache.refused.len(), 1);
        assert!(runtime.cache.whitelisted.is_empty());
        assert_eq!(
            runtime.cache.whitelist_add.as_deref(),
            Some("Ghost"),
            "the reply belongs to Alex's command, not Ghost's"
        );
    }

    #[test]
    fn a_failed_competing_command_does_not_cancel_a_pending_whitelist_add() {
        let ctx = egui::Context::default();
        let runtime = Runtime::new(&ctx);
        {
            let mut g = runtime.shared.lock();
            g.status = Status::Running;
            g.stdin = Some(Box::new(FailingWriter));
            g.whitelist_add = Some(PendingWhitelistAdd {
                name: "Ghost".to_string(),
                since: Instant::now(),
            });
        }
        assert!(!runtime.send("list"));
        assert!(
            runtime.shared.lock().whitelist_add.is_some(),
            "a command that never reached the server must not close the reply window"
        );
    }

    #[test]
    fn target_selectors_are_not_sent_from_one_click_rows() {
        assert!(targetable_player_name("Alex"));
        assert!(!targetable_player_name("@a"));
        assert!(!targetable_player_name("@p"));
        assert!(!targetable_player_name("two words"));
        let (runtime, sent) = running_runtime_with_refusal("@a");
        let error = runtime
            .request_whitelist_add("@a")
            .expect_err("selector must not be sent");
        assert!(error.contains("cannot be sent"));
        assert!(sent.lock().unwrap().is_empty());
    }

    #[test]
    fn a_failed_stop_keeps_a_pending_whitelist_add() {
        let ctx = egui::Context::default();
        let runtime = Runtime::new(&ctx);
        {
            let mut g = runtime.shared.lock();
            g.status = Status::Running;
            g.stdin = Some(Box::new(FailingWriter));
            g.whitelist_add = Some(PendingWhitelistAdd {
                name: "Ghost".to_string(),
                since: Instant::now(),
            });
        }
        assert!(matches!(runtime.stop(), StopOutcome::Failed(_)));
        assert!(
            runtime.shared.lock().whitelist_add.is_some(),
            "a stop that never reached the server must not close the reply window"
        );
    }

    #[test]
    fn another_console_command_cancels_a_pending_whitelist_add() {
        let (mut runtime, sent) = running_runtime_with_refusal("Ghost");
        runtime
            .request_whitelist_add("Ghost")
            .expect("command sent");
        runtime.send("list");
        // The reply to the other command must not be read as Ghost's answer.
        runtime
            .shared
            .ingest("[12:00:05] [Server thread/INFO]: Player is already whitelisted");
        runtime.refresh();
        assert_eq!(runtime.cache.refused.len(), 1);
        assert!(runtime.cache.refused[0].error.is_some());
        assert!(runtime.cache.whitelisted.is_empty());
        assert!(runtime.cache.whitelist_add.is_none());
        assert!(String::from_utf8(sent.lock().unwrap().clone())
            .unwrap()
            .contains("list\n"));
    }

    #[test]
    fn a_refusal_rechecks_the_whitelist_file_and_still_shows_the_row() {
        let dir =
            std::env::temp_dir().join(format!("crafthost-refusal-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("whitelist.json"),
            r#"[{"uuid":"6e2001c6-ae2c-4cb9-8508-bd7813fd3b72","name":"dotMonkey"}]"#,
        )
        .unwrap();
        let ctx = egui::Context::default();
        let runtime = Runtime::new(&ctx);
        runtime.shared.lock().started_with = Some(ServerConfig::new("sync", dir.clone()));
        runtime.shared.ingest(VANILLA_REFUSAL);
        let g = runtime.shared.lock();
        assert_eq!(
            g.refused.len(),
            1,
            "a file entry that the running server does not enforce must not hide the refusal"
        );
        assert!(
            g.whitelisted.is_empty(),
            "the stale file entry must not stay beside the refused row"
        );
        drop(g);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_refused_player_is_whitelisted_even_if_the_file_already_lists_the_name() {
        let (runtime, sent) = running_runtime_with_refusal("Alex");
        runtime.shared.lock().whitelisted.push("Alex".to_string());
        runtime.request_whitelist_add("Alex").expect("command sent");
        assert_eq!(
            String::from_utf8(sent.lock().unwrap().clone()).unwrap(),
            "whitelist add Alex\n",
            "a live refusal must still send the add command"
        );
    }

    #[test]
    fn chat_cannot_confirm_a_whitelist_add() {
        let (mut runtime, _sent) = running_runtime_with_refusal("Alex");
        runtime.request_whitelist_add("Alex").expect("command sent");
        runtime
            .shared
            .ingest("[12:00:05] [Server thread/INFO]: <Alex> Added Alex to the whitelist");
        runtime.refresh();
        assert_eq!(runtime.cache.refused.len(), 1);
        assert!(runtime.cache.whitelisted.is_empty());
        assert_eq!(runtime.cache.whitelist_add.as_deref(), Some("Alex"));
    }

    #[test]
    fn an_unanswered_whitelist_add_expires_with_a_clear_error() {
        let (mut runtime, _sent) = running_runtime_with_refusal("Alex");
        runtime.request_whitelist_add("Alex").expect("command sent");
        runtime.shared.lock().whitelist_add.as_mut().unwrap().since =
            Instant::now() - WHITELIST_ADD_TIMEOUT;
        runtime.refresh();
        assert!(runtime.cache.whitelist_add.is_none());
        assert_eq!(runtime.cache.refused.len(), 1);
        assert!(runtime.cache.refused[0]
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("did not answer"));
    }

    #[test]
    fn chat_prefixed_join_lines_do_not_become_players() {
        let ctx = egui::Context::default();
        let mut runtime = Runtime::new(&ctx);
        runtime.shared.ingest(
            "[12:00:00] [Server thread/INFO]: System chat: LittleNight_GHG joined the game",
        );
        runtime.refresh();
        assert!(
            runtime.cache.players.is_empty(),
            "a rendered system-chat line must not become a player row"
        );

        runtime
            .shared
            .ingest("[12:00:01] [Server thread/INFO]: LittleNight_GHG joined the game");
        runtime.refresh();
        assert_eq!(runtime.cache.players.len(), 1);
        assert_eq!(runtime.cache.players[0].name, "LittleNight_GHG");
    }

    #[test]
    fn imported_history_is_visible_but_never_resolves_a_pending_capture() {
        let ctx = egui::Context::default();
        let mut runtime = Runtime::new(&ctx);
        let (capture_id, after_seq) = runtime.begin_capture();
        runtime.import_log(
            "logs/latest.log",
            &[
                "[12:00:00] [Server thread/INFO]: Steve joined the game".to_string(),
                "[12:00:01] [Server thread/INFO]: Done (1.0s)!".to_string(),
            ],
        );
        runtime.refresh();
        assert!(runtime
            .cache
            .logs
            .iter()
            .any(|line| line.text.contains("2 lines")));
        assert_eq!(
            runtime.status(),
            Status::Stopped,
            "importing old output must not make a stopped server look started"
        );
        assert!(
            runtime.cache.players.is_empty(),
            "an old join line must not populate the live player list"
        );
        assert!(
            runtime
                .scan_capture(capture_id, after_seq, |line| {
                    line.text.contains("Done").then_some(())
                })
                .is_none(),
            "old output must not answer a command that is still waiting"
        );
    }

    #[test]
    fn capture_attributes_unknown_to_the_pending_command() {
        let ctx = egui::Context::default();
        let runtime = Runtime::new(&ctx);
        let (capture_id, after_seq) = runtime.begin_capture();
        runtime
            .shared
            .push(LogKind::Info, "[Multiverse-Core] Enabling v5");
        runtime
            .shared
            .push(LogKind::Command, "> mv create pvp normal");
        runtime.shared.push(LogKind::Command, "> time set day");
        runtime.shared.push(
            LogKind::Warn,
            "Unknown or incomplete command, see below for error",
        );
        assert!(
            runtime.command_rejected_in_capture(capture_id, "mv create pvp normal"),
            "an intervening echo or plugin banner must not hide the missing /mv"
        );
        assert!(
            runtime.command_rejected_since(after_seq, "mv create pvp normal"),
            "the fallback log path must use the same exact-echo rule"
        );
        runtime.end_capture(capture_id);
    }

    #[test]
    fn capture_has_no_journal_capacity() {
        let ctx = egui::Context::default();
        let runtime = Runtime::new(&ctx);
        let (capture_id, after_seq) = runtime.begin_capture();
        runtime
            .shared
            .push(LogKind::Command, "> mv create pvp normal");
        for i in 0..7_000 {
            runtime
                .shared
                .push(LogKind::Info, format!("World 'noise{i}' created!"));
        }
        runtime.shared.push(LogKind::Info, "World 'pvp' created!");
        assert_eq!(
            runtime.scan_capture(capture_id, after_seq, |line| {
                crate::multiworld::creation_outcome(&line.text, "pvp")
            }),
            Some(crate::multiworld::CreationOutcome::Created),
            "the command-scoped capture must retain a result after arbitrary churn"
        );
        runtime.end_capture(capture_id);
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;
    use crate::minecraft;
    use crate::model::ServerConfig;
    use std::net::TcpListener;
    use std::path::PathBuf;

    struct Cleanup(PathBuf);

    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn free_port() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    }

    #[test]
    #[ignore = "starts a real Minecraft server (downloads a jar, needs ~2 GB RAM)"]
    fn starts_reports_and_stops_a_real_server() {
        let dir: PathBuf =
            std::env::temp_dir().join(format!("crafthost-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _cleanup = Cleanup(dir.clone());

        let versions = minecraft::fetch_versions().expect("version manifest");
        let entry = versions
            .iter()
            .find(|v| v.id == "1.21.4")
            .or_else(|| versions.iter().find(|v| v.kind == "release"))
            .cloned()
            .expect("a release version");
        minecraft::download_server(&dir, &entry, &mut |_, _| {}).expect("server jar");
        minecraft::accept_eula(&dir).unwrap();

        let port = free_port();
        let mut props = minecraft::Properties::load(&dir);
        props.set("server-port", port.to_string());
        props.set_bool("online-mode", false);
        props.set("level-type", "flat");
        props.set("view-distance", "4");
        props.set("simulation-distance", "4");
        props.set("max-players", "5");
        props.set_bool("enable-rcon", false);
        props.set_bool("enable-query", false);
        props.save(&dir).unwrap();

        let java = minecraft::detect_java()
            .into_iter()
            .find(|j| j.major() == Some(21))
            .map(|j| j.path)
            .expect("Java 21 runtime");

        let cfg = ServerConfig {
            id: "live".to_string(),
            name: "live test".to_string(),
            owner: String::new(),
            node_id: String::new(),
            dir: dir.clone(),
            jar: "server.jar".to_string(),
            launch_args: String::new(),
            version: entry.id.clone(),
            software: "Vanilla".to_string(),
            memory_min_mb: 1024,
            memory_max_mb: 2048,
            cpu_cores: 0,
            disk_limit_mb: 0,
            java_path: java.clone(),
            firewall_java_paths: Vec::new(),
            jvm_args: String::new(),
            server_args: "--nogui".to_string(),
            pro_mode: false,
            pro_launch_override: String::new(),
            auto_restart: false,
            join_launcher: String::new(),
            join_instance: String::new(),
            tunnel_enabled: false,
            tunnel_provider: crate::model::TunnelProvider::Pinggy,
            tunnel_fallback: false,
            playit_tunnel: crate::model::PlayitTunnel::Auto,
            geyser: false,
            bedrock_port: 19132,
            playit_bedrock: false,
        };

        let ctx = egui::Context::default();
        let mut runtime = Runtime::new(&ctx);
        runtime
            .start(&cfg, &java, Some(21), 25565)
            .expect("start server");

        let deadline = Instant::now() + Duration::from_secs(240);
        let mut ready = false;
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(500));
            runtime.refresh();
            match runtime.status() {
                Status::Running => {
                    ready = true;
                    break;
                }
                Status::Stopped => panic!(
                    "server exited before becoming ready: {:?}",
                    runtime.cache.logs.last().map(|l| l.text.clone())
                ),
                _ => {}
            }
        }
        assert!(ready, "server never reported ready");

        runtime.send("list");
        std::thread::sleep(Duration::from_secs(2));
        runtime.refresh();
        let console: String = runtime
            .cache
            .logs
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(console.contains("Done ("), "console should show readiness");
        assert!(
            console.contains("players online"),
            "the list command should be answered in the console"
        );
        assert_eq!(runtime.cache.players.len(), 0);

        let _ = runtime.stop();
        let deadline = Instant::now() + Duration::from_secs(120);
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(300));
            runtime.refresh();
            if runtime.status() == Status::Stopped {
                break;
            }
        }
        assert_eq!(
            runtime.status(),
            Status::Stopped,
            "server should stop gracefully"
        );
        assert!(
            !runtime.cache.crashed,
            "a graceful stop must not be flagged as a crash"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "downloads Paper 1.21.4 and starts its clip with Java 21"]
    fn starts_a_real_paper_server() {
        let dir: PathBuf =
            std::env::temp_dir().join(format!("crafthost-live-paper-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _cleanup = Cleanup(dir.clone());

        minecraft::download_paper_server(&dir.join("server.jar"), "1.21.4", &mut |_, _| {})
            .expect("Paper jar");
        minecraft::accept_eula(&dir).unwrap();
        let port = free_port();
        let mut props = minecraft::Properties::load(&dir);
        props.set("server-port", port.to_string());
        props.set("server-ip", "127.0.0.1");
        props.set_bool("online-mode", false);
        props.set("level-type", "flat");
        props.set("view-distance", "4");
        props.set("simulation-distance", "4");
        props.set("max-players", "5");
        props.save(&dir).unwrap();

        let java = minecraft::detect_java()
            .into_iter()
            .find(|j| j.major() == Some(21))
            .map(|j| j.path)
            .expect("Java 21 runtime");
        let cfg = ServerConfig {
            id: "live-paper".to_string(),
            name: "live Paper test".to_string(),
            owner: String::new(),
            node_id: String::new(),
            dir: dir.clone(),
            jar: "server.jar".to_string(),
            launch_args: String::new(),
            version: "1.21.4".to_string(),
            software: "Paper".to_string(),
            memory_min_mb: 1024,
            memory_max_mb: 2048,
            cpu_cores: 0,
            disk_limit_mb: 0,
            java_path: java.clone(),
            firewall_java_paths: Vec::new(),
            jvm_args: String::new(),
            server_args: "--nogui".to_string(),
            pro_mode: false,
            pro_launch_override: String::new(),
            auto_restart: false,
            join_launcher: String::new(),
            join_instance: String::new(),
            tunnel_enabled: false,
            tunnel_provider: crate::model::TunnelProvider::Pinggy,
            tunnel_fallback: false,
            playit_tunnel: crate::model::PlayitTunnel::Auto,
            geyser: false,
            bedrock_port: 19132,
            playit_bedrock: false,
        };

        let ctx = egui::Context::default();
        let mut runtime = Runtime::new(&ctx);
        runtime
            .start(&cfg, &java, Some(21), 25565)
            .expect("start Paper server");
        let deadline = Instant::now() + Duration::from_secs(300);
        let mut ready = false;
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(500));
            runtime.refresh();
            match runtime.status() {
                Status::Running => {
                    ready = true;
                    break;
                }
                Status::Stopped => panic!(
                    "Paper exited before becoming ready: {:?}",
                    runtime.cache.logs.last().map(|line| line.text.clone())
                ),
                _ => {}
            }
        }
        assert!(ready, "Paper never reported ready");
        let console: String = runtime
            .cache
            .logs
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(console.contains("Done ("), "Paper should print Done");
        let _ = runtime.stop();
        let deadline = Instant::now() + Duration::from_secs(120);
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(300));
            runtime.refresh();
            if runtime.status() == Status::Stopped {
                break;
            }
        }
        assert_eq!(runtime.status(), Status::Stopped);
    }

    #[test]
    #[ignore = "downloads Minecraft 26.3 and starts it with Java 25 (~2 GB RAM)"]
    fn starts_a_java_25_server_with_java_25() {
        let dir: PathBuf =
            std::env::temp_dir().join(format!("crafthost-live-java25-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _cleanup = Cleanup(dir.clone());

        let versions = minecraft::fetch_versions().expect("version manifest");
        let entry = versions
            .iter()
            .find(|v| v.id == "26.3")
            .or_else(|| versions.iter().find(|v| v.kind == "release"))
            .cloned()
            .expect("a release version");
        minecraft::download_server(&dir, &entry, &mut |_, _| {}).expect("server jar");
        let required = minecraft::required_java_major(&dir.join("server.jar"))
            .expect("server jar should declare a Java class version");
        assert!(
            required >= 25,
            "the regression version should need Java 25 or newer, got {required}"
        );
        minecraft::accept_eula(&dir).unwrap();

        let port = free_port();
        let mut props = minecraft::Properties::load(&dir);
        props.set("server-port", port.to_string());
        props.set("server-ip", "127.0.0.1");
        props.set_bool("online-mode", false);
        props.set("level-type", "flat");
        props.set("view-distance", "4");
        props.set("simulation-distance", "4");
        props.set("max-players", "5");
        props.set_bool("enable-rcon", false);
        props.set_bool("enable-query", false);
        props.save(&dir).unwrap();

        let java = minecraft::detect_java()
            .into_iter()
            .find(|j| j.major().map(|major| major >= required).unwrap_or(false))
            .map(|j| j.path)
            .unwrap_or_else(|| panic!("no Java {required}+ runtime; install Java 25 first"));

        let cfg = ServerConfig {
            id: "live-java25".to_string(),
            name: "live Java 25 test".to_string(),
            owner: String::new(),
            node_id: String::new(),
            dir: dir.clone(),
            jar: "server.jar".to_string(),
            launch_args: String::new(),
            version: entry.id.clone(),
            software: "Vanilla".to_string(),
            memory_min_mb: 1024,
            memory_max_mb: 2048,
            cpu_cores: 0,
            disk_limit_mb: 0,
            java_path: java.clone(),
            firewall_java_paths: Vec::new(),
            jvm_args: String::new(),
            server_args: "--nogui".to_string(),
            pro_mode: false,
            pro_launch_override: String::new(),
            auto_restart: false,
            join_launcher: String::new(),
            join_instance: String::new(),
            tunnel_enabled: false,
            tunnel_provider: crate::model::TunnelProvider::Pinggy,
            tunnel_fallback: false,
            playit_tunnel: crate::model::PlayitTunnel::Auto,
            geyser: false,
            bedrock_port: 19132,
            playit_bedrock: false,
        };

        let ctx = egui::Context::default();
        let mut runtime = Runtime::new(&ctx);
        runtime
            .start(&cfg, &java, Some(21), 25565)
            .expect("start server");

        let deadline = Instant::now() + Duration::from_secs(300);
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(500));
            runtime.refresh();
            match runtime.status() {
                Status::Running => break,
                Status::Stopped => panic!(
                    "server exited before becoming ready: {:?}",
                    runtime.cache.logs.last().map(|l| l.text.clone())
                ),
                _ => {}
            }
        }
        assert_eq!(
            runtime.status(),
            Status::Running,
            "server never became ready"
        );
        let _ = runtime.stop();
        let deadline = Instant::now() + Duration::from_secs(120);
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(300));
            runtime.refresh();
            if runtime.status() == Status::Stopped {
                break;
            }
        }
        assert_eq!(runtime.status(), Status::Stopped, "server should stop");
    }
}

#[cfg(test)]
mod launch_command_tests {
    use super::*;

    #[test]
    fn bungee_is_ready_on_its_listener_line_and_stops_with_end() {
        struct Capture(Arc<Mutex<Vec<u8>>>);
        impl Write for Capture {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let ctx = egui::Context::default();
        let runtime = Runtime::new(&ctx);
        let sent = Arc::new(Mutex::new(Vec::new()));
        {
            let mut g = runtime.shared.lock();
            g.status = Status::Starting;
            g.started_with = Some(config());
            g.stdin = Some(Box::new(Capture(sent.clone())));
        }

        // The same words from a normal server are not a readiness signal.
        runtime.shared.ingest("[INFO] Listening on /0.0.0.0:25577");
        assert_eq!(runtime.shared.lock().status, Status::Starting);

        let mut bungee = config();
        bungee.software = minecraft::SOFTWARE_BUNGEECORD.to_string();
        runtime.shared.lock().started_with = Some(bungee);
        runtime.shared.ingest("[INFO] Listening on /0.0.0.0:25577");
        assert_eq!(runtime.shared.lock().status, Status::Running);

        assert_eq!(runtime.stop(), StopOutcome::Sent);
        assert_eq!(
            String::from_utf8(sent.lock().unwrap_or_else(|e| e.into_inner()).clone()).unwrap(),
            "end\n",
            "BungeeCord must receive its own shutdown command"
        );
    }

    fn config() -> ServerConfig {
        ServerConfig {
            id: "launch".to_string(),
            name: "Launch".to_string(),
            dir: std::path::PathBuf::from("server"),
            jar: "server.jar".to_string(),
            launch_args: String::new(),
            version: "1.21.1".to_string(),
            software: "Vanilla".to_string(),
            memory_min_mb: 1024,
            memory_max_mb: 2048,
            java_path: String::new(),
            jvm_args: "-XX:+UseG1GC".to_string(),
            server_args: "--nogui".to_string(),
            ..Default::default()
        }
    }

    fn args(config: &ServerConfig, java_major: Option<u32>) -> Vec<String> {
        launch_command("java", config, java_major)
            .unwrap()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_forge_args_file_replaces_the_jar_and_keeps_memory_and_game_arguments() {
        let mut cfg = config();
        cfg.launch_args = "libraries/net/minecraftforge/forge/1.21.1-52.0.20/win_args.txt".into();
        cfg.jar.clear();
        let args = args(&cfg, Some(17));
        assert!(args.contains(&"-Xms1024M".to_string()));
        assert!(args.contains(&"-Xmx2048M".to_string()));
        assert!(args.contains(&"-XX:+UseG1GC".to_string()));
        assert!(args.contains(&format!("@{}", cfg.launch_args)));
        assert!(!args.contains(&"-jar".to_string()));
        assert_eq!(args.last().map(String::as_str), Some("--nogui"));
    }

    #[test]
    fn ram_and_cpu_limits_are_in_launch_arguments_preview_and_start_log() {
        let mut cfg = config();
        cfg.memory_min_mb = 512;
        cfg.memory_max_mb = 3072;
        cfg.cpu_cores = 3;
        let parsed = args(&cfg, Some(21));
        assert!(parsed.contains(&"-Xms512M".to_string()));
        assert!(parsed.contains(&"-Xmx3072M".to_string()));
        assert!(parsed.contains(&"-XX:ActiveProcessorCount=3".to_string()));
        let preview = command_preview("java", &cfg, Some(21)).unwrap();
        assert!(preview.contains("-Xmx3072M"), "{preview}");
        assert!(preview.contains("-XX:ActiveProcessorCount=3"), "{preview}");
        let log_line = command_log_line("java", &cfg, Some(21));
        assert_eq!(log_line, preview);
        assert!(log_line.contains("-Xmx3072M"), "{log_line}");
        assert!(
            log_line.contains("-XX:ActiveProcessorCount=3"),
            "{log_line}"
        );
        // Zero means all available cores and adds no CPU limit flag.
        cfg.cpu_cores = 0;
        let unlimited = args(&cfg, Some(21));
        assert!(!unlimited
            .iter()
            .any(|arg| arg.starts_with("-XX:ActiveProcessorCount=")));
    }

    #[test]
    fn a_jar_server_still_uses_the_normal_launch_form() {
        let cfg = config();
        let args = args(&cfg, Some(17));
        let jar = args.iter().position(|arg| arg == "-jar").expect("-jar");
        assert_eq!(args.get(jar + 1).map(String::as_str), Some("server.jar"));
    }

    #[test]
    fn native_access_is_added_only_for_java_21_and_newer() {
        let cfg = config();
        for (major, expected) in [
            (Some(8), false),
            (Some(17), false),
            (Some(21), true),
            (Some(25), true),
            (None, false),
        ] {
            let args = args(&cfg, major);
            assert_eq!(
                args.contains(&minecraft::NATIVE_ACCESS_FLAG.to_string()),
                expected,
                "Java {major:?}"
            );
        }
    }

    #[test]
    fn java_24_and_newer_hide_the_unsafe_memory_warning() {
        let cfg = config();
        for (major, expected) in [
            (Some(17), false),
            (Some(21), false),
            (Some(24), true),
            (Some(25), true),
            (None, false),
        ] {
            let args = args(&cfg, major);
            assert_eq!(
                args.contains(&"--sun-misc-unsafe-memory-access=allow".to_string()),
                expected,
                "Java {major:?}"
            );
        }
    }

    #[test]
    fn java_24_and_newer_allow_native_access_in_dynamic_loader_layers() {
        let cfg = config();
        for (major, expected) in [
            (Some(17), false),
            (Some(21), false),
            (Some(23), false),
            (Some(24), true),
            (Some(25), true),
            (None, false),
        ] {
            let args = args(&cfg, major);
            assert_eq!(
                args.contains(&"--illegal-native-access=allow".to_string()),
                expected,
                "Java {major:?}"
            );
        }
    }

    #[test]
    fn strip_ansi_handles_csi_osc_and_other_escapes() {
        assert_eq!(
            strip_ansi("\u{1b}[?25l\u{1b}[32m[main/INFO]: Hello world\u{1b}[0m"),
            "[main/INFO]: Hello world"
        );
        // An OSC title ending in BEL must not swallow the first letter after it.
        assert_eq!(
            strip_ansi("\u{1b}]0;Minecraft Server\u{07}Did not find udev library"),
            "Did not find udev library"
        );
        assert_eq!(
            strip_ansi("\u{1b}]133;A\u{1b}\\[main/INFO]: Ready"),
            "[main/INFO]: Ready"
        );
        assert_eq!(strip_ansi("\u{1b}P1$r0m\u{1b}\\visible"), "visible");
        assert_eq!(
            strip_ansi("\u{1b}(Bplain \u{1b}7saved \u{1b}8"),
            "plain saved "
        );
        // An incomplete escape at the end is removed without panicking.
        assert_eq!(strip_ansi("text\u{1b}"), "text");
        assert_eq!(strip_ansi("text\u{1b}]"), "text");
    }

    #[test]
    fn harmless_oshsi_startup_blocks_are_hidden_but_real_errors_stay() {
        let shared = Shared::new();
        for line in [
            "[12:00:00] [main/INFO]: Starting minecraft server",
            "[12:00:01] [main/WARN] [minecraft/SystemReport]: Failed retrieving info for group hardware",
            "java.lang.IllegalStateException: No SystemInfoProvider found. Add oshi-core or oshi-core-ffm",
            "\tat oshi.spi.SystemInfoFactory.create(SystemInfoFactory.java:100)",
            "at TRANSFORMER/minecraft@26.4.1/net.minecraft.SystemReport.ignoreErrors(SystemReport.java:77)",
            "Transformer Audit:",
            "net.minecraft.CrashReport",
            "REASON: classloading",
            "",
            "Caused by: java.lang.IllegalStateException: No SystemInfoProvider found",
            "... 19 more",
            "[13:38:09 WARN] [minecraft/SystemReport]: Failed retrieving info for group software",
            "java.lang.NoClassDefFoundError: Could not initialize class oshi.util.Util",
            "\tat oshi.hardware.platform.linux.LinuxGlobalMemory.<clinit>(LinuxGlobalMemory.java:47)",
            "\tat oshi.util.Memoizer.<init>(Memoizer.java:85)",
            "\u{1b}]0;Minecraft Server\u{07}\u{1b}[31m[14:26:09 ERROR] [oshi.software.os.linux.LinuxOperatingSystem]: Did not find udev library in operating system. Some features will not work.\u{1b}[0m",
            "\u{1b}[31m[15:52:19 ERROR]: [oshi.software.os.linux.LinuxOperatingSystem] Did not JNA classes. Investigate incompatible version or missing native dll.\u{1b}[0m",
            "[14:26:09 WARN] [oshi.software.os.linux.LinuxOperatingSystem]: Did not find udev library in operating system. Some features will not work.",
            "[13:38:45 WARN] [io.netty.util.internal.MacAddressUtil]: Failed to find a usable hardware address from the network interfaces; using random bytes: 43:68:7b",
            "Symbol not found: setutxent",
            "2026-12-29T12:58:28Z main WARN Advanced terminal features are not available in this environment",
            "2026-12-29T13:11:22Z main WARN Advanced terminal features are not available",
            "Unsupported Java detected (25.0.5-internal), but the check was skipped. Proceed with caution!",
            "[12:00:01] [main/WARN]: Failed retrieving info for group memory",
            "	at oshi.util.Memoizer.<init>(Memoizer.java:85)",
            "[12:00:02] [main/ERROR]: Real failure: failed to load world",
            "[12:00:03] [Server thread/WARN] [minecraft/SystemReport]: Failed to get system info for processor",
            "\tat net.minecraft.SystemReport.addProcessor(SystemReport.java:90)",
            "[12:00:04] [main/ERROR]: Another real failure",
        ] {
            shared.ingest(line);
        }
        let g = shared.lock();
        let texts: Vec<&str> = g.logs.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            texts,
            vec![
                "[12:00:00] [main/INFO]: Starting minecraft server",
                "[12:00:02] [main/ERROR]: Real failure: failed to load world",
                "[12:00:04] [main/ERROR]: Another real failure",
            ]
        );
        assert_eq!(g.logs[1].kind, LogKind::Error);
    }

    #[test]
    fn pro_override_is_previewed_and_executed_as_an_argument_list() {
        let mut cfg = config();
        cfg.pro_mode = true;
        cfg.pro_launch_override =
            "-Xms2G -Xmx3G \"-Dname=My Pro Server\" -jar \"my server.jar\" nogui".to_string();
        let args = args(&cfg, Some(21));
        assert_eq!(
            args,
            vec![
                "-Xms2G",
                "-Xmx3G",
                "-Dname=My Pro Server",
                "-jar",
                "my server.jar",
                "nogui"
            ]
        );
        // The normal computed defaults are not added around a full override.
        assert!(!args.iter().any(|arg| arg == "-Dfile.encoding=UTF-8"));
        let preview = command_preview("C:\\Java\\bin\\java.exe", &cfg, Some(21)).unwrap();
        assert_eq!(
            preview,
            "C:\\Java\\bin\\java.exe -Xms2G -Xmx3G \"-Dname=My Pro Server\" -jar \"my server.jar\" nogui"
        );
    }

    #[test]
    fn pro_start_spawns_the_custom_command_as_an_argument_list() {
        use std::io::Write;

        let dir = std::env::temp_dir().join(format!("crafthost-pro-start-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("server.jar");
        let file = std::fs::File::create(&jar).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("META-INF/MANIFEST.MF", options).unwrap();
        zip.write_all(b"Manifest-Version: 1.0\r\nMain-Class: example.Main\r\n")
            .unwrap();
        zip.start_file("example/Main.class", options).unwrap();
        zip.write_all(b"\xca\xfe\xba\xbe").unwrap();
        zip.finish().unwrap();

        // A tiny real executable is the fake Java. It records exactly the argv
        // it received, so this proves the spawn path, not only get_args().
        let source = dir.join("helper.rs");
        std::fs::write(
            &source,
            r#"use std::io::Write;
fn main() {
    let out = std::env::var("CRAFTHOST_PRO_ARGS").unwrap();
    let mut file = std::fs::File::create(out).unwrap();
    for arg in std::env::args().skip(1) {
        writeln!(file, "{arg}").unwrap();
    }
}
"#,
        )
        .unwrap();
        let helper = dir.join(format!("helper{}", std::env::consts::EXE_SUFFIX));
        let compiled = std::process::Command::new("rustc")
            .args(["--edition=2021", "-O"])
            .arg(&source)
            .arg("-o")
            .arg(&helper)
            .output()
            .expect("rustc is available to build the argv helper");
        assert!(
            compiled.status.success(),
            "helper compile failed: {}",
            String::from_utf8_lossy(&compiled.stderr)
        );

        let args_file = dir.join("args.txt");
        std::env::set_var("CRAFTHOST_PRO_ARGS", &args_file);
        let mut cfg = config();
        cfg.dir = dir.clone();
        cfg.pro_mode = true;
        cfg.pro_launch_override = "-Xmx1G -jar server.jar nogui".to_string();
        let ctx = egui::Context::default();
        let runtime = Runtime::new(&ctx);
        runtime
            .start(&cfg, &helper.to_string_lossy(), None, 25565)
            .expect("the custom launch starts");

        let deadline = Instant::now() + Duration::from_secs(5);
        while !args_file.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let recorded = std::fs::read_to_string(&args_file).expect("helper wrote its argv");
        assert_eq!(
            recorded.lines().collect::<Vec<_>>(),
            vec!["-Xmx1G", "-jar", "server.jar", "nogui"]
        );
        drop(runtime);
        std::env::remove_var("CRAFTHOST_PRO_ARGS");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_pro_override_is_reported_before_spawn() {
        let mut cfg = config();
        cfg.pro_mode = true;
        cfg.pro_launch_override = "-jar \"unclosed".to_string();
        assert!(launch_command("java", &cfg, None).is_err());
    }

    #[test]
    fn a_missing_args_file_is_not_a_launch_target() {
        let mut cfg = config();
        cfg.launch_args = "libraries/missing/win_args.txt".into();
        cfg.dir = std::env::temp_dir();
        assert!(!cfg.has_launch_target());
        assert_eq!(cfg.launch_description(), "@libraries/missing/win_args.txt");
    }
}

#[cfg(test)]
mod detached_tests {
    use super::*;
    use std::process::{Command, Stdio};

    #[test]
    fn a_real_start_saves_the_identity_and_a_kill_removes_it() {
        let dir =
            std::env::temp_dir().join(format!("crafthost-start-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let root =
            std::env::temp_dir().join(format!("crafthost-start-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        let mut cfg = ServerConfig::new("State file", dir.clone());
        cfg.id = "state-file".to_string();
        cfg.pro_mode = true;
        cfg.pro_launch_override = "-n 30 127.0.0.1".to_string();

        let ctx = egui::Context::default();
        let runtime = Runtime::with_state_dir(&ctx, root.clone());
        runtime
            .start(&cfg, "ping", None, 25565)
            .expect("the real fake server starts");

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let state = loop {
            if let Some(state) = process_state::load_from(&root, &cfg.id).unwrap() {
                break state;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no state file was saved"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(state.pid, runtime.pid().unwrap());
        assert_eq!(state.port, 25565);
        assert_eq!(state.memory_min_mb, cfg.memory_min_mb);
        assert_eq!(state.memory_max_mb, cfg.memory_max_mb);
        assert_eq!(state.jar_path, cfg.jar_path());
        assert_eq!(state.log_path, dir.join("logs").join("latest.log"));
        assert_eq!(state.dir, dir);
        assert!(process_state::is_alive(&state));

        runtime.kill();
        assert!(
            !process_state::is_alive(&state),
            "kill must end the process"
        );
        assert!(
            process_state::load_from(&root, &cfg.id).unwrap().is_none(),
            "kill removes the state file"
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_reattached_process_is_identified_and_stopped_by_its_saved_identity() {
        let dir =
            std::env::temp_dir().join(format!("crafthost-reattach-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut child = Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("a real child starts");
        let pid = child.id();
        let start = process_state::process_start_time(pid).expect("child creation time");

        let mut cfg = ServerConfig::new("Reattach stop", dir.clone());
        cfg.id = "reattach-stop".to_string();
        let mut state = ServerProcessState::new(
            &cfg.id,
            &cfg.name,
            &cfg.dir,
            &cfg.jar_path(),
            pid,
            start,
            25565,
            cfg.memory_min_mb,
            cfg.memory_max_mb,
        );
        state.log_path = dir.join("logs").join("latest.log");

        let root =
            std::env::temp_dir().join(format!("crafthost-reattach-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        process_state::write_in(&root, &state).unwrap();

        let ctx = egui::Context::default();
        let mut runtime = Runtime::with_state_dir(&ctx, root.clone());
        runtime.reattach(&cfg, &state);

        assert_eq!(runtime.live_status(), Status::Running);
        assert_eq!(runtime.pid(), Some(pid));
        assert!(runtime.is_reattached());
        assert!(!runtime.can_accept_commands());

        assert_eq!(runtime.stop(), StopOutcome::Sent);
        assert!(
            !process_state::is_alive(&state),
            "Stop must end the real process"
        );
        assert!(!runtime.live_status().is_active());
        assert!(
            process_state::load_from(&root, &cfg.id).unwrap().is_none(),
            "a stopped server removes its state file"
        );

        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_reattached_server_with_a_console_channel_is_stopped_with_the_stop_command() {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-reattach-graceful-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut child = Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("a real child starts");
        let pid = child.id();
        let start = process_state::process_start_time(pid).expect("child creation time");

        let mut cfg = ServerConfig::new("Reattach graceful", dir.clone());
        cfg.id = "reattach-graceful".to_string();
        let mut state = ServerProcessState::new(
            &cfg.id,
            &cfg.name,
            &cfg.dir,
            &cfg.jar_path(),
            pid,
            start,
            25565,
            cfg.memory_min_mb,
            cfg.memory_max_mb,
        );
        state.log_path = dir.join("logs").join("latest.log");

        let root = std::env::temp_dir().join(format!(
            "crafthost-reattach-graceful-root-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        process_state::write_in(&root, &state).unwrap();
        let control = process_state::control_dir_in(&root, &cfg.id);
        std::fs::create_dir_all(&control).unwrap();

        let ctx = egui::Context::default();
        let mut runtime = Runtime::with_state_dir(&ctx, root.clone());
        runtime.reattach(&cfg, &state);

        assert_eq!(runtime.stop(), StopOutcome::Sent);
        assert_eq!(
            runtime.live_status(),
            Status::Stopping,
            "the JVM gets time to save and exit after the stop command"
        );
        assert!(
            process_state::is_alive(&state),
            "Stop must not kill the process when a console channel exists"
        );
        assert_eq!(process_state::take_control_commands(&control), vec!["stop"]);

        // The real JVM exits after handling `stop`; the watcher then reports a
        // clean stop instead of a crash.
        assert!(process_state::terminate(&state));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            runtime.refresh();
            if runtime.live_status() == Status::Stopped {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(runtime.live_status(), Status::Stopped);
        assert!(!runtime.cache.crashed, "a requested stop is not a crash");
        assert!(
            process_state::load_from(&root, &cfg.id).unwrap().is_none(),
            "a cleanly stopped server removes its state file"
        );
        assert!(!control.exists());

        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&root);
    }
}
