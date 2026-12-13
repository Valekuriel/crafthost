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
use crate::runtime::{read_log_tail, Status};

const RESET: &str = "\x1b[0m";

const DESKTOP_ENTRY: &str = "Open desktop";

/// Header, two dividers, the message row, the job row and the footer. The
/// rest of the screen belongs to the current screen's content.
const FIXED_ROWS: usize = 6;
const MIN_COLUMNS: usize = 60;
const MIN_ROWS: usize = 15;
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
        let app = App::with_config(&egui::Context::default(), AppConfig::load());
        let mut view = View {
            screen: Screen::Main,
            selected: 0,
            action: 0,
            message: None,
            dirty: true,
            painted: Vec::new(),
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
        enter_screen(out);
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
                leave_screen(out);
                return Err(Failure::hint(
                    "could not read the terminal settings.",
                    "Run crafthost --help for the plain command list.",
                ));
            };
            let status = std::process::Command::new("stty")
                .args(["raw", "-echo"])
                .status();
            if !matches!(status, Ok(status) if status.success()) {
                leave_screen(out);
                let _ = std::process::Command::new("stty").arg(&saved).status();
                return Err(Failure::hint(
                    "could not put the terminal into interactive mode.",
                    "Run crafthost --help for the plain command list.",
                ));
            }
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
                leave_screen(out);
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
                leave_screen(out);
                return Err(Failure::hint(
                    "could not put the Windows console into interactive mode.",
                    "Run crafthost --help for the plain command list.",
                ));
            }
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

enum Screen {
    Main,
    Server(String),
    Logs(String),
    Backups(String),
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
                    if matches!(view.screen, Screen::Main) {
                        // A bare Escape on the main screen leaves the menu.
                        return Ok(());
                    }
                    view.screen = Screen::Main;
                    view.action = 0;
                    view.dirty = true;
                }
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

