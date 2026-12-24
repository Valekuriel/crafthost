// The executable stays a console program on Windows, also in release builds, so
// cmd and PowerShell wait for CLI commands and the terminal UI reads its keys
// from the attached console. A double click creates a private console; main
// releases it before the desktop window opens.

use std::ffi::OsString;

use crafthost::app::App;

fn main() {
    let mut args: Vec<OsString> = std::env::args_os().skip(1).collect();

    // A command started from cmd or PowerShell may not have inherited a usable
    // console handle. Attach to the parent console before any output, so
    // --version and CLI errors are seen there. A desktop launch has no CLI
    // arguments and must not attach to another terminal's console.
    #[cfg(windows)]
    let console_cp = if args.is_empty() {
        None
    } else {
        attach_parent_console()
    };

    // A relaunch after an update carries an internal flag. Remove it before
    // CLI dispatch, so the new desktop process opens the window as intended.
    let updated_relaunch = crafthost::update::strip_updated_args(&mut args).is_some();

    // An explicit version query must not open a window or touch server state.
    if args.first().and_then(|arg| arg.to_str()) == Some("--version")
        || args.first().and_then(|arg| arg.to_str()) == Some("-V")
    {
        use std::io::Write;
        let mut stdout = std::io::stdout();
        let _ = writeln!(stdout, "{}", crafthost::version::version_line());
        let _ = stdout.flush();
        #[cfg(windows)]
        restore_console_cp(console_cp);
        return;
    }

    // The staged update starts in helper mode, waits for this process to exit,
    // swaps the executable, and relaunches it with the updated-version flag.
    if let Some(result) = crafthost::update::run_helper_from_args(args.iter().cloned()) {
        if let Err(error) = result {
            eprintln!("{}", update_helper_failure(&error.to_string()));
            #[cfg(windows)]
            restore_console_cp(console_cp);
            std::process::exit(1);
        }
        #[cfg(windows)]
        restore_console_cp(console_cp);
        return;
    }

    // A moved copy removes the retired old executable in the background and
    // then opens its window like a normal desktop start.
    let moved_relaunch = crafthost::install_move::strip_cleanup_args(&mut args);

    if !args.is_empty() {
        let code = crafthost::cli::run(&args);
        #[cfg(windows)]
        restore_console_cp(console_cp);
        std::process::exit(code);
    }

    // A double click or an update relaunch starts the desktop window without a
    // terminal. Release the console that Windows created for this process so no
    // extra console window stays behind the app.
    #[cfg(windows)]
    let detached_console = {
        let gui_launch = args.is_empty()
            || matches!(
                args.first().and_then(|arg| arg.to_str()),
                Some("gui" | "open")
            );
        gui_launch && detach_private_console()
    };
    #[cfg(not(windows))]
    let detached_console = false;

    // No arguments in a terminal shows the short help and exits 0. A desktop
    // double click has no terminal, so it still opens the window below. An
    // update relaunch opens the window even when it inherited a terminal.
    if !updated_relaunch && !moved_relaunch && !detached_console {
        use std::io::IsTerminal;
        if std::io::stdout().is_terminal() {
            print!("{}", crafthost::cli::HELP);
            #[cfg(windows)]
            restore_console_cp(console_cp);
            return;
        }
    }

    // On a Linux box without a display the window cannot start. Print the
    // help instead of failing with an invisible error.
    #[cfg(target_os = "linux")]
    if !crafthost::cli::display_available() {
        print!("{}", crafthost::cli::HELP);
        return;
    }

    // An installed copy makes its own CLI work on first start and after every
    // update. A copy with portable.txt next to the exe stays out of PATH.
    let _ = crafthost::cli::ensure_cli_path_on_start();

    let options = crafthost::window::native_options();
    if let Err(error) = eframe::run_native(
        crafthost::window::APP_NAME,
        options,
        Box::new(|cc| Ok(Box::new(App::new(&cc.egui_ctx)))),
    ) {
        eprintln!("{}", window_failure(&format!("{error:?}")));
        std::process::exit(1);
    }
}

fn update_helper_failure(error: &str) -> String {
    format!(
        "Crafthost update helper failed: {}",
        crafthost::redact::text(error)
    )
}

fn window_failure(error: &str) -> String {
    format!(
        "Crafthost could not open its window: {}",
        crafthost::redact::text(error)
    )
}

/// A GUI-subsystem executable has no console of its own. When it was started
/// from cmd or PowerShell, attach to that parent console so `crafthost list`
/// prints there. A double click has no arguments and never reaches this path.
#[cfg(windows)]
fn attach_parent_console() -> Option<u32> {
    use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_DISK, FILE_TYPE_PIPE};
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetConsoleMode, GetConsoleOutputCP, GetConsoleWindow, GetStdHandle,
        SetConsoleMode, SetConsoleOutputCP, ATTACH_PARENT_PROCESS,
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
    };

    unsafe {
        // A redirected handle already has its destination. Attaching to a
        // shell's hidden console here would replace the pipe or file with the
        // console, and the caller would read nothing.
        let redirected = |handle| matches!(GetFileType(handle), FILE_TYPE_PIPE | FILE_TYPE_DISK);
        if redirected(GetStdHandle(STD_OUTPUT_HANDLE)) || redirected(GetStdHandle(STD_ERROR_HANDLE))
        {
            return None;
        }
        if GetConsoleWindow().is_null() && AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            return None;
        }
        let output = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut mode = 0u32;
        if GetConsoleMode(output, &mut mode) != 0 {
            let _ = SetConsoleMode(output, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
        }
        let old = GetConsoleOutputCP();
        if old != 0 {
            let _ = SetConsoleOutputCP(65001);
            Some(old)
        } else {
            None
        }
    }
}

#[cfg(windows)]
fn restore_console_cp(old: Option<u32>) {
    if let Some(old) = old {
        unsafe {
            let _ = windows_sys::Win32::System::Console::SetConsoleOutputCP(old);
        }
    }
}

/// True only for a console that belongs to this process alone, which is what a
/// double click or a desktop launcher gets. A console shared with cmd or
/// PowerShell is left alone so command output stays visible.
#[cfg(windows)]
fn detach_private_console() -> bool {
    use windows_sys::Win32::System::Console::{
        FreeConsole, GetConsoleProcessList, GetConsoleWindow,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
    unsafe {
        let window = GetConsoleWindow();
        if window.is_null() {
            return false;
        }
        let mut processes = [0u32; 8];
        let count = GetConsoleProcessList(processes.as_mut_ptr(), processes.len() as u32);
        if count == 1 && processes[0] == std::process::id() {
            // Hide the window before releasing it so the desktop launch does not
            // flash an empty console frame.
            ShowWindow(window, SW_HIDE);
            return FreeConsole() != 0;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_windows_release_stays_a_console_program() {
        // cmd and PowerShell only wait for console programs. Turning the
        // release build into a GUI-subsystem program breaks interactive create
        // and the terminal UI input again.
        assert!(
            !include_str!("main.rs").contains("windows_subsystem = \"windows\""),
            "the release executable must stay a console program"
        );
    }

    #[test]
    fn startup_errors_mask_secrets_and_home_user_names() {
        let raw =
            "could not open C:\\Users\\Joris\\AppData\\window: token=abc123secret password=hunter2";
        for line in [
            super::update_helper_failure(raw),
            super::window_failure(raw),
        ] {
            for secret in ["Joris", "abc123secret", "hunter2"] {
                assert!(!line.contains(secret), "{secret:?} leaked in {line:?}");
            }
            assert!(line.contains("[home]") && line.contains("[redacted]"));
        }
    }
}
