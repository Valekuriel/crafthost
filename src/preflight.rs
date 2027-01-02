//! Pre-creation checks shared by the Server Assistant and `crafthost create`.
//!
//! The rules are plain data: every check returns a short finding in simple
//! language and, when something needs attention, a one-click fix. The desktop
//! assistant draws the fix as a button; the CLI applies or explains the same
//! fix. No check downloads, starts a server or writes a folder by itself.

use std::path::Path;

use crate::loader::ServerFlavor;
use crate::minecraft;
use crate::wizard;

/// A new server needs this much free space for the server file, libraries and
/// the first world. The value is deliberately modest so a normal drive passes.
pub const MIN_FREE_DISK_MB: u64 = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Ok,
    Warning,
    Problem,
}

impl Severity {
    pub fn is_problem(self) -> bool {
        self == Self::Problem
    }
}

/// A simple solution the user can apply with one click (desktop) or one flag
/// (CLI). Labels avoid technical terms where a plain word works.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fix {
    DownloadJava(u32),
    UseRecommendedRam(u32),
    FindFreePort,
    ChooseFolder,
    AcceptEula,
    SetUpTunnel,
    ReloadLoader,
    UseLoader(ServerFlavor),
}

impl Fix {
    pub fn label(&self) -> String {
        match self {
            Self::DownloadJava(major) => format!("Download Java {major}"),
            Self::UseRecommendedRam(mb) => format!("Use {mb} MB"),
            Self::FindFreePort => "Find a free port".to_string(),
            Self::ChooseFolder => "Choose another folder".to_string(),
            Self::AcceptEula => "Accept the Minecraft EULA".to_string(),
            Self::SetUpTunnel => "Set up playit.gg".to_string(),
            Self::ReloadLoader => "Try again".to_string(),
            Self::UseLoader(flavor) => format!("Use {}", flavor.label()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckKind {
    Java,
    Memory,
    Port,
    Folder,
    Disk,
    Eula,
    Tunnel,
    Loader,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub kind: CheckKind,
    pub title: &'static str,
    pub severity: Severity,
    pub detail: String,
    pub fix: Option<Fix>,
}

impl Finding {
    pub fn is_problem(&self) -> bool {
        self.severity.is_problem()
    }
}

/// Everything the checks need. Values come from live probes in the desktop app
/// and `crafthost create`, or from test values in unit tests.
#[derive(Clone, Debug)]
pub struct Input<'a> {
    /// Empty while the CLI has not resolved "latest" yet. In that case Java and
    /// the loader are checked again after the version is known.
    pub version: &'a str,
    pub software: ServerFlavor,
    pub required_java: Option<u32>,
    pub java_ready: bool,
    pub java_busy: bool,
    pub java_error: Option<&'a str>,
    pub ram_mb: u32,
    pub total_ram_mb: u64,
    pub players: u32,
    pub modded: bool,
    pub port: u16,
    pub port_owner: Option<&'a str>,
    pub port_free: bool,
    /// The folder rule result from `wizard::folder_problem` or
    /// `wizard::node_folder_problem`. None means the folder can be used.
    pub folder_error: Option<&'a str>,
    /// The chosen server folder, when a path is available. Used for a
    /// non-blocking warning when it points at a network drive.
    pub folder: Option<&'a Path>,
    pub disk_free_bytes: Option<u64>,
    pub eula_accepted: bool,
    pub existing_tunnels: usize,
    pub playit_linked: bool,
    pub playit_agent_installed: bool,
    pub loader_ready: bool,
    pub loader_busy: bool,
    pub loader_error: Option<&'a str>,
    /// True for a server that is created on a remote node. The node checks its
    /// own Java and disk, so the local probes are not used.
    pub remote: bool,
    /// Configured node capacity problem, when the chosen node cannot take the
    /// server (RAM, disk or server slots).
    pub node_capacity_error: Option<&'a str>,
}

impl Default for Input<'_> {
    fn default() -> Self {
        Self {
            version: "",
            software: ServerFlavor::Paper,
            required_java: None,
            java_ready: false,
            java_busy: false,
            java_error: None,
            ram_mb: 4096,
            total_ram_mb: 8192,
            players: 10,
            modded: false,
            port: 25565,
            port_owner: None,
            port_free: true,
            folder_error: None,
            folder: None,
            disk_free_bytes: None,
            eula_accepted: false,
            existing_tunnels: 0,
            playit_linked: false,
            playit_agent_installed: false,
            loader_ready: true,
            loader_busy: false,
            loader_error: None,
            remote: false,
            node_capacity_error: None,
        }
    }
}

/// True when a matching Java is already present in a Crafthost server, a
/// managed server folder or the shared download cache. Mirrors the desktop
/// assistant's check without consulting a system-wide Java.
pub fn java_ready(majors: &[u32], required: u32) -> bool {
    majors.iter().any(|major| *major >= required)
        || crate::java_runtime::shared_runtime_root(required).is_dir()
}

/// Free space on the drive that holds `folder`, even when the folder does not
/// exist yet. Uses the nearest existing parent.
pub fn disk_free_bytes(folder: &Path) -> Option<u64> {
    let mut existing = folder.to_path_buf();
    while !existing.exists() {
        if !existing.pop() {
            return None;
        }
    }
    crate::platform::resources::disk_free(&existing)
}

pub fn check_java(input: &Input) -> Finding {
    if input.software.is_native_binary() {
        return Finding {
            kind: CheckKind::Java,
            title: "Java",
            severity: Severity::Ok,
            detail: format!(
                "{} runs as a standalone binary and needs no Java.",
                input.software.label()
            ),
            fix: None,
        };
    }
    if input.remote {
        return Finding {
            kind: CheckKind::Java,
            title: "Java",
            severity: Severity::Ok,
            detail: "Java is checked on the node when the server is created.".to_string(),
            fix: None,
        };
    }
    let Some(required) = input.required_java else {
        return Finding {
            kind: CheckKind::Java,
            title: "Java",
            severity: Severity::Ok,
            detail: "Java is checked after the Minecraft version is chosen.".to_string(),
            fix: None,
        };
    };
    if input.java_ready {
        return Finding {
            kind: CheckKind::Java,
            title: "Java",
            severity: Severity::Ok,
            detail: format!(
                "Java {required} is ready for Minecraft {}.",
                if input.version.is_empty() {
                    "this version"
                } else {
                    input.version
                }
            ),
            fix: None,
        };
    }
    if input.java_busy {
        return Finding {
            kind: CheckKind::Java,
            title: "Java",
            severity: Severity::Ok,
            detail: format!("Downloading Java {required}..."),
            fix: None,
        };
    }
    if let Some(error) = input.java_error {
        return Finding {
            kind: CheckKind::Java,
            title: "Java",
            severity: Severity::Problem,
            detail: format!("Java {required} could not be downloaded: {error}"),
            fix: Some(Fix::DownloadJava(required)),
        };
    }
    Finding {
        kind: CheckKind::Java,
        title: "Java",
        severity: Severity::Problem,
        detail: format!(
            "Minecraft {} needs Java {required}. Crafthost can download it for you.",
            if input.version.is_empty() {
                "this version"
            } else {
                input.version
            }
        ),
        fix: Some(Fix::DownloadJava(required)),
    }
}

pub fn check_memory(input: &Input) -> Finding {
    let recommended = wizard::recommend_ram(input.total_ram_mb, input.players, input.modded);
    match wizard::ram_problem(
        input.ram_mb,
        input.total_ram_mb,
        input.players,
        input.modded,
    ) {
        Some(problem) => {
            let unsafe_value = input.ram_mb < wizard::MIN_RAM_MB
                || (input.total_ram_mb > 0
                    && u64::from(input.ram_mb) > input.total_ram_mb.saturating_sub(1024));
            Finding {
                kind: CheckKind::Memory,
                title: "Memory",
                severity: if unsafe_value {
                    Severity::Problem
                } else {
                    Severity::Warning
                },
                detail: problem,
                fix: Some(Fix::UseRecommendedRam(recommended)),
            }
        }
        None => Finding {
            kind: CheckKind::Memory,
            title: "Memory",
            severity: Severity::Ok,
            detail: format!(
                "{} MB is enough for {} players.",
                input.ram_mb, input.players
            ),
            fix: None,
        },
    }
}

pub fn check_port(input: &Input) -> Finding {
    match wizard::port_problem_with(input.port, input.port_owner, input.port_free) {
        Some(problem) => Finding {
            kind: CheckKind::Port,
            title: "Port",
            severity: Severity::Problem,
            detail: problem,
            fix: Some(Fix::FindFreePort),
        },
        None => Finding {
            kind: CheckKind::Port,
            title: "Port",
            severity: Severity::Ok,
            detail: format!("Port {} is free.", input.port),
            fix: None,
        },
    }
}

pub fn check_folder(input: &Input) -> Finding {
    match input.folder_error {
        Some(problem) => Finding {
            kind: CheckKind::Folder,
            title: "Folder",
            severity: Severity::Problem,
            detail: problem.to_string(),
            fix: Some(Fix::ChooseFolder),
        },
        None if input.folder.is_some_and(wizard::is_network_folder) => Finding {
            kind: CheckKind::Folder,
            title: "Folder",
            severity: Severity::Warning,
            detail: "This folder is on a network drive. Servers there can be slower, file locks can fail and backups take longer. A local folder is more reliable.".to_string(),
            fix: None,
        },
        None => Finding {
            kind: CheckKind::Folder,
            title: "Folder",
            severity: Severity::Ok,
            detail: if input.remote {
                "The folder path has the right shape for the node.".to_string()
            } else {
                "The folder is new or empty.".to_string()
            },
            fix: None,
        },
    }
}

pub fn check_disk(input: &Input) -> Finding {
    if input.remote {
        return Finding {
            kind: CheckKind::Disk,
            title: "Disk space",
            severity: Severity::Ok,
            detail: "Disk space is checked on the node when the server is created.".to_string(),
            fix: None,
        };
    }
    let Some(bytes) = input.disk_free_bytes else {
        return Finding {
            kind: CheckKind::Disk,
            title: "Disk space",
            severity: Severity::Ok,
            detail: "Free disk space could not be checked on this drive.".to_string(),
            fix: None,
        };
    };
    let needed = MIN_FREE_DISK_MB.saturating_mul(1024 * 1024);
    if bytes < needed {
        Finding {
            kind: CheckKind::Disk,
            title: "Disk space",
            severity: Severity::Problem,
            detail: format!(
                "Only {} are free on this drive. A new server needs at least {}.",
                minecraft::human_bytes(bytes),
                minecraft::human_bytes(needed)
            ),
            fix: Some(Fix::ChooseFolder),
        }
    } else {
        Finding {
            kind: CheckKind::Disk,
            title: "Disk space",
            severity: Severity::Ok,
            detail: format!("{} free on this drive.", minecraft::human_bytes(bytes)),
            fix: None,
        }
    }
}

pub fn check_eula(input: &Input) -> Finding {
    if input.software.is_native_binary() {
        return Finding {
            kind: CheckKind::Eula,
            title: "Minecraft EULA",
            severity: Severity::Ok,
            detail: format!(
                "{} runs as its own server binary and does not require the Minecraft EULA.",
                input.software.label()
            ),
            fix: None,
        };
    }
    if input.remote {
        return Finding {
            kind: CheckKind::Eula,
            title: "Minecraft EULA",
            severity: Severity::Ok,
            detail: "The node accepts the Minecraft EULA for this server.".to_string(),
            fix: None,
        };
    }
    if input.eula_accepted {
        Finding {
            kind: CheckKind::Eula,
            title: "Minecraft EULA",
            severity: Severity::Ok,
            detail: "The Minecraft EULA is accepted.".to_string(),
            fix: None,
        }
    } else {
        Finding {
            kind: CheckKind::Eula,
            title: "Minecraft EULA",
            severity: Severity::Warning,
            detail: "Minecraft asks you to accept its rules (EULA) before a server can start."
                .to_string(),
            fix: Some(Fix::AcceptEula),
        }
    }
}

pub fn check_tunnel(input: &Input) -> Finding {
    if input.remote {
        return Finding {
            kind: CheckKind::Tunnel,
            title: "Invite tunnel",
            severity: Severity::Ok,
            detail: "Invite tunnels are set up in the desktop app.".to_string(),
            fix: None,
        };
    }
    if input.existing_tunnels > 0 {
        let count = input.existing_tunnels;
        if input.playit_linked && input.playit_agent_installed {
            Finding {
                kind: CheckKind::Tunnel,
                title: "Invite tunnel",
                severity: Severity::Ok,
                detail: format!(
                    "{count} existing invite {} ready.",
                    if count == 1 {
                        "tunnel is"
                    } else {
                        "tunnels are"
                    }
                ),
                fix: None,
            }
        } else {
            Finding {
                kind: CheckKind::Tunnel,
                title: "Invite tunnel",
                severity: Severity::Warning,
                detail: format!(
                    "{count} existing invite {} set up, but playit.gg is not ready on this computer.",
                    if count == 1 { "tunnel is" } else { "tunnels are" }
                ),
                fix: Some(Fix::SetUpTunnel),
            }
        }
    } else {
        Finding {
            kind: CheckKind::Tunnel,
            title: "Invite tunnel",
            severity: Severity::Ok,
            detail: "No existing invite tunnel needs attention.".to_string(),
            fix: None,
        }
    }
}

pub fn check_loader(input: &Input) -> Finding {
    if input.version.is_empty() {
        return Finding {
            kind: CheckKind::Loader,
            title: "Loader",
            severity: Severity::Ok,
            detail: "The loader is checked after the Minecraft version is chosen.".to_string(),
            fix: None,
        };
    }
    if !input.software.needs_loader() {
        return Finding {
            kind: CheckKind::Loader,
            title: "Loader",
            severity: Severity::Ok,
            detail: format!("{} needs no extra loader.", input.software.label()),
            fix: None,
        };
    }
    if let Some(error) = input.loader_error {
        return Finding {
            kind: CheckKind::Loader,
            title: "Loader",
            severity: Severity::Problem,
            detail: format!(
                "The {} builds could not be loaded: {error}",
                input.software.label()
            ),
            fix: Some(Fix::ReloadLoader),
        };
    }
    if input.loader_ready {
        Finding {
            kind: CheckKind::Loader,
            title: "Loader",
            severity: Severity::Ok,
            detail: format!("The latest {} build is ready.", input.software.label()),
            fix: None,
        }
    } else if input.loader_busy {
        Finding {
            kind: CheckKind::Loader,
            title: "Loader",
            severity: Severity::Warning,
            detail: format!("Loading {} builds...", input.software.label()),
            fix: None,
        }
    } else {
        let fix = input
            .software
            .alternative_loader()
            .map(Fix::UseLoader)
            .or(Some(Fix::ReloadLoader));
        Finding {
            kind: CheckKind::Loader,
            title: "Loader",
            severity: Severity::Problem,
            detail: crate::loader::missing_build_detail(input.software, input.version),
            fix,
        }
    }
}

pub fn evaluate(input: &Input) -> Vec<Finding> {
    let mut findings = vec![
        check_java(input),
        check_memory(input),
        check_port(input),
        check_folder(input),
        check_disk(input),
        check_eula(input),
        check_tunnel(input),
        check_loader(input),
    ];
    if let Some(error) = input.node_capacity_error {
        findings.push(Finding {
            kind: CheckKind::Disk,
            title: "Node capacity",
            severity: Severity::Problem,
            detail: error.to_string(),
            fix: None,
        });
    }
    findings
}

/// First blocking finding in check order.
pub fn first_problem(findings: &[Finding]) -> Option<&Finding> {
    findings.iter().find(|finding| finding.is_problem())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Input<'static> {
        Input {
            version: "1.21.4",
            software: ServerFlavor::Paper,
            required_java: Some(21),
            java_ready: true,
            java_error: None,
            ram_mb: 4096,
            total_ram_mb: 16384,
            players: 10,
            port: 25565,
            port_free: true,
            folder_error: None,
            disk_free_bytes: Some(10 * 1024 * 1024 * 1024),
            eula_accepted: true,
            loader_ready: true,
            ..Input::default()
        }
    }

    #[test]
    fn a_ready_server_has_no_findings_that_block_creation() {
        let findings = evaluate(&base());
        assert_eq!(findings.len(), 8);
        assert!(findings.iter().all(|finding| !finding.is_problem()));
        assert!(findings.iter().all(|finding| finding.fix.is_none()));
    }

    #[test]
    fn a_missing_java_offers_the_one_click_download() {
        let input = Input {
            java_ready: false,
            ..base()
        };
        let java = check_java(&input);
        assert_eq!(java.severity, Severity::Problem);
        assert_eq!(java.fix, Some(Fix::DownloadJava(21)));
        assert!(java.detail.contains("Java 21"));
        assert_eq!(java.fix.unwrap().label(), "Download Java 21");
    }

    #[test]
    fn a_busy_port_and_low_disk_block_with_a_simple_fix() {
        let input = Input {
            port: 25565,
            port_owner: Some("Other server"),
            port_free: false,
            disk_free_bytes: Some(512 * 1024 * 1024),
            ..base()
        };
        let findings = evaluate(&input);
        let port = findings
            .iter()
            .find(|finding| finding.kind == CheckKind::Port)
            .unwrap();
        assert_eq!(port.severity, Severity::Problem);
        assert_eq!(port.fix, Some(Fix::FindFreePort));
        assert!(port.detail.contains("already used by Other server"));

        let folder = Input {
            folder_error: Some("This folder is not empty. Choose a new folder or an empty one."),
            ..base()
        };
        let folder = check_folder(&folder);
        assert_eq!(folder.severity, Severity::Problem);
        assert_eq!(folder.fix, Some(Fix::ChooseFolder));

        let disk = findings
            .iter()
            .find(|finding| finding.kind == CheckKind::Disk)
            .unwrap();
        assert_eq!(disk.severity, Severity::Problem);
        assert_eq!(disk.fix, Some(Fix::ChooseFolder));
        assert!(disk.detail.contains("512.0 MB"));
        assert!(disk.detail.contains("2.0 GB"));
    }

    #[test]
    fn a_network_folder_is_a_warning_that_does_not_block_creation() {
        let input = Input {
            folder: Some(Path::new(r"\\server\share\minecraft")),
            ..base()
        };
        let folder = check_folder(&input);
        assert_eq!(folder.severity, Severity::Warning);
        assert!(folder.detail.contains("network drive"));
        assert!(folder.detail.contains("local folder is more reliable"));
        assert_eq!(folder.fix, None);
        assert!(!folder.is_problem());
        assert!(first_problem(&evaluate(&input)).is_none());
    }

    #[test]
    fn too_much_memory_offers_the_recommended_value() {
        let input = Input {
            ram_mb: 60_000,
            total_ram_mb: 16_384,
            ..base()
        };
        let memory = check_memory(&input);
        assert_eq!(memory.severity, Severity::Problem);
        assert!(matches!(memory.fix, Some(Fix::UseRecommendedRam(_))));
    }

    #[test]
    fn the_eula_check_offers_one_click_acceptance() {
        let input = Input {
            eula_accepted: false,
            ..base()
        };
        let eula = check_eula(&input);
        assert_eq!(eula.severity, Severity::Warning);
        assert_eq!(eula.fix, Some(Fix::AcceptEula));
        assert!(eula.detail.contains("accept its rules"));
    }

    #[test]
    fn existing_tunnels_are_checked_for_a_ready_playit_link() {
        let input = Input {
            existing_tunnels: 2,
            playit_linked: false,
            playit_agent_installed: false,
            ..base()
        };
        let tunnel = check_tunnel(&input);
        assert_eq!(tunnel.severity, Severity::Warning);
        assert_eq!(tunnel.fix, Some(Fix::SetUpTunnel));

        let ready = Input {
            playit_linked: true,
            playit_agent_installed: true,
            ..input
        };
        assert_eq!(check_tunnel(&ready).severity, Severity::Ok);
    }

    #[test]
    fn loader_checks_cover_vanilla_paper_and_modded_servers() {
        let paper = check_loader(&base());
        assert_eq!(paper.severity, Severity::Ok);
        assert!(paper.detail.contains("needs no extra loader"));

        let fabric = Input {
            software: ServerFlavor::Fabric,
            loader_ready: false,
            loader_error: Some("offline"),
            ..base()
        };
        let failed = check_loader(&fabric);
        assert_eq!(failed.severity, Severity::Problem);
        assert_eq!(failed.fix, Some(Fix::ReloadLoader));
        assert!(failed.detail.contains("Fabric"));

        let loading = Input {
            software: ServerFlavor::Forge,
            loader_ready: false,
            loader_busy: true,
            ..base()
        };
        assert_eq!(check_loader(&loading).severity, Severity::Warning);

        let missing = Input {
            software: ServerFlavor::Quilt,
            version: "1.21.4",
            loader_ready: false,
            ..base()
        };
        let no_build = check_loader(&missing);
        assert_eq!(no_build.severity, Severity::Problem);
        assert_eq!(no_build.fix, Some(Fix::UseLoader(ServerFlavor::Fabric)));
        assert!(no_build
            .detail
            .contains("Quilt has no build for Minecraft 1.21.4"));
        assert!(no_build.detail.contains("Use Fabric"));
    }

    #[test]
    fn disk_probe_uses_the_nearest_existing_parent() {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-preflight-disk-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let child = dir.join("a").join("b");
        let measured = disk_free_bytes(&child);
        if cfg!(any(windows, target_os = "linux")) {
            assert!(
                measured.is_some(),
                "the drive of the temp folder is readable"
            );
            assert!(measured.unwrap() > 0);
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
