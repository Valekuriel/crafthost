//! Operating-system boundaries.
//!
//! The app is one program on Windows and Linux. Code that must differ between
//! them stays here or in the small `sys` module selected below, so the rest of
//! the app does not carry platform `if` chains.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(windows)]
#[path = "sys_windows.rs"]
mod sys;

#[cfg(any(target_os = "linux", target_os = "android"))]
#[path = "sys_linux.rs"]
mod sys;

#[cfg(not(any(windows, target_os = "linux", target_os = "android")))]
#[path = "sys_other.rs"]
mod sys;

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Sets the cooperative shutdown flag from the platform signal handler. The
/// flag is safe to set from a signal handler; the agent loop polls it.
pub(crate) fn request_shutdown() {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
}

pub fn shutdown_requested() -> bool {
    SHUTDOWN_REQUESTED.load(Ordering::SeqCst)
}

/// Installs the Ctrl+C/SIGINT and SIGTERM handler once for the process.
pub fn install_shutdown_handler() -> bool {
    sys::install_shutdown_handler()
}

/// The app data folder in the platform's usual location. The caller adds the
/// app name only through this module, so Linux uses `$XDG_DATA_HOME/crafthost`
/// (normally `~/.local/share/crafthost`) and Windows keeps `%APPDATA%\\Crafthost`.
pub fn app_data_dir() -> PathBuf {
    #[cfg(target_os = "android")]
    {
        // The private app data folder from MainActivity.dataDir. Android has
        // no writable home or documents folder for the app.
        if let Ok(dir) = crate::android::data_dir() {
            return PathBuf::from(dir);
        }
    }
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(app_folder_name())
}

/// Default folder for new Minecraft servers. On Windows and Linux this is
/// `Documents/Crafthost servers`. On Android it lives in the writable private
/// app folder, next to the folders the document picker creates.
pub fn default_servers_dir() -> PathBuf {
    #[cfg(target_os = "android")]
    {
        crate::model::data_dir().join("servers")
    }
    #[cfg(not(target_os = "android"))]
    {
        dirs::document_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Crafthost servers")
    }
}

/// Scratch folder for downloads and staging. Android has no shared writable
/// `/tmp`, so the app uses a folder inside its own data folder there.
pub fn temp_dir() -> PathBuf {
    #[cfg(target_os = "android")]
    {
        let dir = crate::model::data_dir().join("tmp");
        let _ = std::fs::create_dir_all(&dir);
        dir
    }
    #[cfg(not(target_os = "android"))]
    {
        std::env::temp_dir()
    }
}

/// True when the system file manager can open a server folder. Android keeps
/// server folders in the app-private storage, where no file manager can open
/// them; the in-app Files tab shows the same files instead.
pub fn open_folder_supported() -> bool {
    !cfg!(target_os = "android")
}

/// True when an I/O error means the target path cannot be written (read-only
/// file system or missing permission).
pub fn is_not_writable(error: &std::io::Error) -> bool {
    if matches!(
        error.kind(),
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
    ) {
        return true;
    }
    // EROFS is 30 on Linux and Android; Windows access denied is 5.
    if matches!(error.raw_os_error(), Some(30) | Some(5)) {
        return true;
    }
    let text = error.to_string();
    text.contains("Read-only file system") || text.contains("os error 30")
}

/// Plain-language message for a folder that cannot be created or written.
/// It names the path and tells the user what to do instead of showing a raw
/// `os error 30`.
pub fn write_error(path: &Path, error: &std::io::Error) -> String {
    if is_not_writable(error) {
        #[cfg(target_os = "android")]
        let advice = format!(
            "Choose a folder inside the app storage, for example {}.",
            default_servers_dir().display()
        );
        #[cfg(not(target_os = "android"))]
        let advice =
            "Choose another folder, for example under Documents, or check its permissions."
                .to_string();
        format!(
            "The folder {} is not writable. {advice} Then try again.",
            path.display()
        )
    } else {
        format!("could not create {}: {error}", path.display())
    }
}

