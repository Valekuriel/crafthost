#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::ffi::OsString;

use crafthost::app::App;

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();

    // A GUI-subsystem executable has no console of its own. Attach to the
    // parent console before any output, so --version and CLI errors are seen
    // in cmd and PowerShell.
    #[cfg(windows)]
    if !args.is_empty() {
        attach_parent_console();
    }

    // An explicit version query must not open a window or touch server state.
    if args.first().and_then(|arg| arg.to_str()) == Some("--version")
        || args.first().and_then(|arg| arg.to_str()) == Some("-V")
    {
        println!("{}", crafthost::version::version_line());
        return;
    }

    // The staged update starts in helper mode, waits for this process to exit,
    // swaps the executable, and relaunches it with the updated-version flag.
    if let Some(result) = crafthost::update::run_helper_from_args(args.iter().cloned()) {
        if let Err(error) = result {
            eprintln!("Crafthost update helper failed: {error}");
            std::process::exit(1);
        }
        return;
    }

    if !args.is_empty() {
        std::process::exit(crafthost::cli::run(&args));
    }

    // On a Linux box without a display the window cannot start. In an
    // interactive terminal show the CLI menu; otherwise print the help text.
    #[cfg(target_os = "linux")]
    if !crafthost::cli::display_available() {
        use std::io::IsTerminal;
        let mut command = if std::io::stdin().is_terminal() {
            OsString::from("tui")
        } else {
            OsString::from("--help")
        };
        std::process::exit(crafthost::cli::run(std::slice::from_mut(&mut command)));
    }

    let options = crafthost::window::native_options();
    if let Err(error) = eframe::run_native(
        crafthost::window::APP_NAME,
        options,
        Box::new(|cc| Ok(Box::new(App::new(&cc.egui_ctx)))),
    ) {
        eprintln!("Crafthost could not open its window: {error:?}");
        std::process::exit(1);
    }
}

/// A GUI-subsystem executable has no console of its own. When it was started
/// from cmd or PowerShell, attach to that parent console so `crafthost list`
/// prints there. A double click has no arguments and never reaches this path.
#[cfg(windows)]
fn attach_parent_console() {
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetConsoleMode, GetConsoleWindow, GetStdHandle, SetConsoleMode,
        ATTACH_PARENT_PROCESS, ENABLE_VIRTUAL_TERMINAL_PROCESSING, STD_OUTPUT_HANDLE,
    };

    unsafe {
        if GetConsoleWindow().is_null() && AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            return;
        }
        let output = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut mode = 0u32;
        if GetConsoleMode(output, &mut mode) != 0 {
            let _ = SetConsoleMode(output, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
        }
    }
}
