#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use crafthost::app::App;

fn main() -> eframe::Result {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    // Release smoke check; this stays a GUI app, but an explicit version query
    // must not open a window or touch any server state.
    if args.iter().any(|arg| {
        arg.to_str()
            .is_some_and(|arg| arg == "--version" || arg == "-V")
    }) {
        println!("{}", crafthost::version::version_line());
        return Ok(());
    }
    // The staged update starts in helper mode, waits for this process to exit,
    // swaps the executable, and relaunches it with the updated-version flag.
    if let Some(result) = crafthost::update::run_helper_from_args(args) {
        if let Err(error) = result {
            eprintln!("Crafthost update helper failed: {error}");
            std::process::exit(1);
        }
        return Ok(());
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1300.0, 840.0])
            .with_min_inner_size([1020.0, 640.0])
            .with_title("Crafthost"),
        ..Default::default()
    };

    eframe::run_native(
        "Crafthost",
        options,
        Box::new(|cc| Ok(Box::new(App::new(&cc.egui_ctx)))),
    )
}
