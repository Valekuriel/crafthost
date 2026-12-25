//! Guided server creation: choices, defaults and validation.
//!
//! This module has no egui code. The drawing code reads these values and calls
//! these checks, so the important rules stay testable without a window.

use std::path::{Path, PathBuf};

use crate::loader::{self, ServerFlavor};
use crate::minecraft;
use crate::model::ServerConfig;
use crate::world_import::WorldSource;

pub const MIN_RAM_MB: u32 = 1024;
pub const MAX_RAM_MB: u32 = 262_144;

/// Why the server exists. The answer picks sensible defaults; the user can
/// still change every value on the later steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Friends,
    Public,
    Modded,
    Test,
}

impl Purpose {
    pub const ALL: [Self; 4] = [Self::Friends, Self::Public, Self::Modded, Self::Test];

    pub fn label(self) -> &'static str {
        match self {
            Self::Friends => "Just friends",
            Self::Public => "Public server",
            Self::Modded => "Modded server",
            Self::Test => "Test server",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Friends => "A small private world for people you invite.",
            Self::Public => "A larger world that anyone can join.",
            Self::Modded => "A Fabric or Forge server with mods.",
            Self::Test => "A quick local server to try a version or plugin.",
        }
    }

    /// Paper is the safe default for normal servers. Modded starts on Fabric,
    /// which has the widest mod support and no installer step.
    pub fn software(self) -> ServerFlavor {
        match self {
            Self::Modded => ServerFlavor::Fabric,
            _ => ServerFlavor::Paper,
        }
    }

    pub fn players(self) -> u32 {
        match self {
            Self::Friends => 10,
            Self::Public => 30,
            Self::Modded => 15,
            Self::Test => 2,
        }
    }

    pub fn modded(self) -> bool {
        self == Self::Modded
    }
}

/// One page of the guided flow. `Start` is the chooser with Quick and Guided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Start,
    Purpose,
    Software,
    Identity,
    Port,
    Memory,
    World,
    Access,
    Pro,
    Review,
}

impl Step {
    pub const GUIDED: [Self; 8] = [
        Self::Purpose,
        Self::Software,
        Self::Identity,
        Self::Port,
        Self::Memory,
        Self::World,
        Self::Access,
        Self::Pro,
    ];

    pub fn number(self) -> usize {
        match self {
            Self::Start => 0,
            Self::Purpose => 1,
            Self::Software => 2,
            Self::Identity => 3,
            Self::Port => 4,
            Self::Memory => 5,
            Self::World => 6,
            Self::Access => 7,
            Self::Pro => 8,
            Self::Review => 9,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Start => "Start",
            Self::Purpose => "Purpose",
            Self::Software => "Software",
            Self::Identity => "Name and folder",
            Self::Port => "Port",
            Self::Memory => "Memory",
            Self::World => "World",
            Self::Access => "Access",
            Self::Pro => "Pro Mode",
            Self::Review => "Review",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Start => Self::Purpose,
            Self::Purpose => Self::Software,
            Self::Software => Self::Identity,
            Self::Identity => Self::Port,
            Self::Port => Self::Memory,
            Self::Memory => Self::World,
            Self::World => Self::Access,
            Self::Access => Self::Pro,
            Self::Pro | Self::Review => Self::Review,
        }
    }