fn app_folder_name() -> &'static str {
    if cfg!(target_os = "linux") {
        "crafthost"
    } else {
        "Crafthost"
    }
}

/// Windows can add an inbound rule for the managed Java executable. Linux
/// distributions have different firewall tools, so Crafthost never changes
/// them and shows the port instead.
pub fn automatic_firewall_supported() -> bool {
    cfg!(windows)
}

/// Clear Linux hint for the exact TCP port a server listens on.
pub fn firewall_hint(port: u16) -> String {
    #[cfg(target_os = "linux")]
    {
        format!(
            "Automatic firewall rules are not available on Linux. If players on another device \
             cannot connect, allow inbound TCP port {port} in your firewall. Crafthost never runs \
             firewall commands."
        )
    }
    #[cfg(target_os = "android")]
    {
        format!(
            "Automatic firewall rules are not available on Android. If players on another device \
             cannot connect, allow inbound TCP port {port} in your network or router firewall. \
             Crafthost never runs firewall commands."
        )
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = port;
        "Automatic firewall rules are Windows-only. Allow Java in your system firewall if needed."
            .to_string()
    }
}

/// In-app updates use the package for the running install type: a Windows EXE,
/// an AppImage, a Debian/RPM package handed to the system installer, or an
/// Android APK handed to the Android package installer.
pub fn app_updates_supported() -> bool {
    cfg!(any(windows, target_os = "linux", target_os = "android"))
}

/// Short name used in sentences such as "one claim per Windows user".
pub fn account_user() -> &'static str {
    if cfg!(windows) {
        "Windows user"
    } else if cfg!(target_os = "linux") {
        "Linux user"
    } else if cfg!(target_os = "android") {
        "Android user"
    } else {
        "user"
    }
}

/// How account-scoped local state is described in the UI.
pub fn account_scope() -> &'static str {
    if cfg!(windows) {
        "this Windows user"
    } else if cfg!(target_os = "linux") {
        "this Linux user"
    } else if cfg!(target_os = "android") {
        "this Android device"
    } else {
        "this user"
    }
}

/// How the local secrets (Discord token and playit.gg account secret) are
/// protected at rest.
pub fn secret_storage_label() -> &'static str {
    if cfg!(windows) {
        "Windows DPAPI"
    } else if cfg!(target_os = "linux") {
        "the system keyring (Linux Secret Service), or a private file that only this user can read when no keyring is available"
    } else if cfg!(target_os = "android") {
        "an Android Keystore encrypted app file"
    } else {
        "a private local file"
    }
}

pub mod java {
    #[cfg(target_os = "linux")]
    use std::path::Path;

