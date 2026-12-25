//! Moving a Crafthost installation between an installed copy (on PATH) and a
//! portable copy (its own folder), without manual file copying.
//!
//! Platform checks done before this module was written:
//! - Windows: a running `.exe` can be renamed inside its volume but cannot be
//!   overwritten or deleted. The old copy is therefore renamed beside itself
//!   and removed by the new instance at start. The per-user PATH lives in
//!   `HKCU\Environment`, so no administrator rights are needed.
//! - Linux: a running binary can be renamed or unlinked. A copy owned by a
//!   deb or rpm package must not be moved by the app, because the package
//!   manager owns its files. An AppImage is a single portable file that
//!   updates itself in place, so it has no installed mode to switch to. A
//!   loose Linux binary moves to `~/.local/bin` only when that folder is
//!   already on PATH; Crafthost never edits shell profiles.
//! - Android: an installed app package cannot be converted to a portable copy.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::update::{InstallMethod, UpdateKind};

/// Internal flag on the moved copy's command line. The new instance removes
/// the retired old executable and, when it is empty, the old Crafthost folder.
pub const CLEANUP_FLAG: &str = "--crafthost-moved-from";
pub const PORTABLE_MARKER: &str = "portable.txt";
const PORTABLE_MARKER_ALT: &str = "crafthost-portable.txt";
const LINUX_INSTALL_NAME: &str = "crafthost";

/// Result of a move. `Restarted` means a new copy started and the caller should
/// close itself. `InPlace` means the running file already sits at the target
/// path (for example a portable marker in the standard Crafthost folder), so
/// only PATH and the portable marker changed and nothing has to restart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MoveOutcome {
    Restarted(PathBuf),
    InPlace(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveMode {
    ToPortable,
    ToInstalled,
}

impl MoveMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::ToPortable => "Move to portable",
            Self::ToInstalled => "Move to installed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host {
    Windows,
    Linux,
    Other,
}

pub fn current_host() -> Host {
    if cfg!(windows) {
        Host::Windows
    } else if cfg!(target_os = "linux") {
        Host::Linux
    } else {
        Host::Other
    }
}

/// What the installation card shows and which move it offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveSupport {
    pub method: InstallMethod,
    pub kind: Option<UpdateKind>,
    pub direction: Option<MoveMode>,
    /// Why a move is not possible, or a short note about the current type.
    pub reason: Option<String>,
}

/// Where a move goes and which folders change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveTarget {
    pub mode: MoveMode,
    pub source_exe: PathBuf,
    pub target_exe: PathBuf,
    pub path_add: Option<PathBuf>,
    pub path_remove: Option<PathBuf>,
    pub write_portable_marker: bool,
    /// Old folder to remove after the move when it is empty and belongs to
    /// Crafthost (the standard Windows install folder).
    pub retire_folder: Option<PathBuf>,
}

fn clean_path_text_for(host: Host, value: &str) -> String {
    let cleaned = value
        .trim()
        .trim_matches('"')
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string();
    if host == Host::Windows {
        cleaned.to_ascii_lowercase()
    } else {
        cleaned
    }
}

fn clean_path_text(value: &str) -> String {
    clean_path_text_for(current_host(), value)
}

fn same_folder(left: &str, right: &str) -> bool {
    clean_path_text(left) == clean_path_text(right)
}

/// True when two file paths name the same file on this computer.
pub fn same_exe_path(left: &Path, right: &Path) -> bool {
    clean_path_text_for(current_host(), &left.to_string_lossy())
        == clean_path_text_for(current_host(), &right.to_string_lossy())
}

fn path_contains_host(host: Host, path_value: &str, folder: &Path) -> bool {
    let separator = if host == Host::Windows { ';' } else { ':' };
    let folder = clean_path_text_for(host, &folder.to_string_lossy());
    path_value
        .split(separator)
        .any(|entry| !entry.trim().is_empty() && clean_path_text_for(host, entry) == folder)
}

