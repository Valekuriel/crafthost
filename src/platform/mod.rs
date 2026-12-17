//! Operating-system boundaries.
//!
//! The app is one program on Windows and Linux. Code that must differ between
//! them stays here or in the small `sys` module selected below, so the rest of
//! the app does not carry platform `if` chains.

use std::path::PathBuf;

#[cfg(windows)]
#[path = "sys_windows.rs"]
mod sys;

#[cfg(target_os = "linux")]
#[path = "sys_linux.rs"]
mod sys;

#[cfg(not(any(windows, target_os = "linux")))]
#[path = "sys_other.rs"]
mod sys;

/// The app data folder in the platform's usual location. The caller adds the
/// app name only through this module, so Linux uses `$XDG_DATA_HOME/crafthost`
/// (normally `~/.local/share/crafthost`) and Windows keeps `%APPDATA%\\Crafthost`.
pub fn app_data_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(app_folder_name())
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

/// How the local playit secret is protected at rest.
pub fn secret_storage_label() -> &'static str {
    if cfg!(windows) {
        "Windows DPAPI"
    } else if cfg!(target_os = "linux") {
        "a private file that only this user can read"
    } else if cfg!(target_os = "android") {
        "a private app file"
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

    /// The archive format Adoptium publishes for this platform.
    pub fn archive_name() -> &'static str {
        if cfg!(windows) {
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
    /// marker. Linux uses a 0600 file in the app data folder.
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
        assert!(java::archive_name().ends_with(if cfg!(windows) { ".zip" } else { ".tar.gz" }));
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
