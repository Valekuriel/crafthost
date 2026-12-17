//! Client-side join support.
//!
//! Crafthost cannot launch the official Java client directly: the official
//! launcher owns the account token and supplies Minecraft's game arguments.
//! Prism Launcher and MultiMC expose a supported CLI for launching an instance
//! with a server address, so those are used for a true one-click join. For the
//! official launcher the UI opens the launcher and copies the address for
//! Direct Connection.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const PRISM_LAUNCHER_ENV: &str = "CRAFTHOST_PRISM_LAUNCHER";
const PRISM_DATA_ENV: &str = "CRAFTHOST_PRISM_DATA";
const MULTIMC_LAUNCHER_ENV: &str = "CRAFTHOST_MULTIMC_LAUNCHER";
const MULTIMC_DATA_ENV: &str = "CRAFTHOST_MULTIMC_DATA";
const OFFICIAL_LAUNCHER_ENV: &str = "CRAFTHOST_MINECRAFT_LAUNCHER";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientKind {
    Prism,
    MultiMc,
}

impl ClientKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Prism => "Prism Launcher",
            Self::MultiMc => "MultiMC",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Prism => "prism",
            Self::MultiMc => "multimc",
        }
    }

    fn launcher_env(self) -> &'static str {
        match self {
            Self::Prism => PRISM_LAUNCHER_ENV,
            Self::MultiMc => MULTIMC_LAUNCHER_ENV,
        }
    }

    fn data_env(self) -> &'static str {
        match self {
            Self::Prism => PRISM_DATA_ENV,
            Self::MultiMc => MULTIMC_DATA_ENV,
        }
    }

    fn program_names(self) -> &'static [&'static str] {
        #[cfg(windows)]
        {
            match self {
                Self::Prism => &["prismlauncher.exe", "PrismLauncher.exe"],
                Self::MultiMc => &["MultiMC.exe", "multimc.exe"],
            }
        }
        #[cfg(target_os = "macos")]
        {
            match self {
                Self::Prism => &["prismlauncher"],
                Self::MultiMc => &["MultiMC"],
            }
        }
        #[cfg(all(not(windows), not(target_os = "macos")))]
        {
            match self {
                Self::Prism => &["prismlauncher"],
                Self::MultiMc => &["multimc", "MultiMC"],
            }
        }
    }

    fn config_dir_name(self) -> &'static str {
        match self {
            Self::Prism => "PrismLauncher",
            Self::MultiMc => "MultiMC",
        }
    }
}

/// A Minecraft installation inside a third-party launcher.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instance {
    /// Folder/instance id passed to the launcher's `--launch` option.
    pub id: String,
    pub name: String,
    pub version: Option<String>,
}

