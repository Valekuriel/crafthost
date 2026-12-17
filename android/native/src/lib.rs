//! Native Android entry point for Crafthost.
//!
//! Android loads this crate as `libcrafthost_native.so` from the NativeActivity
//! and calls `android_main`. The same egui `App` that runs on the desktop then
//! draws directly with OpenGL ES through eframe/glow.

#[cfg(target_os = "android")]
mod android_entry {
    use winit::platform::android::activity::AndroidApp;

    // winit's AndroidApp is passed by value by the NativeActivity loader; this
    // is the signature winit expects even though the layout is opaque to C.
    #[allow(improper_ctypes_definitions)]
    #[no_mangle]
    pub extern "C" fn android_main(app: AndroidApp) {
        // Model::data_dir keeps the desktop override; on Android it must point
        // into the app sandbox instead of the unwritable root folder.
        if let Ok(dir) = crafthost::android::data_dir() {
            std::env::set_var("CRAFTHOST_DATA_DIR", dir);
        }
        let options = eframe::NativeOptions {
            android_app: Some(app),
            ..Default::default()
        };
        if let Err(error) = eframe::run_native(
            "Crafthost",
            options,
            Box::new(|cc| Ok(Box::new(crafthost::app::App::new(&cc.egui_ctx)))),
        ) {
            crafthost::applog::info(&format!("Android app failed: {error}"));
        }
    }
}
