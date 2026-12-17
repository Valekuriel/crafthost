pub mod app;
pub mod applog;
#[cfg(target_os = "android")]
pub mod android;
pub mod audit;
pub mod backup;
pub mod catalog;
pub mod changelog;
pub mod cli;
pub mod client_provision;
pub mod config_watch;
pub mod content_install;
pub mod content_source;
pub mod dashboard;
pub mod feedback;
pub mod files;
pub mod firewall;
pub mod heartbeat;
pub mod icons;
pub mod installed;
pub mod java_cleanup;
pub mod java_runtime;
pub mod join;
pub mod legal;
pub mod loader;
pub mod migration;
pub mod minecraft;
pub mod model;
pub mod mods;
pub mod motd;
pub mod multiworld;
pub mod node;
pub mod pack_host;
pub mod packs;
pub mod panel;
pub mod panel_service;
pub mod panel_web;
pub mod partners;
pub mod platform;
pub mod player_skin;
pub mod playit;
pub mod presets;
pub mod pro;
pub mod process_state;
pub mod resources;
// Desktop uses the native rfd picker. Android has no rfd backend, so the
// shared UI gets a small no-op dialog there.
pub mod rfd {
    #[cfg(not(target_os = "android"))]
    pub use ::rfd::FileDialog;

    #[cfg(target_os = "android")]
    #[derive(Default)]
    pub struct FileDialog;

    #[cfg(target_os = "android")]
    impl FileDialog {
        pub fn new() -> Self {
            Self
        }

        pub fn set_title(self, _title: impl Into<String>) -> Self {
            self
        }

        pub fn add_filter(self, _name: impl Into<String>, _extensions: &[impl AsRef<str>]) -> Self {
            self
        }

        pub fn pick_folder(self) -> Option<std::path::PathBuf> {
            None
        }

        pub fn pick_file(self) -> Option<std::path::PathBuf> {
            None
        }

        pub fn save_file(self) -> Option<std::path::PathBuf> {
            None
        }
    }
}
pub mod runtime;
pub mod schedule;
pub mod server_icon;
pub mod software;
pub mod status;
pub mod test_join;
pub mod theme;
pub mod totp;
pub mod tui;
pub mod tunnel;
pub mod ui;
pub mod update;
pub mod users;
pub mod version;
pub mod window;
pub mod wizard;
pub mod world_import;