    /// The Java executable inside a managed runtime.
    pub fn executable_name() -> &'static str {
        if cfg!(windows) {
            "java.exe"
        } else {
            "java"
        }
    }

    /// Human-readable name of the runtime provider on this platform.
    pub fn provider_label() -> &'static str {
        if cfg!(target_os = "android") {
            "OpenJDK for Android (AngelAuraMC build)"
        } else {
            "Eclipse Temurin JDK"
        }
    }

    /// Where a user can download a Java runtime manually.
    pub fn manual_download_url() -> &'static str {
        if cfg!(target_os = "android") {
            "https://github.com/AngelAuraMC/angelauramc-openjdk-build/releases"
        } else {
            "https://adoptium.net/temurin/releases/"
        }
    }

    /// Origin text stored in the runtime manifest.
    pub fn managed_origin() -> &'static str {
        if cfg!(target_os = "android") {
            "downloaded from the Android OpenJDK build"
        } else {
            "downloaded from Adoptium"
        }
    }

    /// Android ABI name used by the Android OpenJDK release assets.
    pub fn android_jre_arch() -> Option<&'static str> {
        if cfg!(target_arch = "aarch64") {
            Some("arm64")
        } else if cfg!(target_arch = "x86_64") {
            Some("x86_64")
        } else {
            None
        }
    }

    /// A downloadable Android JRE (OpenJDK Android build) for a Java major.
    /// Returns `(url, sha256, release_label)`.
    pub fn android_jre_asset(
        major: u32,
        arch: &str,
    ) -> Option<(&'static str, &'static str, &'static str)> {
        let (tag, version) = match major {
            8 => ("download_jre8", "OpenJDK 8 for Android"),
            17 => ("download", "OpenJDK 17 for Android"),
            21 => ("download_jre21", "OpenJDK 21 for Android"),
            25 => ("download_jre25", "OpenJDK 25 for Android"),
            _ => return None,
        };
        let checksum = match (major, arch) {
            (8, "arm64") => "9a59124d9791957d55c68be664ab76831f336cf2e1e1cd4414220c6fdbf0e06d",
            (8, "x86_64") => "b1fbcef4965c17925894febe8216d089c6dd47b37950b5f945a89616443c1d0e",
            (17, "arm64") => "e162c860fe05ee4a4e4af7606437419879f6c748386a7b09fa77d10db6a64091",
            (17, "x86_64") => "893e27d2aed8b40407f29fe939e2a0f193e5d55f72892a303db634b0808a2b61",
            (21, "arm64") => "8d41ec401ee59f7722df60ed991f81ad146e130452804bfdd8a05d3436f7bbfe",
            (21, "x86_64") => "cb88723961f5f9ad63afa1f212eb199816c27cabfd7dc66567bde1d8fb69713b",
            (25, "arm64") => "d3eb7afe2240c26728a1bb440502c5f18ac3883e932d202dd7f0c9bcbbce4c37",
            (25, "x86_64") => "7fca862ee1b2d5fe23cd9c9c3d9b7ad3c241947ad1a6cc9464ef2e674867105d",
            _ => return None,
        };
        let url = match (major, arch) {
            (8, "arm64") => "https://github.com/AngelAuraMC/angelauramc-openjdk-build/releases/download/download_jre8/jre8-android-arm64.tar.xz",
            (8, "x86_64") => "https://github.com/AngelAuraMC/angelauramc-openjdk-build/releases/download/download_jre8/jre8-android-x86_64.tar.xz",
            (17, "arm64") => "https://github.com/AngelAuraMC/angelauramc-openjdk-build/releases/download/download/jre17-android-arm64.tar.xz",
            (17, "x86_64") => "https://github.com/AngelAuraMC/angelauramc-openjdk-build/releases/download/download/jre17-android-x86_64.tar.xz",
            (21, "arm64") => "https://github.com/AngelAuraMC/angelauramc-openjdk-build/releases/download/download_jre21/jre21-android-arm64.tar.xz",
            (21, "x86_64") => "https://github.com/AngelAuraMC/angelauramc-openjdk-build/releases/download/download_jre21/jre21-android-x86_64.tar.xz",
            (25, "arm64") => "https://github.com/AngelAuraMC/angelauramc-openjdk-build/releases/download/download_jre25/jre25-android-arm64.tar.xz",
            (25, "x86_64") => "https://github.com/AngelAuraMC/angelauramc-openjdk-build/releases/download/download_jre25/jre25-android-x86_64.tar.xz",
            _ => return None,
        };
        let _ = tag;
        Some((url, checksum, version))
    }

    /// Adoptium's OS and architecture names used by the release API.
    pub fn adoptium_platform() -> (&'static str, &'static str) {
        let os = if cfg!(windows) {
            "windows"
        } else if cfg!(target_os = "macos") {
            "mac"
        } else {
            "linux"
        };
        let arch = if cfg!(target_arch = "aarch64") {
            "aarch64"
        } else {
            "x64"
        };
        (os, arch)
    }

    /// The archive format the managed runtime uses on this platform.
    pub fn archive_name() -> &'static str {
        if cfg!(target_os = "android") {
            "jre-android.tar.xz"
        } else if cfg!(windows) {
            "jdk.zip"
        } else {
            "jdk.tar.gz"
        }
    }

    /// Unpack a Linux JRE/JDK archive without external programs. Tar entries
    /// keep their mode bits, so `bin/java` stays executable for a copied
    /// per-server runtime.
    #[cfg(target_os = "linux")]
    pub fn extract_tar_gz(
        archive: &Path,
        root: &Path,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<(), String> {
        use std::sync::atomic::Ordering;

        let file = std::fs::File::open(archive)
            .map_err(|error| format!("{}: {error}", archive.display()))?;
        let decoder = flate2::read::GzDecoder::new(file);
        let mut tar = tar::Archive::new(decoder);
        let entries = tar
            .entries()
            .map_err(|error| format!("could not read {}: {error}", archive.display()))?;
        for entry in entries {
            if cancel.load(Ordering::SeqCst) {
                return Err("Java installation was cancelled".to_string());
            }
            let mut entry =
                entry.map_err(|error| format!("could not read {}: {error}", archive.display()))?;
            entry
                .unpack_in(root)
                .map_err(|error| format!("could not extract {}: {error}", archive.display()))?;
        }
        Ok(())
    }
}

