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
// shared UI talks to the Android Storage Access Framework instead. Picked
// files and folders are copied into the app sandbox and returned as paths.
pub mod rfd {
    use std::path::PathBuf;

    pub struct FileDialog {
        #[cfg(not(target_os = "android"))]
        inner: ::rfd::FileDialog,
        #[cfg(target_os = "android")]
        extensions: Vec<String>,
    }

    impl Default for FileDialog {
        fn default() -> Self {
            Self::new()
        }
    }

    impl FileDialog {
        pub fn new() -> Self {
            Self {
                #[cfg(not(target_os = "android"))]
                inner: ::rfd::FileDialog::new(),
                #[cfg(target_os = "android")]
                extensions: Vec::new(),
            }
        }

        #[cfg(not(target_os = "android"))]
        pub fn set_title(self, title: impl Into<String>) -> Self {
            Self {
                inner: self.inner.set_title(title),
            }
        }

        #[cfg(target_os = "android")]
        pub fn set_title(self, _title: impl Into<String>) -> Self {
            self
        }

        #[cfg(not(target_os = "android"))]
        pub fn add_filter(
            self,
            name: impl Into<String>,
            extensions: &[impl ToString],
        ) -> Self {
            Self {
                inner: self.inner.add_filter(name, extensions),
            }
        }

        #[cfg(target_os = "android")]
        pub fn add_filter(
            mut self,
            _name: impl Into<String>,
            extensions: &[impl ToString],
        ) -> Self {
            self.extensions = extensions
                .iter()
                .map(|extension| extension.to_string())
                .collect();
            self
        }

        pub fn pick_folder(self) -> Option<PathBuf> {
            #[cfg(not(target_os = "android"))]
            {
                self.inner.pick_folder()
            }
            #[cfg(target_os = "android")]
            {
                crate::android::pick_folder(false)
                    .map_err(|error| crate::applog::info(&error))
                    .ok()
                    .flatten()
            }
        }

        /// Destination folder for a new server. Android creates it inside the
        /// app sandbox; desktop shows the normal folder picker.
        pub fn pick_folder_for_new_server(self) -> Option<PathBuf> {
            #[cfg(not(target_os = "android"))]
            {
                self.inner.pick_folder()
            }
            #[cfg(target_os = "android")]
            {
                crate::android::pick_folder(true)
                    .map_err(|error| crate::applog::info(&error))
                    .ok()
                    .flatten()
            }
        }

        pub fn pick_file(self) -> Option<PathBuf> {
            #[cfg(not(target_os = "android"))]
            {
                self.inner.pick_file()
            }
            #[cfg(target_os = "android")]
            {
                let extensions = self.extensions.join(",");
                crate::android::pick_file(&extensions)
                    .map_err(|error| crate::applog::info(&error))
                    .ok()
                    .flatten()
            }
        }

        #[allow(dead_code)]
        pub fn save_file(self) -> Option<PathBuf> {
            #[cfg(not(target_os = "android"))]
            {
                self.inner.save_file()
            }
            #[cfg(target_os = "android")]
            {
                None
            }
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