/// True when `folder` is one of the folders in a PATH-style value.
pub fn path_contains(path_value: &str, folder: &Path) -> bool {
    path_contains_host(current_host(), path_value, folder)
}

/// The standard Crafthost install folder on Windows.
pub fn windows_install_folder(local_appdata: &Path) -> PathBuf {
    local_appdata.join("Crafthost")
}

/// The user-local install folder on Linux.
pub fn linux_install_folder(home: &Path) -> PathBuf {
    home.join(".local").join("bin")
}

/// True when the running file belongs to a deb or rpm package. A loose copy
/// running on Debian or Ubuntu is not package-managed just because the system
/// is Debian-based.
pub fn package_managed(kind: Option<UpdateKind>, exe: &Path) -> bool {
    if !matches!(kind, Some(UpdateKind::Deb | UpdateKind::Rpm)) {
        return false;
    }
    exe.parent().is_some_and(|folder| {
        let text = folder.to_string_lossy().replace('\\', "/");
        text.starts_with("/usr/") || text.starts_with("/opt/")
    })
}

pub fn installed_folder(
    host: Host,
    kind: Option<UpdateKind>,
    local_appdata: Option<&Path>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    match host {
        Host::Windows if kind == Some(UpdateKind::Windows) => {
            local_appdata.map(windows_install_folder)
        }
        Host::Linux => home.map(linux_install_folder),
        _ => None,
    }
}

pub fn target_exe_name(kind: Option<UpdateKind>) -> &'static str {
    match kind {
        Some(UpdateKind::Windows) => crate::cli::INSTALLED_EXE_NAME,
        _ => LINUX_INSTALL_NAME,
    }
}

fn no_move(kind: Option<UpdateKind>, method: InstallMethod, reason: &str) -> MoveSupport {
    MoveSupport {
        method,
        kind,
        direction: None,
        reason: Some(reason.to_string()),
    }
}

/// Decides whether this copy can be moved and in which direction.
pub fn support_host(
    host: Host,
    kind: Option<UpdateKind>,
    method: InstallMethod,
    exe: &Path,
    path_value: &str,
    local_appdata: Option<&Path>,
    home: Option<&Path>,
) -> MoveSupport {
    if kind == Some(UpdateKind::Apk) {
        return no_move(
            kind,
            method,
            "Moving the installation is not available for the Android app.",
        );
    }
    if kind == Some(UpdateKind::AppImage) {
        return no_move(
            kind,
            method,
            "This is an AppImage, a single portable file that updates itself in place. There is no installed copy to switch to; move the file yourself if you want it in another folder.",
        );
    }
    if package_managed(kind, exe) {
        return no_move(
            kind,
            method,
            "This Crafthost was installed as a system package. The package manager owns its files, so Crafthost does not move it. Install or remove it with your package manager instead.",
        );
    }
    match host {
        Host::Windows if kind == Some(UpdateKind::Windows) => MoveSupport {
            method,
            kind,
            direction: Some(match method {
                InstallMethod::Portable => MoveMode::ToInstalled,
                InstallMethod::Installed => MoveMode::ToPortable,
            }),
            reason: None,
        },
        Host::Linux => {
            if method == InstallMethod::Portable {
                let Some(folder) = installed_folder(host, kind, local_appdata, home) else {
                    return no_move(kind, method, "The home folder could not be found.");
                };
                if !path_contains_host(host, path_value, &folder) {
                    return no_move(
                        kind,
                        method,
                        &format!(
                            "Add {} to your PATH first, then try again. Crafthost does not edit shell profiles.",
                            folder.display().to_string().replace('\\', "/")
                        ),
                    );
                }
                MoveSupport {
                    method,
                    kind,
                    direction: Some(MoveMode::ToInstalled),
                    reason: None,
                }
            } else {
                MoveSupport {
                    method,
                    kind,
                    direction: Some(MoveMode::ToPortable),
                    reason: None,
                }
            }
        }
        _ => no_move(
            kind,
            method,
            "Moving the installation is not available on this system.",
        ),
    }
}

