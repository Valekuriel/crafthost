//! Interactive terminal interface.
//!
//! It uses the same `App` instance and server actions as the desktop app. The
//! only terminal-specific code is raw key input, ANSI painting and the menu.

use std::collections::HashMap;
use std::io::{self, IsTerminal, Read, Write};
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use crate::app::App;
use crate::backup;
use crate::cli::{self, Failure};
use crate::minecraft::Properties;
use crate::model::AppConfig;
use crate::motd;
use crate::runtime::{read_log_tail, Status};

const RESET: &str = "\x1b[0m";

/// A console-program child started without its own console window.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const DESKTOP_ENTRY: &str = "Open desktop";

/// Header, two dividers, the message row, the job row and the footer. The
/// rest of the screen belongs to the current screen's content.
const FIXED_ROWS: usize = 6;
const MIN_COLUMNS: usize = 60;
const MIN_ROWS: usize = 15;
/// A paste cannot make the editor grow without a limit.
const MOTD_INPUT_LIMIT: usize = 512;
/// The server action that opens the MOTD editor.
const MOTD_ACTION: usize = 3;
/// The list column never grows past the old 62 cells, even on a wide window.
const MAX_FRAME_WIDTH: usize = 62;
const ENTER_SCREEN: &str = "\x1b[?1049h\x1b[?25l\x1b[2J\x1b[H";
const LEAVE_SCREEN: &str = "\x1b[0m\x1b[?25h\x1b[?1049l";

pub fn run(out: &mut dyn Write, _err: &mut dyn Write) -> Result<(), Failure> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(Failure::hint(
            "the terminal interface needs an interactive terminal.",
            "Run crafthost --help when you need plain output.",
        ));
    }
    let mut terminal = Terminal::enter(out)?;
    restore_on_unwind(&mut terminal, out, |out| {
        let mut app = App::with_config(&egui::Context::default(), AppConfig::load());
        let data_dir = crate::model::data_dir();
        cli::load_cli_identity(&mut app, &data_dir)?;
        let mut view = View {
            screen: Screen::Main,
            selected: 0,
            action: 0,
            message: None,
            dirty: true,
            painted: Vec::new(),
            motd: None,
        };
        let keys = spawn_reader();
        let mut data = DataLoader::new();
        event_loop(app, &mut view, &keys, &mut data, out)
    })
}

/// Runs the session and restores the screen even when the body panics. The
/// panic is re-raised after the restore, so the process still reports it.
fn restore_on_unwind<T>(
    terminal: &mut Terminal,
    out: &mut dyn Write,
    body: impl FnOnce(&mut dyn Write) -> T,
) -> T {
    let result = catch_unwind(AssertUnwindSafe(|| body(out)));
    terminal.restore(out);
    match result {
        Ok(value) => value,
        Err(payload) => resume_unwind(payload),
    }
}

fn enter_screen(out: &mut dyn Write) {
    let _ = write!(out, "{ENTER_SCREEN}");
    let _ = out.flush();
}

fn leave_screen(out: &mut dyn Write) {
    let _ = write!(out, "{LEAVE_SCREEN}");
    let _ = out.flush();
}

struct View {
    screen: Screen,
    selected: usize,
    action: usize,
    message: Option<(String, bool)>,
    dirty: bool,
    /// The last frame, used to repaint only rows that changed.
    painted: Vec<String>,
    /// The editor draft while `screen` is `Screen::Motd`.
    motd: Option<MotdDraft>,
}

/// The one-line MOTD draft. `input` keeps raw bytes so a terminal's UTF-8
/// section sign arrives intact; it is always shown through a lossy string.
struct MotdDraft {
    server_id: String,
    current: String,
    input: Vec<u8>,
}

struct Terminal {
    #[cfg(unix)]
    saved: Option<String>,
    #[cfg(windows)]
    input_mode: Option<u32>,
    #[cfg(windows)]
    output_mode: Option<u32>,
}

impl Terminal {
    fn enter(out: &mut dyn Write) -> Result<Self, Failure> {
        #[cfg(unix)]
        {
            let saved = std::process::Command::new("stty")
                .arg("-g")
                .stdin(std::process::Stdio::inherit())
                .output()
                .ok()
                .filter(|output| output.status.success())
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
                .filter(|saved| !saved.is_empty());
            let Some(saved) = saved else {
                return Err(Failure::hint(
                    "could not read the terminal settings.",
                    "Run crafthost --help for the plain command list.",
                ));
            };
            let status = std::process::Command::new("stty")
                .args(["raw", "-echo"])
                .status();
            if !matches!(status, Ok(status) if status.success()) {
                let _ = std::process::Command::new("stty").arg(&saved).status();
                return Err(Failure::hint(
                    "could not put the terminal into interactive mode.",
                    "Run crafthost --help for the plain command list.",
                ));
            }
            enter_screen(out);
            Ok(Self { saved: Some(saved) })
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Console::{
                GetConsoleMode, GetStdHandle, SetConsoleMode, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT,
                ENABLE_PROCESSED_INPUT, ENABLE_VIRTUAL_TERMINAL_INPUT,
                ENABLE_VIRTUAL_TERMINAL_PROCESSING, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
            };
            let mut input_mode = 0u32;
            let mut output_mode = 0u32;
            let input = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
            let output = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
            let ok = unsafe {
                GetConsoleMode(input, &mut input_mode) != 0
                    && GetConsoleMode(output, &mut output_mode) != 0
            };
            if !ok {
                return Err(Failure::hint(
                    "could not read the Windows console mode.",
                    "Run crafthost --help for the plain command list.",
                ));
            }
            let new_input = (input_mode
                & !(ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT))
                | ENABLE_VIRTUAL_TERMINAL_INPUT;
            let new_output = output_mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
            let changed = unsafe {
                SetConsoleMode(input, new_input) != 0 && SetConsoleMode(output, new_output) != 0
            };
            if !changed {
                // Put back both old modes; this is safe even if only one was set.
                unsafe {
                    let _ = SetConsoleMode(input, input_mode);
                    let _ = SetConsoleMode(output, output_mode);
                }
                return Err(Failure::hint(
                    "could not put the Windows console into interactive mode.",
                    "Run crafthost --help for the plain command list.",
                ));
            }
            enter_screen(out);
            Ok(Self {
                input_mode: Some(input_mode),
                output_mode: Some(output_mode),
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(Failure::new(
                "the terminal interface is not supported on this system.",
            ))
        }
    }

    fn restore(&mut self, out: &mut dyn Write) {
        leave_screen(out);
        self.restore_modes();
    }

    /// Puts the console back without writing to it. `Drop` uses this when a
    /// second panic unwinds past the normal restore path.
    fn restore_modes(&mut self) {
        #[cfg(unix)]
        if let Some(saved) = self.saved.take() {
            let _ = std::process::Command::new("stty").arg(saved).status();
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Console::{
                GetStdHandle, SetConsoleMode, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
            };
            unsafe {
                if let Some(mode) = self.input_mode.take() {
                    let _ = SetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), mode);
                }
                if let Some(mode) = self.output_mode.take() {
                    let _ = SetConsoleMode(GetStdHandle(STD_OUTPUT_HANDLE), mode);
                }
            }
        }
    }

