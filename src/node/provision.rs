//! Node-side server creation: folder, settings and server jar download.
//!
//! The panel sends one [`ProvisionRequest`] and the node does every
//! failure-prone step. The folder is removed again when any step fails, so a
//! failed creation never leaves a half-made server behind.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::loader::{self, InstallerRunner, LoaderCatalog, ServerFlavor, Sources};
use crate::minecraft;
use crate::model::ServerConfig;
use crate::node::protocol::{ProvisionRequest, ProvisionResult};
use crate::presets;
use crate::software;
use crate::wizard;

type Downloader<'a> = dyn FnMut(&ProvisionRequest, &Path, &AtomicBool, &mut dyn FnMut(f32, &str)) -> Result<(), String>
    + 'a;

struct FolderGuard {
    dir: PathBuf,
    existed: bool,
    committed: bool,
}

impl FolderGuard {
    fn new(dir: PathBuf, existed: bool) -> Self {
        Self {
            dir,
            existed,
            committed: false,
        }
    }
}

impl Drop for FolderGuard {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        if self.existed {
            for name in [
                "server.jar",
                "server.jar.download",
                "pumpkin.exe",
                "pumpkin",
                "pumpkin.toml",
                "eula.txt",
                "server.properties",
            ] {
                let _ = fs::remove_file(self.dir.join(name));
            }
        } else {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// True for software this node can download directly without a loader
/// installer or a local build tool.
pub fn supported_software(flavor: ServerFlavor) -> bool {
    matches!(
        flavor,
        ServerFlavor::Vanilla
            | ServerFlavor::Paper
            | ServerFlavor::Folia
            | ServerFlavor::Purpur
            | ServerFlavor::Pufferfish
            | ServerFlavor::Leaf
            | ServerFlavor::Velocity
            | ServerFlavor::Fabric
            | ServerFlavor::Quilt
            | ServerFlavor::Forge
            | ServerFlavor::NeoForge
            | ServerFlavor::SpongeVanilla
            | ServerFlavor::Pumpkin
    )
}

/// Creates a server folder and downloads its jar on the node. Progress is
/// reported from 0.0 to 1.0; cancellation stops the download and removes the
/// folder this attempt created.
pub fn provision(
    request: &ProvisionRequest,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<ProvisionResult, String> {
    provision_with(request, cancel, progress, &mut download_server)
}

fn provision_with(
    request: &ProvisionRequest,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
    downloader: &mut Downloader<'_>,
) -> Result<ProvisionResult, String> {
    if let Some(problem) = wizard::name_problem(&request.name) {
        return Err(problem);
    }
    if request.version.trim().is_empty() {
        return Err("Choose a Minecraft version.".to_string());
    }
    if !(1024..=65535).contains(&request.port) {
        return Err("Use a port between 1024 and 65535.".to_string());
    }
    if !(wizard::MIN_RAM_MB..=wizard::MAX_RAM_MB).contains(&request.memory_mb) {
        return Err(format!(
            "Use between {} and {} MB of memory.",
            wizard::MIN_RAM_MB,
            wizard::MAX_RAM_MB
        ));
    }
    if !supported_software(request.software) {
        return Err(format!(
            "{} is not supported for node provisioning yet. Choose one of the six server targets.",
            request.software.label()
        ));
    }
    if let Some(problem) = wizard::folder_problem(&request.dir, &[]) {
        return Err(problem);
    }
    if cancel.load(Ordering::SeqCst) {
        return Err("Server creation was cancelled; nothing was added.".to_string());
    }
    if request.software.needs_loader() {
        let sources = Sources::default();
        let mut catalog = |request: &ProvisionRequest| {
            loader::fetch_catalog(request.software, request.version.trim(), &sources)
                .map_err(|error| format!("{error:#}"))
        };
        let runner: InstallerRunner = Arc::new(loader::run_installer);
        let mut java = |request: &ProvisionRequest, progress: &mut dyn FnMut(f32, &str)| {
            ensure_loader_java(request, progress)
        };
        return provision_loader_with(
            request,
            cancel,
            progress,
            &mut catalog,
            &runner,
            &mut java,
            &sources,
        );
    }

    let existed = request.dir.exists();
    let mut guard = FolderGuard::new(request.dir.clone(), existed);
    progress(0.02, "Creating the server folder");
    fs::create_dir_all(&request.dir).map_err(|error| {
        format!(
            "could not create the server folder {}: {error}",
            request.dir.display()
        )
    })?;
    if cancel.load(Ordering::SeqCst) {
        return Err("Server creation was cancelled; nothing was added.".to_string());
    }

    progress(0.08, "Writing the server settings");
    let pumpkin = request.software == ServerFlavor::Pumpkin;
    let motd = if request.motd.trim().is_empty() {
        presets::suggested_motd(&request.name)
    } else {
        request.motd.trim().to_string()
    };
    if pumpkin {
        software::write_pumpkin_config(
            &request.dir,
            request.port,
            &motd,
            request.players.max(1),
            "world",
        )
        .map_err(|error| format!("could not write pumpkin.toml: {error:#}"))?;
    } else {
        if request.accept_eula {
            minecraft::accept_eula(&request.dir)
                .map_err(|error| format!("could not write eula.txt: {error:#}"))?;
        }
        presets::apply_identity(
            &request.dir,
            request.port,
            request.players.max(1),
            &motd,
            "world",
        )
        .map_err(|error| format!("could not write server.properties: {error:#}"))?;
    }
    if cancel.load(Ordering::SeqCst) {
        return Err("Server creation was cancelled; nothing was added.".to_string());
    }

    let jar_name = if pumpkin {
        software::pumpkin_binary_name()
    } else {
        "server.jar"
    };
    let jar = request.dir.join(jar_name);
    progress(
        0.15,
        if pumpkin {
            "Downloading the Pumpkin server binary"
        } else {
            "Downloading the server jar"
        },
    );
    downloader(request, &jar, cancel, &mut |fraction, note| {
        progress(0.15 + fraction.clamp(0.0, 1.0) * 0.8, note);
    })?;
    if cancel.load(Ordering::SeqCst) {
        return Err("Server creation was cancelled; nothing was added.".to_string());
    }
    if !jar.is_file() {
        return Err("the server jar download finished without a jar file".to_string());
    }

    progress(0.99, "Finishing server creation");
    guard.committed = true;
    progress(1.0, "Server folder ready");
    Ok(ProvisionResult {
        server_id: request.server_id.clone(),
        dir: request.dir.clone(),
        software: request.software,
        version: request.version.trim().to_string(),
        jar: jar_name.to_string(),
        port: request.port,
        memory_mb: request.memory_mb,
        launch_args: String::new(),
    })
}

/// Resolves Java for the Quilt/Forge/NeoForge installer. A matching managed
/// runtime is reused; otherwise the official Temurin JDK is downloaded into the
/// shared Java cache so one click on the node is enough.
fn ensure_loader_java(
    request: &ProvisionRequest,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<Option<String>, String> {
    if !request.software.needs_java_installer() {
        return Ok(None);
    }
    let game = request.version.trim();
    let flavor = request.software;
    let required = loader::loader_java_major(flavor, game);
    let available = crate::java_runtime::scan_available(&[]);
    if let Some(install) = available
        .into_iter()
        .filter(|install| {
            install
                .major()
                .map(|major| loader::loader_java_matches(flavor, game, major))
                .unwrap_or(false)
        })
        .min_by_key(|install| install.major().unwrap_or(u32::MAX))
    {
        return Ok(Some(install.path));
    }
    progress(
        0.02,
        &format!(
            "Downloading Java {required} for the {} installer",
            request.software.label()
        ),
    );
    let cancel = AtomicBool::new(false);
    let path = minecraft::install_java_from(
        required,
        "https://api.adoptium.net/v3",
        &cancel,
        &mut |fraction, note| progress(0.02 + fraction.clamp(0.0, 1.0) * 0.10, note),
    )
    .map_err(|error| {
        format!(
            "could not prepare Java {required} for the {} installer: {error:#}. Check your internet connection or firewall, then try again.",
            request.software.label()
        )
    })?;
    Ok(Some(path.to_string_lossy().into_owned()))
}

type JavaPreparer<'a> =
    dyn FnMut(&ProvisionRequest, &mut dyn FnMut(f32, &str)) -> Result<Option<String>, String> + 'a;

/// Creates a loader server from the official loader source. The prepared
/// loader folder is committed only after everything downloaded; settings are
/// written into the server folder and the launch jar/args are returned.
#[allow(clippy::too_many_arguments)]
fn provision_loader_with(
    request: &ProvisionRequest,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
    catalog: &mut dyn FnMut(&ProvisionRequest) -> Result<LoaderCatalog, String>,
    runner: &InstallerRunner,
    java: &mut JavaPreparer<'_>,
    sources: &Sources,
) -> Result<ProvisionResult, String> {
    if cancel.load(Ordering::SeqCst) {
        return Err("Server creation was cancelled; nothing was added.".to_string());
    }
    progress(
        0.04,
        &format!("Reading the latest {} build", request.software.label()),
    );
    let catalog = catalog(request)?;
    let Some(loader_version) = catalog.versions.first().cloned() else {
        return Err(loader::missing_build_detail(
            request.software,
            request.version.trim(),
        ));
    };
    if cancel.load(Ordering::SeqCst) {
        return Err("Server creation was cancelled; nothing was added.".to_string());
    }
    let java_path = if request.software.needs_java_installer() {
        let mut java_progress = |fraction: f32, note: &str| {
            progress(0.04 + fraction.clamp(0.0, 1.0) * 0.10, note);
        };
        java(request, &mut java_progress)?
    } else {
        None
    };
    if cancel.load(Ordering::SeqCst) {
        return Err("Server creation was cancelled; nothing was added.".to_string());
    }
    let existed = request.dir.exists();
    let mut guard = FolderGuard::new(request.dir.clone(), existed);
    let mut config = ServerConfig::new(&request.name, request.dir.clone());
    config.id = request.server_id.clone();
    config.version = request.version.trim().to_string();
    config.software = request.software.software().to_string();
    config.memory_max_mb = request.memory_mb;
    config.memory_min_mb = (request.memory_mb / 2).max(512);
    let cancel_arc = Arc::new(AtomicBool::new(cancel.load(Ordering::SeqCst)));
    let plan = loader::create_plan(
        request.software,
        request.version.trim(),
        &loader_version.id,
        &catalog,
        sources,
        request.dir.clone(),
        config,
        java_path,
        cancel_arc,
    )
    .map_err(|error| format!("{error:#}"))?;
    let prepared = loader::prepare(&plan, runner, &mut |fraction, note| {
        progress(0.16 + fraction.clamp(0.0, 1.0) * 0.74, note);
    })
    .map_err(|error| format!("{error:#}"))?;
    if cancel.load(Ordering::SeqCst) {
        return Err("Server creation was cancelled; nothing was added.".to_string());
    }
    let prepared_config = prepared.prepared_config().clone();
    let committed = prepared.commit().map_err(|error| format!("{error:#}"))?;
    progress(0.93, "Writing the server settings");
    if request.accept_eula {
        minecraft::accept_eula(&request.dir)
            .map_err(|error| format!("could not write eula.txt: {error:#}"))?;
    }
    let motd = if request.motd.trim().is_empty() {
        presets::suggested_motd(&request.name)
    } else {
        request.motd.trim().to_string()
    };
    presets::apply_identity(
        &request.dir,
        request.port,
        request.players.max(1),
        &motd,
        "world",
    )
    .map_err(|error| format!("could not write server.properties: {error:#}"))?;
    guard.committed = true;
    progress(0.98, "Finishing server creation");
    progress(1.0, "Server folder ready");
    Ok(ProvisionResult {
        server_id: request.server_id.clone(),
        dir: request.dir.clone(),
        software: request.software,
        version: request.version.trim().to_string(),
        jar: committed.jar.clone(),
        port: request.port,
        memory_mb: request.memory_mb,
        launch_args: prepared_config.launch_args.clone(),
    })
}

fn download_server(
    request: &ProvisionRequest,
    jar: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<(), String> {
    if request.software == ServerFlavor::Pumpkin {
        let artifact = software::fetch_pumpkin_artifact(&software::Sources::default())
            .map_err(|error| format!("{error:#}"))?;
        software::download_pumpkin_binary(&artifact, jar, cancel, progress)
            .map_err(|error| format!("{error:#}"))
    } else if request.software == ServerFlavor::Vanilla {
        let versions = minecraft::fetch_versions().map_err(|error| format!("{error:#}"))?;
        let entry = versions
            .into_iter()
            .find(|entry| entry.id == request.version.trim())
            .ok_or_else(|| {
                format!(
                    "Minecraft {} is not in Mojang's version list",
                    request.version.trim()
                )
            })?;
        minecraft::download_server_to_cancellable(&entry, jar, Some(cancel), progress)
            .map_err(|error| format!("{error:#}"))
    } else {
        let artifact = software::fetch_artifact(
            request.software,
            request.version.trim(),
            &software::Sources::default(),
            false,
        )
        .map_err(|error| format!("{error:#}"))?;
        software::download_artifact(&artifact, jar, cancel, progress)
            .map_err(|error| format!("{error:#}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    static NEXT: AtomicUsize = AtomicUsize::new(1);

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-provision-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn sample_request(dir: PathBuf) -> ProvisionRequest {
        ProvisionRequest {
            server_id: "s1".to_string(),
            name: "Survival".to_string(),
            dir,
            software: ServerFlavor::Paper,
            version: "1.21.4".to_string(),
            port: 25570,
            memory_mb: 4096,
            players: 20,
            motd: "Hello".to_string(),
            accept_eula: true,
        }
    }

    #[test]
    fn provision_creates_folder_settings_and_jar_with_progress() {
        let root = scratch("ok");
        let dir = root.join("server");
        let request = sample_request(dir.clone());
        let cancel = AtomicBool::new(false);
        let mut stages = Vec::new();
        let mut downloader = |_request: &ProvisionRequest,
                              jar: &Path,
                              _cancel: &AtomicBool,
                              progress: &mut dyn FnMut(f32, &str)| {
            progress(0.5, "Downloading the server jar");
            fs::write(jar, b"jar bytes").map_err(|error| error.to_string())?;
            progress(1.0, "Downloaded");
            Ok(())
        };
        let result = provision_with(
            &request,
            &cancel,
            &mut |fraction, message| stages.push((fraction, message.to_string())),
            &mut downloader,
        )
        .unwrap();
        assert_eq!(result.server_id, "s1");
        assert_eq!(result.dir, dir);
        assert_eq!(result.jar, "server.jar");
        assert_eq!(fs::read(dir.join("server.jar")).unwrap(), b"jar bytes");
        assert!(fs::read_to_string(dir.join("eula.txt"))
            .unwrap()
            .contains("eula=true"));
        let properties = fs::read_to_string(dir.join("server.properties")).unwrap();
        assert!(properties.contains("server-port=25570"), "{properties}");
        assert!(properties.contains("motd=Hello"), "{properties}");
        assert!(stages
            .iter()
            .any(|(_, message)| message == "Downloading the server jar"));
        assert_eq!(stages.last().unwrap().0, 1.0);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn supported_software_lists_all_six_targets() {
        for flavor in [
            ServerFlavor::Vanilla,
            ServerFlavor::Paper,
            ServerFlavor::Fabric,
            ServerFlavor::Quilt,
            ServerFlavor::Forge,
            ServerFlavor::NeoForge,
            ServerFlavor::SpongeVanilla,
            ServerFlavor::Pumpkin,
        ] {
            assert!(supported_software(flavor), "{flavor:?} must be supported");
        }
        assert!(!supported_software(ServerFlavor::BungeeCord));
    }

    #[test]
    fn provision_refuses_bad_inputs_and_cleans_up_after_a_failed_download() {
        let root = scratch("bad");
        let cancel = AtomicBool::new(false);
        let mut noop = |_request: &ProvisionRequest,
                        _jar: &Path,
                        _cancel: &AtomicBool,
                        _progress: &mut dyn FnMut(f32, &str)| Ok(());
        let mut bad = sample_request(root.join("bad"));
        bad.software = ServerFlavor::BungeeCord;
        assert!(provision_with(&bad, &cancel, &mut |_, _| {}, &mut noop)
            .unwrap_err()
            .contains("not supported"));
        let mut relative = sample_request(PathBuf::from("relative/server"));
        relative.software = ServerFlavor::Paper;
        assert!(provision_with(&relative, &cancel, &mut |_, _| {}, &mut noop).is_err());

        let dir = root.join("failed");
        let request = sample_request(dir.clone());
        let mut failing =
            |_request: &ProvisionRequest,
             _jar: &Path,
             _cancel: &AtomicBool,
             _progress: &mut dyn FnMut(f32, &str)| { Err("network down".to_string()) };
        let error = provision_with(&request, &cancel, &mut |_, _| {}, &mut failing).unwrap_err();
        assert!(error.contains("network down"), "{error}");
        assert!(!dir.exists(), "a failed creation removes its new folder");

        // An existing empty folder is kept, but the files this attempt wrote
        // are removed.
        let existing = root.join("existing");
        fs::create_dir_all(&existing).unwrap();
        let request = sample_request(existing.clone());
        let error = provision_with(&request, &cancel, &mut |_, _| {}, &mut failing).unwrap_err();
        assert!(error.contains("network down"), "{error}");
        assert!(existing.is_dir());
        assert!(!existing.join("server.properties").exists());
        assert!(!existing.join("eula.txt").exists());
        let _ = fs::remove_dir_all(root);
    }
}