/// Support for this computer with an explicit method, so the settings window
/// can honour its test override without changing where the test binary lives.
pub fn support_with(method: InstallMethod, exe: &Path) -> MoveSupport {
    let path = std::env::var("PATH").unwrap_or_default();
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let home = home_folder();
    support_host(
        current_host(),
        crate::update::current_kind(),
        method,
        exe,
        &path,
        local.as_deref(),
        home.as_deref(),
    )
}

/// Support for the running copy, reading this computer's real values.
pub fn support() -> MoveSupport {
    let exe = std::env::current_exe().unwrap_or_default();
    support_with(crate::update::install_method(), &exe)
}

fn home_folder() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()))
        .map(PathBuf::from)
}

fn exe_folder_for(host: Host, exe: &Path) -> Option<PathBuf> {
    if host == Host::Windows {
        let text = exe.to_string_lossy();
        let index = text.rfind(['/', '\\'])?;
        Some(PathBuf::from(&text[..index.max(1)]))
    } else {
        exe.parent().map(Path::to_path_buf)
    }
}

/// Pure move plan. `dest_folder` is only used for `ToPortable`.
pub fn plan_target_host(
    host: Host,
    kind: Option<UpdateKind>,
    method: InstallMethod,
    exe: &Path,
    dest_folder: Option<&Path>,
    local_appdata: Option<&Path>,
    home: Option<&Path>,
) -> Result<MoveTarget, String> {
    let mode = match (host, kind) {
        (Host::Windows, Some(UpdateKind::Windows)) => {
            if method == InstallMethod::Portable {
                MoveMode::ToInstalled
            } else {
                MoveMode::ToPortable
            }
        }
        (Host::Linux, _) if !package_managed(kind, exe) && kind != Some(UpdateKind::AppImage) => {
            if method == InstallMethod::Portable {
                MoveMode::ToInstalled
            } else {
                MoveMode::ToPortable
            }
        }
        _ => return Err("Moving the installation is not available for this copy.".to_string()),
    };
    let source_folder = exe_folder_for(host, exe)
        .ok_or_else(|| "could not find the program folder.".to_string())?;
    let name = target_exe_name(kind);
    match mode {
        MoveMode::ToInstalled => {
            let folder = installed_folder(host, kind, local_appdata, home)
                .ok_or_else(|| "the install folder could not be found.".to_string())?;
            let target = folder.join(name);
            let remove_source = (host == Host::Windows)
                .then(|| {
                    (!same_folder(&source_folder.to_string_lossy(), &folder.to_string_lossy()))
                        .then(|| source_folder.clone())
                })
                .flatten();
            Ok(MoveTarget {
                mode,
                source_exe: exe.to_path_buf(),
                target_exe: target,
                path_add: (host == Host::Windows).then(|| folder.clone()),
                path_remove: remove_source,
                write_portable_marker: false,
                retire_folder: None,
            })
        }
        MoveMode::ToPortable => {
            let target_folder = dest_folder
                .filter(|folder| !folder.as_os_str().is_empty())
                .ok_or_else(|| "Choose a folder for the portable copy.".to_string())?;
            let target = target_folder.join(name);
            let path_remove = (host == Host::Windows).then(|| source_folder.clone());
            let retire_folder = (host == Host::Windows
                && source_folder == windows_install_folder(local_appdata.unwrap_or(Path::new(""))))
            .then(|| source_folder.clone());
            Ok(MoveTarget {
                mode,
                source_exe: exe.to_path_buf(),
                target_exe: target,
                path_add: None,
                path_remove,
                write_portable_marker: true,
                retire_folder,
            })
        }
    }
}

