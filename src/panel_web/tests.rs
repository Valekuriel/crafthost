use super::*;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::thread::JoinHandle;

use base64::Engine as _;
use flate2::write::GzEncoder;
use flate2::Compression;

use crate::audit;
use crate::backup::RestoreOutcome;
use crate::files;
use crate::minecraft::JavaInstall;
use crate::model::{AppConfig, ServerConfig};
use crate::node::{
    BackupRestoreRequest, ConsoleLine, FileChunk, NodeReply, NodeRequest, NodeStats,
    ProvisionRequest, ProvisionResult, StartRequest,
};
use crate::panel_service::{FsPanelStore, LocalNodes, MemoryPanelStore};
use crate::runtime::{LogKind, Status, StopOutcome};
use crate::users::{hash_password, Role, ServerShare, ShareLevel, UserAccount};

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-web-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

type StartGate = Arc<(Mutex<bool>, std::sync::Condvar)>;

struct FakeNode {
    status: Mutex<Status>,
    started: Mutex<Vec<StartRequest>>,
    stops: Mutex<u32>,
    kills: Mutex<u32>,
    commands: Mutex<Vec<String>>,
    provisioned: Mutex<Vec<ProvisionRequest>>,
    migrations: Mutex<Vec<crate::node::MigrateRequest>>,
    no_java: AtomicBool,
    start_gate: Mutex<Option<StartGate>>,
    start_entered: AtomicBool,
    refused: Mutex<Vec<crate::runtime::RefusedJoin>>,
}

impl FakeNode {
    fn new() -> Self {
        Self {
            status: Mutex::new(Status::Stopped),
            started: Mutex::new(Vec::new()),
            stops: Mutex::new(0),
            kills: Mutex::new(0),
            commands: Mutex::new(Vec::new()),
            provisioned: Mutex::new(Vec::new()),
            migrations: Mutex::new(Vec::new()),
            no_java: AtomicBool::new(false),
            start_gate: Mutex::new(None),
            start_entered: AtomicBool::new(false),
            refused: Mutex::new(Vec::new()),
        }
    }

    fn set_refused(&self, refused: Vec<crate::runtime::RefusedJoin>) {
        *self
            .refused
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = refused;
    }

    fn hold_start(&self) -> StartGate {
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        *self
            .start_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(Arc::clone(&gate));
        self.start_entered
            .store(false, std::sync::atomic::Ordering::SeqCst);
        gate
    }

    fn wait_start_entered(&self) {
        for _ in 0..400 {
            if self.start_entered.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("the start request did not reach the node");
    }

    fn commands(&self) -> Vec<String> {
        self.commands
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn kill_count(&self) -> u32 {
        *self.kills.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn provisioned_requests(&self) -> Vec<ProvisionRequest> {
        self.provisioned
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn migrated_requests(&self) -> Vec<crate::node::MigrateRequest> {
        self.migrations
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn set_no_java(&self, value: bool) {
        self.no_java
            .store(value, std::sync::atomic::Ordering::SeqCst);
    }

    fn status_value(&self) -> Status {
        *self
            .status
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn start_count(&self) -> usize {
        self.started
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .len()
    }
}

impl Node for FakeNode {
    fn restore_backup_with_progress(
        &self,
        request: BackupRestoreRequest,
        progress: &mut dyn FnMut(f32, &str),
    ) -> Result<RestoreOutcome, String> {
        progress(0.05, "Saving the current world");
        match self.execute(NodeRequest::RestoreBackup(request))? {
            NodeReply::Restored(outcome) => {
                progress(1.0, "Restore finished");
                Ok(outcome)
            }
            _ => Err("unexpected restore reply".to_string()),
        }
    }

    fn provision(
        &self,
        request: ProvisionRequest,
        _cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32, &str),
    ) -> Result<ProvisionResult, String> {
        progress(0.2, "Creating the server folder");
        progress(0.6, "Downloading the server jar");
        match self.execute(NodeRequest::Provision(request))? {
            NodeReply::Provisioned(result) => {
                progress(1.0, "Server folder ready");
                Ok(result)
            }
            _ => Err("unexpected provisioning reply".to_string()),
        }
    }

    fn execute(&self, request: NodeRequest) -> Result<NodeReply, String> {
        match request {
            NodeRequest::Health => Ok(NodeReply::Health(crate::node::NodeHealthInfo {
                agent_version: crate::version::VERSION.to_string(),
                protocol_version: crate::node::PROTOCOL_VERSION,
            })),
            NodeRequest::Status { .. } => Ok(NodeReply::Status(self.status_value())),
            NodeRequest::Start(request) => {
                let gate = self
                    .start_gate
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .take();
                if let Some(gate) = gate {
                    self.start_entered
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    let (lock, wake) = &*gate;
                    let mut released = lock.lock().unwrap_or_else(|error| error.into_inner());
                    while !*released {
                        released = wake
                            .wait(released)
                            .unwrap_or_else(|error| error.into_inner());
                    }
                }
                self.started
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(request);
                *self
                    .status
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = Status::Running;
                Ok(NodeReply::Unit)
            }
            NodeRequest::Kill { .. } => {
                let mut status = self
                    .status
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if status.is_active() {
                    *status = Status::Stopped;
                    *self.kills.lock().unwrap_or_else(|error| error.into_inner()) += 1;
                }
                Ok(NodeReply::Unit)
            }
            NodeRequest::Command { command, .. } => {
                let running = *self
                    .status
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    == Status::Running;
                if running {
                    self.commands
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .push(command);
                }
                Ok(NodeReply::Delivered(running))
            }
            NodeRequest::CommandAndWait { command, .. } => {
                let running = *self
                    .status
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    == Status::Running;
                if running {
                    self.commands
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .push(command);
                }
                Ok(NodeReply::Confirmed(running.then_some(true)))
            }
            NodeRequest::Players { .. } => {
                let running = *self
                    .status
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    == Status::Running;
                let players = if running {
                    vec![crate::runtime::Player {
                        name: "Alex".to_string(),
                        joined: "2026-01-01 12:00:00".to_string(),
                    }]
                } else {
                    Vec::new()
                };
                let online_count = if running { Some(1) } else { Some(0) };
                let refused = if running {
                    self.refused
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .clone()
                } else {
                    Vec::new()
                };
                Ok(NodeReply::Players {
                    players,
                    online_count,
                    refused,
                })
            }
            NodeRequest::Stop { .. } => {
                let mut status = self
                    .status
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if status.is_active() {
                    *status = Status::Stopped;
                    *self.stops.lock().unwrap_or_else(|error| error.into_inner()) += 1;
                    Ok(NodeReply::Stopped(StopOutcome::Sent))
                } else {
                    Ok(NodeReply::Stopped(StopOutcome::NotRunning))
                }
            }
            NodeRequest::Console { .. } => Ok(NodeReply::Console {
                lines: vec![ConsoleLine {
                    seq: 1,
                    kind: LogKind::System,
                    text: "Server ready".to_string(),
                }],
                cursor: 1,
                reset: false,
            }),
            NodeRequest::ListFiles { root, relative } => {
                files::list_directory(&root, &relative).map(NodeReply::Files)
            }
            NodeRequest::ReadFile { root, relative } => {
                files::read_text(&root, &relative).map(NodeReply::Text)
            }
            NodeRequest::WriteFile {
                root,
                relative,
                original,
                text,
            } => files::write_text_checked(&root, &relative, &original, &text)
                .map(|_| NodeReply::Unit),
            NodeRequest::WriteProperties { dir, properties } => properties
                .save(&dir)
                .map(|_| NodeReply::Unit)
                .map_err(|error| format!("{error:#}")),
            NodeRequest::CreateFolder {
                root,
                relative,
                name,
            } => files::create_directory(&root, &relative, &name).map(NodeReply::Path),
            NodeRequest::RenameEntry {
                root,
                relative,
                new_name,
            } => files::rename_entry(&root, &relative, &new_name).map(NodeReply::Path),
            NodeRequest::DeleteFile { root, relative } => {
                files::delete_entry(&root, &relative).map(|_| NodeReply::Unit)
            }
            NodeRequest::ExtractZip {
                root,
                relative,
                destination,
            } => files::extract_zip(&root, &relative, &destination).map(NodeReply::Extracted),
            NodeRequest::InstallFile(request) => {
                let plan = crate::files::InstallPlan {
                    root: request.root,
                    source: request.source,
                    relative: request.relative,
                    destination_kind: request.destination,
                    overwrite: request.overwrite,
                };
                crate::files::copy_install(&plan, &mut |_, _| {})
                    .map_err(|error| error.to_string())?;
                Ok(NodeReply::Unit)
            }
            NodeRequest::ListBackups { server_dir } => {
                Ok(NodeReply::Backups(crate::backup::list(&server_dir)))
            }
            NodeRequest::CreateBackup(request) => crate::backup::create(
                &request.server_dir,
                &request.context,
                &request.level,
                request.world_only,
                request.reason,
            )
            .map(NodeReply::BackupCreated)
            .map_err(|error| format!("{error:#}")),
            NodeRequest::DeleteBackup { path } => crate::backup::delete(&path)
                .map(|_| NodeReply::Unit)
                .map_err(|error| format!("{error:#}")),
            NodeRequest::FileDownload {
                root,
                relative,
                offset,
                max_bytes,
            } => {
                let (data, total, eof) = files::read_chunk(&root, &relative, offset, max_bytes)?;
                Ok(NodeReply::FileChunk(FileChunk {
                    offset,
                    total,
                    data: base64::engine::general_purpose::STANDARD.encode(data),
                    eof,
                }))
            }
            NodeRequest::FileUpload(request) => {
                let data = base64::engine::general_purpose::STANDARD
                    .decode(request.data.as_bytes())
                    .map_err(|_| "The upload chunk is not valid base64.".to_string())?;
                let size = files::write_chunk(
                    &request.root,
                    &request.relative,
                    &request.upload_id,
                    request.offset,
                    &data,
                    request.total,
                    request.last,
                )?;
                Ok(NodeReply::FileWritten(size))
            }
            NodeRequest::RestoreBackup(request) => crate::backup::restore_with_snapshot(
                &request.server_dir,
                &request.archive,
                &request.context,
                &request.level,
                &mut |_, _| {},
            )
            .map(NodeReply::Restored)
            .map_err(|error| format!("{error:#}")),
            NodeRequest::PruneBackups(request) => Ok(NodeReply::PruneOutcome(
                crate::backup::apply_retention_logged(
                    &request.server_dir,
                    request.retention,
                    request.now,
                ),
            )),
            NodeRequest::NodeStats => Ok(NodeReply::Stats(NodeStats {
                cpu_percent: Some(12.5),
                memory_used_bytes: Some(2 * 1024 * 1024 * 1024),
                memory_total_bytes: Some(8 * 1024 * 1024 * 1024),
                disk_free_bytes: Some(100 * 1024 * 1024 * 1024),
                disk_total_bytes: Some(200 * 1024 * 1024 * 1024),
                cpu_cores: Some(8),
            })),
            NodeRequest::ServerUsage { .. } => {
                Ok(NodeReply::ServerUsage(crate::node::ServerUsageInfo {
                    ram_bytes: self.status_value().is_active().then_some(900 * 1024 * 1024),
                    disk_bytes: Some(120 * 1024 * 1024),
                    ..Default::default()
                }))
            }
            NodeRequest::Provision(request) => {
                fs::create_dir_all(&request.dir).map_err(|error| error.to_string())?;
                fs::write(request.dir.join("server.jar"), b"jar").map_err(|e| e.to_string())?;
                let launch_args = if matches!(
                    request.software,
                    crate::loader::ServerFlavor::Forge | crate::loader::ServerFlavor::NeoForge
                ) {
                    "libraries/args.txt".to_string()
                } else {
                    String::new()
                };
                let jar = if request.software.needs_loader() {
                    format!("{}-launch.jar", request.software.label().to_lowercase())
                } else {
                    "server.jar".to_string()
                };
                self.provisioned
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(request.clone());
                Ok(NodeReply::Provisioned(ProvisionResult {
                    server_id: request.server_id,
                    dir: request.dir,
                    software: request.software,
                    version: request.version,
                    jar,
                    port: request.port,
                    memory_mb: request.memory_mb,
                    launch_args,
                }))
            }
            NodeRequest::MigrateServer(request) => {
                let backup = request.dir.join("backups/pre-migration-web.zip");
                if let Some(parent) = backup.parent() {
                    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
                }
                fs::write(&backup, b"backup").map_err(|error| error.to_string())?;
                self.migrations
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(request.clone());
                let content = vec![
                    crate::migration::ContentOutcome {
                        file: "ExamplePlugin.jar".to_string(),
                        project: "Example Plugin".to_string(),
                        action: crate::migration::ContentAction::Moved,
                        reason: "A matching mod build was found on Modrinth. The old file is kept at plugins-disabled/ExamplePlugin.jar.".to_string(),
                        new_file: Some("mods/ExamplePlugin-fabric.jar".to_string()),
                    },
                    crate::migration::ContentOutcome {
                        file: "KeptMod.jar".to_string(),
                        project: "Kept Mod".to_string(),
                        action: crate::migration::ContentAction::Kept,
                        reason: "Same mod family and Minecraft version.".to_string(),
                        new_file: None,
                    },
                    crate::migration::ContentOutcome {
                        file: "OldPlugin.jar".to_string(),
                        project: "Old Plugin".to_string(),
                        action: crate::migration::ContentAction::Disabled,
                        reason: "No Fabric build was found; the old file was disabled.".to_string(),
                        new_file: Some("plugins-disabled/OldPlugin.jar".to_string()),
                    },
                    crate::migration::ContentOutcome {
                        file: "Broken.jar".to_string(),
                        project: "Broken".to_string(),
                        action: crate::migration::ContentAction::Skipped,
                        reason: "The download failed; the old file was disabled at mods-disabled/Broken.jar.".to_string(),
                        new_file: None,
                    },
                ];
                let updated_record = crate::content_install::InstallRecord {
                    project_id: "proj".to_string(),
                    slug: "example-plugin".to_string(),
                    title: "Example Plugin".to_string(),
                    version_id: "v2".to_string(),
                    version_number: "2.0".to_string(),
                    game_version: request.target_version.id.clone(),
                    loader: request.software.target_loader().to_string(),
                    kind: crate::content_install::InstallContentKind::Mods,
                    file_name: "ExamplePlugin-fabric.jar".to_string(),
                    installed_at_unix: 1,
                    required_dependencies: Vec::new(),
                };
                let report = crate::migration::Report {
                    source_version: request.source_version.clone(),
                    target_version: request.target_version.id.clone(),
                    software: request.software,
                    source_software: request.source_software,
                    backup,
                    previous_jar: Some(
                        request
                            .dir
                            .join(format!("server.jar.previous-{}", request.source_version)),
                    ),
                    assets: crate::migration::Assets {
                        worlds: vec!["world".to_string()],
                        players: 1,
                        plugins: 2,
                        mods: 1,
                        resource_packs: 0,
                        config_files: 1,
                    },
                    target_jar: if request.software.flavor().needs_loader() {
                        "fabric-server-launch.jar".to_string()
                    } else {
                        "server.jar".to_string()
                    },
                    target_launch_args: String::new(),
                    loader_build: request
                        .software
                        .flavor()
                        .needs_loader()
                        .then(|| "0.20.1".to_string()),
                    world_version: Some("1.21.4".to_string()),
                    downgrade_warning: None,
                    content,
                    notes: vec!["The safety backup was written before any change.".to_string()],
                    completed_at_unix: 1,
                    updated_records: vec![updated_record],
                };
                Ok(NodeReply::Migrated(Box::new(report)))
            }
            NodeRequest::CrashExplanation { server_dir } => {
                Ok(NodeReply::Crash(crate::crash::explain(&server_dir)))
            }
            NodeRequest::ScanJava { .. } => Ok(NodeReply::JavaInstalls(
                if self.no_java.load(std::sync::atomic::Ordering::SeqCst) {
                    Vec::new()
                } else {
                    vec![JavaInstall {
                        path: "java".to_string(),
                        version: Some("21.0.1".to_string()),
                    }]
                },
            )),
            NodeRequest::ServerJavaRuntime { .. } => Ok(NodeReply::JavaRuntime(None)),
            _ => Err("unexpected node request in web panel test".to_string()),
        }
    }
}

struct Fixture {
    root: Scratch,
    web: Arc<PanelWeb>,
    store: Arc<MemoryPanelStore>,
    node: Arc<FakeNode>,
    server_dir: PathBuf,
}

fn test_data(server_dir: &Path) -> PanelData {
    let hash = hash_password("secret-pass").unwrap();
    let owner = UserAccount {
        id: "u-owner".to_string(),
        username: "owner".to_string(),
        role: Role::Owner,
        password_hash: hash.clone(),
        created_at: 1,
        disabled: false,
        totp_secret: String::new(),
        must_change_password: false,
        recovery_code_hashes: Vec::new(),
    };
    let viewer = UserAccount {
        id: "u-viewer".to_string(),
        username: "viewer".to_string(),
        role: Role::User,
        password_hash: hash.clone(),
        created_at: 1,
        disabled: false,
        totp_secret: String::new(),
        must_change_password: false,
        recovery_code_hashes: Vec::new(),
    };
    let outsider = UserAccount {
        id: "u-outsider".to_string(),
        username: "outsider".to_string(),
        role: Role::User,
        password_hash: hash,
        created_at: 1,
        disabled: false,
        totp_secret: String::new(),
        must_change_password: false,
        recovery_code_hashes: Vec::new(),
    };
    let mut server = ServerConfig::new("Survival", server_dir.to_path_buf());
    server.id = "s1".to_string();
    server.owner = owner.id.clone();
    server.version = "1.21.4".to_string();
    server.software = "Paper".to_string();
    PanelData {
        users: vec![owner, viewer, outsider],
        config: AppConfig {
            servers: vec![server],
            shares: vec![ServerShare {
                server_id: "s1".to_string(),
                user_id: "u-viewer".to_string(),
                access: ShareLevel::View,
            }],
            ..Default::default()
        },
        // Existing desktop and CLI sessions must stay untouched by web sign-in.
        session: Some("u-owner".to_string()),
        cli_session: Some("u-viewer".to_string()),
        ..Default::default()
    }
}

fn fixture(name: &str) -> Fixture {
    fixture_at(name, None)
}

fn fixture_with_feedback(name: &str, endpoint: &str) -> Fixture {
    fixture_at(name, Some(endpoint))
}

fn fixture_with_modrinth(name: &str, base: &str) -> Fixture {
    fixture_options(name, None, Some(base), None)
}

fn fixture_with_update(name: &str, manifest_url: &str) -> Fixture {
    fixture_options(name, None, None, Some(manifest_url))
}

fn test_versions() -> Vec<crate::minecraft::VersionEntry> {
    vec![
        crate::minecraft::VersionEntry {
            id: "1.21.4".to_string(),
            kind: "release".to_string(),
            url: String::new(),
        },
        crate::minecraft::VersionEntry {
            id: "1.21.5".to_string(),
            kind: "snapshot".to_string(),
            url: String::new(),
        },
        crate::minecraft::VersionEntry {
            id: "1.20.1".to_string(),
            kind: "release".to_string(),
            url: String::new(),
        },
    ]
}

fn fixture_at(name: &str, feedback_endpoint: Option<&str>) -> Fixture {
    fixture_options(name, feedback_endpoint, None, None)
}

fn fixture_options(
    name: &str,
    feedback_endpoint: Option<&str>,
    modrinth_base: Option<&str>,
    update_manifest: Option<&str>,
) -> Fixture {
    // Panel colour assertions use a spring date with no automatic theme;
    // seasonal tests set their own fixed date.
    crate::theme::set_theme_date_override(Some(
        chrono::NaiveDate::from_ymd_opt(2026, 3, 15).unwrap(),
    ));
    let root = Scratch::new(name);
    let server_dir = root.path().join("server");
    fs::create_dir_all(server_dir.join("world")).unwrap();
    fs::write(server_dir.join("world").join("level.dat"), b"world").unwrap();
    fs::write(
        server_dir.join("server.properties"),
        "server-port=25570\nlevel-name=world\n",
    )
    .unwrap();
    fs::create_dir_all(server_dir.join("plugins")).unwrap();
    fs::write(
        server_dir.join("plugins").join("config.yml"),
        "motd: Hello\n",
    )
    .unwrap();
    fs::write(root.path().join("secret.txt"), "top secret").unwrap();
    let data = test_data(&server_dir);
    let store = Arc::new(MemoryPanelStore::new(data));
    let node = Arc::new(FakeNode::new());
    let mut web = PanelWeb::new(store.clone(), Arc::new(LocalNodes::new(node.clone())));
    if let Some(endpoint) = feedback_endpoint {
        web = web.with_feedback_endpoint(endpoint);
    }
    if let Some(base) = modrinth_base {
        web = web.with_modrinth_base(base);
    }
    if let Some(url) = update_manifest {
        web = web.with_update_manifest(url);
    }
    web = web.with_switch_versions(test_versions());
    // Offline face lookup: every valid name gets the same 8x8 face.
    web = web.with_face_fetcher(Arc::new(|name| {
        Ok(crate::player_skin::FetchedFace {
            uuid: "11111111-1111-1111-1111-111111111111".to_string(),
            name: name.to_string(),
            face: crate::player_skin::Face::solid([200, 60, 60, 255]),
        })
    }));
    web = web.with_data_dir(root.path().to_path_buf());
    let web = Arc::new(web);
    Fixture {
        root,
        web,
        store,
        node,
        server_dir,
    }
}

struct FeedbackStub {
    endpoint: String,
    origin: String,
    requests: Arc<Mutex<Vec<String>>>,
    handle: Option<JoinHandle<()>>,
}

impl FeedbackStub {
    fn replies(replies: Vec<(u16, &'static str)>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&requests);
        let handle = std::thread::spawn(move || {
            for (status, body) in replies {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                loop {
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                    let Some(head_end) =
                        request.windows(4).position(|window| window == b"\r\n\r\n")
                    else {
                        continue;
                    };
                    let header = String::from_utf8_lossy(&request[..head_end + 4]);
                    let length = header
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|value| value.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if request.len() >= head_end + 4 + length {
                        break;
                    }
                }
                captured
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(String::from_utf8_lossy(&request).to_string());
                let response = format!(
                    "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        Self {
            endpoint: format!("http://127.0.0.1:{port}/api/feedback"),
            origin: format!("http://127.0.0.1:{port}"),
            requests,
            handle: Some(handle),
        }
    }

    fn finish(mut self) -> Vec<String> {
        if let Some(handle) = self.handle.take() {
            handle.join().unwrap();
        }
        self.requests
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

fn stub_header(request: &str, name: &str) -> Option<String> {
    let head = request.split("\r\n\r\n").next().unwrap_or_default();
    head.lines().skip(1).find_map(|line| {
        let (key, value) = line.split_once(':')?;
        if key.eq_ignore_ascii_case(name) {
            Some(value.trim().to_string())
        } else {
            None
        }
    })
}

fn stub_body(request: &str) -> &str {
    request.split("\r\n\r\n").nth(1).unwrap_or_default()
}

struct Session {
    cookie: String,
    csrf: String,
    token: String,
}

fn login_post(username: &str, password: &str) -> HttpRequest {
    HttpRequest::new("POST", "/api/login")
        .with_remote_ip(IpAddr::V4(Ipv4Addr::LOCALHOST))
        .with_json(&json!({ "username": username, "password": password }))
}

fn login_at(web: &PanelWeb, username: &str, now: i64) -> Session {
    login_with_password(web, username, "secret-pass", now)
}

fn login_with_password(web: &PanelWeb, username: &str, password: &str, now: i64) -> Session {
    let response = web.handle_at(&login_post(username, password), now);
    assert_eq!(response.status, 200, "{}", response.body_text());
    let body = response.json_value().unwrap();
    let csrf = body["csrf_token"].as_str().unwrap().to_string();
    let set_cookie = response.header("Set-Cookie").unwrap();
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("Secure"));
    assert!(set_cookie.contains("SameSite=Strict"));
    assert!(set_cookie.contains("Path=/"));
    let cookie = set_cookie.split(';').next().unwrap().to_string();
    let token = cookie
        .strip_prefix("crafthost_panel_session=")
        .unwrap()
        .to_string();
    Session {
        cookie,
        csrf,
        token,
    }
}

fn get(path: &str, session: &Session) -> HttpRequest {
    HttpRequest::new("GET", path).with_header("cookie", &session.cookie)
}

fn post(path: &str, session: &Session, body: Value) -> HttpRequest {
    HttpRequest::new("POST", path)
        .with_header("cookie", &session.cookie)
        .with_header("x-csrf-token", &session.csrf)
        .with_remote_ip(IpAddr::V4(Ipv4Addr::LOCALHOST))
        .with_json(&body)
}

fn audit_actions(web: &PanelWeb) -> Vec<String> {
    web.store()
        .load()
        .unwrap()
        .audit
        .into_iter()
        .map(|entry| entry.action)
        .collect()
}

#[test]
fn winter_theme_replaces_the_amber_accent_in_the_panel_stylesheets() {
    let fx = fixture("winter-css");
    crate::theme::set_theme_date_override(Some(
        chrono::NaiveDate::from_ymd_opt(2026, 12, 24).unwrap(),
    ));
    let css = fx.web.handle(&HttpRequest::new("GET", "/assets/panel.css"));
    let text = css.body_text();
    assert_eq!(css.status, 200);
    assert!(text.contains("--accent: #9fc7e8"), "{text:.200}");
    assert!(text.contains("--strong: #e8f2fb"));
    assert!(
        !text.contains("#d9a441"),
        "amber must not reach the browser in winter"
    );
    assert!(!text.contains("217, 164, 65"));
    assert!(text.contains("@keyframes winter-snow"));
    let access = fx.web.handle(&HttpRequest::new("GET", "/access.css"));
    let access_text = access.body_text();
    assert!(access_text.contains("--accent: #9fc7e8"));
    assert!(!access_text.contains("#d9a441"));
    crate::theme::set_theme_date_override(None);
}

#[test]
fn automatic_themes_switch_save_the_users_choice_and_return_after_the_period() {
    let fx = fixture("automatic-themes");
    let owner = login_at(&fx.web, "owner", 6_300);
    crate::theme::set_theme_date_override(Some(
        chrono::NaiveDate::from_ymd_opt(2026, 6, 15).unwrap(),
    ));
    let pride = fx.web.handle_at(&get("/api/appearance", &owner), 6_301);
    assert_eq!(pride.status, 200, "{}", pride.body_text());
    let pride_body = pride.json_value().unwrap();
    assert_eq!(pride_body["effective"], "pride");
    assert_eq!(pride_body["configured"], "amber");
    assert_eq!(pride_body["forced"], false);
    assert_eq!(pride_body["active"]["label"], "Pride Month");
    let css = fx.web.handle(&get("/assets/panel.css", &owner));
    assert!(
        css.body_text().contains("--accent: #f48fc6"),
        "{}",
        css.body_text()
    );

    let classic = fx.web.handle_at(
        &post("/api/appearance", &owner, json!({"scheme": "classic"})),
        6_302,
    );
    assert_eq!(classic.status, 200, "{}", classic.body_text());
    let classic_body = classic.json_value().unwrap();
    assert_eq!(classic_body["effective"], "classic");
    assert_eq!(classic_body["configured"], "classic");
    assert_eq!(classic_body["disabled"]["id"], "pride");
    assert_eq!(
        fx.store.snapshot().config.color_scheme,
        crate::theme::ColorScheme::Classic
    );
    assert_eq!(
        fx.store.snapshot().config.disabled_auto_themes,
        vec![crate::theme::ColorScheme::Pride]
    );
    let classic_css = fx.web.handle(&get("/assets/panel.css", &owner));
    assert!(classic_css.body_text().contains("--accent: #68c45c"));
    assert!(!classic_css.body_text().contains("#f48fc6"));

    let again = fx.web.handle_at(
        &post("/api/appearance", &owner, json!({"automatic": true})),
        6_303,
    );
    assert_eq!(again.status, 200, "{}", again.body_text());
    assert_eq!(again.json_value().unwrap()["effective"], "pride");
    assert!(fx.store.snapshot().config.disabled_auto_themes.is_empty());

    crate::theme::set_theme_date_override(Some(
        chrono::NaiveDate::from_ymd_opt(2026, 7, 1).unwrap(),
    ));
    let after = fx.web.handle_at(&get("/api/appearance", &owner), 6_304);
    let after_body = after.json_value().unwrap();
    assert_eq!(after_body["effective"], "classic");
    assert_eq!(after_body["configured"], "classic");
    assert!(after_body["active"].is_null());
    let after_css = fx.web.handle(&get("/assets/panel.css", &owner));
    assert!(after_css.body_text().contains("--accent: #68c45c"));

    crate::theme::set_theme_date_override(Some(
        chrono::NaiveDate::from_ymd_opt(2026, 10, 31).unwrap(),
    ));
    let halloween = fx.web.handle_at(&get("/api/appearance", &owner), 6_305);
    assert_eq!(halloween.json_value().unwrap()["effective"], "halloween");
    let halloween_css = fx.web.handle(&get("/assets/panel.css", &owner));
    assert!(halloween_css.body_text().contains("--accent: #ff9e42"));
    assert!(!halloween_css.body_text().contains("@keyframes winter-snow"));
    crate::theme::set_theme_date_override(None);
}

#[test]
fn automatic_theme_master_switch_and_individual_switches_persist() {
    let fx = fixture("auto-theme-switches");
    let owner = login_at(&fx.web, "owner", 6_500);
    crate::theme::set_theme_date_override(Some(
        chrono::NaiveDate::from_ymd_opt(2026, 6, 15).unwrap(),
    ));
    let before = fx.web.handle_at(&get("/api/appearance", &owner), 6_501);
    let before_body = before.json_value().unwrap();
    assert_eq!(before_body["auto_themes"], true);
    assert_eq!(before_body["effective"], "pride");
    let themes = before_body["themes"].as_array().unwrap();
    assert!(themes
        .iter()
        .any(|theme| theme["id"] == "pride" && theme["enabled"] == true));
    assert!(themes.iter().any(|theme| theme["id"] == "easter"));
    assert!(themes.iter().any(|theme| theme["id"] == "valentine"));
    assert!(themes.iter().all(|theme| theme["id"] != "winter"));

    // Switching one optional theme off keeps it off across requests.
    let easter_off = fx.web.handle_at(
        &post(
            "/api/appearance",
            &owner,
            json!({"theme": {"id": "easter", "enabled": false}}),
        ),
        6_502,
    );
    assert_eq!(easter_off.status, 200, "{}", easter_off.body_text());
    let body = easter_off.json_value().unwrap();
    assert!(body["themes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|theme| theme["id"] == "easter" && theme["enabled"] == false));
    assert_eq!(body["effective"], "pride");
    assert_eq!(
        fx.store.snapshot().config.disabled_auto_themes,
        vec![crate::theme::ColorScheme::Easter]
    );

    // Master switch off: no optional theme shows, and the choice is saved.
    let master_off = fx.web.handle_at(
        &post("/api/appearance", &owner, json!({"auto_themes": false})),
        6_503,
    );
    assert_eq!(master_off.status, 200, "{}", master_off.body_text());
    let off_body = master_off.json_value().unwrap();
    assert_eq!(off_body["auto_themes"], false);
    assert_eq!(off_body["effective"], "amber");
    assert!(off_body["active"].is_null());
    assert!(!fx.store.snapshot().config.auto_themes.0);
    let amber_css = fx.web.handle(&get("/assets/panel.css", &owner));
    assert!(amber_css.body_text().contains("--accent: #d9a441"));

    // Re-enabling the master switch brings the active theme back, but the
    // individually disabled theme stays off.
    let master_on = fx.web.handle_at(
        &post("/api/appearance", &owner, json!({"auto_themes": true})),
        6_504,
    );
    let on_body = master_on.json_value().unwrap();
    assert_eq!(on_body["auto_themes"], true);
    assert_eq!(on_body["effective"], "pride");
    assert_eq!(
        fx.store.snapshot().config.disabled_auto_themes,
        vec![crate::theme::ColorScheme::Easter]
    );

    // One option never combines two changes.
    let both = fx.web.handle_at(
        &post(
            "/api/appearance",
            &owner,
            json!({"scheme": "classic", "auto_themes": false}),
        ),
        6_505,
    );
    assert_eq!(both.status, 400, "{}", both.body_text());
    // Only real optional themes can be toggled.
    let forced = fx.web.handle_at(
        &post(
            "/api/appearance",
            &owner,
            json!({"theme": {"id": "winter", "enabled": false}}),
        ),
        6_506,
    );
    assert_eq!(forced.status, 400, "{}", forced.body_text());
    let bad = fx.web.handle_at(
        &post(
            "/api/appearance",
            &owner,
            json!({"theme": {"id": "amber", "enabled": false}}),
        ),
        6_507,
    );
    assert_eq!(bad.status, 400, "{}", bad.body_text());

    // Forced winter still wins with the master switch off.
    crate::theme::set_theme_date_override(Some(
        chrono::NaiveDate::from_ymd_opt(2026, 12, 24).unwrap(),
    ));
    let winter = fx.web.handle_at(&get("/api/appearance", &owner), 6_508);
    let winter_body = winter.json_value().unwrap();
    assert_eq!(winter_body["effective"], "winter");
    assert_eq!(winter_body["forced"], true);
    let winter_off = fx.web.handle_at(
        &post("/api/appearance", &owner, json!({"auto_themes": false})),
        6_509,
    );
    assert_eq!(winter_off.status, 409, "{}", winter_off.body_text());
    let winter_css = fx.web.handle(&get("/assets/panel.css", &owner));
    assert!(winter_css.body_text().contains("--accent: #9fc7e8"));
    crate::theme::set_theme_date_override(None);
}

#[test]
fn easter_and_valentine_themes_paint_the_panel_with_their_palettes() {
    let fx = fixture("easter-valentine-css");
    let owner = login_at(&fx.web, "owner", 6_600);
    crate::theme::set_theme_date_override(Some(
        chrono::NaiveDate::from_ymd_opt(2026, 4, 5).unwrap(),
    ));
    let easter = fx.web.handle_at(&get("/api/appearance", &owner), 6_601);
    assert_eq!(easter.json_value().unwrap()["effective"], "easter");
    let css = fx.web.handle(&get("/assets/panel.css", &owner));
    assert!(
        css.body_text().contains("--accent: #97d68d"),
        "{}",
        css.body_text()
    );
    assert!(!css.body_text().contains("#d9a441"));
    crate::theme::set_theme_date_override(Some(
        chrono::NaiveDate::from_ymd_opt(2026, 2, 14).unwrap(),
    ));
    let valentine = fx.web.handle_at(&get("/api/appearance", &owner), 6_602);
    assert_eq!(valentine.json_value().unwrap()["effective"], "valentine");
    let css = fx.web.handle(&get("/assets/panel.css", &owner));
    assert!(
        css.body_text().contains("--accent: #f4829c"),
        "{}",
        css.body_text()
    );
    let access = fx.web.handle(&get("/access.css", &owner));
    assert!(access.body_text().contains("--accent: #f4829c"));
    crate::theme::set_theme_date_override(None);
}

#[test]
fn forced_winter_theme_cannot_be_changed_through_the_panel_api() {
    let fx = fixture("forced-winter-api");
    let owner = login_at(&fx.web, "owner", 6_400);
    crate::theme::set_theme_date_override(Some(
        chrono::NaiveDate::from_ymd_opt(2026, 12, 24).unwrap(),
    ));
    let before = fx.web.handle_at(&get("/api/appearance", &owner), 6_401);
    let before_body = before.json_value().unwrap();
    assert_eq!(before_body["effective"], "winter");
    assert_eq!(before_body["forced"], true);
    assert_eq!(before_body["active"]["label"], "Winter");

    let scheme = fx.web.handle_at(
        &post("/api/appearance", &owner, json!({"scheme": "classic"})),
        6_402,
    );
    assert_eq!(scheme.status, 409, "{}", scheme.body_text());
    assert!(scheme.body_text().contains("cannot be turned off"));
    let auto = fx.web.handle_at(
        &post("/api/appearance", &owner, json!({"automatic": true})),
        6_403,
    );
    assert_eq!(auto.status, 409, "{}", auto.body_text());
    assert_eq!(
        fx.store.snapshot().config.color_scheme,
        crate::theme::ColorScheme::Amber
    );
    assert!(fx.store.snapshot().config.disabled_auto_themes.is_empty());
    let bad = fx.web.handle_at(
        &post("/api/appearance", &owner, json!({"scheme": "halloween"})),
        6_404,
    );
    assert_eq!(bad.status, 400, "{}", bad.body_text());
    let wrong_method = fx.web.handle_at(
        &HttpRequest::new("PUT", "/api/appearance").with_header("cookie", &owner.cookie),
        6_405,
    );
    assert_eq!(wrong_method.status, 405);
    crate::theme::set_theme_date_override(None);
}

#[test]
fn static_bundle_serves_html_css_and_js_with_security_headers() {
    let fx = fixture("static");
    let html = fx.web.handle(&HttpRequest::new("GET", "/"));
    assert_eq!(html.status, 200);
    assert!(html.body_text().contains("Crafthost Panel"));
    assert!(html.body_text().contains("/assets/panel.css"));
    assert!(html.body_text().contains("/assets/panel.js"));
    assert_eq!(html.header("X-Content-Type-Options"), Some("nosniff"));
    assert_eq!(html.header("X-Frame-Options"), Some("DENY"));
    assert!(html.header("Content-Security-Policy").is_some());
    assert_eq!(html.header("Cache-Control"), Some("no-store"));
    let css = fx.web.handle(&HttpRequest::new("GET", "/assets/panel.css"));
    assert_eq!(css.status, 200);
    assert!(css.body_text().contains("--accent: #d9a441"));
    assert!(css.body_text().contains("table.dense"));
    let js = fx.web.handle(&HttpRequest::new("GET", "/assets/panel.js"));
    assert_eq!(js.status, 200);
    assert!(js.body_text().contains("X-CSRF-Token"));
    let hero = fx.web.handle(&HttpRequest::new("GET", "/assets/hero.jpg"));
    assert_eq!(hero.status, 200);
    assert_eq!(hero.content_type, "image/jpeg");
    assert!(hero.body.len() > 1000);
    assert_eq!(
        fx.web
            .handle(&HttpRequest::new("POST", "/assets/panel.js"))
            .status,
        405
    );
    assert_eq!(
        fx.web
            .handle(&HttpRequest::new("POST", "/assets/hero.jpg"))
            .status,
        405
    );
}

#[test]
fn static_bundle_has_phone_navigation_and_no_overflow_rules() {
    let fx = fixture("mobile-assets");
    let html = fx.web.handle(&HttpRequest::new("GET", "/")).body_text();
    assert!(html.contains("name=\"viewport\" content=\"width=device-width, initial-scale=1\""));
    for marker in [
        "id=\"nodes-help\"",
        "No servers yet. Use Create server on a node below, or ask an owner to give you access.",
        "No servers yet. Tap + New server to create your first server.",
        "A node is a computer that runs Minecraft servers.",
        "A node is the computer that runs the server. Choose the local node for this computer, or another node for a separate machine.",
        "Paper, the latest Minecraft version, 4096 MB memory, port 25565 and 20 players are prefilled as safe starter values.",
        "id=\"create-defaults-note\"",
        "id=\"create-memory\" type=\"number\" min=\"1024\" max=\"262144\" value=\"4096\"",
        "id=\"create-start\" type=\"checkbox\" checked",
        "id=\"mobile-nav\"",
        "data-view=\"dashboard\"",
        "data-view=\"servers\"",
        "data-view=\"nodes\"",
        "data-view=\"create\"",
        "id=\"mobile-dashboard\"",
        "id=\"mobile-server-select\"",
        "id=\"dashboard-cards\"",
        "YOUR LIBRARY",
        "id=\"library-summary\"",
        "Online mode requires a real Minecraft account; when you turn it off, anyone can join with a matching name.",
        "Whitelist allows only listed players, and Enforce whitelist also removes players who are not on the list.",
        "Force game mode sets every joining player to the game mode above.",
        "Level type is the world generator; keep <code>minecraft:normal</code> for a standard world.",
        "id=\"mobile-new-server\"",
        "+ New server",
        "class=\"library-cards\"",
        "id=\"feedback-button\"",
        "id=\"mobile-feedback\"",
        "id=\"feedback-modal\"",
        "id=\"feedback-form\"",
        "id=\"feedback-success\"",
        "name=\"feedback-category\"",
        "value=\"bug\"",
        "value=\"idea\"",
        "value=\"praise\"",
        "name=\"feedback-rating\"",
        "value=\"5\"",
        "id=\"feedback-message\"",
        "Thanks! Your feedback was sent.",
        "id=\"modrinth-versions-notice\"",
        "id=\"modrinth-versions-notice-title\"",
        "id=\"modrinth-versions-notice-body\"",
        "value=\"modpacks\"",
        "value=\"shaders\"",
    ] {
        assert!(html.contains(marker), "HTML missing {marker}");
    }
    let css = fx
        .web
        .handle(&HttpRequest::new("GET", "/assets/panel.css"))
        .body_text();
    for marker in [
        "@media (max-width: 820px)",
        ".feedback-dialog",
        ".feedback-choice",
        ".feedback-rating-option",
        ".feedback-error",
        ".feedback-success",
        "body.modal-open",
        "grid-template-columns: minmax(260px, 34%) 1fr",
        "grid-template-columns: repeat(4, minmax(0, 1fr))",
        "overflow-x: visible",
        ".modrinth-table td[data-label=\"Project\"]",
        "@media (max-width: 380px)",
        "min-height: 44px",
        "#app-view[data-mobile-view=\"dashboard\"] .sidebar",
        "#app-view[data-mobile-view=\"audit\"] .sidebar",
        "#app-view[data-mobile-view=\"audit\"] #server-view",
        "overflow-x: hidden",
        "overflow-wrap: anywhere",
        "word-break: break-word",
        "content: attr(data-label)",
        "font-size: 16px",
        ".library-cards",
        ".library-card",
        ".library-thumb",
        ".library-status",
        ".library-stats",
        ".library-actions",
        "grid-template-columns: 1fr",
        ".command-row .btn { width: 100%; }",
        "#file-rows td[data-label=\"Name\"]",
        ".server-head h2 { overflow-wrap: anywhere; }",
        ".chip-row .chip { max-width: 100%; height: auto; min-height: 22px; white-space: normal; overflow-wrap: anywhere; text-align: left; }",
    ] {
        assert!(css.contains(marker), "CSS missing {marker}");
    }
    let js = fx
        .web
        .handle(&HttpRequest::new("GET", "/assets/panel.js"))
        .body_text();
    assert!(
        !js.contains("['Uptime', '—']"),
        "the phone dashboard must not show an uptime row that is always empty"
    );
    for marker in [
        "setMobileView",
        "renderMobileDashboard",
        "feedback-button",
        "mobile-feedback",
        "feedback-modal",
        "/api/feedback",
        "mobile-nav-button",
        "mobile-server-select",
        "dataset.mobileView",
        "dataset.label = 'Name'",
        "row-actions",
        "library-card",
        "library-thumb",
        "/assets/hero.jpg",
        "library-badges",
        "library-name",
        "library-path",
        "library-stats",
        "library-actions",
        "players_online",
        "players_max",
        "memory_mb",
        "java_major",
        "Open console",
        "if (!server.active) {\n        const open = el('button', 'btn', 'Open console');",
        "Stopped · no Java process is running.",
        "modrinthSelectionNotice",
        "server_part",
        "Install server part",
        "Modpack with a server part",
        "Client-side modpack - not installed on this server",
        "Client-side shader - not installed on this server",
        "Crafthost downloads the files the server needs and checks every hash. Client-only files are skipped and are not installed on this server; every player gets them from the modpack in their own client.",
        "This modpack only runs in the game client. Crafthost does not install it on this server. Every player must install it in their own client.",
        "Shaders only run in the game client. Crafthost does not install this shader on this server. Every player must install it in their own client.",
    ] {
        assert!(js.contains(marker), "JS missing {marker}");
    }
}

#[test]
fn panel_feedback_form_is_in_static_bundle_with_phone_entry_and_no_direct_site_call() {
    let fx = fixture("feedback-assets");
    let html = fx.web.handle(&HttpRequest::new("GET", "/")).body_text();
    for marker in [
        "id=\"feedback-button\"",
        "id=\"mobile-feedback\"",
        "id=\"feedback-modal\"",
        "role=\"dialog\"",
        "aria-modal=\"true\"",
        "id=\"feedback-form\"",
        "id=\"feedback-success\"",
        "id=\"feedback-error\"",
        "value=\"bug\"",
        "value=\"idea\"",
        "value=\"praise\"",
        "name=\"feedback-rating\"",
        "value=\"5\"",
        "id=\"feedback-message\"",
        "maxlength=\"2000\"",
        "At least 10 characters.",
        "Thanks! Your feedback was sent.",
    ] {
        assert!(html.contains(marker), "HTML missing {marker}");
    }
    let css = fx
        .web
        .handle(&HttpRequest::new("GET", "/assets/panel.css"))
        .body_text();
    for marker in [
        ".modal-backdrop",
        ".feedback-dialog",
        ".feedback-choice",
        ".feedback-rating-option",
        ".feedback-error",
        ".feedback-success",
        "body.modal-open",
        "min-height: 44px",
        ".feedback-actions .btn { flex: 1 1 auto; }",
    ] {
        assert!(css.contains(marker), "CSS missing {marker}");
    }
    let js = fx
        .web
        .handle(&HttpRequest::new("GET", "/assets/panel.js"))
        .body_text();
    for marker in [
        "/api/feedback",
        "feedback-button",
        "mobile-feedback",
        "feedback-modal",
        "setFeedbackBusy",
        "feedbackMessageUnits",
        "showFeedbackError",
        "closeFeedback",
        "Choose bug, idea or praise.",
        "Choose a rating from 1 to 5 stars.",
        "Write at least 10 characters.",
        "Write at most 2000 characters.",
        "The feedback could not be confirmed.",
        "Sending",
    ] {
        assert!(js.contains(marker), "JS missing {marker}");
    }
    assert!(!js.contains("localStorage"));
    assert!(!js.contains("sessionStorage"));
    assert!(!js.contains("crafthost.freebuff.site"));
    let csp = fx
        .web
        .handle(&HttpRequest::new("GET", "/"))
        .header("Content-Security-Policy")
        .unwrap()
        .to_string();
    assert!(csp.contains("connect-src 'self'"), "{csp}");
}

#[test]
fn feedback_route_requires_sign_in_csrf_and_post() {
    let fx = fixture_with_feedback("feedback-auth", "http://127.0.0.1:1/api/feedback");
    let body = json!({
        "category": "bug",
        "rating": 4,
        "message": "A valid feedback message."
    });
    let anonymous = fx.web.handle_at(
        &HttpRequest::new("POST", "/api/feedback").with_json(&body),
        1_000,
    );
    assert_eq!(anonymous.status, 401, "{}", anonymous.body_text());

    let session = login_at(&fx.web, "owner", 1_000);
    let no_csrf = HttpRequest::new("POST", "/api/feedback")
        .with_header("cookie", &session.cookie)
        .with_json(&body);
    let response = fx.web.handle_at(&no_csrf, 1_001);
    assert_eq!(response.status, 403, "{}", response.body_text());
    assert_eq!(
        response.json_value().unwrap()["error"],
        "Invalid CSRF token."
    );
    let wrong_csrf = HttpRequest::new("POST", "/api/feedback")
        .with_header("cookie", &session.cookie)
        .with_header("x-csrf-token", "wrong")
        .with_json(&body);
    assert_eq!(fx.web.handle_at(&wrong_csrf, 1_002).status, 403);

    let get_response = fx.web.handle_at(&get("/api/feedback", &session), 1_003);
    assert_eq!(get_response.status, 405);
    assert_eq!(get_response.header("Allow"), Some("POST"));

    let expired = fx.web.handle_at(
        &post("/api/feedback", &session, body),
        1_000 + SESSION_TTL_SECS + 1,
    );
    assert_eq!(expired.status, 401);
}

#[test]
fn feedback_validates_category_rating_and_message_before_the_site() {
    let stub = FeedbackStub::replies(vec![(201, r#"{"ok":true}"#), (201, r#"{"ok":true}"#)]);
    let fx = fixture_with_feedback("feedback-validation", &stub.endpoint);
    let session = login_at(&fx.web, "viewer", 1_000);
    let cases = [
        (
            json!({ "category": "other", "rating": 5, "message": "A valid message." }),
            "Choose bug, idea or praise.",
        ),
        (
            json!({ "rating": 5, "message": "A valid message." }),
            "Choose bug, idea or praise.",
        ),
        (
            json!({ "category": "bug", "rating": 0, "message": "A valid message." }),
            "Choose a rating from 1 to 5 stars.",
        ),
        (
            json!({ "category": "bug", "rating": 6, "message": "A valid message." }),
            "Choose a rating from 1 to 5 stars.",
        ),
        (
            json!({ "category": "bug", "rating": "5", "message": "A valid message." }),
            "Choose a rating from 1 to 5 stars.",
        ),
        (
            json!({ "category": "bug", "rating": 2.5, "message": "A valid message." }),
            "Choose a rating from 1 to 5 stars.",
        ),
        (
            json!({ "category": "bug", "rating": 5, "message": "short" }),
            "Write at least 10 characters.",
        ),
        (
            json!({ "category": "bug", "rating": 5, "message": "  123456789  " }),
            "Write at least 10 characters.",
        ),
        (
            json!({ "category": "bug", "rating": 5, "message": "x".repeat(2001) }),
            "Write at most 2000 characters.",
        ),
        (
            json!({ "category": "bug", "rating": 5, "message": "😀".repeat(1001) }),
            "Write at most 2000 characters.",
        ),
        (
            json!({
                "category": "bug",
                "rating": 5,
                "message": "A valid message.",
                "email": "alex@example.com"
            }),
            "Unexpected feedback field.",
        ),
        (
            json!(["bug", 5, "A valid message."]),
            "The request body is not valid JSON.",
        ),
    ];
    for (index, (body, expected)) in cases.into_iter().enumerate() {
        let response = fx
            .web
            .handle_at(&post("/api/feedback", &session, body), 1_001 + index as i64);
        assert_eq!(response.status, 400, "{}", response.body_text());
        assert_eq!(
            response.json_value().unwrap()["error"],
            expected,
            "case {index}"
        );
    }

    let boundaries = ["1234567890".to_string(), "x".repeat(2000)];
    for (index, message) in boundaries.into_iter().enumerate() {
        let response = fx.web.handle_at(
            &post(
                "/api/feedback",
                &session,
                json!({ "category": "bug", "rating": 5, "message": message }),
            ),
            2_000 + index as i64,
        );
        assert_eq!(response.status, 201, "{}", response.body_text());
    }
    assert_eq!(stub.finish().len(), 2);
}

#[test]
fn feedback_relays_non_admin_messages_to_the_site_and_keeps_no_local_copy() {
    let stub = FeedbackStub::replies(vec![
        (201, r#"{"ok":true,"id":41}"#),
        (201, r#"{"ok":true,"id":42}"#),
        (201, r#"{"ok":true,"id":43}"#),
    ]);
    let fx = fixture_with_feedback("feedback-success", &stub.endpoint);
    let session = login_at(&fx.web, "viewer", 1_000);
    let audits_before = fx.store.snapshot().audit.len();
    let cases = [
        (
            "bug",
            1,
            "The first message is clear.",
            "name=&email=&category=bug&rating=1&message=The+first+message+is+clear.&website=",
        ),
        (
            "idea",
            3,
            "Please add a dark mode toggle.",
            "name=&email=&category=idea&rating=3&message=Please+add+a+dark+mode+toggle.&website=",
        ),
        (
            "praise",
            5,
            "  The new server cards look great!  ",
            "name=&email=&category=praise&rating=5&message=The+new+server+cards+look+great%21&website=",
        ),
    ];
    for (index, (category, rating, message, expected_body)) in cases.into_iter().enumerate() {
        let response = fx.web.handle_at(
            &post(
                "/api/feedback",
                &session,
                json!({ "category": category, "rating": rating, "message": message }),
            ),
            1_001 + index as i64,
        );
        assert_eq!(response.status, 201, "{}", response.body_text());
        assert_eq!(response.json_value().unwrap()["ok"], true);
        let _ = expected_body;
    }
    let origin = stub.origin.clone();
    let requests = stub.finish();
    assert_eq!(requests.len(), 3);
    for (request, (category, rating, message, expected_body)) in requests.iter().zip(cases) {
        assert!(
            request.starts_with("POST /api/feedback HTTP/1.1\r\n"),
            "{request}"
        );
        assert_eq!(
            stub_header(request, "content-type").as_deref(),
            Some("application/x-www-form-urlencoded")
        );
        assert_eq!(
            stub_header(request, "origin").as_deref(),
            Some(origin.as_str())
        );
        assert_eq!(
            stub_body(request),
            expected_body,
            "{category} {rating} {message}"
        );
    }
    assert_eq!(fx.store.snapshot().audit.len(), audits_before);
    let stored = serde_json::to_string(&fx.store.snapshot()).unwrap();
    assert!(!stored.contains("new server cards"));
    assert!(!stored.contains("first message is clear"));
    assert!(!stored.contains("dark mode toggle"));
}

#[test]
fn feedback_maps_an_upstream_error_to_a_clear_502() {
    let stub = FeedbackStub::replies(vec![(
        503,
        r#"{"ok":false,"error":"The feedback form is busy. Try again later."}"#,
    )]);
    let fx = fixture_with_feedback("feedback-upstream-error", &stub.endpoint);
    let session = login_at(&fx.web, "viewer", 1_000);
    let response = fx.web.handle_at(
        &post(
            "/api/feedback",
            &session,
            json!({
                "category": "praise",
                "rating": 5,
                "message": "The upstream failure path is clear."
            }),
        ),
        1_001,
    );
    assert_eq!(response.status, 502, "{}", response.body_text());
    assert_eq!(
        response.json_value().unwrap()["error"],
        "The feedback form is busy. Try again later."
    );
    assert_eq!(stub.finish().len(), 1);
}

#[test]
fn feedback_rate_limit_is_five_per_hour_per_account_and_expires() {
    let stub = FeedbackStub::replies(vec![(201, r#"{"ok":true}"#); 6]);
    let fx = fixture_with_feedback("feedback-ratelimit", &stub.endpoint);
    let session = login_at(&fx.web, "viewer", 1_000);
    let base = 2_000;
    for attempt in 0..FEEDBACK_MAX_PER_WINDOW {
        let response = fx.web.handle_at(
            &post(
                "/api/feedback",
                &session,
                json!({
                    "category": "idea",
                    "rating": 3,
                    "message": format!("Rate limit message number {attempt}.")
                }),
            ),
            base + attempt as i64,
        );
        assert_eq!(response.status, 201, "{}", response.body_text());
    }
    let blocked = fx.web.handle_at(
        &post(
            "/api/feedback",
            &session,
            json!({
                "category": "idea",
                "rating": 3,
                "message": "One message too many."
            }),
        ),
        base + 10,
    );
    assert_eq!(blocked.status, 429, "{}", blocked.body_text());
    assert_eq!(
        blocked.json_value().unwrap()["error"],
        "Too many messages from this account. Try again in an hour."
    );
    let retry = (FEEDBACK_WINDOW_SECS - 10).to_string();
    assert_eq!(blocked.header("Retry-After"), Some(retry.as_str()));
    let allowed = fx.web.handle_at(
        &post(
            "/api/feedback",
            &session,
            json!({
                "category": "idea",
                "rating": 3,
                "message": "The window has expired now."
            }),
        ),
        base + FEEDBACK_WINDOW_SECS + 1,
    );
    assert_eq!(allowed.status, 201, "{}", allowed.body_text());
    assert_eq!(stub.finish().len(), 6);
}

#[test]
fn owner_sign_in_creates_a_hashed_web_session_separate_from_desktop_and_cli() {
    let fx = fixture("login");
    let session = login_at(&fx.web, "owner", 1_000);
    let data = fx.store.snapshot();
    assert_eq!(data.web_sessions.len(), 1);
    let stored = &data.web_sessions[0];
    assert_ne!(stored.token_hash, session.token);
    assert_eq!(stored.token_hash, hash_token(&session.token));
    assert_eq!(stored.token_hash.len(), 64);
    assert_eq!(stored.csrf_token, session.csrf);
    assert_ne!(stored.csrf_token, session.token);
    assert_eq!(stored.user_id, "u-owner");
    assert_eq!(data.session.as_deref(), Some("u-owner"));
    assert_eq!(data.cli_session.as_deref(), Some("u-viewer"));
    let audit = data.audit.last().unwrap();
    assert_eq!(audit.action, audit::action::SIGN_IN);
    assert_eq!(audit.actor, "owner");
    assert_eq!(audit.actor_id, "u-owner");
    let raw = fx.web.handle_at(&login_post("owner", "secret-pass"), 1_001);
    assert_eq!(raw.status, 200);
    assert!(!raw.body_text().contains(&session.token));
    let second = login_at(&fx.web, "owner", 1_002);
    assert_ne!(second.token, session.token);
    assert_ne!(second.csrf, session.csrf);
    assert_eq!(fx.store.snapshot().web_sessions.len(), 3);

    let info = fx.web.handle_at(&get("/api/session", &session), 1_002);
    assert_eq!(info.status, 200);
    let body = info.json_value().unwrap();
    assert_eq!(body["authenticated"], true);
    assert_eq!(body["user"]["username"], "owner");
    assert_eq!(body["csrf_token"], session.csrf.as_str());

    let anonymous = fx
        .web
        .handle_at(&HttpRequest::new("GET", "/api/session"), 1_002);
    assert_eq!(anonymous.status, 401);
    let wrong = HttpRequest::new("GET", "/api/session")
        .with_header("cookie", "crafthost_panel_session=not-a-real-token");
    let response = fx.web.handle_at(&wrong, 1_002);
    assert_eq!(response.status, 401);
    assert!(response.header("Set-Cookie").unwrap().contains("Max-Age=0"));
    let servers = fx.web.handle_at(&get("/api/servers", &session), 1_002);
    assert_eq!(servers.status, 200);
    assert_eq!(
        servers.json_value().unwrap()["servers"][0]["name"],
        "Survival"
    );
}

#[test]
fn create_defaults_prefill_the_latest_stable_release() {
    let fx = fixture("create-defaults");
    let owner = login_at(&fx.web, "owner", 1_000);
    let response = fx
        .web
        .handle_at(&get("/api/servers/create-defaults", &owner), 1_002);
    assert_eq!(response.status, 200, "{}", response.body_text());
    let body = response.json_value().unwrap();
    assert_eq!(body["version"], "1.21.4");
    assert!(body["note"].is_null());

    let viewer = login_at(&fx.web, "viewer", 1_000);
    let forbidden = fx
        .web
        .handle_at(&get("/api/servers/create-defaults", &viewer), 1_002);
    assert_eq!(forbidden.status, 403, "{}", forbidden.body_text());
    assert!(forbidden
        .body_text()
        .contains("Only an owner or admin can create a server on a node."));
}

#[test]
fn server_summary_exposes_overview_card_fields() {
    let fx = fixture("overview-card");
    let session = login_at(&fx.web, "owner", 1_000);
    let body = fx
        .web
        .handle_at(&get("/api/servers", &session), 1_002)
        .json_value()
        .unwrap();
    let server = &body["servers"][0];
    let folder = server["folder"].as_str().unwrap();
    assert!(folder.ends_with("/server"), "{folder}");
    assert_eq!(server["port"], 25570);
    assert_eq!(server["memory_mb"], 4096);
    assert_eq!(server["players_max"], 20);
    assert_eq!(server["players_online"], 0);
    assert!(server["java_major"].is_null());
    assert_eq!(server["software"], "Paper");
    assert_eq!(server["version"], "1.21.4");
    assert_eq!(server["node_name"], "This computer");
    assert_eq!(server["node_local"], true);
    assert!(server["action_unavailable_reason"].is_null());

    let start = fx
        .web
        .handle_at(&post("/api/servers/s1/start", &session, json!({})), 1_003);
    assert_eq!(start.status, 200, "{}", start.body_text());
    let running = fx
        .web
        .handle_at(&get("/api/servers", &session), 1_004)
        .json_value()
        .unwrap();
    assert_eq!(running["servers"][0]["running"], true);
    assert!(running["servers"][0].get("port").is_some());
}

#[test]
fn passwordless_account_cannot_sign_in_from_the_web_panel() {
    let _root = Scratch::new("passwordless");
    let mut data = PanelData::default();
    data.users.push(UserAccount {
        id: "u1".to_string(),
        username: "owner".to_string(),
        role: Role::Owner,
        password_hash: String::new(),
        created_at: 1,
        disabled: false,
        totp_secret: String::new(),
        must_change_password: false,
        recovery_code_hashes: Vec::new(),
    });
    let store = Arc::new(MemoryPanelStore::new(data));
    let web = PanelWeb::new(
        store.clone(),
        Arc::new(LocalNodes::new(Arc::new(FakeNode::new()))),
    );
    for password in ["", "anything"] {
        let response = web.handle_at(
            &HttpRequest::new("POST", "/api/login")
                .with_remote_ip(IpAddr::V4(Ipv4Addr::LOCALHOST))
                .with_json(&json!({ "username": "owner", "password": password })),
            1_000,
        );
        assert_eq!(response.status, 401, "{}", response.body_text());
        let body = response.json_value().unwrap();
        assert_eq!(body["error"], "Invalid user name or password.");
        assert!(!body["error"].as_str().unwrap().contains("no password"));
    }
    assert!(store.snapshot().web_sessions.is_empty());
}

#[test]
fn csrf_is_required_for_start_stop_and_file_writes() {
    let fx = fixture("csrf");
    let session = login_at(&fx.web, "owner", 1_000);

    let no_csrf = HttpRequest::new("POST", "/api/servers/s1/start")
        .with_header("cookie", &session.cookie)
        .with_json(&json!({}));
    assert_eq!(fx.web.handle_at(&no_csrf, 1_001).status, 403);
    let wrong_csrf = HttpRequest::new("POST", "/api/servers/s1/start")
        .with_header("cookie", &session.cookie)
        .with_header("x-csrf-token", "wrong")
        .with_json(&json!({}));
    assert_eq!(fx.web.handle_at(&wrong_csrf, 1_001).status, 403);
    assert_eq!(fx.node.start_count(), 0);
    assert_eq!(fx.node.status_value(), Status::Stopped);

    let start = fx
        .web
        .handle_at(&post("/api/servers/s1/start", &session, json!({})), 1_002);
    assert_eq!(start.status, 200, "{}", start.body_text());
    assert_eq!(start.json_value().unwrap()["status"], "running");
    assert_eq!(fx.node.status_value(), Status::Running);
    let started = fx.node.started.lock().unwrap()[0].clone();
    assert_eq!(started.java, "java");
    assert_eq!(started.port, 25570);

    let console = fx
        .web
        .handle_at(&get("/api/servers/s1/console?after=0", &session), 1_003);
    assert_eq!(console.status, 200);
    let console_body = console.json_value().unwrap();
    assert_eq!(console_body["lines"][0]["text"], "Server ready");
    assert_eq!(console_body["status"], "running");

    let file_path = "/api/servers/s1/file";
    let no_csrf_write = HttpRequest::new("POST", file_path)
        .with_header("cookie", &session.cookie)
        .with_json(&json!({
            "path": "plugins/config.yml",
            "expected": "motd: Hello\n",
            "text": "motd: Changed\n"
        }));
    assert_eq!(fx.web.handle_at(&no_csrf_write, 1_004).status, 403);
    assert_eq!(
        fs::read_to_string(fx.server_dir.join("plugins").join("config.yml")).unwrap(),
        "motd: Hello\n"
    );

    let stop = fx
        .web
        .handle_at(&post("/api/servers/s1/stop", &session, json!({})), 1_005);
    assert_eq!(stop.status, 200, "{}", stop.body_text());
    assert_eq!(fx.node.status_value(), Status::Stopped);
    let actions = audit_actions(&fx.web);
    assert!(actions.contains(&audit::action::SERVER_START.to_string()));
    assert!(actions.contains(&audit::action::SERVER_STOP.to_string()));
}

#[test]
fn sign_in_rate_limit_blocks_after_five_failures_and_expires() {
    let fx = fixture("ratelimit");
    let now = 10_000;
    for attempt in 1..=LOGIN_MAX_FAILURES {
        let response = fx.web.handle_at(&login_post("owner", "wrong"), now);
        assert_eq!(response.status, 401, "attempt {attempt}");
    }
    let blocked = fx
        .web
        .handle_at(&login_post("owner", "secret-pass"), now + 1);
    assert_eq!(blocked.status, 429);
    assert!(blocked.header("Retry-After").is_some());
    assert!(fx.store.snapshot().web_sessions.is_empty());

    let later = now + LOGIN_WINDOW_SECS + 1;
    let ok = fx.web.handle_at(&login_post("owner", "secret-pass"), later);
    assert_eq!(ok.status, 200, "{}", ok.body_text());
    assert_eq!(fx.store.snapshot().web_sessions.len(), 1);
}

#[test]
fn file_api_rejects_path_traversal_and_keeps_valid_paths_working() {
    let fx = fixture("traversal");
    let session = login_at(&fx.web, "owner", 1_000);
    let bad_paths = [
        "..",
        "../secret.txt",
        "..%2Fsecret.txt",
        "%2e%2e%2fsecret.txt",
        "plugins%2F..%2F..%2Fsecret.txt",
        "..%5Csecret.txt",
        "%2Fetc%2Fpasswd",
        "C%3A%2FWindows%2Fwin.ini",
        "%2e%2e%2f%2e%2e%2fsecret.txt",
        "a%00b",
    ];
    for path in bad_paths {
        let list = fx.web.handle_at(
            &get(&format!("/api/servers/s1/files?path={path}"), &session),
            1_001,
        );
        assert_eq!(list.status, 400, "list path {path}: {}", list.body_text());
        let read = fx.web.handle_at(
            &get(&format!("/api/servers/s1/file?path={path}"), &session),
            1_001,
        );
        assert_eq!(read.status, 400, "read path {path}: {}", read.body_text());
        assert!(!read.body_text().contains("top secret"));
    }
    let write = fx.web.handle_at(
        &post(
            "/api/servers/s1/file",
            &session,
            json!({ "path": "../escaped.txt", "text": "escaped" }),
        ),
        1_002,
    );
    assert_eq!(write.status, 400);
    assert!(!fx.root.path().join("escaped.txt").exists());
    assert!(!fx.server_dir.join("escaped.txt").exists());

    let list = fx
        .web
        .handle_at(&get("/api/servers/s1/files?path=", &session), 1_003);
    assert_eq!(list.status, 200, "{}", list.body_text());
    let entries = list.json_value().unwrap()["entries"].clone();
    assert!(entries
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"] == "plugins" && entry["is_dir"] == true));
    let read = fx.web.handle_at(
        &get("/api/servers/s1/file?path=plugins%2Fconfig.yml", &session),
        1_003,
    );
    assert_eq!(read.status, 200);
    assert_eq!(read.json_value().unwrap()["text"], "motd: Hello\n");
}

#[test]
fn request_size_limits_reject_large_bodies_headers_and_editor_text() {
    let fx = fixture("sizelimit");
    let session = login_at(&fx.web, "owner", 1_000);
    let mut huge = post("/api/servers/s1/file", &session, json!({}));
    huge.body = vec![b'a'; MAX_BODY_BYTES + 1];
    let response = fx.web.handle_at(&huge, 1_001);
    assert_eq!(response.status, 413);

    let too_big_text = "a".repeat(files::MAX_EDIT_BYTES as usize + 1);
    let editor = fx.web.handle_at(
        &post(
            "/api/servers/s1/file",
            &session,
            json!({
                "path": "plugins/config.yml",
                "expected": "motd: Hello\n",
                "text": too_big_text
            }),
        ),
        1_002,
    );
    assert_eq!(editor.status, 413, "{}", editor.body_text());

    let mut header = format!(
        "POST /api/servers/s1/file HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n",
        MAX_BODY_BYTES + 1
    )
    .into_bytes();
    header.extend_from_slice(b"{}");
    let error = read_http_request(&mut Cursor::new(header), None).unwrap_err();
    assert_eq!(error.status, 413);

    let oversized_header = vec![b'x'; MAX_HEADER_BYTES + 512];
    let error = read_http_request(&mut Cursor::new(oversized_header), None).unwrap_err();
    assert_eq!(error.status, 431);

    let mut login = login_post("owner", "secret-pass");
    login.body = vec![b'{'; MAX_LOGIN_BODY_BYTES + 1];
    assert_eq!(fx.web.handle_at(&login, 1_003).status, 413);
}

#[test]
fn http_parser_reads_valid_requests_and_refuses_bad_framing_without_sockets() {
    let raw = b"POST /api/login HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}";
    let request = read_http_request(
        &mut Cursor::new(&raw[..]),
        Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
    )
    .unwrap();
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/api/login");
    assert_eq!(request.query, "");
    assert_eq!(request.body, b"{}");
    assert_eq!(request.header("content-type"), Some("application/json"));

    let get = read_http_request(
        &mut Cursor::new(&b"GET /api/servers?x=1 HTTP/1.1\r\n\r\n"[..]),
        None,
    )
    .unwrap();
    assert_eq!(get.path, "/api/servers");
    assert_eq!(get.query, "x=1");

    let chunked = b"POST /api/login HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n";
    assert_eq!(
        read_http_request(&mut Cursor::new(&chunked[..]), None)
            .unwrap_err()
            .status,
        400
    );
    let bad_line = b"BROKEN\r\n\r\n";
    assert_eq!(
        read_http_request(&mut Cursor::new(&bad_line[..]), None)
            .unwrap_err()
            .status,
        400
    );
    let long_target = format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(MAX_TARGET_BYTES + 1));
    assert_eq!(
        read_http_request(&mut Cursor::new(long_target.as_bytes()), None)
            .unwrap_err()
            .status,
        414
    );
    let ambiguous = b"POST /x HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n";
    assert_eq!(
        read_http_request(&mut Cursor::new(&ambiguous[..]), None)
            .unwrap_err()
            .status,
        400
    );
    let huge_text_under_body_limit = "b".repeat(MAX_BODY_BYTES + 10);
    assert!(huge_text_under_body_limit.len() > MAX_BODY_BYTES);
}

#[test]
fn shares_limit_every_web_operation_and_hide_other_servers() {
    let fx = fixture("shares");
    let viewer = login_at(&fx.web, "viewer", 1_000);
    let servers = fx.web.handle_at(&get("/api/servers", &viewer), 1_001);
    assert_eq!(servers.status, 200);
    let body = servers.json_value().unwrap();
    assert_eq!(body["servers"].as_array().unwrap().len(), 1);
    assert_eq!(body["servers"][0]["access"], "viewer");
    assert_eq!(body["servers"][0]["can_control"], false);

    let list = fx
        .web
        .handle_at(&get("/api/servers/s1/files?path=", &viewer), 1_001);
    assert_eq!(list.status, 200);
    let read = fx.web.handle_at(
        &get("/api/servers/s1/file?path=plugins%2Fconfig.yml", &viewer),
        1_001,
    );
    assert_eq!(read.status, 200);
    let console = fx
        .web
        .handle_at(&get("/api/servers/s1/console", &viewer), 1_001);
    assert_eq!(console.status, 200);
    let download = fx.web.handle_at(
        &get(
            "/api/servers/s1/file/download?path=plugins%2Fconfig.yml&offset=0&max=4",
            &viewer,
        ),
        1_001,
    );
    assert_eq!(download.status, 200, "{}", download.body_text());
    assert_eq!(
        fx.web
            .handle_at(
                &post(
                    "/api/servers/s1/file/upload",
                    &viewer,
                    json!({
                        "path": "plugins/new.txt",
                        "upload_id": "0123456789abcdef",
                        "offset": 0,
                        "total": 1,
                        "data": "eA==",
                        "last": true
                    }),
                ),
                1_002,
            )
            .status,
        403
    );
    for path in [
        "/api/servers/s1/backups/restore",
        "/api/servers/s1/backups/prune",
    ] {
        assert_eq!(
            fx.web
                .handle_at(
                    &post(path, &viewer, json!({ "name": "x.zip", "keep": 1 })),
                    1_002
                )
                .status,
            403,
            "{path}"
        );
    }
    assert_eq!(
        fx.web.handle_at(&get("/api/nodes", &viewer), 1_001).status,
        403
    );
    assert_eq!(
        fx.web
            .handle_at(
                &post(
                    "/api/servers",
                    &viewer,
                    json!({
                        "name": "Viewer server",
                        "software": "Paper",
                        "version": "1.21.4",
                        "port": 25580,
                        "memory_mb": 2048,
                        "folder": "/srv/viewer"
                    }),
                ),
                1_002,
            )
            .status,
        403
    );

    assert_eq!(
        fx.web
            .handle_at(&post("/api/servers/s1/start", &viewer, json!({})), 1_002)
            .status,
        403
    );
    assert_eq!(
        fx.web
            .handle_at(&post("/api/servers/s1/stop", &viewer, json!({})), 1_002)
            .status,
        403
    );
    assert_eq!(
        fx.web
            .handle_at(
                &post(
                    "/api/servers/s1/file",
                    &viewer,
                    json!({
                        "path": "plugins/config.yml",
                        "expected": "motd: Hello\n",
                        "text": "hacked"
                    }),
                ),
                1_002,
            )
            .status,
        403
    );
    assert_eq!(
        fx.web
            .handle_at(&post("/api/servers/s1/backups", &viewer, json!({})), 1_002)
            .status,
        403
    );
    assert_eq!(fx.node.start_count(), 0);
    assert_eq!(
        fs::read_to_string(fx.server_dir.join("plugins").join("config.yml")).unwrap(),
        "motd: Hello\n"
    );
    let actions = audit_actions(&fx.web);
    assert!(!actions.contains(&audit::action::SERVER_START.to_string()));
    assert!(!actions.contains(&audit::action::FILE_EDIT.to_string()));
    assert!(!actions.contains(&audit::action::BACKUP_CREATE.to_string()));

    let outsider = login_at(&fx.web, "outsider", 1_000);
    let servers = fx.web.handle_at(&get("/api/servers", &outsider), 1_001);
    assert_eq!(servers.status, 200);
    assert_eq!(
        servers.json_value().unwrap()["servers"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    for path in [
        "/api/servers/s1/console",
        "/api/servers/s1/files?path=",
        "/api/servers/s1/file?path=server.properties",
        "/api/servers/s1/file/download?path=server.properties&offset=0",
        "/api/servers/s1/backups",
        "/api/nodes",
    ] {
        assert_eq!(
            fx.web.handle_at(&get(path, &outsider), 1_001).status,
            403,
            "{path}"
        );
    }
    assert_eq!(
        fx.web
            .handle_at(&post("/api/servers/s1/start", &outsider, json!({})), 1_002)
            .status,
        403
    );
    assert_eq!(
        fx.web
            .handle_at(
                &post(
                    "/api/servers/s1/file/upload",
                    &outsider,
                    json!({
                        "path": "plugins/new.txt",
                        "upload_id": "0123456789abcdef",
                        "offset": 0,
                        "total": 1,
                        "data": "eA==",
                        "last": true
                    }),
                ),
                1_002,
            )
            .status,
        403
    );
    assert_eq!(
        fx.web
            .handle_at(
                &post(
                    "/api/servers/s1/backups/restore",
                    &outsider,
                    json!({ "name": "x.zip" }),
                ),
                1_002,
            )
            .status,
        403
    );
    assert_eq!(
        fx.web
            .handle_at(
                &post(
                    "/api/servers/s1/backups/prune",
                    &outsider,
                    json!({ "keep": 1, "days": 0 }),
                ),
                1_002,
            )
            .status,
        403
    );
    assert_eq!(
        fx.web
            .handle_at(
                &post(
                    "/api/servers",
                    &outsider,
                    json!({
                        "name": "Outsider server",
                        "software": "Paper",
                        "version": "1.21.4",
                        "port": 25582,
                        "memory_mb": 2048,
                        "folder": "/srv/outsider"
                    }),
                ),
                1_002,
            )
            .status,
        403
    );
}

#[test]
fn backups_files_and_logout_round_trip_with_shared_audit() {
    let fx = fixture("roundtrip");
    let session = login_at(&fx.web, "owner", 1_000);

    let empty = fx
        .web
        .handle_at(&get("/api/servers/s1/backups", &session), 1_001);
    assert_eq!(empty.status, 200);
    assert_eq!(
        empty.json_value().unwrap()["backups"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    let created = fx
        .web
        .handle_at(&post("/api/servers/s1/backups", &session, json!({})), 1_002);
    assert_eq!(created.status, 200, "{}", created.body_text());
    let backup = created.json_value().unwrap();
    let name = backup["name"].as_str().unwrap().to_string();
    assert!(name.ends_with(".zip"), "{name}");
    assert_eq!(backup["reason"], "Manual");
    assert!(fx.server_dir.join("backups").join(&name).is_file());

    let listed = fx
        .web
        .handle_at(&get("/api/servers/s1/backups", &session), 1_003);
    assert_eq!(listed.status, 200);
    assert_eq!(
        listed.json_value().unwrap()["backups"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let data = fx.store.snapshot();
    assert_eq!(data.backups.get("s1").map(Vec::len), Some(1));

    let bad_delete = fx.web.handle_at(
        &post(
            "/api/servers/s1/backups/delete",
            &session,
            json!({ "name": "../" }),
        ),
        1_004,
    );
    assert_eq!(bad_delete.status, 400);
    let deleted = fx.web.handle_at(
        &post(
            "/api/servers/s1/backups/delete",
            &session,
            json!({ "name": name }),
        ),
        1_005,
    );
    assert_eq!(deleted.status, 200, "{}", deleted.body_text());
    assert!(!fx.server_dir.join("backups").join(&name).is_file());
    assert!(!fx.store.snapshot().backups.contains_key("s1"));

    let opened = fx.web.handle_at(
        &get("/api/servers/s1/file?path=plugins%2Fconfig.yml", &session),
        1_006,
    );
    assert_eq!(opened.status, 200);
    assert_eq!(opened.json_value().unwrap()["text"], "motd: Hello\n");
    let saved = fx.web.handle_at(
        &post(
            "/api/servers/s1/file",
            &session,
            json!({
                "path": "plugins/config.yml",
                "expected": "motd: Hello\n",
                "text": "motd: Changed\n"
            }),
        ),
        1_007,
    );
    assert_eq!(saved.status, 200, "{}", saved.body_text());
    assert_eq!(
        fs::read_to_string(fx.server_dir.join("plugins").join("config.yml")).unwrap(),
        "motd: Changed\n"
    );
    let stale = fx.web.handle_at(
        &post(
            "/api/servers/s1/file",
            &session,
            json!({
                "path": "plugins/config.yml",
                "expected": "motd: Hello\n",
                "text": "motd: Lost\n"
            }),
        ),
        1_008,
    );
    assert_eq!(stale.status, 409, "{}", stale.body_text());
    assert_eq!(
        fs::read_to_string(fx.server_dir.join("plugins").join("config.yml")).unwrap(),
        "motd: Changed\n"
    );

    let actions = audit_actions(&fx.web);
    assert!(actions.contains(&audit::action::BACKUP_CREATE.to_string()));
    assert!(actions.contains(&audit::action::BACKUP_DELETE.to_string()));
    assert!(actions.contains(&audit::action::FILE_EDIT.to_string()));

    let no_csrf_logout = HttpRequest::new("POST", "/api/logout")
        .with_header("cookie", &session.cookie)
        .with_json(&json!({}));
    assert_eq!(fx.web.handle_at(&no_csrf_logout, 1_009).status, 403);
    let logout = fx
        .web
        .handle_at(&post("/api/logout", &session, json!({})), 1_010);
    assert_eq!(logout.status, 200);
    assert!(logout.header("Set-Cookie").unwrap().contains("Max-Age=0"));
    assert!(fx.store.snapshot().web_sessions.is_empty());
    assert_eq!(fx.store.snapshot().session.as_deref(), Some("u-owner"));
    assert_eq!(
        fx.web
            .handle_at(&get("/api/session", &session), 1_011)
            .status,
        401
    );
    assert_eq!(
        fx.web
            .handle_at(&get("/api/servers", &session), 1_011)
            .status,
        401
    );
    assert!(audit_actions(&fx.web).contains(&audit::action::SIGN_OUT.to_string()));
}

#[test]
fn web_session_expires_and_cookie_flags_stay_strict() {
    let fx = fixture("expiry");
    let session = login_at(&fx.web, "owner", 5_000);
    let valid_until = 5_000 + SESSION_TTL_SECS - 1;
    assert_eq!(
        fx.web
            .handle_at(&get("/api/session", &session), valid_until)
            .status,
        200
    );
    assert_eq!(
        fx.web
            .handle_at(&get("/api/session", &session), 5_000 + SESSION_TTL_SECS)
            .status,
        401
    );
    assert_eq!(fx.store.snapshot().web_sessions.len(), 1);
}

#[test]
fn loopback_guard_rejects_any_non_loopback_address_without_binding() {
    assert!(ensure_loopback(IpAddr::V4(Ipv4Addr::LOCALHOST)).is_ok());
    assert!(ensure_loopback("::1".parse().unwrap()).is_ok());
    for bad in ["0.0.0.0", "192.168.1.20", "10.0.0.5", "::"] {
        let ip: IpAddr = bad.parse().unwrap();
        assert!(ensure_loopback(ip).is_err(), "{bad}");
    }
    assert!(loopback_addr(8443).ip().is_loopback());
    assert_eq!(loopback_addr(8443).port(), 8443);
    assert!(validate_port(0).is_err());
    assert!(validate_port(8443).is_ok());
}

fn b64(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

#[test]
fn chunked_file_transfer_checks_paths_limits_and_audit() {
    let fx = fixture("chunked");
    let owner = login_at(&fx.web, "owner", 1_000);
    let upload_id = "0123456789abcdef";
    let first = fx.web.handle_at(
        &post(
            "/api/servers/s1/file/upload",
            &owner,
            json!({
                "path": "plugins/new.bin",
                "upload_id": upload_id,
                "offset": 0,
                "total": 11,
                "data": b64(b"hello "),
                "last": false
            }),
        ),
        1_001,
    );
    assert_eq!(first.status, 200, "{}", first.body_text());
    let first_body = first.json_value().unwrap();
    assert_eq!(first_body["done"], false);
    assert_eq!(first_body["size"], 6);
    let second = fx.web.handle_at(
        &post(
            "/api/servers/s1/file/upload",
            &owner,
            json!({
                "path": "plugins/new.bin",
                "upload_id": upload_id,
                "offset": 6,
                "total": 11,
                "data": b64(b"world"),
                "last": true
            }),
        ),
        1_002,
    );
    assert_eq!(second.status, 200, "{}", second.body_text());
    assert_eq!(second.json_value().unwrap()["done"], true);
    assert_eq!(second.json_value().unwrap()["size"], 11);
    assert_eq!(
        fs::read(fx.server_dir.join("plugins").join("new.bin")).unwrap(),
        b"hello world"
    );

    let chunk = fx.web.handle_at(
        &get(
            "/api/servers/s1/file/download?path=plugins%2Fnew.bin&offset=0&max=4",
            &owner,
        ),
        1_003,
    );
    assert_eq!(chunk.status, 200, "{}", chunk.body_text());
    let chunk_body = chunk.json_value().unwrap();
    assert_eq!(chunk_body["offset"], 0);
    assert_eq!(chunk_body["total"], 11);
    assert_eq!(chunk_body["eof"], false);
    assert_eq!(chunk_body["data"], b64(b"hell"));
    let tail = fx.web.handle_at(
        &get(
            "/api/servers/s1/file/download?path=plugins%2Fnew.bin&offset=8&max=4",
            &owner,
        ),
        1_003,
    );
    assert_eq!(tail.status, 200, "{}", tail.body_text());
    let tail_body = tail.json_value().unwrap();
    assert_eq!(tail_body["offset"], 8);
    assert_eq!(tail_body["eof"], true);
    assert_eq!(tail_body["data"], b64(b"rld"));

    for path in ["../secret.txt", "..%2Fsecret.txt", "%2Fetc%2Fpasswd"] {
        let download = fx.web.handle_at(
            &get(
                &format!("/api/servers/s1/file/download?path={path}&offset=0"),
                &owner,
            ),
            1_004,
        );
        assert_eq!(download.status, 400, "{path}: {}", download.body_text());
        assert!(!download.body_text().contains("top secret"));
    }
    for path in ["../escape.txt", "plugins/../../escape.txt", "/etc/passwd"] {
        let upload = fx.web.handle_at(
            &post(
                "/api/servers/s1/file/upload",
                &owner,
                json!({
                    "path": path,
                    "upload_id": upload_id,
                    "offset": 0,
                    "total": 1,
                    "data": b64(b"x"),
                    "last": true
                }),
            ),
            1_004,
        );
        assert_eq!(upload.status, 400, "{path}: {}", upload.body_text());
    }
    assert!(!fx.root.path().join("escape.txt").exists());
    let too_big = fx.web.handle_at(
        &post(
            "/api/servers/s1/file/upload",
            &owner,
            json!({
                "path": "plugins/big.bin",
                "upload_id": upload_id,
                "offset": 0,
                "total": files::MAX_TRANSFER_BYTES + 1,
                "data": b64(b"x"),
                "last": false
            }),
        ),
        1_005,
    );
    assert_eq!(too_big.status, 413, "{}", too_big.body_text());
    let bad_id = fx.web.handle_at(
        &post(
            "/api/servers/s1/file/upload",
            &owner,
            json!({
                "path": "plugins/bad.bin",
                "upload_id": "short",
                "offset": 0,
                "total": 1,
                "data": b64(b"x"),
                "last": true
            }),
        ),
        1_005,
    );
    assert_eq!(bad_id.status, 400, "{}", bad_id.body_text());
    let out_of_order = fx.web.handle_at(
        &post(
            "/api/servers/s1/file/upload",
            &owner,
            json!({
                "path": "plugins/order.bin",
                "upload_id": "abcdef0123456789",
                "offset": 5,
                "total": 10,
                "data": b64(b"x"),
                "last": false
            }),
        ),
        1_006,
    );
    assert_eq!(out_of_order.status, 400, "{}", out_of_order.body_text());

    for (method, path) in [
        ("POST", "/api/servers/s1/file/download"),
        ("GET", "/api/servers/s1/file/upload"),
        ("GET", "/api/nodes/update"),
        ("GET", "/api/servers/s1/backups/restore"),
        ("GET", "/api/servers/s1/backups/prune"),
    ] {
        let response = if method == "POST" {
            fx.web.handle_at(&post(path, &owner, json!({})), 1_007)
        } else {
            fx.web.handle_at(&get(path, &owner), 1_007)
        };
        assert_eq!(response.status, 405, "{method} {path}");
    }

    let actions = audit_actions(&fx.web);
    assert!(actions.contains(&audit::action::FILE_UPLOAD.to_string()));
    assert!(actions.contains(&audit::action::FILE_DOWNLOAD.to_string()));
}

#[test]
fn backup_restore_and_retention_work_through_the_node_with_audit() {
    let fx = fixture("restore");
    let owner = login_at(&fx.web, "owner", 1_000);
    let created = fx
        .web
        .handle_at(&post("/api/servers/s1/backups", &owner, json!({})), 1_001);
    assert_eq!(created.status, 200, "{}", created.body_text());
    let name = created.json_value().unwrap()["name"]
        .as_str()
        .unwrap()
        .to_string();
    fs::write(fx.server_dir.join("world").join("level.dat"), b"changed").unwrap();

    let started = fx
        .web
        .handle_at(&post("/api/servers/s1/start", &owner, json!({})), 1_002);
    assert_eq!(started.status, 200, "{}", started.body_text());
    let restored = fx.web.handle_at(
        &post(
            "/api/servers/s1/backups/restore",
            &owner,
            json!({ "name": name }),
        ),
        1_003,
    );
    assert_eq!(restored.status, 200, "{}", restored.body_text());
    let body = restored.json_value().unwrap();
    assert_eq!(body["worlds"][0], "world");
    assert_eq!(body["stopped_server"], true);
    assert_eq!(body["restarted_server"], true);
    assert_eq!(body["start_error"], Value::Null);
    assert!(!body["progress"].as_array().unwrap().is_empty());
    let before = body["before"].as_str().unwrap().to_string();
    assert!(before.starts_with("before-restore-"), "{before}");
    assert!(fx.server_dir.join("backups").join(&before).is_file());
    assert_eq!(
        fs::read(fx.server_dir.join("world").join("level.dat")).unwrap(),
        b"world"
    );
    let restart_status = fx
        .web
        .handle_at(&get("/api/servers", &owner), 1_004)
        .json_value()
        .unwrap();
    assert_eq!(restart_status["servers"][0]["status"], "running");
    let missing = fx.web.handle_at(
        &post(
            "/api/servers/s1/backups/restore",
            &owner,
            json!({ "name": "missing.zip" }),
        ),
        1_006,
    );
    assert_eq!(missing.status, 404, "{}", missing.body_text());
    let bad_name = fx.web.handle_at(
        &post(
            "/api/servers/s1/backups/restore",
            &owner,
            json!({ "name": "../escape.zip" }),
        ),
        1_006,
    );
    assert_eq!(bad_name.status, 400, "{}", bad_name.body_text());

    let context = crate::backup::ArchiveContext {
        server_id: "s1".to_string(),
        server_name: "Survival".to_string(),
        minecraft_version: "1.21.4".to_string(),
        loader: "Paper".to_string(),
    };
    for _ in 0..3 {
        crate::backup::create(
            &fx.server_dir,
            &context,
            "world",
            false,
            crate::backup::Reason::Scheduled,
        )
        .unwrap();
    }
    let pruned = fx.web.handle_at(
        &post(
            "/api/servers/s1/backups/prune",
            &owner,
            json!({ "keep": 1, "days": 0 }),
        ),
        1_007,
    );
    assert_eq!(pruned.status, 200, "{}", pruned.body_text());
    assert_eq!(pruned.json_value().unwrap()["removed"], 2);
    let remaining = crate::backup::list(&fx.server_dir);
    assert_eq!(
        remaining
            .iter()
            .filter(|backup| backup.reason == crate::backup::Reason::Scheduled)
            .count(),
        1
    );
    assert!(remaining
        .iter()
        .any(|backup| backup.reason == crate::backup::Reason::Manual));
    assert!(remaining
        .iter()
        .any(|backup| backup.reason == crate::backup::Reason::BeforeRestore));
    let bad_keep = fx.web.handle_at(
        &post(
            "/api/servers/s1/backups/prune",
            &owner,
            json!({ "keep": 0, "days": 0 }),
        ),
        1_008,
    );
    assert_eq!(bad_keep.status, 400, "{}", bad_keep.body_text());

    let actions = audit_actions(&fx.web);
    assert!(actions.contains(&audit::action::BACKUP_RESTORE.to_string()));
    assert!(actions.contains(&audit::action::BACKUP_RETENTION.to_string()));
}

#[test]
fn node_capacity_and_provisioning_check_permissions_and_audit() {
    let fx = fixture("provision");
    let owner = login_at(&fx.web, "owner", 1_000);
    let nodes = fx.web.handle_at(&get("/api/nodes", &owner), 1_001);
    assert_eq!(nodes.status, 200, "{}", nodes.body_text());
    let body = nodes.json_value().unwrap();
    let list = body["nodes"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["local"], true);
    assert_eq!(list[0]["status"], "online");
    assert_eq!(list[0]["stats"]["cpu_percent"], 12.5);
    assert_eq!(
        list[0]["stats"]["memory_total_bytes"],
        8_u64 * 1024 * 1024 * 1024
    );
    assert_eq!(
        list[0]["stats"]["disk_free_bytes"],
        100_u64 * 1024 * 1024 * 1024
    );

    let folder = fx.root.path().join("node-server");
    let created = fx.web.handle_at(
        &post(
            "/api/servers",
            &owner,
            json!({
                "node_id": "local",
                "name": "Node Server",
                "software": "Paper",
                "version": "1.21.4",
                "port": 25580,
                "memory_mb": 2048,
                "folder": folder.to_string_lossy()
            }),
        ),
        1_002,
    );
    assert_eq!(created.status, 200, "{}", created.body_text());
    let created_body = created.json_value().unwrap();
    assert_eq!(created_body["name"], "Node Server");
    assert_eq!(created_body["node_id"], "local");
    assert_eq!(created_body["software"], "Paper");
    assert_eq!(created_body["version"], "1.21.4");
    assert_eq!(created_body["port"], 25580);
    assert_eq!(created_body["memory_mb"], 2048);
    assert!(!created_body["progress"].as_array().unwrap().is_empty());
    assert!(folder.join("server.jar").is_file());
    let data = fx.store.snapshot();
    assert_eq!(data.config.servers.len(), 2);
    let added = data
        .config
        .servers
        .iter()
        .find(|server| server.name == "Node Server")
        .unwrap();
    assert_eq!(added.id, created_body["id"].as_str().unwrap());
    assert_eq!(added.owner, "u-owner");
    assert!(added.node_id.is_empty());
    assert_eq!(added.dir, folder);
    let requests = fx.node.provisioned_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].name, "Node Server");
    assert_eq!(requests[0].port, 25580);
    assert_eq!(requests[0].memory_mb, 2048);
    assert_eq!(requests[0].dir, folder);

    for (label, payload) in [
        (
            "unsupported software",
            json!({
                "name": "Bad Software",
                "software": "BungeeCord",
                "version": "1.21.4",
                "port": 25581,
                "memory_mb": 2048,
                "folder": fx.root.path().join("bad-software").to_string_lossy()
            }),
        ),
        (
            "relative folder",
            json!({
                "name": "Bad Folder",
                "software": "Paper",
                "version": "1.21.4",
                "port": 25581,
                "memory_mb": 2048,
                "folder": "relative/server"
            }),
        ),
        (
            "traversal folder",
            json!({
                "name": "Bad Folder",
                "software": "Paper",
                "version": "1.21.4",
                "port": 25581,
                "memory_mb": 2048,
                "folder": "/srv/../escape"
            }),
        ),
        (
            "bad port",
            json!({
                "name": "Bad Port",
                "software": "Paper",
                "version": "1.21.4",
                "port": 80,
                "memory_mb": 2048,
                "folder": fx.root.path().join("bad-port").to_string_lossy()
            }),
        ),
        (
            "bad memory",
            json!({
                "name": "Bad Memory",
                "software": "Paper",
                "version": "1.21.4",
                "port": 25581,
                "memory_mb": 100,
                "folder": fx.root.path().join("bad-memory").to_string_lossy()
            }),
        ),
        (
            "bad name",
            json!({
                "name": "bad/name",
                "software": "Paper",
                "version": "1.21.4",
                "port": 25581,
                "memory_mb": 2048,
                "folder": fx.root.path().join("bad-name").to_string_lossy()
            }),
        ),
    ] {
        let response = fx
            .web
            .handle_at(&post("/api/servers", &owner, payload), 1_003);
        assert_eq!(response.status, 400, "{label}: {}", response.body_text());
    }
    let unknown_node = fx.web.handle_at(
        &post(
            "/api/servers",
            &owner,
            json!({
                "node_id": "missing-node",
                "name": "Missing Node",
                "software": "Paper",
                "version": "1.21.4",
                "port": 25581,
                "memory_mb": 2048,
                "folder": fx.root.path().join("missing-node").to_string_lossy()
            }),
        ),
        1_004,
    );
    assert_eq!(unknown_node.status, 503, "{}", unknown_node.body_text());
    assert_eq!(fx.node.provisioned_requests().len(), 1);

    let actions = audit_actions(&fx.web);
    assert!(actions.contains(&audit::action::NODE_STATS.to_string()));
    assert!(actions.contains(&audit::action::SERVER_PROVISION.to_string()));
}

#[test]
fn static_bundle_has_accounts_and_own_account_views() {
    let fx = fixture("accounts-assets");
    let html = fx.web.handle(&HttpRequest::new("GET", "/")).body_text();
    for marker in [
        "id=\"accounts-button\"",
        "id=\"account-button\"",
        "Your account",
        "id=\"accounts-view\"",
        "id=\"account-view\"",
        "id=\"account-rows\"",
        "id=\"account-name-form\"",
        "id=\"account-password-form\"",
        "id=\"account-current-password\"",
        "id=\"account-new-password\"",
        "id=\"account-confirm-password\"",
        "id=\"account-password-hint\"",
        "id=\"account-load-error\"",
        "Change password",
        "data-view=\"accounts\"",
        "data-view=\"account\"",
    ] {
        assert!(html.contains(marker), "HTML missing {marker}");
    }
    let js = fx
        .web
        .handle(&HttpRequest::new("GET", "/assets/panel.js"))
        .body_text();
    for marker in [
        "/api/accounts",
        "/api/account",
        "renderAccounts",
        "renderAccount",
        "account-password-form",
        "Password changed",
        "Display name saved",
        "setFieldError('account-load-error', error.message);",
    ] {
        assert!(js.contains(marker), "JS missing {marker}");
    }
    let css = fx
        .web
        .handle(&HttpRequest::new("GET", "/assets/panel.css"))
        .body_text();
    for marker in [".account-form", ".account-grid", ".role-help"] {
        assert!(css.contains(marker), "CSS missing {marker}");
    }
}

#[test]
fn owner_and_admin_see_accounts_but_normal_users_do_not() {
    let fx = fixture("accounts-list");
    let owner = login_at(&fx.web, "owner", 1_000);
    let response = fx.web.handle_at(&get("/api/accounts", &owner), 1_001);
    assert_eq!(response.status, 200, "{}", response.body_text());
    let body = response.json_value().unwrap();
    let accounts = body["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 3);
    let owner_row = accounts
        .iter()
        .find(|account| account["username"] == "owner")
        .unwrap();
    assert_eq!(owner_row["role"], "Owner");
    assert_eq!(owner_row["enabled"], true);
    assert_eq!(owner_row["password_set"], true);
    assert_eq!(owner_row["created_at"], 1);
    assert!(owner_row["last_seen_at"].as_i64().is_some());
    assert!(body["roles"]["Owner"]
        .as_str()
        .unwrap()
        .contains("every user"));
    assert!(body["roles"]["User"].as_str().unwrap().contains("shared"));

    let viewer = login_at(&fx.web, "viewer", 1_002);
    let forbidden = fx.web.handle_at(&get("/api/accounts", &viewer), 1_003);
    assert_eq!(forbidden.status, 403);
    assert!(forbidden.body_text().contains("owners and admins"));
}

#[test]
fn every_signed_in_user_can_view_their_own_account() {
    let fx = fixture("own-account");
    let viewer = login_at(&fx.web, "viewer", 1_000);
    let response = fx.web.handle_at(&get("/api/account", &viewer), 1_001);
    assert_eq!(response.status, 200, "{}", response.body_text());
    let body = response.json_value().unwrap();
    assert_eq!(body["account"]["username"], "viewer");
    assert_eq!(body["account"]["role"], "User");
    assert_eq!(body["account"]["enabled"], true);
    assert_eq!(body["account"]["password_set"], true);
    assert!(body["account"]["last_seen_at"].as_i64().is_some());
    assert!(body["roles"]["Admin"].as_str().is_some());
}

#[test]
fn own_password_change_requires_current_password_and_clear_rules() {
    let fx = fixture("own-password");
    let viewer = login_at(&fx.web, "viewer", 1_000);

    let no_csrf = HttpRequest::new("POST", "/api/account")
        .with_header("cookie", &viewer.cookie)
        .with_json(&json!({ "new_password": "new-secret-pass" }));
    assert_eq!(fx.web.handle_at(&no_csrf, 1_001).status, 403);

    let wrong = fx.web.handle_at(
        &post(
            "/api/account",
            &viewer,
            json!({ "current_password": "wrong-pass", "new_password": "new-secret-pass" }),
        ),
        1_002,
    );
    assert_eq!(wrong.status, 400);
    assert!(wrong.body_text().contains("current password"));

    let short = fx.web.handle_at(
        &post(
            "/api/account",
            &viewer,
            json!({ "current_password": "secret-pass", "new_password": "short" }),
        ),
        1_003,
    );
    assert_eq!(short.status, 400);
    assert!(short.body_text().contains("at least 8"));

    let changed = fx.web.handle_at(
        &post(
            "/api/account",
            &viewer,
            json!({ "current_password": "secret-pass", "new_password": "new-secret-pass" }),
        ),
        1_004,
    );
    assert_eq!(changed.status, 200, "{}", changed.body_text());
    assert_eq!(
        changed.json_value().unwrap()["account"]["password_set"],
        true
    );
    assert!(audit_actions(&fx.web).contains(&audit::action::PASSWORD_SET.to_string()));

    let old_login = fx
        .web
        .handle_at(&login_post("viewer", "secret-pass"), 1_010);
    assert_eq!(old_login.status, 401);
    let new_login = fx
        .web
        .handle_at(&login_post("viewer", "new-secret-pass"), 1_011);
    assert_eq!(new_login.status, 200, "{}", new_login.body_text());
}

#[test]
fn own_display_name_can_be_changed_without_touching_the_owner() {
    let fx = fixture("own-name");
    let viewer = login_at(&fx.web, "viewer", 1_000);
    let renamed = fx.web.handle_at(
        &post("/api/account", &viewer, json!({ "username": "viewer-two" })),
        1_001,
    );
    assert_eq!(renamed.status, 200, "{}", renamed.body_text());
    assert_eq!(
        renamed.json_value().unwrap()["account"]["username"],
        "viewer-two"
    );
    assert!(audit_actions(&fx.web).contains(&audit::action::USER_RENAME.to_string()));

    let duplicate = fx.web.handle_at(
        &post("/api/account", &viewer, json!({ "username": "owner" })),
        1_002,
    );
    assert_eq!(duplicate.status, 400);
    assert!(duplicate.body_text().contains("already in use"));

    let login = fx
        .web
        .handle_at(&login_post("viewer-two", "secret-pass"), 1_010);
    assert_eq!(login.status, 200, "{}", login.body_text());
    let owner =
        fx.store.snapshot().users.iter().any(|user| {
            user.id == "u-owner" && user.role == Role::Owner && user.username == "owner"
        });
    assert!(owner, "the owner account must stay untouched");
}

#[test]
fn auto_login_token_is_single_use_short_lived_and_rejects_bad_tokens() {
    let fx = fixture("auto-login");
    let raw = issue_auto_login_token_in(
        fx.web.store().as_ref(),
        "u-owner",
        1_000,
        AUTO_LOGIN_TTL_SECS,
    )
    .unwrap();
    let stored = fx.store.snapshot().auto_login_tokens;
    assert_eq!(stored.len(), 1);
    assert_ne!(stored[0].token_hash, raw, "only the token hash is stored");
    assert_eq!(stored[0].expires_at, 1_000 + AUTO_LOGIN_TTL_SECS);

    let response = fx.web.handle_at(
        &HttpRequest::new("GET", &format!("/auto-login?token={raw}&next=%2Faccounts")),
        1_001,
    );
    assert_eq!(response.status, 303, "{}", response.body_text());
    assert_eq!(response.header("Location"), Some("/accounts"));
    let set_cookie = response.header("Set-Cookie").unwrap();
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("Secure"));
    assert!(set_cookie.contains("SameSite=Strict"));
    let cookie = set_cookie.split(';').next().unwrap().to_string();
    let session = fx.web.handle_at(
        &HttpRequest::new("GET", "/api/session").with_header("cookie", &cookie),
        1_002,
    );
    assert_eq!(session.status, 200);
    assert_eq!(session.json_value().unwrap()["user"]["username"], "owner");
    assert!(fx.store.snapshot().auto_login_tokens.is_empty());
    assert!(fx
        .store
        .snapshot()
        .audit
        .iter()
        .any(|entry| entry.action == audit::action::SIGN_IN
            && entry.detail.contains("Automatic sign-in")));

    let reused = fx.web.handle_at(
        &HttpRequest::new("GET", &format!("/auto-login?token={raw}")),
        1_003,
    );
    assert_eq!(reused.status, 401);

    let expired = issue_auto_login_token_in(
        fx.web.store().as_ref(),
        "u-owner",
        2_000,
        AUTO_LOGIN_TTL_SECS,
    )
    .unwrap();
    let late = fx.web.handle_at(
        &HttpRequest::new("GET", &format!("/auto-login?token={expired}")),
        2_000 + AUTO_LOGIN_TTL_SECS + 1,
    );
    assert_eq!(late.status, 401);

    let bad = fx.web.handle_at(
        &HttpRequest::new("GET", "/auto-login?token=not-a-real-token"),
        2_100,
    );
    assert_eq!(bad.status, 401);
    assert!(bad.body_text().contains("invalid"));
    let missing = fx
        .web
        .handle_at(&HttpRequest::new("GET", "/auto-login"), 2_101);
    assert_eq!(missing.status, 401);
}

#[test]
fn auto_login_redirect_never_leaves_the_panel() {
    let fx = fixture("auto-login-next");
    let raw = issue_auto_login_token_in(
        fx.web.store().as_ref(),
        "u-owner",
        1_000,
        AUTO_LOGIN_TTL_SECS,
    )
    .unwrap();
    let response = fx.web.handle_at(
        &HttpRequest::new(
            "GET",
            &format!("/auto-login?token={raw}&next=https%3A%2F%2Fevil.example"),
        ),
        1_001,
    );
    assert_eq!(response.status, 303);
    assert_eq!(response.header("Location"), Some("/"));
}

#[test]
fn two_factor_sign_in_requires_a_valid_code_after_setup() {
    let fx = fixture("totp");
    let now = 50_000;
    let session = login_at(&fx.web, "owner", now);
    let begin = fx.web.handle_at(
        &post(
            "/api/account/totp/begin",
            &session,
            json!({ "current_password": "secret-pass" }),
        ),
        now,
    );
    assert_eq!(begin.status, 200, "{}", begin.body_text());
    let setup = &begin.json_value().unwrap()["setup"];
    let secret = setup["secret"].as_str().unwrap().to_string();
    let uri = setup["uri"].as_str().unwrap().to_string();
    assert!(uri.starts_with("otpauth://totp/"));
    let qr_svg = setup["qr_svg"].as_str().unwrap();
    assert!(qr_svg.starts_with("<svg "));
    assert_eq!(qr_svg, crate::qr::svg_for_uri(&uri).unwrap());
    let code = crate::totp::code_at(&secret, now).unwrap();
    let enable = fx.web.handle_at(
        &post(
            "/api/account/totp/enable",
            &session,
            json!({ "code": code }),
        ),
        now,
    );
    assert_eq!(enable.status, 200, "{}", enable.body_text());
    let enable_json = enable.json_value().unwrap();
    assert!(enable_json["account"]["two_factor"] == json!(true));
    let recovery_codes: Vec<String> = enable_json["recovery_codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap().to_string())
        .collect();
    assert_eq!(recovery_codes.len(), 8);
    let stored_text = serde_json::to_string(&fx.store.snapshot()).unwrap();
    assert!(!stored_text.contains(&recovery_codes[0]));
    assert_eq!(fx.store.snapshot().users[0].recovery_code_hashes.len(), 8);

    let without = fx
        .web
        .handle_at(&login_post("owner", "secret-pass"), now + 1);
    assert_eq!(without.status, 401);
    let wrong = fx.web.handle_at(
        &HttpRequest::new("POST", "/api/login")
            .with_remote_ip(IpAddr::V4(Ipv4Addr::LOCALHOST))
            .with_json(
                &json!({ "username": "owner", "password": "secret-pass", "code": "000000" }),
            ),
        now + 2,
    );
    assert_eq!(wrong.status, 401);
    let with_code = fx.web.handle_at(
        &HttpRequest::new("POST", "/api/login")
            .with_remote_ip(IpAddr::V4(Ipv4Addr::LOCALHOST))
            .with_json(&json!({ "username": "owner", "password": "secret-pass", "code": code })),
        now + 3,
    );
    assert_eq!(with_code.status, 200, "{}", with_code.body_text());
    let recovery_login = |code: &str, at: i64| {
        fx.web.handle_at(
            &HttpRequest::new("POST", "/api/login")
                .with_remote_ip(IpAddr::V4(Ipv4Addr::LOCALHOST))
                .with_json(
                    &json!({ "username": "owner", "password": "secret-pass", "code": code }),
                ),
            at,
        )
    };
    assert_eq!(recovery_login(&recovery_codes[0], now + 4).status, 200);
    assert_eq!(recovery_login(&recovery_codes[0], now + 5).status, 401);
    assert_eq!(recovery_login(&recovery_codes[1], now + 6).status, 200);
    assert_eq!(fx.store.snapshot().users[0].recovery_code_hashes.len(), 6);

    // Disabling two-factor requires the password and a valid code.
    let disable_wrong = fx.web.handle_at(
        &post(
            "/api/account/totp/disable",
            &session,
            json!({ "current_password": "wrong-pass", "code": code }),
        ),
        now + 7,
    );
    assert_eq!(disable_wrong.status, 400);
    let disable = fx.web.handle_at(
        &post(
            "/api/account/totp/disable",
            &session,
            json!({ "current_password": "secret-pass", "code": code }),
        ),
        now + 8,
    );
    assert_eq!(disable.status, 200, "{}", disable.body_text());
    assert_eq!(fx.store.snapshot().users[0].recovery_code_hashes.len(), 0);
}

#[test]
fn api_keys_are_read_only_and_revocation_takes_effect() {
    let fx = fixture("api-keys");
    let now = 60_000;
    let session = login_at(&fx.web, "owner", now);
    let created = fx.web.handle_at(
        &post("/api/keys", &session, json!({ "label": "Monitor" })),
        now,
    );
    assert_eq!(created.status, 201, "{}", created.body_text());
    let body = created.json_value().unwrap();
    let token = body["token"].as_str().unwrap().to_string();
    let key_id = body["key"]["id"].as_str().unwrap().to_string();
    assert!(token.starts_with("ck_"));
    assert!(!fx.store.snapshot().api_keys[0].token_hash.contains(&token));

    let read = fx.web.handle_at(
        &HttpRequest::new("GET", "/api/servers")
            .with_header("Authorization", &format!("Bearer {token}")),
        now + 1,
    );
    assert_eq!(read.status, 200, "{}", read.body_text());
    assert_eq!(fx.store.snapshot().api_keys[0].last_used_at, Some(now + 1));
    let other_header = fx.web.handle_at(
        &HttpRequest::new("GET", "/api/servers").with_header("X-API-Key", &token),
        now + 2,
    );
    assert_eq!(other_header.status, 200);
    let write = fx.web.handle_at(
        &HttpRequest::new("POST", "/api/feedback")
            .with_header("Authorization", &format!("Bearer {token}"))
            .with_json(&json!({ "category": "Bug", "message": "test" })),
        now + 3,
    );
    assert_eq!(write.status, 403);

    let revoked = fx.web.handle_at(
        &post("/api/keys/revoke", &session, json!({ "id": key_id })),
        now + 4,
    );
    assert_eq!(revoked.status, 200);
    let after = fx.web.handle_at(
        &HttpRequest::new("GET", "/api/servers")
            .with_header("Authorization", &format!("Bearer {token}")),
        now + 5,
    );
    assert_eq!(after.status, 401);
    let actions = audit_actions(&fx.web);
    assert!(actions.contains(&crate::audit::action::API_KEY_CREATE.to_string()));
    assert!(actions.contains(&crate::audit::action::API_KEY_REVOKE.to_string()));
}

#[test]
fn api_key_expiry_is_shown_and_checked_immediately() {
    let fx = fixture("api-key-expiry");
    let now = 65_000;
    let session = login_at(&fx.web, "owner", now);
    let expired_create = fx.web.handle_at(
        &post(
            "/api/keys",
            &session,
            json!({ "label": "Old", "expires_at": now }),
        ),
        now,
    );
    assert_eq!(expired_create.status, 400);
    let expires_at = now + 60;
    let created = fx.web.handle_at(
        &post(
            "/api/keys",
            &session,
            json!({ "label": "Short", "expires_at": expires_at }),
        ),
        now,
    );
    assert_eq!(created.status, 201, "{}", created.body_text());
    let body = created.json_value().unwrap();
    let token = body["token"].as_str().unwrap().to_string();
    let key_id = body["key"]["id"].as_str().unwrap().to_string();
    assert_eq!(body["key"]["expires_at"], json!(expires_at));
    let list = fx.web.handle_at(&get("/api/keys", &session), now + 1);
    assert_eq!(
        list.json_value().unwrap()["keys"][0]["expires_at"],
        json!(expires_at)
    );
    let key_get = |at: i64| {
        fx.web.handle_at(
            &HttpRequest::new("GET", "/api/servers")
                .with_header("Authorization", &format!("Bearer {token}")),
            at,
        )
    };
    assert_eq!(key_get(now + 59).status, 200);
    assert_eq!(key_get(expires_at).status, 401);
    let revoked = fx.web.handle_at(
        &post("/api/keys/revoke", &session, json!({ "id": key_id })),
        now + 1,
    );
    assert_eq!(revoked.status, 200);
    assert!(fx.store.snapshot().api_keys.is_empty());
}

#[test]
fn disabled_accounts_cannot_sign_in_or_keep_sessions() {
    let fx = fixture("disabled");
    let now = 70_000;
    let owner = login_at(&fx.web, "owner", now);
    let viewer = login_at(&fx.web, "viewer", now);
    let disabled = fx.web.handle_at(
        &post(
            "/api/accounts/disable",
            &owner,
            json!({ "id": "u-viewer", "disabled": true }),
        ),
        now + 1,
    );
    assert_eq!(disabled.status, 200, "{}", disabled.body_text());
    assert_eq!(
        disabled.json_value().unwrap()["account"]["enabled"],
        json!(false)
    );
    let old_session = fx.web.handle_at(&get("/api/account", &viewer), now + 2);
    assert_eq!(old_session.status, 401);
    let relogin = fx
        .web
        .handle_at(&login_post("viewer", "secret-pass"), now + 3);
    assert_eq!(relogin.status, 401);
    let self_disable = fx.web.handle_at(
        &post(
            "/api/accounts/disable",
            &owner,
            json!({ "id": "u-owner", "disabled": true }),
        ),
        now + 4,
    );
    assert_eq!(self_disable.status, 400);
    let enabled = fx.web.handle_at(
        &post(
            "/api/accounts/disable",
            &owner,
            json!({ "id": "u-viewer", "disabled": false }),
        ),
        now + 5,
    );
    assert_eq!(enabled.status, 200);
    assert_eq!(
        fx.web
            .handle_at(&login_post("viewer", "secret-pass"), now + 6)
            .status,
        200
    );
}

#[test]
fn password_reset_forces_a_web_password_change_before_other_routes() {
    let fx = fixture("reset-forced");
    let now = 75_000;
    let owner = login_at(&fx.web, "owner", now);
    let viewer = login_at(&fx.web, "viewer", now);
    let reset = fx.web.handle_at(
        &post(
            "/api/accounts/password",
            &owner,
            json!({ "id": "u-viewer", "password": "reset-pass-1" }),
        ),
        now + 1,
    );
    assert_eq!(reset.status, 200, "{}", reset.body_text());
    assert_eq!(
        reset.json_value().unwrap()["account"]["must_change_password"],
        json!(true)
    );
    let session = fx.web.handle_at(&get("/api/session", &viewer), now + 2);
    assert_eq!(
        session.json_value().unwrap()["user"]["must_change_password"],
        json!(true)
    );
    let blocked = fx.web.handle_at(&get("/api/servers", &viewer), now + 3);
    assert_eq!(blocked.status, 403);
    let own = fx.web.handle_at(&get("/api/account", &viewer), now + 4);
    assert_eq!(
        own.json_value().unwrap()["account"]["must_change_password"],
        json!(true)
    );
    let old_login = fx
        .web
        .handle_at(&login_post("viewer", "secret-pass"), now + 5);
    assert_eq!(old_login.status, 401);
    let reset_login = fx
        .web
        .handle_at(&login_post("viewer", "reset-pass-1"), now + 6);
    assert_eq!(reset_login.status, 200, "{}", reset_login.body_text());
    let new_session = login_with_password(&fx.web, "viewer", "reset-pass-1", now + 7);
    let changed = fx.web.handle_at(
        &post(
            "/api/account",
            &new_session,
            json!({ "current_password": "reset-pass-1", "new_password": "chosen-pass-1" }),
        ),
        now + 8,
    );
    assert_eq!(changed.status, 200, "{}", changed.body_text());
    assert_eq!(
        changed.json_value().unwrap()["account"]["must_change_password"],
        json!(false)
    );
    let allowed = fx
        .web
        .handle_at(&get("/api/servers", &new_session), now + 9);
    assert_eq!(allowed.status, 200, "{}", allowed.body_text());
}

#[test]
fn audit_api_exports_for_owners_only() {
    let fx = fixture("audit-api");
    let now = 80_000;
    let owner = login_at(&fx.web, "owner", now);
    let viewer = login_at(&fx.web, "viewer", now);
    let list = fx.web.handle_at(&get("/api/audit", &owner), now + 1);
    assert_eq!(list.status, 200, "{}", list.body_text());
    assert!(!list.json_value().unwrap()["entries"]
        .as_array()
        .unwrap()
        .is_empty());
    let denied = fx.web.handle_at(&get("/api/audit", &viewer), now + 2);
    assert_eq!(denied.status, 403);
    let csv = fx
        .web
        .handle_at(&get("/api/audit/export?format=csv", &owner), now + 3);
    assert_eq!(csv.status, 200);
    assert!(csv
        .body_text()
        .starts_with("time_utc,actor,actor_id,action,target,detail\n"));
    assert!(csv
        .header("Content-Disposition")
        .unwrap()
        .contains("crafthost-audit.csv"));
    let json_export = fx
        .web
        .handle_at(&get("/api/audit/export?format=json", &owner), now + 4);
    assert_eq!(json_export.status, 200);
    assert!(json_export.body_text().starts_with('['));
    assert!(audit_actions(&fx.web).contains(&crate::audit::action::AUDIT_EXPORT.to_string()));
}

#[test]
fn desktop_panel_starts_on_a_free_loopback_port() {
    let root = Scratch::new("auto-port");
    let server = start_panel_auto(root.path().to_path_buf()).expect("panel starts");
    assert!(server.local_addr().ip().is_loopback());
    assert_ne!(server.local_addr().port(), 0);
    server.wait_ready(Duration::from_secs(3)).unwrap();
    assert!(server.url().starts_with("https://127.0.0.1:"));
    drop(server);
}

#[test]
fn eula_auto_restart_backup_download_and_server_delete_reach_the_panel() {
    let fx = fixture("server-lifecycle");
    let owner = login_at(&fx.web, "owner", 1_000);
    let viewer = login_at(&fx.web, "viewer", 1_001);

    let startup = fx
        .web
        .handle_at(&get("/api/servers/s1/startup", &owner), 1_002);
    assert_eq!(startup.status, 200);
    let startup_json = startup.json_value().unwrap();
    assert_eq!(startup_json["eula_accepted"], false);
    assert_eq!(startup_json["auto_restart"], false);

    let denied = fx
        .web
        .handle_at(&post("/api/servers/s1/eula", &viewer, json!({})), 1_003);
    assert_eq!(denied.status, 403);

    let accepted = fx
        .web
        .handle_at(&post("/api/servers/s1/eula", &owner, json!({})), 1_004);
    assert_eq!(accepted.status, 200, "{}", accepted.body_text());
    assert_eq!(accepted.json_value().unwrap()["eula_accepted"], true);
    assert!(fs::read_to_string(fx.server_dir.join("eula.txt"))
        .unwrap()
        .contains("eula=true"));

    let saved = fx.web.handle_at(
        &post(
            "/api/servers/s1/startup",
            &owner,
            json!({ "auto_restart": true }),
        ),
        1_005,
    );
    assert_eq!(saved.status, 200, "{}", saved.body_text());
    assert_eq!(saved.json_value().unwrap()["auto_restart"], true);
    assert!(fx.store.snapshot().config.find("s1").unwrap().auto_restart);

    let created = fx
        .web
        .handle_at(&post("/api/servers/s1/backups", &owner, json!({})), 1_006);
    assert_eq!(created.status, 200, "{}", created.body_text());
    let backup_name = created.json_value().unwrap()["name"]
        .as_str()
        .unwrap()
        .to_string();
    let download = fx.web.handle_at(
        &get(
            &format!("/api/servers/s1/backups/download?name={backup_name}&offset=0"),
            &viewer,
        ),
        1_007,
    );
    assert_eq!(download.status, 200, "{}", download.body_text());
    let chunk = download.json_value().unwrap();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(chunk["data"].as_str().unwrap())
        .unwrap();
    assert!(bytes.starts_with(b"PK"));
    assert_eq!(chunk["total"].as_u64().unwrap(), bytes.len() as u64);
    assert!(chunk["eof"].as_bool().unwrap());
    assert!(audit_actions(&fx.web).contains(&crate::audit::action::BACKUP_DOWNLOAD.to_string()));
    let bad_download = fx.web.handle_at(
        &get(
            "/api/servers/s1/backups/download?name=../secret.zip",
            &owner,
        ),
        1_008,
    );
    assert_eq!(bad_download.status, 400);

    let delete_get = fx
        .web
        .handle_at(&get("/api/servers/s1/delete", &owner), 1_009);
    assert_eq!(delete_get.status, 405);
    let viewer_delete = fx.web.handle_at(
        &post(
            "/api/servers/s1/delete",
            &viewer,
            json!({ "keep_files": true }),
        ),
        1_010,
    );
    assert_eq!(viewer_delete.status, 403);
    let kept = fx.web.handle_at(
        &post(
            "/api/servers/s1/delete",
            &owner,
            json!({ "keep_files": true }),
        ),
        1_011,
    );
    assert_eq!(kept.status, 200, "{}", kept.body_text());
    assert!(fx.store.snapshot().config.find("s1").is_none());
    assert!(fx.server_dir.join("server.properties").is_file());
    assert!(audit_actions(&fx.web).contains(&crate::audit::action::SERVER_DELETE.to_string()));
}

#[test]
fn deleting_a_server_with_files_removes_only_its_local_folder() {
    let fx = fixture("server-hard-delete");
    let owner = login_at(&fx.web, "owner", 2_000);
    let removed = fx.web.handle_at(
        &post(
            "/api/servers/s1/delete",
            &owner,
            json!({ "keep_files": false }),
        ),
        2_001,
    );
    assert_eq!(removed.status, 200, "{}", removed.body_text());
    assert!(!fx.server_dir.exists());
    assert!(fx.store.snapshot().config.find("s1").is_none());
    assert!(fx.root.path().join("secret.txt").is_file());
}

#[test]
fn account_management_sharing_and_ownership_follow_desktop_rules() {
    let fx = fixture("accounts-sharing");
    let owner = login_at(&fx.web, "owner", 3_000);
    let html = fx.web.handle(&HttpRequest::new("GET", "/")).body_text();
    for marker in [
        "id=\"account-create-form\"",
        "id=\"sharing-section\"",
        "id=\"sharing-owner-form\"",
    ] {
        assert!(html.contains(marker), "missing {marker}");
    }
    let created = fx.web.handle_at(
        &post(
            "/api/accounts",
            &owner,
            json!({ "username": "helper", "role": "User", "password": "helper-pass-1" }),
        ),
        3_001,
    );
    assert_eq!(created.status, 201, "{}", created.body_text());
    let helper_id = created.json_value().unwrap()["account"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let bad_role = fx.web.handle_at(
        &post(
            "/api/accounts",
            &owner,
            json!({ "username": "nobody", "role": "Root", "password": "nobody-pass-1" }),
        ),
        3_002,
    );
    assert_eq!(bad_role.status, 400);
    assert!(bad_role.body_text().contains("Choose Owner, Admin or User"));
    let weak = fx.web.handle_at(
        &post(
            "/api/accounts",
            &owner,
            json!({ "username": "weak", "role": "User", "password": "short" }),
        ),
        3_003,
    );
    assert_eq!(weak.status, 400);

    let boss = fx.web.handle_at(
        &post(
            "/api/accounts",
            &owner,
            json!({ "username": "boss", "role": "Admin", "password": "boss-pass-123" }),
        ),
        3_004,
    );
    assert_eq!(boss.status, 201, "{}", boss.body_text());
    let boss_session = login_with_password(&fx.web, "boss", "boss-pass-123", 3_005);
    let boss_owner = fx.web.handle_at(
        &post(
            "/api/accounts",
            &boss_session,
            json!({ "username": "second-owner", "role": "Owner", "password": "second-owner-pass" }),
        ),
        3_006,
    );
    assert_eq!(boss_owner.status, 403);
    let boss_role = fx.web.handle_at(
        &post(
            "/api/accounts/role",
            &boss_session,
            json!({ "id": helper_id, "role": "Admin" }),
        ),
        3_007,
    );
    assert_eq!(boss_role.status, 400);
    assert!(boss_role.body_text().contains("Only an owner"));
    let renamed = fx.web.handle_at(
        &post(
            "/api/accounts/rename",
            &boss_session,
            json!({ "id": helper_id, "username": "helper-two" }),
        ),
        3_008,
    );
    assert_eq!(renamed.status, 200, "{}", renamed.body_text());
    assert_eq!(
        renamed.json_value().unwrap()["account"]["username"],
        "helper-two"
    );
    let reset = fx.web.handle_at(
        &post(
            "/api/accounts/password",
            &boss_session,
            json!({ "id": helper_id, "password": "reset-pass-99" }),
        ),
        3_009,
    );
    assert_eq!(reset.status, 200, "{}", reset.body_text());
    let promoted = fx.web.handle_at(
        &post(
            "/api/accounts/role",
            &owner,
            json!({ "id": helper_id, "role": "Admin" }),
        ),
        3_010,
    );
    assert_eq!(promoted.status, 200, "{}", promoted.body_text());
    let helper = login_with_password(&fx.web, "helper-two", "reset-pass-99", 3_011);
    assert_eq!(helper_own_role(&fx.web, &helper), "Admin");

    let no_manage = fx
        .web
        .handle_at(&get("/api/servers/s1/sharing", &helper), 3_012);
    assert_eq!(no_manage.status, 403);
    let shared = fx.web.handle_at(
        &post(
            "/api/servers/s1/sharing",
            &owner,
            json!({ "user_id": "u-outsider", "access": "control" }),
        ),
        3_013,
    );
    assert_eq!(shared.status, 200, "{}", shared.body_text());
    let shared_body = shared.json_value().unwrap();
    assert_eq!(shared_body["owner_name"], "owner");
    let shares = shared_body["shares"].as_array().unwrap();
    assert!(shares
        .iter()
        .any(|share| share["user_id"] == "u-outsider" && share["access"] == "control"));
    let bad_access = fx.web.handle_at(
        &post(
            "/api/servers/s1/sharing",
            &owner,
            json!({ "user_id": "u-outsider", "access": "root" }),
        ),
        3_014,
    );
    assert_eq!(bad_access.status, 400);
    let self_share = fx.web.handle_at(
        &post(
            "/api/servers/s1/sharing",
            &owner,
            json!({ "user_id": "u-owner", "access": "view" }),
        ),
        3_015,
    );
    assert_eq!(self_share.status, 400);
    let removed = fx.web.handle_at(
        &post(
            "/api/servers/s1/sharing/remove",
            &owner,
            json!({ "user_id": "u-viewer" }),
        ),
        3_016,
    );
    assert_eq!(removed.status, 200, "{}", removed.body_text());
    assert!(!removed.json_value().unwrap()["shares"]
        .as_array()
        .unwrap()
        .iter()
        .any(|share| share["user_id"] == "u-viewer"));
    let helper_transfer = fx.web.handle_at(
        &post(
            "/api/servers/s1/owner",
            &helper,
            json!({ "user_id": "u-outsider" }),
        ),
        3_017,
    );
    assert_eq!(helper_transfer.status, 403);
    let transferred = fx.web.handle_at(
        &post(
            "/api/servers/s1/owner",
            &owner,
            json!({ "user_id": "u-outsider" }),
        ),
        3_018,
    );
    assert_eq!(transferred.status, 200, "{}", transferred.body_text());
    let transferred_body = transferred.json_value().unwrap();
    assert_eq!(transferred_body["owner_id"], "u-outsider");
    assert_eq!(transferred_body["owner_name"], "outsider");
    assert!(!transferred_body["shares"]
        .as_array()
        .unwrap()
        .iter()
        .any(|share| share["user_id"] == "u-outsider"));

    let deleted = fx.web.handle_at(
        &post("/api/accounts/delete", &owner, json!({ "id": helper_id })),
        3_019,
    );
    assert_eq!(deleted.status, 200, "{}", deleted.body_text());
    let old_session = fx.web.handle_at(&get("/api/account", &helper), 3_020);
    assert_eq!(old_session.status, 401);
    let actions = audit_actions(&fx.web);
    for expected in [
        crate::audit::action::USER_CREATE,
        crate::audit::action::USER_RENAME,
        crate::audit::action::PASSWORD_SET,
        crate::audit::action::ROLE_CHANGE,
        crate::audit::action::SHARE_CHANGE,
        crate::audit::action::OWNER_TRANSFER,
        crate::audit::action::USER_DELETE,
    ] {
        assert!(
            actions.contains(&expected.to_string()),
            "missing audit {expected}"
        );
    }
}

struct ModrinthStub {
    base: String,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ModrinthStub {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        let stop = Arc::new(AtomicBool::new(false));
        let running = Arc::clone(&stop);
        let search_body = r#"{"hits":[{"project_id":"p1","slug":"test-plugin","title":"Test Plugin","description":"A test plugin","author":"Builder","downloads":1234,"icon_url":"","latest_version":"1.0","date_updated":"2026-01-02T00:00:00Z","versions":["1.21.4"],"categories":["paper"],"project_type":"plugin","server_side":"required"}],"offset":0,"limit":20,"total_hits":1}"#.to_string();
        let pack_search_body = r#"{"hits":[{"project_id":"p2","slug":"server-pack","title":"Server Pack","description":"A small modpack with a server part","author":"Builder","downloads":4321,"icon_url":"","latest_version":"1.0","versions":["1.21.4"],"categories":["fabric"],"project_type":"modpack","server_side":"required"}],"offset":0,"limit":20,"total_hits":1}"#.to_string();
        let jar = b"PK\x03\x04crafthost-test-plugin".to_vec();
        let version_body = format!(
            r#"[{{"id":"ver-1","name":"Release 1.0","version_number":"1.0","version_type":"release","game_versions":["1.21.4"],"loaders":["paper"],"date_published":"2026-01-01T00:00:00Z","environment":"server_only","files":[{{"url":"http://127.0.0.1:{port}/files/test-plugin-1.0.jar","filename":"test-plugin-1.0.jar","primary":true,"size":{}}}]}}]"#,
            jar.len()
        );
        let client_version_body = format!(
            r#"[{{"id":"client-1","name":"Client 1.0","version_number":"1.0","version_type":"release","game_versions":["1.21.4"],"loaders":["paper"],"date_published":"2026-01-01T00:00:00Z","environment":"client_only","files":[{{"url":"http://127.0.0.1:{port}/files/test-plugin-1.0.jar","filename":"client-only.jar","primary":true,"size":{}}}]}}]"#,
            jar.len()
        );
        let old_version_body = format!(
            r#"[{{"id":"old-1","name":"Old 1.0","version_number":"1.0","version_type":"release","game_versions":["1.20.1"],"loaders":["paper"],"date_published":"2026-01-01T00:00:00Z","environment":"server_only","files":[{{"url":"http://127.0.0.1:{port}/files/old-plugin-1.0.jar","filename":"old-plugin-1.0.jar","primary":true,"size":{}}}]}}]"#,
            jar.len()
        );
        let dep_version_body = format!(
            r#"[{{"id":"ver-main","name":"Main 1.0","version_number":"1.0","version_type":"release","game_versions":["1.21.4"],"loaders":["paper"],"date_published":"2026-01-01T00:00:00Z","environment":"server_only","files":[{{"url":"http://127.0.0.1:{port}/files/dep-plugin-1.0.jar","filename":"dep-plugin-1.0.jar","primary":true,"size":{}}}],"dependencies":[{{"project_id":"p-dep","version_id":"ver-dep","dependency_type":"required"}}]}}]"#,
            jar.len()
        );
        let library_version_body = format!(
            r#"[{{"id":"ver-dep","name":"Library 1.0","version_number":"1.0","version_type":"release","game_versions":["1.21.4"],"loaders":["paper"],"date_published":"2026-01-01T00:00:00Z","environment":"server_only","files":[{{"url":"http://127.0.0.1:{port}/files/library-1.0.jar","filename":"library-1.0.jar","primary":true,"size":{}}}]}}]"#,
            jar.len()
        );
        let mod_bytes = b"PK\x03\x04crafthost-test-mod".to_vec();
        let mod_sha1 = crate::content_install::sha1_hex_bytes(&mod_bytes);
        let index = format!(
            r#"{{"game":"minecraft","formatVersion":1,"versionId":"pack-ver-1","name":"Server Pack","files":[{{"path":"mods/mod-a.jar","hashes":{{"sha1":"{mod_sha1}"}},"env":{{"client":"required","server":"required"}},"downloads":["http://127.0.0.1:{port}/files/mod-a.jar"],"fileSize":{}}},{{"path":"mods/client-b.jar","hashes":{{"sha1":"{mod_sha1}"}},"env":{{"client":"required","server":"unsupported"}},"downloads":["http://127.0.0.1:{port}/files/client-b.jar"],"fileSize":{}}}]}}"#,
            mod_bytes.len(),
            mod_bytes.len()
        );
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let options = zip::write::SimpleFileOptions::default();
            for (name, data) in [
                ("modrinth.index.json", index.as_bytes()),
                ("overrides/config/shared.cfg", b"shared"),
                ("server-overrides/config/shared.cfg", b"server-wins"),
                ("client-overrides/config/client.cfg", b"client"),
            ] {
                zip.start_file(name, options).unwrap();
                zip.write_all(data).unwrap();
            }
            zip.finish().unwrap();
        }
        let mrpack = cursor.into_inner();
        let pack_version_body = format!(
            r#"[{{"id":"pack-ver-1","name":"Release 1.0","version_number":"1.0","version_type":"release","game_versions":["1.21.4"],"loaders":["fabric"],"date_published":"2026-01-01T00:00:00Z","environment":"server","files":[{{"url":"http://127.0.0.1:{port}/files/server-pack.mrpack","filename":"server-pack.mrpack","primary":true,"size":{}}}]}}]"#,
            mrpack.len()
        );
        let handle = std::thread::spawn(move || {
            while !running.load(Ordering::Relaxed) {
                let (mut stream, _) = match listener.accept() {
                    Ok(accepted) => accepted,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                        continue;
                    }
                    Err(_) => break,
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                loop {
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&request);
                let path = text
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_string();
                seen.lock().unwrap().push(path.clone());
                let (status, content_type, body): (u16, &str, Vec<u8>) = if path
                    .starts_with("/search")
                {
                    if path.contains("server-pack") {
                        (
                            200,
                            "application/json",
                            pack_search_body.as_bytes().to_vec(),
                        )
                    } else {
                        (200, "application/json", search_body.as_bytes().to_vec())
                    }
                } else if path.starts_with("/project/client-only/version") {
                    (
                        200,
                        "application/json",
                        client_version_body.as_bytes().to_vec(),
                    )
                } else if path.starts_with("/project/client-only") {
                    (
                        200,
                        "application/json",
                        br#"{"id":"p3","slug":"client-only","title":"Client Only","server_side":"unsupported","project_type":"mod"}"#.to_vec(),
                    )
                } else if path.starts_with("/project/old-plugin/version") {
                    (
                        200,
                        "application/json",
                        old_version_body.as_bytes().to_vec(),
                    )
                } else if path.starts_with("/project/old-plugin") {
                    (
                        200,
                        "application/json",
                        br#"{"id":"p-old","slug":"old-plugin","title":"Old Plugin","server_side":"required","project_type":"plugin"}"#.to_vec(),
                    )
                } else if path.starts_with("/project/dep-plugin/version") {
                    (
                        200,
                        "application/json",
                        dep_version_body.as_bytes().to_vec(),
                    )
                } else if path.starts_with("/project/dep-plugin")
                    || path.starts_with("/project/p-main")
                {
                    (
                        200,
                        "application/json",
                        br#"{"id":"p-main","slug":"dep-plugin","title":"Dependency Plugin","server_side":"required","project_type":"plugin"}"#.to_vec(),
                    )
                } else if path.starts_with("/project/p-dep") {
                    (
                        200,
                        "application/json",
                        br#"{"id":"p-dep","slug":"library-plugin","title":"Library Plugin","server_side":"required","project_type":"plugin"}"#.to_vec(),
                    )
                } else if path.starts_with("/project/library-plugin/version") {
                    (
                        200,
                        "application/json",
                        library_version_body.as_bytes().to_vec(),
                    )
                } else if path.starts_with("/project/test-plugin/version") {
                    (200, "application/json", version_body.as_bytes().to_vec())
                } else if path.starts_with("/project/test-plugin") {
                    (
                            200,
                            "application/json",
                            br#"{"id":"p1","slug":"test-plugin","title":"Test Plugin","server_side":"required","project_type":"plugin"}"#.to_vec(),
                        )
                } else if path.starts_with("/project/server-pack/version") {
                    (
                        200,
                        "application/json",
                        pack_version_body.as_bytes().to_vec(),
                    )
                } else if path.starts_with("/project/server-pack") {
                    (
                            200,
                            "application/json",
                            br#"{"id":"p2","slug":"server-pack","title":"Server Pack","server_side":"required","project_type":"modpack"}"#.to_vec(),
                        )
                } else if path == "/files/test-plugin-1.0.jar"
                    || path == "/files/old-plugin-1.0.jar"
                    || path == "/files/dep-plugin-1.0.jar"
                    || path == "/files/library-1.0.jar"
                {
                    (200, "application/java-archive", jar.clone())
                } else if path == "/files/server-pack.mrpack" {
                    (200, "application/zip", mrpack.clone())
                } else if path == "/files/mod-a.jar" {
                    (200, "application/java-archive", mod_bytes.clone())
                } else {
                    (404, "application/json", b"{}".to_vec())
                };
                let head = format!(
                    "HTTP/1.1 {status} Stub\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        Self {
            base: format!("http://127.0.0.1:{port}"),
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn finish(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            handle.join().unwrap();
        }
    }
}

#[test]
fn modrinth_search_versions_and_install_work_for_a_local_server() {
    let stub = ModrinthStub::start();
    let fx = fixture_with_modrinth("modrinth", &stub.base);
    let owner = login_at(&fx.web, "owner", 4_000);
    let search = fx.web.handle_at(
        &get(
            "/api/servers/s1/modrinth/search?kind=plugins&query=test&sort=downloads&offset=0",
            &owner,
        ),
        4_001,
    );
    assert_eq!(search.status, 200, "{}", search.body_text());
    let body = search.json_value().unwrap();
    assert_eq!(body["kind"], "plugins");
    assert_eq!(body["hits"][0]["slug"], "test-plugin");
    assert_eq!(body["hits"][0]["title"], "Test Plugin");
    assert_eq!(body["hits"][0]["downloads"], 1234);
    assert_eq!(body["hits"][0]["updated"], "2026-01-02T00:00:00Z");
    assert_eq!(body["hits"][0]["matched_file"], "test-plugin-1.0.jar");
    assert_eq!(body["can_control"], true);
    let kinds: Vec<&str> = body["kinds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"plugins"));
    assert!(!kinds.contains(&"mods"));
    let unavailable = fx.web.handle_at(
        &get("/api/servers/s1/modrinth/search?kind=mods", &owner),
        4_002,
    );
    assert_eq!(unavailable.status, 400);
    assert!(unavailable.body_text().contains("not available"));
    let versions = fx.web.handle_at(
        &get(
            "/api/servers/s1/modrinth/versions?kind=plugins&slug=test-plugin",
            &owner,
        ),
        4_003,
    );
    assert_eq!(versions.status, 200, "{}", versions.body_text());
    let versions_body = versions.json_value().unwrap();
    assert_eq!(versions_body["choices"][0]["version_id"], "ver-1");
    assert_eq!(versions_body["choices"][0]["exact"], true);
    assert_eq!(versions_body["choices"][0]["game_version"], "1.21.4");
    let viewer = login_at(&fx.web, "viewer", 4_004);
    let denied = fx.web.handle_at(
        &post(
            "/api/servers/s1/modrinth/install",
            &viewer,
            json!({ "kind": "plugins", "slug": "test-plugin", "version_id": "ver-1" }),
        ),
        4_005,
    );
    assert_eq!(denied.status, 403);
    let installed = fx.web.handle_at(
        &post(
            "/api/servers/s1/modrinth/install",
            &owner,
            json!({ "kind": "plugins", "slug": "test-plugin", "version_id": "ver-1" }),
        ),
        4_006,
    );
    assert_eq!(installed.status, 200, "{}", installed.body_text());
    let installed_body = installed.json_value().unwrap();
    assert_eq!(installed_body["installed"]["folder"], "plugins");
    assert_eq!(
        installed_body["installed"]["file_name"],
        "test-plugin-1.0.jar"
    );
    assert!(
        !installed_body["installed"]["backup_file"]
            .as_str()
            .unwrap()
            .is_empty(),
        "an automatic before-install backup is written"
    );
    let backups = crate::backup::list(&fx.server_dir);
    assert!(
        backups
            .iter()
            .any(|backup| backup.reason == crate::backup::Reason::BeforeInstall),
        "expected a BeforeInstall backup"
    );
    let jar = fx.server_dir.join("plugins").join("test-plugin-1.0.jar");
    assert!(jar.is_file());
    assert_eq!(&fs::read(&jar).unwrap()[..2], b"PK");
    let mods = fx
        .web
        .handle_at(&get("/api/servers/s1/mods", &owner), 4_007);
    let mods_body = mods.json_value().unwrap();
    assert!(mods_body["content_kinds"]
        .as_array()
        .unwrap()
        .iter()
        .any(|kind| kind == "plugins"));
    let installed_file = &mods_body["files"][0];
    assert_eq!(installed_file["title"], "Test Plugin");
    assert_eq!(installed_file["version"], "1.0");
    assert_eq!(installed_file["source"], "Modrinth");
    assert_eq!(installed_file["update_hint"], "Not checked");
    let updates = fx
        .web
        .handle_at(&get("/api/servers/s1/mods/updates", &owner), 4_007);
    assert_eq!(updates.status, 200, "{}", updates.body_text());
    let updates_body = updates.json_value().unwrap();
    assert_eq!(
        updates_body["updates"][0]["file_name"],
        "test-plugin-1.0.jar"
    );
    assert_eq!(updates_body["updates"][0]["hint"], "Up to date");
    assert_eq!(updates_body["updates"][0]["latest_version"], "1.0");
    assert_eq!(updates_body["updates"][0]["slug"], "test-plugin");
    assert_eq!(updates_body["updates"][0]["kind"], "plugins");
    assert_eq!(updates_body["updates"][0]["version_id"], "");
    let incompatible = fx.web.handle_at(
        &post(
            "/api/servers/s1/modrinth/install",
            &owner,
            json!({ "kind": "plugins", "slug": "test-plugin", "version_id": "ver-missing" }),
        ),
        4_007,
    );
    assert_eq!(incompatible.status, 400, "{}", incompatible.body_text());
    assert!(
        incompatible.body_text().contains("not compatible"),
        "{}",
        incompatible.body_text()
    );
    let client_only = fx.web.handle_at(
        &post(
            "/api/servers/s1/modrinth/install",
            &owner,
            json!({ "kind": "plugins", "slug": "client-only", "version_id": "client-1" }),
        ),
        4_007,
    );
    assert_eq!(client_only.status, 400, "{}", client_only.body_text());
    assert!(
        client_only.body_text().contains("client-side"),
        "{}",
        client_only.body_text()
    );
    let removed = fx.web.handle_at(
        &post(
            "/api/servers/s1/mods/delete",
            &owner,
            json!({ "folder": "plugins", "name": "test-plugin-1.0.jar" }),
        ),
        4_007,
    );
    assert_eq!(removed.status, 200, "{}", removed.body_text());
    assert_eq!(
        removed.json_value().unwrap()["files"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert!(!jar.exists());
    let mods_after_delete = fx
        .web
        .handle_at(&get("/api/servers/s1/mods", &owner), 4_007);
    assert_eq!(
        mods_after_delete.json_value().unwrap()["files"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert!(audit_actions(&fx.web).contains(&audit::action::CONTENT_INSTALL.to_string()));

    // The same stub now serves a Fabric modpack with a server part. The panel
    // classifies it, lists the install button data and installs only the server
    // files with their overrides while skipping client-only entries.
    fx.store
        .update(&mut |data| {
            data.config.servers[0].software = "Fabric".to_string();
            Ok(())
        })
        .unwrap();
    let pack_search = fx.web.handle_at(
        &get(
            "/api/servers/s1/modrinth/search?kind=modpacks&query=server-pack",
            &owner,
        ),
        4_008,
    );
    assert_eq!(pack_search.status, 200, "{}", pack_search.body_text());
    let pack_search_body = pack_search.json_value().unwrap();
    assert_eq!(pack_search_body["kind"], "modpacks");
    let pack_kinds: Vec<&str> = pack_search_body["kinds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    assert!(pack_kinds.contains(&"modpacks"));
    assert!(pack_kinds.contains(&"shaders"));
    assert_eq!(pack_search_body["hits"][0]["slug"], "server-pack");
    let pack_versions = fx.web.handle_at(
        &get(
            "/api/servers/s1/modrinth/versions?kind=modpacks&slug=server-pack",
            &owner,
        ),
        4_009,
    );
    assert_eq!(pack_versions.status, 200, "{}", pack_versions.body_text());
    let pack_versions_body = pack_versions.json_value().unwrap();
    assert_eq!(pack_versions_body["server_part"], "has_server_part");
    assert_eq!(pack_versions_body["choices"][0]["version_id"], "pack-ver-1");
    assert_eq!(
        pack_versions_body["choices"][0]["filename"],
        "server-pack.mrpack"
    );
    let pack_installed = fx.web.handle_at(
        &post(
            "/api/servers/s1/modrinth/install",
            &owner,
            json!({ "kind": "modpacks", "slug": "server-pack", "version_id": "pack-ver-1" }),
        ),
        4_010,
    );
    assert_eq!(pack_installed.status, 200, "{}", pack_installed.body_text());
    let pack_installed_body = pack_installed.json_value().unwrap();
    assert_eq!(
        pack_installed_body["installed"]["file_name"],
        "server-pack.mrpack"
    );
    assert_eq!(
        fs::read(fx.server_dir.join("mods/mod-a.jar")).unwrap(),
        b"PK\x03\x04crafthost-test-mod"
    );
    assert_eq!(
        fs::read(fx.server_dir.join("config/shared.cfg")).unwrap(),
        b"server-wins"
    );
    assert!(!fx.server_dir.join("mods/client-b.jar").exists());
    assert!(!fx.server_dir.join("client-overrides").exists());
    let seen = stub.requests.lock().unwrap().clone();
    assert!(seen.iter().any(|path| path == "/files/server-pack.mrpack"));
    assert!(seen.iter().any(|path| path == "/files/mod-a.jar"));
    assert!(!seen.iter().any(|path| path.contains("client-b.jar")));
    stub.finish();
}

#[test]
fn modrinth_rejects_mismatched_versions_and_installs_required_dependencies_with_backup() {
    let stub = ModrinthStub::start();
    let fx = fixture_with_modrinth("modrinth-deps", &stub.base);
    let owner = login_at(&fx.web, "owner", 4_100);

    // A build for another Minecraft version is shown with a clear reason and a
    // disabled install state. Even a direct install request places no file.
    let old_versions = fx.web.handle_at(
        &get(
            "/api/servers/s1/modrinth/versions?kind=plugins&slug=old-plugin",
            &owner,
        ),
        4_101,
    );
    assert_eq!(old_versions.status, 200, "{}", old_versions.body_text());
    let old_body = old_versions.json_value().unwrap();
    assert_eq!(old_body["choices"][0]["installable"], false);
    assert!(
        old_body["choices"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("Not compatible with Minecraft 1.21.4"),
        "{}",
        old_versions.body_text()
    );
    let rejected = fx.web.handle_at(
        &post(
            "/api/servers/s1/modrinth/install",
            &owner,
            json!({ "kind": "plugins", "slug": "old-plugin", "version_id": "old-1" }),
        ),
        4_102,
    );
    assert_eq!(rejected.status, 400, "{}", rejected.body_text());
    assert!(
        rejected.body_text().contains("not compatible")
            && rejected.body_text().contains("No file was installed"),
        "{}",
        rejected.body_text()
    );
    assert!(!fx.server_dir.join("plugins/old-plugin-1.0.jar").exists());

    // Required dependencies are resolved and offered before install.
    let dep_versions = fx.web.handle_at(
        &get(
            "/api/servers/s1/modrinth/versions?kind=plugins&slug=dep-plugin",
            &owner,
        ),
        4_103,
    );
    assert_eq!(dep_versions.status, 200, "{}", dep_versions.body_text());
    let dep_body = dep_versions.json_value().unwrap();
    assert_eq!(dep_body["choices"][0]["installable"], true);
    let dependency = &dep_body["choices"][0]["dependencies"][0];
    assert_eq!(dependency["title"], "Library Plugin");
    assert_eq!(dependency["filename"], "library-1.0.jar");
    assert_eq!(dependency["error"], "");

    let installed = fx.web.handle_at(
        &post(
            "/api/servers/s1/modrinth/install",
            &owner,
            json!({
                "kind": "plugins",
                "slug": "dep-plugin",
                "version_id": "ver-main",
                "install_dependencies": true
            }),
        ),
        4_104,
    );
    assert_eq!(installed.status, 200, "{}", installed.body_text());
    let installed_body = installed.json_value().unwrap();
    assert_eq!(
        installed_body["installed"]["dependencies_installed"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let backup_file = installed_body["installed"]["backup_file"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!backup_file.is_empty());
    assert!(fx.server_dir.join("plugins/dep-plugin-1.0.jar").is_file());
    assert!(fx.server_dir.join("plugins/library-1.0.jar").is_file());
    let backup = crate::backup::list(&fx.server_dir)
        .into_iter()
        .find(|backup| backup.reason == crate::backup::Reason::BeforeInstall)
        .expect("automatic before-install backup");
    assert_eq!(backup.name, backup_file);
    let archive = std::fs::File::open(&backup.path).unwrap();
    let mut zip = zip::ZipArchive::new(archive).unwrap();
    let names: Vec<String> = (0..zip.len())
        .map(|index| zip.by_index(index).unwrap().name().to_string())
        .collect();
    assert!(
        names.iter().any(|name| name == "plugins/config.yml"),
        "backup should contain the existing plugins folder: {names:?}"
    );
    assert!(
        !names.iter().any(|name| name.contains("dep-plugin-1.0.jar")),
        "backup must be written before the new file is placed: {names:?}"
    );
    stub.finish();
}

#[test]
fn start_collects_content_warnings_and_panel_shows_them() {
    let fx = fixture("content-warnings");
    fs::write(fx.server_dir.join("plugins/warn.jar"), b"PK\x03\x04").unwrap();
    fs::create_dir_all(fx.server_dir.join("mods")).unwrap();
    let client_mod = fs::File::create(fx.server_dir.join("mods/client-only.jar")).unwrap();
    let mut jar = zip::ZipWriter::new(client_mod);
    jar.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default())
        .unwrap();
    std::io::Write::write_all(
        &mut jar,
        br#"{"schemaVersion":1,"id":"client-only","name":"Client Only Mod","environment":"client"}"#,
    )
    .unwrap();
    jar.finish().unwrap();
    let record_path = crate::content_install::metadata_path(fx.root.path(), "s1");
    crate::content_install::record_install(
        &record_path,
        crate::content_install::InstallRecord {
            project_id: "p-warn".to_string(),
            slug: "warn-plugin".to_string(),
            title: "Warn Plugin".to_string(),
            version_id: "ver-warn".to_string(),
            version_number: "1.0".to_string(),
            game_version: "1.20.1".to_string(),
            loader: "paper".to_string(),
            kind: crate::content_install::InstallContentKind::Plugins,
            file_name: "warn.jar".to_string(),
            installed_at_unix: 1,
            required_dependencies: vec![crate::content_install::RequiredDependency {
                project_id: "p-missing".to_string(),
                version_id: None,
                slug: "missing-lib".to_string(),
                title: "Missing Library".to_string(),
            }],
        },
    )
    .unwrap();
    let now = crate::schedule::unix_now();
    let owner = login_at(&fx.web, "owner", now);
    let before_start = fx
        .web
        .handle_at(&get("/api/servers/s1/content-warnings", &owner), now + 1);
    assert_eq!(before_start.status, 200, "{}", before_start.body_text());
    assert!(before_start.json_value().unwrap()["checked_at"].is_null());
    let started = fx
        .web
        .handle_at(&post("/api/servers/s1/start", &owner, json!({})), now + 2);
    assert_eq!(started.status, 200, "{}", started.body_text());
    let warnings = fx
        .web
        .handle_at(&get("/api/servers/s1/content-warnings", &owner), now + 3);
    assert_eq!(warnings.status, 200, "{}", warnings.body_text());
    let body = warnings.json_value().unwrap();
    assert_eq!(body["server_id"], "s1");
    assert!(body["checked_at"].as_u64().is_some());
    let warnings = body["warnings"].as_array().unwrap();
    assert!(warnings
        .iter()
        .any(|warning| warning["kind"] == "missing_dependency"
            && warning["message"]
                .as_str()
                .unwrap()
                .contains("Missing Library")));
    assert!(warnings
        .iter()
        .any(|warning| warning["kind"] == "wrong_version"
            && warning["message"].as_str().unwrap().contains("1.20.1")));
    assert!(warnings
        .iter()
        .any(|warning| warning["kind"] == "client_only"
            && warning["file_name"] == "client-only.jar"
            && warning["message"].as_str().unwrap().contains("client-only")));
}

#[test]
fn full_properties_and_server_creation_options_are_saved() {
    let fx = fixture("full-properties");
    let owner = login_at(&fx.web, "owner", 5_000);
    let updated = fx.web.handle_at(
        &post(
            "/api/servers/s1/properties",
            &owner,
            json!({
                "spawn_protection": 8,
                "player_idle_timeout": 15,
                "enforce_whitelist": true,
                "hardcore": true,
                "allow_nether": false,
                "enable_command_block": true,
                "force_gamemode": true,
                "spawn_monsters": false,
                "generate_structures": false,
                "level_seed": "12345",
                "level_type": "minecraft:flat"
            }),
        ),
        5_001,
    );
    assert_eq!(updated.status, 200, "{}", updated.body_text());
    let body = updated.json_value().unwrap();
    assert_eq!(body["spawn_protection"], 8);
    assert_eq!(body["player_idle_timeout"], 15);
    assert_eq!(body["enforce_whitelist"], true);
    assert_eq!(body["hardcore"], true);
    assert_eq!(body["allow_nether"], false);
    assert_eq!(body["enable_command_block"], true);
    assert_eq!(body["force_gamemode"], true);
    assert_eq!(body["spawn_monsters"], false);
    assert_eq!(body["generate_structures"], false);
    assert_eq!(body["level_seed"], "12345");
    assert_eq!(body["level_type"], "minecraft:flat");
    let file = fs::read_to_string(fx.server_dir.join("server.properties")).unwrap();
    for line in [
        "spawn-protection=8",
        "player-idle-timeout=15",
        "enforce-whitelist=true",
        "hardcore=true",
        "allow-nether=false",
        "enable-command-block=true",
        "force-gamemode=true",
        "spawn-monsters=false",
        "generate-structures=false",
        "level-seed=12345",
        "level-type=minecraft:flat",
    ] {
        assert!(file.contains(line), "missing {line} in {file}");
    }
    for (label, payload) in [
        ("spawn protection", json!({ "spawn_protection": 65 })),
        ("idle kick", json!({ "player_idle_timeout": 1441 })),
        ("level type", json!({ "level_type": "bad type" })),
        ("level seed", json!({ "level_seed": "line\nbreak" })),
    ] {
        let response = fx
            .web
            .handle_at(&post("/api/servers/s1/properties", &owner, payload), 5_002);
        assert_eq!(response.status, 400, "{label}: {}", response.body_text());
    }

    let folder = fx.root.path().join("option-server");
    let created = fx.web.handle_at(
        &post(
            "/api/servers",
            &owner,
            json!({
                "node_id": "",
                "name": "Option Server",
                "software": "Purpur",
                "version": "1.21.4",
                "port": 25582,
                "memory_mb": 2048,
                "folder": folder.to_string_lossy(),
                "players": 12,
                "motd": "Custom MOTD",
                "accept_eula": true,
                "start_after": true
            }),
        ),
        5_003,
    );
    assert_eq!(created.status, 200, "{}", created.body_text());
    let created_body = created.json_value().unwrap();
    assert_eq!(created_body["started"], true);
    assert!(created_body["start_error"].is_null());
    let requests = fx.node.provisioned_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].players, 12);
    assert_eq!(requests[0].motd, "Custom MOTD");
    assert!(requests[0].accept_eula);
    assert_eq!(fx.node.start_count(), 1);

    let eula_needed = fx.web.handle_at(
        &post(
            "/api/servers",
            &owner,
            json!({
                "node_id": "",
                "name": "No EULA Server",
                "software": "Paper",
                "version": "1.21.4",
                "port": 25583,
                "memory_mb": 2048,
                "folder": fx.root.path().join("no-eula-server").to_string_lossy(),
                "accept_eula": false,
                "start_after": true
            }),
        ),
        5_004,
    );
    assert_eq!(eula_needed.status, 400);
    assert!(eula_needed.body_text().contains("EULA"));
    assert_eq!(fx.node.provisioned_requests().len(), 1);
    let no_eula = fx.web.handle_at(
        &post(
            "/api/servers",
            &owner,
            json!({
                "node_id": "",
                "name": "No EULA Server",
                "software": "Paper",
                "version": "1.21.4",
                "port": 25583,
                "memory_mb": 2048,
                "folder": fx.root.path().join("no-eula-server").to_string_lossy(),
                "accept_eula": false,
                "start_after": false
            }),
        ),
        5_005,
    );
    assert_eq!(no_eula.status, 200, "{}", no_eula.body_text());
    assert_eq!(no_eula.json_value().unwrap()["started"], false);
    assert!(!fx.node.provisioned_requests()[1].accept_eula);
    assert_eq!(fx.node.start_count(), 1);
}

#[test]
fn web_preflight_uses_the_desktop_checks_hints_and_fixes() {
    assert!(INDEX_HTML.contains("id=\"create-review\""));
    assert!(INDEX_HTML.contains("Crafthost checked these points before creating the server."));
    assert!(PANEL_JS.contains("/api/servers/preflight"));
    let fx = fixture("web-preflight");
    let owner = login_at(&fx.web, "owner", 4_000);
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let folder = fx.root.path().join("preflight-ready");
    let ready = fx.web.handle_at(
        &post(
            "/api/servers/preflight",
            &owner,
            json!({
                "node_id": "",
                "name": "Preflight Server",
                "software": "Paper",
                "version": "1.21.4",
                "port": port,
                "memory_mb": 4096,
                "folder": folder.to_string_lossy(),
                "players": 10,
                "accept_eula": true
            }),
        ),
        4_001,
    );
    assert_eq!(ready.status, 200, "{}", ready.body_text());
    let body = ready.json_value().unwrap();
    assert_eq!(body["can_create"], true, "{}", ready.body_text());
    let findings = body["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 8);
    let titles: Vec<&str> = findings
        .iter()
        .map(|finding| finding["title"].as_str().unwrap())
        .collect();
    for title in [
        "Java",
        "Memory",
        "Port",
        "Folder",
        "Disk space",
        "Minecraft EULA",
        "Invite tunnel",
        "Loader",
    ] {
        assert!(titles.contains(&title), "missing {title} in {titles:?}");
    }
    assert!(findings
        .iter()
        .all(|finding| finding["severity"] != "problem"));
    let port_detail = findings
        .iter()
        .find(|finding| finding["kind"] == "port")
        .unwrap()["detail"]
        .as_str()
        .unwrap();
    assert_eq!(port_detail, format!("Port {port} is free."));
    assert!(findings
        .iter()
        .any(|finding| finding["detail"] == "Paper needs no extra loader."));

    let blocked = fx.web.handle_at(
        &post(
            "/api/servers/preflight",
            &owner,
            json!({
                "node_id": "",
                "name": "",
                "software": "Paper",
                "version": "",
                "port": 25570,
                "memory_mb": 512,
                "folder": fx.server_dir.to_string_lossy(),
                "players": 10,
                "accept_eula": false
            }),
        ),
        4_002,
    );
    assert_eq!(blocked.status, 200, "{}", blocked.body_text());
    let body = blocked.json_value().unwrap();
    assert_eq!(body["can_create"], false);
    assert!(body["name_error"].is_string());
    assert!(body["version_error"].is_string());
    let findings = body["findings"].as_array().unwrap();
    let find = |kind: &str| {
        findings
            .iter()
            .find(|finding| finding["kind"] == kind)
            .unwrap_or_else(|| panic!("missing {kind} finding"))
    };
    let port_finding = find("port");
    assert_eq!(port_finding["severity"], "problem");
    assert!(port_finding["detail"]
        .as_str()
        .unwrap()
        .contains("already used by Survival"));
    assert_eq!(port_finding["fix"]["label"], "Find a free port");
    assert_eq!(port_finding["fix"]["value"], body["suggested_port"]);
    let folder_finding = find("folder");
    assert_eq!(folder_finding["severity"], "problem");
    assert_eq!(folder_finding["fix"]["label"], "Choose another folder");
    let memory = find("memory");
    assert_eq!(memory["severity"], "problem");
    assert_eq!(memory["fix"]["action"], "use_recommended_ram");
    assert!(memory["fix"]["value"].as_u64().unwrap() >= 1024);
    let eula = find("eula");
    assert_eq!(eula["severity"], "warning");
    assert_eq!(eula["fix"]["label"], "Accept the Minecraft EULA");

    let viewer = login_at(&fx.web, "viewer", 4_003);
    let forbidden = fx.web.handle_at(
        &post(
            "/api/servers/preflight",
            &viewer,
            json!({
                "node_id": "",
                "name": "Viewer Server",
                "software": "Paper",
                "version": "1.21.4",
                "port": port,
                "memory_mb": 4096,
                "folder": folder.to_string_lossy(),
                "players": 10,
                "accept_eula": true
            }),
        ),
        4_004,
    );
    assert_eq!(forbidden.status, 403, "{}", forbidden.body_text());
}

#[test]
fn about_whats_new_update_check_and_origin_guards_work() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buffer = [0u8; 2048];
        let _ = stream.read(&mut buffer);
        let body = r#"{"version":"9.9.9","download_url":"https://example.test/Crafthost-9.9.9.exe","sha256":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","size":1024}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
    });
    let manifest_url = format!("http://127.0.0.1:{port}/updates.json");
    let fx = fixture_with_update("about-update", &manifest_url);
    let html = fx.web.handle(&HttpRequest::new("GET", "/")).body_text();
    for marker in [
        "id=\"about-button\"",
        "id=\"appearance-button\"",
        "id=\"about-modal\"",
        "id=\"about-notes\"",
        "id=\"update-check\"",
        "id=\"theme-scheme\"",
        "id=\"theme-note\"",
        "id=\"theme-automatic\"",
        "What's new",
        "Check for updates",
    ] {
        assert!(html.contains(marker), "missing {marker}");
    }
    let js = fx
        .web
        .handle(&HttpRequest::new("GET", "/assets/panel.js"))
        .body_text();
    for marker in [
        "Newest files for every device",
        "about-download-group",
        "about-download-row",
        "data.downloads",
        "if (saved) $('update-check').click();",
        "appearance-button",
        "openAbout(true)",
        "applyDeepLink",
    ] {
        assert!(js.contains(marker), "missing {marker} in panel.js");
    }
    let owner = login_at(&fx.web, "owner", 6_000);
    let about = fx.web.handle_at(&get("/api/about", &owner), 6_001);
    assert_eq!(about.status, 200, "{}", about.body_text());
    let about_body = about.json_value().unwrap();
    assert_eq!(about_body["version"], crate::version::VERSION);
    assert_eq!(about_body["channel"], "stable");
    assert_eq!(about_body["is_beta"], crate::version::is_prerelease());
    assert_eq!(about_body["appearance"]["effective"], "amber");
    assert_eq!(about_body["appearance"]["forced"], false);
    assert_eq!(about_body["appearance"]["schemes"][0]["label"], "Amber");
    let notes = about_body["notes"].as_array().unwrap();
    assert!(!notes.is_empty());
    assert_eq!(notes[0]["version"], crate::version::VERSION);
    assert!(notes[0]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item.as_str().unwrap().contains("Player peaks")));
    let about_post = fx
        .web
        .handle_at(&post("/api/about", &owner, json!({})), 6_002);
    assert_eq!(about_post.status, 405);
    let update = fx.web.handle_at(&get("/api/update", &owner), 6_003);
    assert_eq!(update.status, 200, "{}", update.body_text());
    let update_body = update.json_value().unwrap();
    assert_eq!(update_body["newer"], true);
    assert_eq!(update_body["latest_version"], "9.9.9");
    assert_eq!(update_body["current_version"], crate::version::VERSION);
    assert_eq!(update_body["channel"], "stable");
    assert_eq!(update_body["is_beta"], crate::version::is_prerelease());
    assert_eq!(
        update_body["download_url"],
        "https://example.test/Crafthost-9.9.9.exe"
    );
    // The web panel update card also lists the newest file for every device
    // and platform in the feed, so each one has a direct download link.
    let downloads = update_body["downloads"]
        .as_array()
        .expect("the update check must return download groups");
    assert_eq!(downloads.len(), 1, "this feed only names a Windows file");
    assert_eq!(downloads[0]["platform"], "Windows");
    assert_eq!(downloads[0]["version"], "9.9.9");
    assert_eq!(downloads[0]["links"][0]["action"], "Download .exe");
    assert_eq!(
        downloads[0]["links"][0]["file_name"],
        "crafthost-9.9.9-windows-x64.exe"
    );
    assert_eq!(
        downloads[0]["links"][0]["url"],
        "https://crafthost.freebuff.site/download/windows-x64"
    );
    handle.join().unwrap();

    let evil_origin = get("/api/about", &owner).with_header("origin", "https://evil.example");
    let rejected = fx.web.handle_at(&evil_origin, 6_004);
    assert_eq!(rejected.status, 403);
    assert!(rejected.body_text().contains("Cross-origin"));
    let null_origin = get("/api/about", &owner).with_header("origin", "null");
    assert_eq!(fx.web.handle_at(&null_origin, 6_005).status, 403);
    let cross_site = get("/api/about", &owner).with_header("sec-fetch-site", "cross-site");
    assert_eq!(fx.web.handle_at(&cross_site, 6_006).status, 403);
    let evil_host = get("/api/about", &owner).with_header("host", "evil.example:8443");
    let rejected_host = fx.web.handle_at(&evil_host, 6_007);
    assert_eq!(rejected_host.status, 403);
    assert!(rejected_host.body_text().contains("Host"));
    let allowed = get("/api/about", &owner)
        .with_header("host", "127.0.0.1:8443")
        .with_header("origin", "https://127.0.0.1:8443")
        .with_header("sec-fetch-site", "same-origin");
    assert_eq!(fx.web.handle_at(&allowed, 6_008).status, 200);
    let localhost = get("/api/about", &owner)
        .with_header("host", "localhost:8443")
        .with_header("origin", "http://localhost:8443");
    assert_eq!(fx.web.handle_at(&localhost, 6_009).status, 200);
}

#[test]
fn update_channel_switch_persists_and_reads_the_beta_feed() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&requests);
    let handle = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0u8; 2048];
            let read = stream.read(&mut buffer).unwrap_or(0);
            captured
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(String::from_utf8_lossy(&buffer[..read]).to_string());
            let body = r#"{"version":"9.9.9","download_url":"https://example.test/Crafthost-9.9.9.exe","sha256":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","size":1024}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    let manifest_url = format!("http://127.0.0.1:{port}/updates.json");
    let fx = fixture_with_update("update-channel", &manifest_url);
    let owner = login_at(&fx.web, "owner", 6_100);

    let saved = fx.web.handle_at(
        &post("/api/update/channel", &owner, json!({"channel": "beta"})),
        6_101,
    );
    assert_eq!(saved.status, 200, "{}", saved.body_text());
    assert_eq!(saved.json_value().unwrap()["channel"], "beta");
    assert_eq!(
        fx.store.snapshot().config.update_channel,
        Some(crate::update::Channel::Beta)
    );

    let beta = fx.web.handle_at(&get("/api/update", &owner), 6_102);
    assert_eq!(beta.status, 200, "{}", beta.body_text());
    let beta_body = beta.json_value().unwrap();
    assert_eq!(beta_body["channel"], "beta");
    assert_eq!(beta_body["newer"], true);
    assert_eq!(beta_body["latest_is_beta"], false);

    let stable = fx.web.handle_at(
        &post("/api/update/channel", &owner, json!({"channel": "stable"})),
        6_103,
    );
    assert_eq!(stable.status, 200, "{}", stable.body_text());
    let stable_view = fx.web.handle_at(&get("/api/update", &owner), 6_104);
    assert_eq!(stable_view.status, 200, "{}", stable_view.body_text());
    assert_eq!(stable_view.json_value().unwrap()["channel"], "stable");

    handle.join().unwrap();
    let lines = requests.lock().unwrap_or_else(|error| error.into_inner());
    assert_eq!(lines.len(), 2);
    assert!(
        lines[0].starts_with("GET /updates.json?channel=beta "),
        "beta check must use the beta feed: {}",
        lines[0]
    );
    assert!(
        lines[1].starts_with("GET /updates.json "),
        "stable check must use the stable feed: {}",
        lines[1]
    );

    let bad = fx.web.handle_at(
        &post("/api/update/channel", &owner, json!({"channel": "nightly"})),
        6_105,
    );
    assert_eq!(bad.status, 400, "{}", bad.body_text());
    let wrong_method = fx.web.handle_at(&get("/api/update/channel", &owner), 6_106);
    assert_eq!(wrong_method.status, 405);
}

fn helper_own_role(web: &PanelWeb, session: &Session) -> String {
    let response = web.handle_at(&get("/api/account", session), 3_500);
    assert_eq!(response.status, 200, "{}", response.body_text());
    response.json_value().unwrap()["account"]["role"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn login_issues_a_fresh_session_and_discards_the_presented_one() {
    let fx = fixture("session-fixation");
    let now = 40_000;
    let old = login_at(&fx.web, "owner", now);
    assert_eq!(
        fx.web.handle_at(&get("/api/session", &old), now + 1).status,
        200
    );

    let relogin = fx.web.handle_at(
        &login_post("owner", "secret-pass").with_header("cookie", &old.cookie),
        now + 2,
    );
    assert_eq!(relogin.status, 200, "{}", relogin.body_text());
    let body = relogin.json_value().unwrap();
    let new_csrf = body["csrf_token"].as_str().unwrap();
    let set_cookie = relogin.header("Set-Cookie").unwrap();
    let new_cookie = set_cookie.split(';').next().unwrap().to_string();
    assert_ne!(new_cookie, old.cookie, "a fresh session token is issued");
    assert_ne!(new_csrf, old.csrf, "a fresh CSRF token is issued");

    assert_eq!(
        fx.web.handle_at(&get("/api/session", &old), now + 3).status,
        401,
        "the session presented during login is discarded"
    );
    let fresh = Session {
        cookie: new_cookie,
        csrf: new_csrf.to_string(),
        token: String::new(),
    };
    assert_eq!(
        fx.web
            .handle_at(&get("/api/session", &fresh), now + 4)
            .status,
        200
    );
    assert_eq!(fx.store.snapshot().web_sessions.len(), 1);
}

#[test]
fn login_lockout_doubles_per_account_and_per_ip_up_to_fifteen_minutes() {
    let fx = fixture("progressive-lockout");
    let now = 100_000;
    for attempt in 0..LOGIN_MAX_FAILURES {
        let response = fx
            .web
            .handle_at(&login_post("owner", "wrong"), now + i64::from(attempt));
        assert_eq!(response.status, 401, "attempt {attempt}");
    }
    let first_unlock = now + i64::from(LOGIN_MAX_FAILURES - 1) + LOGIN_LOCK_BASE_SECS;
    let first_block = fx.web.handle_at(&login_post("owner", "wrong"), now + 20);
    assert_eq!(first_block.status, 429);
    let retry: i64 = first_block.header("Retry-After").unwrap().parse().unwrap();
    assert!(retry > 0 && retry <= LOGIN_LOCK_BASE_SECS, "{retry}");

    // The same IP cannot try another account while its IP is locked.
    let other_account = fx.web.handle_at(&login_post("viewer", "wrong"), now + 20);
    assert_eq!(other_account.status, 429);
    // Another IP cannot try the locked account either.
    let other_ip =
        login_post("owner", "wrong").with_remote_ip(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)));
    assert_eq!(fx.web.handle_at(&other_ip, now + 20).status, 429);

    let mut unlock = first_unlock;
    for level in 2..=7_u32 {
        let failure = fx.web.handle_at(&login_post("owner", "wrong"), unlock);
        assert_eq!(failure.status, 401, "level {level}");
        let duration = LOGIN_LOCK_BASE_SECS
            .saturating_mul(1_i64 << (level - 1))
            .min(LOGIN_LOCK_MAX_SECS);
        let blocked = fx.web.handle_at(&login_post("owner", "wrong"), unlock + 1);
        assert_eq!(blocked.status, 429, "level {level}");
        let retry: i64 = blocked.header("Retry-After").unwrap().parse().unwrap();
        assert_eq!(retry, duration - 1, "level {level}");
        unlock += duration;
    }
    assert_eq!(
        duration_for_level(7),
        LOGIN_LOCK_MAX_SECS,
        "the delay stops at 15 minutes"
    );
}

fn duration_for_level(level: u32) -> i64 {
    LOGIN_LOCK_BASE_SECS
        .saturating_mul(1_i64 << (level - 1))
        .min(LOGIN_LOCK_MAX_SECS)
}

#[test]
fn audit_api_filters_by_user_action_and_range_and_exports_the_same_subset() {
    let fx = fixture("audit-filter-export");
    let now = audit::unix_now();
    let owner = login_at(&fx.web, "owner", now);
    let mut recent_alice = audit::AuditEntry::new(
        "alice",
        "u-alice",
        audit::action::SERVER_START,
        "Alpha",
        "Alice recent start",
    );
    recent_alice.at = now - 30;
    let mut old_alice = recent_alice.clone();
    old_alice.at = now - 30 * 60 * 60;
    old_alice.detail = "Alice old start".to_string();
    let mut bob_stop = audit::AuditEntry::new(
        "bob",
        "u-bob",
        audit::action::SERVER_STOP,
        "Beta",
        "Bob recent stop",
    );
    bob_stop.at = now - 30;
    let mut bob_old = audit::AuditEntry::new(
        "bob",
        "u-bob",
        audit::action::SERVER_START,
        "Beta",
        "Bob old start",
    );
    bob_old.at = now - 8 * 24 * 60 * 60;
    fx.store
        .update(&mut |data| {
            data.audit.push(bob_old.clone());
            data.audit.push(old_alice.clone());
            data.audit.push(bob_stop.clone());
            data.audit.push(recent_alice.clone());
            Ok(())
        })
        .unwrap();

    let filtered = fx.web.handle_at(
        &get(
            "/api/audit?user=alice&action=server_start&range=24h",
            &owner,
        ),
        now + 1,
    );
    assert_eq!(filtered.status, 200, "{}", filtered.body_text());
    let entries = filtered.json_value().unwrap()["entries"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0]["detail"], "Alice recent start");

    let csv = fx.web.handle_at(
        &get(
            "/api/audit/export?format=csv&user=alice&action=server_start&range=24h",
            &owner,
        ),
        now + 2,
    );
    assert_eq!(csv.status, 200, "{}", csv.body_text());
    let text = csv.body_text();
    assert!(text.contains("Alice recent start"), "{text}");
    assert!(!text.contains("Alice old start"), "{text}");
    assert!(!text.contains("Bob recent stop"), "{text}");

    let jsonl = fx.web.handle_at(
        &get("/api/audit/export?format=jsonl&user=bob", &owner),
        now + 3,
    );
    assert_eq!(jsonl.status, 200, "{}", jsonl.body_text());
    assert!(jsonl
        .header("Content-Disposition")
        .unwrap()
        .contains("crafthost-audit.jsonl"));
    let lines: Vec<audit::AuditEntry> = jsonl
        .body_text()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert!(lines.iter().all(|entry| entry.actor == "bob"));
    assert_eq!(lines[0], bob_stop);
    assert_eq!(lines[1], bob_old);

    let invalid = fx
        .web
        .handle_at(&get("/api/audit?range=forever", &owner), now + 4);
    assert_eq!(invalid.status, 400);
    let viewer = login_at(&fx.web, "viewer", now + 5);
    assert_eq!(
        fx.web
            .handle_at(&get("/api/audit/export?format=csv", &viewer), now + 6)
            .status,
        403
    );
}

#[test]
fn web_error_responses_never_return_tokens_passwords_or_home_user_names() {
    let token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let response = HttpResponse::error(
        400,
        format!(
            "C:\\Users\\Joris\\AppData\\Crafthost\\config.json token={token} password=hunter2 Cookie: crafthost_panel_session=rawcookie Authorization: Bearer bearer-secret api_key=ck_abcdef1234567890"
        ),
    );
    let body = response.body_text();
    for secret in [
        token,
        "hunter2",
        "rawcookie",
        "bearer-secret",
        "ck_abcdef1234567890",
        "Joris",
    ] {
        assert!(!body.contains(secret), "{secret:?} leaked in {body:?}");
    }
    assert!(body.contains("[redacted]"), "{body:?}");
    assert!(body.contains("[home]"), "{body:?}");
}

#[test]
fn node_token_endpoints_register_report_and_time_out_without_a_session() {
    let fx = fixture("node-heartbeat");
    let (record, token) =
        crate::node::NodeRecord::new_token_node("node-phone", "Phone", "https://phone.test:38412");
    fx.store
        .update(&mut |data| {
            data.nodes.push(record.clone());
            Ok(())
        })
        .unwrap();
    let post_token = |path: &str, body: Value| {
        HttpRequest::new("POST", path)
            .with_remote_ip(IpAddr::V4(Ipv4Addr::LOCALHOST))
            .with_json(&body)
    };
    let register = post_token(
        "/api/nodes/register",
        json!({
            "token": token,
            "name": "Phone",
            "agent_version": "0.4.3"
        }),
    );
    let now = crate::schedule::unix_now();
    let response = fx.web.handle_at(&register, now);
    assert_eq!(response.status, 200, "{}", response.body_text());
    let body = response.json_value().unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["node_id"], "node-phone");
    assert_eq!(body["name"], "Phone");
    assert_eq!(
        body["heartbeat_seconds"],
        crate::node::NODE_HEARTBEAT_SECONDS
    );
    assert_eq!(
        body["timeout_seconds"],
        crate::node::NODE_HEARTBEAT_TIMEOUT_SECONDS
    );

    // A wrong token is refused, and only POST is accepted.
    let wrong = post_token("/api/nodes/register", json!({ "token": "ff".repeat(32) }));
    assert_eq!(fx.web.handle_at(&wrong, 1_000).status, 401);
    assert_eq!(
        fx.web
            .handle_at(&HttpRequest::new("GET", "/api/nodes/register"), 1_000)
            .status,
        405
    );

    let heartbeat = post_token(
        "/api/nodes/heartbeat",
        json!({
            "token": token,
            "server_count": 2,
            "servers": ["Survival", "Creative"],
            "cpu_percent": 12.5,
            "memory_used_bytes": 512,
            "memory_total_bytes": 2048
        }),
    );
    let response = fx.web.handle_at(&heartbeat, now);
    assert_eq!(response.status, 200, "{}", response.body_text());
    let body = response.json_value().unwrap();
    assert!(body["ok"].as_bool().unwrap());
    assert_eq!(body["node_id"], "node-phone");
    let stored = fx.store.snapshot().nodes[0].clone();
    assert_eq!(stored.status, crate::node::NodeStatus::Online);
    assert_eq!(stored.last_seen, now);
    assert_eq!(stored.server_count, 2);
    assert_eq!(stored.servers, vec!["Survival", "Creative"]);
    assert_eq!(stored.cpu_percent, Some(12.5));
    assert_eq!(stored.memory_used_bytes, Some(512));
    assert_eq!(stored.memory_total_bytes, Some(2_048));
    assert!(stored.verify_token(&token));
    assert!(!serde_json::to_string(&stored).unwrap().contains(&token));

    // The web panel lists the node online with its reported load while the
    // heartbeat is fresh, and offline once the timeout has passed.
    let session = login_at(&fx.web, "owner", now);
    let listed = fx.web.handle_at(&get("/api/nodes", &session), now);
    assert_eq!(listed.status, 200, "{}", listed.body_text());
    let nodes = listed.json_value().unwrap();
    let remote = nodes["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["id"] == "node-phone")
        .cloned()
        .unwrap();
    assert_eq!(remote["status"], "online");
    assert_eq!(remote["server_count"], 2);
    assert_eq!(remote["stats"]["cpu_percent"], 12.5);
    assert_eq!(remote["stats"]["memory_used_bytes"], 512);
    assert!(stored.effective_status(now + 91) == crate::node::NodeStatus::Offline);
    assert!(
        stored.effective_status(now + crate::node::NODE_HEARTBEAT_TIMEOUT_SECONDS)
            == crate::node::NodeStatus::Online
    );

    // A clean stop reports offline at once without waiting for the timeout.
    let offline = post_token("/api/nodes/offline", json!({ "token": token }));
    let response = fx.web.handle_at(&offline, now);
    assert_eq!(response.status, 200, "{}", response.body_text());
    assert_eq!(
        fx.store.snapshot().nodes[0].status,
        crate::node::NodeStatus::Offline
    );
    let listed = fx.web.handle_at(&get("/api/nodes", &session), now);
    let remote = listed.json_value().unwrap()["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["id"] == "node-phone")
        .cloned()
        .unwrap();
    assert_eq!(remote["status"], "offline");
    assert_eq!(remote["server_count"], 2);
}

#[test]
fn panel_token_rotation_invalidates_the_old_token_and_returns_the_new_one_once() {
    let fx = fixture("node-rotate");
    let now = crate::schedule::unix_now();
    let (record, old_token) =
        crate::node::NodeRecord::new_token_node("node-phone", "Phone", "https://phone.test:38412");
    fx.store
        .update(&mut |data| {
            data.nodes.push(record.clone());
            Ok(())
        })
        .unwrap();
    let post_token = |path: &str, body: Value| {
        HttpRequest::new("POST", path)
            .with_remote_ip(IpAddr::V4(Ipv4Addr::LOCALHOST))
            .with_json(&body)
    };
    let register = post_token(
        "/api/nodes/register",
        json!({ "token": old_token, "name": "Phone", "agent_version": "0.4.3" }),
    );
    assert_eq!(fx.web.handle_at(&register, now).status, 200);
    let owner = login_at(&fx.web, "owner", now);
    let rotated = fx.web.handle_at(
        &post(
            "/api/nodes/rotate",
            &owner,
            json!({ "node_id": "node-phone" }),
        ),
        now,
    );
    assert_eq!(rotated.status, 200, "{}", rotated.body_text());
    let body = rotated.json_value().unwrap();
    let new_token = body["token"].as_str().unwrap().to_string();
    assert_eq!(new_token.len(), 64);
    assert_ne!(new_token, old_token);
    assert_eq!(body["node_id"], "node-phone");
    assert_eq!(body["name"], "Phone");
    let stored = fx.store.snapshot().nodes[0].clone();
    assert_eq!(stored.status, crate::node::NodeStatus::Offline);
    assert_eq!(stored.server_count, 0);
    assert!(stored.verify_token(&new_token));
    assert!(!stored.verify_token(&old_token));
    assert!(!serde_json::to_string(&stored).unwrap().contains(&new_token));
    assert!(audit_actions(&fx.web)
        .iter()
        .any(|action| action == "node_rotate"));

    let old = post_token(
        "/api/nodes/register",
        json!({ "token": old_token, "name": "Phone" }),
    );
    let old_response = fx.web.handle_at(&old, now);
    assert_eq!(old_response.status, 401);
    assert!(old_response.body_text().contains("not valid"));
    let new = post_token(
        "/api/nodes/heartbeat",
        json!({ "token": new_token, "server_count": 1, "servers": ["Survival"] }),
    );
    assert_eq!(fx.web.handle_at(&new, now).status, 200);
    assert_eq!(
        fx.store.snapshot().nodes[0].status,
        crate::node::NodeStatus::Online
    );

    let viewer = login_at(&fx.web, "viewer", now);
    let denied = fx.web.handle_at(
        &post(
            "/api/nodes/rotate",
            &viewer,
            json!({ "node_id": "node-phone" }),
        ),
        now,
    );
    assert_eq!(denied.status, 403);
    let anonymous = fx.web.handle_at(
        &post_token("/api/nodes/rotate", json!({ "node_id": "node-phone" })),
        now,
    );
    assert_eq!(anonymous.status, 401);
}

#[test]
fn expired_node_token_is_rejected_with_a_clear_expiry_message() {
    let fx = fixture("node-expired");
    let now = crate::schedule::unix_now();
    let (mut record, token) =
        crate::node::NodeRecord::new_token_node("node-phone", "Phone", "https://phone.test:38412");
    record.token_expires_at = now - 1;
    fx.store
        .update(&mut |data| {
            data.nodes.push(record.clone());
            Ok(())
        })
        .unwrap();
    for path in [
        "/api/nodes/register",
        "/api/nodes/heartbeat",
        "/api/nodes/offline",
    ] {
        let request = HttpRequest::new("POST", path)
            .with_remote_ip(IpAddr::V4(Ipv4Addr::LOCALHOST))
            .with_json(&json!({ "token": token }));
        let response = fx.web.handle_at(&request, now);
        assert_eq!(response.status, 401, "{path}: {}", response.body_text());
        assert!(
            response.body_text().contains("has expired"),
            "{path}: {}",
            response.body_text()
        );
    }
    let expired = fx.store.snapshot().nodes[0].clone();
    assert_eq!(expired.last_seen, 0);
    assert_eq!(expired.status, crate::node::NodeStatus::Unknown);
}

#[test]
fn disabled_node_token_is_forbidden_for_register_and_heartbeat() {
    let fx = fixture("node-disabled");
    let (mut record, token) =
        crate::node::NodeRecord::new_token_node("node-phone", "Phone", "https://phone.test:38412");
    record.mark_disabled();
    fx.store
        .update(&mut |data| {
            data.nodes.push(record.clone());
            Ok(())
        })
        .unwrap();
    for path in [
        "/api/nodes/register",
        "/api/nodes/heartbeat",
        "/api/nodes/offline",
    ] {
        let request = HttpRequest::new("POST", path)
            .with_remote_ip(IpAddr::V4(Ipv4Addr::LOCALHOST))
            .with_json(&json!({ "token": token }));
        let response = fx.web.handle_at(&request, 1_000);
        assert_eq!(response.status, 403, "{path}: {}", response.body_text());
        let data = fx.store.snapshot();
        assert_eq!(data.nodes[0].status, crate::node::NodeStatus::Disabled);
        assert_eq!(data.nodes[0].last_seen, 0);
    }
}

#[test]
fn server_actions_are_locked_against_double_click_and_restart_kill_follow_desktop_rules() {
    let fx = fixture("action-lock");
    let session = login_at(&fx.web, "owner", 1_000);
    let gate = fx.node.hold_start();
    let web = Arc::clone(&fx.web);
    let cookie = session.cookie.clone();
    let csrf = session.csrf.clone();
    let first = std::thread::spawn(move || {
        let request = HttpRequest::new("POST", "/api/servers/s1/start")
            .with_header("cookie", &cookie)
            .with_header("x-csrf-token", &csrf)
            .with_remote_ip(IpAddr::V4(Ipv4Addr::LOCALHOST))
            .with_json(&json!({}));
        web.handle_at(&request, 1_001)
    });
    fx.node.wait_start_entered();
    let second = fx
        .web
        .handle_at(&post("/api/servers/s1/start", &session, json!({})), 1_002);
    assert_eq!(second.status, 409, "{}", second.body_text());
    assert!(
        second.body_text().contains("already in progress"),
        "{}",
        second.body_text()
    );
    assert_eq!(fx.node.start_count(), 0);
    {
        let (lock, wake) = &*gate;
        *lock.lock().unwrap_or_else(|error| error.into_inner()) = true;
        wake.notify_all();
    }
    let first = first.join().unwrap();
    assert_eq!(first.status, 200, "{}", first.body_text());
    assert_eq!(first.json_value().unwrap()["status"], "running");
    assert_eq!(fx.node.start_count(), 1);
    assert_eq!(fx.node.status_value(), Status::Running);

    let restarted = fx
        .web
        .handle_at(&post("/api/servers/s1/restart", &session, json!({})), 1_003);
    assert_eq!(restarted.status, 200, "{}", restarted.body_text());
    assert_eq!(restarted.json_value().unwrap()["status"], "running");
    assert_eq!(fx.node.start_count(), 2);
    assert_eq!(fx.node.status_value(), Status::Running);

    let command = fx.web.handle_at(
        &post(
            "/api/servers/s1/command",
            &session,
            json!({ "command": "say hello" }),
        ),
        1_004,
    );
    assert_eq!(command.status, 200, "{}", command.body_text());
    assert_eq!(fx.node.commands(), vec!["say hello".to_string()]);

    let killed = fx
        .web
        .handle_at(&post("/api/servers/s1/kill", &session, json!({})), 1_005);
    assert_eq!(killed.status, 200, "{}", killed.body_text());
    assert_eq!(killed.json_value().unwrap()["status"], "stopped");
    assert_eq!(fx.node.kill_count(), 1);
    assert_eq!(fx.node.status_value(), Status::Stopped);

    let again = fx
        .web
        .handle_at(&post("/api/servers/s1/kill", &session, json!({})), 1_006);
    assert_eq!(again.status, 409, "{}", again.body_text());
    let stopped_command = fx.web.handle_at(
        &post(
            "/api/servers/s1/command",
            &session,
            json!({ "command": "list" }),
        ),
        1_007,
    );
    assert_eq!(
        stopped_command.status,
        409,
        "{}",
        stopped_command.body_text()
    );
    assert!(
        stopped_command.body_text().contains("not online"),
        "{}",
        stopped_command.body_text()
    );
    assert_eq!(fx.node.commands(), vec!["say hello".to_string()]);

    let started = fx
        .web
        .handle_at(&post("/api/servers/s1/start", &session, json!({})), 1_008);
    assert_eq!(started.status, 200, "{}", started.body_text());
    let stopped = fx
        .web
        .handle_at(&post("/api/servers/s1/stop", &session, json!({})), 1_009);
    assert_eq!(stopped.status, 200, "{}", stopped.body_text());
    assert_eq!(stopped.json_value().unwrap()["status"], "stopped");
    assert_eq!(fx.node.status_value(), Status::Stopped);
    let audit = audit_actions(&fx.web);
    for action in [
        audit::action::SERVER_START,
        audit::action::SERVER_STOP,
        audit::action::SERVER_RESTART,
        audit::action::SERVER_KILL,
    ] {
        assert!(
            audit.contains(&action.to_string()),
            "missing audit {action}"
        );
    }
}

#[test]
fn token_only_node_blocks_server_actions_with_a_visible_reason() {
    let root = Scratch::new("node-blocked");
    let server_dir = root.path().join("server");
    fs::create_dir_all(server_dir.join("world")).unwrap();
    fs::write(server_dir.join("world").join("level.dat"), b"world").unwrap();
    fs::write(
        server_dir.join("server.properties"),
        "server-port=25570\nlevel-name=world\n",
    )
    .unwrap();
    let mut data = test_data(&server_dir);
    data.config.servers[0].node_id = "node-phone".to_string();
    let (mut record, _token) =
        crate::node::NodeRecord::new_token_node("node-phone", "Phone", "https://phone.test:38412");
    record.status = crate::node::NodeStatus::Online;
    record.last_seen = crate::schedule::unix_now();
    data.nodes.push(record);
    crate::panel::save_to(root.path(), &data).unwrap();
    let fake = Arc::new(FakeNode::new());
    let token = crate::node::NodeToken::load_or_create_panel(root.path()).unwrap();
    let router = Arc::new(super::PanelNodeRouter::new(
        "local",
        fake.clone(),
        root.path().to_path_buf(),
        token,
    ));
    let web = Arc::new(PanelWeb::new(
        Arc::new(FsPanelStore::new(root.path().to_path_buf())),
        router,
    ));
    let session = login_at(&web, "owner", crate::schedule::unix_now());
    let listed = web
        .handle_at(&get("/api/servers", &session), crate::schedule::unix_now())
        .json_value()
        .unwrap();
    let server = &listed["servers"][0];
    assert_eq!(server["node_name"], "Phone");
    assert_eq!(server["node_id"], "node-phone");
    assert_eq!(server["status"], "offline");
    assert_eq!(server["status_label"], "Node offline");
    let reason = server["action_unavailable_reason"].as_str().unwrap();
    assert!(reason.contains("only sends heartbeats"), "{reason}");
    assert!(
        server["error"]
            .as_str()
            .unwrap()
            .contains("only sends heartbeats"),
        "{}",
        server["error"]
    );

    for action in ["start", "stop", "restart", "kill"] {
        let response = web.handle_at(
            &post(&format!("/api/servers/s1/{action}"), &session, json!({})),
            crate::schedule::unix_now(),
        );
        assert_eq!(response.status, 409, "{action}: {}", response.body_text());
        assert!(
            response.body_text().contains("only sends heartbeats"),
            "{action}: {}",
            response.body_text()
        );
    }
    let console = web.handle_at(
        &get("/api/servers/s1/console?after=0", &session),
        crate::schedule::unix_now(),
    );
    assert_eq!(console.status, 503, "{}", console.body_text());
    assert!(
        console.body_text().contains("only sends heartbeats"),
        "{}",
        console.body_text()
    );
    assert_eq!(fake.start_count(), 0);
}

#[test]
fn real_https_panel_round_trip_covers_start_stop_console_players_and_backups() {
    let root = Scratch::new("real-http-panel");
    let server_dir = root.path().join("server");
    fs::create_dir_all(server_dir.join("world")).unwrap();
    fs::write(server_dir.join("world").join("level.dat"), b"world").unwrap();
    fs::write(
        server_dir.join("server.properties"),
        "server-port=25570\nlevel-name=world\nmax-players=20\n",
    )
    .unwrap();
    let data = test_data(&server_dir);
    let store = Arc::new(MemoryPanelStore::new(data));
    let fake = Arc::new(FakeNode::new());
    let web = Arc::new(PanelWeb::new(
        store.clone(),
        Arc::new(LocalNodes::new(fake.clone())),
    ));
    let tls_dir = root.path().join("tls");
    fs::create_dir_all(&tls_dir).unwrap();
    let identity =
        crate::node::TlsIdentity::load_or_create(&tls_dir, "panel", "crafthost-panel").unwrap();
    let tls_config = crate::node::server_config(&identity).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let server = super::PanelServer::start_on(listener, tls_config, web, addr, true).unwrap();
    server
        .wait_ready(std::time::Duration::from_secs(3))
        .unwrap();
    let url = server.url();
    let endpoint = crate::node::tls::validate_endpoint(&url, &identity.fingerprint).unwrap();
    let send = |method: &str, path: &str, body: &str, cookie: Option<&str>, csrf: Option<&str>| {
        let mut headers = Vec::new();
        if let Some(cookie) = cookie {
            headers.push(("Cookie", cookie));
        }
        if let Some(csrf) = csrf {
            headers.push(("X-CSRF-Token", csrf));
        }
        crate::node::tls::request_http(&endpoint, method, path, &headers, body.as_bytes()).unwrap()
    };
    let json_of = |response: &crate::node::wire::HttpResponse| -> Value {
        serde_json::from_slice(&response.body).unwrap_or_else(|_| {
            panic!(
                "expected JSON, got {}: {}",
                response.status,
                String::from_utf8_lossy(&response.body)
            )
        })
    };

    let login = send(
        "POST",
        "/api/login",
        &json!({ "username": "owner", "password": "secret-pass" }).to_string(),
        None,
        None,
    );
    assert_eq!(
        login.status,
        200,
        "{}",
        String::from_utf8_lossy(&login.body)
    );
    let login_body = json_of(&login);
    let csrf = login_body["csrf_token"].as_str().unwrap().to_string();
    let cookie = login
        .header("Set-Cookie")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let listed = send("GET", "/api/servers", "", Some(&cookie), None);
    assert_eq!(listed.status, 200);
    let listed = json_of(&listed);
    let summary = &listed["servers"][0];
    assert_eq!(summary["name"], "Survival");
    assert_eq!(summary["version"], "1.21.4");
    assert_eq!(summary["status"], "stopped");
    assert_eq!(summary["port"], 25570);
    assert_eq!(summary["node_name"], "This computer");
    assert_eq!(summary["players_online"], 0);
    assert!(summary["action_unavailable_reason"].is_null());

    let created_backup = send(
        "POST",
        "/api/servers/s1/backups",
        "{}",
        Some(&cookie),
        Some(&csrf),
    );
    assert_eq!(
        created_backup.status,
        200,
        "{}",
        String::from_utf8_lossy(&created_backup.body)
    );
    let backup_name = json_of(&created_backup)["name"]
        .as_str()
        .unwrap()
        .to_string();

    let started = send(
        "POST",
        "/api/servers/s1/start",
        "{}",
        Some(&cookie),
        Some(&csrf),
    );
    assert_eq!(
        started.status,
        200,
        "{}",
        String::from_utf8_lossy(&started.body)
    );
    assert_eq!(json_of(&started)["status"], "running");
    assert_eq!(fake.status_value(), Status::Running);

    let console = send(
        "GET",
        "/api/servers/s1/console?after=0",
        "",
        Some(&cookie),
        None,
    );
    assert_eq!(console.status, 200);
    let console = json_of(&console);
    assert_eq!(console["status"], "running");
    assert_eq!(console["can_send"], true);
    assert_eq!(console["lines"][0]["text"], "Server ready");

    let command = send(
        "POST",
        "/api/servers/s1/command",
        &json!({ "command": "say hello" }).to_string(),
        Some(&cookie),
        Some(&csrf),
    );
    assert_eq!(
        command.status,
        200,
        "{}",
        String::from_utf8_lossy(&command.body)
    );
    assert_eq!(fake.commands(), vec!["say hello".to_string()]);

    let players = send("GET", "/api/servers/s1/players", "", Some(&cookie), None);
    assert_eq!(players.status, 200);
    let players = json_of(&players);
    assert_eq!(players["online_count"], 1);
    assert_eq!(players["online"][0]["name"], "Alex");

    let backups = send("GET", "/api/servers/s1/backups", "", Some(&cookie), None);
    assert_eq!(backups.status, 200);
    let backups = json_of(&backups);
    assert_eq!(backups["backups"].as_array().unwrap().len(), 1);

    let restarted = send(
        "POST",
        "/api/servers/s1/restart",
        "{}",
        Some(&cookie),
        Some(&csrf),
    );
    assert_eq!(
        restarted.status,
        200,
        "{}",
        String::from_utf8_lossy(&restarted.body)
    );
    assert_eq!(json_of(&restarted)["status"], "running");
    assert_eq!(fake.start_count(), 2);

    let killed = send(
        "POST",
        "/api/servers/s1/kill",
        "{}",
        Some(&cookie),
        Some(&csrf),
    );
    assert_eq!(
        killed.status,
        200,
        "{}",
        String::from_utf8_lossy(&killed.body)
    );
    assert_eq!(json_of(&killed)["status"], "stopped");
    assert_eq!(fake.kill_count(), 1);

    let rejected = send(
        "POST",
        "/api/servers/s1/command",
        &json!({ "command": "list" }).to_string(),
        Some(&cookie),
        Some(&csrf),
    );
    assert_eq!(rejected.status, 409);
    assert!(
        String::from_utf8_lossy(&rejected.body).contains("not online"),
        "{}",
        String::from_utf8_lossy(&rejected.body)
    );

    let restored = send(
        "POST",
        "/api/servers/s1/backups/restore",
        &json!({ "name": backup_name }).to_string(),
        Some(&cookie),
        Some(&csrf),
    );
    assert_eq!(
        restored.status,
        200,
        "{}",
        String::from_utf8_lossy(&restored.body)
    );
    assert_eq!(json_of(&restored)["worlds"][0], "world");

    let deleted = send(
        "POST",
        "/api/servers/s1/backups/delete",
        &json!({ "name": backup_name }).to_string(),
        Some(&cookie),
        Some(&csrf),
    );
    assert_eq!(
        deleted.status,
        200,
        "{}",
        String::from_utf8_lossy(&deleted.body)
    );
    let after_delete = send("GET", "/api/servers/s1/backups", "", Some(&cookie), None);
    let after_delete = json_of(&after_delete);
    assert!(
        !after_delete["backups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|backup| backup["name"] == backup_name),
        "{after_delete}"
    );

    let started = send(
        "POST",
        "/api/servers/s1/start",
        "{}",
        Some(&cookie),
        Some(&csrf),
    );
    assert_eq!(started.status, 200);
    let stopped = send(
        "POST",
        "/api/servers/s1/stop",
        "{}",
        Some(&cookie),
        Some(&csrf),
    );
    assert_eq!(
        stopped.status,
        200,
        "{}",
        String::from_utf8_lossy(&stopped.body)
    );
    assert_eq!(json_of(&stopped)["status"], "stopped");
    assert_eq!(fake.status_value(), Status::Stopped);
    drop(server);
}
#[test]
fn server_settings_save_validate_and_reload_after_requests() {
    let fx = fixture("web-settings");
    let now = crate::schedule::unix_now();
    let owner = login_at(&fx.web, "owner", now);
    let viewer = login_at(&fx.web, "viewer", now);

    let properties = fx
        .web
        .handle_at(&get("/api/servers/s1/properties", &owner), now + 1);
    assert_eq!(properties.status, 200, "{}", properties.body_text());
    let invalid_port = fx.web.handle_at(
        &post("/api/servers/s1/properties", &owner, json!({ "port": 0 })),
        now + 2,
    );
    assert_eq!(invalid_port.status, 400);
    assert!(
        invalid_port.body_text().contains("between 1 and 65535"),
        "{}",
        invalid_port.body_text()
    );
    let saved = fx.web.handle_at(
        &post(
            "/api/servers/s1/properties",
            &owner,
            json!({
                "port": 25580,
                "motd": "Web settings",
                "max_players": 30,
                "view_distance": 12
            }),
        ),
        now + 3,
    );
    assert_eq!(saved.status, 200, "{}", saved.body_text());
    let reloaded = fx
        .web
        .handle_at(&get("/api/servers/s1/properties", &owner), now + 4);
    let reloaded = reloaded.json_value().unwrap();
    assert_eq!(reloaded["port"], 25580);
    assert_eq!(reloaded["motd"], "Web settings");
    assert_eq!(reloaded["max_players"], 30);
    assert_eq!(reloaded["view_distance"], 12);

    let bad_name = fx.web.handle_at(
        &post(
            "/api/servers/s1/name",
            &owner,
            json!({ "name": "bad/name" }),
        ),
        now + 5,
    );
    assert_eq!(bad_name.status, 400);
    assert!(
        bad_name.body_text().contains("letters, digits"),
        "{}",
        bad_name.body_text()
    );
    let renamed = fx.web.handle_at(
        &post(
            "/api/servers/s1/name",
            &owner,
            json!({ "name": "Renamed Survival" }),
        ),
        now + 6,
    );
    assert_eq!(renamed.status, 200, "{}", renamed.body_text());
    assert_eq!(renamed.json_value().unwrap()["name"], "Renamed Survival");
    let listed = fx
        .web
        .handle_at(&get("/api/servers", &owner), now + 7)
        .json_value()
        .unwrap();
    assert_eq!(listed["servers"][0]["name"], "Renamed Survival");

    let startup = fx
        .web
        .handle_at(&get("/api/servers/s1/startup", &owner), now + 8);
    assert_eq!(startup.status, 200, "{}", startup.body_text());
    let startup_before = startup.json_value().unwrap();
    let bad_memory = fx.web.handle_at(
        &post(
            "/api/servers/s1/startup",
            &owner,
            json!({ "memory_min_mb": 4096, "memory_max_mb": 1024 }),
        ),
        now + 9,
    );
    assert_eq!(bad_memory.status, 400);
    assert!(
        bad_memory.body_text().contains("Minimum memory"),
        "{}",
        bad_memory.body_text()
    );
    let saved_startup = fx.web.handle_at(
        &post(
            "/api/servers/s1/startup",
            &owner,
            json!({
                "memory_min_mb": 768,
                "memory_max_mb": 4096,
                "jvm_args": "-XX:+UseG1GC",
                "server_args": "nogui",
                "launch_args": "",
                "auto_restart": true
            }),
        ),
        now + 10,
    );
    assert_eq!(saved_startup.status, 200, "{}", saved_startup.body_text());
    let startup_reloaded = fx
        .web
        .handle_at(&get("/api/servers/s1/startup", &owner), now + 11)
        .json_value()
        .unwrap();
    assert_eq!(startup_reloaded["memory_min_mb"], 768);
    assert_eq!(startup_reloaded["memory_max_mb"], 4096);
    assert_eq!(startup_reloaded["jvm_args"], "-XX:+UseG1GC");
    assert_eq!(startup_reloaded["server_args"], "nogui");
    assert_eq!(startup_reloaded["auto_restart"], true);
    assert_eq!(startup_reloaded["jar"], startup_before["jar"]);

    let schedules = fx
        .web
        .handle_at(&get("/api/servers/s1/schedules", &owner), now + 12)
        .json_value()
        .unwrap();
    let mut bad_schedule = schedules.clone();
    bad_schedule["backup"]["retention"] = json!(0);
    let rejected = fx.web.handle_at(
        &post("/api/servers/s1/schedules", &owner, bad_schedule),
        now + 13,
    );
    assert_eq!(rejected.status, 400);
    assert!(
        rejected.body_text().contains("retention"),
        "{}",
        rejected.body_text()
    );
    let mut next_schedule = schedules.clone();
    next_schedule["backup"]["interval_minutes"] = json!(120);
    next_schedule["backup"]["retention"] = json!(7);
    next_schedule["backup"]["retention_days"] = json!(14);
    next_schedule["backup"]["daily"] = json!({ "hour": 3, "minute": 30 });
    next_schedule["restart"]["mode"] = json!("off");
    next_schedule["commands"] = json!([]);
    let saved_schedule = fx.web.handle_at(
        &post("/api/servers/s1/schedules", &owner, next_schedule),
        now + 14,
    );
    assert_eq!(saved_schedule.status, 200, "{}", saved_schedule.body_text());
    let schedule_reloaded = fx
        .web
        .handle_at(&get("/api/servers/s1/schedules", &owner), now + 15)
        .json_value()
        .unwrap();
    assert_eq!(schedule_reloaded["backup"]["interval_minutes"], 120);
    assert_eq!(schedule_reloaded["backup"]["retention"], 7);
    assert_eq!(schedule_reloaded["backup"]["retention_days"], 14);
    assert_eq!(schedule_reloaded["backup"]["daily"]["hour"], 3);
    assert_eq!(schedule_reloaded["backup"]["daily"]["minute"], 30);

    let view_properties = fx.web.handle_at(
        &post(
            "/api/servers/s1/properties",
            &viewer,
            json!({ "port": 25581 }),
        ),
        now + 16,
    );
    assert_eq!(view_properties.status, 403);
    let view_name = fx.web.handle_at(
        &post("/api/servers/s1/name", &viewer, json!({ "name": "Nope" })),
        now + 17,
    );
    assert_eq!(view_name.status, 403);
}

#[test]
fn live_player_list_edits_and_whitelist_toggle_use_server_commands() {
    let fx = fixture("web-live-player-lists-offline");
    let mut props = crate::minecraft::Properties::load(&fx.server_dir);
    props.set("online-mode", "false");
    props.save(&fx.server_dir).unwrap();
    let now = crate::schedule::unix_now();
    let owner = login_at(&fx.web, "owner", now);
    let started = fx
        .web
        .handle_at(&post("/api/servers/s1/start", &owner, json!({})), now + 1);
    assert_eq!(started.status, 200, "{}", started.body_text());
    assert_eq!(fx.node.status_value(), Status::Running);

    // Offline-mode whitelist: the file gets the offline UUID, then the running
    // server is told to reload its whitelist.
    let added = fx.web.handle_at(
        &post(
            "/api/servers/s1/players",
            &owner,
            json!({ "list": "whitelist", "action": "add", "name": "Alex" }),
        ),
        now + 2,
    );
    assert_eq!(added.status, 200, "{}", added.body_text());
    assert_eq!(added.json_value().unwrap()["whitelist"][0]["name"], "Alex");
    assert!(
        fx.node
            .commands()
            .iter()
            .any(|command| command == "whitelist reload"),
        "{:?}",
        fx.node.commands()
    );
    let removed = fx.web.handle_at(
        &post(
            "/api/servers/s1/players",
            &owner,
            json!({ "list": "whitelist", "action": "remove", "name": "Alex" }),
        ),
        now + 3,
    );
    assert_eq!(removed.status, 200, "{}", removed.body_text());
    assert!(removed.json_value().unwrap()["whitelist"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        fx.node
            .commands()
            .iter()
            .filter(|command| *command == "whitelist reload")
            .count(),
        2
    );

    // Saving white-list in Settings must reach the running server too.
    let saved = fx.web.handle_at(
        &post(
            "/api/servers/s1/properties",
            &owner,
            json!({ "white_list": true }),
        ),
        now + 4,
    );
    assert_eq!(saved.status, 200, "{}", saved.body_text());
    assert_eq!(saved.json_value().unwrap()["white_list"], true);
    assert!(
        fx.node
            .commands()
            .iter()
            .any(|command| command == "whitelist on"),
        "{:?}",
        fx.node.commands()
    );
    let saved = fx.web.handle_at(
        &post(
            "/api/servers/s1/properties",
            &owner,
            json!({ "white_list": false }),
        ),
        now + 5,
    );
    assert_eq!(saved.status, 200, "{}", saved.body_text());
    assert!(
        fx.node
            .commands()
            .iter()
            .any(|command| command == "whitelist off"),
        "{:?}",
        fx.node.commands()
    );

    // Online-mode whitelist and moderation lists use the server's own commands
    // so the running server accepts them and writes the right UUIDs.
    let online = fixture("web-live-player-lists-online");
    fs::write(
        online.server_dir.join("whitelist.json"),
        r#"[{"uuid":"00000000-0000-0000-0000-000000000000","name":"Alex"}]"#,
    )
    .unwrap();
    let owner = login_at(&online.web, "owner", now);
    let started = online
        .web
        .handle_at(&post("/api/servers/s1/start", &owner, json!({})), now + 6);
    assert_eq!(started.status, 200, "{}", started.body_text());
    let removed = online.web.handle_at(
        &post(
            "/api/servers/s1/players",
            &owner,
            json!({ "list": "whitelist", "action": "remove", "name": "Alex" }),
        ),
        now + 7,
    );
    assert_eq!(removed.status, 200, "{}", removed.body_text());
    let added = online.web.handle_at(
        &post(
            "/api/servers/s1/players",
            &owner,
            json!({ "list": "ops", "action": "add", "name": "Steve", "level": 3 }),
        ),
        now + 8,
    );
    assert_eq!(added.status, 200, "{}", added.body_text());
    let banned = online.web.handle_at(
        &post(
            "/api/servers/s1/players",
            &owner,
            json!({
                "list": "banned-players",
                "action": "add",
                "name": "Alex",
                "reason": "Griefing"
            }),
        ),
        now + 9,
    );
    assert_eq!(banned.status, 200, "{}", banned.body_text());
    let commands = online.node.commands();
    for expected in ["whitelist remove Alex", "op Steve", "ban Alex Griefing"] {
        assert!(
            commands.iter().any(|command| command == expected),
            "missing {expected}: {commands:?}"
        );
    }
}

#[test]
fn backup_while_running_pauses_and_resumes_saves_like_desktop() {
    let fx = fixture("backup-pause-saves");
    let owner = login_at(&fx.web, "owner", 1_000);
    let started = fx
        .web
        .handle_at(&post("/api/servers/s1/start", &owner, json!({})), 1_001);
    assert_eq!(started.status, 200, "{}", started.body_text());
    let created = fx
        .web
        .handle_at(&post("/api/servers/s1/backups", &owner, json!({})), 1_002);
    assert_eq!(created.status, 200, "{}", created.body_text());
    assert_eq!(
        fx.node.commands(),
        vec![
            "save-off".to_string(),
            "save-all flush".to_string(),
            "save-on".to_string()
        ]
    );
}

#[test]
fn node_list_rotate_and_remove_work_over_http() {
    let fx = fixture("web-nodes");
    let now = crate::schedule::unix_now();
    let (mut record, old_token) =
        crate::node::NodeRecord::new_token_node("node-phone", "Phone", "https://phone.test:38412");
    record.apply_heartbeat(
        now,
        2,
        vec!["Survival".to_string(), "Creative".to_string()],
        Some(12.5),
        Some(1024),
        Some(4096),
        None,
        None,
    );
    fx.store
        .update(&mut |data| {
            data.nodes.push(record.clone());
            Ok(())
        })
        .unwrap();
    let owner = login_at(&fx.web, "owner", now);
    let viewer = login_at(&fx.web, "viewer", now);

    let listed = fx.web.handle_at(&get("/api/nodes", &owner), now + 1);
    assert_eq!(listed.status, 200, "{}", listed.body_text());
    let listed = listed.json_value().unwrap();
    let nodes = listed["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0]["local"], true);
    let local_id = nodes[0]["id"].as_str().unwrap().to_string();
    let phone = &nodes[1];
    assert_eq!(phone["id"], "node-phone");
    assert_eq!(phone["name"], "Phone");
    assert_eq!(phone["status"], "online");
    assert_eq!(phone["last_seen"], now);
    assert_eq!(phone["server_count"], 2);
    assert_eq!(phone["servers"][0], "Survival");
    assert_eq!(phone["stats"]["cpu_percent"], 12.5);
    assert_eq!(phone["stats"]["memory_used_bytes"], 1024);

    let denied = fx.web.handle_at(
        &post(
            "/api/nodes/rotate",
            &viewer,
            json!({ "node_id": "node-phone" }),
        ),
        now + 2,
    );
    assert_eq!(denied.status, 403);
    let rotated = fx.web.handle_at(
        &post(
            "/api/nodes/rotate",
            &owner,
            json!({ "node_id": "node-phone" }),
        ),
        now + 3,
    );
    assert_eq!(rotated.status, 200, "{}", rotated.body_text());
    let rotated = rotated.json_value().unwrap();
    let new_token = rotated["token"].as_str().unwrap().to_string();
    assert!(!new_token.is_empty());
    assert_eq!(rotated["name"], "Phone");
    let snapshot = fx.store.snapshot();
    let stored = snapshot
        .nodes
        .iter()
        .find(|record| record.id == "node-phone")
        .unwrap();
    assert!(!stored.verify_token(&old_token));
    assert!(stored.verify_token(&new_token));
    assert_eq!(stored.status, crate::node::NodeStatus::Offline);

    let denied_remove = fx.web.handle_at(
        &post(
            "/api/nodes/remove",
            &viewer,
            json!({ "node_id": "node-phone" }),
        ),
        now + 4,
    );
    assert_eq!(denied_remove.status, 403);
    let local_remove = fx.web.handle_at(
        &post("/api/nodes/remove", &owner, json!({ "node_id": local_id })),
        now + 5,
    );
    assert_eq!(local_remove.status, 400);
    assert!(
        local_remove
            .body_text()
            .contains("local node cannot be removed"),
        "{}",
        local_remove.body_text()
    );
    let removed = fx.web.handle_at(
        &post(
            "/api/nodes/remove",
            &owner,
            json!({ "node_id": "node-phone" }),
        ),
        now + 6,
    );
    assert_eq!(removed.status, 200, "{}", removed.body_text());
    assert_eq!(removed.json_value().unwrap()["name"], "Phone");
    let again = fx.web.handle_at(
        &post(
            "/api/nodes/remove",
            &owner,
            json!({ "node_id": "node-phone" }),
        ),
        now + 7,
    );
    assert_eq!(again.status, 404);
    let after = fx
        .web
        .handle_at(&get("/api/nodes", &owner), now + 8)
        .json_value()
        .unwrap();
    assert_eq!(after["nodes"].as_array().unwrap().len(), 1);
    let actions = audit_actions(&fx.web);
    assert!(actions.contains(&audit::action::NODE_ROTATE.to_string()));
    assert!(actions.contains(&audit::action::NODE_REMOVE.to_string()));
}

#[test]
fn nodes_create_edit_test_and_remove_with_rights_and_audit_over_http() {
    let fx = fixture("web-node-crud");
    let now = crate::schedule::unix_now();
    let owner = login_at(&fx.web, "owner", now);
    fx.store
        .update(&mut |data| {
            let hash = hash_password("secret-pass").unwrap();
            data.users.push(UserAccount {
                id: "u-admin".to_string(),
                username: "admin".to_string(),
                role: Role::Admin,
                password_hash: hash.clone(),
                created_at: 1,
                disabled: false,
                totp_secret: String::new(),
                must_change_password: false,
                recovery_code_hashes: Vec::new(),
            });
            data.users.push(UserAccount {
                id: "u-operator".to_string(),
                username: "operator".to_string(),
                role: Role::User,
                password_hash: hash,
                created_at: 1,
                disabled: false,
                totp_secret: String::new(),
                must_change_password: false,
                recovery_code_hashes: Vec::new(),
            });
            data.config.shares.push(ServerShare {
                server_id: "s1".to_string(),
                user_id: "u-operator".to_string(),
                access: ShareLevel::Control,
            });
            Ok(())
        })
        .unwrap();
    let admin = login_at(&fx.web, "admin", now + 1);
    let operator = login_at(&fx.web, "operator", now + 2);
    let payload = json!({
        "name": "Build box",
        "address": "https://build.test",
        "port": 38412,
        "token": "",
        "total_ram_mb": 4096,
        "total_disk_mb": 20000,
        "max_servers": 1
    });
    let denied = fx
        .web
        .handle_at(&post("/api/nodes", &operator, payload.clone()), now + 3);
    assert_eq!(denied.status, 403, "{}", denied.body_text());
    let created = fx
        .web
        .handle_at(&post("/api/nodes", &admin, payload.clone()), now + 4);
    assert_eq!(created.status, 201, "{}", created.body_text());
    let created = created.json_value().unwrap();
    let node_id = created["node_id"].as_str().unwrap().to_string();
    let token = created["token"].as_str().unwrap().to_string();
    assert!(!token.is_empty());
    assert_eq!(created["name"], "Build box");
    assert_eq!(created["port"], 38412);
    assert_eq!(created["total_ram_mb"], 4096);
    assert_eq!(created["total_disk_mb"], 20000);
    assert_eq!(created["max_servers"], 1);
    let listed = fx
        .web
        .handle_at(&get("/api/nodes", &owner), now + 5)
        .json_value()
        .unwrap();
    let node = listed["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["id"] == node_id.as_str())
        .unwrap();
    assert_eq!(node["port"], 38412);
    assert_eq!(node["total_ram_mb"], 4096);
    assert_eq!(node["free_ram_mb"], 4096);
    assert_eq!(node["free_disk_mb"], 20000);
    assert_eq!(node["assigned_servers"], 0);
    assert_eq!(node["running_servers"], 0);
    assert_eq!(node["can_remove"], true);
    assert_eq!(node["remove_blocked_reason"], Value::Null);

    let update_payload = json!({
        "node_id": node_id,
        "name": "Build box 2",
        "address": "https://build2.test",
        "port": 38413,
        "token": "",
        "total_ram_mb": 8192,
        "total_disk_mb": 40000,
        "max_servers": 3
    });
    let denied_update = fx.web.handle_at(
        &post("/api/nodes/update", &operator, update_payload.clone()),
        now + 6,
    );
    assert_eq!(denied_update.status, 403);
    let updated = fx
        .web
        .handle_at(&post("/api/nodes/update", &owner, update_payload), now + 7);
    assert_eq!(updated.status, 200, "{}", updated.body_text());
    let updated = updated.json_value().unwrap();
    assert_eq!(updated["name"], "Build box 2");
    assert_eq!(updated["port"], 38413);
    assert_eq!(updated["total_ram_mb"], 8192);
    assert_eq!(updated["max_servers"], 3);
    assert!(updated["token"].is_null());
    let stored = fx
        .store
        .snapshot()
        .nodes
        .into_iter()
        .find(|record| record.id == node_id)
        .unwrap();
    assert!(
        stored.verify_token(&token),
        "empty edit keeps the old token"
    );

    let denied_test = fx.web.handle_at(
        &post("/api/nodes/test", &operator, json!({ "node_id": node_id })),
        now + 8,
    );
    assert_eq!(denied_test.status, 403);
    let tested = fx.web.handle_at(
        &post("/api/nodes/test", &admin, json!({ "node_id": "local" })),
        now + 9,
    );
    assert_eq!(tested.status, 200, "{}", tested.body_text());
    let tested = tested.json_value().unwrap();
    assert_eq!(tested["ok"], true);
    assert_eq!(tested["result"], "reachable");
    assert_eq!(tested["message"], "Reachable");

    let mut assigned = ServerConfig::new("Remote", fx.root.path().join("remote"));
    assigned.id = "s-remote".to_string();
    assigned.owner = "u-owner".to_string();
    assigned.node_id = node_id.clone();
    fx.store
        .update(&mut |data| {
            data.config.servers.push(assigned.clone());
            Ok(())
        })
        .unwrap();
    let blocked = fx.web.handle_at(
        &post("/api/nodes/remove", &owner, json!({ "node_id": node_id })),
        now + 10,
    );
    assert_eq!(blocked.status, 400, "{}", blocked.body_text());
    assert!(
        blocked.body_text().contains("still has 1 server"),
        "{}",
        blocked.body_text()
    );
    let denied_remove = fx.web.handle_at(
        &post(
            "/api/nodes/remove",
            &operator,
            json!({ "node_id": node_id }),
        ),
        now + 11,
    );
    assert_eq!(denied_remove.status, 403);
    fx.store
        .update(&mut |data| {
            data.config.servers.retain(|server| server.id != "s-remote");
            Ok(())
        })
        .unwrap();
    let removed = fx.web.handle_at(
        &post("/api/nodes/remove", &owner, json!({ "node_id": node_id })),
        now + 12,
    );
    assert_eq!(removed.status, 200, "{}", removed.body_text());
    let actions = audit_actions(&fx.web);
    assert!(actions.contains(&audit::action::NODE_ADD.to_string()));
    assert!(actions.contains(&audit::action::NODE_EDIT.to_string()));
    assert!(actions.contains(&audit::action::NODE_TEST.to_string()));
    assert!(actions.contains(&audit::action::NODE_REMOVE.to_string()));
}

#[test]
fn static_bundle_has_content_warnings_and_dependency_controls() {
    let fx = fixture("modrinth-assets");
    let html = fx.web.handle(&HttpRequest::new("GET", "/")).body_text();
    let js = fx
        .web
        .handle(&HttpRequest::new("GET", "/assets/panel.js"))
        .body_text();
    for marker in [
        "id=\"mods-warnings\"",
        "id=\"mods-warnings-list\"",
        "Start warnings",
        "<th>Updated</th>",
        "<th>Matched file</th>",
        "<th>Required dependencies</th>",
    ] {
        assert!(html.contains(marker), "missing {marker} in index.html");
    }
    for marker in [
        "Missing dependency",
        "Client-only mod",
        "loadContentWarnings",
        "content-warnings",
        "install_dependencies",
        "Matched file",
        "Install required:",
        "dep-check",
    ] {
        assert!(js.contains(marker), "missing {marker} in panel.js");
    }
}

#[test]
fn live_modrinth_search_answers_or_reports_unavailable() {
    let fx = fixture("live-modrinth");
    let now = crate::schedule::unix_now();
    let owner = login_at(&fx.web, "owner", now);
    let response = fx.web.handle_at(
        &get(
            "/api/servers/s1/modrinth/search?kind=plugins&query=luckperms&sort=relevance&offset=0",
            &owner,
        ),
        now + 1,
    );
    if response.status == 200 {
        let body = response.json_value().unwrap();
        assert_eq!(body["kind"], "plugins");
        assert!(
            !body["hits"].as_array().unwrap().is_empty(),
            "live Modrinth search returned no hits: {body}"
        );
    } else {
        assert_eq!(response.status, 503, "{}", response.body_text());
        assert!(
            response.body_text().contains("Could not search Modrinth"),
            "{}",
            response.body_text()
        );
    }
}
#[test]
fn installed_mods_show_source_and_fallback_update_hint_when_modrinth_is_offline() {
    let fx = fixture_with_modrinth("mods-offline", "http://127.0.0.1:9");
    fs::write(
        fx.server_dir.join("plugins").join("sample-offline.jar"),
        b"jar",
    )
    .unwrap();
    let record_path = crate::content_install::metadata_path(fx.root.path(), "s1");
    crate::content_install::record_install(
        &record_path,
        crate::content_install::InstallRecord {
            project_id: "p1".to_string(),
            slug: "sample-offline".to_string(),
            title: "Sample Offline".to_string(),
            version_id: "ver-1".to_string(),
            version_number: "1.0".to_string(),
            game_version: "1.21.4".to_string(),
            loader: "paper".to_string(),
            kind: crate::content_install::InstallContentKind::Plugins,
            file_name: "sample-offline.jar".to_string(),
            installed_at_unix: 1,
            required_dependencies: Vec::new(),
        },
    )
    .unwrap();
    let now = crate::schedule::unix_now();
    let owner = login_at(&fx.web, "owner", now);
    let mods = fx
        .web
        .handle_at(&get("/api/servers/s1/mods", &owner), now + 1);
    assert_eq!(mods.status, 200, "{}", mods.body_text());
    let mods = mods.json_value().unwrap();
    let file = mods["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["base_name"] == "sample-offline.jar")
        .unwrap();
    assert_eq!(file["title"], "Sample Offline");
    assert_eq!(file["version"], "1.0");
    assert_eq!(file["source"], "Modrinth");
    let updates = fx
        .web
        .handle_at(&get("/api/servers/s1/mods/updates", &owner), now + 2);
    assert_eq!(updates.status, 200, "{}", updates.body_text());
    assert_eq!(
        updates.json_value().unwrap()["updates"][0]["hint"],
        "Update check unavailable"
    );

    let started = fx
        .web
        .handle_at(&post("/api/servers/s1/start", &owner, json!({})), now + 3);
    assert_eq!(started.status, 200, "{}", started.body_text());
    let toggle = fx.web.handle_at(
        &post(
            "/api/servers/s1/mods/toggle",
            &owner,
            json!({ "folder": "plugins", "name": "sample-offline.jar", "enabled": false }),
        ),
        now + 4,
    );
    assert_eq!(toggle.status, 409, "{}", toggle.body_text());
    assert!(
        toggle.body_text().contains("Stop the server"),
        "{}",
        toggle.body_text()
    );
    let delete = fx.web.handle_at(
        &post(
            "/api/servers/s1/mods/delete",
            &owner,
            json!({ "folder": "plugins", "name": "sample-offline.jar" }),
        ),
        now + 5,
    );
    assert_eq!(delete.status, 409, "{}", delete.body_text());
}

#[test]
fn static_bundle_has_restore_dialog_and_world_download_controls() {
    for marker in [
        "id=\"restore-modal\"",
        "id=\"restore-confirm-view\"",
        "id=\"restore-progress\"",
        "id=\"restore-report\"",
        "id=\"backup-world-status\"",
        "id=\"backup-world-cancel\"",
        "<table class=\"dense backup-table\">",
    ] {
        assert!(INDEX_HTML.contains(marker), "missing HTML marker {marker}");
    }
    for marker in [
        "function openRestoreDialog(backup)",
        "function renderRestoreReport(backup, result)",
        "function setWorldDownloadStatus(text, percent, running)",
        "state.worldDownload.cancelled = true;",
        "/world-download/finish",
    ] {
        assert!(PANEL_JS.contains(marker), "missing JS marker {marker}");
    }
    for marker in [
        ".backup-table td:nth-child(2), .backup-table td:nth-child(3), .backup-table td:nth-child(4)",
        ".world-download-status",
        ".restore-dialog",
        ".restore-steps",
        ".restore-progress-log",
    ] {
        assert!(PANEL_CSS.contains(marker), "missing CSS marker {marker}");
    }
    assert!(ACCESS_CSS.contains(".brand-mark"));
}

#[test]
fn static_bundle_contains_mod_settings_and_node_action_controls() {
    for marker in [
        "id=\"mods-action-note\"",
        "id=\"mods-error\"",
        "<th>Name</th><th>Version</th><th>Source</th><th>Update</th>",
        "id=\"node-token-box\"",
        "id=\"node-token-copy\"",
        "id=\"node-form\"",
        "id=\"node-name\"",
        "id=\"node-address\"",
        "id=\"node-port\"",
        "id=\"node-token\"",
        "id=\"node-total-ram\"",
        "id=\"node-total-disk\"",
        "id=\"node-max-servers\"",
        "<th>Free capacity</th>",
        "id=\"server-name-form\"",
        "id=\"server-name-error\"",
        "id=\"settings-note\"",
        "id=\"properties-error\"",
        "id=\"startup-error\"",
        "id=\"schedules-error\"",
    ] {
        assert!(INDEX_HTML.contains(marker), "missing HTML marker {marker}");
    }
    for marker in [
        "/mods/updates",
        "/api/nodes/remove",
        "/api/nodes/rotate",
        "/api/nodes/update",
        "/api/nodes/test",
        "No node has enough free capacity for this server.",
        "node-edit-id",
        "server-name-form",
        "modContentBlock",
        "Update check unavailable",
        "The local node cannot be removed.",
        "The local node has no token to rotate.",
    ] {
        assert!(PANEL_JS.contains(marker), "missing JS marker {marker}");
    }
}

#[test]
fn static_bundle_keeps_controls_dense_and_player_notes_live() {
    for marker in [
        "While the server is running, changes are sent to the live server right away.",
        "A running server applies the white-list toggle live; restart it to apply the other changes.",
        "<a class=\"btn small\" href=\"/\">Back to servers</a>",
    ] {
        assert!(INDEX_HTML.contains(marker), "HTML missing {marker}");
    }
    assert!(
        !INDEX_HTML.contains("/whitelist reload"),
        "the player note should describe live edits, not manual reloads"
    );
    assert_eq!(
        INDEX_HTML.matches("class=\"account-grid\"").count(),
        1,
        "the account forms should pack into one balanced layout"
    );
    for marker in [
        "display: inline-flex;",
        "text-decoration: none;",
        "white-space: nowrap;",
        "padding: 5px 0; margin: -5px 0;",
        ".account-grid { columns: 2; column-gap: 12px; }",
        ".account-grid .account-form { break-inside: avoid; margin-bottom: 12px; }",
        ".settings-name-form input {",
        ".modrinth-table td[data-label=\"Latest\"] { white-space: nowrap; overflow-wrap: normal; }",
    ] {
        assert!(PANEL_CSS.contains(marker), "CSS missing {marker}");
    }
    for marker in [
        "const nodeLabel = server.node_name || server.node_id || 'This computer';",
        "nodeCell.title = nodeLabel;",
    ] {
        assert!(PANEL_JS.contains(marker), "JS missing {marker}");
    }
}

#[test]
fn static_bundle_keeps_token_panel_roles_audit_and_player_form_intact() {
    assert_eq!(
        PANEL_JS.matches(".notice:not(#node-token-box)").count(),
        2,
        "notices must never overwrite the node token panel"
    );
    for marker in [
        "function canManageAccount(account)",
        "return state.user.role === 'Admin' && account.role === 'User';",
        "if (canManageAccount(account)) {",
        "const allowed = state.user && state.user.role === 'Owner' ? ['User', 'Admin', 'Owner'] : ['User'];",
    ] {
        assert!(PANEL_JS.contains(marker), "JS missing {marker}");
    }
    for marker in [
        ".audit-table th:nth-child(-n+4),",
        ".audit-table td:nth-child(-n+4) { white-space: nowrap; }",
        ".audit-table td:nth-child(5) { overflow-wrap: anywhere; }",
        "table.audit-table td:nth-child(-n+4) { white-space: normal; overflow-wrap: anywhere; }",
    ] {
        assert!(PANEL_CSS.contains(marker), "CSS missing {marker}");
    }
    assert_eq!(
        INDEX_HTML
            .matches("<a class=\"btn small\" href=\"/\">Back to servers</a>")
            .count(),
        3,
        "accounts, audit and account views each need a way back to the servers"
    );
    assert!(
        INDEX_HTML.contains("<table class=\"dense accounts-table audit-table\">"),
        "the audit table needs its own wrapping rules"
    );
    assert!(
        INDEX_HTML.contains("<label for=\"player-reason\">Reason (optional)\n                  <input id=\"player-reason\""),
        "player list labels must stay attached to their fields"
    );
}

#[test]
fn escaped_level_type_from_minecraft_properties_loads_and_saves() {
    let fx = fixture("escaped-level-type");
    fs::write(
        fx.server_dir.join("server.properties"),
        "server-port=25570\nlevel-name=world\nlevel-type=minecraft\\:normal\nmotd=\u{00a7}6Hello\\: world\n",
    )
    .unwrap();
    let owner = login_at(&fx.web, "owner", 7_000);
    let view = fx
        .web
        .handle_at(&get("/api/servers/s1/properties", &owner), 7_001);
    assert_eq!(view.status, 200, "{}", view.body_text());
    let body = view.json_value().unwrap();
    assert_eq!(body["level_type"], "minecraft:normal");
    assert_eq!(body["motd"], "\u{00a7}6Hello: world");
    let saved = fx.web.handle_at(
        &post(
            "/api/servers/s1/properties",
            &owner,
            json!({
                "motd": "\u{00a7}6Hello: world",
                "level_type": body["level_type"].clone(),
            }),
        ),
        7_002,
    );
    assert_eq!(saved.status, 200, "{}", saved.body_text());
    assert_eq!(
        saved.json_value().unwrap()["level_type"],
        "minecraft:normal"
    );
    assert_eq!(saved.json_value().unwrap()["motd"], "\u{00a7}6Hello: world");
    let file = fs::read_to_string(fx.server_dir.join("server.properties")).unwrap();
    assert!(file.contains("level-type=minecraft:normal"), "{file}");
    assert!(file.contains("motd=\u{00a7}6Hello: world"), "{file}");
    // A client that still sends the escaped form is accepted and stored plain.
    let escaped = fx.web.handle_at(
        &post(
            "/api/servers/s1/properties",
            &owner,
            json!({ "level_type": "minecraft\\:flat" }),
        ),
        7_003,
    );
    assert_eq!(escaped.status, 200, "{}", escaped.body_text());
    assert_eq!(
        escaped.json_value().unwrap()["level_type"],
        "minecraft:flat"
    );
}

#[test]
fn static_bundle_shows_create_and_audit_errors_inside_their_views() {
    for marker in [
        "id=\"create-node-hint\"",
        "id=\"create-error\"",
        "id=\"audit-error\"",
        "The folder must be new or empty; the node creates it.",
    ] {
        assert!(INDEX_HTML.contains(marker), "HTML missing {marker}");
    }
    for marker in [
        "function updateCreateNodeHint()",
        "No node is online. Wait until a node reconnects or open the Nodes tab, then try again.",
        "is online. The node creates the folder and downloads the server jar.",
        "setFieldError('create-error', error.message);",
        "setFieldError('audit-error', error.message);",
        "$('create-node').addEventListener('change', () => {\n    updateCreateNodeHint();\n    scheduleCreatePreflight();\n  });",
        "function createProgressSummary(progress)",
        "if (!$('create-name').value.trim() || !$('create-folder').value.trim())",
        "const steps = createProgressSummary(result.progress).join(' · ');",
        "Settings saved. Restart the server to apply the changes; the whitelist toggle applies live.",
        "const SERVER_POLL_MS = 2500;",
        "const SLOW_DOWNLOAD_MS = 9000;",
        "function startSlowHint(element, text)",
        "function stopSlowHint(element)",
        "Still downloading Java ${fix.value}. The runtime is about 200 MB and can take a few minutes; keep this page open.",
        "Still creating the server. The server download can take a few minutes on a slow connection; keep this page open.",
        "Still installing Java ${major}. The runtime is about 200 MB and can take a few minutes; keep this page open.",
        "state.propertiesLoadedFor = null;",
        "async function prefillCreateDefaults()",
        "const data = await api('/api/servers/create-defaults');",
        "if (!$('create-version').value.trim() && data.version)",
        "state.createDefaultsLoaded = false;",
        "const request = ++state.propertiesRequest;",
        "if (request !== state.propertiesRequest || !current || current.id !== server.id) return;",
        "Server settings could not be loaded: ${error.message}",
        "state.propertiesLoadedFor !== current.id || !current.can_control",
        "function startServerPoll()",
        "function applyPolledServers(servers)",
        "state.serverPollTimer = setTimeout(() => pollServerList(token), SERVER_POLL_MS);",
        "server.players_online ?? ''",
        "server.players_max ?? ''",
        "server.memory_mb ?? ''",
        "server.java_major ?? ''",
        "server.running ? 1 : 0",
        "$('create-motd').value = '';",
        "$('create-start').checked = false;",
        "The latest Minecraft version could not be loaded. Type a version, for example 1.21.4.",
    ] {
        assert!(PANEL_JS.contains(marker), "JS missing {marker}");
    }
    assert!(
        !PANEL_JS.contains("if (error.status !== 401) showNotice(error.message, true);\n    } finally {\n      updateCreateNodeHint();"),
        "create errors must show inside the create view"
    );
}

#[test]
fn static_bundle_explains_a_network_server_folder() {
    for marker in [
        "is on a network drive. Minecraft servers on a network drive can be slower, file locks can fail and backups take longer. A local folder is more reliable.",
        "function isNetworkFolderPath(value)",
        "function updateCreateNetworkHint()",
        r"if (text.startsWith('\\')) return text.split('\\').filter(Boolean).length >= 2;",
        "if (text.startsWith('//')) return text.split('/').filter(Boolean).length >= 2;",
        "$('create-folder').addEventListener('input', updateCreateNetworkHint);",
        "$('create-folder').addEventListener('change', updateCreateNetworkHint);",
        "updateCreateNetworkHint();\n      $('create-motd').value = '';",
    ] {
        assert!(PANEL_JS.contains(marker), "JS missing {marker}");
    }
    assert!(
        INDEX_HTML
            .contains("id=\"create-network-hint\" class=\"notice small\" role=\"status\" hidden"),
        "the network folder hint must stay hidden until needed"
    );
}

#[test]
fn static_bundle_shows_modpack_install_progress() {
    for marker in [
        "const busyLabel = kind === 'modpacks' ? 'Installing server part…' : 'Installing…';",
        "Installing the server part of this modpack and checking every file hash. This can take a few minutes; keep this page open.",
        "Still installing the modpack. Large packs download many files; keep this page open. A backup is written first when files already exist.",
        "const clearBusy = () => {",
        "stopSlowHint(status);",
        "button.textContent = busyLabel;",
        "startSlowHint(status, slowText);",
        "clearBusy();\n      await loadMods(state.modsFolder);",
        "} finally {\n      clearBusy();\n    }",
        "Still searching Modrinth. The connection to Modrinth can be slow; keep this page open.",
        "startSlowHint(status, slowSearchText);",
        "if (status.textContent === slowSearchText)",
        "const busyText = `Loading versions of ${hit.title}…`;",
        "Still loading ${hit.title} versions. The connection to Modrinth can be slow; keep this page open.",
        "startSlowHint(status, slowText);",
        "if (status.textContent === busyText || status.textContent === slowText)",
    ] {
        assert!(PANEL_JS.contains(marker), "JS missing {marker}");
    }
}

#[test]
fn static_bundle_shows_panel_version_and_update_status_in_the_topbar() {
    for marker in [
        "id=\"panel-version\"",
        "id=\"panel-update\"",
        "class=\"update-pill\"",
        "class=\"muted small topbar-version\"",
    ] {
        assert!(INDEX_HTML.contains(marker), "HTML missing {marker}");
    }
    for marker in [
        "function renderPanelVersion(data)",
        "function renderPanelUpdate(data)",
        "async function refreshPanelReleaseStatus()",
        "renderPanelVersion(await api('/api/about'));",
        "renderPanelUpdate(await api('/api/update'));",
        "Update ready: ${latest}",
        "Open What's new to check and download it.",
        "setMobileView(view);\n    startServerPoll();\n    refreshPanelReleaseStatus();",
        "renderPanelVersion(data);\n      $('about-version').textContent",
        "renderPanelUpdate(data);\n      result.hidden = false;",
    ] {
        assert!(PANEL_JS.contains(marker), "JS missing {marker}");
    }
    for marker in [
        ".topbar-version { display: flex; flex-wrap: wrap; align-items: center; gap: 4px 6px; overflow-wrap: anywhere; }",
        ".update-pill {",
        ".topbar .brand-row p { display: flex; font-size: 11px; }",
    ] {
        assert!(PANEL_CSS.contains(marker), "CSS missing {marker}");
    }
}

#[test]
fn static_bundle_keeps_focus_after_saving_and_rebuilding_lists() {
    for marker in [
        "function preserveFocus(update, fallbackIds = [])",
        "function restoreSaveFocus(target, fallback)",
        "const next = usable(target) ? target : usable(fallback) ? fallback : null;",
        "if (next) next.focus({ preventScroll: true });",
        "preserveFocus(() => renderMembers(), ['members-invite-name', 'members-invite-role']);",
        "preserveFocus(() => renderSharing(), ['sharing-user', 'sharing-access', 'sharing-owner-user', 'sharing-save', 'sharing-owner-save']);",
        "preserveFocus(() => renderScheduleCommands(), ['sched-command-add']);",
        "const focusTarget = document.activeElement;",
        "restoreSaveFocus(focusTarget, button);",
        "restoreSaveFocus(focusTarget, $('account-key-label'));",
        "restoreSaveFocus(focusTarget, $('tasks-save'));",
        "select.dataset.focusKey = `member-role:${member.user_id}`;",
        "remove.dataset.focusKey = `member-remove:${member.user_id}`;",
        "change.dataset.focusKey = `share-change:${share.user_id}`;",
        "remove.dataset.focusKey = `sched-remove:${index}`;",
    ] {
        assert!(PANEL_JS.contains(marker), "JS missing {marker}");
    }
    assert!(
        PANEL_JS.contains("$('account-totp-status').focus({ preventScroll: true });"),
        "two-factor changes must move focus to the status line"
    );
}

#[test]
fn static_bundle_has_unique_element_ids() {
    let mut seen = std::collections::HashSet::new();
    let mut rest = INDEX_HTML;
    while let Some(start) = rest.find("id=\"") {
        let after = &rest[start + 4..];
        let Some(end) = after.find('"') else { break };
        let id = &after[..end];
        assert!(seen.insert(id.to_string()), "duplicate element id {id}");
        rest = &after[end + 1..];
    }
    for expected in [
        "panel-version",
        "panel-update",
        "properties-save",
        "startup-save",
        "account-create-password",
        "account-new-password",
    ] {
        assert!(seen.contains(expected), "missing element id {expected}");
    }
    assert!(
        PANEL_JS.contains("password: $('account-create-password').value,")
            && PANEL_JS.contains("const next = $('account-new-password').value;"),
        "the account create and own password forms must use their own password fields"
    );
}

#[test]
fn static_bundle_explains_a_lost_panel_connection() {
    for marker in [
        "try {\n      response = await fetch(path, init);",
        "Cannot reach the Crafthost panel. Check that the panel is still running, then try again.",
        "error.status = 0;",
        "id=\"connection-notice\"",
        "function setConnectionNotice(lost)",
        "Cannot reach the Crafthost panel right now. Trying again… Your servers keep running.",
        "Connected to the Crafthost panel again.",
        "Connection interrupted. Trying to reconnect…",
        ":not(#connection-notice)",
        ".connection-notice { margin: 8px 18px 0; overflow-wrap: anywhere; }",
        ".connection-notice { margin: 8px 12px 0; }",
    ] {
        assert!(
            PANEL_JS.contains(marker) || INDEX_HTML.contains(marker) || PANEL_CSS.contains(marker),
            "panel bundle missing {marker}"
        );
    }
    assert!(
        !PANEL_JS.contains("const response = await fetch(path, init);"),
        "a failed fetch must be turned into a clear panel connection message"
    );
    assert!(
        PANEL_JS.contains("if (error.status === 0) {\n        // Keep the input and last status during a short network drop."),
        "a short console network drop must keep the console usable"
    );
}

#[test]
fn static_bundle_shows_server_and_node_load_errors_inline() {
    assert!(INDEX_HTML.contains("id=\"servers-error\""));
    for marker in [
        "setFieldError('servers-error', error.message);",
        "if (error.status !== 403) setNodeError(error.message);",
    ] {
        assert!(PANEL_JS.contains(marker), "JS missing {marker}");
    }
    assert!(
        !PANEL_JS.contains("if (error.status !== 403) showNotice(error.message, true);"),
        "node load errors must show inside the Nodes section"
    );
}

#[test]
fn static_bundle_shows_server_load_errors_when_no_server_is_open() {
    for marker in [
        "noServer.textContent = `Servers could not be loaded: ${error.message}`;",
        "noServer.classList.remove('muted');",
        "noServer.classList.add('error');",
        "noServer.classList.remove('error');",
    ] {
        assert!(PANEL_JS.contains(marker), "JS missing {marker}");
    }
}

#[test]
#[ignore = "starts a real local Minecraft server over the HTTPS web panel"]
fn live_real_server_round_trip_through_the_web_panel() {
    let root = Scratch::new("live-real-panel");
    let server_dir = root.path().join("server");
    fs::create_dir_all(&server_dir).unwrap();
    let _ = fs::remove_dir_all(server_dir.join("world"));

    let versions = crate::minecraft::fetch_versions().expect("version manifest");
    let entry = versions
        .iter()
        .find(|version| version.id == "1.21.4")
        .or_else(|| versions.iter().find(|version| version.kind == "release"))
        .cloned()
        .expect("a Minecraft release version");
    crate::minecraft::download_server(&server_dir, &entry, &mut |_, _| {}).expect("server jar");
    crate::minecraft::accept_eula(&server_dir).unwrap();
    let java = crate::minecraft::detect_java()
        .into_iter()
        .find(|java| java.major() == Some(21))
        .map(|java| java.path)
        .unwrap_or_else(|| {
            crate::minecraft::install_java(21, &mut |_, _| {})
                .expect("install Java 21")
                .to_string_lossy()
                .into_owned()
        });
    let port = {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.local_addr().unwrap().port()
    };
    let mut props = crate::minecraft::Properties::load(&server_dir);
    props.set("server-ip", "127.0.0.1");
    props.set("server-port", port.to_string());
    props.set("level-name", "world");
    props.set("level-type", "flat");
    props.set("view-distance", "4");
    props.set("simulation-distance", "4");
    props.set("max-players", "5");
    props.set("motd", "Live panel test");
    props.set_bool("online-mode", false);
    props.set_bool("white-list", false);
    props.set_bool("enable-rcon", false);
    props.set_bool("enable-query", false);
    props.save(&server_dir).unwrap();

    let mut data = test_data(&server_dir);
    data.config.servers[0].software = "Vanilla".to_string();
    data.config.servers[0].version = entry.id.clone();
    data.config.servers[0].jar = "server.jar".to_string();
    data.config.servers[0].memory_min_mb = 1024;
    data.config.servers[0].memory_max_mb = 2048;
    data.config.servers[0].java_path = java;
    let store = Arc::new(MemoryPanelStore::new(data));
    let local = Arc::new(crate::node::LocalNode::new(
        &egui::Context::default(),
        crate::node::NodeIdentity::local_default(),
        root.path().join("state"),
    ));
    let web = Arc::new(PanelWeb::new(
        store.clone(),
        Arc::new(LocalNodes::new(local)),
    ));
    let tls_dir = root.path().join("tls");
    fs::create_dir_all(&tls_dir).unwrap();
    let identity =
        crate::node::TlsIdentity::load_or_create(&tls_dir, "panel", "crafthost-panel").unwrap();
    let tls_config = crate::node::server_config(&identity).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let server = super::PanelServer::start_on(listener, tls_config, web, addr, true).unwrap();
    server
        .wait_ready(std::time::Duration::from_secs(3))
        .unwrap();
    let endpoint =
        crate::node::tls::validate_endpoint(&server.url(), &identity.fingerprint).unwrap();
    let send = |method: &str, path: &str, body: &str, cookie: Option<&str>, csrf: Option<&str>| {
        let mut headers = Vec::new();
        if let Some(cookie) = cookie {
            headers.push(("Cookie", cookie));
        }
        if let Some(csrf) = csrf {
            headers.push(("X-CSRF-Token", csrf));
        }
        crate::node::tls::request_http(&endpoint, method, path, &headers, body.as_bytes()).unwrap()
    };
    let json_of = |response: &crate::node::wire::HttpResponse| -> Value {
        serde_json::from_slice(&response.body).unwrap_or_else(|_| {
            panic!(
                "expected JSON, got {}: {}",
                response.status,
                String::from_utf8_lossy(&response.body)
            )
        })
    };
    let login = send(
        "POST",
        "/api/login",
        &json!({ "username": "owner", "password": "secret-pass" }).to_string(),
        None,
        None,
    );
    assert_eq!(login.status, 200);
    let csrf = json_of(&login)["csrf_token"].as_str().unwrap().to_string();
    let cookie = login
        .header("Set-Cookie")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let console_text = |cookie: &str| -> String {
        let response = send(
            "GET",
            "/api/servers/s1/console?after=0",
            "",
            Some(cookie),
            None,
        );
        let value = json_of(&response);
        value["lines"]
            .as_array()
            .map(|lines| {
                lines
                    .iter()
                    .filter_map(|line| line["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default()
    };
    let wait_status = |cookie: &str, wanted: &str, seconds: u64| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
        loop {
            let listed = send("GET", "/api/servers", "", Some(cookie), None);
            let value = json_of(&listed);
            let current = value["servers"][0]["status"]
                .as_str()
                .unwrap_or("")
                .to_string();
            if current == wanted {
                return;
            }
            if std::time::Instant::now() >= deadline {
                panic!("server never reached {wanted}: {value}");
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    };
    let wait_console = |cookie: &str, needle: &str, seconds: u64| -> String {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
        loop {
            let text = console_text(cookie);
            if text.to_lowercase().contains(&needle.to_lowercase()) {
                return text;
            }
            if std::time::Instant::now() >= deadline {
                panic!("console never contained {needle:?}:\n{text}");
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    };
    let post = |path: &str, body: Value, cookie: &str| {
        send("POST", path, &body.to_string(), Some(cookie), Some(&csrf))
    };
    let port_open = || {
        std::net::TcpStream::connect_timeout(
            &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
            std::time::Duration::from_millis(300),
        )
        .is_ok()
    };

    let started = post("/api/servers/s1/start", json!({}), &cookie);
    assert_eq!(
        started.status,
        200,
        "{}",
        String::from_utf8_lossy(&started.body)
    );
    wait_status(&cookie, "running", 240);
    assert!(port_open(), "server port should accept connections");

    let command = post(
        "/api/servers/s1/command",
        json!({ "command": "list" }),
        &cookie,
    );
    assert_eq!(command.status, 200);
    wait_console(&cookie, "players online", 15);

    // Offline-mode whitelist edit while the server is running: the panel writes
    // the offline UUID and sends "whitelist reload", and the live server must
    // actually list the new player.
    let added = post(
        "/api/servers/s1/players",
        json!({ "list": "whitelist", "action": "add", "name": "Alex" }),
        &cookie,
    );
    assert_eq!(
        added.status,
        200,
        "{}",
        String::from_utf8_lossy(&added.body)
    );
    assert_eq!(json_of(&added)["whitelist"][0]["name"], "Alex");
    let listed = post(
        "/api/servers/s1/command",
        json!({ "command": "whitelist list" }),
        &cookie,
    );
    assert_eq!(listed.status, 200);
    wait_console(&cookie, "Alex", 15);
    let removed = post(
        "/api/servers/s1/players",
        json!({ "list": "whitelist", "action": "remove", "name": "Alex" }),
        &cookie,
    );
    assert_eq!(
        removed.status,
        200,
        "{}",
        String::from_utf8_lossy(&removed.body)
    );
    assert!(json_of(&removed)["whitelist"]
        .as_array()
        .unwrap()
        .is_empty());

    // Settings save while running must write server.properties and turn the
    // live whitelist on at the same time.
    let saved = post(
        "/api/servers/s1/properties",
        json!({ "motd": "Live panel edited", "max_players": 10, "white_list": true }),
        &cookie,
    );
    assert_eq!(
        saved.status,
        200,
        "{}",
        String::from_utf8_lossy(&saved.body)
    );
    let saved = json_of(&saved);
    assert_eq!(saved["motd"], "Live panel edited");
    assert_eq!(saved["max_players"], 10);
    assert_eq!(saved["white_list"], true);
    wait_console(&cookie, "turned on", 15);
    let properties = send("GET", "/api/servers/s1/properties", "", Some(&cookie), None);
    assert_eq!(properties.status, 200);
    let properties = json_of(&properties);
    assert_eq!(properties["motd"], "Live panel edited");
    assert_eq!(properties["max_players"], 10);
    assert_eq!(properties["white_list"], true);

    let backup = post("/api/servers/s1/backups", json!({}), &cookie);
    assert_eq!(
        backup.status,
        200,
        "{}",
        String::from_utf8_lossy(&backup.body)
    );
    let backup_name = json_of(&backup)["name"].as_str().unwrap().to_string();
    let backups = send("GET", "/api/servers/s1/backups", "", Some(&cookie), None);
    assert!(
        json_of(&backups)["backups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == backup_name),
        "created backup should be listed"
    );

    let done_before = console_text(&cookie).matches("Done (").count();
    let restarted = post("/api/servers/s1/restart", json!({}), &cookie);
    assert_eq!(
        restarted.status,
        200,
        "{}",
        String::from_utf8_lossy(&restarted.body)
    );
    wait_status(&cookie, "running", 240);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(240);
    loop {
        if console_text(&cookie).matches("Done (").count() > done_before {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!("restarted server did not log a new readiness line");
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    let command = post(
        "/api/servers/s1/command",
        json!({ "command": "list" }),
        &cookie,
    );
    assert_eq!(command.status, 200);
    wait_console(&cookie, "players online", 15);

    let stopped = post("/api/servers/s1/stop", json!({}), &cookie);
    assert_eq!(
        stopped.status,
        200,
        "{}",
        String::from_utf8_lossy(&stopped.body)
    );
    wait_status(&cookie, "stopped", 120);
    assert!(!port_open(), "server port should be closed after stop");
    let properties = send("GET", "/api/servers/s1/properties", "", Some(&cookie), None);
    assert_eq!(properties.status, 200);
    let properties = json_of(&properties);
    assert_eq!(
        properties["motd"], "Live panel edited",
        "a shutdown rewrite must not lose the saved settings"
    );
    assert_eq!(properties["max_players"], 10);
    assert_eq!(properties["white_list"], true);

    let level_dat = server_dir.join("world").join("level.dat");
    fs::write(&level_dat, b"corrupted-level").unwrap();
    let restored = post(
        "/api/servers/s1/backups/restore",
        json!({ "name": backup_name }),
        &cookie,
    );
    assert_eq!(
        restored.status,
        200,
        "{}",
        String::from_utf8_lossy(&restored.body)
    );
    let restored_level = fs::read(&level_dat).unwrap();
    assert!(
        restored_level.starts_with(&[31, 139]),
        "restoring the backup must bring a gzip-compressed level.dat back"
    );
    assert_ne!(restored_level, b"corrupted-level");

    let started = post("/api/servers/s1/start", json!({}), &cookie);
    assert_eq!(
        started.status,
        200,
        "{}",
        String::from_utf8_lossy(&started.body)
    );
    wait_status(&cookie, "running", 240);
    let killed = post("/api/servers/s1/kill", json!({}), &cookie);
    assert_eq!(
        killed.status,
        200,
        "{}",
        String::from_utf8_lossy(&killed.body)
    );
    wait_status(&cookie, "stopped", 60);
    assert!(!port_open(), "server port should be closed after kill");
    drop(server);
}

fn level_dat_with_version(name: &str, version: &str) -> Vec<u8> {
    let mut nbt = vec![10, 0, 0];
    nbt.extend([10, 0, 4]);
    nbt.extend(b"Data");
    nbt.extend([8, 0, 9]);
    nbt.extend(b"LevelName");
    let bytes = name.as_bytes();
    nbt.extend((bytes.len() as u16).to_be_bytes());
    nbt.extend(bytes);
    nbt.extend([10, 0, 7]);
    nbt.extend(b"Version");
    nbt.extend([8, 0, 4]);
    nbt.extend(b"Name");
    let bytes = version.as_bytes();
    nbt.extend((bytes.len() as u16).to_be_bytes());
    nbt.extend(bytes);
    nbt.push(0);
    nbt.push(0);
    nbt.push(0);
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&nbt).unwrap();
    encoder.finish().unwrap()
}

fn set_server_software(fx: &Fixture, software: &str) {
    fx.store
        .update(&mut |data| {
            data.config.find_mut("s1").unwrap().software = software.to_string();
            Ok(())
        })
        .unwrap();
}

fn set_node_status(fx: &Fixture, status: Status) {
    *fx.node
        .status
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = status;
}

#[test]
fn web_switch_options_and_warnings_follow_desktop_rules() {
    let fx = fixture("switch-options");
    let owner = login_at(&fx.web, "owner", 1);
    let viewer = login_at(&fx.web, "viewer", 1);

    let response = fx.web.handle_at(
        &get(
            "/api/servers/s1/switch?software=Fabric&version=1.20.1",
            &owner,
        ),
        1,
    );
    assert_eq!(response.status, 200, "{}", response.body_text());
    let body = response.json_value().unwrap();
    let targets: Vec<&str> = body["targets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    for target in ["Vanilla", "Paper", "Fabric", "Quilt", "Forge", "NeoForge"] {
        assert!(targets.contains(&target), "switch targets miss {target}");
    }
    assert_eq!(body["versions"].as_array().unwrap().len(), 3);
    assert_eq!(body["can_switch"], true);
    assert!(body["reason"].is_null());
    assert_eq!(body["source_supported"], true);
    assert!(body["source_warning"].is_null());
    assert_eq!(body["requires_loader_replacement"], false);
    assert_eq!(body["requires_downgrade"], false);
    assert!(body["downgrade_warning"].is_null());

    let viewer_response = fx.web.handle_at(&get("/api/servers/s1/switch", &viewer), 1);
    assert_eq!(viewer_response.status, 403);
    let post_viewer = fx.web.handle_at(
        &post(
            "/api/servers/s1/switch",
            &viewer,
            json!({ "software": "Fabric", "version": "1.20.1" }),
        ),
        1,
    );
    assert_eq!(post_viewer.status, 403);

    set_node_status(&fx, Status::Running);
    let running = fx
        .web
        .handle_at(&get("/api/servers/s1/switch", &owner), 1)
        .json_value()
        .unwrap();
    assert_eq!(running["can_switch"], false);
    assert!(running["reason"]
        .as_str()
        .unwrap()
        .contains("Stop the server"));
    set_node_status(&fx, Status::Stopped);

    set_server_software(&fx, "BungeeCord");
    let source = fx
        .web
        .handle_at(&get("/api/servers/s1/switch", &owner), 1)
        .json_value()
        .unwrap();
    assert_eq!(source["source_supported"], false);
    assert_eq!(source["requires_loader_replacement"], true);
    let warning = source["source_warning"].as_str().unwrap();
    assert!(warning.contains("not Vanilla or Paper"));
    assert!(warning.contains("loader jar will be replaced"));

    set_server_software(&fx, "Paper");
    fs::write(
        fx.server_dir.join("world").join("level.dat"),
        level_dat_with_version("world", "1.21.5"),
    )
    .unwrap();
    let downgrade = fx
        .web
        .handle_at(
            &get(
                "/api/servers/s1/switch?software=Paper&version=1.21.4",
                &owner,
            ),
            1,
        )
        .json_value()
        .unwrap();
    assert_eq!(downgrade["world_version"], "1.21.5");
    assert_eq!(downgrade["requires_downgrade"], true);
    assert!(downgrade["downgrade_warning"]
        .as_str()
        .unwrap()
        .contains("older server cannot read newer chunks"));
}

#[test]
fn web_switch_saves_backup_report_records_config_and_audit() {
    let fx = fixture("switch-success");
    let owner = login_at(&fx.web, "owner", 1);

    let response = fx.web.handle_at(
        &post(
            "/api/servers/s1/switch",
            &owner,
            json!({ "software": "Fabric", "version": "1.20.1" }),
        ),
        1_000,
    );
    assert_eq!(response.status, 200, "{}", response.body_text());
    let body = response.json_value().unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["software"], "Fabric");
    assert_eq!(body["version"], "1.20.1");
    let report = &body["report"];
    assert_eq!(report["summary"]["changed"], 1);
    assert_eq!(report["summary"]["kept"], 1);
    assert_eq!(report["summary"]["disabled"], 1);
    assert_eq!(report["summary"]["skipped"], 1);
    let content = report["content"].as_array().unwrap();
    assert_eq!(content.len(), 4);
    assert_eq!(content[0]["action"], "changed");
    assert_eq!(content[1]["action"], "kept");
    assert_eq!(content[2]["action"], "disabled");
    assert_eq!(content[3]["action"], "skipped");
    assert!(content[0]["reason"].as_str().unwrap().contains("Modrinth"));
    assert!(content[2]["reason"]
        .as_str()
        .unwrap()
        .contains("No Fabric build"));
    assert!(content[3]["reason"]
        .as_str()
        .unwrap()
        .contains("download failed"));
    let backup = report["backup"].as_str().unwrap();
    assert!(backup.contains("pre-migration-web.zip"));
    assert!(Path::new(backup).is_file(), "safety backup must exist");
    assert_eq!(report["loader_build"], "0.20.1");

    let data = fx.store.load().unwrap();
    let saved = data.config.find("s1").unwrap();
    assert_eq!(saved.software, "Fabric");
    assert_eq!(saved.version, "1.20.1");
    assert_eq!(saved.jar, "fabric-server-launch.jar");
    assert_eq!(saved.launch_args, "");

    let report_path = crate::migration::report_path(fx.root.path(), "s1");
    let stored = crate::migration::load_report(&report_path).expect("report must be saved");
    assert_eq!(stored.target_version, "1.20.1");
    assert_eq!(stored.content.len(), 4);
    let records = crate::content_install::load_records(&crate::content_install::metadata_path(
        fx.root.path(),
        "s1",
    ));
    assert!(records
        .iter()
        .any(|record| record.file_name == "ExamplePlugin-fabric.jar"));

    let requests = fx.node.migrated_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].software, crate::migration::Software::Fabric);
    assert_eq!(requests[0].target_version.id, "1.20.1");
    assert_eq!(requests[0].source_version, "1.21.4");
    assert_eq!(requests[0].java, None);
    assert!(audit_actions(&fx.web)
        .iter()
        .any(|action| action == audit::action::CONFIG_CHANGE));
    let audit_text = fx
        .store
        .load()
        .unwrap()
        .audit
        .into_iter()
        .find(|entry| entry.action == audit::action::CONFIG_CHANGE)
        .expect("switch must write a config audit entry")
        .detail;
    assert!(
        audit_text.contains("Switched from Paper 1.21.4 to Fabric 1.20.1"),
        "{audit_text}"
    );
    assert!(audit_text.contains("pre-migration-web.zip"));

    let csrf_missing = fx.web.handle_at(
        &HttpRequest::new("POST", "/api/servers/s1/switch")
            .with_header("cookie", &owner.cookie)
            .with_remote_ip(IpAddr::V4(Ipv4Addr::LOCALHOST))
            .with_json(&json!({ "software": "Paper", "version": "1.21.4" })),
        1_001,
    );
    assert_eq!(csrf_missing.status, 403);
    // The same software and version is allowed: it re-runs the switch path
    // (used for one-click Paper build updates) with a safety backup.
    let same_target = fx.web.handle_at(
        &post(
            "/api/servers/s1/switch",
            &owner,
            json!({ "software": "Fabric", "version": "1.20.1" }),
        ),
        1_002,
    );
    assert_eq!(same_target.status, 200, "{}", same_target.body_text());
    set_node_status(&fx, Status::Running);
    let running = fx.web.handle_at(
        &post(
            "/api/servers/s1/switch",
            &owner,
            json!({ "software": "Paper", "version": "1.21.4" }),
        ),
        1_003,
    );
    assert_eq!(running.status, 409);
    set_node_status(&fx, Status::Stopped);
    fx.store
        .update(&mut |data| {
            data.config.find_mut("s1").unwrap().pro_mode = true;
            Ok(())
        })
        .unwrap();
    let pro_mode = fx.web.handle_at(
        &post(
            "/api/servers/s1/switch",
            &owner,
            json!({ "software": "Paper", "version": "1.21.4" }),
        ),
        1_004,
    );
    assert_eq!(pro_mode.status, 409);
    assert_eq!(fx.node.migrated_requests().len(), 2);
}

#[test]
fn web_switch_requires_loader_and_downgrade_confirmations_and_java() {
    let fx = fixture("switch-guards");
    let owner = login_at(&fx.web, "owner", 1);
    set_server_software(&fx, "BungeeCord");

    let missing_ack = fx.web.handle_at(
        &post(
            "/api/servers/s1/switch",
            &owner,
            json!({ "software": "Paper", "version": "1.21.4" }),
        ),
        1,
    );
    assert_eq!(missing_ack.status, 400);
    assert!(missing_ack.body_text().contains("loader replacement"));
    let accepted = fx.web.handle_at(
        &post(
            "/api/servers/s1/switch",
            &owner,
            json!({
                "software": "Paper",
                "version": "1.21.4",
                "accept_loader_replacement": true
            }),
        ),
        2,
    );
    assert_eq!(accepted.status, 200, "{}", accepted.body_text());

    fs::write(
        fx.server_dir.join("world").join("level.dat"),
        level_dat_with_version("world", "1.21.5"),
    )
    .unwrap();
    let missing_downgrade = fx.web.handle_at(
        &post(
            "/api/servers/s1/switch",
            &owner,
            json!({ "software": "Vanilla", "version": "1.21.4" }),
        ),
        3,
    );
    assert_eq!(missing_downgrade.status, 400);
    assert!(missing_downgrade
        .body_text()
        .contains("Confirm the downgrade warning"));
    let accepted = fx.web.handle_at(
        &post(
            "/api/servers/s1/switch",
            &owner,
            json!({
                "software": "Vanilla",
                "version": "1.21.4",
                "accept_downgrade": true
            }),
        ),
        4,
    );
    assert_eq!(accepted.status, 200, "{}", accepted.body_text());
    let data = fx.store.load().unwrap();
    let saved = data.config.find("s1").unwrap();
    assert_eq!(saved.software, "Vanilla");
    assert_eq!(saved.jar, "server.jar");

    fx.node.set_no_java(true);
    let no_java = fx.web.handle_at(
        &post(
            "/api/servers/s1/switch",
            &owner,
            json!({
                "software": "Quilt",
                "version": "1.21.4",
                "accept_downgrade": true
            }),
        ),
        5,
    );
    assert_eq!(no_java.status, 409);
    assert!(no_java.body_text().contains("needs Java"));
    fx.node.set_no_java(false);
    let quilt = fx.web.handle_at(
        &post(
            "/api/servers/s1/switch",
            &owner,
            json!({
                "software": "Quilt",
                "version": "1.21.4",
                "accept_downgrade": true
            }),
        ),
        51,
    );
    assert_eq!(quilt.status, 200, "{}", quilt.body_text());
    let requests = fx.node.migrated_requests();
    assert_eq!(requests.last().unwrap().java.as_deref(), Some("java"));
    assert_eq!(
        fx.store.load().unwrap().config.find("s1").unwrap().software,
        "Quilt"
    );
    let unknown_version = fx.web.handle_at(
        &post(
            "/api/servers/s1/switch",
            &owner,
            json!({ "software": "Fabric", "version": "9.9.9" }),
        ),
        6,
    );
    assert_eq!(unknown_version.status, 400);
    let unknown_software = fx.web.handle_at(
        &post(
            "/api/servers/s1/switch",
            &owner,
            json!({ "software": "BungeeCord", "version": "1.21.4" }),
        ),
        7,
    );
    assert_eq!(unknown_software.status, 400);
    let put = fx.web.handle_at(
        &HttpRequest::new("PUT", "/api/servers/s1/switch")
            .with_header("cookie", &owner.cookie)
            .with_header("x-csrf-token", &owner.csrf),
        8,
    );
    assert_eq!(put.status, 405);
}

#[test]
fn web_console_shows_crash_card_and_clears_when_running() {
    let fx = fixture("console-crash");
    let owner = login_at(&fx.web, "owner", 1);
    fs::create_dir_all(fx.server_dir.join("crash-reports")).unwrap();
    fs::write(
        fx.server_dir
            .join("crash-reports")
            .join("crash-2026-12-23_12.00.00-server.txt"),
        "java.lang.OutOfMemoryError: Java heap space",
    )
    .unwrap();
    let console = fx.web.handle_at(&get("/api/servers/s1/console", &owner), 1);
    assert_eq!(console.status, 200, "{}", console.body_text());
    let body = console.json_value().unwrap();
    assert_eq!(body["crash"]["title"], "The server ran out of memory.");
    assert!(body["crash"]["what_happened"]
        .as_str()
        .unwrap()
        .contains("did not have enough memory"));
    assert!(!body["crash"]["what_to_do"].as_str().unwrap().is_empty());

    set_node_status(&fx, Status::Running);
    let running = fx
        .web
        .handle_at(&get("/api/servers/s1/console", &owner), 1)
        .json_value()
        .unwrap();
    assert!(running["crash"].is_null());
}

#[test]
fn web_create_supports_all_six_software_targets() {
    let fx = fixture("create-six");
    let owner = login_at(&fx.web, "owner", 1);
    fx.store
        .update(&mut |data| {
            data.config.servers[0].memory_max_mb = 1024;
            data.config.servers[0].memory_min_mb = 512;
            Ok(())
        })
        .unwrap();
    let targets = ["Vanilla", "Paper", "Fabric", "Quilt", "Forge", "NeoForge"];
    for (index, software) in targets.iter().enumerate() {
        let folder = fx
            .root
            .path()
            .join(format!("create-{}", software.to_lowercase()));
        let response = fx.web.handle_at(
            &post(
                "/api/servers",
                &owner,
                json!({
                    "name": format!("{software} Server"),
                    "software": software,
                    "version": "1.21.4",
                    "port": 25610 + index as u16,
                    "memory_mb": 1024,
                    "folder": folder.to_string_lossy()
                }),
            ),
            10 + index as i64,
        );
        assert_eq!(response.status, 200, "{software}: {}", response.body_text());
        let body = response.json_value().unwrap();
        assert_eq!(body["software"], *software);
        let expected_jar = if matches!(*software, "Vanilla" | "Paper") {
            "server.jar".to_string()
        } else {
            format!("{}-launch.jar", software.to_lowercase())
        };
        assert_eq!(body["dir"], folder.to_string_lossy().as_ref());
        let data = fx.store.load().unwrap();
        let saved = data
            .config
            .servers
            .iter()
            .find(|server| server.name == format!("{software} Server"))
            .unwrap();
        assert_eq!(saved.software, *software);
        assert_eq!(saved.version, "1.21.4");
        assert_eq!(saved.jar, expected_jar);
        let expected_args = if matches!(*software, "Forge" | "NeoForge") {
            "libraries/args.txt"
        } else {
            ""
        };
        assert_eq!(saved.launch_args, expected_args, "{software} launch args");
        assert!(folder.is_dir());
    }
    assert_eq!(fx.node.provisioned_requests().len(), targets.len());
    assert_eq!(
        fx.store.load().unwrap().config.servers.len(),
        targets.len() + 1
    );
}

#[test]
fn static_bundle_has_switch_crash_card_and_six_create_targets() {
    for software in ["Fabric", "Quilt", "Forge", "NeoForge"] {
        assert!(
            INDEX_HTML.contains(&format!("<option value=\"{software}\">{software}</option>")),
            "create dialog misses {software}"
        );
    }
    assert!(INDEX_HTML.contains("data-tab=\"switch\""));
    assert!(INDEX_HTML.contains("id=\"switch-panel\""));
    assert!(INDEX_HTML.contains("id=\"switch-software\""));
    assert!(INDEX_HTML.contains("id=\"switch-version\""));
    assert!(INDEX_HTML.contains("id=\"switch-loader-ack\""));
    assert!(INDEX_HTML.contains("id=\"switch-downgrade-ack\""));
    assert!(INDEX_HTML.contains("id=\"switch-report\""));
    assert!(INDEX_HTML.contains("id=\"console-crash\""));
    assert!(INDEX_HTML.contains("<h4>What happened</h4>"));
    assert!(INDEX_HTML.contains("<h4>What to do</h4>"));
    assert!(PANEL_JS.contains("/switch"));
    assert!(PANEL_JS.contains("accept_loader_replacement"));
    assert!(PANEL_JS.contains("accept_downgrade"));
    assert!(PANEL_JS.contains("renderConsoleCrash"));
    assert!(PANEL_JS.contains("renderSwitchReport"));
    assert!(PANEL_JS.contains("reload_loader"));
    assert!(PANEL_CSS.contains(".console-crash"));
    assert!(PANEL_CSS.contains(".switch-report"));
}

fn external_get(path: &str, cookie: Option<&str>) -> HttpRequest {
    let mut request = HttpRequest::new("GET", path)
        .with_header("host", "192.168.1.10:8443")
        .with_remote_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)));
    if let Some(cookie) = cookie {
        request = request.with_header("cookie", cookie);
    }
    request
}

#[test]
fn external_access_requires_a_hashed_token_and_sessions_show_who_is_signed_in() {
    let fx = fixture("web-external-access");
    let now = crate::schedule::unix_now();
    let owner = login_at(&fx.web, "owner", now);
    let viewer = login_at(&fx.web, "viewer", now + 1);

    // Without a token an external phone or tunnel gets the gate page or 403.
    let gate = fx.web.handle_at(&external_get("/", None), now + 2);
    assert_eq!(gate.status, 403);
    assert!(gate.body_text().contains("access token"));
    assert!(gate.body_text().contains("action=\"/access\""));
    assert!(gate.body_text().contains("href=\"/access.css\""));
    assert!(
        !gate.body_text().contains("<style"),
        "the gate must use the external stylesheet allowed by CSP"
    );
    assert_eq!(gate.header("Referrer-Policy"), Some("same-origin"));
    let gate_css = fx
        .web
        .handle_at(&external_get("/access.css", None), now + 2);
    assert_eq!(gate_css.status, 200, "{}", gate_css.body_text());
    assert_eq!(gate_css.content_type, "text/css; charset=utf-8");
    assert!(
        gate_css.body_text().contains(".brand-mark"),
        "{}",
        gate_css.body_text()
    );
    let gate_css_post = fx.web.handle_at(
        &HttpRequest::new("POST", "/access.css")
            .with_header("host", "192.168.1.10:8443")
            .with_remote_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)))
            .with_header("content-type", "application/x-www-form-urlencoded")
            .with_body("token=x"),
        now + 2,
    );
    assert_eq!(gate_css_post.status, 405);
    let api_denied = fx
        .web
        .handle_at(&external_get("/api/servers", None), now + 2);
    assert_eq!(api_denied.status, 403);
    assert!(api_denied.body_text().contains("access token"));

    // Only owners can create tokens, and only the hash is stored.
    let viewer_create = fx.web.handle_at(
        &post(
            "/api/access/token",
            &viewer,
            json!({ "label": "Nope", "expires_at": null }),
        ),
        now + 3,
    );
    assert_eq!(viewer_create.status, 403, "{}", viewer_create.body_text());
    let empty_label = fx.web.handle_at(
        &post(
            "/api/access/token",
            &owner,
            json!({ "label": "  ", "expires_at": null }),
        ),
        now + 3,
    );
    assert_eq!(empty_label.status, 400, "{}", empty_label.body_text());
    let created = fx.web.handle_at(
        &post(
            "/api/access/token",
            &owner,
            json!({ "label": "Phone at home", "expires_at": null }),
        ),
        now + 4,
    );
    assert_eq!(created.status, 201, "{}", created.body_text());
    let created_body = created.json_value().unwrap();
    let raw = created_body["raw"].as_str().unwrap().to_string();
    assert!(raw.starts_with("cpa_"), "{raw}");
    let token_id = created_body["token"]["id"].as_str().unwrap().to_string();
    let snapshot = fx.store.snapshot();
    assert_eq!(snapshot.access_tokens.len(), 1);
    assert_ne!(snapshot.access_tokens[0].token_hash, raw);
    assert_eq!(snapshot.access_tokens[0].token_hash, hash_token(&raw));
    assert_eq!(snapshot.access_tokens[0].label, "Phone at home");

    // A valid token header opens the gate for API clients; the session is
    // still required for the panel itself.
    let api_no_session = fx.web.handle_at(
        &external_get("/api/servers", None).with_header("x-crafthost-access-token", &raw),
        now + 5,
    );
    assert_eq!(api_no_session.status, 401, "{}", api_no_session.body_text());
    let external_servers = fx.web.handle_at(
        &external_get("/api/servers", Some(&owner.cookie))
            .with_header("x-crafthost-access-token", &raw),
        now + 6,
    );
    assert_eq!(
        external_servers.status,
        200,
        "{}",
        external_servers.body_text()
    );

    // The browser exchanges the token once for an HttpOnly, Secure cookie.
    let exchange = fx.web.handle_at(
        &HttpRequest::new("POST", "/access")
            .with_header("host", "192.168.1.10:8443")
            .with_remote_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)))
            .with_header("content-type", "application/x-www-form-urlencoded")
            .with_body(format!("token={raw}&next=%2Fschedule")),
        now + 7,
    );
    assert_eq!(exchange.status, 303, "{}", exchange.body_text());
    assert_eq!(exchange.header("Location"), Some("/schedule"));
    let set_cookie = exchange.header("Set-Cookie").unwrap();
    assert!(set_cookie.starts_with(&format!("crafthost_access={raw};")));
    for flag in ["HttpOnly", "Secure", "SameSite=Strict", "Path=/"] {
        assert!(set_cookie.contains(flag), "{flag} missing in {set_cookie}");
    }
    let access_cookie = set_cookie.split(';').next().unwrap();
    // Browsers send Origin: null for the form because the gate never sends a
    // referrer. A same-origin fetch keeps Sec-Fetch-Site, so it must pass.
    let null_origin = fx.web.handle_at(
        &HttpRequest::new("POST", "/access")
            .with_header("host", "192.168.1.10:8443")
            .with_remote_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)))
            .with_header("origin", "null")
            .with_header("sec-fetch-site", "same-origin")
            .with_header("content-type", "application/x-www-form-urlencoded")
            .with_body(format!("token={raw}&next=%2F")),
        now + 7,
    );
    assert_eq!(null_origin.status, 303, "{}", null_origin.body_text());
    assert!(null_origin.header("Set-Cookie").is_some());
    let null_cross_site = fx.web.handle_at(
        &HttpRequest::new("POST", "/access")
            .with_header("host", "192.168.1.10:8443")
            .with_remote_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)))
            .with_header("origin", "null")
            .with_header("sec-fetch-site", "cross-site")
            .with_header("content-type", "application/x-www-form-urlencoded")
            .with_body(format!("token={raw}&next=%2F")),
        now + 7,
    );
    assert_eq!(
        null_cross_site.status,
        403,
        "{}",
        null_cross_site.body_text()
    );
    let combined = format!("{}; {access_cookie}", owner.cookie);
    let app = fx
        .web
        .handle_at(&external_get("/", Some(&combined)), now + 8);
    assert_eq!(app.status, 200, "{}", app.body_text());
    assert!(app.body_text().contains("Crafthost Panel"));
    let session_after = fx
        .web
        .handle_at(&external_get("/api/session", Some(&combined)), now + 9);
    assert_eq!(session_after.status, 200, "{}", session_after.body_text());
    assert_eq!(
        session_after.json_value().unwrap()["user"]["username"],
        "owner"
    );

    // Wrong and expired tokens are rejected.
    let wrong = fx.web.handle_at(
        &HttpRequest::new("POST", "/access")
            .with_header("host", "192.168.1.10:8443")
            .with_remote_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)))
            .with_header("content-type", "application/x-www-form-urlencoded")
            .with_body("token=cpa_wrong&next=%2F"),
        now + 10,
    );
    assert_eq!(wrong.status, 403);
    assert!(wrong.header("Set-Cookie").is_none());
    let expiring = fx.web.handle_at(
        &post(
            "/api/access/token",
            &owner,
            json!({ "label": "Short tunnel", "expires_at": now + 20 }),
        ),
        now + 11,
    );
    assert_eq!(expiring.status, 201, "{}", expiring.body_text());
    let short_raw = expiring.json_value().unwrap()["raw"]
        .as_str()
        .unwrap()
        .to_string();
    let expired_use = fx.web.handle_at(
        &external_get("/api/servers", Some(&owner.cookie))
            .with_header("x-crafthost-access-token", &short_raw),
        now + 40,
    );
    assert_eq!(expired_use.status, 403, "{}", expired_use.body_text());

    // The signed-in sessions list shows every account to an owner, only the
    // own session to the viewer, and lets the owner end the viewer session.
    let listed = fx.web.handle_at(&get("/api/sessions", &owner), now + 12);
    assert_eq!(listed.status, 200, "{}", listed.body_text());
    let sessions = listed.json_value().unwrap()["sessions"]
        .as_array()
        .unwrap()
        .clone();
    let owner_session = sessions
        .iter()
        .find(|session| session["username"] == "owner")
        .unwrap();
    let viewer_session = sessions
        .iter()
        .find(|session| session["username"] == "viewer")
        .unwrap();
    assert_eq!(owner_session["current"], true);
    assert_eq!(viewer_session["current"], false);
    assert_eq!(owner_session["ip"], "127.0.0.1");
    assert_eq!(owner_session["via"], "Password sign-in");
    assert!(!owner_session["id"].as_str().unwrap().is_empty());
    let viewer_list = fx
        .web
        .handle_at(&get("/api/sessions", &viewer), now + 12)
        .json_value()
        .unwrap();
    assert_eq!(viewer_list["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(viewer_list["sessions"][0]["username"], "viewer");
    let viewer_revoke_owner = fx.web.handle_at(
        &post(
            "/api/sessions/revoke",
            &viewer,
            json!({ "id": owner_session["id"] }),
        ),
        now + 13,
    );
    assert_eq!(
        viewer_revoke_owner.status,
        403,
        "{}",
        viewer_revoke_owner.body_text()
    );
    let revoke = fx.web.handle_at(
        &post(
            "/api/sessions/revoke",
            &owner,
            json!({ "id": viewer_session["id"] }),
        ),
        now + 14,
    );
    assert_eq!(revoke.status, 200, "{}", revoke.body_text());
    assert_eq!(
        fx.web
            .handle_at(&get("/api/servers", &viewer), now + 15)
            .status,
        401
    );

    // Revoking the token closes the gate again for a phone that still has the
    // old cookie.
    let revoke_token = fx.web.handle_at(
        &post("/api/access/revoke", &owner, json!({ "id": token_id })),
        now + 16,
    );
    assert_eq!(revoke_token.status, 200, "{}", revoke_token.body_text());
    let after_revoke = fx
        .web
        .handle_at(&external_get("/", Some(&combined)), now + 17);
    assert_eq!(after_revoke.status, 403);
    assert!(fx
        .store
        .snapshot()
        .access_tokens
        .iter()
        .all(|token| token.id != token_id));
    let actions = audit_actions(&fx.web);
    for action in [
        crate::audit::action::ACCESS_TOKEN_CREATE,
        crate::audit::action::ACCESS_TOKEN_REVOKE,
        crate::audit::action::SESSION_REVOKE,
    ] {
        assert!(actions.contains(&action.to_string()), "{action}");
    }
}

#[test]
fn world_zip_downloads_a_clean_snapshot_while_running_and_cleans_up() {
    let fx = fixture("web-world-download");
    let now = crate::schedule::unix_now();
    let owner = login_at(&fx.web, "owner", now);
    let viewer = login_at(&fx.web, "viewer", now + 1);
    let started = fx
        .web
        .handle_at(&post("/api/servers/s1/start", &owner, json!({})), now + 2);
    assert_eq!(started.status, 200, "{}", started.body_text());

    let denied = fx.web.handle_at(
        &post("/api/servers/s1/world-download", &viewer, json!({})),
        now + 3,
    );
    assert_eq!(denied.status, 403, "{}", denied.body_text());
    let prepared = fx.web.handle_at(
        &post("/api/servers/s1/world-download", &owner, json!({})),
        now + 4,
    );
    assert_eq!(prepared.status, 200, "{}", prepared.body_text());
    let prepared = prepared.json_value().unwrap();
    let name = prepared["name"].as_str().unwrap().to_string();
    assert!(name.starts_with("world-download-"), "{name}");
    assert_eq!(prepared["running"], true);
    assert!(prepared["size"].as_u64().unwrap() > 0);
    let commands = fx.node.commands();
    for expected in ["save-off", "save-all flush", "save-on"] {
        assert!(
            commands.iter().any(|command| command == expected),
            "{expected} missing in {commands:?}"
        );
    }
    assert_eq!(fx.node.status_value(), Status::Running);

    let mut bytes = Vec::new();
    let mut offset = 0u64;
    for _ in 0..100 {
        let chunk = fx.web.handle_at(
            &get(
                &format!("/api/servers/s1/world-download?name={name}&offset={offset}"),
                &owner,
            ),
            now + 5,
        );
        assert_eq!(chunk.status, 200, "{}", chunk.body_text());
        let chunk = chunk.json_value().unwrap();
        let data = base64::engine::general_purpose::STANDARD
            .decode(chunk["data"].as_str().unwrap())
            .unwrap();
        bytes.extend_from_slice(&data);
        offset = chunk["offset"].as_u64().unwrap() + data.len() as u64;
        if chunk["eof"] == true || data.is_empty() {
            break;
        }
    }
    assert!(bytes.starts_with(b"PK"), "download was not a ZIP");
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let mut names = Vec::new();
    for index in 0..archive.len() {
        names.push(archive.by_index(index).unwrap().name().to_string());
    }
    assert!(
        names.iter().any(|entry| entry == "world/level.dat"),
        "{names:?}"
    );

    // Temporary downloads stay out of the normal backup list.
    let listed = fx
        .web
        .handle_at(&get("/api/servers/s1/backups", &owner), now + 6)
        .json_value()
        .unwrap();
    assert!(listed["backups"]
        .as_array()
        .unwrap()
        .iter()
        .all(|backup| !backup["name"]
            .as_str()
            .unwrap()
            .starts_with("world-download-")));
    let finished = fx.web.handle_at(
        &post(
            "/api/servers/s1/world-download/finish",
            &owner,
            json!({ "name": name }),
        ),
        now + 7,
    );
    assert_eq!(finished.status, 200, "{}", finished.body_text());
    assert!(!fx.server_dir.join("backups").join(&name).exists());
    let actions = audit_actions(&fx.web);
    assert!(actions.contains(&crate::audit::action::WORLD_DOWNLOAD.to_string()));
}

#[test]
fn web_panel_runs_due_scheduled_backup_and_prunes_by_retention() {
    let fx = fixture("web-scheduled-backup");
    let now = crate::schedule::unix_now();
    let owner = login_at(&fx.web, "owner", now);
    let started = fx
        .web
        .handle_at(&post("/api/servers/s1/start", &owner, json!({})), now + 1);
    assert_eq!(started.status, 200, "{}", started.body_text());
    let context = crate::backup::ArchiveContext {
        server_id: "s1".to_string(),
        server_name: "Survival".to_string(),
        minecraft_version: "1.21.4".to_string(),
        loader: "Paper".to_string(),
    };
    let manual = crate::backup::create(
        &fx.server_dir,
        &context,
        "world",
        false,
        crate::backup::Reason::Manual,
    )
    .unwrap();
    let manual_name = manual
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let old_one = crate::backup::create(
        &fx.server_dir,
        &context,
        "world",
        false,
        crate::backup::Reason::Scheduled,
    )
    .unwrap();
    let old_two = crate::backup::create(
        &fx.server_dir,
        &context,
        "world",
        false,
        crate::backup::Reason::Scheduled,
    )
    .unwrap();

    let mut schedule = fx
        .web
        .handle_at(&get("/api/servers/s1/schedules", &owner), now + 2)
        .json_value()
        .unwrap();
    schedule["backup"]["interval_minutes"] = json!(360);
    schedule["backup"]["daily"] = Value::Null;
    schedule["backup"]["retention"] = json!(1);
    schedule["backup"]["retention_days"] = json!(0);
    schedule["restart"]["mode"] = json!("off");
    schedule["commands"] = json!([]);
    let saved = fx.web.handle_at(
        &post("/api/servers/s1/schedules", &owner, schedule),
        now + 3,
    );
    assert_eq!(saved.status, 200, "{}", saved.body_text());
    let saved = saved.json_value().unwrap();
    assert_eq!(saved["backup"]["interval_minutes"], 360);
    assert_eq!(saved["backup"]["retention"], 1);
    assert_eq!(saved["backup"]["next_run"], Value::Null);

    // The first tick arms the timer while the server is running; the due tick
    // creates one automatic backup and applies retention.
    assert_eq!(fx.web.service().run_due_backups(now + 4).unwrap(), 0);
    let armed = fx
        .web
        .handle_at(&get("/api/servers/s1/schedules", &owner), now + 5)
        .json_value()
        .unwrap();
    let due = armed["backup"]["next_run"].as_i64().unwrap();
    assert_eq!(due, now + 4 + 360 * 60);
    assert_eq!(fx.web.service().run_due_backups(due).unwrap(), 1);

    let backups = fx
        .web
        .handle_at(&get("/api/servers/s1/backups", &owner), now + 6)
        .json_value()
        .unwrap();
    let backups = backups["backups"].as_array().unwrap();
    let names: Vec<String> = backups
        .iter()
        .map(|backup| backup["name"].as_str().unwrap().to_string())
        .collect();
    assert!(
        names.iter().any(|name| name == &manual_name),
        "manual backup must stay: {names:?}"
    );
    assert!(
        !names
            .iter()
            .any(|name| name == &old_one.path.file_name().unwrap().to_string_lossy()),
        "old scheduled backup was not pruned: {names:?}"
    );
    assert!(
        !names
            .iter()
            .any(|name| name == &old_two.path.file_name().unwrap().to_string_lossy()),
        "second old scheduled backup was not pruned: {names:?}"
    );
    let scheduled: Vec<&Value> = backups
        .iter()
        .filter(|backup| backup["reason"] == "Scheduled")
        .collect();
    assert_eq!(scheduled.len(), 1, "{names:?}");

    let after = fx
        .web
        .handle_at(&get("/api/servers/s1/schedules", &owner), now + 7)
        .json_value()
        .unwrap();
    assert_eq!(after["backup"]["last_run"]["outcome"], "success");
    assert_eq!(after["backup"]["next_run"], due + 360 * 60);
    let detail = after["backup"]["last_run"]["detail"].as_str().unwrap();
    assert!(detail.contains("Automatic backup saved"), "{detail}");
    assert!(detail.contains("removed 2 old backups"), "{detail}");
    let actions = audit_actions(&fx.web);
    assert!(actions.contains(&crate::audit::action::BACKUP_CREATE.to_string()));
    assert!(actions.contains(&crate::audit::action::BACKUP_RETENTION.to_string()));
}

#[test]
fn web_tasks_crud_permissions_and_manual_runs_are_audited() {
    let fx = fixture("tasks-manual");
    let owner = login_at(&fx.web, "owner", 1_000);
    let viewer = login_at(&fx.web, "viewer", 1_000);

    let initial = fx
        .web
        .handle_at(&get("/api/servers/s1/tasks", &owner), 1_001);
    assert_eq!(initial.status, 200, "{}", initial.body_text());
    let initial = initial.json_value().unwrap();
    assert_eq!(initial["can_control"], true);
    assert_eq!(initial["running"], false);
    assert_eq!(initial["max_tasks"], 20);
    assert_eq!(initial["tasks"], json!([]));
    assert_eq!(initial["recent_runs"], json!([]));

    let viewer_view = fx
        .web
        .handle_at(&get("/api/servers/s1/tasks", &viewer), 1_001)
        .json_value()
        .unwrap();
    assert_eq!(viewer_view["can_control"], false);
    let denied = fx.web.handle_at(
        &post(
            "/api/servers/s1/tasks",
            &viewer,
            json!({ "tasks": [{
                "kind": "command",
                "command": "say nope",
                "schedule": {"every_minutes": {"minutes": 10}},
                "enabled": true
            }] }),
        ),
        1_002,
    );
    assert_eq!(denied.status, 403);

    for bad in [
        json!({ "tasks": [{
            "kind": "command",
            "command": "   ",
            "schedule": {"every_minutes": {"minutes": 10}},
            "enabled": true
        }] }),
        json!({ "tasks": [{
            "kind": "backup",
            "command": "",
            "schedule": {"every_minutes": {"minutes": 0}},
            "enabled": true
        }] }),
        json!({ "tasks": [{
            "kind": "restart",
            "command": "",
            "schedule": {"daily": {"hour": 24, "minute": 0}},
            "enabled": true
        }] }),
    ] {
        let response = fx
            .web
            .handle_at(&post("/api/servers/s1/tasks", &owner, bad), 1_003);
        assert_eq!(response.status, 400, "{}", response.body_text());
    }

    let created = fx.web.handle_at(
        &post(
            "/api/servers/s1/tasks",
            &owner,
            json!({ "tasks": [
                {"kind": "command", "command": "  say task-hello  ", "schedule": {"every_minutes": {"minutes": 15}}, "enabled": true},
                {"kind": "restart", "command": "ignored", "schedule": {"daily": {"hour": 4, "minute": 30}}, "enabled": true},
                {"kind": "backup", "command": "", "schedule": {"every_minutes": {"minutes": 60}}, "enabled": true},
                {"kind": "command", "command": "say off", "schedule": {"every_minutes": {"minutes": 5}}, "enabled": false}
            ] }),
        ),
        1_004,
    );
    assert_eq!(created.status, 200, "{}", created.body_text());
    let created = created.json_value().unwrap();
    let tasks = created["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 4);
    let ids: Vec<u64> = tasks
        .iter()
        .map(|task| task["id"].as_u64().unwrap())
        .collect();
    assert!(ids.iter().all(|id| *id > 0));
    let mut unique = ids.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), 4, "new tasks get unique ids");
    assert_eq!(tasks[0]["command"], "say task-hello");
    assert_eq!(tasks[1]["command"], "");
    assert!(tasks.iter().all(|task| task["next_run"].is_null()));
    let command_id = ids[0];
    let backup_id = ids[2];
    let restart_id = ids[1];

    let stopped = fx.web.handle_at(
        &post(
            "/api/servers/s1/tasks/run",
            &owner,
            json!({ "task_id": command_id }),
        ),
        1_005,
    );
    assert_eq!(stopped.status, 409, "{}", stopped.body_text());
    assert!(
        fx.node.commands().is_empty(),
        "a stopped server gets no command"
    );
    assert!(!audit_actions(&fx.web).contains(&crate::audit::action::TASK_RUN.to_string()));

    set_node_status(&fx, Status::Running);
    let ran = fx.web.handle_at(
        &post(
            "/api/servers/s1/tasks/run",
            &owner,
            json!({ "task_id": command_id }),
        ),
        1_006,
    );
    assert_eq!(ran.status, 200, "{}", ran.body_text());
    let ran = ran.json_value().unwrap();
    assert_eq!(ran["ok"], true);
    assert_eq!(ran["run"]["outcome"], "success");
    assert_eq!(ran["run"]["manual"], true);
    assert_eq!(ran["run"]["task_id"], command_id);
    assert_eq!(ran["run"]["label"], "Command: say task-hello");
    assert!(ran["run"]["detail"]
        .as_str()
        .unwrap()
        .contains("Command sent: say task-hello"));
    assert_eq!(fx.node.commands(), vec!["say task-hello".to_string()]);

    let backup_run = fx.web.handle_at(
        &post(
            "/api/servers/s1/tasks/run",
            &owner,
            json!({ "task_id": backup_id }),
        ),
        1_007,
    );
    assert_eq!(backup_run.status, 200, "{}", backup_run.body_text());
    let backup_run = backup_run.json_value().unwrap();
    assert_eq!(backup_run["run"]["outcome"], "success");
    assert_eq!(backup_run["run"]["label"], "Backup");
    assert!(backup_run["run"]["manual"].as_bool().unwrap());

    let starts_before = fx.node.start_count();
    let restart_run = fx.web.handle_at(
        &post(
            "/api/servers/s1/tasks/run",
            &owner,
            json!({ "task_id": restart_id }),
        ),
        1_008,
    );
    assert_eq!(restart_run.status, 200, "{}", restart_run.body_text());
    let restart_run = restart_run.json_value().unwrap();
    assert_eq!(restart_run["run"]["outcome"], "success");
    assert_eq!(restart_run["run"]["label"], "Restart server");
    assert!(restart_run["run"]["detail"]
        .as_str()
        .unwrap()
        .contains("Restart requested"));
    assert_eq!(fx.node.status_value(), Status::Running);
    assert!(
        fx.node.start_count() > starts_before,
        "restart starts the server again"
    );

    let data = fx.web.store().load().unwrap();
    let task_entries: Vec<_> = data
        .audit
        .iter()
        .filter(|entry| entry.action == crate::audit::action::TASK_RUN)
        .collect();
    assert_eq!(task_entries.len(), 3, "one audit entry per manual run");
    assert!(task_entries.iter().all(|entry| entry.actor == "owner"));
    assert!(task_entries.iter().all(|entry| entry.actor_id == "u-owner"));
    assert!(task_entries
        .iter()
        .all(|entry| entry.detail.contains("(manual)")));
    assert!(task_entries
        .iter()
        .any(|entry| entry.detail.contains("Restart server (manual): Succeeded")));
    assert!(task_entries.iter().any(|entry| entry
        .detail
        .contains("Command: say task-hello (manual): Succeeded")));

    let after = fx
        .web
        .handle_at(&get("/api/servers/s1/tasks", &owner), 1_009)
        .json_value()
        .unwrap();
    let runs = after["recent_runs"].as_array().unwrap();
    assert_eq!(runs.len(), 3);
    assert!(runs.iter().all(|run| run["manual"] == true));
    assert!(runs.iter().all(|run| run["outcome"] == "success"));
    assert_eq!(after["tasks"][0]["last_run"]["outcome"], "success");

    // Editing keeps ids and the recent-runs list; deleting removes the task
    // but scheduled history stays in the results list.
    let mut edited = after.clone();
    edited["tasks"][0]["command"] = json!("say task-changed");
    edited["tasks"].as_array_mut().unwrap().pop();
    let saved = fx
        .web
        .handle_at(&post("/api/servers/s1/tasks", &owner, edited), 1_010);
    assert_eq!(saved.status, 200, "{}", saved.body_text());
    let saved = saved.json_value().unwrap();
    assert_eq!(saved["tasks"].as_array().unwrap().len(), 3);
    assert_eq!(saved["tasks"][0]["id"], command_id);
    assert_eq!(saved["tasks"][0]["command"], "say task-changed");
    assert_eq!(saved["recent_runs"].as_array().unwrap().len(), 3);

    let cleared = fx.web.handle_at(
        &post("/api/servers/s1/tasks", &owner, json!({ "tasks": [] })),
        1_011,
    );
    assert_eq!(cleared.status, 200, "{}", cleared.body_text());
    let cleared = cleared.json_value().unwrap();
    assert_eq!(cleared["tasks"], json!([]));
    assert_eq!(cleared["recent_runs"].as_array().unwrap().len(), 3);
}

#[test]
fn web_task_worker_runs_due_command_restart_and_backup_with_audit_and_results() {
    let fx = fixture("tasks-worker");
    let owner = login_at(&fx.web, "owner", 1_000);
    set_node_status(&fx, Status::Running);
    let now = 5_000_000;

    let created = fx.web.handle_at(
        &post(
            "/api/servers/s1/tasks",
            &owner,
            json!({ "tasks": [
                {"kind": "command", "command": "say worker-hello", "schedule": {"every_minutes": {"minutes": 5}}, "enabled": true},
                {"kind": "restart", "command": "", "schedule": {"every_minutes": {"minutes": 20}}, "enabled": true},
                {"kind": "backup", "command": "", "schedule": {"every_minutes": {"minutes": 30}}, "enabled": true},
                {"kind": "command", "command": "say never", "schedule": {"every_minutes": {"minutes": 1}}, "enabled": false}
            ] }),
        ),
        1_001,
    );
    assert_eq!(created.status, 200, "{}", created.body_text());

    // The first tick only arms the timers while the server is running.
    assert_eq!(fx.web.service().run_due_tasks(now).unwrap(), 0);
    let armed = fx
        .web
        .handle_at(&get("/api/servers/s1/tasks", &owner), 1_002)
        .json_value()
        .unwrap();
    assert_eq!(armed["tasks"][0]["next_run"], json!(now + 300));
    assert_eq!(armed["tasks"][1]["next_run"], json!(now + 1_200));
    assert_eq!(armed["tasks"][2]["next_run"], json!(now + 1_800));
    assert_eq!(
        armed["tasks"][3]["next_run"],
        Value::Null,
        "disabled stays unarmed"
    );
    assert_eq!(armed["recent_runs"], json!([]));

    assert_eq!(fx.web.service().run_due_tasks(now + 300).unwrap(), 1);
    assert_eq!(fx.web.service().run_due_tasks(now + 600).unwrap(), 1);
    assert_eq!(fx.web.service().run_due_tasks(now + 900).unwrap(), 1);
    let starts_before_restart = fx.node.start_count();
    assert_eq!(fx.web.service().run_due_tasks(now + 1_200).unwrap(), 2);
    assert!(
        fx.node.start_count() > starts_before_restart,
        "due restart relaunches"
    );
    assert_eq!(fx.node.status_value(), Status::Running);
    assert_eq!(fx.web.service().run_due_tasks(now + 1_500).unwrap(), 1);
    assert_eq!(fx.web.service().run_due_tasks(now + 1_800).unwrap(), 2);

    let commands = fx.node.commands();
    let worker_commands = commands
        .iter()
        .filter(|command| command.as_str() == "say worker-hello")
        .count();
    assert_eq!(worker_commands, 6, "six command task runs: {commands:?}");
    assert!(!commands.iter().any(|command| command == "say never"));

    let after = fx
        .web
        .handle_at(&get("/api/servers/s1/tasks", &owner), 1_003)
        .json_value()
        .unwrap();
    assert_eq!(after["tasks"][0]["next_run"], json!(now + 2_100));
    assert_eq!(after["tasks"][1]["next_run"], json!(now + 2_400));
    assert_eq!(after["tasks"][2]["next_run"], json!(now + 3_600));
    assert_eq!(after["tasks"][3]["next_run"], Value::Null);
    assert_eq!(after["tasks"][0]["last_run"]["outcome"], "success");
    assert_eq!(after["tasks"][1]["last_run"]["outcome"], "success");
    assert_eq!(after["tasks"][2]["last_run"]["outcome"], "success");
    assert!(after["tasks"][3]["last_run"].is_null());
    let runs = after["recent_runs"].as_array().unwrap();
    assert_eq!(runs.len(), 8, "short result list keeps recent runs");
    assert!(runs.iter().all(|run| run["manual"] == false));
    assert!(runs.iter().all(|run| run["outcome"] == "success"));
    assert!(runs
        .iter()
        .any(|run| run["label"] == "Command: say worker-hello"));
    assert!(runs.iter().any(|run| run["label"] == "Restart server"));
    assert!(runs.iter().any(|run| run["label"] == "Backup"));
    let last = runs.last().unwrap();
    assert_eq!(last["label"], "Backup");
    assert!(last["detail"]
        .as_str()
        .unwrap()
        .contains("Automatic backup saved"));

    let data = fx.web.store().load().unwrap();
    let task_entries: Vec<_> = data
        .audit
        .iter()
        .filter(|entry| entry.action == crate::audit::action::TASK_RUN)
        .collect();
    assert_eq!(task_entries.len(), 8, "one audit entry per scheduled run");
    assert!(task_entries
        .iter()
        .all(|entry| entry.actor == "Scheduler" && entry.actor_id == "system"));
    assert!(task_entries
        .iter()
        .all(|entry| !entry.detail.contains("(manual)")));
    assert!(task_entries
        .iter()
        .all(|entry| entry.detail.contains(": Succeeded - ")));
    assert!(task_entries
        .iter()
        .any(|entry| entry.detail.starts_with("Restart server: Succeeded")));
    assert!(task_entries
        .iter()
        .any(|entry| entry.detail.starts_with("Backup: Succeeded")));
    assert!(task_entries.iter().any(|entry| entry
        .detail
        .starts_with("Command: say worker-hello: Succeeded")));

    let backups = fx
        .web
        .handle_at(&get("/api/servers/s1/backups", &owner), 1_004)
        .json_value()
        .unwrap();
    assert!(backups["backups"]
        .as_array()
        .unwrap()
        .iter()
        .any(|backup| backup["reason"] == "Scheduled"));
}

#[test]
fn static_bundle_has_console_history_player_actions_and_join_copy() {
    let fx = fixture("console-history-assets");
    let html = fx.web.handle(&HttpRequest::new("GET", "/")).body_text();
    for marker in [
        "id=\"console-clear\"",
        "id=\"console-copy\"",
        "id=\"console-history\"",
        "id=\"refused-joins-wrap\"",
        "id=\"refused-joins-rows\"",
        "Refused joins",
        "id=\"join-copy\"",
    ] {
        assert!(html.contains(marker), "HTML missing {marker}");
    }
    let css = fx
        .web
        .handle(&HttpRequest::new("GET", "/assets/panel.css"))
        .body_text();
    for marker in [".console-actions", ".player-head {", ".player-head-image"] {
        assert!(css.contains(marker), "CSS missing {marker}");
    }
    let js = fx
        .web
        .handle(&HttpRequest::new("GET", "/assets/panel.js"))
        .body_text();
    for marker in [
        "function clearConsole()",
        "function loadConsoleHistory(",
        "/console/history",
        "function playerHead(",
        "function renderRefusedJoins(",
        "whitelistRefusedPlayer",
        "join-copy",
    ] {
        assert!(js.contains(marker), "JS missing {marker}");
    }
}

#[test]
fn console_history_loads_latest_log_and_explains_a_missing_log() {
    let fx = fixture("console-history");
    let now = crate::schedule::unix_now();
    let owner = login_at(&fx.web, "owner", now);
    let viewer = login_at(&fx.web, "viewer", now);

    // Without logs/latest.log the endpoint says how to create it.
    let missing = fx
        .web
        .handle_at(&get("/api/servers/s1/console/history", &owner), now + 1);
    assert_eq!(missing.status, 404, "{}", missing.body_text());
    assert!(missing.body_text().contains("logs/latest.log"));

    fs::create_dir_all(fx.server_dir.join("logs")).unwrap();
    fs::write(
        fx.server_dir.join("logs").join("latest.log"),
        "[12:00:00] [Server thread/INFO]: Done (1.234s)!\n[12:00:01] [Server thread/INFO]: Stopping the server\n",
    )
    .unwrap();
    let loaded = fx
        .web
        .handle_at(&get("/api/servers/s1/console/history", &viewer), now + 2);
    assert_eq!(loaded.status, 200, "{}", loaded.body_text());
    let body = loaded.json_value().unwrap();
    let lines = body["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 2, "{}", loaded.body_text());
    assert!(lines[0]["text"]
        .as_str()
        .unwrap()
        .contains("Done (1.234s)!"));
    assert_eq!(lines[0]["kind"], "Info");
    assert!(body["note"].is_null());
}

#[test]
fn players_response_includes_refused_joins_for_viewers() {
    let fx = fixture("refused-joins");
    let now = crate::schedule::unix_now();
    let owner = login_at(&fx.web, "owner", now);
    let viewer = login_at(&fx.web, "viewer", now);
    let started = fx
        .web
        .handle_at(&post("/api/servers/s1/start", &owner, json!({})), now + 1);
    assert_eq!(started.status, 200, "{}", started.body_text());
    fx.node.set_refused(vec![crate::runtime::RefusedJoin {
        name: "Bob".to_string(),
        uuid: Some("22222222-2222-2222-2222-222222222222".to_string()),
        at: "12:00:00".to_string(),
        reason: "You are not white-listed on this server!".to_string(),
        attempts: 2,
        error: None,
    }]);
    let response = fx
        .web
        .handle_at(&get("/api/servers/s1/players", &viewer), now + 2);
    assert_eq!(response.status, 200, "{}", response.body_text());
    let body = response.json_value().unwrap();
    let refused = body["refused"].as_array().unwrap();
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0]["name"], "Bob");
    assert_eq!(refused[0]["attempts"], 2);
    assert_eq!(refused[0]["at"], "12:00:00");
    assert!(refused[0]["reason"]
        .as_str()
        .unwrap()
        .contains("not white-listed"));
}

#[test]
fn player_head_serves_a_cached_png_and_checks_name_and_access() {
    let fx = fixture("player-heads");
    let now = crate::schedule::unix_now();
    let viewer = login_at(&fx.web, "viewer", now);
    let owner = login_at(&fx.web, "owner", now);
    let outsider = login_at(&fx.web, "outsider", now);
    let head = fx.web.handle_at(
        &get("/api/servers/s1/players/head?name=Alex", &viewer),
        now + 1,
    );
    assert_eq!(head.status, 200, "{}", head.body_text());
    assert_eq!(head.content_type, "image/png");
    assert!(head.body.starts_with(b"\x89PNG\r\n\x1a\n"));
    // A second request is served from the cache and returns the same image.
    let again = fx.web.handle_at(
        &get("/api/servers/s1/players/head?name=alex", &owner),
        now + 2,
    );
    assert_eq!(again.status, 200);
    assert_eq!(again.body, head.body);
    let bad = fx.web.handle_at(
        &get("/api/servers/s1/players/head?name=not%20valid!", &owner),
        now + 3,
    );
    assert_eq!(bad.status, 400, "{}", bad.body_text());
    let denied = fx.web.handle_at(
        &get("/api/servers/s1/players/head?name=Alex", &outsider),
        now + 4,
    );
    assert_eq!(denied.status, 403, "{}", denied.body_text());
}

fn solid_png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        let pixels = vec![200u8; (width * height * 4) as usize];
        writer.write_image_data(&pixels).unwrap();
    }
    bytes
}

#[test]
fn static_bundle_has_install_file_motd_icon_and_pro_startup() {
    let fx = fixture("files-settings-assets");
    let html = fx.web.handle(&HttpRequest::new("GET", "/")).body_text();
    for marker in [
        "id=\"files-install-button\"",
        "id=\"files-install-form\"",
        "id=\"files-install-source\"",
        "id=\"motd-text\"",
        "id=\"motd-preview\"",
        "id=\"icon-file\"",
        "id=\"icon-save\"",
        "id=\"icon-remove\"",
        "id=\"startup-pro-mode\"",
        "id=\"startup-pro-launch\"",
        "id=\"startup-reset-launch\"",
        "id=\"startup-preview-wrap\"",
    ] {
        assert!(html.contains(marker), "HTML missing {marker}");
    }
    let css = fx
        .web
        .handle(&HttpRequest::new("GET", "/assets/panel.css"))
        .body_text();
    for marker in [
        ".identity-grid",
        ".server-list-preview",
        ".icon-preview",
        ".pro-preview",
        ".server-icon",
    ] {
        assert!(css.contains(marker), "CSS missing {marker}");
    }
    let js = fx
        .web
        .handle(&HttpRequest::new("GET", "/assets/panel.js"))
        .body_text();
    for marker in [
        "/files/install",
        "function loadIdentity(",
        "function pickIconDraft(",
        "function appendMinecraftText(",
        "props_hash",
        "pro_launch_override",
        "reset_launch",
        "/icon/remove",
    ] {
        assert!(js.contains(marker), "JS missing {marker}");
    }
}

#[test]
fn install_file_copies_from_node_path_and_asks_before_replacing() {
    let fx = fixture("install-file");
    let now = crate::schedule::unix_now();
    let owner = login_at(&fx.web, "owner", now);
    let viewer = login_at(&fx.web, "viewer", now);
    let source = fx.root.path().join("incoming.jar");
    fs::write(&source, b"plugin-jar").unwrap();
    let source_text = source.to_string_lossy().into_owned();
    let installed = fx.web.handle_at(
        &post(
            "/api/servers/s1/files/install",
            &owner,
            json!({ "source": source_text, "destination": "plugins" }),
        ),
        now + 1,
    );
    assert_eq!(installed.status, 200, "{}", installed.body_text());
    let body = installed.json_value().unwrap();
    assert_eq!(body["path"], "plugins/incoming.jar");
    assert_eq!(body["destination"], "plugins");
    assert_eq!(body["replaced"], false);
    assert_eq!(
        fs::read(fx.server_dir.join("plugins").join("incoming.jar")).unwrap(),
        b"plugin-jar"
    );

    let exists = fx.web.handle_at(
        &post(
            "/api/servers/s1/files/install",
            &owner,
            json!({ "source": source_text, "destination": "plugins" }),
        ),
        now + 2,
    );
    assert_eq!(exists.status, 409, "{}", exists.body_text());
    assert!(exists.body_text().contains("already exists"));
    let replaced = fx.web.handle_at(
        &post(
            "/api/servers/s1/files/install",
            &owner,
            json!({ "source": source_text, "destination": "plugins", "overwrite": true }),
        ),
        now + 3,
    );
    assert_eq!(replaced.status, 200, "{}", replaced.body_text());
    assert_eq!(replaced.json_value().unwrap()["replaced"], true);

    let denied = fx.web.handle_at(
        &post(
            "/api/servers/s1/files/install",
            &viewer,
            json!({ "source": source_text, "destination": "plugins" }),
        ),
        now + 4,
    );
    assert_eq!(denied.status, 403, "{}", denied.body_text());
    let bad_type = fx.root.path().join("notes.txt");
    fs::write(&bad_type, b"text").unwrap();
    let rejected = fx.web.handle_at(
        &post(
            "/api/servers/s1/files/install",
            &owner,
            json!({ "source": bad_type.to_string_lossy(), "destination": "plugins" }),
        ),
        now + 5,
    );
    assert_eq!(rejected.status, 400, "{}", rejected.body_text());
}

#[test]
fn motd_icon_and_pro_startup_settings_round_trip() {
    let fx = fixture("settings-round-trip");
    let now = crate::schedule::unix_now();
    let owner = login_at(&fx.web, "owner", now);
    let viewer = login_at(&fx.web, "viewer", now);

    // MOTD with two real lines and section colour codes.
    let initial = fx
        .web
        .handle_at(&get("/api/servers/s1/motd", &owner), now + 1);
    assert_eq!(initial.status, 200, "{}", initial.body_text());
    let body = initial.json_value().unwrap();
    assert_eq!(body["line_limit"], 59);
    let saved = fx.web.handle_at(
        &post(
            "/api/servers/s1/motd",
            &owner,
            json!({ "motd": "§6Hello\n§aWelcome" }),
        ),
        now + 2,
    );
    assert_eq!(saved.status, 200, "{}", saved.body_text());
    let saved_body = saved.json_value().unwrap();
    assert_eq!(saved_body["motd"], "§6Hello\n§aWelcome");
    assert_eq!(saved_body["line1_len"], 5);
    assert_eq!(saved_body["line2_len"], 7);
    let reloaded = fx
        .web
        .handle_at(&get("/api/servers/s1/motd", &owner), now + 3);
    assert_eq!(reloaded.json_value().unwrap()["motd"], "§6Hello\n§aWelcome");
    let denied = fx.web.handle_at(
        &post("/api/servers/s1/motd", &viewer, json!({ "motd": "Nope" })),
        now + 4,
    );
    assert_eq!(denied.status, 403, "{}", denied.body_text());

    // Server icon: missing, upload, serve and remove.
    let missing = fx
        .web
        .handle_at(&get("/api/servers/s1/icon", &owner), now + 5);
    assert_eq!(missing.status, 404, "{}", missing.body_text());
    let png = solid_png(64, 64);
    let encoded = base64::engine::general_purpose::STANDARD.encode(&png);
    let uploaded = fx.web.handle_at(
        &post("/api/servers/s1/icon", &owner, json!({ "data": encoded })),
        now + 6,
    );
    assert_eq!(uploaded.status, 200, "{}", uploaded.body_text());
    assert_eq!(uploaded.json_value().unwrap()["has_icon"], true);
    let served = fx
        .web
        .handle_at(&get("/api/servers/s1/icon", &viewer), now + 7);
    assert_eq!(served.status, 200, "{}", served.body_text());
    assert_eq!(served.content_type, "image/png");
    assert!(served.body.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(fx.server_dir.join("server-icon.png").is_file());
    let servers = fx
        .web
        .handle_at(&get("/api/servers", &owner), now + 8)
        .json_value()
        .unwrap();
    assert_eq!(servers["servers"][0]["has_icon"], true);
    let viewer_icon = fx.web.handle_at(
        &post("/api/servers/s1/icon", &viewer, json!({ "data": encoded })),
        now + 9,
    );
    assert_eq!(viewer_icon.status, 403, "{}", viewer_icon.body_text());
    let removed = fx.web.handle_at(
        &post("/api/servers/s1/icon/remove", &owner, json!({})),
        now + 10,
    );
    assert_eq!(removed.status, 200, "{}", removed.body_text());
    assert_eq!(removed.json_value().unwrap()["has_icon"], false);
    assert!(!fx.server_dir.join("server-icon.png").exists());

    // Pro mode with a custom launch and the reset button.
    let startup = fx
        .web
        .handle_at(&get("/api/servers/s1/startup", &owner), now + 11);
    assert_eq!(startup.status, 200, "{}", startup.body_text());
    let startup_body = startup.json_value().unwrap();
    assert_eq!(startup_body["pro_mode"], false);
    assert_eq!(startup_body["pro_launch_override"], "");
    let pro = fx.web.handle_at(
        &post(
            "/api/servers/s1/startup",
            &owner,
            json!({ "pro_mode": true, "pro_launch_override": "-Xmx2G -jar custom.jar --nogui" }),
        ),
        now + 12,
    );
    assert_eq!(pro.status, 200, "{}", pro.body_text());
    let pro_body = pro.json_value().unwrap();
    assert_eq!(pro_body["pro_mode"], true);
    assert_eq!(
        pro_body["pro_launch_override"],
        "-Xmx2G -jar custom.jar --nogui"
    );
    assert!(pro_body["command_preview"]
        .as_str()
        .unwrap()
        .contains("-Xmx2G"));
    let invalid = fx.web.handle_at(
        &post(
            "/api/servers/s1/startup",
            &owner,
            json!({ "pro_launch_override": "-jar a.jar\nrm -rf /" }),
        ),
        now + 13,
    );
    assert_eq!(invalid.status, 400, "{}", invalid.body_text());
    let reset = fx.web.handle_at(
        &post(
            "/api/servers/s1/startup",
            &owner,
            json!({ "reset_launch": true }),
        ),
        now + 14,
    );
    assert_eq!(reset.status, 200, "{}", reset.body_text());
    let reset_body = reset.json_value().unwrap();
    assert_eq!(reset_body["memory_min_mb"], 1024);
    assert_eq!(reset_body["memory_max_mb"], 4096);
    assert_eq!(reset_body["pro_launch_override"], "");
}

#[test]
fn files_editor_refuses_raw_server_properties_while_settings_copy_differs() {
    let fx = fixture("properties-protection");
    let now = crate::schedule::unix_now();
    let owner = login_at(&fx.web, "owner", now);
    let properties = fx
        .web
        .handle_at(&get("/api/servers/s1/properties", &owner), now + 1)
        .json_value()
        .unwrap();
    let held_hash = properties["raw_hash"].as_str().unwrap().to_string();
    assert_eq!(held_hash.len(), 64);

    // The file changes after Settings loaded it.
    let file = fx.server_dir.join("server.properties");
    let current = fs::read_to_string(&file).unwrap();
    let changed = format!("{current}level-seed=42\n");
    fs::write(&file, &changed).unwrap();

    let refused = fx.web.handle_at(
        &post(
            "/api/servers/s1/file",
            &owner,
            json!({ "path": "server.properties", "expected": changed, "text": "level-seed=7\n", "props_hash": held_hash }),
        ),
        now + 2,
    );
    assert_eq!(refused.status, 409, "{}", refused.body_text());
    assert!(refused
        .body_text()
        .contains("differs from the copy Settings"));
    assert_eq!(fs::read_to_string(&file).unwrap(), changed);

    let delete_refused = fx.web.handle_at(
        &post(
            "/api/servers/s1/files/delete",
            &owner,
            json!({ "path": "server.properties", "props_hash": held_hash }),
        ),
        now + 3,
    );
    assert_eq!(delete_refused.status, 409, "{}", delete_refused.body_text());
    assert!(file.is_file());

    // Reloading Settings gives a fresh hash and the save works again.
    let fresh = fx
        .web
        .handle_at(&get("/api/servers/s1/properties", &owner), now + 4)
        .json_value()
        .unwrap();
    let fresh_hash = fresh["raw_hash"].as_str().unwrap().to_string();
    assert_ne!(fresh_hash, held_hash);
    let saved = fx.web.handle_at(
        &post(
            "/api/servers/s1/file",
            &owner,
            json!({ "path": "server.properties", "expected": changed, "text": "level-seed=7\n", "props_hash": fresh_hash }),
        ),
        now + 5,
    );
    assert_eq!(saved.status, 200, "{}", saved.body_text());
    assert_eq!(fs::read_to_string(&file).unwrap(), "level-seed=7\n");
}

#[test]
fn static_bundle_has_library_cards_and_panel_overview_in_wide_layout() {
    let fx = fixture("library-dashboard-assets");
    let html = fx.web.handle(&HttpRequest::new("GET", "/")).body_text();
    for marker in [
        "data-library=\"closed\"",
        "id=\"library-button\"",
        ">All servers<",
        "id=\"dashboard-overview\"",
        "id=\"dashboard-summary\"",
        "id=\"dashboard-nodes-wrap\"",
        "id=\"dashboard-node-rows\"",
        "id=\"dashboard-note\"",
        "id=\"dashboard-error\"",
    ] {
        assert!(html.contains(marker), "HTML missing {marker}");
    }
    let css = fx
        .web
        .handle(&HttpRequest::new("GET", "/assets/panel.css"))
        .body_text();
    for marker in [
        "#app-view[data-library=\"open\"] .mobile-dashboard",
        "#app-view[data-library=\"open\"] #server-view",
        ".dashboard-overview",
        ".dashboard-summary",
        ".dashboard-peak",
        ".dashboard-node-table",
        ".dashboard-summary { grid-template-columns: 1fr 1fr; }",
        ".library-name:hover",
    ] {
        assert!(css.contains(marker), "CSS missing {marker}");
    }
    let js = fx
        .web
        .handle(&HttpRequest::new("GET", "/assets/panel.js"))
        .body_text();
    for marker in [
        "isNarrowLayout",
        "libraryVisible",
        "setLibraryOpen",
        "openLibrary",
        "closeLibrary",
        "openCreateServer",
        "dataset.library",
        "library-button",
        "/api/dashboard",
        "loadDashboard",
        "renderDashboard",
        "dashboard-summary",
        "dashboard-node-rows",
        "Peaks last until the panel restarts.",
        "Host load and peaks are visible to owners and admins.",
    ] {
        assert!(js.contains(marker), "JS missing {marker}");
    }
}

#[test]
fn dashboard_api_reports_server_counts_node_load_and_peaks() {
    let fx = fixture("dashboard-api");
    let owner = login_at(&fx.web, "owner", 6_300);
    let response = fx.web.handle_at(&get("/api/dashboard", &owner), 6_301);
    assert_eq!(response.status, 200, "{}", response.body_text());
    let body = response.json_value().unwrap();
    assert_eq!(body["can_view_host"], true);
    assert_eq!(body["servers_total"], 1);
    assert_eq!(body["servers_running"], 0);
    assert_eq!(body["servers_offline"], 0);
    assert_eq!(body["players_online"], 0);
    assert_eq!(body["nodes_total"], 1);
    assert_eq!(body["nodes_online"], 1);
    assert_eq!(body["cpu_percent"], 12.5);
    assert_eq!(body["cpu_peak_percent"], 12.5);
    assert_eq!(body["memory_used_bytes"], 2 * 1024 * 1024 * 1024u64);
    assert_eq!(body["memory_total_bytes"], 8 * 1024 * 1024 * 1024u64);
    assert_eq!(body["memory_peak_bytes"], 2 * 1024 * 1024 * 1024u64);
    assert_eq!(body["disk_free_bytes"], 100 * 1024 * 1024 * 1024u64);
    let nodes = body["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["local"], true);
    assert_eq!(nodes[0]["status"], "online");
    assert_eq!(nodes[0]["cpu_percent"], 12.5);
    assert_eq!(nodes[0]["cpu_peak_percent"], 12.5);
    assert_eq!(nodes[0]["servers_total"], 1);
    assert_eq!(nodes[0]["servers_running"], 0);

    // A normal user sees only the shared server counts and no host load,
    // because the Nodes page is limited to owners and admins.
    let viewer = login_at(&fx.web, "viewer", 6_302);
    let response = fx.web.handle_at(&get("/api/dashboard", &viewer), 6_303);
    assert_eq!(response.status, 200, "{}", response.body_text());
    let body = response.json_value().unwrap();
    assert_eq!(body["can_view_host"], false);
    assert_eq!(body["servers_total"], 1);
    assert_eq!(body["cpu_percent"], Value::Null);
    assert_eq!(body["cpu_peak_percent"], Value::Null);
    assert_eq!(body["memory_used_bytes"], Value::Null);
    assert_eq!(body["disk_free_bytes"], Value::Null);
    assert!(body["nodes"].as_array().unwrap().is_empty());

    // An account without a share gets no server count and no host load.
    let outsider = login_at(&fx.web, "outsider", 6_304);
    let response = fx.web.handle_at(&get("/api/dashboard", &outsider), 6_305);
    assert_eq!(response.status, 200, "{}", response.body_text());
    let body = response.json_value().unwrap();
    assert_eq!(body["servers_total"], 0);
    assert_eq!(body["can_view_host"], false);

    // The endpoint needs a signed-in session and only answers GET.
    let anonymous = fx.web.handle(&HttpRequest::new("GET", "/api/dashboard"));
    assert_eq!(anonymous.status, 401);
    let post_response = fx
        .web
        .handle_at(&post("/api/dashboard", &owner, json!({})), 6_306);
    assert_eq!(post_response.status, 405);
}

/// Panel fixture whose pairing gateway binds loopback with a free port, so a
/// test never needs the fixed pairing port or a LAN address.
fn pairing_fixture(name: &str) -> Fixture {
    crate::theme::set_theme_date_override(Some(
        chrono::NaiveDate::from_ymd_opt(2026, 3, 15).unwrap(),
    ));
    let root = Scratch::new(name);
    let server_dir = root.path().join("server");
    fs::create_dir_all(&server_dir).unwrap();
    let data = test_data(&server_dir);
    let store = Arc::new(MemoryPanelStore::new(data));
    let node = Arc::new(FakeNode::new());
    let web = PanelWeb::new(store.clone(), Arc::new(LocalNodes::new(node.clone())))
        .with_pairing_loopback()
        .with_switch_versions(test_versions())
        .with_data_dir(root.path().to_path_buf());
    Fixture {
        root,
        web: Arc::new(web),
        store,
        node,
        server_dir,
    }
}

#[test]
fn pairing_code_endpoints_show_expire_replace_and_stop_the_code() {
    let fx = pairing_fixture("web-node-pairing");
    let now = crate::schedule::unix_now();
    let owner = login_at(&fx.web, "owner", now);
    let viewer = login_at(&fx.web, "viewer", now + 1);

    let denied = fx
        .web
        .handle_at(&post("/api/nodes/pairing", &viewer, json!({})), now + 2);
    assert_eq!(denied.status, 403, "{}", denied.body_text());
    let denied_status = fx
        .web
        .handle_at(&get("/api/nodes/pairing", &viewer), now + 2);
    assert_eq!(denied_status.status, 403);
    let denied_stop = fx.web.handle_at(
        &post("/api/nodes/pairing/stop", &viewer, json!({})),
        now + 2,
    );
    assert_eq!(denied_stop.status, 403);

    let created = fx
        .web
        .handle_at(&post("/api/nodes/pairing", &owner, json!({})), now + 3);
    assert_eq!(created.status, 200, "{}", created.body_text());
    let created = created.json_value().unwrap();
    assert_eq!(created["has_code"], true);
    assert_eq!(created["state"], "active");
    let first_code = created["display_code"].as_str().unwrap().to_string();
    assert_eq!(first_code.len(), 9, "{first_code}");
    assert!(first_code.contains('-'), "{first_code}");
    assert!(created["remaining_secs"].as_i64().unwrap() > 0);
    assert!(created["remaining_secs"].as_i64().unwrap() <= crate::node::PAIRING_TTL_SECS);
    let stored = fs::read_to_string(fx.root.path().join(crate::node::PANEL_PAIRING_FILE)).unwrap();
    assert!(!stored.contains(&first_code), "raw code must not be stored");

    let active = fx
        .web
        .handle_at(&get("/api/nodes/pairing", &owner), now + 4)
        .json_value()
        .unwrap();
    assert_eq!(active["state"], "active");
    assert_eq!(active["display_code"], first_code.as_str());

    // A new code replaces the previous one at once.
    let second = fx
        .web
        .handle_at(&post("/api/nodes/pairing", &owner, json!({})), now + 5)
        .json_value()
        .unwrap();
    let second_code = second["display_code"].as_str().unwrap().to_string();
    assert_ne!(second_code, first_code);
    let codes = crate::node::PanelPairingCodes::load(fx.root.path()).unwrap();
    assert_eq!(
        codes.status(&first_code, now + 5),
        crate::node::PanelPairingStatus::Expired
    );
    assert!(matches!(
        codes.status(&second_code, now + 5),
        crate::node::PanelPairingStatus::Active { .. }
    ));

    // After the 10 minute lifetime the code shows as expired.
    let expired = fx
        .web
        .handle_at(&get("/api/nodes/pairing", &owner), now + 700)
        .json_value()
        .unwrap();
    assert_eq!(expired["state"], "expired");
    assert_eq!(expired["has_code"], true);
    assert_eq!(expired["remaining_secs"], 0);

    // Closing the pairing box stops the gateway and expires the unused code.
    let stopped = fx
        .web
        .handle_at(
            &post("/api/nodes/pairing/stop", &owner, json!({})),
            now + 701,
        )
        .json_value()
        .unwrap();
    assert_eq!(stopped["has_code"], false);
    assert_eq!(stopped["state"], "idle");
    let codes = crate::node::PanelPairingCodes::load(fx.root.path()).unwrap();
    assert_eq!(
        codes.status(&second_code, now + 701),
        crate::node::PanelPairingStatus::Expired
    );
    let actions = audit_actions(&fx.web);
    assert!(actions.contains(&audit::action::NODE_JOIN_TOKEN.to_string()));
}

#[test]
fn node_disable_enable_and_reconnect_work_over_http_with_rights_and_audit() {
    let fx = fixture("web-node-state");
    let now = crate::schedule::unix_now();
    let owner = login_at(&fx.web, "owner", now);
    let viewer = login_at(&fx.web, "viewer", now + 1);
    let payload = json!({
        "name": "Build box",
        "address": "https://build.test",
        "port": 38412,
        "token": "",
        "total_ram_mb": 4096,
        "total_disk_mb": 20000,
        "max_servers": 2
    });
    let created = fx
        .web
        .handle_at(&post("/api/nodes", &owner, payload), now + 2);
    assert_eq!(created.status, 201, "{}", created.body_text());
    let node_id = created.json_value().unwrap()["node_id"]
        .as_str()
        .unwrap()
        .to_string();

    let denied = fx.web.handle_at(
        &post("/api/nodes/disable", &viewer, json!({ "node_id": node_id })),
        now + 3,
    );
    assert_eq!(denied.status, 403);
    let denied_reconnect = fx.web.handle_at(
        &post(
            "/api/nodes/reconnect",
            &viewer,
            json!({ "node_id": node_id }),
        ),
        now + 3,
    );
    assert_eq!(denied_reconnect.status, 403);

    let disabled = fx.web.handle_at(
        &post("/api/nodes/disable", &owner, json!({ "node_id": node_id })),
        now + 4,
    );
    assert_eq!(disabled.status, 200, "{}", disabled.body_text());
    let disabled = disabled.json_value().unwrap();
    assert_eq!(disabled["status"], "disabled");
    assert_eq!(disabled["node_id"], node_id.as_str());
    assert!(disabled["message"].as_str().unwrap().contains("disabled"));
    let stored = fx
        .store
        .snapshot()
        .nodes
        .into_iter()
        .find(|record| record.id == node_id)
        .unwrap();
    assert!(stored.is_disabled());

    let listed = fx
        .web
        .handle_at(&get("/api/nodes", &owner), now + 5)
        .json_value()
        .unwrap();
    let node = listed["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["id"] == node_id.as_str())
        .unwrap()
        .clone();
    assert_eq!(node["status"], "disabled");

    let reconnect_blocked = fx.web.handle_at(
        &post(
            "/api/nodes/reconnect",
            &owner,
            json!({ "node_id": node_id }),
        ),
        now + 6,
    );
    assert_eq!(reconnect_blocked.status, 400);
    assert!(
        reconnect_blocked
            .body_text()
            .contains("Enable it before reconnecting"),
        "{}",
        reconnect_blocked.body_text()
    );
    let again = fx.web.handle_at(
        &post("/api/nodes/disable", &owner, json!({ "node_id": node_id })),
        now + 6,
    );
    assert_eq!(again.status, 400);
    assert!(again.body_text().contains("already disabled"));

    let enabled = fx.web.handle_at(
        &post("/api/nodes/enable", &owner, json!({ "node_id": node_id })),
        now + 7,
    );
    assert_eq!(enabled.status, 200, "{}", enabled.body_text());
    let enabled = enabled.json_value().unwrap();
    assert_eq!(enabled["status"], "offline");
    assert!(enabled["message"].as_str().unwrap().contains("enabled"));
    let stored = fx
        .store
        .snapshot()
        .nodes
        .into_iter()
        .find(|record| record.id == node_id)
        .unwrap();
    assert!(!stored.is_disabled());
    let enabled_again = fx.web.handle_at(
        &post("/api/nodes/enable", &owner, json!({ "node_id": node_id })),
        now + 7,
    );
    assert_eq!(enabled_again.status, 400);
    assert!(enabled_again.body_text().contains("not disabled"));

    // The test node directory has no remote agent, so Reconnect reports the
    // node as unreachable instead of waiting for the health thread.
    let reconnect = fx.web.handle_at(
        &post(
            "/api/nodes/reconnect",
            &owner,
            json!({ "node_id": node_id }),
        ),
        now + 8,
    );
    assert_eq!(reconnect.status, 200, "{}", reconnect.body_text());
    let reconnect = reconnect.json_value().unwrap();
    assert_eq!(reconnect["ok"], false);
    assert!(reconnect["message"]
        .as_str()
        .unwrap()
        .contains("Not reachable"));
    let local = fx.web.handle_at(
        &post(
            "/api/nodes/reconnect",
            &owner,
            json!({ "node_id": "local" }),
        ),
        now + 8,
    );
    assert_eq!(local.status, 400);
    assert!(local.body_text().contains("always reachable"));
    let local_disable = fx.web.handle_at(
        &post("/api/nodes/disable", &owner, json!({ "node_id": "local" })),
        now + 8,
    );
    assert_eq!(local_disable.status, 400);
    assert!(local_disable
        .body_text()
        .contains("local node cannot be disabled"));

    let actions = audit_actions(&fx.web);
    assert!(actions.contains(&audit::action::NODE_DISABLE.to_string()));
    assert!(actions.contains(&audit::action::NODE_ENABLE.to_string()));
    assert!(actions.contains(&audit::action::NODE_TEST.to_string()));
}

#[test]
fn connect_as_node_endpoints_pair_show_stop_and_reject_bad_input() {
    let fx = pairing_fixture("web-node-role");
    let now = crate::schedule::unix_now();
    let owner = login_at(&fx.web, "owner", now);
    let viewer = login_at(&fx.web, "viewer", now + 1);

    let denied = fx.web.handle_at(&get("/api/node-role", &viewer), now + 2);
    assert_eq!(denied.status, 403);
    let denied_connect = fx.web.handle_at(
        &post(
            "/api/node-role/connect",
            &viewer,
            json!({ "code": "ABCD-EFGH" }),
        ),
        now + 2,
    );
    assert_eq!(denied_connect.status, 403);

    let initial = fx
        .web
        .handle_at(&get("/api/node-role", &owner), now + 3)
        .json_value()
        .unwrap();
    assert_eq!(initial["paired"], false);
    assert_eq!(initial["running"], false);

    let empty = fx.web.handle_at(
        &post("/api/node-role/connect", &owner, json!({ "code": "" })),
        now + 4,
    );
    assert_eq!(empty.status, 400);
    assert!(empty.body_text().contains("Enter the pairing code"));
    let bad_code = fx.web.handle_at(
        &post("/api/node-role/connect", &owner, json!({ "code": "bad" })),
        now + 4,
    );
    assert_eq!(bad_code.status, 400);
    assert!(bad_code.body_text().contains("not valid"));

    let no_url = fx.web.handle_at(
        &post(
            "/api/node-role/connect-manual",
            &owner,
            json!({ "panel_url": "", "token": "" }),
        ),
        now + 5,
    );
    assert_eq!(no_url.status, 400);
    assert!(no_url
        .body_text()
        .contains("Enter the address of the main computer"));
    let plain_http = fx.web.handle_at(
        &post(
            "/api/node-role/connect-manual",
            &owner,
            json!({ "panel_url": "http://example.com:8443", "token": "a".repeat(64) }),
        ),
        now + 5,
    );
    assert_eq!(plain_http.status, 400);
    assert!(plain_http.body_text().contains("https://"));
    let bad_token = fx.web.handle_at(
        &post(
            "/api/node-role/connect-manual",
            &owner,
            json!({ "panel_url": "https://example.com:8443", "token": "short" }),
        ),
        now + 5,
    );
    assert_eq!(bad_token.status, 400);
    assert!(bad_token.body_text().contains("node token is not valid"));

    // A loopback HTTPS address pins the local panel certificate; the loopback
    // HTTP form saves the connection and starts the outbound agent at once.
    let token = "a".repeat(64);
    let connected = fx.web.handle_at(
        &post(
            "/api/node-role/connect-manual",
            &owner,
            json!({ "panel_url": "http://127.0.0.1:1", "token": token, "name": "Test box" }),
        ),
        now + 6,
    );
    assert_eq!(connected.status, 200, "{}", connected.body_text());
    let connected = connected.json_value().unwrap();
    assert_eq!(connected["paired"], true);
    assert_eq!(connected["running"], true);
    assert_eq!(connected["name"], "Test box");
    assert_eq!(connected["panel_url"], "http://127.0.0.1:1");
    assert!(fx.root.path().join("node_agent.json").is_file());
    let saved = crate::node::NodeAgentSettings::load(fx.root.path())
        .unwrap()
        .expect("node agent settings saved");
    assert_eq!(saved.panel_url, "http://127.0.0.1:1");
    assert_eq!(saved.name, "Test box");

    let status = fx
        .web
        .handle_at(&get("/api/node-role", &owner), now + 7)
        .json_value()
        .unwrap();
    assert_eq!(status["paired"], true);
    assert_eq!(status["running"], true);

    let stopped = fx
        .web
        .handle_at(&post("/api/node-role/stop", &owner, json!({})), now + 8)
        .json_value()
        .unwrap();
    assert_eq!(stopped["paired"], true);
    assert_eq!(stopped["running"], false);
}

#[test]
fn static_bundle_has_node_pairing_role_and_state_controls() {
    let fx = fixture("web-node-assets");
    let html = fx.web.handle(&HttpRequest::new("GET", "/")).body_text();
    let js = fx
        .web
        .handle(&HttpRequest::new("GET", "/assets/panel.js"))
        .body_text();
    for marker in [
        "id=\"node-pairing-create\"",
        "id=\"node-role-open\"",
        "id=\"node-pairing-box\"",
        "id=\"node-pairing-code\"",
        "id=\"node-pairing-status\"",
        "id=\"node-role-box\"",
        "id=\"node-role-code-form\"",
        "id=\"node-role-manual-form\"",
        "id=\"node-role-stop\"",
        "Pair a node",
        "Connect as node",
    ] {
        assert!(html.contains(marker), "missing {marker} in index.html");
    }
    for marker in [
        "/api/nodes/disable",
        "/api/nodes/enable",
        "/api/nodes/reconnect",
        "/api/nodes/pairing",
        "/api/nodes/pairing/stop",
        "/api/node-role/connect-manual",
        "/api/node-role/stop",
        "changeNodeEnabled",
        "reconnectNode",
        "createNodePairing",
        "closeNodePairing",
        "renderNodeRole",
    ] {
        assert!(js.contains(marker), "missing {marker} in panel.js");
    }
    let css = fx
        .web
        .handle(&HttpRequest::new("GET", "/assets/panel.css"))
        .body_text();
    assert!(css.contains(".node-pairing-box"), "missing pairing CSS");
    assert!(css.contains(".pairing-code"), "missing pairing code CSS");
}

#[path = "role_tests.rs"]
mod role_tests;

#[test]
fn notifications_api_lists_filters_marks_read_clears_and_saves_prepared_switches() {
    let fx = fixture("notifications-api");
    let now = 90_000;
    let owner = login_at(&fx.web, "owner", now);
    let viewer = login_at(&fx.web, "viewer", now);
    fx.store
        .update(&mut |data| {
            crate::notify::push(
                &mut data.config,
                now,
                crate::notify::NotificationKind::Node,
                "",
                "Phone",
                "Node offline: Phone",
                "No heartbeat for 90 seconds.",
                "node-phone-offline",
            );
            crate::notify::push(
                &mut data.config,
                now,
                crate::notify::NotificationKind::Crash,
                "s1",
                "Survival",
                "Server crashed: Survival",
                "Stopped unexpectedly.",
                "crash-s1",
            );
            Ok(())
        })
        .unwrap();

    // A view-only user sees notifications for the shared server only.
    let viewer_list = fx
        .web
        .handle_at(&get("/api/notifications", &viewer), now + 1);
    assert_eq!(viewer_list.status, 200, "{}", viewer_list.body_text());
    let viewer_json = viewer_list.json_value().unwrap();
    assert_eq!(viewer_json["items"].as_array().unwrap().len(), 1);
    assert_eq!(viewer_json["items"][0]["title"], "Server crashed: Survival");
    assert_eq!(viewer_json["unread"], 1);
    assert_eq!(viewer_json["can_manage"], false);
    assert_eq!(viewer_json["settings"]["in_app"], true);
    assert_eq!(viewer_json["settings"]["discord_enabled"], false);

    // Owners see node events too.
    let owner_list = fx
        .web
        .handle_at(&get("/api/notifications", &owner), now + 2);
    assert_eq!(owner_list.status, 200, "{}", owner_list.body_text());
    let owner_json = owner_list.json_value().unwrap();
    assert_eq!(owner_json["items"].as_array().unwrap().len(), 2);
    assert_eq!(owner_json["unread"], 2);
    assert_eq!(owner_json["can_manage"], true);

    // A view-only user cannot change switches or clear the list.
    let denied_settings = fx.web.handle_at(
        &post(
            "/api/notifications/settings",
            &viewer,
            json!({ "in_app": false, "discord_enabled": false, "discord_webhook": "", "email_enabled": false, "email_to": "" }),
        ),
        now + 3,
    );
    assert_eq!(denied_settings.status, 403);
    let denied_clear = fx.web.handle_at(
        &post("/api/notifications/clear", &viewer, json!({})),
        now + 4,
    );
    assert_eq!(denied_clear.status, 403);

    // Invalid prepared switches are refused before saving.
    let bad_discord = fx.web.handle_at(
        &post(
            "/api/notifications/settings",
            &owner,
            json!({ "in_app": true, "discord_enabled": true, "discord_webhook": "http://example.org/hook", "email_enabled": false, "email_to": "" }),
        ),
        now + 5,
    );
    assert_eq!(bad_discord.status, 400);
    let saved = fx.web.handle_at(
        &post(
            "/api/notifications/settings",
            &owner,
            json!({
                "in_app": true,
                "discord_enabled": true,
                "discord_webhook": "https://discord.com/api/webhooks/1/token",
                "email_enabled": true,
                "email_to": "owner@example.org"
            }),
        ),
        now + 6,
    );
    assert_eq!(saved.status, 200, "{}", saved.body_text());
    let stored = fx.store.snapshot().config.notifications;
    assert!(stored.in_app);
    assert!(stored.discord_ready());
    assert!(stored.email_ready());
    assert!(fx
        .store
        .snapshot()
        .audit
        .iter()
        .any(|entry| entry.action == crate::audit::action::CONFIG_CHANGE
            && entry.target == "Notifications"));

    // Disable Discord before the later push calls so this unit test never
    // posts to the real webhook URL that was saved above.
    fx.store
        .update(&mut |data| {
            data.config.notifications.discord_enabled = false;
            Ok(())
        })
        .unwrap();

    // Mark read clears the unread badge for the caller.
    let read = fx
        .web
        .handle_at(&post("/api/notifications/read", &owner, json!({})), now + 7);
    assert_eq!(read.status, 200, "{}", read.body_text());
    assert_eq!(read.json_value().unwrap()["unread"], 0);

    // With the master switch off no new entry is recorded.
    fx.store
        .update(&mut |data| {
            crate::notify::push(
                &mut data.config,
                now + 8,
                crate::notify::NotificationKind::Task,
                "s1",
                "Survival",
                "Task failed: Survival",
                "detail",
                "task-s1-1",
            );
            Ok(())
        })
        .unwrap();
    let off = fx.web.handle_at(
        &post(
            "/api/notifications/settings",
            &owner,
            json!({ "in_app": false, "discord_enabled": false, "discord_webhook": "", "email_enabled": false, "email_to": "" }),
        ),
        now + 9,
    );
    assert_eq!(off.status, 200);
    fx.store
        .update(&mut |data| {
            assert!(crate::notify::push(
                &mut data.config,
                now + 10,
                crate::notify::NotificationKind::Task,
                "s1",
                "Survival",
                "Task failed: Survival",
                "detail",
                "task-s1-2",
            )
            .is_none());
            Ok(())
        })
        .unwrap();

    let cleared = fx.web.handle_at(
        &post("/api/notifications/clear", &owner, json!({})),
        now + 11,
    );
    assert_eq!(cleared.status, 200, "{}", cleared.body_text());
    let cleared_json = cleared.json_value().unwrap();
    assert_eq!(cleared_json["items"].as_array().unwrap().len(), 0);
    assert_eq!(cleared_json["unread"], 0);
}

#[test]
fn notifications_test_message_posts_to_loopback_and_reports_bad_settings() {
    use std::net::TcpListener;

    let fx = fixture("notifications-test-message");
    let now = 91_000;
    let owner = login_at(&fx.web, "owner", now);
    let viewer = login_at(&fx.web, "viewer", now);

    let forbidden = fx.web.handle_at(
        &post("/api/notifications/test", &viewer, json!({})),
        now + 1,
    );
    assert_eq!(forbidden.status, 403);

    // A switched-off channel or invalid URL is refused with a clear message.
    let off = fx
        .web
        .handle_at(&post("/api/notifications/test", &owner, json!({})), now + 2);
    assert_eq!(off.status, 400, "{}", off.body_text());
    assert!(off.body_text().contains("Turn on"));

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        let mut buffer = [0u8; 1024];
        loop {
            let read = stream.read(&mut buffer).unwrap_or(0);
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
            let Some(head) = request.windows(4).position(|window| window == b"\r\n\r\n") else {
                continue;
            };
            let headers = String::from_utf8_lossy(&request[..head]).to_ascii_lowercase();
            let length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if request.len() >= head + 4 + length {
                break;
            }
        }
        let text = String::from_utf8_lossy(&request).to_string();
        assert!(text.contains("Crafthost test notification"), "{text}");
        write!(
            stream,
            "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
    });
    let saved = fx.web.handle_at(
        &post(
            "/api/notifications/settings",
            &owner,
            json!({
                "in_app": true,
                "discord_enabled": true,
                "discord_webhook": format!("http://{address}/api/webhooks/1/token"),
                "email_enabled": false,
                "email_to": ""
            }),
        ),
        now + 3,
    );
    assert_eq!(saved.status, 200, "{}", saved.body_text());
    let tested = fx
        .web
        .handle_at(&post("/api/notifications/test", &owner, json!({})), now + 4);
    assert_eq!(tested.status, 200, "{}", tested.body_text());
    assert_eq!(tested.json_value().unwrap()["ok"], true);
    server.join().unwrap();
}

#[test]
fn static_bundle_has_notifications_bell_and_prepared_switches() {
    let html = INDEX_HTML;
    let js = PANEL_JS;
    let css = PANEL_CSS;
    for marker in [
        "id=\"notifications-button\"",
        "id=\"notifications-modal\"",
        "id=\"notifications-list\"",
        "id=\"notify-in-app\"",
        "id=\"notify-discord\"",
        "id=\"notify-discord-webhook\"",
        "id=\"notify-email\"",
        "id=\"notify-email-to\"",
        "id=\"notifications-settings-save\"",
        "id=\"notifications-settings-test\"",
        "not sent yet",
    ] {
        assert!(html.contains(marker), "missing {marker} in index.html");
    }
    for marker in [
        "/api/notifications",
        "/api/notifications/read",
        "/api/notifications/clear",
        "/api/notifications/settings",
        "/api/notifications/test",
        "renderNotifications",
        "loadNotifications",
        "NOTIFICATION_KIND_LABELS",
    ] {
        assert!(js.contains(marker), "missing {marker} in panel.js");
    }
    assert!(
        css.contains(".notifications-list"),
        "missing notifications CSS"
    );
    assert!(
        css.contains(".notification-card"),
        "missing notification card CSS"
    );
}

#[test]
fn server_update_check_and_build_update_routes_guard_access_and_unsupported_softwares() {
    let fx = fixture("server-update-routes");
    let now = 91_000;
    let owner = login_at(&fx.web, "owner", now);
    let viewer = login_at(&fx.web, "viewer", now);

    // Fabric needs its own update steps: a clear message, no network request,
    // no notification.
    fx.store
        .update(&mut |data| {
            if let Some(server) = data.config.servers.iter_mut().find(|s| s.id == "s1") {
                server.software = "Fabric".to_string();
            }
            Ok(())
        })
        .unwrap();
    let checked = fx
        .web
        .handle_at(&get("/api/servers/s1/update-check", &viewer), now + 1);
    assert_eq!(checked.status, 200, "{}", checked.body_text());
    let json = checked.json_value().unwrap();
    assert_eq!(json["available"], false);
    assert_eq!(json["kind"], "none");
    assert!(json["message"]
        .as_str()
        .unwrap()
        .contains("Vanilla and Paper"));
    assert!(fx.store.snapshot().config.notification_log.is_empty());

    // A view-only user cannot install a build update.
    let denied = fx
        .web
        .handle_at(&post("/api/servers/s1/update", &viewer, json!({})), now + 2);
    assert_eq!(denied.status, 403);

    // Missing server and outsider rules follow the normal server routes.
    let missing = fx
        .web
        .handle_at(&get("/api/servers/nope/update-check", &owner), now + 3);
    assert_eq!(missing.status, 404);
}

#[test]
fn web_auto_restart_starts_a_crashed_server_once_with_notifications() {
    let fx = fixture("auto-restart");
    let owner = login_at(&fx.web, "owner", 1_000);
    set_node_status(&fx, Status::Running);
    let saved = fx.web.handle_at(
        &post(
            "/api/servers/s1/startup",
            &owner,
            json!({ "auto_restart": true }),
        ),
        1_001,
    );
    assert_eq!(saved.status, 200, "{}", saved.body_text());
    let now = 5_000_000;

    // A healthy server needs no restart.
    assert_eq!(fx.web.service().run_due_restarts(now).unwrap(), 0);

    // Crash: notify once and wait before the attempt.
    set_node_status(&fx, Status::StoppedUnexpectedly);
    let starts_before = fx.node.start_count();
    assert_eq!(fx.web.service().run_due_restarts(now).unwrap(), 0);
    assert_eq!(fx.node.start_count(), starts_before);
    assert_eq!(fx.web.service().run_due_restarts(now + 4).unwrap(), 0);
    let notes = fx
        .web
        .handle_at(&get("/api/notifications", &owner), 1_002)
        .json_value()
        .unwrap();
    let titles: Vec<String> = notes["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["title"].as_str().map(str::to_string))
        .collect();
    assert!(
        titles
            .iter()
            .any(|title| title == "Server crashed: Survival"),
        "{titles:?}"
    );
    assert_eq!(
        titles
            .iter()
            .filter(|title| title.starts_with("Server crashed:"))
            .count(),
        1,
        "one crash notification per crash"
    );

    // After the wait the server starts again exactly once.
    assert_eq!(fx.web.service().run_due_restarts(now + 8).unwrap(), 1);
    assert_eq!(fx.node.start_count(), starts_before + 1);
    assert_eq!(fx.node.status_value(), Status::Running);
    assert_eq!(fx.web.service().run_due_restarts(now + 10).unwrap(), 0);
    assert_eq!(fx.node.start_count(), starts_before + 1);
    let notes = fx
        .web
        .handle_at(&get("/api/notifications", &owner), 1_003)
        .json_value()
        .unwrap();
    let titles: Vec<String> = notes["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["title"].as_str().map(str::to_string))
        .collect();
    assert!(
        titles
            .iter()
            .any(|title| title == "Server restarted automatically: Survival"),
        "{titles:?}"
    );
    let audit = fx.store.snapshot().audit;
    assert!(audit.iter().any(|entry| {
        entry.actor == "Auto-restart"
            && entry.detail == "Started automatically after a crash"
            && entry.action == crate::audit::action::SERVER_START
    }));

    // After the server runs again, a fresh crash gets a fresh attempt.
    set_node_status(&fx, Status::StoppedUnexpectedly);
    assert_eq!(fx.web.service().run_due_restarts(now + 100).unwrap(), 0);
    assert_eq!(fx.web.service().run_due_restarts(now + 108).unwrap(), 1);
    assert_eq!(fx.node.start_count(), starts_before + 2);
}

#[test]
fn web_move_server_route_guards_access_node_and_folder() {
    let fx = fixture("move-route");
    let now = 92_000;
    let owner = login_at(&fx.web, "owner", now);
    let viewer = login_at(&fx.web, "viewer", now);

    let denied = fx.web.handle_at(
        &post(
            "/api/servers/s1/move",
            &viewer,
            json!({ "node_id": "node-1", "folder": "/srv/moved" }),
        ),
        now + 1,
    );
    assert_eq!(denied.status, 403, "{}", denied.body_text());

    let missing = fx.web.handle_at(
        &post(
            "/api/servers/nope/move",
            &owner,
            json!({ "node_id": "node-1", "folder": "/srv/moved" }),
        ),
        now + 2,
    );
    assert_eq!(missing.status, 404, "{}", missing.body_text());

    let same = fx.web.handle_at(
        &post(
            "/api/servers/s1/move",
            &owner,
            json!({ "node_id": "", "folder": "/srv/moved" }),
        ),
        now + 3,
    );
    assert_eq!(same.status, 400, "{}", same.body_text());
    assert!(same.body_text().contains("already runs on this node"));

    let bad_folder = fx.web.handle_at(
        &post(
            "/api/servers/s1/move",
            &owner,
            json!({ "node_id": "node-1", "folder": "relative/path" }),
        ),
        now + 4,
    );
    assert_eq!(bad_folder.status, 400, "{}", bad_folder.body_text());
    assert!(bad_folder.body_text().contains("full folder path"));

    // Nothing changed on the server record.
    let server = fx.store.snapshot().config.find("s1").unwrap().clone();
    assert!(server.node_id.is_empty());
    assert_eq!(server.dir, fx.server_dir);
}

#[test]
fn static_bundle_has_move_server_section() {
    for marker in [
        "id=\"move-node-section\"",
        "id=\"move-node-form\"",
        "id=\"move-node-target\"",
        "id=\"move-node-folder\"",
        "Move server",
    ] {
        assert!(INDEX_HTML.contains(marker), "missing {marker}");
    }
    for marker in [
        "updateMoveNodeForm",
        "moveNodeTargets",
        "/move`",
        "Backups stay on the old node",
    ] {
        assert!(PANEL_JS.contains(marker), "missing {marker} in panel.js");
    }
}

#[test]
fn static_bundle_has_overview_crash_card_and_build_hint() {
    for marker in [
        "id=\"overview-crash\"",
        "id=\"switch-build-hint\"",
        "Update to latest build",
    ] {
        assert!(INDEX_HTML.contains(marker), "missing {marker}");
    }
    for marker in [
        "renderOverviewCrash",
        "isSamePaperBuild",
        "switch-build-hint",
        "latest Paper build",
    ] {
        assert!(PANEL_JS.contains(marker), "missing {marker} in panel.js");
    }
}

#[test]
fn static_bundle_has_server_update_notice() {
    for marker in [
        "id=\"overview-update\"",
        "id=\"overview-update-text\"",
        "id=\"overview-update-button\"",
        "Software update",
    ] {
        assert!(INDEX_HTML.contains(marker), "missing {marker}");
    }
    for marker in [
        "/update-check",
        "/update`",
        "loadServerUpdate",
        "renderServerUpdate",
    ] {
        assert!(PANEL_JS.contains(marker), "missing {marker} in panel.js");
    }
}