pub mod playit {
    use std::path::Path;

    /// File name of the installed agent.
    pub fn agent_file_name() -> &'static str {
        if cfg!(windows) {
            "playitd.exe"
        } else {
            "playitd"
        }
    }

    /// The official playit.gg release asset, if the vendor publishes one for
    /// this platform. The caller turns `None` into an explicit unsupported
    /// message; it never guesses an asset.
    pub fn asset_name() -> Option<&'static str> {
        if cfg!(all(windows, target_arch = "x86_64")) {
            Some("playitd-windows-x86_64.exe")
        } else if cfg!(all(windows, target_arch = "x86")) {
            Some("playitd-windows-x86.exe")
        } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            Some("playit-linux-amd64")
        } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            Some("playit-linux-aarch64")
        } else {
            None
        }
    }

    /// The agent's local control socket. Windows accepts the namespaced
    /// interprocess form. Linux uses a private filesystem socket because the
    /// Windows named-pipe syntax is not a Unix socket path.
    pub fn agent_socket(root: &Path, pid: u32) -> String {
        #[cfg(windows)]
        {
            let _ = root;
            format!("@crafthost-playit-{pid}")
        }
        #[cfg(not(windows))]
        {
            root.join(format!(".agent-{pid}.sock"))
                .to_string_lossy()
                .into_owned()
        }
    }

    /// Where the account secret is stored. Windows keeps the existing DPAPI
    /// marker. Linux uses the desktop keyring, with a 0600 file fallback in
    /// the app data folder when no Secret Service is available.
    pub fn secret_file_name() -> &'static str {
        if cfg!(windows) {
            "secret.dpapi"
        } else {
            "secret"
        }
    }
}

pub mod process {
    use super::sys;

    pub use sys::cpu_ticks_per_second;

    /// The process creation identity. It is stable for the life of the process
    /// and is used to reject a reused PID.
    pub fn start_time(pid: u32) -> Option<u64> {
        sys::process_start_time(pid)
    }

    /// Creation identity and whether the process is still running.
    pub fn snapshot(pid: u32) -> Option<(u64, bool)> {
        sys::process_snapshot(pid)
    }

    /// Force-stop exactly one process after its identity was checked.
    pub fn terminate(pid: u32) -> bool {
        sys::terminate_process(pid)
    }

    pub fn named_running(name: &str) -> bool {
        sys::process_named_running(name)
    }
}

pub mod resources {
    use super::sys;
    use std::path::Path;

    pub fn system_cpu_ticks() -> Option<(u64, u64)> {
        sys::system_cpu_ticks()
    }

    pub fn system_ram() -> Option<(u64, u64)> {
        sys::system_ram()
    }

    pub fn disk_free(path: &Path) -> Option<u64> {
        sys::free_disk(path)
    }