/// Copies the running executable to the target path through a sibling
/// temporary file. The target name is only exposed after the complete copy
/// exists, so an interrupted move never leaves a half-written program.
pub fn copy_executable(source: &Path, target: &Path) -> Result<(), String> {
    if !source.is_file() {
        return Err(format!(
            "The running Crafthost file was not found: {}.",
            source.display()
        ));
    }
    if same_folder(&source.to_string_lossy(), &target.to_string_lossy()) {
        return Err("This copy already lives at the target path.".to_string());
    }
    let folder = target
        .parent()
        .ok_or_else(|| "The target folder has no name.".to_string())?;
    fs::create_dir_all(folder)
        .map_err(|error| format!("Could not create {}: {error}", folder.display()))?;
    let name = target
        .file_name()
        .ok_or_else(|| "The target file has no name.".to_string())?
        .to_string_lossy();
    let temporary = folder.join(format!(".{name}.moving-{}", std::process::id()));
    let _ = fs::remove_file(&temporary);
    if let Err(error) = fs::copy(source, &temporary) {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "Could not copy Crafthost to {}: {error}",
            folder.display()
        ));
    }
    let copied = fs::metadata(&temporary).map(|meta| meta.len()).unwrap_or(0);
    let original = fs::metadata(source).map(|meta| meta.len()).unwrap_or(0);
    if copied == 0 || copied != original {
        let _ = fs::remove_file(&temporary);
        return Err("The copied program was incomplete, so nothing was changed.".to_string());
    }
    if target.is_dir() {
        let _ = fs::remove_file(&temporary);
        return Err(format!(
            "{} is a folder, not a program file.",
            target.display()
        ));
    }
    fs::rename(&temporary, target).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        format!("Could not install {}: {error}", target.display())
    })
}

pub fn write_portable_marker(folder: &Path) -> Result<(), String> {
    let path = folder.join(PORTABLE_MARKER);
    fs::write(
        &path,
        "Portable copy: Crafthost keeps PATH unchanged and updates manually.\n",
    )
    .map_err(|error| format!("Could not write {}: {error}", path.display()))
}

pub fn clear_portable_markers(folder: &Path) -> Result<(), String> {
    for name in [PORTABLE_MARKER, PORTABLE_MARKER_ALT] {
        let path = folder.join(name);
        if path.is_file() {
            fs::remove_file(&path)
                .map_err(|error| format!("Could not remove {}: {error}", path.display()))?;
        }
    }
    Ok(())
}

/// Renames the running old executable beside itself, starts the new copy and
/// returns. The new copy removes the retired file at its own start, because a
/// running Windows executable can be renamed but not deleted.
fn spawn_moved_copy(
    target: &Path,
    old_exe: &Path,
    retire_folder: Option<&Path>,
) -> Result<(), String> {
    let name = old_exe
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "crafthost.exe".to_string());
    let retired = old_exe.with_file_name(format!("{name}.moved-{}", std::process::id()));
    let renamed = fs::rename(old_exe, &retired).is_ok();
    let retired = if renamed {
        retired
    } else {
        old_exe.to_path_buf()
    };
    let mut command = Command::new(target);
    command.arg(CLEANUP_FLAG).arg(&retired);
    if let Some(folder) = retire_folder {
        command.arg(folder);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    match command.spawn() {
        Ok(_) => Ok(()),
        Err(error) => {
            if renamed {
                let _ = fs::rename(&retired, old_exe);
            }
            Err(format!(
                "Could not start the moved copy at {}: {error}",
                target.display()
            ))
        }
    }
}

