//! Interactive terminal interface.
//!
//! It uses the same `App` instance and server actions as the desktop app. The
//! only terminal-specific code is raw key input, ANSI painting and the menu.

use std::collections::HashMap;
use std::io::{self, IsTerminal, Read, Write};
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

pub fn run(out: &mut dyn Write, _err: &mut dyn Write) -> Result<(), Failure> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(Failure::hint(
            "the terminal interface needs an interactive terminal.",
            "Run crafthost --help when you need plain output.",
        ));
    }
    let mut terminal = Terminal::enter(out)?;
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
    let result = event_loop(app, &mut view, &keys, &mut data, out);
    terminal.restore(out);
    result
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
        let _ = write!(out, "\x1b[?1049h\x1b[?25l\x1b[2J\x1b[H");
        let _ = out.flush();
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
                let _ = write!(out, "\x1b[?25h\x1b[?1049l");
                return Err(Failure::hint(
                    "could not read the terminal settings.",
                    "Run crafthost --help for the plain command list.",
                ));
            };
            let status = std::process::Command::new("stty")
                .args(["raw", "-echo"])
                .status();
            if !matches!(status, Ok(status) if status.success()) {
                let _ = write!(out, "\x1b[?25h\x1b[?1049l");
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
                let _ = write!(out, "\x1b[?25h\x1b[?1049l");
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
                let _ = write!(out, "\x1b[?25h\x1b[?1049l");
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
        let _ = write!(out, "\x1b[0m\x1b[?25h\x1b[?1049l");
        let _ = out.flush();
        #[cfg(unix)]
        if let Some(saved) = self.saved.take() {
            let _ = std::process::Command::new("stty").arg(saved).status();
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Console::{
                SetConsoleMode, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
            };
            unsafe {
                if let Some(mode) = self.input_mode.take() {
                    let _ = SetConsoleMode(
                        windows_sys::Win32::System::Console::GetStdHandle(STD_INPUT_HANDLE),
                        mode,
                    );
                }
                if let Some(mode) = self.output_mode.take() {
                    let _ = SetConsoleMode(
                        windows_sys::Win32::System::Console::GetStdHandle(STD_OUTPUT_HANDLE),
                        mode,
                    );
                }
            }
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(saved) = self.saved.take() {
            let _ = std::process::Command::new("stty").arg(saved).status();
        }
    }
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
    loop {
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
            );
            paint(out, &mut view.painted, &lines)?;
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
        if view.dirty {
            let lines = frame(
                &app,
                data,
                &view.screen,
                view.selected,
                view.action,
                view.message.as_ref(),
            );
            paint(out, &mut view.painted, &lines)?;
            view.dirty = false;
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
) -> Vec<String> {
    let colors = crate::theme::tui();
    let c_accent = colors.accent;
    let c_accent_dim = colors.accent_dim;
    let c_muted = colors.muted;
    let c_red = colors.red;
    let mut frame = Vec::new();
    line(
        &mut frame,
        &format!("{c_accent}CRAFTHOST{RESET}  {c_muted}terminal{RESET}"),
    );
    line(
        &mut frame,
        &format!("{c_accent_dim}{}{RESET}", "-".repeat(62)),
    );
    match screen {
        Screen::Main => draw_main(app, selected, &mut frame),
        Screen::Server(id) => draw_server(app, data, screen, id, action, &mut frame),
        Screen::Logs(id) => draw_logs(app, data, screen, id, &mut frame),
        Screen::Backups(id) => draw_backups(app, data, screen, id, action, &mut frame),
    }
    if let Some((text, error)) = message {
        let color = if *error { c_red } else { c_accent };
        line(&mut frame, &format!("{color}{text}{RESET}"));
    } else {
        line(&mut frame, "");
    }
    let jobs: Vec<String> = app
        .jobs
        .iter()
        .filter(|job| !job.finished)
        .filter_map(|job| {
            job.progress.lock().ok().map(|progress| {
                format!(
                    "{}: {} ({}%)",
                    job.label,
                    progress.message,
                    (progress.fraction.clamp(0.0, 1.0) * 100.0).round() as u32
                )
            })
        })
        .collect();
    if let Some(job) = jobs.first() {
        line(&mut frame, &format!("{c_muted}{job}{RESET}"));
    } else {
        line(&mut frame, "");
    }
    line(
        &mut frame,
        &format!("{c_accent_dim}{}{RESET}", "-".repeat(62)),
    );
    match screen {
        Screen::Main => line(
            &mut frame,
            &format!("{c_muted}[Up/Down] select   [Enter] open   [q] quit{RESET}"),
        ),
        Screen::Server(_) => line(
            &mut frame,
            &format!("{c_muted}[Up/Down] select   [Enter] run   [Esc] back   [q] quit{RESET}"),
        ),
        Screen::Logs(_) => line(
            &mut frame,
            &format!("{c_muted}Live log   [Esc] back   [q] quit{RESET}"),
        ),
        Screen::Backups(_) => line(
            &mut frame,
            &format!("{c_muted}[Up/Down] select   [Enter] run   [Esc] back{RESET}"),
        ),
    }
    frame
}

/// Writes only rows whose text changed. The first frame clears and writes the
/// whole screen; later frames address one row at a time.
fn paint(out: &mut dyn Write, previous: &mut Vec<String>, lines: &[String]) -> Result<(), Failure> {
    let mut buffer = String::new();
    if previous.is_empty() {
        buffer.push_str("\x1b[?25l\x1b[2J\x1b[H");
        for (index, line) in lines.iter().enumerate() {
            buffer.push_str(line);
            if index + 1 < lines.len() {
                buffer.push_str("\r\n");
            }
        }
    } else {
        for index in 0..previous.len().max(lines.len()) {
            match lines.get(index) {
                Some(line) if previous.get(index) != Some(line) => {
                    buffer.push_str(&format!("\x1b[{};1H{line}\x1b[K", index + 1));
                }
                Some(_) => {}
                None => buffer.push_str(&format!("\x1b[{};1H\x1b[K", index + 1)),
            }
        }
    }
    if buffer.is_empty() {
        return Ok(());
    }
    let _ = write!(out, "{buffer}");
    let _ = out.flush();
    *previous = lines.to_vec();
    Ok(())
}

fn draw_main(app: &App, selected: usize, frame: &mut Vec<String>) {
    let colors = crate::theme::tui();
    let c_accent = colors.accent;
    let c_red = colors.red;
    let c_strong = colors.strong;
    let c_muted = colors.muted;
    let c_text = colors.text;
    line(frame, &format!("{c_strong}Servers{RESET}"));
    if app.cfg.servers.is_empty() {
        line(
            frame,
            &format!("{c_muted}No servers yet. Create one with crafthost create.{RESET}"),
        );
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
        row(frame, index == selected, &text);
    }
    line(frame, "");
    row(
        frame,
        selected == app.cfg.servers.len(),
        &format!("{c_text}{DESKTOP_ENTRY}{RESET}"),
    );
}

fn draw_server(
    app: &App,
    data: &DataLoader,
    screen: &Screen,
    id: &str,
    action: usize,
    frame: &mut Vec<String>,
) {
    let colors = crate::theme::tui();
    let c_red = colors.red;
    let c_strong = colors.strong;
    let c_muted = colors.muted;
    let c_text = colors.text;
    let Some(server) = app.cfg.find(id).cloned() else {
        line(
            frame,
            &format!("{c_red}This server is no longer configured.{RESET}"),
        );
        return;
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
    line(frame, &format!("{c_strong}{}{RESET}", server.name));
    line(
        frame,
        &format!(
            "{c_muted}State{RESET} {:<20} {c_muted}Port{RESET} {port}",
            status.label()
        ),
    );
    line(
        frame,
        &format!(
            "{c_muted}Software{RESET} {} {}",
            if server.software.is_empty() {
                "-"
            } else {
                server.software.as_str()
            },
            server.version
        ),
    );
    line(
        frame,
        &format!("{c_muted}Folder{RESET} {}", server.dir.display()),
    );
    if let Some(runtime) = app.runtimes.get(id) {
        if let Some(pid) = runtime.pid() {
            line(frame, &format!("{c_muted}PID{RESET} {pid}"));
        }
        if let Some(uptime) = runtime.uptime_secs() {
            line(
                frame,
                &format!("{c_muted}Uptime{RESET} {}m {}s", uptime / 60, uptime % 60),
            );
        }
    }
    line(frame, "");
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
        row(frame, index == action, &format!("{c_text}{label}{RESET}"));
    }
}

fn draw_logs(app: &App, data: &DataLoader, screen: &Screen, id: &str, frame: &mut Vec<String>) {
    let colors = crate::theme::tui();
    let c_red = colors.red;
    let c_strong = colors.strong;
    let c_muted = colors.muted;
    let c_text = colors.text;
    let Some(server) = app.cfg.find(id) else {
        line(
            frame,
            &format!("{c_red}This server is no longer configured.{RESET}"),
        );
        return;
    };
    line(
        frame,
        &format!("{c_strong}Live log{RESET}  {c_muted}{}{RESET}", server.name),
    );
    if !data.is_loaded(screen) {
        line(frame, &format!("{c_muted}Loading the log...{RESET}"));
        return;
    }
    match &data.latest.log {
        Some(LogState::Lines(lines)) if lines.is_empty() => {
            line(frame, &format!("{c_muted}The log is empty.{RESET}"));
        }
        Some(LogState::Lines(lines)) => {
            for log in lines {
                line(frame, &format!("{c_text}{log}{RESET}"));
            }
        }
        Some(LogState::Missing) | None => line(
            frame,
            &format!("{c_muted}No logs/latest.log yet. Start the server once.{RESET}"),
        ),
        Some(LogState::Error(error)) => line(
            frame,
            &format!("{c_red}Could not read logs/latest.log: {error}{RESET}"),
        ),
    }
}

fn draw_backups(
    app: &App,
    data: &DataLoader,
    screen: &Screen,
    id: &str,
    action: usize,
    frame: &mut Vec<String>,
) {
    let colors = crate::theme::tui();
    let c_red = colors.red;
    let c_strong = colors.strong;
    let c_muted = colors.muted;
    let c_text = colors.text;
    let Some(server) = app.cfg.find(id) else {
        line(
            frame,
            &format!("{c_red}This server is no longer configured.{RESET}"),
        );
        return;
    };
    line(
        frame,
        &format!("{c_strong}Backups{RESET}  {c_muted}{}{RESET}", server.name),
    );
    row(
        frame,
        action == 0,
        &format!("{c_text}Create backup now{RESET}"),
    );
    if !data.is_loaded(screen) {
        line(frame, &format!("{c_muted}Loading backups...{RESET}"));
    } else if data.latest.backups.is_empty() {
        line(frame, &format!("{c_muted}No backups yet.{RESET}"));
    } else {
        for backup in &data.latest.backups {
            line(
                frame,
                &format!(
                    "{c_text}{}{RESET}  {c_muted}{}  {} MB{RESET}",
                    backup.name,
                    backup.created,
                    backup.size / (1024 * 1024)
                ),
            );
        }
    }
    line(frame, "");
    row(frame, action == 1, &format!("{c_text}Back{RESET}"));
}

fn line(frame: &mut Vec<String>, text: &str) {
    frame.push(text.to_string());
}

fn row(frame: &mut Vec<String>, selected: bool, text: &str) {
    let colors = crate::theme::tui();
    let c_accent = colors.accent;
    let c_selected = colors.selected;
    let width = 62usize;
    let visible = visible_len(text);
    let padding = " ".repeat(width.saturating_sub(visible));
    let mut line = String::new();
    if selected {
        line.push_str(c_selected);
        line.push_str(c_accent);
        line.push_str("> ");
        line.push_str(text);
        line.push_str(&padding);
        line.push_str(RESET);
    } else {
        line.push_str("  ");
        line.push_str(text);
    }
    frame.push(line);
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
    length + 2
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
            servers: vec![crate::model::ServerConfig::new("Alpha", temp.clone())],
            ..Default::default()
        };
        (App::with_config(&egui::Context::default(), config), temp)
    }

    fn render(app: &App, data: &DataLoader, screen: &Screen, selected: usize) -> Vec<String> {
        frame(app, data, screen, selected, 0, None)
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
        paint(
            &mut out,
            &mut view.painted,
            &render(&app, &data, &view.screen, 0),
        )
        .unwrap();
        let before = out.len();
        let (quit, changed) = apply_key(&mut app, &mut view, Key::Down);
        assert!(!quit);
        assert!(changed);
        let started = Instant::now();
        let lines = render(&app, &data, &view.screen, view.selected);
        paint(&mut out, &mut view.painted, &lines).unwrap();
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
}
