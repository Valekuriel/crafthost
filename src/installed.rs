//! Discovery of third-party Minecraft clients installed on this computer.
//!
//! Detection is based on a launcher executable that really exists. A data
//! folder or a registry entry alone is not enough: an uninstalled client often
//! leaves its data folder behind. The sources are combined because clients move
//! between `%LOCALAPPDATA%`, Program Files and their own data folders.
//!
//! Only NoRisk's launcher documents a command that launches a profile into a
//! server. Lunar has an official `lunarclient://play` link. The other clients
//! are opened for the owner, and the address is copied instead of passing
//! arguments they may ignore.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::join::LaunchPlan;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientKind {
    Lunar,
    Dawn,
    OneClient,
    NoRisk,
    Badlion,
}

impl ClientKind {
    pub const ALL: [Self; 5] = [
        Self::Lunar,
        Self::Dawn,
        Self::OneClient,
        Self::NoRisk,
        Self::Badlion,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Lunar => "lunar",
            Self::Dawn => "dawn",
            Self::OneClient => "oneclient",
            Self::NoRisk => "norisk",
            Self::Badlion => "badlion",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Lunar => "Lunar Client",
            Self::Dawn => "Dawn Client",
            Self::OneClient => "OneClient",
            Self::NoRisk => "NoRisk Client",
            Self::Badlion => "Badlion Client",
        }
    }

    fn folder_names(self) -> &'static [&'static str] {
        match self {
            Self::Lunar => &["Lunar Client", "LunarClient"],
            Self::Dawn => &["Dawn", "Dawn Client", "Dawn Launcher"],
            Self::OneClient => &["OneClient", "One Client"],
            Self::NoRisk => &["NoRisk Launcher", "NoRisk Client", "NoRiskClient"],
            Self::Badlion => &["Badlion Client", "Badlion"],
        }
    }

    fn exe_names(self) -> &'static [&'static str] {
        #[cfg(windows)]
        {
            match self {
                Self::Lunar => &[
                    "Lunar Client.exe",
                    "LunarClient.exe",
                    "lunarclient.exe",
                    "Lunar Client Launcher.exe",
                ],
                Self::Dawn => &[
                    "Dawn.exe",
                    "Dawn Client.exe",
                    "Dawn Launcher.exe",
                    "dawn.exe",
                ],
                Self::OneClient => &[
                    "OneClient.exe",
                    "oneclient.exe",
                    "oneclient_app.exe",
                    "OneClient Launcher.exe",
                ],
                Self::NoRisk => &[
                    "noriskclient-launcher-v3.exe",
                    "NoRisk Client.exe",
                    "NoRiskClient.exe",
                    "NoRisk Launcher.exe",
                ],
                Self::Badlion => &["Badlion Client.exe", "BadlionClient.exe", "badlion.exe"],
            }
        }
        #[cfg(not(windows))]
        {
            match self {
                Self::Lunar => &["lunarclient", "LunarClient"],
                Self::Dawn => &["dawn", "Dawn"],
                Self::OneClient => &["oneclient", "OneClient"],
                Self::NoRisk => &["noriskclient", "NoRiskClient"],
                Self::Badlion => &["badlion", "Badlion"],
            }
        }
    }

    fn roaming_dirs(self) -> &'static [&'static str] {
        match self {
            Self::Lunar => &[".lunarclient", "LunarClient"],
            Self::Dawn => &[".dawn", "Dawn"],
            Self::OneClient => &[".oneclient", "OneClient"],
            Self::NoRisk => &[".nrisk", "norisk"],
            Self::Badlion => &[".badlion", "Badlion"],
        }
    }

    fn matches_display_name(self, name: &str) -> bool {
        let name = name.to_lowercase();
        match self {
            Self::Lunar => name.contains("lunar client") || name.contains("lunarclient"),
            Self::Dawn => {
                name.contains("dawn client") || name == "dawn" || name.contains("dawn launcher")
            }
            Self::OneClient => {
                name.contains("oneclient")
                    || name.contains("one client")
                    || name.contains("onelauncher")
            }
            Self::NoRisk => name.contains("norisk"),
            Self::Badlion => name.contains("badlion"),
        }
    }
}