/// Executes one move for the running copy. Copy, PATH and marker changes
/// happen before the old process is replaced; a failed step rolls the copy
/// back so the current installation keeps working.
pub fn execute_move(
    kind: Option<UpdateKind>,
    method: InstallMethod,
    exe: &Path,
    dest_folder: Option<&Path>,
) -> Result<MoveOutcome, String> {
    let host = current_host();
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let home = home_folder();
    let plan = plan_target_host(
        host,
        kind,
        method,
        exe,
        dest_folder,
        local.as_deref(),
        home.as_deref(),
    )?;
    let in_place = same_exe_path(&plan.source_exe, &plan.target_exe);
    if !in_place {
        copy_executable(&plan.source_exe, &plan.target_exe)?;
    }
    let target_folder = plan.target_exe.parent().unwrap_or(Path::new("."));
    let rollback = |added_path: bool| {
        if !in_place {
            let _ = fs::remove_file(&plan.target_exe);
        }
        if added_path {
            if let Some(folder) = &plan.path_add {
                let _ = crate::cli::remove_folder_from_user_path(folder);
            }
        }
    };
    if let Some(folder) = &plan.path_add {
        if let Err(error) = crate::cli::add_folder_to_user_path(folder) {
            rollback(false);
            return Err(error);
        }
    }
    if let Some(folder) = &plan.path_remove {
        if let Err(error) = crate::cli::remove_folder_from_user_path(folder) {
            rollback(plan.path_add.is_some());
            return Err(error);
        }
    }
    if plan.write_portable_marker {
        if let Err(error) = write_portable_marker(target_folder) {
            rollback(plan.path_add.is_some());
            return Err(error);
        }
    } else if let Err(error) = clear_portable_markers(target_folder) {
        rollback(plan.path_add.is_some());
        return Err(error);
    }
    if in_place {
        return Ok(MoveOutcome::InPlace(plan.target_exe));
    }
    if let Err(error) = spawn_moved_copy(
        &plan.target_exe,
        &plan.source_exe,
        plan.retire_folder.as_deref(),
    ) {
        if plan.write_portable_marker {
            let _ = fs::remove_file(target_folder.join(PORTABLE_MARKER));
        }
        rollback(plan.path_add.is_some());
        return Err(error);
    }
    Ok(MoveOutcome::Restarted(plan.target_exe))
}