    /// Free and total bytes of the filesystem that holds `path`.
    pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
        sys::disk_space(path)
    }

    /// CPU ticks for a process and its children, and resident memory bytes.
    pub fn process_usage(pid: u32) -> Option<(u64, u64)> {
        sys::process_usage(pid)
    }

    pub fn cpu_ticks_per_second() -> f64 {
        sys::cpu_ticks_per_second()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_error_explains_an_unwritable_folder_without_a_raw_os_error() {
        let path =
            PathBuf::from("/data/user/0/com.crafthost.android/files/crafthost/servers/my-server");
        let error = std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "Read-only file system (os error 30)",
        );
        let message = write_error(&path, &error);
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert!(message.contains("not writable"), "{message}");
        assert!(!message.contains("os error 30"), "{message}");
        assert!(
            message.contains("Choose") || message.contains("App"),
            "{message}"
        );
    }

    #[test]
    fn default_servers_dir_matches_the_platform_storage() {
        let dir = default_servers_dir();
        if cfg!(target_os = "android") {
            assert!(dir.starts_with(crate::model::data_dir()));
        } else {
            assert!(dir.ends_with("Crafthost servers"));
        }
    }

    #[test]
    fn open_folder_is_offered_only_where_a_file_manager_can_open_it() {
        if cfg!(target_os = "android") {
            assert!(!open_folder_supported());
        } else {
            assert!(open_folder_supported());
        }
    }

    #[test]
    fn platform_paths_have_no_duplicate_app_folder() {
        let path = app_data_dir();
        let name = path.file_name().and_then(|name| name.to_str()).unwrap();
        if cfg!(target_os = "linux") {
            assert_eq!(name, "crafthost");
        } else if cfg!(windows) {
            assert_eq!(name, "Crafthost");
        }
    }

    #[test]
    fn java_and_playit_names_match_the_platform() {
        assert_eq!(
            java::executable_name(),
            if cfg!(windows) { "java.exe" } else { "java" }
        );
        let expected_archive = if cfg!(windows) {
            ".zip"
        } else if cfg!(target_os = "android") {
            ".tar.xz"
        } else {
            ".tar.gz"
        };
        assert!(java::archive_name().ends_with(expected_archive));
        if cfg!(any(windows, target_os = "linux")) {
            assert!(playit::asset_name().is_some());
        }
        assert!(playit::agent_file_name().starts_with("playitd"));
    }

    #[test]
    fn firewall_capability_matches_windows_only() {
        assert_eq!(automatic_firewall_supported(), cfg!(windows));
        let hint = firewall_hint(25565);
        if cfg!(target_os = "linux") {
            assert!(hint.contains("25565"));
            assert!(hint.contains("never runs firewall commands"));
        }
    }

    #[test]
    fn app_updates_are_supported_on_windows_linux_and_android() {
        assert_eq!(
            app_updates_supported(),
            cfg!(any(windows, target_os = "linux", target_os = "android"))
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_tar_extraction_keeps_the_java_executable_mode() {
        use std::io::Write;

        let root = std::env::temp_dir().join(format!(
            "crafthost-tar-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        let source = root.join("source/jdk-21/bin");
        std::fs::create_dir_all(&source).unwrap();
        let java = source.join("java");
        std::fs::write(&java, b"fake java").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&java, std::fs::Permissions::from_mode(0o755)).unwrap();

        let archive = root.join("jdk.tar.gz");
        let file = std::fs::File::create(&archive).unwrap();
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        builder
            .append_dir_all("jdk-21", root.join("source/jdk-21"))
            .unwrap();
        builder.finish().unwrap();
        let encoder = builder.into_inner().unwrap();
        let mut file = encoder.finish().unwrap();
        file.flush().unwrap();

        let target = root.join("target");
        std::fs::create_dir_all(&target).unwrap();
        java::extract_tar_gz(
            &archive,
            &target,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        let extracted = target.join("jdk-21/bin/java");
        assert_eq!(std::fs::read(&extracted).unwrap(), b"fake java");
        assert_ne!(
            std::fs::metadata(extracted).unwrap().permissions().mode() & 0o111,
            0,
            "bin/java must stay executable after extraction"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