/// Returns `(quit, changed)`. This function touches memory only.
fn apply_key(app: &mut App, view: &mut View, key: Key) -> (bool, bool) {
    match key {
        Key::Quit => (true, false),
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
            if handle_enter(
                app,
                &mut view.screen,
                view.selected,
                view.action,
                &mut view.message,
            ) {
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
        Key::Refresh => (false, true),
        Key::Ignore => (false, false),
    }
}

fn collect_key(byte: u8, escape: &mut Vec<u8>, escape_at: &mut Option<Instant>) -> Option<Key> {
    if byte == 0x03 || byte == b'q' && escape.is_empty() {
        return Some(Key::Quit);
    }
    if byte == 0x1b {
        escape.clear();
        escape.push(byte);
        *escape_at = Some(Instant::now());
        return None;
    }
    if !escape.is_empty() {
        escape.push(byte);
        if byte == b'A' {
            escape.clear();
            *escape_at = None;
            return Some(Key::Up);
        }
        if byte == b'B' {
            escape.clear();
            *escape_at = None;
            return Some(Key::Down);
        }
        if escape.len() >= 4 || byte.is_ascii_alphabetic() {
            escape.clear();
            *escape_at = None;
            return Some(Key::Ignore);
        }
        return None;
    }
    match byte {
        b'\r' | b'\n' => Some(Key::Enter),
        0x7f | 0x08 => Some(Key::Back),
        b'r' => Some(Key::Refresh),
        _ => Some(Key::Ignore),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
    Quit,
    Up,
    Down,
    Enter,
    Back,
    Refresh,
    Ignore,
}

fn main_len(app: &App) -> usize {
    app.cfg.servers.len()
}

fn action_len(screen: &Screen) -> usize {
    match screen {
        Screen::Main => 0,
        Screen::Server(_) => 6,
        Screen::Logs(_) => 0,
        Screen::Backups(_) => 2,
    }
}

/// Returns true when the whole TUI should close.
fn handle_enter(
    app: &mut App,
    screen: &mut Screen,
    selected: usize,
    action: usize,
    message: &mut Option<(String, bool)>,
) -> bool {
    match screen {
        Screen::Main => {
            if let Some(server) = app.cfg.servers.get(selected) {
                let id = server.id.clone();
                *screen = Screen::Server(id);
            } else {
                match spawn_desktop() {
                    Ok(()) => return true,
                    Err(error) => *message = Some((error, true)),
                }
            }
            false
        }
        Screen::Server(id) => {
            let id = id.clone();
            let name = app
                .cfg
                .find(&id)
                .map(|server| server.name.clone())
                .unwrap_or_else(|| id.clone());
            match action {
                0 => {
                    if app.live_status_of(&id).is_active() {
                        app.stop_server(&id);
                        *message = Some((format!("Stopping {name}..."), false));
                    } else {
                        app.action_error = None;
                        app.start_server_with_firewall(&id, false);
                        *message = Some((format!("Starting {name}..."), false));
                    }
                }
                1 => *screen = Screen::Logs(id),
                2 => {
                    app.create_backup(&id);
                    *message = Some((format!("Backing up {name}..."), false));
                }
                3 => *screen = Screen::Backups(id),
                4 => {
                    if cli::display_available() {
                        match spawn_desktop() {
                            Ok(()) => return true,
                            Err(error) => *message = Some((error, true)),
                        }
                    } else {
                        *message = Some(("The desktop app needs a display.".to_string(), true));
                    }
                }
                _ => {
                    *screen = Screen::Main;
                }
            }
            false
        }
        Screen::Backups(id) => {
            let id = id.clone();
            if action == 0 {
                let name = app
                    .cfg
                    .find(&id)
                    .map(|server| server.name.clone())
                    .unwrap_or_else(|| id.clone());
                app.create_backup(&id);
                *message = Some((format!("Backing up {name}..."), false));
            } else {
                *screen = Screen::Main;
            }
            false
        }
        Screen::Logs(_) => false,
    }
}

fn spawn_desktop() -> Result<(), String> {
    if !cli::display_available() {
        return Err("The desktop app needs a display.".to_string());
    }
    let exe = std::env::current_exe()
        .map_err(|error| format!("Could not find the Crafthost program: {error}"))?;
    std::process::Command::new(exe)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Could not open the desktop app: {error}"))
}

fn frame(
    app: &App,
    data: &DataLoader,
    screen: &Screen,
    selected: usize,
    action: usize,
    message: Option<&(String, bool)>,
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
    if text.is_empty() && width >= "[q] quit".len() {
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
    if app.cfg.servers.is_empty() {
        body.text(format!(
            "{c_muted}No servers yet. Create one with crafthost create.{RESET}"
        ));
    }
    for (index, server) in app.cfg.servers.iter().enumerate() {
        let status = app.status_of(&server.id);
        let color = match status {
            Status::Running => c_accent,
            Status::Starting | Status::Stopping => c_accent,
            Status::StoppedUnexpectedly => c_red,
            Status::Stopped => c_muted,
        };
        let text = format!("{:<30} {color}{:<22}{RESET}", server.name, status.label());
        body.row(index == selected, &text);
    }
    body.text("");
    body.row(
        selected == app.cfg.servers.len(),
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
    let port = if data.is_loaded(screen) {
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
        status.label()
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
        "Live logs",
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
        }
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
        assert!(latency.unwrap() < Duration::from_millis(100));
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
                lines[footer].contains("[q] quit") || lines[footer].contains("[Esc] back"),
                "the last row is not a key hint: {:?}",
                lines[footer]
            );
            for (index, line) in lines.iter().enumerate().take(footer) {
                assert!(
                    !line.contains("[Up/Down]")
                        && !line.contains("[q] quit")
                        && !line.contains("[Esc] back"),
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
        let screens = [
            Screen::Main,
            Screen::Server(id.clone()),
            Screen::Logs(id.clone()),
            Screen::Backups(id),
        ];
        for size in sizes() {
            for screen in &screens {
                let lines = frame(&app, &data, screen, 0, 0, None, size);
                check_frame(&lines, size);
            }
        }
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
        let lines = frame(&app, &data, &Screen::Main, 0, 0, None, size);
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
            Screen::Backups(id),
        ];
        let full = [
            "[Up/Down] select",
            "[Enter] open",
            "[Enter] run",
            "[Esc] back",
            "[q] quit",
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
    fn ctrl_c_quits_like_q() {
        let mut escape = Vec::new();
        let mut at = None;
        assert!(matches!(
            collect_key(0x03, &mut escape, &mut at),
            Some(Key::Quit)
        ));
        assert!(matches!(
            collect_key(b'q', &mut escape, &mut at),
            Some(Key::Quit)
        ));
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
        let lines = frame(&app, &data, &Screen::Main, 0, 0, None, size);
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
                Screen::Backups(id),
            ),
        ];
        for (name, size, screen) in cases {
            let lines = frame(&app, &data, &screen, 0, 0, None, size);
            snapshot(name, &lines, size);
        }
    }
}