/// Removes the retired old executable once the old process has released it,
/// and the old Crafthost install folder when it is now empty.
pub fn cleanup_retired_file(retired: &Path, folder: Option<&Path>) {
    for _ in 0..100 {
        if !retired.exists() {
            break;
        }
        if fs::remove_file(retired).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    if let Some(folder) = folder {
        let empty = folder
            .is_dir()
            .then(|| {
                fs::read_dir(folder)
                    .ok()
                    .map(|mut entries| entries.next().is_none())
            })
            .flatten()
            .unwrap_or(false);
        if empty {
            let _ = fs::remove_dir(folder);
        }
    }
}

/// Takes the cleanup arguments from the moved copy's command line and starts
/// the cleanup in the background. Returns true when the flag was present.
pub fn strip_cleanup_args(args: &mut Vec<OsString>) -> bool {
    if args.first().and_then(|arg| arg.to_str()) != Some(CLEANUP_FLAG) {
        return false;
    }
    let retired = args.get(1).map(PathBuf::from);
    let folder = args.get(2).map(PathBuf::from);
    args.clear();
    if let Some(retired) = retired {
        std::thread::spawn(move || cleanup_retired_file(&retired, folder.as_deref()));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "crafthost-move-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|time| time.as_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn windows_portable_to_installed_copies_adds_path_and_clears_marker() {
        let local = PathBuf::from(r"C:\Users\me\AppData\Local");
        let exe = PathBuf::from(r"C:\Tools\Crafthost\crafthost.exe");
        let plan = plan_target_host(
            Host::Windows,
            Some(UpdateKind::Windows),
            InstallMethod::Portable,
            &exe,
            None,
            Some(&local),
            None,
        )
        .unwrap();
        assert_eq!(plan.mode, MoveMode::ToInstalled);
        assert_eq!(
            plan.target_exe,
            local.join("Crafthost").join("crafthost.exe")
        );
        assert_eq!(plan.path_add, Some(local.join("Crafthost")));
        assert_eq!(plan.path_remove, Some(PathBuf::from(r"C:\Tools\Crafthost")));
        assert!(!plan.write_portable_marker);
        assert!(plan.retire_folder.is_none());
    }

    #[test]
    fn windows_installed_to_portable_writes_marker_and_removes_path() {
        let local = PathBuf::from(r"C:\Users\me\AppData\Local");
        let exe = local.join("Crafthost").join("crafthost.exe");
        let dest = PathBuf::from(r"D:\Games\Crafthost Portable");
        let plan = plan_target_host(
            Host::Windows,
            Some(UpdateKind::Windows),
            InstallMethod::Installed,
            &exe,
            Some(&dest),
            Some(&local),
            None,
        )
        .unwrap();
        assert_eq!(plan.mode, MoveMode::ToPortable);
        assert_eq!(plan.target_exe, dest.join("crafthost.exe"));
        assert_eq!(plan.path_remove, Some(local.join("Crafthost")));
        assert!(plan.path_add.is_none());
        assert!(plan.write_portable_marker);
        assert_eq!(plan.retire_folder, Some(local.join("Crafthost")));
    }

    #[test]
    fn portable_marker_in_the_standard_folder_moves_to_installed_in_place() {
        let local = PathBuf::from(r"C:\Users\me\AppData\Local");
        let exe = local.join("Crafthost").join("crafthost.exe");
        let plan = plan_target_host(
            Host::Windows,
            Some(UpdateKind::Windows),
            InstallMethod::Portable,
            &exe,
            None,
            Some(&local),
            None,
        )
        .unwrap();
        assert_eq!(plan.mode, MoveMode::ToInstalled);
        assert!(
            same_exe_path(&plan.source_exe, &plan.target_exe),
            "crafthost.exe in the standard folder is already the installed file"
        );
        assert_eq!(plan.path_add, Some(local.join("Crafthost")));
        assert!(plan.path_remove.is_none());
        assert!(!plan.write_portable_marker);

        // A downloaded release file with its version in the name is a real
        // copy to crafthost.exe, not an in-place change.
        let named = local
            .join("Crafthost")
            .join("crafthost-0.4.8-windows-x64.exe");
        let plan = plan_target_host(
            Host::Windows,
            Some(UpdateKind::Windows),
            InstallMethod::Portable,
            &named,
            None,
            Some(&local),
            None,
        )
        .unwrap();
        assert!(!same_exe_path(&plan.source_exe, &plan.target_exe));
    }

    #[test]
    fn loose_linux_binary_in_user_bin_moves_to_installed_in_place() {
        let home = PathBuf::from("/home/me");
        let exe = home.join(".local").join("bin").join("crafthost");
        let plan = plan_target_host(
            Host::Linux,
            Some(UpdateKind::Deb),
            InstallMethod::Portable,
            &exe,
            None,
            None,
            Some(&home),
        )
        .unwrap();
        assert_eq!(plan.mode, MoveMode::ToInstalled);
        assert!(same_exe_path(&plan.source_exe, &plan.target_exe));
        assert!(plan.path_add.is_none());
        assert!(plan.path_remove.is_none());
    }

    #[test]
    fn windows_portable_move_requires_a_folder() {
        let local = PathBuf::from(r"C:\Users\me\AppData\Local");
        let exe = local.join("Crafthost").join("crafthost.exe");
        let error = plan_target_host(
            Host::Windows,
            Some(UpdateKind::Windows),
            InstallMethod::Installed,
            &exe,
            None,
            Some(&local),
            None,
        )
        .unwrap_err();
        assert!(error.contains("Choose a folder"), "{error}");
    }

    #[test]
    fn linux_loose_binary_moves_to_user_bin_only_when_it_is_on_path() {
        let home = PathBuf::from("/home/me");
        let exe = PathBuf::from("/home/me/Downloads/crafthost");
        let blocked = support_host(
            Host::Linux,
            Some(UpdateKind::Deb),
            InstallMethod::Portable,
            &exe,
            "/usr/bin:/bin",
            None,
            Some(&home),
        );
        assert!(blocked.direction.is_none());
        assert!(blocked.reason.unwrap().contains(".local/bin"));

        let allowed = support_host(
            Host::Linux,
            Some(UpdateKind::Deb),
            InstallMethod::Portable,
            &exe,
            "/home/me/.local/bin:/usr/bin",
            None,
            Some(&home),
        );
        assert_eq!(allowed.direction, Some(MoveMode::ToInstalled));
        let plan = plan_target_host(
            Host::Linux,
            Some(UpdateKind::Deb),
            InstallMethod::Portable,
            &exe,
            None,
            None,
            Some(&home),
        )
        .unwrap();
        assert_eq!(
            plan.target_exe,
            PathBuf::from("/home/me/.local/bin/crafthost")
        );
        assert!(plan.path_add.is_none(), "the shared user bin stays on PATH");
        assert!(plan.path_remove.is_none());
        assert!(!plan.write_portable_marker);
    }

    #[test]
    fn linux_package_and_appimage_copies_are_not_moved() {
        let home = PathBuf::from("/home/me");
        let package = PathBuf::from("/usr/bin/crafthost");
        let support = support_host(
            Host::Linux,
            Some(UpdateKind::Deb),
            InstallMethod::Installed,
            &package,
            "/usr/bin",
            None,
            Some(&home),
        );
        assert!(support.direction.is_none());
        assert!(support.reason.unwrap().contains("package manager"));

        let appimage = PathBuf::from("/home/me/Apps/Crafthost.AppImage");
        let support = support_host(
            Host::Linux,
            Some(UpdateKind::AppImage),
            InstallMethod::Portable,
            &appimage,
            "/usr/bin",
            None,
            Some(&home),
        );
        assert!(support.direction.is_none());
        assert!(support.reason.unwrap().contains("AppImage"));
    }

    #[test]
    fn portable_marker_forces_a_portable_copy_even_in_a_path_folder() {
        let root = scratch("marker");
        let folder = root.join("bin");
        fs::create_dir_all(&folder).unwrap();
        write_portable_marker(&folder).unwrap();
        assert!(folder.join(PORTABLE_MARKER).is_file());
        clear_portable_markers(&folder).unwrap();
        assert!(!folder.join(PORTABLE_MARKER).exists());
        fs::write(folder.join(PORTABLE_MARKER_ALT), "old marker").unwrap();
        clear_portable_markers(&folder).unwrap();
        assert!(!folder.join(PORTABLE_MARKER_ALT).exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn copy_executable_replaces_the_target_atomically_and_keeps_bytes() {
        let root = scratch("copy");
        let source = root.join("source.exe");
        let target_dir = root.join("dest");
        let target = target_dir.join("crafthost.exe");
        fs::write(&source, b"crafthost program bytes").unwrap();
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(&target, b"old copy").unwrap();
        copy_executable(&source, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"crafthost program bytes");
        let leftovers: Vec<_> = fs::read_dir(&target_dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(".moving-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let error = copy_executable(&target, &target).unwrap_err();
        assert!(error.contains("already lives"), "{error}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cleanup_removes_the_retired_file_and_an_empty_old_folder() {
        let root = scratch("cleanup");
        let retired = root.join("crafthost.exe.moved-1");
        fs::write(&retired, b"old").unwrap();
        cleanup_retired_file(&retired, Some(&root));
        assert!(!retired.exists());
        assert!(!root.exists(), "an empty old Crafthost folder is removed");
    }

    #[test]
    fn strip_cleanup_args_consumes_only_the_internal_flag() {
        let mut untouched = vec![OsString::from("list")];
        assert!(!strip_cleanup_args(&mut untouched));
        assert_eq!(untouched.len(), 1);

        let retired = std::env::temp_dir().join("crafthost-move-nonexistent.exe");
        let mut args = vec![
            OsString::from(CLEANUP_FLAG),
            retired.clone().into_os_string(),
        ];
        assert!(strip_cleanup_args(&mut args));
        assert!(args.is_empty());
    }
}