/// What a click on Start can honestly do with this client.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum JoinMode {
    /// The launcher accepts an address, or has an official join link.
    Direct,
    /// The launcher is opened; the owner pastes the copied address.
    OpenOnly,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledClient {
    pub kind: ClientKind,
    pub name: String,
    pub program: PathBuf,
    #[serde(default)]
    pub version: Option<String>,
    /// NoRisk's current profile name or id. `None` means the CLI cannot launch
    /// a profile without guessing, so the launcher is only opened.
    #[serde(default)]
    pub profile: Option<String>,
    pub join_mode: JoinMode,
    #[serde(default)]
    pub icon: Option<PathBuf>,
    #[serde(default)]
    pub source: String,
}

impl InstalledClient {
    pub fn key(&self) -> &'static str {
        self.kind.key()
    }

    pub fn capability(&self) -> &'static str {
        match self.join_mode {
            JoinMode::Direct => "joins directly",
            JoinMode::OpenOnly => "opens the client only",
        }
    }

    pub fn detail(&self) -> String {
        let version = self
            .version
            .as_deref()
            .filter(|version| !version.trim().is_empty())
            .map(|version| format!(" · launcher {version}"))
            .unwrap_or_default();
        format!("{}{}", self.capability(), version)
    }

    /// The exact process this click should start, or the official join link.
    pub fn launch_target(&self, address: &str) -> LaunchTarget {
        if self.kind == ClientKind::Lunar && self.join_mode == JoinMode::Direct {
            return LaunchTarget::Link {
                url: lunar_link(address),
                label: self.name.clone(),
            };
        }
        let mut args = Vec::new();
        if self.kind == ClientKind::NoRisk && self.join_mode == JoinMode::Direct {
            if let Some(profile) = self
                .profile
                .as_deref()
                .filter(|profile| !profile.is_empty())
            {
                args.extend([
                    "launch".to_string(),
                    "--profile".to_string(),
                    profile.to_string(),
                    "--server".to_string(),
                    address.to_string(),
                ]);
            }
        }
        LaunchTarget::Command(LaunchPlan {
            program: self.program.clone(),
            args,
            label: self.name.clone(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchTarget {
    Command(LaunchPlan),
    Link { url: String, label: String },
}

/// One installed-program entry, in the shape `reg query` prints. Tests build
/// these directly; production fills them from the uninstall registry keys.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RegistryEntry {
    pub display_name: String,
    pub display_version: Option<String>,
    pub install_location: Option<String>,
    pub display_icon: Option<String>,
}

impl RegistryEntry {
    fn program(&self, kind: ClientKind) -> Option<PathBuf> {
        if let Some(path) = self.display_icon.as_deref().and_then(icon_executable) {
            // DisplayIcon can point at an uninstaller. Only a known launcher
            // name is accepted; otherwise fall through to the install folder.
            if is_known_launcher(kind, &path) {
                return Some(path);
            }
        }
        let location = clean_path(self.install_location.as_deref()?)?;
        find_executable(&location, kind.exe_names(), 2)
    }
}

/// Paths and registry-like data used by the scan. Production fills this from
/// the real environment. Tests fill it with fake folders, so they never depend
/// on what is installed on the test computer.
#[derive(Clone, Debug, Default)]
pub struct ScanInput {
    pub registry: Vec<RegistryEntry>,
    pub local_appdata: Option<PathBuf>,
    pub roaming: Option<PathBuf>,
    pub program_files: Vec<PathBuf>,
    pub launcher_profiles: Option<PathBuf>,
}

impl ScanInput {
    #[cfg(windows)]
    pub fn system() -> Self {
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        let roaming = std::env::var_os("APPDATA").map(PathBuf::from);
        let mut program_files = Vec::new();
        for name in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
            if let Some(path) = std::env::var_os(name) {
                let path = PathBuf::from(path);
                if !program_files.contains(&path) {
                    program_files.push(path);
                }
            }
        }
        let launcher_profiles = roaming
            .as_ref()
            .map(|dir| dir.join(".minecraft").join("launcher_profiles.json"))
            .filter(|path| path.is_file());
        Self {
            registry: registry_entries(),
            local_appdata: local,
            roaming,
            program_files,
            launcher_profiles,
        }
    }

    #[cfg(not(windows))]
    pub fn system() -> Self {
        Self::default()
    }
}

/// Reads the installed-program entries that name a Minecraft client. `reg` is
/// part of Windows, so this adds no dependency. The scan runs on a background
/// thread; a slow registry never blocks the window.
#[cfg(windows)]
fn registry_entries() -> Vec<RegistryEntry> {
    let roots = [
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall",
        r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        r"HKLM\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
    ];
    let mut entries = Vec::new();
    for root in roots {
        let Ok(output) = Command::new("reg").args(["query", root, "/s"]).output() else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        entries.extend(parse_registry_output(&text));
    }
    entries
}

/// Parses the stable text output of `reg query ... /s`. Exposed for tests so
/// registry-like data can be supplied without touching the real registry.
pub fn parse_registry_output(text: &str) -> Vec<RegistryEntry> {
    let mut entries = Vec::new();
    let mut current: Option<RegistryEntry> = None;
    let mut fields: Vec<(String, String)> = Vec::new();
    let flush = |fields: &mut Vec<(String, String)>, entries: &mut Vec<RegistryEntry>| {
        if fields.is_empty() {
            return;
        }
        let value = |name: &str| {
            fields
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.clone())
        };
        if let Some(display_name) = value("DisplayName").filter(|name| !name.trim().is_empty()) {
            entries.push(RegistryEntry {
                display_name,
                display_version: value("DisplayVersion"),
                install_location: value("InstallLocation"),
                display_icon: value("DisplayIcon"),
            });
        }
        fields.clear();
    };
    for line in text.lines() {
        if line.starts_with("HKEY_") {
            flush(&mut fields, &mut entries);
            current = Some(RegistryEntry::default());
            continue;
        }
        if current.is_none() {
            continue;
        }
        let line = line.trim_start();
        let Some((key, rest)) = line.split_once("    REG_") else {
            continue;
        };
        let Some((_, value)) = rest.split_once("    ") else {
            continue;
        };
        fields.push((key.trim().to_string(), value.trim_end().to_string()));
    }
    flush(&mut fields, &mut entries);
    entries
}

/// True only for an existing launcher file. The icon path in the registry is
/// often an `.ico`; that is not a launcher and must not become a detection.
fn is_known_launcher(kind: ClientKind, path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            kind.exe_names()
                .iter()
                .any(|known| known.eq_ignore_ascii_case(name))
        })
}