impl Instance {
    pub fn label(&self) -> String {
        match &self.version {
            Some(version) if !version.is_empty() => format!("{} - {}", self.name, version),
            _ => self.name.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Client {
    pub kind: ClientKind,
    pub program: PathBuf,
    /// Launcher application root, containing `instances/`.
    pub root: PathBuf,
    pub instances: Vec<Instance>,
    /// Set when `program` is `flatpak`; the ID is passed to `flatpak run`.
    pub flatpak_app: Option<&'static str>,
}

impl Client {
    pub fn label(&self) -> &'static str {
        self.kind.label()
    }

    /// A Prism/MultiMC launch plan. Both launchers translate `--server` into
    /// `--quickPlayMultiplayer` for modern Minecraft releases.
    pub fn launch_plan(&self, instance_id: &str, address: &str) -> LaunchPlan {
        let mut args = Vec::new();
        if let Some(flatpak_app) = self.flatpak_app {
            args.push("run".to_string());
            args.push(flatpak_app.to_string());
        }
        args.extend([
            "--dir".to_string(),
            self.root.to_string_lossy().to_string(),
            "--launch".to_string(),
            instance_id.to_string(),
            "--server".to_string(),
            address.to_string(),
        ]);
        LaunchPlan {
            program: self.program.clone(),
            args,
            label: format!("{} - {instance_id}", self.label()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchPlan {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub label: String,
}

#[derive(Clone, Debug, Default)]
pub struct Detection {
    pub clients: Vec<Client>,
    pub official: Option<PathBuf>,
}

/// Always include the port: Minecraft accepts `host:25565` and this avoids
/// ambiguity when the server uses a non-default port.
/// Use the address the server actually binds. An empty `server-ip` binds every
/// interface, for which loopback is the right local client address.
pub fn address_for(host: &str, port: u16) -> Option<String> {
    let host = host.trim();
    if port == 0 || host.is_empty() {
        return None;
    }
    if host.contains(':') && !host.starts_with('[') {
        return Some(format!("[{host}]:{port}"));
    }
    Some(format!("{host}:{port}"))
}

/// The IPv4 address a friend on the same network can normally use. This reads
/// the machine's own name through the resolver and never opens a socket on a
/// LAN interface: opening New Server must not make Windows Firewall ask about
/// Crafthost. The result is cached because the dialog asks every frame.
pub fn lan_address() -> Option<String> {
    if let Ok(value) = env::var("CRAFTHOST_LAN_ADDRESS") {
        let value = value.trim().to_string();
        if !value.is_empty() {
            return Some(value);
        }
    }
    static CACHE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    if let Some(cached) = CACHE.get() {
        return cached.clone();
    }
    let resolved = [
        std::env::var("COMPUTERNAME").ok(),
        std::env::var("HOSTNAME").ok(),
    ]
    .into_iter()
    .flatten()
    .find_map(|name| {
        use std::net::ToSocketAddrs;
        let addresses = (name.as_str(), 0).to_socket_addrs().ok()?;
        addresses
            .filter_map(|address| {
                let ip = address.ip();
                (ip.is_ipv4() && !ip.is_loopback() && !ip.is_unspecified()).then(|| ip.to_string())
            })
            .next()
    });
    let _ = CACHE.set(resolved.clone());
    resolved
}

/// Finds Prism/MultiMC installations and the official launcher. Environment
/// overrides are useful for portable installs, tests and unusual locations.
pub fn detect() -> Detection {
    let mut clients = Vec::new();
    for kind in [ClientKind::Prism, ClientKind::MultiMc] {
        if let Some(client) = detect_client(kind) {
            clients.push(client);
        }
    }
    Detection {
        clients,
        official: official_launcher(),
    }
}

fn detect_client(kind: ClientKind) -> Option<Client> {
    prefer_client(detect_native_client(kind), detect_flatpak_client(kind))
}

fn prefer_client(native: Option<Client>, flatpak: Option<Client>) -> Option<Client> {
    match (native, flatpak) {
        (Some(native), Some(flatpak))
            if native.instances.is_empty() && !flatpak.instances.is_empty() =>
        {
            Some(flatpak)
        }
        (native, flatpak) => native.or(flatpak),
    }
}

fn detect_native_client(kind: ClientKind) -> Option<Client> {
    let program = env_path(kind.launcher_env())
        .filter(|path| path.is_file())
        .or_else(|| find_program(kind))?;
    let root = env_path(kind.data_env())
        .or_else(|| find_data_root(kind, &program))
        .unwrap_or_else(|| program.parent().unwrap_or(Path::new(".")).to_path_buf());
    let instances = read_instances(&root.join("instances"));
    Some(Client {
        kind,
        program,
        root,
        instances,
        flatpak_app: None,
    })
}

fn detect_flatpak_client(kind: ClientKind) -> Option<Client> {
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        if kind != ClientKind::Prism {
            return None;
        }
        let id = "org.prismlauncher.PrismLauncher";
        let root = dirs::home_dir()?
            .join(".var/app")
            .join(id)
            .join("data/PrismLauncher");
        if !root.join("instances").is_dir() {
            return None;
        }
        let program = find_on_path("flatpak")?;
        Some(Client {
            kind,
            program,
            root: root.clone(),
            instances: read_instances(&root.join("instances")),
            flatpak_app: Some(id),
        })
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        let _ = kind;
        None
    }
}

fn env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

fn known_launcher_paths(kind: ClientKind) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    #[cfg(windows)]
    {
        let mut roots = Vec::new();
        if let Some(root) = env::var_os("ProgramFiles") {
            roots.push(PathBuf::from(root));
        }
        if let Some(root) = env::var_os("ProgramFiles(x86)") {
            roots.push(PathBuf::from(root));
        }
        if let Some(base) = env::var_os("LOCALAPPDATA") {
            roots.push(PathBuf::from(base).join("Programs"));
        }
        for base in roots {
            let folder = match kind {
                ClientKind::Prism => "PrismLauncher",
                ClientKind::MultiMc => "MultiMC",
            };
            for name in kind.program_names() {
                paths.push(base.join(folder).join(name));
            }
        }
        if kind == ClientKind::MultiMc {
            if let Some(game_dir) = env::var_os("APPDATA") {
                for name in kind.program_names() {
                    paths.push(PathBuf::from(&game_dir).join("MultiMC").join(name));
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let app = match kind {
            ClientKind::Prism => "Prism Launcher.app",
            ClientKind::MultiMc => "MultiMC.app",
        };
        let executable = kind.program_names()[0];
        let mut applications = vec![PathBuf::from("/Applications")];
        if let Some(home) = dirs::home_dir() {
            applications.push(home.join("Applications"));
        }
        for root in applications {
            paths.push(root.join(app).join("Contents/MacOS").join(executable));
        }
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        for dir in ["/usr/bin", "/usr/local/bin"] {
            for name in kind.program_names() {
                paths.push(PathBuf::from(dir).join(name));
            }
        }
        for name in kind.program_names() {
            paths.push(PathBuf::from("/opt").join(name).join(name));
            paths.push(PathBuf::from("/opt").join(name).join("bin").join(name));
        }
    }
    paths
}

fn find_program(kind: ClientKind) -> Option<PathBuf> {
    for path in known_launcher_paths(kind) {
        if path.is_file() {
            return Some(path);
        }
    }
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        for name in kind.program_names() {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn find_data_root(kind: ClientKind, program: &Path) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(appdata) = env::var_os("APPDATA") {
        candidates.push(PathBuf::from(appdata).join(kind.config_dir_name()));
    }
    if let Some(data) = dirs::data_dir() {
        candidates.push(data.join(kind.config_dir_name()));
    }
    if kind == ClientKind::MultiMc {
        // Linux packages have historically used the lower-case folder name.
        if let Some(data) = dirs::data_dir() {
            candidates.push(data.join("multimc"));
        }
    }
    if let Some(parent) = program.parent() {
        if let Some(bundle_data) = macos_bundle_data_root(program) {
            candidates.push(bundle_data);
        }
        // A portable launcher keeps `instances/` beside its executable.
        candidates.push(parent.to_path_buf());
        if let Some(grandparent) = parent.parent() {
            candidates.push(grandparent.to_path_buf());
        }
    }
    select_data_root(candidates)
}

fn select_data_root(candidates: Vec<PathBuf>) -> Option<PathBuf> {
    candidates
        .iter()
        .find(|path| path.join("instances").is_dir())
        .cloned()
        .or_else(|| candidates.into_iter().find(|path| path.is_dir()))
}

/// MultiMC's macOS bundle keeps its instance data inside the app at
/// `MultiMC.app/Data`, not in Application Support.
fn macos_bundle_data_root(program: &Path) -> Option<PathBuf> {
    let macos = program.parent()?;
    if macos.file_name()? != "MacOS" {
        return None;
    }
    let contents = macos.parent()?;
    if contents.file_name()? != "Contents" {
        return None;
    }
    let bundle = contents.parent()?;
    (bundle.extension()? == "app").then(|| bundle.join("Data"))
}

/// Reads MultiMC/Prism instances without touching any account files. The
/// instance list is sorted by display name so the UI is stable.
pub fn read_instances(instances_dir: &Path) -> Vec<Instance> {
    let Ok(entries) = fs::read_dir(instances_dir) else {
        return Vec::new();
    };
    let mut instances = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let id = match path.file_name().and_then(|name| name.to_str()) {
            Some(id) if !id.is_empty() => id.to_string(),
            _ => continue,
        };
        let config = fs::read_to_string(path.join("instance.cfg")).unwrap_or_default();
        if config.is_empty() && !path.join("mmc-pack.json").is_file() {
            continue;
        }
        let name = config
            .lines()
            .find_map(|line| line.strip_prefix("name="))
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(&id)
            .to_string();
        let version = instance_version(&path);
        instances.push(Instance { id, name, version });
    }
    instances.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    instances
}

fn instance_version(instance_dir: &Path) -> Option<String> {
    let text = fs::read_to_string(instance_dir.join("mmc-pack.json")).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    json.get("components")?
        .as_array()?
        .iter()
        .find(|component| {
            component.get("uid").and_then(|uid| uid.as_str()) == Some("net.minecraft")
        })
        .and_then(|component| component.get("version"))
        .and_then(|version| version.as_str())
        .map(str::to_string)
}

/// Picks a sensible default for the join dialog: an explicit remembered
/// instance, then an instance matching the server version, then the first.
pub fn choose_instance(instances: &[Instance], remembered: &str, version: &str) -> Option<String> {
    if let Some(instance) = instances.iter().find(|instance| instance.id == remembered) {
        return Some(instance.id.clone());
    }
    if !version.is_empty() {
        if let Some(instance) = instances
            .iter()
            .find(|instance| instance.version.as_deref() == Some(version))
        {
            return Some(instance.id.clone());
        }
    }
    instances.first().map(|instance| instance.id.clone())
}

/// Chooses which detected launcher the dialog should open. The remembered
/// launcher wins when it has the remembered instance; otherwise a launcher with
/// usable instances is preferred over an empty install.
pub fn preferred_client(clients: &[Client], launcher: &str, instance: &str) -> Option<usize> {
    clients
        .iter()
        .position(|client| {
            client.kind.key() == launcher
                && client
                    .instances
                    .iter()
                    .any(|candidate| candidate.id == instance)
        })
        .or_else(|| {
            clients
                .iter()
                .position(|client| !client.instances.is_empty())
        })
        .or_else(|| {
            clients
                .iter()
                .position(|client| client.kind.key() == launcher)
        })
        .or_else(|| (!clients.is_empty()).then_some(0))
}

fn known_official_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    #[cfg(windows)]
    {
        for root in [
            env::var_os("ProgramFiles(x86)"),
            env::var_os("ProgramFiles"),
        ]
        .into_iter()
        .flatten()
        {
            paths.push(
                PathBuf::from(root)
                    .join("Minecraft Launcher")
                    .join("MinecraftLauncher.exe"),
            );
        }
        if let Some(local) = env::var_os("LOCALAPPDATA") {
            paths.push(
                PathBuf::from(&local)
                    .join("Programs")
                    .join("Minecraft Launcher")
                    .join("MinecraftLauncher.exe"),
            );
        }
        paths.push(
            PathBuf::from(r"C:\XboxGames\Minecraft Launcher\Content").join("MinecraftLauncher.exe"),
        );
    }
    #[cfg(target_os = "macos")]
    {
        let mut applications = vec![PathBuf::from("/Applications")];
        if let Some(home) = dirs::home_dir() {
            applications.push(home.join("Applications"));
        }
        for root in applications {
            paths.push(root.join("Minecraft.app").join("Contents/MacOS/launcher"));
        }
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        for dir in ["/usr/bin", "/usr/local/bin"] {
            paths.push(PathBuf::from(dir).join("minecraft-launcher"));
        }
    }
    paths
}

fn official_launcher() -> Option<PathBuf> {
    if let Some(path) = env_path(OFFICIAL_LAUNCHER_ENV) {
        if path.is_file() {
            return Some(path);
        }
    }
    let paths = known_official_paths();
    paths
        .into_iter()
        .find(|path| path.is_file())
        .or_else(|| find_on_path("minecraft-launcher"))
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    env::split_paths(&path_var)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

pub fn open(plan: &LaunchPlan) -> Result<(), String> {
    Command::new(&plan.program)
        .args(&plan.args)
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("Could not open {}: {err}", plan.label))
}

pub fn open_official(path: &Path) -> Result<(), String> {
    Command::new(path)
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("Could not open Minecraft Launcher: {err}"))
}

/// Opens one web link with the platform's own opener. No embedded browser.
#[cfg(windows)]
fn spawn_url(url: &str) -> std::io::Result<()> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    // explorer.exe treats a loopback URL with a port as a file path and opens
    // File Explorer. ShellExecuteW "open" hands the full URL to the default
    // browser instead.
    let operation: Vec<u16> = "open\0".encode_utf16().collect();
    let target: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = result as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "ShellExecuteW failed with code {code}"
        )))
    }
}

