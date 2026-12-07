use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::minecraft;
use crate::model::ServerConfig;
use crate::theme;

pub const MAX_LOGS: usize = 6000;
pub const VISIBLE_LOGS: usize = 1200;
/// A whitelist command rewrites server.properties from the server's own
/// in-memory copy. A saved file must wait for that write to finish.
const WHITELIST_REPLY_TIMEOUT: Duration = Duration::from_secs(1);
/// How many lines "Load latest.log" appends to the console.
pub const LOG_TAIL_LINES: usize = 1000;
/// Only the final part of a server log is read, so a large or still-growing
/// file cannot stall the UI thread or balloon memory.
const LOG_TAIL_BYTES: u64 = 512 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Stopped,
    Starting,
    Running,
    Stopping,
}

impl Status {
    pub fn label(&self) -> &'static str {
        match self {
            Status::Stopped => "Offline",
            Status::Starting => "Starting",
            Status::Running => "Online",
            Status::Stopping => "Stopping",
        }
    }

    pub fn color(&self) -> egui::Color32 {
        match self {
            Status::Stopped => theme::MUTED,
            Status::Starting => theme::AMBER,
            Status::Running => theme::ACCENT,
            Status::Stopping => theme::AMBER,
        }
    }

    pub fn is_active(&self) -> bool {
        !matches!(self, Status::Stopped)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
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

#[derive(Clone)]
pub struct Player {
    pub name: String,
    pub joined: String,
}

/// A live player name is one token. Chat prefixes and other rendered text must
/// never be mistaken for a player that a command can target.
pub fn one_token_player_name(name: &str) -> bool {
    !name.is_empty() && !name.chars().any(char::is_whitespace)
}

/// The exact server replies to `whitelist on/off`. Chat lines and plugin text
/// can contain the same words, so they must not confirm the command.
fn whitelist_reply(text: &str) -> bool {
    let message = text.rsplit_once("]: ").map_or(text, |(_, message)| message);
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

#[derive(Clone, Debug, PartialEq, Eq)]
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
    pub crashed: bool,
    pub user_stopped: bool,
    pub exit_note: Option<String>,
    pub started_at: Option<Instant>,
    pub stopped_at: Option<Instant>,
    pub child: Option<Child>,
    /// A trait object so tests can capture what the queue sends without a JVM.
    pub stdin: Option<Box<dyn Write + Send>>,
    /// Config the current/last process was launched with.
    pub started_with: Option<ServerConfig>,
    /// Bumped on every launch and kill so an older waiter thread cannot start
    /// watching a child that replaced the one it was created for.
    pub generation: u64,
    pub next_log_seq: u64,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            logs: VecDeque::new(),
            captures: HashMap::new(),
            next_capture_id: 1,
            status: Status::Stopped,
            players: Vec::new(),
            crashed: false,
            user_stopped: false,
            exit_note: None,
            started_at: None,
            stopped_at: None,
            child: None,
            stdin: None,
            started_with: None,
            generation: 0,
            // Start at 1 so `last_log_seq() == 0` means "nothing logged yet"
            // and a zero cursor includes the very first line.
            next_log_seq: 1,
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
        let mut g = self.lock();
        push_line(
            &mut g,
            LogLine {
                text: text.into(),
                kind,
                seq: 0,
                history: false,
            },
        );
        drop(g);
        self.bump();
    }

    /// Appends output from the server process and reacts to the events it reports.
    fn ingest(&self, raw: &str) {
        let text = strip_ansi(raw);
        let mut g = self.lock();
        let kind = classify(&text);

        if g.status == Status::Starting && text.contains("Done (") {
            g.status = Status::Running;
        }
        if text.contains("Stopping the server") || text.contains("Stopping server") {
            if g.status.is_active() {
                g.status = Status::Stopping;
            }
        }
        if let Some((_, msg)) = text.rsplit_once("]: ") {
            if let Some(name) = msg.strip_suffix(" joined the game") {
                let name = name.trim();
                if one_token_player_name(name) && !g.players.iter().any(|p| p.name == name) {
                    g.players.push(Player {
                        name: name.to_string(),
                        joined: chrono::Local::now().format("%H:%M:%S").to_string(),
                    });
                }
            } else if let Some(name) = msg.strip_suffix(" left the game") {
                let name = name.trim();
                g.players.retain(|p| p.name != name);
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
    Ok(tail_lines(
        &text,
        max_lines,
        discard_partial_first,
        discard_unterminated_last,
    ))
}

fn tail_lines(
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

fn classify(text: &str) -> LogKind {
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

fn strip_ansi(text: &str) -> String {
    if !text.contains('\u{1b}') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Snapshot the UI reads each frame, refreshed only when the underlying state changes.
pub struct Cache {
    pub status: Status,
    pub logs: Vec<LogLine>,
    pub players: Vec<Player>,
    pub crashed: bool,
    pub exit_note: Option<String>,
    pub started_at: Option<Instant>,
    pub stopped_at: Option<Instant>,
}

/// The exact argument list handed to Java. Pro mode can replace the whole
/// list; it is split into arguments, never passed to a shell. Forge/NeoForge
/// use the installer-generated args file instead of `-jar` in normal mode.
pub(crate) fn launch_arguments(cfg: &ServerConfig) -> Result<Vec<String>, String> {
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
) -> Result<std::process::Command, String> {
    let args = launch_arguments(cfg)?;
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
pub fn command_preview(java: &str, cfg: &ServerConfig) -> Result<String, String> {
    let args = launch_arguments(cfg)?;
    let mut text = quote_for_display(java);
    for arg in args {
        text.push(' ');
        text.push_str(&quote_for_display(&arg));
    }
    Ok(text)
}

pub struct Runtime {
    pub shared: Arc<Shared>,
    cached_rev: u64,
    pub cache: Cache,
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // Never leave a server process behind when the panel (or a test) goes away.
        let mut inner = self.shared.lock();
        inner.user_stopped = true;
        inner.generation = inner.generation.wrapping_add(1);
        if let Some(child) = inner.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            status: Status::Stopped,
            logs: Vec::new(),
            players: Vec::new(),
            crashed: false,
            exit_note: None,
            started_at: None,
            stopped_at: None,
        }
    }
}

impl Runtime {
    pub fn new(ctx: &egui::Context) -> Self {
        let shared = Shared::new();
        shared.set_ctx(ctx);
        Self {
            shared,
            cached_rev: 0,
            cache: Cache::default(),
        }
    }

    pub fn refresh(&mut self) {
        let rev = self.shared.rev();
        if rev == self.cached_rev {
            return;
        }
        self.cached_rev = rev;
        let g = self.shared.lock();
        self.cache.status = g.status;
        self.cache.players = g.players.clone();
        self.cache.crashed = g.crashed;
        self.cache.exit_note = g.exit_note.clone();
        self.cache.started_at = g.started_at;
        self.cache.stopped_at = g.stopped_at;
        let skip = g.logs.len().saturating_sub(VISIBLE_LOGS);
        self.cache.logs = g.logs.iter().skip(skip).cloned().collect();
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
        mut scan: impl FnMut(&LogLine) -> Option<T>,
    ) -> Option<T> {
        let g = self.shared.lock();
        g.captures
            .get(&id)?
            .iter()
            .filter(|line| line.seq > after_seq)
            .find_map(|line| scan(line))
    }

    /// Fallback for manually restored command state that has no capture id.
    /// Real sends always use a capture.
    pub fn scan_since<T>(
        &self,
        after_seq: u64,
        mut scan: impl FnMut(&LogLine) -> Option<T>,
    ) -> Option<T> {
        let g = self.shared.lock();
        g.logs
            .iter()
            .filter(|line| line.seq > after_seq)
            .find_map(|line| scan(line))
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

    /// OS id of the server process, if one is attached.
    pub fn pid(&self) -> Option<u32> {
        self.shared.lock().child.as_ref().map(|child| child.id())
    }

    /// Config the current/last process was launched with (not the current draft).
    pub fn started_with(&self) -> Option<ServerConfig> {
        self.shared.lock().started_with.clone()
    }

    pub fn uptime_secs(&self) -> Option<u64> {
        match self.cache.status {
            Status::Stopped => None,
            _ => self.cache.started_at.map(|t| t.elapsed().as_secs()),
        }
    }

    pub fn start(&self, cfg: &ServerConfig, java: &str) -> Result<(), String> {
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

        let mut cmd = launch_command(java, cfg)?;
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Could not launch Java ({java}): {e}"))?;

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let generation;
        {
            let mut g = self.shared.lock();
            g.stdin = child
                .stdin
                .take()
                .map(|stdin| Box::new(stdin) as Box<dyn Write + Send>);
            g.child = Some(child);
            g.status = Status::Starting;
            g.crashed = false;
            g.user_stopped = false;
            g.exit_note = None;
            g.started_at = Some(Instant::now());
            g.stopped_at = None;
            g.started_with = Some(cfg.clone());
            g.generation = g.generation.wrapping_add(1);
            generation = g.generation;
            g.players.clear();
            // A new process replaces latest.log. Output left from the previous
            // run must not anchor the new run's file tail.
            for line in g.logs.iter_mut() {
                line.history = true;
            }
            let cmd_line = command_preview(java, cfg)
                .unwrap_or_else(|error| format!("Could not build the launch command: {error}"));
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
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    shared.push(LogKind::Error, strip_ansi(&line));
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
                    g.status = Status::Stopped;
                    g.stopped_at = Some(Instant::now());
                    g.players.clear();
                    let crashed = !g.user_stopped && !status.success();
                    g.crashed = crashed;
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
                    g.status = Status::Stopped;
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

    pub fn stop(&self) -> StopOutcome {
        let mut g = self.shared.lock();
        // This check is deliberately under the same lock as the write and
        // transition. A server that stopped after the caller's earlier status
        // check is reported as NotRunning, never as an accepted stop.
        if !g.status.is_active() {
            return StopOutcome::NotRunning;
        }
        g.user_stopped = true;
        // Write the real graceful-stop command even when a test has no child
        // process behind the stdin recorder. Production normally has a child
        // here; a simulated/headless runtime still gets the protocol bytes.
        let write = if let Some(stdin) = g.stdin.as_mut() {
            writeln!(stdin, "stop")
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
            return StopOutcome::Failed(error);
        }
        if g.child.is_none() {
            // Nothing to signal: do not get stuck in "Stopping".
            g.status = Status::Stopped;
            g.stopped_at = Some(Instant::now());
            drop(g);
            self.shared.bump();
            return StopOutcome::Sent;
        }
        g.status = Status::Stopping;
        push_line(
            &mut g,
            LogLine {
                text: "Sending stop command ...".to_string(),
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
        g.user_stopped = true;
        // The waiter for this child must not mistake a later launch for its own.
        g.generation = g.generation.wrapping_add(1);
        if let Some(mut child) = g.child.take() {
            self.shared.kills.fetch_add(1, Ordering::SeqCst);
            g.stdin = None;
            let _ = child.kill();
            let _ = child.wait();
            g.status = Status::Stopped;
            g.stopped_at = Some(Instant::now());
            g.players.clear();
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
        drop(g);
        self.shared.bump();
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
                    text: text.clone(),
                    kind: classify(text),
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
            dir: dir.clone(),
            jar: "server.jar".to_string(),
            launch_args: String::new(),
            version: entry.id.clone(),
            software: "Vanilla".to_string(),
            memory_min_mb: 1024,
            memory_max_mb: 2048,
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
        runtime.start(&cfg, &java).expect("start server");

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
            dir: dir.clone(),
            jar: "server.jar".to_string(),
            launch_args: String::new(),
            version: "1.21.4".to_string(),
            software: "Paper".to_string(),
            memory_min_mb: 1024,
            memory_max_mb: 2048,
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
        runtime.start(&cfg, &java).expect("start Paper server");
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
            dir: dir.clone(),
            jar: "server.jar".to_string(),
            launch_args: String::new(),
            version: entry.id.clone(),
            software: "Vanilla".to_string(),
            memory_min_mb: 1024,
            memory_max_mb: 2048,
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
        runtime.start(&cfg, &java).expect("start server");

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

    fn args(config: &ServerConfig) -> Vec<String> {
        launch_command("java", config)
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
        let args = args(&cfg);
        assert!(args.contains(&"-Xms1024M".to_string()));
        assert!(args.contains(&"-Xmx2048M".to_string()));
        assert!(args.contains(&"-XX:+UseG1GC".to_string()));
        assert!(args.contains(&format!("@{}", cfg.launch_args)));
        assert!(!args.contains(&"-jar".to_string()));
        assert_eq!(args.last().map(String::as_str), Some("--nogui"));
    }

    #[test]
    fn a_jar_server_still_uses_the_normal_launch_form() {
        let cfg = config();
        let args = args(&cfg);
        let jar = args.iter().position(|arg| arg == "-jar").expect("-jar");
        assert_eq!(args.get(jar + 1).map(String::as_str), Some("server.jar"));
    }

    #[test]
    fn pro_override_is_previewed_and_executed_as_an_argument_list() {
        let mut cfg = config();
        cfg.pro_mode = true;
        cfg.pro_launch_override =
            "-Xms2G -Xmx3G \"-Dname=My Pro Server\" -jar \"my server.jar\" nogui".to_string();
        let args = args(&cfg);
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
        let preview = command_preview("C:\\Java\\bin\\java.exe", &cfg).unwrap();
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
            .start(&cfg, &helper.to_string_lossy())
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
        let _ = std::env::remove_var("CRAFTHOST_PRO_ARGS");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_pro_override_is_reported_before_spawn() {
        let mut cfg = config();
        cfg.pro_mode = true;
        cfg.pro_launch_override = "-jar \"unclosed".to_string();
        assert!(launch_command("java", &cfg).is_err());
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