fn icon_executable(value: &str) -> Option<PathBuf> {
    let path = clean_path(value)?;
    let is_exe = path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"));
    (is_exe && path.is_file()).then_some(path)
}

fn clean_path(value: &str) -> Option<PathBuf> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let value = if let Some(rest) = value.strip_prefix('"') {
        rest.split('"').next().unwrap_or(rest)
    } else if let Some((head, tail)) = value.rsplit_once(',') {
        // DisplayIcon commonly ends in ",0"; a real comma in a path is not
        // followed by only digits.
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            head
        } else {
            value
        }
    } else {
        value
    };
    let expanded = expand_env(value);
    Some(PathBuf::from(expanded))
}

fn expand_env(value: &str) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else {
            out.push('%');
            out.push_str(after);
            return out;
        };
        let name = &after[..end];
        match std::env::var(name) {
            Ok(replacement) if !replacement.is_empty() => out.push_str(&replacement),
            _ => {
                out.push('%');
                out.push_str(name);
                out.push('%');
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Scans every source and returns one entry per client kind. A later source
/// can only replace an earlier one when the earlier launcher file is gone, so
/// the result never contains a path that does not exist.
pub fn scan(input: &ScanInput) -> Vec<InstalledClient> {
    let profile_dirs = input
        .launcher_profiles
        .as_deref()
        .map(profile_game_dirs)
        .unwrap_or_default();
    let norisk_profile = norisk_profile(input.roaming.as_deref());
    let mut found = Vec::new();
    for kind in ClientKind::ALL {
        if let Some(mut client) = find_client(kind, input, &profile_dirs) {
            if kind == ClientKind::NoRisk {
                client.profile = norisk_profile.clone();
                if client.profile.is_none() {
                    client.join_mode = JoinMode::OpenOnly;
                }
            }
            found.push(client);
        }
    }
    found
}

fn find_client(
    kind: ClientKind,
    input: &ScanInput,
    profile_dirs: &[PathBuf],
) -> Option<InstalledClient> {
    let mut candidates: Vec<(PathBuf, Option<String>, String)> = Vec::new();

    // The uninstall entry has the most precise location on Windows. A missing
    // DisplayIcon is ignored; InstallLocation is searched for a known launcher.
    for entry in input
        .registry
        .iter()
        .filter(|entry| kind.matches_display_name(&entry.display_name))
    {
        if let Some(path) = entry.program(kind) {
            candidates.push((
                path,
                entry.display_version.clone(),
                "Windows registry".to_string(),
            ));
        }
    }

    if let Some(local) = &input.local_appdata {
        for base in [local.join("Programs"), local.clone()] {
            for folder in kind.folder_names() {
                if let Some(path) = find_executable(&base.join(folder), kind.exe_names(), 2) {
                    candidates.push((path, None, "local programs".to_string()));
                }
            }
        }
    }
    for base in &input.program_files {
        for folder in kind.folder_names() {
            if let Some(path) = find_executable(&base.join(folder), kind.exe_names(), 2) {
                candidates.push((path, None, "Program Files".to_string()));
            }
        }
    }
    if let Some(roaming) = &input.roaming {
        for folder in kind.roaming_dirs() {
            if let Some(path) = find_executable(&roaming.join(folder), kind.exe_names(), 3) {
                candidates.push((path, None, "client data folder".to_string()));
            }
        }
    }
    for dir in profile_dirs {
        if let Some(path) = find_executable(dir, kind.exe_names(), 3) {
            candidates.push((path, None, "launcher_profiles.json".to_string()));
        }
    }

    let (program, version, source) = candidates.into_iter().find(|(path, _, _)| path.is_file())?;
    let join_mode = match kind {
        ClientKind::Lunar => JoinMode::Direct,
        ClientKind::NoRisk => JoinMode::Direct,
        _ => JoinMode::OpenOnly,
    };
    let icon = find_icon(&program);
    Some(InstalledClient {
        kind,
        name: kind.label().to_string(),
        program,
        version,
        profile: None,
        join_mode,
        icon,
        source,
    })
}

/// Looks for a launcher icon that belongs to the installation itself. Only
/// names shipped by launchers are used; a mod or cosmetic icon is not mistaken
/// for the client's icon.
fn find_icon(program: &Path) -> Option<PathBuf> {
    let parent = program.parent()?;
    let stem = program.file_stem()?.to_string_lossy();
    let mut names = vec![
        "icon.png".to_string(),
        "logo.png".to_string(),
        format!("{stem}.png"),
    ];
    names.extend([
        "icon.jpg".to_string(),
        "icon.jpeg".to_string(),
        "icon.webp".to_string(),
    ]);
    for name in &names {
        let path = parent.join(name);
        if path.is_file() {
            return Some(path);
        }
    }
    for folder in ["icons", "assets"] {
        for name in &names {
            let path = parent.join(folder).join(name);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

fn find_executable(dir: &Path, names: &[&str], depth: usize) -> Option<PathBuf> {
    if !dir.is_dir() {
        return None;
    }
    for name in names {
        let path = dir.join(name);
        if path.is_file() {
            return Some(path);
        }
    }
    if depth == 0 {
        return None;
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    entries.sort();
    for entry in entries {
        if let Some(path) = find_executable(&entry, names, depth - 1) {
            return Some(path);
        }
    }
    None
}

fn profile_game_dirs(path: &Path) -> Vec<PathBuf> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    json.get("profiles")
        .and_then(|profiles| profiles.as_object())
        .into_iter()
        .flat_map(|profiles| profiles.values())
        .filter_map(|profile| profile.get("gameDir").and_then(|dir| dir.as_str()))
        .map(|dir| PathBuf::from(dir.trim_matches('"')))
        .filter(|dir| dir.is_dir())
        .collect()
}

/// NoRisk's CLI needs a profile UUID or its exact name. The launcher's own
/// `last_played_profile` is the profile it would open, so that is the only
/// value used. `profiles.json` is not used here: its `current` value is a group
/// name ("Default"), not a launchable profile.
fn norisk_profile(roaming: Option<&Path>) -> Option<String> {
    let roaming = roaming?;
    let root = roaming.join("norisk").join("NoRiskClientV3");
    let text = fs::read_to_string(root.join("launcher_config.json")).ok()?;
    let json = serde_json::from_str::<serde_json::Value>(&text).ok()?;
    json.get("last_played_profile")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Official Lunar join link. The port is always explicit because Crafthost can
/// use a non-default port, and the host is percent-encoded as one query value.
pub fn lunar_link(address: &str) -> String {
    let (host, port) = address
        .rsplit_once(':')
        .map(|(host, port)| (host.trim_matches(&['[', ']'][..]), port))
        .unwrap_or((address, "25565"));
    format!(
        "lunarclient://play?serverAddress={}&serverPort={}",
        encode_query(host),
        encode_query(port)
    )
}

fn encode_query(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push_str(&format!("{byte:02X}"));
        }
    }
    out
}

/// Returns a clear reason when any detected client is already running. Starting
/// another one would put two Minecraft clients on the same computer, so even a
/// different client is refused. `running` is filled from the process list by
/// the caller; tests pass fake entries.
pub fn ensure_can_start(
    target: &InstalledClient,
    running: &[InstalledClient],
) -> Result<(), String> {
    let Some(client) = running.first() else {
        return Ok(());
    };
    if client.key() == target.key() {
        Err(format!(
            "{} is already running. Close it before starting another test client.",
            client.name
        ))
    } else {
        Err(format!(
            "{} is already running. Close it before starting {}.",
            client.name, target.name
        ))
    }
}

#[cfg(windows)]
pub fn is_running(client: &InstalledClient) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let Some(name) = client.program.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return false;
    }
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut found = false;
    if unsafe { Process32FirstW(snapshot, &mut entry) } != 0 {
        loop {
            let end = entry
                .szExeFile
                .iter()
                .position(|&ch| ch == 0)
                .unwrap_or(entry.szExeFile.len());
            let process = String::from_utf16_lossy(&entry.szExeFile[..end]);
            if process.eq_ignore_ascii_case(name) {
                found = true;
                break;
            }
            if unsafe { Process32NextW(snapshot, &mut entry) } == 0 {
                break;
            }
        }
    }
    unsafe { CloseHandle(snapshot) };
    found
}

#[cfg(not(windows))]
pub fn is_running(_client: &InstalledClient) -> bool {
    false
}

pub fn scan_system() -> Vec<InstalledClient> {
    scan(&ScanInput::system())
}

pub fn cache_path() -> PathBuf {
    crate::model::data_dir().join("installed-clients.json")
}

pub fn load_cache() -> Vec<InstalledClient> {
    load_cache_from(&cache_path())
}

pub fn load_cache_from(path: &Path) -> Vec<InstalledClient> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(clients) = serde_json::from_str::<Vec<InstalledClient>>(&text) else {
        return Vec::new();
    };
    clients
        .into_iter()
        .filter(|client| client.program.is_file())
        .collect()
}

pub fn save_cache(clients: &[InstalledClient]) {
    let _ = save_cache_to(&cache_path(), clients);
}

pub fn save_cache_to(path: &Path, clients: &[InstalledClient]) -> Result<(), String> {
    let Some(parent) = path.parent() else {
        return Err("the client cache has no folder".to_string());
    };
    fs::create_dir_all(parent)
        .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    let text = serde_json::to_string_pretty(clients)
        .map_err(|error| format!("could not serialize the client cache: {error}"))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, text).map_err(|error| format!("could not write {}: {error}", tmp.display()))?;
    if let Err(error) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("could not replace {}: {error}", path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "crafthost-installed-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn write_file(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"fake launcher").unwrap();
    }

    fn client(kind: ClientKind, profile: Option<&str>, mode: JoinMode) -> InstalledClient {
        InstalledClient {
            kind,
            name: kind.label().to_string(),
            program: PathBuf::from(r"C:\Games\launcher.exe"),
            version: None,
            profile: profile.map(str::to_string),
            join_mode: mode,
            icon: None,
            source: "test".to_string(),
        }
    }

    #[test]
    fn registry_output_keeps_only_install_entries() {
        let text = r#"
HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Uninstall\NoRisk
    DisplayName    REG_SZ    NoRisk Launcher
    DisplayVersion    REG_SZ    0.6.31
    DisplayIcon    REG_SZ    "C:\Users\me\AppData\Local\NoRisk Launcher\noriskclient-launcher-v3.exe",0
    InstallLocation    REG_SZ    C:\Users\me\AppData\Local\NoRisk Launcher

HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Uninstall\Other
    DisplayName    REG_SZ    Other Program
    InstallLocation    REG_SZ    C:\Other

HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Uninstall\Empty
"#;
        let entries = parse_registry_output(text);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].display_name, "NoRisk Launcher");
        assert_eq!(entries[0].display_version.as_deref(), Some("0.6.31"));
        assert!(entries[0]
            .display_icon
            .as_deref()
            .unwrap()
            .contains("noriskclient-launcher-v3.exe"));
    }

    #[test]
    fn a_missing_launcher_file_is_never_reported() {
        let root = temp_root("missing");
        let missing = root
            .join("NoRisk Launcher")
            .join("noriskclient-launcher-v3.exe");
        let input = ScanInput {
            registry: vec![RegistryEntry {
                display_name: "NoRisk Launcher".to_string(),
                display_icon: Some(missing.to_string_lossy().into_owned()),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(scan(&input).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn every_source_contributes_without_guessing() {
        let root = temp_root("sources");
        let local = root.join("Local");
        let roaming = root.join("Roaming");
        let program_files = root.join("Program Files");
        let lunar = local
            .join("Programs")
            .join("Lunar Client")
            .join("Lunar Client.exe");
        let oneclient = local
            .join("Programs")
            .join("OneClient")
            .join("OneClient.exe");
        let norisk = local
            .join("NoRisk Launcher")
            .join("noriskclient-launcher-v3.exe");
        let badlion = program_files
            .join("Badlion Client")
            .join("Badlion Client.exe");
        let dawn = root.join("Games").join("Dawn").join("Dawn.exe");
        for (path, icon) in [
            (&lunar, true),
            (&oneclient, true),
            (&norisk, true),
            (&badlion, true),
            (&dawn, true),
        ] {
            write_file(path);
            if icon {
                fs::write(path.parent().unwrap().join("icon.png"), b"png").unwrap();
            }
        }
        let profiles = roaming.join(".minecraft").join("launcher_profiles.json");
        fs::create_dir_all(profiles.parent().unwrap()).unwrap();
        fs::write(
            &profiles,
            format!(
                r#"{{"profiles":{{"dawn":{{"gameDir":{}}}}}}}"#,
                serde_json::to_string(&dawn.parent().unwrap().to_string_lossy()).unwrap()
            ),
        )
        .unwrap();
        let norisk_config = roaming
            .join("norisk")
            .join("NoRiskClientV3")
            .join("launcher_config.json");
        fs::create_dir_all(norisk_config.parent().unwrap()).unwrap();
        fs::write(
            &norisk_config,
            r#"{"last_played_profile":"3a0920e3-adea-4572-afda-d43607780280"}"#,
        )
        .unwrap();

        let input = ScanInput {
            registry: vec![RegistryEntry {
                display_name: "NoRisk Launcher".to_string(),
                display_icon: Some(format!("\"{}\",0", norisk.display())),
                ..Default::default()
            }],
            local_appdata: Some(local),
            roaming: Some(roaming),
            program_files: vec![program_files],
            launcher_profiles: Some(profiles),
        };
        let found = scan(&input);
        let keys: Vec<_> = found.iter().map(|client| client.key()).collect();
        assert_eq!(keys, ["lunar", "dawn", "oneclient", "norisk", "badlion"]);
        assert!(found.iter().all(|client| client.program.is_file()));
        assert!(found.iter().all(|client| client.icon.is_some()));
        assert_eq!(found[0].source, "local programs");
        assert_eq!(found[1].source, "launcher_profiles.json");
        assert_eq!(found[2].source, "local programs");
        assert_eq!(found[3].source, "Windows registry");
        assert_eq!(
            found[3].profile.as_deref(),
            Some("3a0920e3-adea-4572-afda-d43607780280")
        );
        assert_eq!(found[4].source, "Program Files");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn norisk_launch_uses_the_current_profile_and_server_flag() {
        let client = client(ClientKind::NoRisk, Some("Default"), JoinMode::Direct);
        match client.launch_target("127.0.0.1:25565") {
            LaunchTarget::Command(plan) => assert_eq!(
                plan.args,
                [
                    "launch",
                    "--profile",
                    "Default",
                    "--server",
                    "127.0.0.1:25565"
                ]
            ),
            other => panic!("unexpected launch target: {other:?}"),
        }
    }

    #[test]
    fn clients_without_server_flags_are_only_opened() {
        for kind in [ClientKind::OneClient, ClientKind::Dawn, ClientKind::Badlion] {
            let client = client(kind, None, JoinMode::OpenOnly);
            match client.launch_target("127.0.0.1:25565") {
                LaunchTarget::Command(plan) => assert!(plan.args.is_empty()),
                other => panic!("unexpected launch target: {other:?}"),
            }
        }
    }

    #[test]
    fn lunar_uses_its_official_play_link() {
        assert_eq!(
            lunar_link("127.0.0.1:25565"),
            "lunarclient://play?serverAddress=127.0.0.1&serverPort=25565"
        );
        assert_eq!(
            lunar_link("[::1]:25566"),
            "lunarclient://play?serverAddress=%3A%3A1&serverPort=25566"
        );
        match client(ClientKind::Lunar, None, JoinMode::Direct).launch_target("example.org:25570") {
            LaunchTarget::Link { url, .. } => assert!(url.contains("example.org&serverPort=25570")),
            other => panic!("unexpected launch target: {other:?}"),
        }
    }

    #[test]
    fn one_running_client_blocks_another_start() {
        let target = client(ClientKind::NoRisk, Some("Default"), JoinMode::Direct);
        let running = vec![client(
            ClientKind::NoRisk,
            Some("Default"),
            JoinMode::Direct,
        )];
        let error = ensure_can_start(&target, &running).unwrap_err();
        assert!(error.contains("already running"));
        assert!(ensure_can_start(&target, &[]).is_ok());
        let other = vec![client(ClientKind::OneClient, None, JoinMode::OpenOnly)];
        let error = ensure_can_start(&target, &other).unwrap_err();
        assert!(error.contains("OneClient"));
        assert!(error.contains("NoRisk Client"));
    }

    #[test]
    fn cache_round_trip_keeps_only_existing_launchers() {
        let root = temp_root("cache");
        let present = root.join("Lunar Client.exe");
        write_file(&present);
        let mut first = client(ClientKind::Lunar, None, JoinMode::Direct);
        first.program = present;
        let mut missing = client(ClientKind::Dawn, None, JoinMode::OpenOnly);
        missing.program = root.join("Dawn.exe");
        let path = root.join("clients.json");
        save_cache_to(&path, &[first.clone(), missing]).unwrap();
        let loaded = load_cache_from(&path);
        assert_eq!(loaded, vec![first]);
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn a_running_executable_is_seen_by_its_name() {
        let root = temp_root("running");
        let fake = root.join("CrafthostGuardTest.exe");
        fs::copy(
            std::env::var_os("COMSPEC").unwrap_or_else(|| "C:\\Windows\\System32\\cmd.exe".into()),
            &fake,
        )
        .unwrap();
        let mut child = Command::new(&fake)
            .args(["/C", "pause"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(150));
        let client = InstalledClient {
            kind: ClientKind::NoRisk,
            name: "NoRisk Client".to_string(),
            program: fake.clone(),
            version: None,
            profile: None,
            join_mode: JoinMode::OpenOnly,
            icon: None,
            source: "test".to_string(),
        };
        let running = is_running(&client);
        let _ = child.kill();
        let _ = child.wait();
        assert!(running, "the process list must contain {fake:?}");
        let _ = fs::remove_dir_all(&root);
    }
}