    pub fn back(self) -> Self {
        match self {
            Self::Start | Self::Purpose => Self::Start,
            Self::Software => Self::Purpose,
            Self::Identity => Self::Software,
            Self::Port => Self::Identity,
            Self::Memory => Self::Port,
            Self::World => Self::Memory,
            Self::Access => Self::World,
            Self::Pro => Self::Access,
            Self::Review => Self::Pro,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorldChoice {
    New,
    Import,
}

/// All answers for one guided creation. Defaults are valid on every step, so
/// Next always works without typing anything.
#[derive(Clone, Debug)]
pub struct Wizard {
    pub open: bool,
    /// Node that will run the new server. Empty means the local node.
    pub node_id: String,
    pub step: Step,
    pub purpose: Purpose,
    pub software: ServerFlavor,
    pub version: String,
    pub name: String,
    pub folder: String,
    pub folder_auto: bool,
    pub port: u16,
    pub port_auto: bool,
    pub players: u32,
    pub ram_mb: u32,
    pub ram_auto: bool,
    pub world: WorldChoice,
    pub import_world: Option<WorldSource>,
    pub import_options: Vec<WorldSource>,
    pub import_index: usize,
    pub online_mode: bool,
    pub whitelist: bool,
    pub whitelist_player: String,
    /// The user accepted the Minecraft EULA in the assistant. False until the
    /// user ticks the box or clicks the preflight fix.
    pub accept_eula: bool,
    /// Ask Crafthost to start a playit.gg invite tunnel with this server.
    pub invite_friends: bool,
    pub pro_mode: bool,
    pub error: Option<String>,
}

impl Default for Wizard {
    fn default() -> Self {
        Self {
            open: false,
            node_id: String::new(),
            step: Step::Start,
            purpose: Purpose::Friends,
            software: ServerFlavor::Paper,
            version: String::new(),
            name: "My Minecraft server".to_string(),
            folder: String::new(),
            folder_auto: true,
            port: 25565,
            port_auto: true,
            players: Purpose::Friends.players(),
            ram_mb: 4096,
            ram_auto: true,
            world: WorldChoice::New,
            import_world: None,
            import_options: Vec::new(),
            import_index: 0,
            online_mode: true,
            whitelist: false,
            whitelist_player: String::new(),
            accept_eula: false,
            invite_friends: false,
            pro_mode: false,
            error: None,
        }
    }
}

impl Wizard {
    /// Reset to the first page. The latest release and a free port are already
    /// chosen, so Quick setup needs no further input.
    pub fn open_chooser(&mut self, base: &Path, latest: Option<&str>, reserved: &[u16]) {
        self.open = true;
        self.node_id.clear();
        self.step = Step::Start;
        self.error = None;
        self.purpose = Purpose::Friends;
        self.software = Purpose::Friends.software();
        self.players = Purpose::Friends.players();
        if let Some(latest) = latest.filter(|value| !value.trim().is_empty()) {
            self.version = latest.to_string();
        }
        self.name = "My Minecraft server".to_string();
        self.folder = default_free_folder(base, &self.name)
            .to_string_lossy()
            .to_string();
        self.folder_auto = true;
        self.port = suggest_port(25565, reserved, minecraft::port_is_available);
        self.port_auto = true;
        self.ram_auto = true;
        self.world = WorldChoice::New;
        self.import_world = None;
        self.import_options.clear();
        self.import_index = 0;
        self.online_mode = true;
        self.whitelist = false;
        self.whitelist_player.clear();
        self.accept_eula = false;
        self.invite_friends = false;
        self.pro_mode = false;
    }

    pub fn choose_purpose(&mut self, purpose: Purpose) {
        self.purpose = purpose;
        self.software = purpose.software();
        self.players = purpose.players();
        self.ram_auto = true;
        if self.world == WorldChoice::Import
            && !matches!(
                self.software,
                ServerFlavor::Paper
                    | ServerFlavor::Fabric
                    | ServerFlavor::Forge
                    | ServerFlavor::NeoForge
            )
        {
            self.world = WorldChoice::New;
            self.import_world = None;
        }
    }

    /// Quick setup: all recommended values, no questions.
    pub fn apply_quick_defaults(&mut self, total_ram_mb: u64, reserved: &[u16]) {
        self.choose_purpose(Purpose::Friends);
        self.name = "My Minecraft server".to_string();
        self.folder_auto = true;
        self.port = suggest_port(25565, reserved, minecraft::port_is_available);
        self.port_auto = true;
        self.ram_mb = recommend_ram(total_ram_mb, self.players, false);
        self.ram_auto = false;
        self.world = WorldChoice::New;
        self.import_world = None;
        self.online_mode = true;
        self.whitelist = false;
        self.accept_eula = true;
        self.invite_friends = false;
        self.pro_mode = false;
    }

    pub fn sync_folder(&mut self, base: &Path) {
        if self.folder_auto {
            self.folder = default_free_folder(base, &self.name)
                .to_string_lossy()
                .to_string();
        }
    }

    pub fn set_import_options(&mut self, worlds: Vec<WorldSource>) {
        self.import_options = worlds;
        self.import_index = 0;
        self.import_world = self.import_options.first().cloned();
        self.world = if self.import_world.is_some() {
            WorldChoice::Import
        } else {
            WorldChoice::New
        };
    }

    pub fn first_problem(
        &self,
        total_ram_mb: u64,
        other_port_owner: Option<&str>,
    ) -> Option<(Step, String)> {
        if let Some(problem) = name_problem(&self.name) {
            return Some((Step::Identity, problem));
        }
        if self.version.trim().is_empty() {
            return Some((Step::Software, "Choose a Minecraft version.".to_string()));
        }
        if let Some(problem) = port_problem(self.port, other_port_owner) {
            return Some((Step::Port, problem));
        }
        if let Some(problem) = ram_problem(
            self.ram_mb,
            total_ram_mb,
            self.players,
            self.purpose.modded(),
        ) {
            if u64::from(self.ram_mb) > total_ram_mb {
                return Some((Step::Memory, problem));
            }
        }
        if let Some(problem) = folder_problem(Path::new(&self.folder), &[]) {
            return Some((Step::Identity, problem));
        }
        None
    }
}

/// A plain result for the app. It keeps the wizard independent of `App`.
#[derive(Clone, Debug)]
pub struct Plan {
    pub node_id: String,
    pub name: String,
    pub dir: PathBuf,
    pub software: ServerFlavor,
    pub version: String,
    pub players: u32,
    pub ram_mb: u32,
    pub port: u16,
    pub import_world: Option<WorldSource>,
    pub online_mode: bool,
    pub whitelist: bool,
    pub accept_eula: bool,
    pub invite_friends: bool,
    pub pro_mode: bool,
}

impl Wizard {
    pub fn plan(&self) -> Plan {
        Plan {
            node_id: self.node_id.trim().to_string(),
            name: self.name.trim().to_string(),
            dir: PathBuf::from(self.folder.trim()),
            software: self.software,
            version: self.version.trim().to_string(),
            players: self.players,
            ram_mb: self.ram_mb,
            port: self.port,
            import_world: self.import_world.clone(),
            online_mode: self.online_mode,
            whitelist: self.whitelist,
            accept_eula: self.accept_eula,
            invite_friends: self.invite_friends,
            pro_mode: self.pro_mode,
        }
    }
}

pub fn default_base() -> PathBuf {
    crate::platform::default_servers_dir()
}

pub fn default_folder(base: &Path, name: &str) -> PathBuf {
    base.join(folder_name(name))
}

/// The default folder, with a numeric suffix when the plain name already
/// belongs to a folder that is not empty. Quick setup must always propose a
/// folder that the Create button can actually use.
pub fn default_free_folder(base: &Path, name: &str) -> PathBuf {
    let stem = folder_name(name);
    let first = base.join(&stem);
    if folder_is_free(&first) {
        return first;
    }
    for number in 2..=999 {
        let candidate = base.join(format!("{stem}-{number}"));
        if folder_is_free(&candidate) {
            return candidate;
        }
    }
    first
}

fn folder_is_free(path: &Path) -> bool {
    if !path.exists() {
        return true;
    }
    match std::fs::read_dir(path) {
        Ok(mut entries) => entries.next().is_none(),
        Err(_) => false,
    }
}

/// A safe folder name. Only ASCII letters, digits, dash, underscore and dot
/// are kept; anything else becomes a dash.
pub fn folder_name(name: &str) -> String {
    let mut out = String::new();
    for character in name.trim().chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
            out.push(character);
        } else {
            out.push('-');
        }
    }
    let cleaned = out.trim_matches(['-', '.']).to_string();
    if cleaned.is_empty() {
        "minecraft-server".to_string()
    } else {
        cleaned
    }
}

pub fn name_problem(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        return Some("Give the server a name.".to_string());
    }
    if name.chars().count() > 48 {
        return Some("Use 48 characters or fewer for the name.".to_string());
    }
    if name.chars().any(|character| {
        !(character.is_ascii_alphanumeric() || matches!(character, ' ' | '-' | '_' | '.'))
    }) {
        return Some("Use letters, digits, spaces, dash, underscore or dot only.".to_string());
    }
    if name.starts_with('.') || name.ends_with('.') || name.starts_with(' ') || name.ends_with(' ')
    {
        return Some("Do not start or end the name with a space or dot.".to_string());
    }
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if reserved {
        return Some("That name is reserved by Windows. Choose another name.".to_string());
    }
    None
}

