#[cfg(target_os = "android")]
pub mod android;
pub mod app;
pub mod applog;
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
// shared UI starts the Android Storage Access Framework instead and polls the
// result later. Blocking the native thread while the system picker is open
// would freeze input dispatch and Android would kill the app with an ANR.
pub mod rfd {
    use std::path::PathBuf;

    /// What the picked file or folder is for. Android delivers the result on a
    /// later frame, so the UI needs to remember which action started the pick.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum PickAction {
        NewServerFolder,
        ImportServerFolder,
        WorldFolder,
        WorldZip,
        WizardServerFolder,
        WizardWorldFolder,
        WizardWorldZip,
        TestJoinClient,
        ServerIcon(String),
        ProFolder(String),
        CustomJar(String),
    }

    pub struct FileDialog {
        #[cfg(not(target_os = "android"))]
        inner: ::rfd::FileDialog,
        #[cfg(target_os = "android")]
        pub(crate) extensions: Vec<String>,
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
        pub fn add_filter(self, name: impl Into<String>, extensions: &[impl ToString]) -> Self {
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

        /// Desktop blocks inside the native picker. Android callers use
        /// `App::pick_file_for` / `App::pick_folder_for`, which return None and
        /// deliver the result on a later frame.
        pub fn pick_folder(self) -> Option<PathBuf> {
            #[cfg(not(target_os = "android"))]
            {
                self.inner.pick_folder()
            }
            #[cfg(target_os = "android")]
            {
                None
            }
        }

        /// Destination folder for a new server.
        pub fn pick_folder_for_new_server(self) -> Option<PathBuf> {
            #[cfg(not(target_os = "android"))]
            {
                self.inner.pick_folder()
            }
            #[cfg(target_os = "android")]
            {
                None
            }
        }

        pub fn pick_file(self) -> Option<PathBuf> {
            #[cfg(not(target_os = "android"))]
            {
                self.inner.pick_file()
            }
            #[cfg(target_os = "android")]
            {
                None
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

    #[cfg(target_os = "android")]
    struct PendingPick {
        id: i32,
        action: PickAction,
    }

    #[cfg(target_os = "android")]
    static PENDING_PICK: std::sync::Mutex<Option<PendingPick>> = std::sync::Mutex::new(None);

    #[cfg(target_os = "android")]
    static NEXT_PICK_ID: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(1);

    #[cfg(target_os = "android")]
    fn begin_pick(
        action: PickAction,
        start: impl FnOnce(i32) -> Result<bool, String>,
    ) -> Result<(), String> {
        {
            let guard = PENDING_PICK
                .lock()
                .map_err(|_| "The Android picker state is unavailable.".to_string())?;
            if guard.is_some() {
                return Err("A file picker is already open.".to_string());
            }
        }
        let id = NEXT_PICK_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if !start(id)? {
            return Err("A file picker is already open.".to_string());
        }
        let mut guard = PENDING_PICK
            .lock()
            .map_err(|_| "The Android picker state is unavailable.".to_string())?;
        *guard = Some(PendingPick { id, action });
        Ok(())
    }

    #[cfg(target_os = "android")]
    pub fn begin_file(dialog: FileDialog, action: PickAction) -> Result<(), String> {
        let extensions = dialog.extensions.join(",");
        begin_pick(action, |id| {
            crate::android::request_pick_file(&extensions, id)
        })
    }

    #[cfg(target_os = "android")]
    pub fn begin_folder(for_new_server: bool, action: PickAction) -> Result<(), String> {
        begin_pick(action, |id| {
            crate::android::request_pick_folder(for_new_server, id)
        })
    }

    #[cfg(target_os = "android")]
    pub fn pick_pending() -> bool {
        PENDING_PICK
            .lock()
            .map(|guard| guard.is_some())
            .unwrap_or(false)
    }

    /// Finished Android pick as `(action, path)`. A None path means the user
    /// cancelled or the copy failed; the pending action is then cleared too.
    #[cfg(target_os = "android")]
    pub fn take_pick_result() -> Option<(PickAction, Option<PathBuf>)> {
        match crate::android::take_pick_result() {
            Ok(Some((id, path))) => {
                let mut guard = PENDING_PICK.lock().ok()?;
                let pending = guard.take()?;
                if pending.id == id {
                    Some((pending.action, path))
                } else {
                    None
                }
            }
            Ok(None) => None,
            Err(error) => {
                crate::applog::info(&error);
                if let Ok(mut guard) = PENDING_PICK.lock() {
                    *guard = None;
                }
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
