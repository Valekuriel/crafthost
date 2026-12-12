//! Interactive terminal interface.
//!
//! It uses the same `App` instance and server actions as the desktop app. The
//! only terminal-specific code is raw key input, ANSI painting and the menu.

use std::io::{self, IsTerminal, Read, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use crate::app::App;
use crate::cli::{self, Failure};
use crate::minecraft::Properties;
use crate::model::AppConfig;
use crate::runtime::{read_log_tail, Status};

const RESET: &str = "\x1b[0m";

const DESKTOP_ENTRY: &str = "Desktop öffnen";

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
        last_draw: Instant::now() - Duration::from_secs(1),
    };
    let keys = spawn_reader();
    let result = event_loop(app, &mut view, &keys, out);
    terminal.restore(out);
    result
}

struct View {
    screen: Screen,
    selected: usize,
    action: usize,
    message: Option<(String, bool)>,
    last_draw: Instant,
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

fn event_loop(
    mut app: App,
    view: &mut View,
    keys: &Receiver<u8>,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let mut escape: Vec<u8> = Vec::new();
    let mut escape_at: Option<Instant> = None;
    loop {
        app.cli_poll();
        if view.last_draw.elapsed() >= Duration::from_millis(250) {
            draw(
                &mut app,
                &view.screen,
                view.selected,
                view.action,
                view.message.as_ref(),
                out,
            )?;
            view.last_draw = Instant::now();
        }
        match keys.recv_timeout(Duration::from_millis(120)) {
            Ok(byte) => {
                let key = collect_key(byte, &mut escape, &mut escape_at);
                let Some(key) = key else { continue };
                match key {
                    Key::Quit => return Ok(()),
                    Key::Up => match view.screen {
                        Screen::Main => view.selected = view.selected.saturating_sub(1),
                        _ => view.action = view.action.saturating_sub(1),
                    },
                    Key::Down => match view.screen {
                        Screen::Main => {
                            let len = main_len(&app) + 1;
                            if view.selected + 1 < len {
                                view.selected += 1;
                            }
                        }
                        _ => {
                            let len = action_len(&view.screen);
                            if view.action + 1 < len {
                                view.action += 1;
                            }
                        }
                    },
                    Key::Enter => {
                        if handle_enter(
                            &mut app,
                            &mut view.screen,
                            view.selected,
                            view.action,
                            &mut view.message,
                        ) {
                            return Ok(());
                        }
                        view.action = 0;
                    }
                    Key::Back => match view.screen {
                        Screen::Main => return Ok(()),
                        _ => {
                            view.screen = Screen::Main;
                            view.action = 0;
                        }
                    },
                    Key::Refresh => {}
                    Key::Ignore => {
                        if escape_at.is_some_and(|at| at.elapsed() > Duration::from_millis(40)) {
                            escape.clear();
                            escape_at = None;
                        }
                    }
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
                }
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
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
                3 => {
                    app.refresh_backups(&id);
                    *screen = Screen::Backups(id);
                }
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
                app.refresh_backups(&id);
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

fn draw(
    app: &mut App,
    screen: &Screen,
    selected: usize,
    action: usize,
    message: Option<&(String, bool)>,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let colors = crate::theme::tui();
    let c_accent = colors.accent;
    let c_accent_dim = colors.accent_dim;
    let c_muted = colors.muted;
    let c_red = colors.red;
    let mut frame = String::new();
    frame.push_str("\x1b[2J\x1b[H");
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
        Screen::Server(id) => draw_server(app, id, action, &mut frame),
        Screen::Logs(id) => draw_logs(app, id, &mut frame),
        Screen::Backups(id) => draw_backups(app, id, action, &mut frame),
    }
    frame.push('\r');
    frame.push('\n');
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
    let _ = write!(out, "{frame}");
    let _ = out.flush();
    Ok(())
}

fn draw_main(app: &App, selected: usize, frame: &mut String) {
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

fn draw_server(app: &mut App, id: &str, action: usize, frame: &mut String) {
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
    let port = Properties::load(&server.dir).port();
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
        "Desktop öffnen",
        "Back",
    ];
    for (index, label) in actions.iter().enumerate() {
        row(frame, index == action, &format!("{c_text}{label}{RESET}"));
    }
}

fn draw_logs(app: &App, id: &str, frame: &mut String) {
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
    let path = server.dir.join("logs").join("latest.log");
    let status = app.live_status_of(id);
    line(
        frame,
        &format!("{c_strong}Live log{RESET}  {c_muted}{}{RESET}", server.name),
    );
    match read_log_tail(&path, 18, status.is_active()) {
        Ok(lines) if lines.is_empty() => line(frame, &format!("{c_muted}The log is empty.{RESET}")),
        Ok(lines) => {
            for log in lines {
                line(frame, &format!("{c_text}{log}{RESET}"));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            line(
                frame,
                &format!("{c_muted}No logs/latest.log yet. Start the server once.{RESET}"),
            );
        }
        Err(error) => line(
            frame,
            &format!("{c_red}Could not read logs/latest.log: {error}{RESET}"),
        ),
    }
}

fn draw_backups(app: &mut App, id: &str, action: usize, frame: &mut String) {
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
    line(
        frame,
        &format!("{c_strong}Backups{RESET}  {c_muted}{}{RESET}", server.name),
    );
    app.refresh_backups(id);
    let backups: Vec<(String, String, u64)> = app
        .server_ui
        .get(id)
        .map(|ui| {
            ui.backups
                .iter()
                .map(|backup| (backup.name.clone(), backup.created.clone(), backup.size))
                .collect()
        })
        .unwrap_or_default();
    row(
        frame,
        action == 0,
        &format!("{c_text}Create backup now{RESET}"),
    );
    if backups.is_empty() {
        line(frame, &format!("{c_muted}No backups yet.{RESET}"));
    } else {
        for (name, created, size) in &backups {
            line(
                frame,
                &format!(
                    "{c_text}{name}{RESET}  {c_muted}{created}  {} MB{RESET}",
                    size / (1024 * 1024)
                ),
            );
        }
    }
    line(frame, "");
    row(frame, action == 1, &format!("{c_text}Back{RESET}"));
}

fn line(frame: &mut String, text: &str) {
    frame.push_str(text);
    frame.push_str("\r\n");
}

fn row(frame: &mut String, selected: bool, text: &str) {
    let colors = crate::theme::tui();
    let c_accent = colors.accent;
    let c_selected = colors.selected;
    let width = 62usize;
    let visible = visible_len(text);
    let padding = " ".repeat(width.saturating_sub(visible));
    if selected {
        frame.push_str(c_selected);
        frame.push_str(c_accent);
        frame.push_str("> ");
        frame.push_str(text);
        frame.push_str(&padding);
        frame.push_str(RESET);
    } else {
        frame.push_str("  ");
        frame.push_str(text);
    }
    frame.push_str("\r\n");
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

    #[test]
    fn the_main_menu_uses_ascii_keys_and_the_exact_desktop_entry() {
        let mut app = App::with_config(&egui::Context::default(), AppConfig::default());
        let mut out = Vec::new();
        draw(&mut app, &Screen::Main, 0, 0, None, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains(DESKTOP_ENTRY));
        assert!(text.contains("[Up/Down] select"));
        assert!(
            !text.contains("\u{2191}") && !text.contains("\u{2193}") && !text.contains("\u{2192}")
        );
    }

    #[test]
    fn classic_scheme_paints_the_terminal_ui_green() {
        let config = AppConfig {
            color_scheme: crate::theme::ColorScheme::Classic,
            ..Default::default()
        };
        let mut app = App::with_config(&egui::Context::default(), config);
        let mut out = Vec::new();
        draw(&mut app, &Screen::Main, 0, 0, None, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("\x1b[38;2;104;196;92m"));
        assert!(!text.contains("\x1b[38;2;217;164;65m"));
    }
}