/// Folder validation for a remote node: the panel cannot inspect the node's
/// disk, so it only checks that the path is absolute and has no `..`. The node
/// checks that the folder is new or empty before writing anything.
pub fn node_folder_problem(folder: &Path) -> Option<String> {
    let text = folder.to_string_lossy();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Some("Choose a folder for the server.".to_string());
    }
    let bytes = trimmed.as_bytes();
    let windows_absolute = (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\'))
        || trimmed.starts_with("\\\\");
    let posix_absolute = trimmed.starts_with('/');
    if !windows_absolute && !posix_absolute {
        return Some(
            "Use a full folder path on the node, for example /srv/minecraft or C:\\servers\\minecraft."
                .to_string(),
        );
    }
    if trimmed.split(['/', '\\']).any(|part| part == "..") {
        return Some("The server folder cannot contain ..".to_string());
    }
    None
}

/// True when the folder path points at a shared network location, such as a
/// Windows UNC path (`\\server\share`) or a `//server/share` path. Servers can
/// run there, but file locks and world saves are less reliable than on a local
/// disk, so the pre-creation checks show a warning instead of blocking it.
pub fn is_network_folder(folder: &Path) -> bool {
    let text = folder.to_string_lossy();
    let text = text.trim();
    if let Some(rest) = text.strip_prefix(r"\\") {
        return rest
            .split(['\\', '/'])
            .filter(|part| !part.is_empty())
            .count()
            >= 2;
    }
    if let Some(rest) = text.strip_prefix("//") {
        return rest.split('/').filter(|part| !part.is_empty()).count() >= 2;
    }
    false
}