    #[cfg(test)]
    fn fake() -> Self {
        Self {
            #[cfg(unix)]
            saved: None,
            #[cfg(windows)]
            input_mode: None,
            #[cfg(windows)]
            output_mode: None,
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.restore_modes();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Size {
    columns: usize,
    rows: usize,
}

impl Size {
    fn usable(self) -> bool {
        self.columns >= MIN_COLUMNS && self.rows >= MIN_ROWS
    }

    fn frame_width(self) -> usize {
        self.columns.min(MAX_FRAME_WIDTH)
    }
}

/// The visible window, not the console's scrollback buffer. Windows and Linux
/// answer this directly; a test or a redirected handle falls back to 80x24.
fn terminal_size() -> Size {
    #[cfg(windows)]
    if let Some(size) = windows_size() {
        return size;
    }
    #[cfg(target_os = "linux")]
    if let Some(size) = linux_size() {
        return size;
    }
    env_size().unwrap_or(Size {
        columns: 80,
        rows: 24,
    })
}

fn env_size() -> Option<Size> {
    let columns = std::env::var("COLUMNS").ok()?.parse().ok()?;
    let rows = std::env::var("LINES").ok()?.parse().ok()?;
    (columns > 0 && rows > 0).then_some(Size { columns, rows })
}

#[cfg(windows)]
fn windows_size() -> Option<Size> {
    use windows_sys::Win32::System::Console::{
        GetConsoleScreenBufferInfo, GetStdHandle, CONSOLE_SCREEN_BUFFER_INFO, STD_OUTPUT_HANDLE,
    };
    let mut info = unsafe { std::mem::zeroed::<CONSOLE_SCREEN_BUFFER_INFO>() };
    let ok = unsafe { GetConsoleScreenBufferInfo(GetStdHandle(STD_OUTPUT_HANDLE), &mut info) };
    if ok == 0 {
        return None;
    }
    let columns = (i32::from(info.srWindow.Right) - i32::from(info.srWindow.Left) + 1).max(0);
    let rows = (i32::from(info.srWindow.Bottom) - i32::from(info.srWindow.Top) + 1).max(0);
    (columns > 0 && rows > 0).then_some(Size {
        columns: columns as usize,
        rows: rows as usize,
    })
}

#[cfg(target_os = "linux")]
fn linux_size() -> Option<Size> {
    let mut size = unsafe { std::mem::zeroed::<libc::winsize>() };
    let ok = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut size) };
    (ok == 0 && size.ws_col > 0 && size.ws_row > 0).then_some(Size {
        columns: usize::from(size.ws_col),
        rows: usize::from(size.ws_row),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Screen {
    Main,
    Server(String),
    Logs(String),
    Backups(String),
    Motd(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum LoadScreen {
    Main,
    Server,
    Logs(String),
    Backups(String),
}

impl From<&Screen> for LoadScreen {
    fn from(screen: &Screen) -> Self {
        match screen {
            Screen::Main => Self::Main,
            Screen::Server(_) => Self::Server,
            Screen::Logs(id) => Self::Logs(id.clone()),
            Screen::Backups(id) => Self::Backups(id.clone()),
            // The editor reads its own small properties file on entry.
            Screen::Motd(_) => Self::Server,
        }
    }
}

#[derive(Clone, Debug)]
enum LogState {
    Lines(Vec<String>),
    Missing,
    Error(String),
}

#[derive(Clone, Debug, Default)]
struct BackupRow {
    name: String,
    created: String,
    size: u64,
}

#[derive(Clone, Debug, Default)]
struct Loaded {
    screen: Option<LoadScreen>,
    ports: HashMap<String, u16>,
    log: Option<LogState>,
    backups: Vec<BackupRow>,
}

struct LoadRequest {
    screen: LoadScreen,
    servers: Vec<(String, PathBuf)>,
    active: bool,
}

/// Disk reads for ports, logs and backups happen on this worker. The input and
/// draw paths only look at the last finished snapshot.
struct DataLoader {
    requests: Sender<LoadRequest>,
    loaded: Receiver<Loaded>,
    latest: Loaded,
    last_request: Instant,
    last_screen: Option<LoadScreen>,
}

impl DataLoader {
    fn new() -> Self {
        let (requests, request_rx) = mpsc::channel::<LoadRequest>();
        let (loaded_tx, loaded) = mpsc::channel::<Loaded>();
        std::thread::Builder::new()
            .name("crafthost-tui-data".to_string())
            .spawn(move || {
                while let Ok(request) = request_rx.recv() {
                    if loaded_tx.send(load_data(&request)).is_err() {
                        return;
                    }
                }
            })
            .ok();
        Self {
            requests,
            loaded,
            latest: Loaded::default(),
            last_request: Instant::now() - Duration::from_secs(1),
            last_screen: None,
        }
    }

    /// Returns true when a new snapshot arrived. A request is sent on a screen
    /// change and every half second while an open screen needs fresh data.
    fn tick(&mut self, app: &App, screen: &Screen) -> bool {
        let mut changed = false;
        while let Ok(loaded) = self.loaded.try_recv() {
            self.latest = loaded;
            changed = true;
        }
        let target = LoadScreen::from(screen);
        let screen_changed = self.last_screen.as_ref() != Some(&target);
        if screen_changed || self.last_request.elapsed() >= Duration::from_millis(500) {
            let active = match screen {
                Screen::Logs(id) => app.live_status_of(id).is_active(),
                _ => false,
            };
            let servers = app
                .cfg
                .servers
                .iter()
                .filter(|server| app.can_view_server(&server.id))
                .map(|server| (server.id.clone(), server.dir.clone()))
                .collect();
            let _ = self.requests.send(LoadRequest {
                screen: target.clone(),
                servers,
                active,
            });
            self.last_screen = Some(target);
            self.last_request = Instant::now();
        }
        changed
    }

    fn is_loaded(&self, screen: &Screen) -> bool {
        self.latest.screen.as_ref() == Some(&LoadScreen::from(screen))
    }
}

fn load_data(request: &LoadRequest) -> Loaded {
    let ports = request
        .servers
        .iter()
        .map(|(id, dir)| (id.clone(), Properties::load(dir).port()))
        .collect();
    let mut loaded = Loaded {
        screen: Some(request.screen.clone()),
        ports,
        log: None,
        backups: Vec::new(),
    };
    match &request.screen {
        LoadScreen::Logs(id) => {
            let Some((_, dir)) = request.servers.iter().find(|(server, _)| server == id) else {
                loaded.log = Some(LogState::Missing);
                return loaded;
            };
            let path = dir.join("logs").join("latest.log");
            loaded.log = Some(match read_log_tail(&path, 18, request.active) {
                Ok(lines) => LogState::Lines(lines),
                Err(error) if error.kind() == io::ErrorKind::NotFound => LogState::Missing,
                Err(error) => LogState::Error(error.to_string()),
            });
        }
        LoadScreen::Backups(id) => {
            if let Some((_, dir)) = request.servers.iter().find(|(server, _)| server == id) {
                loaded.backups = backup::list(dir)
                    .into_iter()
                    .map(|entry| BackupRow {
                        name: entry.name,
                        created: entry.created,
                        size: entry.size,
                    })
                    .collect();
            }
        }
        LoadScreen::Main | LoadScreen::Server => {}
    }
    loaded
}

fn event_loop(
    mut app: App,
    view: &mut View,
    keys: &Receiver<u8>,
    data: &mut DataLoader,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let mut escape: Vec<u8> = Vec::new();
    let mut escape_at: Option<Instant> = None;
    let mut last_poll = Instant::now() - Duration::from_millis(250);
    let mut last_remote_poll = Instant::now();
    let mut size = terminal_size();
    let mut painted_size: Option<Size> = None;
    loop {
        // A resize must not wait for a key. Reading the visible window here
        // also means the footer follows the last row on every frame.
        let current = terminal_size();
        if current != size {
            size = current;
            view.dirty = true;
        }
        // A key marks the view dirty below; the next pass paints it before any
        // poll can run, so the highlight moves at once.
        if view.dirty {
            let lines = frame(
                &app,
                data,
                &view.screen,
                view.selected,
                view.action,
                view.message.as_ref(),
                view.motd.as_ref(),
                size,
            );
            paint(
                out,
                &mut view.painted,
                &lines,
                size,
                painted_size != Some(size),
            )?;
            painted_size = Some(size);
            view.dirty = false;
        }
        // Runtime and job polling is off the input and draw paths. It runs at
        // most four times a second and only marks the view for a diff check.
        if last_poll.elapsed() >= Duration::from_millis(250) {
            app.cli_poll();
            if last_remote_poll.elapsed() >= Duration::from_secs(1) {
                app.refresh_remote_servers();
                last_remote_poll = Instant::now();
            }
            last_poll = Instant::now();
            view.dirty = true;
        }
        if data.tick(&app, &view.screen) {
            view.dirty = true;
        }
        // Paint now instead of waiting for the key timeout.
        if view.dirty {
            continue;
        }
        // The reader thread blocks on stdin. A key normally wakes this at once;
        // the short timeout only finishes a bare Escape sequence.
        match keys.recv_timeout(Duration::from_millis(16)) {
            Ok(byte) => {
                let key = collect_key(byte, &mut escape, &mut escape_at);
                let Some(key) = key else { continue };
                let (quit, changed) = apply_key(&mut app, view, key);
                if quit {
                    return Ok(());
                }
                if changed {
                    // Draw in this iteration, without waiting for a poll tick.
                    view.dirty = true;
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if escape_at.is_some_and(|at| at.elapsed() > Duration::from_millis(40)) {
                    escape.clear();
                    escape_at = None;
                    if escape_timeout(view) {
                        return Ok(());
                    }
                    view.dirty = true;
                }
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

/// Returns `(quit, changed)`. This function touches memory only.
fn apply_key(app: &mut App, view: &mut View, key: Key) -> (bool, bool) {
    if let Screen::Motd(id) = view.screen.clone() {
        return apply_motd_key(app, view, &id, key);
    }
    match key {
        Key::Quit => (true, false),
        Key::Char(b'q') => (true, false),
        Key::Char(b'r') => (false, true),
        Key::Char(_) => (false, false),
        Key::Up => match view.screen {
            Screen::Main => {
                let next = view.selected.saturating_sub(1);
                let changed = next != view.selected;
                view.selected = next;
                (false, changed)
            }
            _ => {
                let next = view.action.saturating_sub(1);
                let changed = next != view.action;
                view.action = next;
                (false, changed)
            }
        },
        Key::Down => match view.screen {
            Screen::Main => {
                let len = main_len(app) + 1;
                let changed = view.selected + 1 < len;
                if changed {
                    view.selected += 1;
                }
                (false, changed)
            }
            _ => {
                let len = action_len(&view.screen);
                let changed = view.action + 1 < len;
                if changed {
                    view.action += 1;
                }
                (false, changed)
            }
        },
        Key::Enter => {
            if handle_enter(app, view) {
                return (true, false);
            }
            view.action = 0;
            (false, true)
        }
        Key::Back => match view.screen {
            Screen::Main => (true, false),
            _ => {
                view.screen = Screen::Main;
                view.action = 0;
                (false, true)
            }
        },
        Key::Ignore => (false, false),
    }
}

/// Keys inside the MOTD editor. Text goes into the one-line draft; Enter saves
/// and a bare Escape cancels in the event loop. `Ctrl+C` still quits.
fn apply_motd_key(app: &mut App, view: &mut View, id: &str, key: Key) -> (bool, bool) {
    match key {
        Key::Quit => (true, false),
        Key::Char(byte) => {
            let Some(draft) = view.motd.as_mut().filter(|draft| draft.server_id == id) else {
                return (false, false);
            };
            if draft.input.len() >= MOTD_INPUT_LIMIT {
                return (false, false);
            }
            draft.input.push(byte);
            (false, true)
        }
        Key::Back => {
            let Some(draft) = view.motd.as_mut().filter(|draft| draft.server_id == id) else {
                return (false, false);
            };
            let mut len = draft.input.len();
            while len > 0 {
                len -= 1;
                if draft.input[len] & 0xC0 != 0x80 {
                    draft.input.truncate(len);
                    break;
                }
            }
            (false, true)
        }
        Key::Enter => {
            let Some(draft) = view.motd.as_ref().filter(|draft| draft.server_id == id) else {
                view.message = Some(("The MOTD editor is not ready.".to_string(), true));
                return (false, true);
            };
            let input = String::from_utf8_lossy(&draft.input).to_string();
            let value = match motd::from_editor_line(&input) {
                Ok(value) => value,
                Err(error) => {
                    view.message = Some((error, true));
                    return (false, true);
                }
            };
            if let Err(error) = cli::require_control(app, id) {
                view.message = Some((error.message, true));
                return (false, true);
            }
            let Some(dir) = app.cfg.find(id).map(|server| server.dir.clone()) else {
                view.message = Some(("This server is no longer configured.".to_string(), true));
                return (false, true);
            };
            match motd::save_to(&dir, &value) {
                Ok(()) => {
                    view.screen = Screen::Server(id.to_string());
                    view.action = MOTD_ACTION;
                    view.motd = None;
                    view.message = Some((
                        "MOTD saved. Restart the server to show it.".to_string(),
                        false,
                    ));
                }
                Err(error) => view.message = Some((error, true)),
            }
            (false, true)
        }
        _ => (false, false),
    }
}

/// Leaves the editor without touching server.properties. The saved MOTD is
/// still the current one on the server screen.
fn cancel_motd(view: &mut View) {
    if let Screen::Motd(id) = &view.screen {
        view.screen = Screen::Server(id.clone());
        view.action = MOTD_ACTION;
        view.motd = None;
        view.message = Some(("MOTD not saved.".to_string(), false));
    }
}

/// Resolves a pending Escape after the sequence timeout. Returns true when the
/// whole menu should close. A bare Escape on the main screen leaves the menu;
/// elsewhere it goes back one screen, as the footer promises.
fn escape_timeout(view: &mut View) -> bool {
    match view.screen.clone() {
        Screen::Main => true,
        Screen::Motd(_) => {
            cancel_motd(view);
            false
        }
        _ => {
            view.screen = Screen::Main;
            view.action = 0;
            false
        }
    }
}

/// Turns terminal bytes into one key. Linux terminals send CSI arrows
/// (`ESC [ A`); xterm in application cursor mode, tmux and SSH send
/// (`ESC O A`). Both must move the selection.
fn collect_key(byte: u8, escape: &mut Vec<u8>, escape_at: &mut Option<Instant>) -> Option<Key> {
    if byte == 0x03 {
        escape.clear();
        *escape_at = None;
        return Some(Key::Quit);
    }
    if escape.is_empty() {
        return match byte {
            0x1b => {
                escape.push(byte);
                *escape_at = Some(Instant::now());
                None
            }
            b'\r' | b'\n' => Some(Key::Enter),
            0x7f | 0x08 => Some(Key::Back),
            byte if byte >= 0x20 => Some(Key::Char(byte)),
            _ => Some(Key::Ignore),
        };
    }
    escape.push(byte);
    let key = match escape.as_slice() {
        [0x1b, b'A'] | [0x1b, b'[', b'A'] | [0x1b, b'O', b'A'] => Some(Key::Up),
        [0x1b, b'B'] | [0x1b, b'[', b'B'] | [0x1b, b'O', b'B'] => Some(Key::Down),
        [0x1b, b'[', ..] | [0x1b, b'O', ..] => {
            // A complete CSI/SS3 sequence ends in 0x40..=0x7e. Anything
            // shorter is still arriving, so the next byte is waited for.
            let last = escape.last().copied().unwrap_or(0);
            (escape.len() >= 3 && (0x40..=0x7e).contains(&last)).then_some(Key::Ignore)
        }
        // Escape followed by an unrelated byte: a different key, not a
        // cursor sequence. The byte is not text because Escape started it.
        [0x1b, _] => Some(Key::Ignore),
        _ => Some(Key::Ignore),
    };
    if key.is_some() {
        escape.clear();
        *escape_at = None;
    }
    key
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Quit,
    Up,
    Down,
    Enter,
    Back,
    Char(u8),
    Ignore,
}

fn visible_servers(app: &App) -> Vec<&crate::model::ServerConfig> {
    app.cfg
        .servers
        .iter()
        .filter(|server| app.can_view_server(&server.id))
        .collect()
}

fn main_len(app: &App) -> usize {
    visible_servers(app).len()
}

fn action_len(screen: &Screen) -> usize {
    match screen {
        Screen::Main => 0,
        Screen::Server(_) => 8,
        Screen::Logs(_) => 0,
        Screen::Backups(_) => 2,
        Screen::Motd(_) => 0,
    }
}

/// Returns true when the whole TUI should close.
fn handle_enter(app: &mut App, view: &mut View) -> bool {
    let screen = view.screen.clone();
    match screen {
        Screen::Main => {
            if let Some(id) = visible_servers(app)
                .get(view.selected)
                .map(|server| server.id.clone())
            {
                if app.server_is_remote(&id) {
                    app.load_server(&id);
                }
                view.screen = Screen::Server(id);
            } else {
                match spawn_desktop() {
                    Ok(()) => return true,
                    Err(error) => view.message = Some((error, true)),
                }
            }
            false
        }
        Screen::Server(id) => {
            let name = app
                .cfg
                .find(&id)
                .map(|server| server.name.clone())
                .unwrap_or_else(|| id.clone());
            match view.action {
                0 => {
                    if let Err(error) = cli::require_control(app, &id) {
                        view.message = Some((error.message, true));
                        return false;
                    }
                    app.action_error = None;
                    if app.live_status_of(&id).is_active() {
                        app.stop_server(&id);
                        view.message = Some(match app.action_error.take() {
                            Some(error) => (error, true),
                            None => (format!("Stopping {name}..."), false),
                        });
                    } else {
                        app.log_audit(
                            crate::audit::action::SERVER_START,
                            name.clone(),
                            "Start requested",
                        );
                        app.start_server_with_firewall(&id, false);
                        view.message = Some(match app.action_error.take() {
                            Some(error) => (error, true),
                            None => (format!("Starting {name}..."), false),
                        });
                    }
                }
                1 => {
                    if let Err(error) = cli::require_control(app, &id) {
                        view.message = Some((error.message, true));
                        return false;
                    }
                    app.action_error = None;
                    let (text, error) = match app.restart_server(&id) {
                        crate::schedule::RestartResult::Completed => {
                            (format!("Restarting {name}..."), false)
                        }
                        crate::schedule::RestartResult::AbortedNotRunning => {
                            (format!("{name} is not running."), true)
                        }
                        crate::schedule::RestartResult::Failed(error) => (error, true),
                    };
                    view.message = Some((text, error));
                }
                2 => view.screen = Screen::Logs(id),
                MOTD_ACTION => open_motd(app, view, &id),
                4 => {
                    if let Err(error) = cli::require_control(app, &id) {
                        view.message = Some((error.message, true));
                        return false;
                    }
                    app.action_error = None;
                    app.create_backup(&id);
                    view.message = Some(match app.action_error.take() {
                        Some(error) => (error, true),
                        None => (format!("Backing up {name}..."), false),
                    });
                }
                5 => view.screen = Screen::Backups(id),
                6 => {
                    if cli::display_available() {
                        match spawn_desktop() {
                            Ok(()) => return true,
                            Err(error) => view.message = Some((error, true)),
                        }
                    } else {
                        view.message = Some(("The desktop app needs a display.".to_string(), true));
                    }
                }
                _ => view.screen = Screen::Main,
            }
            false
        }
        Screen::Backups(id) => {
            if view.action == 0 {
                if let Err(error) = cli::require_control(app, &id) {
                    view.message = Some((error.message, true));
                    return false;
                }
                let name = app
                    .cfg
                    .find(&id)
                    .map(|server| server.name.clone())
                    .unwrap_or_else(|| id.clone());
                app.action_error = None;
                app.create_backup(&id);
                view.message = Some(match app.action_error.take() {
                    Some(error) => (error, true),
                    None => (format!("Backing up {name}..."), false),
                });
            } else {
                view.screen = Screen::Main;
            }
            false
        }
        Screen::Logs(_) | Screen::Motd(_) => false,
    }
}

/// Loads the current MOTD and turns it into the editor's one-line form. The
/// draft is only written to server.properties when the user presses Enter.
fn open_motd(app: &App, view: &mut View, id: &str) {
    if let Err(error) = cli::require_control(app, id) {
        view.message = Some((error.message, true));
        return;
    }
    if app.server_is_remote(id) {
        let message = app.server_offline_reason(id).unwrap_or_else(|| {
            "The TUI MOTD editor is for local servers. Edit the MOTD in the web panel or desktop app for a server on another node."
                .to_string()
        });
        view.message = Some((message, true));
        return;
    }
    let Some(server) = app.cfg.find(id) else {
        view.message = Some(("This server is no longer configured.".to_string(), true));
        return;
    };
    let props = Properties::load(&server.dir);
    let current = motd::decode(&props.get_or("motd", "A Minecraft server"));
    view.motd = Some(MotdDraft {
        server_id: id.to_string(),
        input: motd::encode(&current).into_bytes(),
        current,
    });
    view.screen = Screen::Motd(id.to_string());
    view.message = None;
}

fn spawn_desktop() -> Result<(), String> {
    if !cli::display_available() {
        return Err("The desktop app needs a display.".to_string());
    }
    let exe = std::env::current_exe()
        .map_err(|error| format!("Could not find the Crafthost program: {error}"))?;
    let mut command = std::process::Command::new(exe);
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Could not open the desktop app: {error}"))
}

#[allow(clippy::too_many_arguments)]
fn frame(
    app: &App,
    data: &DataLoader,
    screen: &Screen,
    selected: usize,
    action: usize,
    message: Option<&(String, bool)>,
    motd_draft: Option<&MotdDraft>,
    size: Size,
) -> Vec<String> {
    let colors = crate::theme::tui();
    let c_accent = colors.accent;
    let c_accent_dim = colors.accent_dim;
    let c_muted = colors.muted;
    let c_red = colors.red;
    let mut rows = vec![String::new(); size.rows.max(1)];
    if !size.usable() {
        // One line only. Nothing else is drawn, so no hint can collide with
        // the shell or with the size warning.
        rows[0] = clip(&too_small_message(size.columns), size.columns);
        return rows;
    }

    let width = size.frame_width();
    let body = match screen {
        Screen::Main => draw_main(app, selected, width),
        Screen::Server(id) => draw_server(app, data, screen, id, action, width),
        Screen::Logs(id) => draw_logs(app, data, screen, id, width),
        Screen::Backups(id) => draw_backups(app, data, screen, id, action, width),
        Screen::Motd(id) => draw_motd(app, motd_draft, id, width),
    };
    let content_rows = size.rows - FIXED_ROWS;
    let start = content_start(body.lines.len(), body.focus, content_rows);

    let mut frame = Vec::with_capacity(size.rows);
    frame.push(clip(
        &format!("{c_accent}CRAFTHOST{RESET}  {c_muted}terminal{RESET}"),
        size.columns,
    ));
    frame.push(clip(
        &format!("{c_accent_dim}{}{RESET}", "-".repeat(width)),
        size.columns,
    ));
    for index in 0..content_rows {
        let text = body
            .lines
            .get(start + index)
            .map(String::as_str)
            .unwrap_or("");
        frame.push(clip(text, size.columns));
    }
    let message_line = match message {
        Some((text, error)) => format!("{}{text}{RESET}", if *error { c_red } else { c_accent }),
        None => String::new(),
    };
    frame.push(clip(&message_line, size.columns));
    let job = app.jobs.iter().filter(|job| !job.finished).find_map(|job| {
        job.progress.lock().ok().map(|progress| {
            format!(
                "{}: {} ({}%)",
                job.label,
                progress.message,
                (progress.fraction.clamp(0.0, 1.0) * 100.0).round() as u32
            )
        })
    });
    let job_line = job.map(|text| format!("{c_muted}{text}{RESET}"));
    frame.push(clip(job_line.as_deref().unwrap_or(""), size.columns));
    frame.push(clip(
        &format!("{c_accent_dim}{}{RESET}", "-".repeat(width)),
        size.columns,
    ));
    let footer = hint_text(screen, size.columns);
    frame.push(if footer.is_empty() {
        String::new()
    } else {
        format!("{c_muted}{footer}{RESET}")
    });
    debug_assert_eq!(frame.len(), size.rows);
    frame
}

/// One screen's content, before it is placed between the header and the
/// footer. `focus` is the row that must stay visible when the content is
/// taller than the window.
struct Body {
    lines: Vec<String>,
    focus: Option<usize>,
    width: usize,
}

impl Body {
    fn new(width: usize) -> Self {
        Self {
            lines: Vec::new(),
            focus: None,
            width,
        }
    }

    fn text(&mut self, text: impl Into<String>) {
        self.lines.push(text.into());
    }

    fn row(&mut self, selected: bool, text: &str) {
        if selected {
            self.focus = Some(self.lines.len());
        }
        let colors = crate::theme::tui();
        let inner = self.width.saturating_sub(2);
        let text = clip(text, inner);
        let mut line = String::new();
        if selected {
            line.push_str(colors.selected);
            line.push_str(colors.accent);
            line.push_str("> ");
            line.push_str(&text);
            line.push_str(&" ".repeat(inner.saturating_sub(visible_len(&text))));
            line.push_str(RESET);
        } else {
            line.push_str("  ");
            line.push_str(&text);
        }
        self.lines.push(line);
    }

    fn focus_last(&mut self) {
        if !self.lines.is_empty() {
            self.focus = Some(self.lines.len() - 1);
        }
    }
}

fn content_start(lines: usize, focus: Option<usize>, height: usize) -> usize {
    if height == 0 || lines <= height {
        return 0;
    }
    let focus = focus.unwrap_or(0).min(lines - 1);
    focus.saturating_sub(height - 1)
}

fn too_small_message(columns: usize) -> String {
    const MINIMUM: &str = "Window too small. Need at least 60x15.";
    const SHORT: &str = "Need at least 60x15.";
    const MINI: &str = "Need 60x15.";
    for message in [MINIMUM, SHORT, MINI] {
        if columns >= message.len() {
            return message.to_string();
        }
    }
    clip(MINI, columns)
}

/// The key hints, as whole groups. A group that does not fit is left out, so
/// a bracket or a word is never cut at the screen edge.
fn hint_text(screen: &Screen, width: usize) -> String {
    let groups: &[(&str, &str)] = match screen {
        Screen::Main => &[
            ("[Up/Down]", "select"),
            ("[Enter]", "open"),
            ("[q]", "quit"),
        ],
        Screen::Server(_) => &[
            ("[Up/Down]", "select"),
            ("[Enter]", "run"),
            ("[Esc]", "back"),
            ("[q]", "quit"),
        ],
        Screen::Logs(_) => &[("[Esc]", "back"), ("[q]", "quit")],
        Screen::Backups(_) => &[
            ("[Up/Down]", "select"),
            ("[Enter]", "run"),
            ("[Esc]", "back"),
        ],
        Screen::Motd(_) => &[
            ("[Enter]", "save"),
            ("[Esc]", "cancel"),
            ("[Ctrl+C]", "quit"),
        ],
    };
    let mut text = String::new();
    for (keys, action) in groups {
        let piece = format!("{keys} {action}");
        let separator = if text.is_empty() { 0 } else { 3 };
        if text.len() + separator + piece.len() > width {
            break;
        }
        if separator > 0 {
            text.push_str("   ");
        }
        text.push_str(&piece);
    }
    if text.is_empty() && !matches!(screen, Screen::Motd(_)) && width >= "[q] quit".len() {
        text.push_str("[q] quit");
    }
    text
}

/// Writes only rows whose text changed, always by absolute position. The
/// first frame and every resize clear the screen; no frame ever writes a
/// newline, so the terminal cannot scroll and the shell prompt cannot land on
/// the footer row.
fn paint(
    out: &mut dyn Write,
    previous: &mut Vec<String>,
    lines: &[String],
    size: Size,
    force: bool,
) -> Result<(), Failure> {
    let rows = size.rows.max(1);
    let mut buffer = String::new();
    if force {
        buffer.push_str("\x1b[2J");
    }
    for index in 0..rows {
        let line = lines.get(index).map(String::as_str).unwrap_or("");
        if force || previous.get(index).map(String::as_str) != Some(line) {
            buffer.push_str(&format!("\x1b[{};1H{line}\x1b[K", index + 1));
        }
    }
    for index in rows..previous.len() {
        buffer.push_str(&format!("\x1b[{};1H\x1b[K", index + 1));
    }
    if buffer.is_empty() {
        return Ok(());
    }
    let _ = write!(out, "{buffer}");
    let _ = out.flush();
    *previous = lines.to_vec();
    Ok(())
}

fn draw_main(app: &App, selected: usize, width: usize) -> Body {
    let colors = crate::theme::tui();
    let c_accent = colors.accent;
    let c_red = colors.red;
    let c_strong = colors.strong;
    let c_muted = colors.muted;
    let c_text = colors.text;
    let mut body = Body::new(width);
    body.text(format!("{c_strong}Servers{RESET}"));
    let servers = visible_servers(app);
    if app.cfg.servers.is_empty() {
        body.text(format!(
            "{c_muted}No servers yet. Create one with crafthost create.{RESET}"
        ));
    } else if servers.is_empty() {
        body.text(format!(
            "{c_muted}No servers are shared with this account.{RESET}"
        ));
    }
    for (index, server) in servers.iter().enumerate() {
        let status = app.status_of(&server.id);
        let node_offline = app.server_node_offline(&server.id);
        let base = if node_offline {
            "Node offline"
        } else {
            status.label()
        };
        let label = if app.can_control_server(&server.id) {
            base.to_string()
        } else {
            format!("{base} · view only")
        };
        let color = if node_offline {
            c_red
        } else {
            match status {
                Status::Running | Status::RunningUntracked => c_accent,
                Status::Starting | Status::Stopping => c_accent,
                Status::StoppedUnexpectedly => c_red,
                Status::Stopped => c_muted,
            }
        };
        let text = format!("{:<30} {color}{:<22}{RESET}", server.name, label);
        body.row(index == selected, &text);
    }
    body.text("");
    body.row(
        selected == visible_servers(app).len(),
        &format!("{c_text}{DESKTOP_ENTRY}{RESET}"),
    );
    body
}

fn draw_server(
    app: &App,
    data: &DataLoader,
    screen: &Screen,
    id: &str,
    action: usize,
    width: usize,
) -> Body {
    let colors = crate::theme::tui();
    let c_red = colors.red;
    let c_strong = colors.strong;
    let c_muted = colors.muted;
    let c_text = colors.text;
    let mut body = Body::new(width);
    let Some(server) = app.cfg.find(id).cloned() else {
        body.text(format!(
            "{c_red}This server is no longer configured.{RESET}"
        ));
        return body;
    };
    let status = app.status_of(id);
    let node_offline = app.server_node_offline(id);
    let state_label = if node_offline {
        "Node offline"
    } else {
        status.label()
    };
    let port = if node_offline {
        "-".to_string()
    } else if app.server_is_remote(id) {
        app.server_ui
            .get(id)
            .filter(|ui| ui.props_loaded)
            .map(|ui| ui.port.to_string())
            .unwrap_or_else(|| "remote".to_string())
    } else if data.is_loaded(screen) {
        data.latest
            .ports
            .get(id)
            .map(|port| port.to_string())
            .unwrap_or_else(|| "-".to_string())
    } else {
        "...".to_string()
    };
    body.text(format!("{c_strong}{}{RESET}", server.name));
    body.text(format!(
        "{c_muted}State{RESET} {:<20} {c_muted}Port{RESET} {port}",
        state_label
    ));
    body.text(format!(
        "{c_muted}Software{RESET} {} {}",
        if server.software.is_empty() {
            "-"
        } else {
            server.software.as_str()
        },
        server.version
    ));
    body.text(format!("{c_muted}Folder{RESET} {}", server.dir.display()));
    if !app.can_control_server(id) {
        body.text(format!(
            "{c_muted}Access{RESET} view only - actions are refused"
        ));
    }
    if node_offline {
        body.text(format!(
            "{c_red}This server's node is offline. Last contact {}.{RESET}",
            app.server_last_contact_label(id)
        ));
    }
    if let Some(runtime) = app.runtimes.get(id) {
        if let Some(pid) = runtime.pid() {
            body.text(format!("{c_muted}PID{RESET} {pid}"));
        }
        if let Some(uptime) = runtime.uptime_secs() {
            body.text(format!(
                "{c_muted}Uptime{RESET} {}m {}s",
                uptime / 60,
                uptime % 60
            ));
        }
    }
    body.text("");
    let toggle = if status.is_active() {
        "Stop server"
    } else {
        "Start server"
    };
    let actions = [
        toggle,
        "Restart server",
        "Live logs",
        "MOTD",
        "Backup now",
        "Backups",
        "Open desktop",
        "Back",
    ];
    for (index, label) in actions.iter().enumerate() {
        body.row(index == action, &format!("{c_text}{label}{RESET}"));
    }
    body
}

/// The small MOTD editor: the saved lines, a live preview of the draft, and
/// one input line. The `§` codes are rendered where the terminal can show
/// them; obfuscated text is shown as plain letters.
fn draw_motd(app: &App, draft: Option<&MotdDraft>, id: &str, width: usize) -> Body {
    let colors = crate::theme::tui();
    let c_accent = colors.accent;
    let c_muted = colors.muted;
    let c_red = colors.red;
    let c_strong = colors.strong;
    let c_text = colors.text;
    let mut body = Body::new(width);
    let Some(server) = app.cfg.find(id) else {
        body.text(format!(
            "{c_red}This server is no longer configured.{RESET}"
        ));
        return body;
    };
    body.text(format!(
        "{c_strong}MOTD{RESET}  {c_muted}{}{RESET}",
        server.name
    ));
    let Some(draft) = draft.filter(|draft| draft.server_id == id) else {
        body.text(format!(
            "{c_muted}The editor is not ready. Press Esc.{RESET}"
        ));
        return body;
    };

    let (current1, current2) = motd::first_two_lines(&draft.current);
    body.text(ansi_line(&current1));
    body.text(ansi_line(&current2));
    body.text(format!("{c_muted}Preview{RESET}"));

    let input = String::from_utf8_lossy(&draft.input);
    let value = motd::decode(&input);
    let (preview1, preview2) = motd::first_two_lines(&value);
    body.text(ansi_line(&preview1));
    body.text(ansi_line(&preview2));

    body.text(format!(
        "{c_muted}Edit  type \\n between the two lines{RESET}"
    ));
    body.text(format!(
        "{c_accent}> {c_text}{}{c_accent}_{RESET}",
        tail(&input, width.saturating_sub(3))
    ));
    // The input stays visible when the window is tight; the warning is below.
    body.focus = Some(body.lines.len() - 1);

    let counts = format!(
        "{c_muted}Line 1: {} / {}   Line 2: {} / {}{RESET}",
        motd::visible_len(&preview1),
        motd::LINE_LIMIT,
        motd::visible_len(&preview2),
        motd::LINE_LIMIT
    );
    let warning = motd::warnings(&value)
        .into_iter()
        .next()
        .map(|warning| format!("{c_accent}{warning}{RESET}"))
        .unwrap_or(counts);
    body.text(warning);
    body
}

fn draw_logs(app: &App, data: &DataLoader, screen: &Screen, id: &str, width: usize) -> Body {
    let colors = crate::theme::tui();
    let c_red = colors.red;
    let c_strong = colors.strong;
    let c_muted = colors.muted;
    let c_text = colors.text;
    let mut body = Body::new(width);
    let Some(server) = app.cfg.find(id) else {
        body.text(format!(
            "{c_red}This server is no longer configured.{RESET}"
        ));
        return body;
    };
    body.text(format!(
        "{c_strong}Live log{RESET}  {c_muted}{}{RESET}",
        server.name
    ));
    if app.server_is_remote(id) {
        if app.server_node_offline(id) {
            body.text(format!(
                "{c_red}Node offline - last contact {} (last known lines){RESET}",
                app.server_last_contact_label(id)
            ));
        }
        let lines: Vec<String> = app
            .runtimes
            .get(id)
            .map(|runtime| {
                runtime
                    .cache
                    .logs
                    .iter()
                    .rev()
                    .take(18)
                    .map(|line| line.text.clone())
                    .collect()
            })
            .unwrap_or_default();
        if lines.is_empty() {
            body.text(format!(
                "{c_muted}No console lines yet. Start the server once.{RESET}"
            ));
        } else {
            for line in lines.into_iter().rev() {
                body.text(format!("{c_text}{line}{RESET}"));
            }
            body.focus_last();
        }
        return body;
    }
    if !data.is_loaded(screen) {
        body.text(format!("{c_muted}Loading the log...{RESET}"));
        return body;
    }
    match &data.latest.log {
        Some(LogState::Lines(lines)) if lines.is_empty() => {
            body.text(format!("{c_muted}The log is empty.{RESET}"));
        }
        Some(LogState::Lines(lines)) => {
            for log in lines {
                body.text(format!("{c_text}{log}{RESET}"));
            }
            // A log is read from its tail; keep the newest lines in view.
            body.focus_last();
        }
        Some(LogState::Missing) | None => body.text(format!(
            "{c_muted}No logs/latest.log yet. Start the server once.{RESET}"
        )),
        Some(LogState::Error(error)) => body.text(format!(
            "{c_red}Could not read logs/latest.log: {error}{RESET}"
        )),
    }
    body
}

fn draw_backups(
    app: &App,
    data: &DataLoader,
    screen: &Screen,
    id: &str,
    action: usize,
    width: usize,
) -> Body {
    let colors = crate::theme::tui();
    let c_red = colors.red;
    let c_strong = colors.strong;
    let c_muted = colors.muted;
    let c_text = colors.text;
    let mut body = Body::new(width);
    let Some(server) = app.cfg.find(id) else {
        body.text(format!(
            "{c_red}This server is no longer configured.{RESET}"
        ));
        return body;
    };
    body.text(format!(
        "{c_strong}Backups{RESET}  {c_muted}{}{RESET}",
        server.name
    ));
    body.row(action == 0, &format!("{c_text}Create backup now{RESET}"));
    if !app.can_control_server(id) {
        body.text(format!(
            "{c_muted}Access view only - creating a backup is refused{RESET}"
        ));
    }
    if app.server_is_remote(id) {
        if app.server_node_offline(id) {
            body.text(format!(
                "{c_red}Node offline - last contact {} (backups cannot be created or listed){RESET}",
                app.server_last_contact_label(id)
            ));
        } else {
            body.text(format!(
                "{c_muted}Backups for a server on another node are listed in the web panel or desktop app.{RESET}"
            ));
        }
        body.text("");
        body.row(action == 1, &format!("{c_text}Back{RESET}"));
        return body;
    }
    if !data.is_loaded(screen) {
        body.text(format!("{c_muted}Loading backups...{RESET}"));
    } else if data.latest.backups.is_empty() {
        body.text(format!("{c_muted}No backups yet.{RESET}"));
    } else {
        for backup in &data.latest.backups {
            body.text(format!(
                "{c_text}{}{RESET}  {c_muted}{}  {} MB{RESET}",
                backup.name,
                backup.created,
                backup.size / (1024 * 1024)
            ));
        }
    }
    body.text("");
    body.row(action == 1, &format!("{c_text}Back{RESET}"));
    body
}

/// One MOTD line as terminal text. Every span resets, so a colour cannot
/// leak into the next row. Obfuscated text is shown as its plain letters.
fn ansi_line(line: &str) -> String {
    let mut out = String::new();
    for span in motd::spans(line) {
        out.push_str(&format!(
            "\x1b[38;2;{};{};{}m",
            span.color[0], span.color[1], span.color[2]
        ));
        if span.bold {
            out.push_str("\x1b[1m");
        }
        if span.italic {
            out.push_str("\x1b[3m");
        }
        if span.underline {
            out.push_str("\x1b[4m");
        }
        if span.strike {
            out.push_str("\x1b[9m");
        }
        // A stored tab or other control must not move the cursor outside
        // this row; a plain space keeps the layout intact.
        out.extend(
            span.text
                .chars()
                .map(|ch| if ch.is_control() { ' ' } else { ch }),
        );
        out.push_str(RESET);
    }
    out
}

/// Keeps the end of a long input visible while the caret stays at the end.
fn tail(text: &str, width: usize) -> String {
    let count = text.chars().count();
    if count <= width {
        return text.to_string();
    }
    if width <= 3 {
        return String::new();
    }
    let keep = width - 3;
    let mut out = String::from("...");
    out.extend(text.chars().skip(count - keep));
    out
}

fn visible_len(text: &str) -> usize {
    let mut length = 0;
    let mut in_escape = false;
    for character in text.chars() {
        if in_escape {
            if character.is_ascii_alphabetic() {
                in_escape = false;
            }
        } else if character == '\x1b' {
            in_escape = true;
        } else {
            length += 1;
        }
    }
    length
}

/// Fits styled text into `width` cells. Colours are kept, a cut adds "...",
/// and an open colour is always reset so it cannot leak into the next row.
fn clip(text: &str, width: usize) -> String {
    if visible_len(text) <= width {
        return text.to_string();
    }
    if width < 3 {
        return String::new();
    }
    let keep = width - 3;
    let mut out = String::new();
    let mut kept = 0;
    let mut in_escape = false;
    for character in text.chars() {
        if in_escape {
            out.push(character);
            if character.is_ascii_alphabetic() {
                in_escape = false;
            }
        } else if character == '\x1b' {
            in_escape = true;
            out.push(character);
        } else if kept < keep {
            out.push(character);
            kept += 1;
        } else {
            break;
        }
    }
    out.push_str("...");
    out.push_str(RESET);
    out
}

fn spawn_reader() -> Receiver<u8> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut stdin = io::stdin();
        loop {
            let mut byte = [0u8; 1];
            match stdin.read(&mut byte) {
                Ok(1) => {
                    if tx.send(byte[0]).is_err() {
                        return;
                    }
                }
                _ => return,
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_app() -> (App, PathBuf) {
        let temp = std::env::temp_dir().join(format!(
            "crafthost-tui-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&temp);
        std::fs::create_dir_all(&temp).unwrap();
        let config = AppConfig {
            servers: vec![crate::model::ServerConfig::new(
                "My Minecraft server",
                temp.clone(),
            )],
            ..Default::default()
        };
        (App::with_config(&egui::Context::default(), config), temp)
    }

    /// A fixed folder keeps the frame snapshot independent of the machine's
    /// temp path and of the test thread id.
    fn snapshot_app() -> App {
        let config = AppConfig {
            servers: vec![crate::model::ServerConfig::new(
                "My Minecraft server",
                PathBuf::from("servers").join("My Minecraft server"),
            )],
            ..Default::default()
        };
        App::with_config(&egui::Context::default(), config)
    }

    fn render(app: &App, data: &DataLoader, screen: &Screen, selected: usize) -> Vec<String> {
        frame(
            app,
            data,
            screen,
            selected,
            0,
            None,
            None,
            Size {
                columns: 80,
                rows: 24,
            },
        )
    }

    fn view() -> View {
        View {
            screen: Screen::Main,
            selected: 0,
            action: 0,
            message: None,
            dirty: true,
            painted: Vec::new(),
            motd: None,
        }
    }

    fn motd_draft(id: &str) -> MotdDraft {
        let current = "§6Welcome to §fMy Server\n§7Survival · Friendly · Everyone".to_string();
        MotdDraft {
            server_id: id.to_string(),
            input: motd::encode(&current).into_bytes(),
            current,
        }
    }

    #[test]
    fn a_view_only_account_cannot_start_stop_or_back_up_from_the_tui() {
        let temp = std::env::temp_dir().join(format!(
            "crafthost-tui-view-only-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&temp);
        std::fs::create_dir_all(&temp).unwrap();
        let mut server = crate::model::ServerConfig::new("Shared server", temp.clone());
        let server_id = server.id.clone();
        server.owner = "tui-owner".to_string();
        let config = AppConfig {
            servers: vec![server],
            shares: vec![crate::users::ServerShare {
                server_id: server_id.clone(),
                user_id: "tui-viewer".to_string(),
                access: crate::users::ShareLevel::View,
            }],
            ..Default::default()
        };
        let mut app = App::with_config(&egui::Context::default(), config);
        let account = |id: &str, username: &str| crate::users::UserAccount {
            id: id.to_string(),
            username: username.to_string(),
            role: crate::users::Role::User,
            password_hash: String::new(),
            created_at: 0,
            disabled: false,
            totp_secret: String::new(),
            must_change_password: false,
            recovery_code_hashes: Vec::new(),
        };
        app.users = crate::users::UserStore {
            users: vec![
                account("tui-owner", "owner"),
                account("tui-viewer", "viewer"),
            ],
        };
        app.session = Some("tui-viewer".to_string());
        app.java_auto_download = false;
        let data = DataLoader::new();
        let main = plain(&render(&app, &data, &Screen::Main, 0)).to_string();
        assert!(main.contains("view only"), "{main}");
        let server_screen =
            plain(&render(&app, &data, &Screen::Server(server_id.clone()), 0)).to_string();
        assert!(
            server_screen.contains("Access") && server_screen.contains("view only"),
            "{server_screen}"
        );
        let backups =
            plain(&render(&app, &data, &Screen::Backups(server_id.clone()), 0)).to_string();
        assert!(backups.contains("view only"), "{backups}");
        let mut view_state = View {
            screen: Screen::Server(server_id.clone()),
            selected: 0,
            action: 0,
            message: None,
            dirty: true,
            painted: Vec::new(),
            motd: None,
        };
        for (screen, action) in [
            (Screen::Server(server_id.clone()), 0),
            (Screen::Server(server_id.clone()), 1),
            (Screen::Server(server_id.clone()), 4),
            (Screen::Backups(server_id.clone()), 0),
        ] {
            view_state.screen = screen;
            view_state.action = action;
            view_state.message = None;
            let (quit, _) = apply_key(&mut app, &mut view_state, Key::Enter);
            assert!(!quit);
            let message = view_state.message.as_ref().expect("a refusal message");
            assert!(message.1, "the refusal must be an error: {message:?}");
            assert!(
                message.0.contains("view access"),
                "unexpected refusal: {message:?}"
            );
        }
        assert!(!app.live_status_of(&server_id).is_active());
        let _ = std::fs::remove_dir_all(temp);
    }

    #[test]
    fn remote_server_screen_shows_the_node_port() {
        use crate::node::{NodeRecord, NodeStatus};

        let temp = std::env::temp_dir().join(format!(
            "crafthost-tui-remote-port-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&temp);
        std::fs::create_dir_all(&temp).unwrap();
        let mut server = crate::model::ServerConfig::new("Remote port", temp.clone());
        server.node_id = "remote-node".to_string();
        let id = server.id.clone();
        let config = AppConfig {
            servers: vec![server],
            ..Default::default()
        };
        let mut app = App::with_config(&egui::Context::default(), config);
        app.nodes.nodes.push(NodeRecord {
            id: "remote-node".to_string(),
            name: "Build box".to_string(),
            address: "https://node.example.test:38412".to_string(),
            certificate_fingerprint: "ab".repeat(32),
            agent_version: crate::version::VERSION.to_string(),
            protocol_version: crate::node::PROTOCOL_VERSION,
            last_seen: 1_700_000_000,
            status: NodeStatus::Online,
            token_hash: crate::node::token::hash_token(&"77".repeat(32)),
            ..Default::default()
        });
        {
            let ui = app.server_ui.entry(id.clone()).or_default();
            ui.props_loaded = true;
            ui.port = 25678;
        }
        let data = DataLoader::new();
        let lines = plain(&render(&app, &data, &Screen::Server(id), 0)).to_string();
        assert!(lines.contains("Port 25678"), "{lines}");
        assert!(!lines.contains("Port 25565"), "{lines}");
        let _ = std::fs::remove_dir_all(temp);
    }

    #[test]
    fn remote_backups_and_motd_do_not_touch_the_local_folder() {
        use crate::node::{NodeRecord, NodeStatus};

        let temp = std::env::temp_dir().join(format!(
            "crafthost-tui-remote-backups-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&temp);
        std::fs::create_dir_all(&temp).unwrap();
        let mut server = crate::model::ServerConfig::new("Remote backups", temp.clone());
        server.node_id = "remote-node".to_string();
        let id = server.id.clone();
        let config = AppConfig {
            servers: vec![server],
            ..Default::default()
        };
        let mut app = App::with_config(&egui::Context::default(), config);
        app.nodes.nodes.push(NodeRecord {
            id: "remote-node".to_string(),
            name: "Build box".to_string(),
            address: "https://node.example.test:38412".to_string(),
            certificate_fingerprint: "ab".repeat(32),
            agent_version: crate::version::VERSION.to_string(),
            protocol_version: crate::node::PROTOCOL_VERSION,
            last_seen: 1_700_000_000,
            status: NodeStatus::Online,
            token_hash: crate::node::token::hash_token(&"55".repeat(32)),
            ..Default::default()
        });
        let data = DataLoader::new();
        let backups = plain(&render(&app, &data, &Screen::Backups(id.clone()), 0)).to_string();
        assert!(
            backups.contains("listed in the web panel or desktop app"),
            "{backups}"
        );
        assert!(!backups.contains("No backups yet"), "{backups}");

        let mut view = view();
        view.screen = Screen::Server(id.clone());
        open_motd(&app, &mut view, &id);
        let (message, error) = view.message.clone().expect("a MOTD notice");
        assert!(error);
        assert!(message.contains("web panel or desktop app"), "{message}");
        assert!(view.motd.is_none(), "no local MOTD draft");
        assert_eq!(view.screen, Screen::Server(id));
        assert!(!temp.join("server.properties").exists());
        let _ = std::fs::remove_dir_all(temp);
    }

    #[test]
    fn remote_logs_show_the_last_node_console_lines() {
        use crate::node::{NodeRecord, NodeStatus};

        let temp = std::env::temp_dir().join(format!(
            "crafthost-tui-remote-logs-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&temp);
        std::fs::create_dir_all(&temp).unwrap();
        let mut server = crate::model::ServerConfig::new("Remote logs", temp.clone());
        server.node_id = "remote-node".to_string();
        let id = server.id.clone();
        let config = AppConfig {
            servers: vec![server],
            ..Default::default()
        };
        let mut app = App::with_config(&egui::Context::default(), config);
        app.identity_persisted = false;
        app.nodes.nodes.push(NodeRecord {
            id: "remote-node".to_string(),
            name: "Build box".to_string(),
            address: "https://node.example.test:38412".to_string(),
            certificate_fingerprint: "ab".repeat(32),
            agent_version: crate::version::VERSION.to_string(),
            protocol_version: crate::node::PROTOCOL_VERSION,
            last_seen: 1_700_000_000,
            status: NodeStatus::Online,
            token_hash: crate::node::token::hash_token(&"44".repeat(32)),
            ..Default::default()
        });
        app.runtime(&id).apply_remote_console(
            &[crate::node::ConsoleLine {
                seq: 1,
                kind: crate::runtime::LogKind::Info,
                text: "Remote console line".to_string(),
            }],
            true,
        );
        let data = DataLoader::new();
        let screen = Screen::Logs(id);
        let lines = plain(&render(&app, &data, &screen, 0)).to_string();
        assert!(lines.contains("Remote console line"), "{lines}");
        assert!(!lines.contains("No logs/latest.log yet"), "{lines}");
        let _ = std::fs::remove_dir_all(temp);
    }

    #[test]
    fn offline_node_servers_are_marked_in_the_tui() {
        let temp = std::env::temp_dir().join(format!(
            "crafthost-tui-offline-node-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&temp);
        std::fs::create_dir_all(&temp).unwrap();
        let mut server = crate::model::ServerConfig::new("Remote server", temp.clone());
        server.node_id = "missing-node".to_string();
        let id = server.id.clone();
        let config = AppConfig {
            servers: vec![server],
            ..Default::default()
        };
        let app = App::with_config(&egui::Context::default(), config);
        let data = DataLoader::new();
        let main = plain(&render(&app, &data, &Screen::Main, 0)).to_string();
        assert!(main.contains("Node offline"), "main list: {main}");
        let server_screen = plain(&render(&app, &data, &Screen::Server(id), 0)).to_string();
        assert!(
            server_screen.contains("State Node offline"),
            "server screen: {server_screen}"
        );
        assert!(
            server_screen.contains("node is offline")
                && server_screen.contains("Last contact never"),
            "server screen must explain the offline node: {server_screen}"
        );
        let _ = std::fs::remove_dir_all(temp);
    }

    #[test]
    fn starting_from_the_tui_writes_a_start_audit_entry() {
        let (mut app, temp) = test_app();
        let id = app.cfg.servers[0].id.clone();
        let mut view_state = View {
            screen: Screen::Server(id.clone()),
            selected: 0,
            action: 0,
            message: None,
            dirty: true,
            painted: Vec::new(),
            motd: None,
        };
        let (quit, _) = apply_key(&mut app, &mut view_state, Key::Enter);
        assert!(!quit);
        assert!(
            app.users_ui
                .audit_entries
                .iter()
                .any(|entry| entry.action == crate::audit::action::SERVER_START),
            "a start attempt from the TUI must be audited"
        );
        view_state.action = 1;
        view_state.message = None;
        let (quit, _) = apply_key(&mut app, &mut view_state, Key::Enter);
        assert!(!quit);
        let message = view_state.message.as_ref().expect("a restart message");
        assert!(
            message.1,
            "restarting a stopped server is an error: {message:?}"
        );
        assert!(
            message.0.contains("is not running"),
            "unexpected restart message: {message:?}"
        );
        let _ = std::fs::remove_dir_all(temp);
    }

    #[test]
    fn the_main_menu_uses_ascii_keys_and_the_exact_desktop_entry() {
        let (app, temp) = test_app();
        let data = DataLoader::new();
        let lines = render(&app, &data, &Screen::Main, 0);
        let text = lines.join("\n");
        assert!(text.contains(DESKTOP_ENTRY));
        assert!(text.contains("[Up/Down] select"));
        assert!(
            !text.contains("\u{2191}") && !text.contains("\u{2193}") && !text.contains("\u{2192}")
        );
        let _ = std::fs::remove_dir_all(temp);
    }

    #[test]
    fn classic_scheme_paints_the_terminal_ui_green() {
        let (app, temp) = test_app();
        crate::theme::set_scheme(crate::theme::ColorScheme::Classic);
        let data = DataLoader::new();
        let lines = render(&app, &data, &Screen::Main, 0);
        let text = lines.join("\n");
        assert!(text.contains("\u{1b}[38;2;104;196;92m"));
        assert!(!text.contains("\u{1b}[38;2;217;164;65m"));
        let _ = std::fs::remove_dir_all(temp);
    }

    #[test]
    fn one_key_press_repaints_only_the_changed_rows() {
        let (mut app, temp) = test_app();
        let data = DataLoader::new();
        let mut view = view();
        let mut out = Vec::new();
        let size = Size {
            columns: 80,
            rows: 24,
        };
        paint(
            &mut out,
            &mut view.painted,
            &render(&app, &data, &view.screen, 0),
            size,
            true,
        )
        .unwrap();
        let before = out.len();
        let (quit, changed) = apply_key(&mut app, &mut view, Key::Down);
        assert!(!quit);
        assert!(changed);
        let started = Instant::now();
        let lines = render(&app, &data, &view.screen, view.selected);
        paint(&mut out, &mut view.painted, &lines, size, false).unwrap();
        let elapsed = started.elapsed();
        let repaint = String::from_utf8_lossy(&out[before..]).to_string();
        assert!(
            !repaint.contains("\u{1b}[2J"),
            "a key press must not clear the screen"
        );
        assert!(repaint.contains("\u{1b}[4;1H"));
        assert!(repaint.contains("\u{1b}[6;1H"));
        assert_eq!(
            repaint.matches(";1H").count(),
            2,
            "only the two changed rows"
        );
        eprintln!("key press to repaint: {elapsed:?}");
        assert!(elapsed < Duration::from_millis(100));
        let _ = std::fs::remove_dir_all(temp);
    }

    #[derive(Clone)]
    struct SharedBuffer(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl Write for SharedBuffer {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn measure_new_key_latency() {
        let (app, temp) = test_app();
        let mut view_state = view();
        let (tx, rx) = mpsc::channel();
        let buffer = SharedBuffer(std::sync::Arc::new(std::sync::Mutex::new(Vec::new())));
        let out = buffer.clone();
        let handle = std::thread::spawn(move || {
            let mut out = out;
            let mut data = DataLoader::new();
            event_loop(app, &mut view_state, &rx, &mut data, &mut out).unwrap();
        });
        let start = Instant::now();
        while buffer.0.lock().unwrap().is_empty() && start.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(20));
        let initial_len = buffer.0.lock().unwrap().len();
        tx.send(0x1b).unwrap();
        tx.send(b'B').unwrap();
        let key_at = Instant::now();
        let mut latency = None;
        while key_at.elapsed() < Duration::from_secs(3) {
            if buffer.0.lock().unwrap().len() > initial_len {
                latency = Some(key_at.elapsed());
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        tx.send(b'q').unwrap();
        let _ = handle.join();
        let _ = std::fs::remove_dir_all(temp);
        eprintln!("new key-to-redraw: {:?}", latency.expect("no redraw"));
        // The whole suite runs in parallel; this catches a stuck redraw, not
        // scheduler jitter on a busy test machine.
        assert!(latency.unwrap() < Duration::from_secs(1));
    }

    fn sizes() -> Vec<Size> {
        vec![
            Size {
                columns: 40,
                rows: 12,
            },
            Size {
                columns: 60,
                rows: 15,
            },
            Size {
                columns: 60,
                rows: 20,
            },
            Size {
                columns: 80,
                rows: 24,
            },
            Size {
                columns: 120,
                rows: 30,
            },
            Size {
                columns: 200,
                rows: 12,
            },
            Size {
                columns: 80,
                rows: 9,
            },
        ]
    }

    /// The frame must fit the real window: the footer is row `rows`, no other
    /// row carries a hint, and the too-small screen is one line only.
    fn check_frame(lines: &[String], size: Size) {
        assert_eq!(
            lines.len(),
            size.rows,
            "frame has {} rows, window has {}",
            lines.len(),
            size.rows
        );
        for (index, line) in lines.iter().enumerate() {
            assert!(
                visible_len(line) <= size.columns,
                "row {} is {} cells wide, window is {} at {}x{}",
                index + 1,
                visible_len(line),
                size.columns,
                size.columns,
                size.rows
            );
        }
        if size.usable() {
            let footer = size.rows - 1;
            assert!(!lines[footer].is_empty(), "the footer is empty");
            assert!(
                lines[footer].contains("[q] quit")
                    || lines[footer].contains("[Esc] back")
                    || lines[footer].contains("[Esc] cancel"),
                "the last row is not a key hint: {:?}",
                lines[footer]
            );
            for (index, line) in lines.iter().enumerate().take(footer) {
                assert!(
                    !line.contains("[Up/Down]")
                        && !line.contains("[q] quit")
                        && !line.contains("[Esc] back")
                        && !line.contains("[Esc] cancel")
                        && !line.contains("[Enter] save")
                        && !line.contains("[Ctrl+C] quit"),
                    "a hint escaped to row {}: {line:?}",
                    index + 1
                );
            }
        } else {
            assert!(
                lines[0].contains("Window too small"),
                "the size warning is missing: {:?}",
                lines[0]
            );
            for line in &lines[1..] {
                assert!(line.is_empty(), "extra content on a too-small screen");
            }
            assert!(
                !lines.join("\n").contains("quit"),
                "a too-small screen must not draw a footer"
            );
        }
    }

    fn plain(lines: &[String]) -> String {
        let mut text = String::new();
        for line in lines {
            let mut visible = String::new();
            let mut in_escape = false;
            for character in line.chars() {
                if in_escape {
                    if character.is_ascii_alphabetic() {
                        in_escape = false;
                    }
                } else if character == '\x1b' {
                    in_escape = true;
                } else {
                    visible.push(character);
                }
            }
            text.push_str(visible.trim_end());
            text.push('\n');
        }
        text
    }

    fn snapshot(name: &str, lines: &[String], size: Size) {
        check_frame(lines, size);
        let text = plain(lines);
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/ui_snapshots")
            .join(name);
        if std::env::var_os("CRAFTHOST_UPDATE_SNAPSHOTS").is_some() {
            std::fs::write(&path, &text).unwrap();
            eprintln!("tui: wrote baseline {name}");
            return;
        }
        // The committed frame was captured on Windows; path separators differ
        // elsewhere, so other systems still check the layout but not the text.
        if !cfg!(windows) && std::env::var_os("CRAFTHOST_COMPARE_SNAPSHOTS").is_none() {
            eprintln!("tui: {name} rendered; text baseline comparison is Windows-only");
            return;
        }
        let expected = std::fs::read_to_string(&path).unwrap_or_else(|error| {
            panic!("{name}: no baseline ({error}); run with CRAFTHOST_UPDATE_SNAPSHOTS=1")
        });
        assert_eq!(text, expected, "{name}: terminal frame changed");
    }

    #[test]
    fn every_screen_stays_inside_the_window_at_every_size() {
        let (app, temp) = test_app();
        let data = DataLoader::new();
        let id = app.cfg.servers[0].id.clone();
        let draft = motd_draft(&id);
        let screens = [
            Screen::Main,
            Screen::Server(id.clone()),
            Screen::Logs(id.clone()),
            Screen::Backups(id.clone()),
            Screen::Motd(id),
        ];
        for size in sizes() {
            for screen in &screens {
                let editor = matches!(screen, Screen::Motd(_)).then_some(&draft);
                let lines = frame(&app, &data, screen, 0, 0, None, editor, size);
                check_frame(&lines, size);
            }
        }
        let _ = std::fs::remove_dir_all(temp);
    }

    #[test]
    fn the_motd_editor_saves_two_lines_and_keeps_other_keys() {
        let (mut app, temp) = test_app();
        std::fs::write(temp.join("server.properties"), "motd=Old\nmax-players=8\n").unwrap();
        let id = app.cfg.servers[0].id.clone();
        let mut view = view();
        view.screen = Screen::Server(id.clone());
        view.action = MOTD_ACTION;
        assert!(!handle_enter(&mut app, &mut view));
        assert_eq!(view.screen, Screen::Motd(id.clone()));

        for _ in 0..3 {
            apply_key(&mut app, &mut view, Key::Back);
        }
        for byte in "§6Hello\\n§7World".bytes() {
            apply_key(&mut app, &mut view, Key::Char(byte));
        }
        // The saved line stays visible while the preview follows the draft.
        let data = DataLoader::new();
        let lines = frame(
            &app,
            &data,
            &view.screen,
            0,
            0,
            None,
            view.motd.as_ref(),
            Size {
                columns: 80,
                rows: 24,
            },
        );
        let preview = plain(&lines);
        assert!(preview.contains("Old"), "{preview}");
        assert!(
            preview.contains("Hello") && preview.contains("World"),
            "{preview}"
        );

        let (quit, changed) = apply_key(&mut app, &mut view, Key::Enter);
        assert!(!quit);
        assert!(changed);
        assert_eq!(view.screen, Screen::Server(id.clone()));
        assert!(view
            .message
            .as_ref()
            .is_some_and(|(text, error)| !error && text.contains("Restart")));

        let text = std::fs::read_to_string(temp.join("server.properties")).unwrap();
        assert_eq!(text, "motd=§6Hello\\n§7World\nmax-players=8\n");
        assert_eq!(text.matches("motd=").count(), 1);
        let _ = std::fs::remove_dir_all(temp);
    }

    #[test]
    fn escaping_the_motd_editor_keeps_the_file_as_it_was() {
        let (mut app, temp) = test_app();
        std::fs::write(temp.join("server.properties"), "motd=Old\n").unwrap();
        let id = app.cfg.servers[0].id.clone();
        let mut view = view();
        view.screen = Screen::Server(id.clone());
        view.action = MOTD_ACTION;
        handle_enter(&mut app, &mut view);
        for byte in "Changed".bytes() {
            apply_key(&mut app, &mut view, Key::Char(byte));
        }
        cancel_motd(&mut view);
        assert_eq!(view.screen, Screen::Server(id));
        assert_eq!(
            std::fs::read_to_string(temp.join("server.properties")).unwrap(),
            "motd=Old\n"
        );
        let _ = std::fs::remove_dir_all(temp);
    }

    #[test]
    fn the_motd_editor_warns_at_59_visible_characters() {
        let (app, temp) = test_app();
        let data = DataLoader::new();
        let id = app.cfg.servers[0].id.clone();
        let mut draft = motd_draft(&id);
        draft.input = vec![b'a'; motd::LINE_LIMIT + 1];
        let size = Size {
            columns: 80,
            rows: 24,
        };
        let lines = frame(
            &app,
            &data,
            &Screen::Motd(id.clone()),
            0,
            0,
            None,
            Some(&draft),
            size,
        );
        let text = plain(&lines);
        assert!(text.contains("Line 1 is 60 characters"), "{text}");

        draft.input = vec![b'a'; motd::LINE_LIMIT];
        let lines = frame(
            &app,
            &data,
            &Screen::Motd(id),
            0,
            0,
            None,
            Some(&draft),
            size,
        );
        let text = plain(&lines);
        assert!(!text.contains("Line 1 is 59 characters"), "{text}");
        assert!(text.contains("Line 1: 59 / 59"), "{text}");
        let _ = std::fs::remove_dir_all(temp);
    }

    #[test]
    fn the_footer_is_the_last_row_and_no_frame_writes_a_newline() {
        let (app, temp) = test_app();
        let data = DataLoader::new();
        let size = Size {
            columns: 60,
            rows: 20,
        };
        let lines = frame(&app, &data, &Screen::Main, 0, 0, None, None, size);
        check_frame(&lines, size);
        let mut out = Vec::new();
        let mut previous = Vec::new();
        paint(&mut out, &mut previous, &lines, size, true).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(
            !text.contains('\n') && !text.contains('\r'),
            "a frame must never write a newline into the shell"
        );
        let footer_at = format!("\x1b[{};1H", size.rows);
        let at = text
            .rfind(&footer_at)
            .expect("the footer row was not painted");
        assert_eq!(
            &text[at..],
            format!("{footer_at}{}\x1b[K", lines[size.rows - 1])
        );
        let _ = std::fs::remove_dir_all(temp);
    }

    #[test]
    fn tight_widths_drop_whole_hints_and_never_cut_a_bracket() {
        let id = "server".to_string();
        let screens = [
            Screen::Main,
            Screen::Server(id.clone()),
            Screen::Logs(id.clone()),
            Screen::Backups(id.clone()),
            Screen::Motd(id),
        ];
        let full = [
            "[Up/Down] select",
            "[Enter] open",
            "[Enter] run",
            "[Esc] back",
            "[q] quit",
            "[Enter] save",
            "[Esc] cancel",
            "[Ctrl+C] quit",
        ];
        for screen in &screens {
            for width in 8..=80 {
                let text = hint_text(screen, width);
                assert!(text.len() <= width, "{text:?} is wider than {width}");
                assert_eq!(text.matches('[').count(), text.matches(']').count());
                for piece in text.split("   ").filter(|piece| !piece.is_empty()) {
                    assert!(
                        full.contains(&piece),
                        "partial hint {piece:?} at width {width}"
                    );
                }
            }
        }
    }

    #[test]
    fn ctrl_c_quits_and_q_is_text_inside_the_motd_editor() {
        let mut escape = Vec::new();
        let mut at = None;
        assert!(matches!(
            collect_key(0x03, &mut escape, &mut at),
            Some(Key::Quit)
        ));
        assert!(matches!(
            collect_key(b'q', &mut escape, &mut at),
            Some(Key::Char(b'q'))
        ));
    }

    fn feed(keys: &[u8]) -> Vec<Key> {
        let mut escape = Vec::new();
        let mut at = None;
        keys.iter()
            .filter_map(|byte| collect_key(*byte, &mut escape, &mut at))
            .collect()
    }

    #[test]
    fn linux_arrow_sequences_move_the_selection_and_enter_opens() {
        let (mut app, temp) = test_app();
        app.cfg.servers.push(crate::model::ServerConfig::new(
            "Second server",
            temp.join("second"),
        ));
        let mut view = view();

        // GNOME Terminal, xterm and a normal SSH session send CSI arrows.
        let keys = feed(b"\x1b[B");
        assert_eq!(keys, vec![Key::Down]);
        apply_key(&mut app, &mut view, keys[0]);
        assert_eq!(view.selected, 1, "ESC [ B must move down");

        let keys = feed(b"\x1b[A");
        assert_eq!(keys, vec![Key::Up]);
        apply_key(&mut app, &mut view, keys[0]);
        assert_eq!(view.selected, 0, "ESC [ A must move up");

        // Application cursor mode, used by xterm with smkx, tmux and some SSH
        // terminals, sends SS3 arrows. They must move the same selection.
        assert_eq!(feed(b"\x1bOB"), vec![Key::Down]);
        assert_eq!(feed(b"\x1bOA"), vec![Key::Up]);

        let keys = feed(b"\r");
        assert_eq!(keys, vec![Key::Enter]);
        apply_key(&mut app, &mut view, keys[0]);
        assert_eq!(
            view.screen,
            Screen::Server(app.cfg.servers[0].id.clone()),
            "Enter must open the selected server"
        );
        let _ = std::fs::remove_dir_all(temp);
    }

    #[test]
    fn q_quits_and_escape_returns_from_a_server_screen() {
        let (mut app, temp) = test_app();
        let mut view = view();
        let (quit, _) = apply_key(&mut app, &mut view, Key::Char(b'q'));
        assert!(quit, "q must quit the main menu");

        view.screen = Screen::Server(app.cfg.servers[0].id.clone());
        assert!(
            feed(&[0x1b]).is_empty(),
            "Escape alone waits for the rest of a possible sequence"
        );
        assert!(
            !escape_timeout(&mut view),
            "Escape on a server screen goes back, it does not quit"
        );
        assert_eq!(view.screen, Screen::Main);
        assert!(escape_timeout(&mut view), "Escape on the main screen quits");
        let _ = std::fs::remove_dir_all(temp);
    }

    #[test]
    fn the_session_enters_and_leaves_the_alternate_screen() {
        let mut out = Vec::new();
        enter_screen(&mut out);
        leave_screen(&mut out);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("{ENTER_SCREEN}{LEAVE_SCREEN}")
        );
    }

    #[test]
    fn a_panic_restores_the_screen_before_it_leaves() {
        let mut terminal = Terminal::fake();
        let mut out = Vec::new();
        let result = catch_unwind(AssertUnwindSafe(|| {
            restore_on_unwind(&mut terminal, &mut out, |_| panic!("simulated TUI crash"))
        }));
        assert!(result.is_err());
        assert!(String::from_utf8(out).unwrap().ends_with(LEAVE_SCREEN));
    }

    /// A tiny model of the two console buffers. It understands only the
    /// sequences this file writes, which is enough to prove that the normal
    /// buffer (where the shell prompt lives) never receives a CLI row.
    struct ConsoleModel {
        buffer: Vec<Vec<char>>,
        cursor: (usize, usize),
        saved: Vec<Vec<char>>,
        saved_cursor: (usize, usize),
        columns: usize,
    }

    impl ConsoleModel {
        fn new(size: Size) -> Self {
            let blank = || vec![vec![' '; size.columns]; size.rows];
            Self {
                buffer: blank(),
                cursor: (0, 0),
                saved: blank(),
                saved_cursor: (0, 0),
                columns: size.columns,
            }
        }

        fn feed(&mut self, text: &str) {
            let mut characters = text.chars().peekable();
            while let Some(character) = characters.next() {
                if character == '\x1b' {
                    if characters.peek() != Some(&'[') {
                        continue;
                    }
                    characters.next();
                    let mut body = String::new();
                    for character in characters.by_ref() {
                        body.push(character);
                        if character.is_ascii_alphabetic() {
                            break;
                        }
                    }
                    match body.as_str() {
                        "?1049h" => {
                            self.saved = self.buffer.clone();
                            self.saved_cursor = self.cursor;
                            self.buffer = vec![vec![' '; self.columns]; self.buffer.len()];
                            self.cursor = (0, 0);
                        }
                        "?1049l" => {
                            self.buffer = std::mem::take(&mut self.saved);
                            self.cursor = self.saved_cursor;
                        }
                        "2J" => {
                            self.buffer = vec![vec![' '; self.columns]; self.buffer.len()];
                        }
                        "K" => {
                            let (row, column) = self.cursor;
                            if let Some(line) = self.buffer.get_mut(row) {
                                for cell in &mut line[column.min(self.columns)..] {
                                    *cell = ' ';
                                }
                            }
                        }
                        _ if body.ends_with('H') => {
                            let row = body
                                .trim_end_matches('H')
                                .split(';')
                                .next()
                                .and_then(|row| row.parse::<usize>().ok())
                                .unwrap_or(1);
                            self.cursor = (row.saturating_sub(1), 0);
                        }
                        _ => {}
                    }
                    continue;
                }
                if character == '\r' || character == '\n' {
                    continue;
                }
                let (row, column) = self.cursor;
                if let Some(line) = self.buffer.get_mut(row) {
                    if column < line.len() {
                        line[column] = character;
                    }
                }
                self.cursor = (row, column + 1);
            }
        }

        fn text(&self) -> String {
            self.buffer
                .iter()
                .map(|line| line.iter().collect::<String>().trim_end().to_string())
                .collect::<Vec<_>>()
                .join("\n")
        }
    }

    #[test]
    fn the_shell_prompt_after_exit_never_touches_the_cli_frame() {
        let (app, temp) = test_app();
        let data = DataLoader::new();
        let size = Size {
            columns: 60,
            rows: 20,
        };
        let lines = frame(&app, &data, &Screen::Main, 0, 0, None, None, size);
        let mut out = Vec::new();
        let mut previous = Vec::new();
        enter_screen(&mut out);
        paint(&mut out, &mut previous, &lines, size, true).unwrap();
        leave_screen(&mut out);

        let mut console = ConsoleModel::new(size);
        console.feed(&String::from_utf8(out).unwrap());
        // PowerShell prints its prompt after the CLI process exits.
        console.feed("PS C:\\> ");
        let text = console.text();
        assert!(text.contains("PS C:\\>"), "the prompt must survive");
        assert!(
            !text.contains("CRAFTHOST") && !text.contains("[q] quit"),
            "the frame leaked into the normal buffer:\n{text}"
        );
        assert_eq!(
            console.cursor.0, 0,
            "the prompt must be on the shell's own row"
        );
        let _ = std::fs::remove_dir_all(temp);
    }

    #[test]
    fn terminal_frames_match_their_snapshots() {
        let app = snapshot_app();
        let data = DataLoader::new();
        let id = app.cfg.servers[0].id.clone();
        let cases = [
            (
                "tui-40x12-too-small.txt",
                Size {
                    columns: 40,
                    rows: 12,
                },
                Screen::Main,
            ),
            (
                "tui-200x12-too-small.txt",
                Size {
                    columns: 200,
                    rows: 12,
                },
                Screen::Main,
            ),
            (
                "tui-80x9-too-small.txt",
                Size {
                    columns: 80,
                    rows: 9,
                },
                Screen::Main,
            ),
            (
                "tui-60x15-main.txt",
                Size {
                    columns: 60,
                    rows: 15,
                },
                Screen::Main,
            ),
            (
                "tui-60x20-main.txt",
                Size {
                    columns: 60,
                    rows: 20,
                },
                Screen::Main,
            ),
            (
                "tui-80x24-main.txt",
                Size {
                    columns: 80,
                    rows: 24,
                },
                Screen::Main,
            ),
            (
                "tui-120x30-main.txt",
                Size {
                    columns: 120,
                    rows: 30,
                },
                Screen::Main,
            ),
            (
                "tui-60x20-server.txt",
                Size {
                    columns: 60,
                    rows: 20,
                },
                Screen::Server(id.clone()),
            ),
            (
                "tui-60x20-log.txt",
                Size {
                    columns: 60,
                    rows: 20,
                },
                Screen::Logs(id.clone()),
            ),
            (
                "tui-60x20-backups.txt",
                Size {
                    columns: 60,
                    rows: 20,
                },
                Screen::Backups(id.clone()),
            ),
        ];
        for (name, size, screen) in cases {
            let lines = frame(&app, &data, &screen, 0, 0, None, None, size);
            snapshot(name, &lines, size);
        }
        let draft = motd_draft(&id);
        for (name, size) in [
            (
                "tui-80x24-motd.txt",
                Size {
                    columns: 80,
                    rows: 24,
                },
            ),
            (
                "tui-60x15-motd.txt",
                Size {
                    columns: 60,
                    rows: 15,
                },
            ),
        ] {
            let lines = frame(
                &app,
                &data,
                &Screen::Motd(id.clone()),
                0,
                0,
                None,
                Some(&draft),
                size,
            );
            snapshot(name, &lines, size);
        }
    }
}