#[cfg(target_os = "macos")]
fn spawn_url(url: &str) -> std::io::Result<()> {
    Command::new("open").arg(url).spawn().map(|_| ())
}

#[cfg(target_os = "android")]
fn spawn_url(url: &str) -> std::io::Result<()> {
    crate::android::open_url(url).map_err(std::io::Error::other)
}

#[cfg(all(not(windows), not(target_os = "macos"), not(target_os = "android")))]
fn spawn_url(url: &str) -> std::io::Result<()> {
    Command::new("xdg-open").arg(url).spawn().map(|_| ())
}

pub fn open_url(url: &str) -> Result<(), String> {
    spawn_url(url).map_err(|error| format!("Could not open the link: {error}"))
}

pub fn open_download_page() -> Result<(), String> {
    spawn_url("https://www.minecraft.net/en-us/download")
        .map_err(|error| format!("Could not open the Minecraft download page: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(kind: ClientKind) -> Client {
        Client {
            kind,
            program: PathBuf::from(r"C:\Tools\prismlauncher.exe"),
            root: PathBuf::from(r"C:\Users\me\AppData\Roaming\PrismLauncher"),
            instances: Vec::new(),
            flatpak_app: None,
        }
    }

    #[test]
    fn address_always_names_the_port_and_rejects_zero() {
        assert_eq!(
            address_for("127.0.0.1", 25565).as_deref(),
            Some("127.0.0.1:25565")
        );
        assert_eq!(
            address_for("127.0.0.1", 25666).as_deref(),
            Some("127.0.0.1:25666")
        );
        assert_eq!(address_for("127.0.0.1", 0), None);
        assert_eq!(
            address_for("192.168.1.20", 25565).as_deref(),
            Some("192.168.1.20:25565")
        );
        assert_eq!(address_for("  ", 25565), None);
        assert_eq!(address_for("::1", 25565).as_deref(), Some("[::1]:25565"));
    }

    #[test]
    fn prism_launch_uses_its_cli_server_option() {
        let plan = client(ClientKind::Prism).launch_plan("Fabric 1.21.4", "127.0.0.1:25666");
        assert_eq!(plan.program, PathBuf::from(r"C:\Tools\prismlauncher.exe"));
        assert_eq!(
            plan.args,
            vec![
                "--dir",
                r"C:\Users\me\AppData\Roaming\PrismLauncher",
                "--launch",
                "Fabric 1.21.4",
                "--server",
                "127.0.0.1:25666",
            ]
        );
    }

    #[test]
    fn multimc_launch_uses_its_cli_server_option() {
        let plan = client(ClientKind::MultiMc).launch_plan("Vanilla", "127.0.0.1:25565");
        assert_eq!(
            plan.args.last().map(String::as_str),
            Some("127.0.0.1:25565")
        );
        assert_eq!(
            plan.args.get(3).map(String::as_str),
            Some("Vanilla"),
            "the instance id must be passed as one argument"
        );
    }

    #[test]
    fn flatpak_launch_prefixes_the_app_id() {
        let mut flatpak = client(ClientKind::Prism);
        flatpak.program = PathBuf::from("/usr/bin/flatpak");
        flatpak.flatpak_app = Some("org.prismlauncher.PrismLauncher");
        let plan = flatpak.launch_plan("Vanilla", "127.0.0.1:25565");
        assert_eq!(
            plan.args,
            vec![
                "run",
                "org.prismlauncher.PrismLauncher",
                "--dir",
                r"C:\Users\me\AppData\Roaming\PrismLauncher",
                "--launch",
                "Vanilla",
                "--server",
                "127.0.0.1:25565",
            ]
        );
    }

    #[test]
    fn reads_instance_names_and_minecraft_versions() {
        let dir = std::env::temp_dir().join(format!("crafthost-instances-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let first = dir.join("Fabric 1.21.4");
        let second = dir.join("Vanilla");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        fs::write(first.join("instance.cfg"), "name=Fabric 1.21.4\n").unwrap();
        fs::write(
            first.join("mmc-pack.json"),
            r#"{"components":[{"uid":"net.minecraft","version":"1.21.4"}]}"#,
        )
        .unwrap();
        fs::write(second.join("instance.cfg"), "name=Vanilla\n").unwrap();

        let instances = read_instances(&dir);
        assert_eq!(instances.len(), 2);
        assert_eq!(instances[0].name, "Fabric 1.21.4");
        assert_eq!(instances[0].version.as_deref(), Some("1.21.4"));
        assert_eq!(instances[0].label(), "Fabric 1.21.4 - 1.21.4");
        assert_eq!(instances[1].version, None);
        assert_eq!(
            choose_instance(&instances, "", "1.21.4").as_deref(),
            Some("Fabric 1.21.4")
        );
        assert_eq!(
            choose_instance(&instances, "Vanilla", "1.21.4").as_deref(),
            Some("Vanilla")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_empty_launcher_does_not_hide_one_with_instances() {
        let empty = Client {
            kind: ClientKind::Prism,
            program: PathBuf::from("prism.exe"),
            root: PathBuf::from("prism"),
            instances: Vec::new(),
            flatpak_app: None,
        };
        let usable = Client {
            kind: ClientKind::MultiMc,
            program: PathBuf::from("multimc.exe"),
            root: PathBuf::from("multimc"),
            instances: vec![Instance {
                id: "vanilla".to_string(),
                name: "Vanilla".to_string(),
                version: Some("1.21.4".to_string()),
            }],
            flatpak_app: None,
        };
        assert_eq!(
            preferred_client(&[empty.clone(), usable.clone()], "prism", "vanilla"),
            Some(1)
        );
        assert_eq!(
            preferred_client(&[empty, usable], "", ""),
            Some(1),
            "a fresh config still picks the usable launcher"
        );
    }

    #[test]
    fn an_empty_native_launcher_does_not_hide_flatpak_instances() {
        let native = Client {
            kind: ClientKind::Prism,
            program: PathBuf::from("prismlauncher"),
            root: PathBuf::from("native"),
            instances: Vec::new(),
            flatpak_app: None,
        };
        let flatpak = Client {
            kind: ClientKind::Prism,
            program: PathBuf::from("flatpak"),
            root: PathBuf::from("flatpak-root"),
            instances: vec![Instance {
                id: "vanilla".to_string(),
                name: "Vanilla".to_string(),
                version: None,
            }],
            flatpak_app: Some("org.prismlauncher.PrismLauncher"),
        };
        let selected = prefer_client(Some(native), Some(flatpak.clone())).unwrap();
        assert_eq!(selected, flatpak);
    }

    #[cfg(windows)]
    #[test]
    fn launch_plan_spawns_a_real_process() {
        let plan = LaunchPlan {
            program: PathBuf::from("cmd.exe"),
            args: vec!["/C".to_string(), "exit".to_string(), "0".to_string()],
            label: "test launcher".to_string(),
        };
        open(&plan).expect("a real launcher plan should spawn");
    }

    #[test]
    fn platform_paths_use_real_install_locations() {
        let prism = known_launcher_paths(ClientKind::Prism);
        let multimc = known_launcher_paths(ClientKind::MultiMc);
        let official = known_official_paths();

        #[cfg(windows)]
        {
            assert!(
                prism
                    .iter()
                    .any(|path| path.ends_with("PrismLauncher/prismlauncher.exe")),
                "{prism:?}"
            );
            assert!(
                multimc
                    .iter()
                    .any(|path| path.ends_with("MultiMC/MultiMC.exe")),
                "{multimc:?}"
            );
            assert!(
                official
                    .iter()
                    .any(|path| path.ends_with("Minecraft Launcher/MinecraftLauncher.exe")),
                "{official:?}"
            );
        }
        #[cfg(target_os = "macos")]
        {
            assert!(
                prism.iter().any(|path| {
                    path.ends_with("Prism Launcher.app/Contents/MacOS/prismlauncher")
                }),
                "{prism:?}"
            );
            assert!(
                multimc
                    .iter()
                    .any(|path| path.ends_with("MultiMC.app/Contents/MacOS/MultiMC")),
                "{multimc:?}"
            );
            assert!(
                official
                    .iter()
                    .any(|path| path.ends_with("Minecraft.app/Contents/MacOS/launcher")),
                "{official:?}"
            );
        }
        #[cfg(all(not(windows), not(target_os = "macos")))]
        {
            assert!(
                prism.contains(&PathBuf::from("/usr/bin/prismlauncher")),
                "{prism:?}"
            );
            assert!(
                multimc.contains(&PathBuf::from("/usr/bin/multimc")),
                "{multimc:?}"
            );
            assert!(
                official.contains(&PathBuf::from("/usr/bin/minecraft-launcher")),
                "{official:?}"
            );
        }
    }

    #[test]
    fn macos_multimc_bundle_data_is_found() {
        let program = PathBuf::from("/Applications/MultiMC.app/Contents/MacOS/MultiMC");
        assert_eq!(
            macos_bundle_data_root(&program),
            Some(PathBuf::from("/Applications/MultiMC.app/Data"))
        );
        assert_eq!(
            macos_bundle_data_root(Path::new(r"C:\Tools\MultiMC.exe")),
            None
        );
    }

    #[test]
    fn a_bundle_data_root_with_instances_wins_over_the_app_binary_folder() {
        let app = std::env::temp_dir().join(format!("crafthost-bundle-{}", std::process::id()));
        let _ = fs::remove_dir_all(&app);
        let data = app.join("MultiMC.app/Data");
        fs::create_dir_all(data.join("instances/Test")).unwrap();
        fs::write(
            app.join("MultiMC.app/Data/instances/Test/instance.cfg"),
            "name=Test\n",
        )
        .unwrap();
        let binary = app.join("MultiMC.app/Contents/MacOS");
        fs::create_dir_all(&binary).unwrap();
        assert_eq!(
            select_data_root(vec![binary, data.clone()]),
            Some(data),
            "the bundle Data folder must be selected when it contains instances"
        );
        let _ = fs::remove_dir_all(&app);
    }
}