/// The folder must be new or empty, and must not be another server's folder.
pub fn folder_problem(folder: &Path, servers: &[ServerConfig]) -> Option<String> {
    if folder.as_os_str().is_empty() {
        return Some("Choose a folder for the server.".to_string());
    }
    if !folder.is_absolute() {
        return Some("Use a full folder path, for example under Documents.".to_string());
    }
    if servers.iter().any(|server| same_path(&server.dir, folder)) {
        return Some("Another Crafthost server already uses this folder.".to_string());
    }
    if folder.exists() {
        match std::fs::read_dir(folder) {
            Ok(mut entries) => {
                if entries.next().is_some() {
                    return Some(
                        "This folder is not empty. Choose a new folder or an empty one."
                            .to_string(),
                    );
                }
            }
            Err(_) => {
                return Some("This folder cannot be read. Choose another folder.".to_string());
            }
        }
    }
    None
}

fn same_path(left: &Path, right: &Path) -> bool {
    let left = left
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_string();
    let right = right
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_string();
    // Windows folders are case-insensitive; Linux folders are not, so two
    // spellings can be two real folders there.
    if cfg!(windows) {
        left.eq_ignore_ascii_case(&right)
    } else {
        left == right
    }
}

/// The first free port at or after `start`, then below it. The closure makes
/// the operating-system check injectable in tests.
pub fn suggest_port(start: u16, reserved: &[u16], is_free: impl Fn(u16) -> bool) -> u16 {
    let start = start.clamp(1024, 65535);
    for port in start..=65535 {
        if !reserved.contains(&port) && is_free(port) {
            return port;
        }
    }
    for port in 1024..start {
        if !reserved.contains(&port) && is_free(port) {
            return port;
        }
    }
    start
}

pub fn port_problem(port: u16, other_server: Option<&str>) -> Option<String> {
    port_problem_with(port, other_server, minecraft::port_is_available(port))
}

/// Same rule as [`port_problem`], with the operating-system check supplied by
/// the caller. The preflight checks use this so the desktop app and the CLI
/// share one message and one decision.
pub fn port_problem_with(port: u16, other_server: Option<&str>, is_free: bool) -> Option<String> {
    if !(1024..=65535).contains(&port) {
        return Some("Use a port between 1024 and 65535.".to_string());
    }
    if let Some(name) = other_server {
        return Some(format!("Port {port} is already used by {name}."));
    }
    if !is_free {
        return Some(format!("Port {port} is already in use on this computer."));
    }
    None
}

/// Recommend memory from the machine size, the player count and the software.
/// The result is rounded to 512 MB and never takes more than about 60% of the
/// computer's memory.
pub fn recommend_ram(total_mb: u64, players: u32, modded: bool) -> u32 {
    let players = players.clamp(1, 200);
    let base = if modded { 4096_u64 } else { 2048_u64 };
    let per_player = if modded { 384_u64 } else { 256_u64 };
    let wanted = base + u64::from(players).saturating_mul(per_player);
    let available = if total_mb == 0 { 8192 } else { total_mb };
    let ceiling = ((available as f64 * 0.6) as u64).max(1024);
    let cap = available.saturating_sub(1024).max(1024);
    let chosen = wanted.min(ceiling).min(cap);
    let rounded = ((chosen + 256) / 512) * 512;
    rounded
        .clamp(u64::from(MIN_RAM_MB), u64::from(MAX_RAM_MB))
        .min(cap) as u32
}

pub fn ram_problem(ram_mb: u32, total_mb: u64, players: u32, modded: bool) -> Option<String> {
    if ram_mb < MIN_RAM_MB {
        return Some(
            "Use at least 1024 MB. Below that, Minecraft often runs out of memory.".to_string(),
        );
    }
    if total_mb > 0 && u64::from(ram_mb) > total_mb.saturating_sub(1024) {
        return Some(format!(
            "This is more memory than the computer can give safely. It has {} MB in total.",
            total_mb
        ));
    }
    let recommended = recommend_ram(total_mb, players, modded);
    if ram_mb < recommended / 2 {
        return Some(format!(
            "This may be too little for {} players. {recommended} MB is a safer value.",
            players
        ));
    }
    None
}

pub fn required_java(version: &str) -> u32 {
    loader::required_java_for_game(version)
}

pub struct ReviewRow {
    pub step: Step,
    pub label: &'static str,
    pub value: String,
}

pub fn review_rows(wizard: &Wizard) -> Vec<ReviewRow> {
    let world = match wizard.world {
        WorldChoice::New => "New world".to_string(),
        WorldChoice::Import => wizard
            .import_world
            .as_ref()
            .map(|world| world.folder_name.clone())
            .unwrap_or_else(|| "Import a world".to_string()),
    };
    let access = format!(
        "{} / whitelist {}",
        if wizard.online_mode {
            "Mojang accounts only"
        } else {
            "Offline mode"
        },
        if wizard.whitelist { "on" } else { "off" }
    );
    vec![
        ReviewRow {
            step: Step::Purpose,
            label: "Use",
            value: wizard.purpose.label().to_string(),
        },
        ReviewRow {
            step: Step::Start,
            label: "Node",
            value: if wizard.node_id.trim().is_empty() {
                "Local node".to_string()
            } else {
                wizard.node_id.trim().to_string()
            },
        },
        ReviewRow {
            step: Step::Software,
            label: "Software",
            value: format!(
                "{} {} (Java {})",
                wizard.software.label(),
                wizard.version,
                required_java(&wizard.version)
            ),
        },
        ReviewRow {
            step: Step::Identity,
            label: "Name",
            value: wizard.name.clone(),
        },
        ReviewRow {
            step: Step::Identity,
            label: "Folder",
            value: wizard.folder.clone(),
        },
        ReviewRow {
            step: Step::Port,
            label: "Port",
            value: wizard.port.to_string(),
        },
        ReviewRow {
            step: Step::Memory,
            label: "Memory",
            value: format!("{} MB for {} players", wizard.ram_mb, wizard.players),
        },
        ReviewRow {
            step: Step::World,
            label: "World",
            value: world,
        },
        ReviewRow {
            step: Step::Access,
            label: "Access",
            value: access,
        },
        ReviewRow {
            step: Step::Pro,
            label: "Pro Mode",
            value: if wizard.pro_mode {
                "On - you control the launch".to_string()
            } else {
                "Off - Crafthost manages the jar".to_string()
            },
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("crafthost-wizard-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn name_validation_rejects_dangerous_and_reserved_names() {
        assert!(name_problem("My server").is_none());
        assert!(name_problem("SMP_2026-night").is_none());
        assert!(name_problem("").is_some());
        assert!(name_problem("A/B").is_some());
        assert!(name_problem("..").is_some());
        assert!(name_problem("CON").is_some());
        assert!(name_problem("lpt1.world").is_some());
        assert!(name_problem(&"a".repeat(49)).is_some());
    }

    #[test]
    fn folder_names_are_safe_and_stable() {
        assert_eq!(folder_name("My Minecraft server"), "My-Minecraft-server");
        assert_eq!(folder_name("a/b:c"), "a-b-c");
        assert_eq!(folder_name("..."), "minecraft-server");
        assert_eq!(
            default_folder(Path::new("C:/base"), "SMP night"),
            PathBuf::from("C:/base").join("SMP-night")
        );
    }

    #[test]
    fn folder_validation_accepts_new_and_empty_folders_only() {
        let root = scratch("folders");
        let empty = root.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(folder_problem(&empty, &[]).is_none());
        assert!(folder_problem(&root.join("new"), &[]).is_none());
        let full = root.join("full");
        std::fs::create_dir_all(&full).unwrap();
        std::fs::write(full.join("server.properties"), "motd=hi\n").unwrap();
        assert!(folder_problem(&full, &[]).is_some());
        let server = ServerConfig {
            name: "Used".to_string(),
            dir: empty.clone(),
            ..ServerConfig::default()
        };
        assert!(folder_problem(&empty, &[server]).is_some());
        assert!(folder_problem(Path::new("relative"), &[]).is_some());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn port_suggestion_skips_reserved_and_busy_numbers() {
        let busy = [25567_u16];
        let picked = suggest_port(25565, &[25565, 25566], |port| !busy.contains(&port));
        assert_eq!(picked, 25568);
    }

    #[test]
    fn port_validation_names_the_other_server() {
        assert_eq!(
            port_problem_with(25565, Some("Friends SMP"), true).as_deref(),
            Some("Port 25565 is already used by Friends SMP.")
        );
        assert!(port_problem_with(80, None, true).is_some());
        assert_eq!(port_problem_with(25565, None, true), None);
        assert_eq!(
            port_problem_with(25565, None, false).as_deref(),
            Some("Port 25565 is already in use on this computer.")
        );
    }

    #[test]
    fn memory_recommendation_grows_with_players_and_never_exceeds_the_machine() {
        let small = recommend_ram(4096, 10, false);
        let large = recommend_ram(16384, 30, false);
        assert!(small >= 1024);
        assert!(large > small);
        assert!(large <= 16384);
        let modded = recommend_ram(8192, 15, true);
        assert!(modded >= recommend_ram(8192, 15, false));
        assert!(recommend_ram(2048, 200, true) <= 2048);
    }

    #[test]
    fn memory_warnings_cover_low_high_and_reasonable_values() {
        assert!(ram_problem(512, 8192, 10, false).is_some());
        assert!(ram_problem(8000, 8192, 10, false).is_some());
        assert!(ram_problem(4096, 8192, 10, false).is_none());
        assert!(ram_problem(2048, 0, 2, false).is_none());
    }

    #[test]
    fn java_mapping_matches_the_game_version() {
        assert_eq!(required_java("1.16.5"), 8);
        assert_eq!(required_java("1.20.4"), 17);
        assert_eq!(required_java("1.20.5"), 21);
        assert_eq!(required_java("1.21.4"), 21);
        assert_eq!(required_java("26.3"), 25);
    }

    #[test]
    fn guided_defaults_and_review_cover_every_choice() {
        let mut wizard = Wizard::default();
        wizard.open_chooser(Path::new("C:/base"), Some("1.21.4"), &[25565]);
        assert_eq!(wizard.step, Step::Start);
        assert_eq!(wizard.software, ServerFlavor::Paper);
        assert_eq!(wizard.version, "1.21.4");
        assert_ne!(wizard.port, 25565);
        wizard.choose_purpose(Purpose::Modded);
        assert_eq!(wizard.software, ServerFlavor::Fabric);
        let rows = review_rows(&wizard);
        assert_eq!(rows.len(), 10);
        assert!(rows.iter().any(|row| row.label == "Memory"));
        assert!(rows.iter().any(|row| row.value.contains("Java")));
        assert!(rows
            .iter()
            .any(|row| row.label == "Node" && row.value == "Local node"));
        wizard.node_id = "node-2".to_string();
        assert_eq!(wizard.plan().node_id, "node-2");
        assert!(review_rows(&wizard)
            .iter()
            .any(|row| row.label == "Node" && row.value == "node-2"));
    }

    #[test]
    fn node_folder_validation_checks_only_the_remote_path_shape() {
        assert!(node_folder_problem(Path::new("/srv/minecraft")).is_none());
        assert!(node_folder_problem(Path::new("relative/server")).is_some());
        assert!(node_folder_problem(Path::new("/srv/../escape")).is_some());
        assert!(node_folder_problem(Path::new("")).is_some());
    }

    #[test]
    fn default_folder_skips_a_folder_that_is_already_in_use() {
        let base = scratch("default-free");
        let first = default_free_folder(&base, "My Minecraft server");
        assert_eq!(first.file_name().unwrap(), "My-Minecraft-server");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::write(first.join("server.jar"), b"jar").unwrap();
        let second = default_free_folder(&base, "My Minecraft server");
        assert_eq!(second.file_name().unwrap(), "My-Minecraft-server-2");
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(second.join("server.jar"), b"jar").unwrap();
        let third = default_free_folder(&base, "My Minecraft server");
        assert_eq!(third.file_name().unwrap(), "My-Minecraft-server-3");
    }

    #[test]
    fn quick_defaults_are_ready_to_create() {
        let mut wizard = Wizard::default();
        wizard.open_chooser(Path::new("C:/base"), Some("1.21.4"), &[]);
        wizard.apply_quick_defaults(8192, &[]);
        assert_eq!(wizard.purpose, Purpose::Friends);
        assert_eq!(wizard.software, ServerFlavor::Paper);
        assert!(wizard.online_mode);
        assert_eq!(wizard.world, WorldChoice::New);
        assert!(wizard.ram_mb >= 1024);
        assert!(wizard.accept_eula);
        assert!(!wizard.invite_friends);
        assert!(name_problem(&wizard.name).is_none());
    }
    #[test]
    fn network_folders_are_recognized_but_local_folders_are_not() {
        assert!(is_network_folder(Path::new(r"\\server\share\minecraft")));
        assert!(is_network_folder(Path::new("//server/share/minecraft")));
        assert!(!is_network_folder(Path::new(r"\\server")));
        assert!(!is_network_folder(Path::new("//server")));
        assert!(!is_network_folder(Path::new(r"C:\servers\minecraft")));
        assert!(!is_network_folder(Path::new("/srv/minecraft")));
        assert!(!is_network_folder(Path::new("")));
    }
}
