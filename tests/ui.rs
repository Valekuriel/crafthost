//! Headless UI tests: render every tab and dialog with `egui_kittest`, check the
//! layout, drive the primary flows through real widgets, and keep PNG snapshots.

use std::fs;
use std::io::{Cursor, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crafthost::app::{
    App, JobKind, JobProgress, JoinSource, NewServerForm, PendingPlayit, ProvisionEvent,
    ProvisionJob, ServerIconDraft, Tab, TestClient, Toast, UpdateDownload, WorldCommand,
    WorldCommandState,
};
use crafthost::audit;
use crafthost::backup;
use crafthost::changelog;
use crafthost::client_provision::{self, Provisioned};
use crafthost::files::InstallDestination;
use crafthost::installed::{ClientKind as InstalledClientKind, InstalledClient, JoinMode};
use crafthost::java_runtime;
use crafthost::join::{Client, ClientKind, Detection, Instance};
use crafthost::loader::ServerFlavor;
use crafthost::minecraft::{self, JavaInstall, Properties, VersionEntry};
use crafthost::model::{config_path, AppConfig, ServerConfig, TunnelProvider};
use crafthost::player_skin::{Face, FetchedFace, SkinCache, SkinFetcher};
use crafthost::playit;
use crafthost::presets::ServerPreset;
use crafthost::process_state::{self, ServerProcessState};
use crafthost::runtime::{LogKind, LogLine, Player, Runtime, Shared, Status};
use crafthost::schedule::{RestartMode, ServerSchedules};
use crafthost::server_icon;
use crafthost::software::SourceCatalog;
use crafthost::status::{ServerStatus, StatusErrorKind};
use crafthost::test_join::CheckResult;
use crafthost::theme;
use crafthost::tunnel;
use crafthost::update;
use crafthost::users::{self, Role, ShareLevel, UserStore};
use crafthost::wizard::{Step, WorldChoice};
use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;

mod support;

const WIDTH: f32 = 1280.0;
const HEIGHT: f32 = 820.0;

/// Captures console commands without starting a JVM.
#[derive(Clone)]
struct RecordingStdin(Arc<Mutex<Vec<u8>>>);

impl Write for RecordingStdin {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Answers a whitelist command like a running server: the optional action runs
/// after the command was sent but before the reply, which is where the server
/// rewrites server.properties from its in-memory copy.
fn reply_to_whitelist(
    shared: Arc<Shared>,
    sent: Arc<Mutex<Vec<u8>>>,
    before_reply: impl FnOnce() + Send + 'static,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut before_reply = Some(before_reply);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let command = String::from_utf8_lossy(&sent.lock().unwrap_or_else(|e| e.into_inner()))
                .to_string();
            if command.contains("whitelist off") || command.contains("whitelist on") {
                // A chat line can contain the same words as the server's reply.
                // It must not confirm the command before the real answer.
                shared.push(
                    LogKind::Info,
                    "[Server thread/INFO]: <Alex> Whitelist is now turned off",
                );
                std::thread::sleep(Duration::from_millis(100));
                if let Some(before_reply) = before_reply.take() {
                    before_reply();
                }
                let reply = if command.contains("whitelist off") {
                    "[Server thread/INFO]: Whitelist is now turned off"
                } else {
                    "[Server thread/INFO]: Whitelist is now turned on"
                };
                shared.push(LogKind::Info, reply);
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the app did not send a whitelist command"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    })
}

enum WhitelistReply {
    None,
    Normal,
    After(Box<dyn FnOnce() + Send>),
}

/// One running/stopped server with its recording console and optional simulated
/// whitelist reply. Every whitelist test uses this so setup cannot drift.
struct WhitelistFixture {
    id: String,
    dir: PathBuf,
    sent: Arc<Mutex<Vec<u8>>>,
    reply: Option<std::thread::JoinHandle<()>>,
    harness: Harness<'static, App>,
}

impl WhitelistFixture {
    fn new(
        id: &str,
        version: Option<&str>,
        contents: &str,
        status: Status,
        reply: WhitelistReply,
    ) -> Self {
        let dir = server_dir(id);
        fs::write(dir.join("server.properties"), contents).unwrap();
        let sent = Arc::new(Mutex::new(Vec::new()));
        let ctx = egui::Context::default();
        let mut app = make_app(&ctx, vec![server_config(id, id, &dir)]);
        if let Some(version) = version {
            app.cfg.find_mut(id).unwrap().version = version.to_string();
        }
        app.tab = Tab::Settings;
        let shared = app.runtime(id).shared.clone();
        {
            let runtime = app.runtime(id);
            let mut inner = runtime.shared.lock();
            inner.status = status;
            inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
        }
        let reply = match (status, reply) {
            (Status::Running, WhitelistReply::None) => None,
            (Status::Running, WhitelistReply::Normal) => {
                Some(reply_to_whitelist(shared, sent.clone(), || {}))
            }
            (Status::Running, WhitelistReply::After(action)) => {
                Some(reply_to_whitelist(shared, sent.clone(), action))
            }
            (_, WhitelistReply::None) => None,
            (_, _) => panic!("a simulated reply needs a Running fixture"),
        };
        let mut harness = harness(app);
        harness.run_steps(2);
        Self {
            id: id.to_string(),
            dir,
            sent,
            reply,
            harness,
        }
    }

    fn save(&mut self) {
        self.harness.get_by_label("Save properties").click();
        self.harness.run_steps(2);
    }

    fn bytes(&self) -> String {
        String::from_utf8(self.sent.lock().unwrap_or_else(|e| e.into_inner()).clone()).unwrap()
    }

    fn props(&self) -> Properties {
        Properties::load(&self.dir)
    }

    fn rewrite(&self, contents: &str) {
        fs::write(self.dir.join("server.properties"), contents).unwrap();
    }

    fn set_status(&mut self, status: Status) {
        let runtime = self.harness.state_mut().runtime(&self.id);
        runtime.shared.lock().status = status;
        runtime.cache.status = status;
        self.harness.run_steps(2);
    }

    fn toast(&self, needle: &str) -> bool {
        self.harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains(needle))
    }

    fn finish(&mut self) {
        if let Some(reply) = self.reply.take() {
            reply
                .join()
                .expect("the simulated server reply must finish");
        }
    }
}

/// A console whose write fails, to exercise a failed scheduled restart without
/// launching Java.
struct FailingStdin;

impl Write for FailingStdin {
    fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "console closed",
        ))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Harnesses and the shared data folder are used one test at a time.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Everything the tests write (panel state, provisioned Java) stays under a
/// neutral scratch root. Do not use the Windows profile temp directory here:
/// its real user name would be rendered into snapshot PNGs and leak into the
/// repository.
fn ui_root() -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    let dir = ROOT
        .get_or_init(|| {
            let base = if cfg!(windows) {
                PathBuf::from(r"C:\Crafthost-tests")
            } else {
                std::env::temp_dir().join("crafthost-tests")
            };
            let dir = base.join("crafthost-ui");
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            std::env::set_var("CRAFTHOST_DATA_DIR", &dir);
            dir
        })
        .clone();
    // A previous test in this process may have cleaned the folder up already.
    let _ = fs::create_dir_all(&dir);
    dir
}

/// Deletes the scratch folder when the test ends, also when it panics.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        // A server process can hold a file for a moment after it is killed.
        for _ in 0..20 {
            if fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn scratch() -> Scratch {
    Scratch(ui_root())
}

fn server_dir(name: &str) -> PathBuf {
    let dir = ui_root().join("servers").join(name);
    prepare_server_dir(&dir);
    dir
}

fn prepare_server_dir(dir: &Path) {
    let _ = fs::remove_dir_all(dir);
    fs::create_dir_all(dir.join("world/region")).unwrap();
    fs::write(dir.join("world/level.dat"), b"original level").unwrap();
    fs::write(dir.join("world/region/r.0.0.mca"), b"region bytes").unwrap();
    fs::write(
        dir.join("server.properties"),
        "# test server\nserver-port=25565\nmotd=A Minecraft server\nlevel-name=world\nmax-players=20\n",
    )
    .unwrap();
    fs::write(dir.join("eula.txt"), "eula=true\n").unwrap();
    fs::write(dir.join("server.jar"), b"placeholder jar").unwrap();
}

/// Writes a minimal valid server jar for Pro start tests. The named main class
/// exists, so validation accepts it; it deliberately carries no class-file
/// version, leaving the selected game version's Java minimum in charge.
fn write_pro_server_jar(path: &Path) {
    let file = fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("META-INF/MANIFEST.MF", options).unwrap();
    zip.write_all(b"Manifest-Version: 1.0\r\nMain-Class: example.Main\r\n")
        .unwrap();
    zip.start_file("example/Main.class", options).unwrap();
    zip.write_all(b"\xca\xfe\xba\xbe").unwrap();
    zip.finish().unwrap();
}

/// Compiles a tiny fake Java that reports Java 21 for `-version` and records
/// every normal launch argument into CRAFTHOST_PRO_ARGS. This makes the app's
/// full Start path deterministic without a real JVM or server.
fn compile_pro_fake_java(root: &Path) -> PathBuf {
    let source = root.join("pro-java.rs");
    fs::write(
        &source,
        r#"use std::io::Write;
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "-version") {
        eprintln!("openjdk version \"21.0.1\" 2024-01-16");
        return;
    }
    let out = std::env::var("CRAFTHOST_PRO_ARGS").unwrap();
    // Write the complete list to a temporary file, then rename it into place.
    // The test waits for the final name, so it can never read a half-written
    // file on a slow or loaded machine.
    let temp = format!("{out}.tmp");
    {
        let mut file = std::fs::File::create(&temp).unwrap();
        for arg in args { writeln!(file, "{arg}").unwrap(); }
        file.sync_all().unwrap();
    }
    std::fs::rename(&temp, out).unwrap();
}
"#,
    )
    .unwrap();
    let exe = root.join(format!("pro-java{}", std::env::consts::EXE_SUFFIX));
    let output = std::process::Command::new("rustc")
        .args(["--edition=2021", "-O"])
        .arg(&source)
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("rustc is available for the Pro start fixture");
    assert!(
        output.status.success(),
        "fake Java compile failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    exe
}

fn top_bar_app(servers: Vec<ServerConfig>) -> App {
    let mut app = make_app(&egui::Context::default(), servers);
    app.java_list = vec![JavaInstall {
        path: "java25".to_string(),
        version: Some("25".to_string()),
    }];
    app.java_runtimes = (21..=23)
        .map(|major| {
            let mut entry = runtime_entry(&format!("runtime-{major}"), major);
            entry.users = vec!["Server".to_string()];
            entry
        })
        .collect();
    app
}

fn runtime_entry(root: &str, major: u32) -> java_runtime::RuntimeEntry {
    java_runtime::RuntimeEntry {
        info: java_runtime::RuntimeInfo {
            root: PathBuf::from(root),
            java: PathBuf::from(root).join("bin/java"),
            manifest: java_runtime::RuntimeManifest {
                schema: 1,
                major,
                release: major.to_string(),
                java_sha256: String::new(),
                tree_sha256: String::new(),
                disk_bytes: 0,
                origin: "test".to_string(),
                source_server: None,
                archive_sha256: None,
                installed_at: 0,
            },
        },
        users: Vec::new(),
        shared: false,
    }
}

fn server_config(id: &str, name: &str, dir: &Path) -> ServerConfig {
    ServerConfig {
        id: id.to_string(),
        owner: String::new(),
        node_id: String::new(),
        name: name.to_string(),
        dir: dir.to_path_buf(),
        jar: "server.jar".to_string(),
        launch_args: String::new(),
        version: "1.21.4".to_string(),
        software: "Vanilla".to_string(),
        memory_min_mb: 1024,
        memory_max_mb: 2048,
        cpu_cores: 0,
        disk_limit_mb: 0,
        java_path: String::new(),
        firewall_java_paths: Vec::new(),
        jvm_args: "-XX:+UseG1GC".to_string(),
        server_args: "--nogui".to_string(),
        pro_mode: false,
        pro_launch_override: String::new(),
        auto_restart: false,
        join_launcher: String::new(),
        join_instance: String::new(),
        tunnel_enabled: false,
        tunnel_provider: TunnelProvider::Pinggy,
        tunnel_fallback: false,
        playit_tunnel: crafthost::model::PlayitTunnel::Auto,
        geyser: false,
        bedrock_port: 19132,
        playit_bedrock: false,
    }
}

fn make_app(ctx: &egui::Context, servers: Vec<ServerConfig>) -> App {
    // Snapshot baselines and colour tests use a spring date with no automatic
    // theme; seasonal tests set their own fixed date.
    crafthost::theme::set_theme_date_override(Some(
        chrono::NaiveDate::from_ymd_opt(2026, 3, 15).unwrap(),
    ));
    let has_servers = !servers.is_empty();
    let mut app = App::with_config(
        ctx,
        AppConfig {
            servers,
            ..Default::default()
        },
    );
    // Snapshot baselines must not contain this machine's live load. The real
    // monitor is exercised by the resource unit tests and at run time.
    app.resources = crafthost::resources::ResourceMonitor::fixed_for_test(
        crafthost::resources::ResourceSample {
            server: Some(crafthost::resources::ServerUsage {
                cpu_percent: Some(12.3),
                ram_bytes: Some(1536 * 1024 * 1024),
                disk_bytes: Some(4608 * 1024 * 1024),
            }),
            system: crafthost::resources::SystemUsage {
                cpu_percent: Some(18.4),
                ram_used_bytes: Some(12 * 1024 * 1024 * 1024),
                ram_total_bytes: Some(32 * 1024 * 1024 * 1024),
                disk_free_bytes: Some(180 * 1024 * 1024 * 1024),
            },
        },
    );
    // Most tests exercise the server view. The separate server-list screen has
    // its own test; production starts on the list.
    app.show_server_list = !has_servers;
    // A missing-Java test must report the state, not start a real Adoptium
    // download in the background. Production defaults this to on.
    app.java_auto_download = false;
    // Every fast test gets a loaded catalog: Settings must never start a real
    // Mojang fetch just because a test opened the tab.
    app.version_list = vec![VersionEntry {
        id: "1.21.4".to_string(),
        kind: "release".to_string(),
        url: String::new(),
    }];
    app.releases = vec!["1.21.4".to_string()];
    app.versions_attempted = true;
    // Test join must never fetch a version catalog in a fast test. The Vanilla
    // cache is what a newly opened dialog reads first.
    app.join_versions_cache
        .insert(ServerFlavor::Vanilla, vec!["1.21.4".to_string()]);
    app.join_versions_key = Some(ServerFlavor::Vanilla);
    app.join.versions = vec!["1.21.4".to_string()];
    // The dialog now asks each source for its published version catalog. Seed
    // the fixture versions so fast tests stay offline and deterministic; tests
    // that exercise catalog loading replace these explicitly.
    for flavor in ServerFlavor::ALL {
        let versions = if flavor == ServerFlavor::Pufferfish {
            vec![
                "1.21.10".to_string(),
                "1.21.8".to_string(),
                "1.21.7".to_string(),
                "1.21.3".to_string(),
            ]
        } else {
            vec![
                "26.3".to_string(),
                "1.21.10".to_string(),
                "1.21.8".to_string(),
                "1.21.4".to_string(),
            ]
        };
        app.source_versions_cache.insert(
            flavor,
            SourceCatalog {
                stable: versions.clone(),
                experimental: versions,
            },
        );
    }
    // Fast tests must never query or change the real Windows firewall.
    app.firewall_override = Some(true);
    app.firewall_remover = Arc::new(|_| Ok(()));
    // Fast tests must never read or change real Windows Defender settings.
    app.defender_checker = Arc::new(|_| Ok(false));
    app.defender_adder = Arc::new(|_| Ok(()));
    // Update channel tests set the channel themselves; a shared scratch folder
    // must not leak a Beta preference into unrelated UI snapshots.
    app.update.channel = update::Channel::Stable;
    app.update.check_channel = None;
    // Player-head tests seed the disk cache or use initials; no fast test may
    // reach Mojang for a skin.
    app.player_faces.set_fetcher(Arc::new(|_| {
        Err("UI tests do not fetch player skins".to_string())
    }));
    // New-server defaults and modpack imports must stay in the scratch folder,
    // never in the real Documents/Crafthost servers folder.
    app.default_servers_dir_override = Some(ui_root().join("servers"));
    app
}

fn harness(app: App) -> Harness<'static, App> {
    harness_sized(app, egui::vec2(WIDTH, HEIGHT))
}

fn harness_sized(app: App, size: egui::Vec2) -> Harness<'static, App> {
    Harness::builder()
        .with_size(size)
        .with_max_steps(16)
        .with_step_dt(1.0 / 30.0)
        .wgpu()
        .build_state(|ctx, app: &mut App| app.frame(ctx), app)
}

/// A context whose initial "repaint twice" request has been consumed, so
/// `has_requested_repaint` reflects only what the app asks for.
fn settled_ctx() -> egui::Context {
    let ctx = egui::Context::default();
    // egui asks for two frames at startup; consume both so the flag is honest.
    for _ in 0..2 {
        let _ = ctx.run(egui::RawInput::default(), |_| {});
    }
    ctx
}

// ------------------------------------------------------------------ snapshots

fn snapshot_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/ui-snapshots")
}

fn baseline_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/ui_snapshots")
}

fn render(harness: &mut Harness<'_, App>) -> image::RgbaImage {
    // Let window open/fade animations settle so snapshots are deterministic.
    harness.run_ok();
    harness.run_steps(10);
    harness.render().expect("headless wgpu render")
}

/// Saves the current frame, checks it is not blank, and diffs it against the
/// committed baseline so layout changes cannot slip through silently.
fn snapshot(harness: &mut Harness<'_, App>, name: &str) -> image::RgbaImage {
    snapshot_sized(harness, name, WIDTH as u32, HEIGHT as u32)
}

fn snapshot_sized(
    harness: &mut Harness<'_, App>,
    name: &str,
    width: u32,
    height: u32,
) -> image::RgbaImage {
    let image = render(harness);
    byte_check(&image, name, width, height);
    save_png(&image, &snapshot_dir(), name);
    compare_with_baseline(&image, name);
    image
}

/// Same, but for content that differs every run (live servers, timestamps).
fn snapshot_only(harness: &mut Harness<'_, App>, name: &str) -> image::RgbaImage {
    snapshot_only_sized(harness, name, WIDTH as u32, HEIGHT as u32)
}

fn snapshot_only_sized(
    harness: &mut Harness<'_, App>,
    name: &str,
    width: u32,
    height: u32,
) -> image::RgbaImage {
    let image = render(harness);
    byte_check(&image, name, width, height);
    save_png(&image, &snapshot_dir(), name);
    image
}

fn byte_check(image: &image::RgbaImage, name: &str, width: u32, height: u32) {
    assert_eq!(image.width(), width, "{name}: unexpected width");
    assert_eq!(image.height(), height, "{name}: unexpected height");
    let colors: std::collections::HashSet<[u8; 3]> =
        image.pixels().map(|p| [p.0[0], p.0[1], p.0[2]]).collect();
    assert!(
        colors.len() > 500,
        "{name}: frame looks blank (only {} colours)",
        colors.len()
    );
}

fn save_png(image: &image::RgbaImage, dir: &Path, name: &str) {
    fs::create_dir_all(dir).unwrap();
    image.save(dir.join(format!("{name}.png"))).unwrap();
}

/// Release-note screenshots. These are saved, not compared, because the
/// Assistant is new in 0.3.1 and has no earlier baseline.
#[test]
fn wizard_flow_render_for_release_notes() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.releases = vec!["1.21.4".to_string()];
    app.open_server_assistant();
    let mut harness = harness(app);

    let start = snapshot_only(&mut harness, "wizard-start");
    assert_eq!(start.width(), WIDTH as u32);
    assert!(harness.query_by_label("Quick setup").is_some());
    assert!(harness.query_by_label("Guided setup").is_some());

    {
        let w = &mut harness.state_mut().wizard;
        w.step = Step::Review;
        w.name = "Vanilla survival".to_string();
        w.folder = "C:\\Minecraft\\Vanilla survival".to_string();
        w.folder_auto = false;
        w.software = ServerFlavor::Paper;
        w.version = "1.21.4".to_string();
        w.port = 25565;
        w.players = 10;
        w.ram_mb = 4096;
        w.ram_auto = false;
        w.world = WorldChoice::New;
        w.online_mode = true;
        w.whitelist = false;
        w.pro_mode = false;
    }
    harness.run_steps(2);
    let review = snapshot_only(&mut harness, "wizard-review");
    assert_eq!(review.width(), WIDTH as u32);
    assert!(harness.query_by_label("Create server").is_some());
}

#[test]
fn wizard_review_shows_preflight_fixes_and_applies_them_in_one_click() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.releases = vec!["1.21.4".to_string()];
    app.java_auto_download = false;
    app.open_server_assistant();
    let folder = ui_root().join("servers/wizard-preflight-new");
    let _ = fs::remove_dir_all(&folder);
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let recommended = crafthost::wizard::recommend_ram(32 * 1024, 10, false);
    {
        let w = &mut app.wizard;
        w.step = Step::Review;
        w.name = "Preflight Test".to_string();
        w.folder = folder.to_string_lossy().to_string();
        w.folder_auto = false;
        w.software = ServerFlavor::Paper;
        w.version = "1.21.4".to_string();
        w.port = port;
        w.port_auto = false;
        w.players = 10;
        w.ram_mb = 32_000;
        w.ram_auto = false;
        w.world = WorldChoice::New;
        w.accept_eula = false;
        w.invite_friends = false;
    }
    app.java_list.clear();
    let mut harness = harness(app);
    harness.run_steps(2);

    assert!(harness.get_by_label("Create server").is_disabled());
    assert!(harness.query_by_label("Download Java 21").is_some());
    assert!(harness
        .query_by_label(&format!("Use {recommended} MB"))
        .is_some());
    assert!(harness
        .query_by_label("Accept the Minecraft EULA")
        .is_some());

    harness.state_mut().java_list = vec![JavaInstall {
        path: "C:\\Java\\21\\bin\\java.exe".to_string(),
        version: Some("21.0.1".to_string()),
    }];
    harness.run_steps(2);
    assert!(harness
        .query_by_label("Java 21 is ready for Minecraft 1.21.4.")
        .is_some());
    assert!(harness.get_by_label("Create server").is_disabled());

    harness
        .get_by_label(&format!("Use {recommended} MB"))
        .click();
    harness.run_steps(2);
    assert_eq!(harness.state().wizard.ram_mb, recommended);
    assert!(!harness.get_by_label("Create server").is_disabled());

    harness.get_by_label("Accept the Minecraft EULA").click();
    harness.run_steps(2);
    assert!(harness.state().wizard.accept_eula);
    assert!(harness
        .query_by_label("Accept the Minecraft EULA")
        .is_none());
}

#[test]
fn quick_setup_lands_on_review_with_recommended_defaults() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.releases = vec!["1.21.4".to_string()];
    app.java_auto_download = false;
    app.java_list = vec![JavaInstall {
        path: "C:\\Java\\21\\bin\\java.exe".to_string(),
        version: Some("21.0.1".to_string()),
    }];
    app.open_server_assistant();
    let mut harness = harness(app);
    harness.run_steps(2);

    harness.get_by_label("Quick setup").click();
    harness.run_steps(2);
    let w = &harness.state().wizard;
    assert!(w.open);
    assert_eq!(w.step, Step::Review);
    assert_eq!(w.software, ServerFlavor::Paper);
    assert_eq!(w.version, "1.21.4");
    assert_eq!(w.purpose, crafthost::wizard::Purpose::Friends);
    assert_eq!(w.players, 10);
    assert!(w.ram_mb >= 1024);
    assert!(w.accept_eula);
    assert!(!w.invite_friends);
    assert!((1024..=65535).contains(&w.port));
    assert!(!w.folder.is_empty());
    assert!(!harness.get_by_label("Create server").is_disabled());
}

#[test]
fn guided_setup_walks_every_step_with_back_and_next() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.releases = vec!["1.21.4".to_string()];
    app.java_auto_download = false;
    app.open_server_assistant();
    let mut harness = harness(app);
    harness.run_steps(2);

    harness.get_by_label("Guided setup").click();
    harness.run_steps(2);
    assert_eq!(harness.state().wizard.step, Step::Purpose);

    harness.get_by_label("Modded server").click();
    harness.run_steps(2);
    assert_eq!(harness.state().wizard.software, ServerFlavor::Fabric);
    assert_eq!(harness.state().wizard.players, 15);

    harness.get_by_label("Next").click();
    harness.run_steps(2);
    assert_eq!(harness.state().wizard.step, Step::Software);
    harness.get_by_label("Back").click();
    harness.run_steps(2);
    assert_eq!(harness.state().wizard.step, Step::Purpose);

    let forward = [
        Step::Software,
        Step::Identity,
        Step::Port,
        Step::Memory,
        Step::World,
        Step::Access,
        Step::Pro,
        Step::Review,
    ];
    for expected in forward {
        harness.get_by_label("Next").click();
        harness.run_steps(2);
        assert_eq!(harness.state().wizard.step, expected);
        if expected == Step::Access {
            assert!(harness
                .query_by_label("I accept the Minecraft EULA")
                .is_some());
            assert!(harness
                .query_by_label("Invite friends outside your network (playit.gg tunnel)")
                .is_some());
            harness.get_by_label("I accept the Minecraft EULA").click();
            harness.run_steps(2);
            assert!(harness.state().wizard.accept_eula);
        }
    }
}

#[test]
fn wizard_loader_no_build_offers_an_alternative_and_selects_supported_games() {
    let _guard = serial();
    let _scratch = scratch();
    let (port, _requests) = loader_http(false);
    let mut app = make_app(&egui::Context::default(), Vec::new());
    app.releases = vec!["26.3".to_string(), "1.21.4".to_string()];
    app.java_auto_download = false;
    app.loader_sources = crafthost::loader::Sources {
        fabric: format!("http://127.0.0.1:{port}/fabric/v2"),
        quilt: format!("http://127.0.0.1:{port}/quilt/v3"),
        forge: format!("http://127.0.0.1:{port}/forge"),
        neoforge: format!("http://127.0.0.1:{port}/neoforge"),
    };
    let catalog = |versions: Vec<&str>| crafthost::software::SourceCatalog {
        stable: versions.iter().map(|v| v.to_string()).collect(),
        experimental: versions.iter().map(|v| v.to_string()).collect(),
    };
    app.source_versions_cache
        .insert(ServerFlavor::Quilt, catalog(vec!["26.3", "1.21.4"]));
    app.source_versions_cache
        .insert(ServerFlavor::Fabric, catalog(vec!["1.21.4"]));
    app.source_versions_cache
        .insert(ServerFlavor::NeoForge, catalog(vec!["1.21.4"]));
    app.open_server_assistant();
    {
        let w = &mut app.wizard;
        w.step = Step::Software;
        w.software = ServerFlavor::Quilt;
        w.version = "26.3".to_string();
    }
    let mut harness = harness(app);
    harness.run_steps(2);
    wait_until(&mut harness, Duration::from_secs(8), |h| {
        h.state().loader_key.is_some()
            && !h.state().loader_async.running()
            && h.state().loader_catalog.versions.is_empty()
    });
    let missing = crafthost::loader::missing_build_detail(ServerFlavor::Quilt, "26.3");
    assert!(
        harness.query_by_label(&missing).is_some(),
        "the missing Quilt build should be explained: {:?}",
        harness.state().loader_error
    );
    harness.get_by_label("Use Fabric").click();
    harness.run_steps(2);
    wait_until(&mut harness, Duration::from_secs(8), |h| {
        h.state().wizard.software == ServerFlavor::Fabric
            && h.state().wizard.version == "1.21.4"
            && !h.state().loader_catalog.versions.is_empty()
    });
    assert!(
        harness
            .query_by_label("The latest Fabric build is ready to install.")
            .is_some(),
        "the alternative Fabric loader should become ready"
    );

    {
        let w = &mut harness.state_mut().wizard;
        w.step = Step::Software;
        w.software = ServerFlavor::NeoForge;
        w.version = "26.3".to_string();
    }
    harness.run_steps(2);
    wait_until(&mut harness, Duration::from_secs(8), |h| {
        h.state().wizard.software == ServerFlavor::NeoForge
            && h.state().wizard.version == "1.21.4"
            && !h.state().loader_catalog.versions.is_empty()
    });
    assert_eq!(harness.state().new.loader_version, "21.4.100");
    assert!(harness
        .query_by_label("The latest NeoForge build is ready to install.")
        .is_some());
}

fn compare_with_baseline(image: &image::RgbaImage, name: &str) {
    // The committed PNGs were rendered by Windows. Linux font metrics and
    // anti-aliasing differ, so CI still runs every layout and interaction
    // assertion but only compares pixels when explicitly requested.
    if !cfg!(windows) && std::env::var_os("CRAFTHOST_COMPARE_SNAPSHOTS").is_none() {
        eprintln!("ui: {name}.png rendered; pixel baseline comparison is Windows-only");
        return;
    }
    let path = baseline_dir().join(format!("{name}.png"));
    if std::env::var_os("CRAFTHOST_UPDATE_SNAPSHOTS").is_some() {
        save_png(image, &baseline_dir(), name);
        eprintln!("ui: wrote baseline {name}.png");
        return;
    }
    if !path.exists() {
        panic!(
            "{name}: no baseline in tests/ui_snapshots. Run with \
             CRAFTHOST_UPDATE_SNAPSHOTS=1 to write it, then inspect the PNG."
        );
    }
    let baseline = image::open(&path)
        .unwrap_or_else(|e| panic!("{name}: baseline unreadable: {e}"))
        .to_rgba8();
    assert_eq!(
        baseline.dimensions(),
        image.dimensions(),
        "{name}: render size changed"
    );

    let mut changed = 0usize;
    let mut total_error: u64 = 0;
    for (a, b) in baseline.pixels().zip(image.pixels()) {
        let delta =
            a.0.iter()
                .zip(b.0.iter())
                .map(|(x, y)| (*x as i32 - *y as i32).unsigned_abs())
                .max()
                .unwrap_or(0);
        if delta > 8 {
            changed += 1;
        }
        total_error += delta as u64;
    }
    let pixels = (baseline.width() * baseline.height()) as f64;
    let changed_ratio = changed as f64 / pixels;
    let mean_error = total_error as f64 / pixels;
    assert!(
        changed_ratio < 0.005,
        "{name}: {:.2}% of pixels differ from the baseline",
        changed_ratio * 100.0
    );
    assert!(
        mean_error < 2.0,
        "{name}: mean pixel error {mean_error:.2} is too high"
    );
}

// ------------------------------------------------------------------- geometry

type Bounds = (f32, f32, f32, f32);

fn manual_archive(dir: &std::path::Path, id: &str) -> PathBuf {
    crafthost::backup::create(
        dir,
        &crafthost::backup::ArchiveContext {
            server_id: id.to_string(),
            server_name: id.to_string(),
            minecraft_version: "1.21.8".to_string(),
            loader: "Paper".to_string(),
        },
        "world",
        true,
        crafthost::backup::Reason::Manual,
    )
    .unwrap()
    .path
}

fn bounds(harness: &Harness<'_, App>, label: &str) -> Bounds {
    let node = harness.get_by_label(label);
    let b = node.raw_bounds().expect("node has bounds");
    (b.x0 as f32, b.y0 as f32, b.x1 as f32, b.y1 as f32)
}

/// Some controls expose the same label on a wrapper and a sub-control, such as
/// a slider and its spin button. The widest node is the real row control.
fn widest_bounds(harness: &Harness<'_, App>, label: &str) -> Bounds {
    harness
        .get_all_by_label(label)
        .filter_map(|node| node.raw_bounds())
        .map(|b| (b.x0 as f32, b.y0 as f32, b.x1 as f32, b.y1 as f32))
        .max_by(|a, b| {
            let area = |r: &Bounds| (r.2 - r.0) * (r.3 - r.1);
            area(a).total_cmp(&area(b))
        })
        .unwrap_or_else(|| panic!("no node labelled {label:?}"))
}

fn combo_bounds(harness: &Harness<'_, App>, label: &str) -> Bounds {
    let node = harness.get_by_role_and_label(egui::accesskit::Role::ComboBox, label);
    let b = node.raw_bounds().expect("node has bounds");
    (b.x0 as f32, b.y0 as f32, b.x1 as f32, b.y1 as f32)
}

fn assert_inside(name: &str, what: &str, rect: Bounds, area: Bounds) {
    let (x0, y0, x1, y1) = rect;
    let (ax0, ay0, ax1, ay1) = area;
    assert!(
        x0 >= ax0 - 1.0 && y0 >= ay0 - 1.0 && x1 <= ax1 + 1.0 && y1 <= ay1 + 1.0,
        "{name}: {what} at ({x0:.1}, {y0:.1})-({x1:.1}, {y1:.1}) escapes ({ax0:.0}, {ay0:.0})-({ax1:.0}, {ay1:.0})"
    );
}

fn assert_gap(name: &str, left: f32, right: f32, expected: f32) {
    let gap = right - left;
    assert!(
        (gap - expected).abs() <= 0.5,
        "{name}: gap {gap:.1} px, expected {expected:.1} px"
    );
}

/// The top bar is a 44 px SIDEBAR fill, one LINE separator, then the page BG.
/// This pins the rendered strip height, not only the layout constant.
fn assert_top_bar_pixels(image: &image::RgbaImage, name: &str) {
    let panel = theme::sidebar().to_array();
    let line = theme::line().to_array();
    let bg = theme::bg().to_array();
    let height = crafthost::ui::title_bar::HEIGHT as u32;
    let line_y = height - 1;
    // x=400 is empty on both the 1020 and 1280 layouts: the subtitle ends
    // before it and the right-side controls start after it.
    for y in 0..line_y {
        assert_eq!(
            image.get_pixel(400, y).0,
            panel,
            "{name}: top bar fill changed at y={y}"
        );
    }
    assert_eq!(
        image.get_pixel(400, line_y).0,
        line,
        "{name}: missing top bar separator"
    );
    assert_eq!(
        image.get_pixel(400, height).0,
        bg,
        "{name}: top bar is not {height} px high"
    );
}

fn screen() -> Bounds {
    (0.0, 0.0, WIDTH, HEIGHT)
}

/// Finds the right edge of the right-hand join card by its fill colour. The
/// card must reach the panel edge, not stop at an arbitrary inner cap.
fn rightmost_card_pixel(image: &image::RgbaImage, y: u32) -> u32 {
    let card = theme::panel().to_array();
    for x in (0..image.width()).rev() {
        let pixel = image.get_pixel(x, y).0;
        if pixel[0] == card[0] && pixel[1] == card[1] && pixel[2] == card[2] {
            return x;
        }
    }
    0
}

/// Card fills at one row, so the test can prove the two columns have a real
/// gap instead of only comparing label bounds.
fn card_runs(image: &image::RgbaImage, y: u32) -> Vec<(u32, u32)> {
    let card = theme::panel().to_array();
    let mut runs = Vec::new();
    let mut start = None;
    for x in 0..image.width() {
        let pixel = image.get_pixel(x, y).0;
        let is_card = pixel[0] == card[0] && pixel[1] == card[1] && pixel[2] == card[2];
        match (is_card, start) {
            (true, None) => start = Some(x),
            (false, Some(from)) => {
                if x - from > 40 {
                    runs.push((from, x - 1));
                }
                start = None;
            }
            _ => {}
        }
    }
    if let Some(from) = start {
        if image.width() - from > 40 {
            runs.push((from, image.width() - 1));
        }
    }
    runs
}

fn assert_two_card_columns(image: &image::RgbaImage, y: u32, width: u32) {
    let runs = card_runs(image, y);
    assert!(
        runs.len() >= 2,
        "expected two card columns at {width}px, found {runs:?}"
    );
    assert!(
        runs[0].1 < runs[1].0,
        "the card columns must not overlap at {width}px: {runs:?}"
    );
}

fn pixel_at(image: &image::RgbaImage, x: f32, y: f32) -> [u8; 4] {
    let pixel = image.get_pixel(
        (x.max(0.0) as u32).min(image.width().saturating_sub(1)),
        (y.max(0.0) as u32).min(image.height().saturating_sub(1)),
    );
    pixel.0
}

/// Counts warm amber accent pixels in `rect`; antialiased text still reads amber.
fn accent_pixels(image: &image::RgbaImage, rect: Bounds) -> usize {
    let (x0, y0, x1, y1) = rect;
    let mut count = 0;
    for y in (y0.max(0.0) as u32)..(y1.max(0.0) as u32).min(image.height()) {
        for x in (x0.max(0.0) as u32)..(x1.max(0.0) as u32).min(image.width()) {
            let p = image.get_pixel(x, y).0;
            if p[0] > 150 && p[1] > 100 && p[1] < 210 && p[2] < 120 {
                count += 1;
            }
        }
    }
    count
}

fn serve_update(body: Vec<u8>, content_type: &str) -> (String, std::thread::JoinHandle<()>) {
    let content_type = content_type.to_string();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/update", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0u8; 2048];
        let _ = stream.read(&mut request);
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(header.as_bytes()).unwrap();
        stream.write_all(&body).unwrap();
    });
    (url, handle)
}

enum FeedbackReply {
    Json {
        status: &'static str,
        body: String,
        delay: Duration,
    },
    HangUp {
        delay: Duration,
    },
}

/// A real loopback HTTP server for the feedback route. It records the complete
/// request, so the tests can check the path, headers and URL-encoded body.
struct FeedbackServer {
    endpoint: String,
    requests: Arc<Mutex<Vec<String>>>,
    stop: mpsc::Sender<()>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl FeedbackServer {
    fn start(reply: FeedbackReply) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let endpoint = format!("http://{address}/api/feedback");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let (stop, stop_rx) = mpsc::channel();
        let handle = std::thread::spawn(move || loop {
            match stop_rx.try_recv() {
                Ok(()) | Err(mpsc::TryRecvError::Disconnected) => break,
                Err(mpsc::TryRecvError::Empty) => {}
            }
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // Windows can let an accepted socket inherit the listener's
                    // nonblocking mode. Record and answer this request normally.
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(3)))
                        .unwrap();
                    let Some(request) = read_full_request(&mut stream) else {
                        continue;
                    };
                    recorded
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .push(request);
                    match &reply {
                        FeedbackReply::Json {
                            status,
                            body,
                            delay,
                        } => {
                            if !delay.is_zero() {
                                std::thread::sleep(*delay);
                            }
                            write_response(
                                &mut stream,
                                status,
                                "application/json",
                                body.as_bytes(),
                            );
                        }
                        FeedbackReply::HangUp { delay } => {
                            if !delay.is_zero() {
                                std::thread::sleep(*delay);
                            }
                            drop(stream);
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        });
        Self {
            endpoint,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn success(delay: Duration) -> Self {
        Self::start(FeedbackReply::Json {
            status: "201 Created",
            body: r#"{"ok":true,"id":42}"#.to_string(),
            delay,
        })
    }

    fn server_error(message: &str) -> Self {
        Self::start(FeedbackReply::Json {
            status: "500 Internal Server Error",
            body: format!(r#"{{"ok":false,"error":"{message}"}}"#),
            delay: Duration::ZERO,
        })
    }

    fn hang_up() -> Self {
        Self::start(FeedbackReply::HangUp {
            delay: Duration::ZERO,
        })
    }

    fn endpoint(&self) -> String {
        self.endpoint.clone()
    }

    fn requests(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn count(&self) -> usize {
        self.requests().len()
    }
}

impl Drop for FeedbackServer {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_full_request(stream: &mut std::net::TcpStream) -> Option<String> {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 1024];
    let header_end;
    loop {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        bytes.extend_from_slice(&chunk[..read]);
        if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            header_end = position + 4;
            break;
        }
    }
    let headers = String::from_utf8_lossy(&bytes[..header_end]).to_string();
    let content_length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    let total = header_end + content_length;
    while bytes.len() < total {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    Some(String::from_utf8_lossy(&bytes).to_string())
}

fn feedback_body(request: &str) -> String {
    request
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_string())
        .unwrap_or_default()
}

fn form_value(body: &str, key: &str) -> Option<String> {
    body.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        (name == key).then(|| percent_decode(value))
    })
}

fn form_names(body: &str) -> Vec<String> {
    body.split('&')
        .filter_map(|pair| pair.split_once('=').map(|(name, _)| name.to_string()))
        .collect()
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("");
                if let Ok(byte) = u8::from_str_radix(hex, 16) {
                    out.push(byte);
                    index += 3;
                } else {
                    out.push(bytes[index]);
                    index += 1;
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn wait_for_feedback(harness: &mut Harness<'_, App>, timeout_ms: u64) {
    harness.run_steps(1);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while harness.state().feedback.sending() {
        harness.step();
        assert!(
            Instant::now() < deadline,
            "the feedback send did not finish: {:?}",
            harness.state().feedback.error
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    harness.run_steps(3);
}

fn fill_feedback(harness: &mut Harness<'_, App>, message: &str, stars: u8) {
    harness.get_by_label(&format!("{stars} stars")).click();
    harness.run_steps(2);
    replace_text(harness, "Message", message);
    replace_text(harness, "Email (optional)", "alex@example.com");
}

fn wait_for_jobs(harness: &mut Harness<'_, App>, timeout_ms: u64) {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        harness.step();
        if harness.state().jobs.is_empty() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "a background job did not finish within {timeout_ms} ms"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    harness.run_steps(2);
}

/// Focus a text field, select everything, and type over it like a user would.
/// (Text goes in as a text-input event, like an IME commit, so the selection is
/// replaced; kittest's `type_text` would refocus and drop the selection.)
fn replace_text(harness: &mut Harness<'_, App>, label: &str, text: &str) {
    {
        harness.get_by_label(label).focus();
    }
    harness.run_steps(2);
    harness.press_key_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    harness.run_steps(2);
    harness
        .input_mut()
        .events
        .push(egui::Event::Text(text.to_string()));
    harness.run_steps(2);
}

fn label_center(harness: &Harness<'_, App>, label: &str) -> egui::Pos2 {
    let (x0, y0, x1, y1) = bounds(harness, label);
    egui::pos2((x0 + x1) / 2.0, (y0 + y1) / 2.0)
}

fn pointer_click(harness: &mut Harness<'_, App>, at: egui::Pos2, button: egui::PointerButton) {
    for pressed in [true, false] {
        harness.input_mut().events.push(egui::Event::PointerButton {
            pos: at,
            button,
            pressed,
            modifiers: egui::Modifiers::default(),
        });
        harness.run_steps(1);
    }
}

fn hover_label(harness: &mut Harness<'_, App>, label: &str) -> egui::Pos2 {
    let at = label_center(harness, label);
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(at));
    harness.run_steps(1);
    at
}

fn click_label_with(harness: &mut Harness<'_, App>, label: &str, button: egui::PointerButton) {
    let at = hover_label(harness, label);
    pointer_click(harness, at, button);
    harness.run_steps(2);
}

fn viewport_commands(harness: &Harness<'_, App>) -> Vec<egui::ViewportCommand> {
    harness
        .output()
        .viewport_output
        .get(&egui::ViewportId::ROOT)
        .map(|output| output.commands.clone())
        .unwrap_or_default()
}

/// Click a title-bar control with the same pointer events the native backend
/// delivers, not an accesskit action that could bypass hit-testing.
fn click_window_control(harness: &mut Harness<'_, App>, label: &str) -> Vec<egui::ViewportCommand> {
    let at = hover_label(harness, label);
    pointer_click(harness, at, egui::PointerButton::Primary);
    viewport_commands(harness)
}

fn request_viewport_close(harness: &mut Harness<'_, App>) {
    harness
        .input_mut()
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .events = vec![egui::ViewportEvent::Close];
    harness.run_steps(1);
}

fn secondary_click_label(harness: &mut Harness<'_, App>, label: &str) {
    click_label_with(harness, label, egui::PointerButton::Secondary);
    harness.run_steps(2);
}

/// Context menus reuse the toolbar/header words. The menu is the matching node
/// that renders at or below the row it belongs to.
fn click_menu_item(harness: &mut Harness<'_, App>, label: &str, row: Bounds) {
    let node = harness
        .get_all_by_label(label)
        .filter(|node| {
            node.raw_bounds()
                .is_some_and(|bounds| bounds.y0 as f32 >= row.1 - 1.0)
        })
        .max_by(|a, b| {
            a.raw_bounds()
                .map_or(0.0, |bounds| bounds.y0 as f32)
                .total_cmp(&b.raw_bounds().map_or(0.0, |bounds| bounds.y0 as f32))
        })
        .unwrap_or_else(|| panic!("no menu item {label:?} below the row"));
    node.click();
    harness.run_steps(2);
}

fn double_click_label_with_gap(harness: &mut Harness<'_, App>, label: &str, gap_steps: usize) {
    let at = hover_label(harness, label);
    pointer_click(harness, at, egui::PointerButton::Primary);
    harness.run_steps(gap_steps);
    pointer_click(harness, at, egui::PointerButton::Primary);
    harness.run_steps(2);
}

fn double_click_label(harness: &mut Harness<'_, App>, label: &str) {
    double_click_label_with_gap(harness, label, 0);
}

fn triple_click_label(harness: &mut Harness<'_, App>, label: &str) {
    let at = hover_label(harness, label);
    for _ in 0..3 {
        pointer_click(harness, at, egui::PointerButton::Primary);
    }
    harness.run_steps(2);
}

/// Wheel-scroll at a point, then let egui's smooth scrolling settle.
fn scroll(harness: &mut Harness<'_, App>, at: egui::Pos2, delta_y: f32) {
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(at));
    for _ in 0..6 {
        harness.input_mut().events.push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, delta_y),
            modifiers: egui::Modifiers::default(),
        });
    }
    harness.run_steps(8);
}

/// Scroll a label to a screen position and wait for smooth scrolling to stop.
/// A plain wheel scroll can keep gliding after its last input frame, which
/// makes a snapshot disagree with the bounds checked just before it.
fn scroll_label_to(harness: &mut Harness<'_, App>, label: &str, y: f32) {
    for _ in 0..3 {
        let current = widest_bounds(harness, label).1;
        let delta = current - y;
        if delta.abs() < 2.0 {
            break;
        }
        scroll(harness, egui::pos2(600.0, 480.0), -delta / 6.0);
    }
    harness.run_steps(10);
}

/// Runs frames until `done` holds, failing loudly on timeout.
fn wait_until(
    harness: &mut Harness<'_, App>,
    timeout: Duration,
    mut done: impl FnMut(&Harness<'_, App>) -> bool,
) {
    let deadline = Instant::now() + timeout;
    loop {
        harness.step();
        if done(harness) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "condition was not met within {timeout:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Whether an OS process with this id is still alive.
fn pid_alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        let script = format!(
            "if (Get-Process -Id {pid} -ErrorAction SilentlyContinue) {{ exit 0 }} else {{ exit 1 }}"
        );
        std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .status()
            .map(|status| status.success())
            .unwrap_or(true)
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .map(|status| status.success())
            .unwrap_or(true)
    }
}

fn console_text(harness: &Harness<'_, App>, id: &str) -> String {
    harness
        .state()
        .runtimes
        .get(id)
        .map(|rt| {
            rt.cache
                .logs
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------- tests

#[test]
fn title_bar_has_its_own_controls_without_stealing_header_buttons() {
    let _guard = serial();
    let _scratch = scratch();
    let mut harness = harness(make_app(&egui::Context::default(), Vec::new()));

    for label in [
        "CRAFTHOST",
        "Minecraft server manager",
        "Open CLI",
        "Minimize window",
        "Maximize window",
        "Close window",
    ] {
        assert!(
            harness.query_by_label(label).is_some(),
            "the title bar should expose {label}"
        );
    }

    // The drag surface covers the strip; a real header button must still win
    // the click and open the app-level settings window.
    let settings = hover_label(&mut harness, "Crafthost settings");
    pointer_click(&mut harness, settings, egui::PointerButton::Primary);
    harness.run_steps(2);
    assert!(harness.query_by_label("Updates").is_some());
}

#[test]
fn sidebar_row_is_one_full_width_click_target() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("sidebar-hit-target");
    let cfg = server_config("sidebar-hit-target", "Edge target", &dir);
    let mut harness = harness(make_app(&egui::Context::default(), vec![cfg]));
    harness.run_steps(2);

    let (x0, y0, x1, y1) = bounds(&harness, "Open Edge target");
    assert!(
        x1 - x0 > 200.0 && y1 - y0 >= theme::MIN_HIT_SIZE,
        "the row must expose one large target, got {:?}",
        (x0, y0, x1, y1)
    );
    // The visible label ends well before x1. A click in the empty right half
    // of the same painted row must still select the server.
    let at = egui::pos2(x1 - 8.0, (y0 + y1) / 2.0);
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(at));
    pointer_click(&mut harness, at, egui::PointerButton::Primary);
    harness.run_steps(2);
    assert_eq!(
        harness.state().selected.as_deref(),
        Some("sidebar-hit-target"),
        "the whole painted row must react, not only the text"
    );
}

#[test]
fn top_bar_keeps_fixed_height_and_even_spacing() {
    let _guard = serial();
    let _scratch = scratch();

    assert_eq!(crafthost::ui::title_bar::HEIGHT, 44.0);
    assert_eq!(crafthost::ui::title_bar::ITEM_HEIGHT, 30.0);
    assert_eq!(crafthost::ui::title_bar::ITEM_GAP, 6.0);

    let mut small = harness_sized(top_bar_app(Vec::new()), egui::vec2(1020.0, 640.0));
    small.run_steps(3);
    let image = snapshot_sized(&mut small, "09d-top-bar-min", 1020, 640);
    assert_top_bar_pixels(&image, "top bar at 1020x640");

    let logo = bounds(&small, "Crafthost logo");
    let brand = bounds(&small, "CRAFTHOST");
    let settings = bounds(&small, "Crafthost settings");
    let notifications = bounds(&small, "Notifications");
    let cli = bounds(&small, "Open CLI");
    let runtimes = bounds(&small, "3 runtimes");
    let node = bounds(&small, "Local node");
    let java = bounds(&small, "Java 25");
    let minimize = bounds(&small, "Minimize window");
    let maximize = bounds(&small, "Maximize window");
    let close = bounds(&small, "Close window");
    for (name, rect) in [
        ("logo", logo),
        ("brand", brand),
        ("settings", settings),
        ("notifications", notifications),
        ("cli", cli),
        ("runtimes", runtimes),
        ("node", node),
        ("java", java),
        ("minimize", minimize),
        ("maximize", maximize),
        ("close", close),
    ] {
        assert_inside("top bar at 1020x640", name, rect, (0.0, 0.0, 1020.0, 640.0));
        let center = (rect.1 + rect.3) / 2.0;
        assert!(
            (center - 22.0).abs() <= 1.0,
            "{name} is not vertically centred: {rect:?}"
        );
    }
    assert_gap("logo to brand", logo.2, brand.0, 6.0);
    // The chip label sits 8 px inside its frame, so the frame gap is 6 px.
    assert_gap(
        "settings to notifications",
        notifications.2,
        settings.0,
        6.0,
    );
    assert_gap("notifications to CLI", cli.2, notifications.0, 6.0);
    assert_gap("CLI to Java chip", java.2, cli.0, 13.0);
    assert_gap("runtimes to Java chip", runtimes.2, java.0, 13.0);
    assert_gap("settings to minimize", settings.2, minimize.0, 6.0);
    assert_gap("minimize to maximize", minimize.2, maximize.0, 6.0);
    assert_gap("maximize to close", maximize.2, close.0, 6.0);
    for (name, rect) in [
        ("minimize", minimize),
        ("maximize", maximize),
        ("close", close),
    ] {
        assert!(
            (rect.3 - rect.1 - 30.0).abs() <= 0.5,
            "{name} is not 30 px high: {rect:?}"
        );
    }
    assert!(
        (logo.0 - 12.0).abs() <= 0.5,
        "left side padding is not 12 px: {logo:?}"
    );
    assert!(
        (close.2 - (1020.0 - 12.0)).abs() <= 0.5,
        "right side padding is not 12 px: {close:?}"
    );
    assert!(
        small.query_by_label("Minecraft server manager").is_none(),
        "the subtitle must stay hidden at the minimum width"
    );

    let mut wide = harness_sized(top_bar_app(Vec::new()), egui::vec2(1280.0, 820.0));
    wide.run_steps(3);
    let image = render(&mut wide);
    assert_top_bar_pixels(&image, "top bar at 1280x820");

    let logo = bounds(&wide, "Crafthost logo");
    let brand = bounds(&wide, "CRAFTHOST");
    let subtitle = bounds(&wide, "Minecraft server manager");
    let settings = bounds(&wide, "Crafthost settings");
    let notifications = bounds(&wide, "Notifications");
    let cli = bounds(&wide, "Open CLI");
    let minimize = bounds(&wide, "Minimize window");
    let close = bounds(&wide, "Close window");
    for (name, rect) in [
        ("logo", logo),
        ("brand", brand),
        ("subtitle", subtitle),
        ("settings", settings),
        ("notifications", notifications),
        ("cli", cli),
        ("minimize", minimize),
        ("close", close),
    ] {
        assert_inside("top bar at 1280x820", name, rect, (0.0, 0.0, 1280.0, 820.0));
        let center = (rect.1 + rect.3) / 2.0;
        assert!(
            (center - 22.0).abs() <= 1.0,
            "{name} is not vertically centred: {rect:?}"
        );
    }
    assert_gap("logo to brand", logo.2, brand.0, 6.0);
    assert_gap("brand to subtitle", brand.2, subtitle.0, 6.0);
    assert_gap(
        "settings to notifications",
        notifications.2,
        settings.0,
        6.0,
    );
    assert_gap("notifications to CLI", cli.2, notifications.0, 6.0);
    assert_gap("settings to minimize", settings.2, minimize.0, 6.0);
    assert!(
        (logo.0 - 12.0).abs() <= 0.5,
        "left side padding is not 12 px: {logo:?}"
    );
    assert!(
        (close.2 - (1280.0 - 12.0)).abs() <= 0.5,
        "right side padding is not 12 px: {close:?}"
    );

    // A second content state: no Java and an install action.
    let mut no_java = make_app(&egui::Context::default(), Vec::new());
    no_java.java_list.clear();
    no_java.java_runtimes.clear();
    let mut no_java = harness_sized(no_java, egui::vec2(1020.0, 640.0));
    no_java.run_steps(3);
    let image = render(&mut no_java);
    assert_top_bar_pixels(&image, "top bar without Java at 1020x640");
    for label in [
        "No Java installed",
        "Install Java 25",
        "Crafthost settings",
        "Minimize window",
    ] {
        let rect = bounds(&no_java, label);
        assert_inside(
            "top bar without Java",
            label,
            rect,
            (0.0, 0.0, 1020.0, 640.0),
        );
        let center = (rect.1 + rect.3) / 2.0;
        assert!(
            (center - 22.0).abs() <= 1.0,
            "{label} is not vertically centred without Java: {rect:?}"
        );
    }

    // The strip must not move when the server tab changes.
    let dir = server_dir("top-bar-tabs");
    let cfg = server_config("top-bar-tabs", "Top Bar Tabs", &dir);
    let mut tabs = harness_sized(top_bar_app(vec![cfg]), egui::vec2(1020.0, 640.0));
    tabs.run_steps(3);
    let base_settings = bounds(&tabs, "Crafthost settings");
    let base_minimize = bounds(&tabs, "Minimize window");
    for tab in ["Console", "Files", "Settings"] {
        tabs.get_by_label(tab).click();
        tabs.run_steps(2);
        assert_eq!(
            bounds(&tabs, "Crafthost settings"),
            base_settings,
            "the top bar moved on the {tab} tab"
        );
        assert_eq!(
            bounds(&tabs, "Minimize window"),
            base_minimize,
            "the window controls moved on the {tab} tab"
        );
        let image = render(&mut tabs);
        assert_top_bar_pixels(&image, &format!("top bar on the {tab} tab"));
    }
}

#[test]
fn title_bar_controls_request_minimize_maximize_restore_and_close() {
    let _guard = serial();
    let _scratch = scratch();
    let mut harness = harness(make_app(&egui::Context::default(), Vec::new()));

    let commands = click_window_control(&mut harness, "Minimize window");
    assert_eq!(
        commands,
        vec![egui::ViewportCommand::Minimized(true)],
        "the minimize button must request exactly a minimize"
    );

    let commands = click_window_control(&mut harness, "Maximize window");
    assert_eq!(
        commands,
        vec![egui::ViewportCommand::Maximized(true)],
        "the maximize button must request exactly maximize"
    );

    harness
        .input_mut()
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .maximized = Some(true);
    harness.run_steps(1);
    let commands = click_window_control(&mut harness, "Restore window");
    assert_eq!(
        commands,
        vec![egui::ViewportCommand::Maximized(false)],
        "clicking maximize again must request exactly restore"
    );
    // The native backend applies the restore request; mirror that before the
    // next frame so the control is tested in the restored state.
    harness
        .input_mut()
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .maximized = Some(false);
    harness.run_steps(1);
    assert!(
        harness.query_by_label("Maximize window").is_some(),
        "after restore the button must return to its maximize label"
    );

    let commands = click_window_control(&mut harness, "Close window");
    assert_eq!(
        commands,
        vec![egui::ViewportCommand::Close],
        "the close button must request the normal viewport close, not an exit"
    );
}

#[test]
fn title_bar_close_reaches_the_close_path_without_servers() {
    let _guard = serial();
    let _scratch = scratch();
    let mut harness = harness(make_app(&egui::Context::default(), Vec::new()));

    assert_eq!(
        click_window_control(&mut harness, "Close window"),
        vec![egui::ViewportCommand::Close]
    );
    request_viewport_close(&mut harness);
    let commands = viewport_commands(&harness);
    assert!(
        commands.is_empty(),
        "a close with no live server must pass without extra viewport requests: {commands:?}"
    );
}

#[test]
fn title_bar_close_with_a_running_server_keeps_it_running() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("close-running");
    let mut app = make_app(
        &egui::Context::default(),
        vec![server_config("close-running", "Close Running", &dir)],
    );
    app.runtime("close-running").shared.lock().status = Status::Running;
    let mut harness = harness(app);

    assert_eq!(
        click_window_control(&mut harness, "Close window"),
        vec![egui::ViewportCommand::Close]
    );
    request_viewport_close(&mut harness);
    let commands = viewport_commands(&harness);
    assert!(
        !commands.contains(&egui::ViewportCommand::CancelClose),
        "a running server must not hold the window open: {commands:?}"
    );
    assert_eq!(
        harness.state().live_status_of("close-running"),
        Status::Running,
        "closing the window must not stop the server"
    );
    assert!(
        !harness.state().runtimes["close-running"]
            .shared
            .lock()
            .user_stopped,
        "closing must not send the server a stop"
    );
}

#[test]
fn close_is_refused_only_while_a_blocking_job_is_running() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("close-blocked");
    let mut app = make_app(
        &egui::Context::default(),
        vec![server_config("close-blocked", "Blocked Server", &dir)],
    );
    app.runtime("close-blocked").shared.lock().status = Status::Running;
    let mut harness = harness(app);

    let job = running_job(
        Some("close-blocked"),
        Some(&dir),
        JobKind::Restore {
            server_id: "close-blocked".to_string(),
            archive_name: "backup.zip".to_string(),
        },
    );
    harness.state_mut().jobs.push(job);
    request_viewport_close(&mut harness);
    let commands = viewport_commands(&harness);
    assert_eq!(
        commands,
        vec![egui::ViewportCommand::CancelClose],
        "a restore must keep the window open, but not for the server"
    );
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.error && toast.text.contains("restore or migration")),
        "the refused close should name the blocking work"
    );
    assert_eq!(
        harness.state().live_status_of("close-blocked"),
        Status::Running,
        "even a refused close must not stop the server"
    );
}

#[cfg(windows)]
#[test]
fn update_on_exit_leaves_running_servers_alone() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("update-on-exit");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("update-on-exit", "Still Running", &dir)],
    );
    app.runtime("update-on-exit").shared.lock().status = Status::Running;
    app.update.ready = Some(PathBuf::from("verified-update.exe"));

    app.request_update_on_exit();

    assert!(app.update.pending_on_exit);
    assert_eq!(
        app.live_status_of("update-on-exit"),
        Status::Running,
        "deferring an update must not stop a running server"
    );
    assert!(
        app.toasts
            .iter()
            .any(|toast| toast.text.contains("Running servers keep running")),
        "the deferred update should say that servers stay up: {:?}",
        app.toasts
            .iter()
            .map(|toast| &toast.text)
            .collect::<Vec<_>>()
    );
}

#[test]
fn maximized_title_drag_and_double_click_request_the_expected_viewport_actions() {
    let _guard = serial();
    let _scratch = scratch();
    let mut harness = harness(make_app(&egui::Context::default(), Vec::new()));
    harness
        .input_mut()
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .maximized = Some(true);
    harness.run_steps(1);

    let start = egui::pos2(500.0, 40.0);
    let end = egui::pos2(540.0, 40.0);
    let mut commands = Vec::new();
    for event in [
        egui::Event::PointerMoved(start),
        egui::Event::PointerButton {
            pos: start,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        },
        egui::Event::PointerMoved(end),
    ] {
        harness.input_mut().events.push(event);
        harness.run_steps(1);
        commands.extend(viewport_commands(&harness));
    }
    assert!(
        commands.contains(&egui::ViewportCommand::StartDrag),
        "dragging a maximized title bar must request the OS restore-and-move path: {commands:?}"
    );
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: end,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::default(),
    });
    harness.run_steps(1);

    let mut commands = Vec::new();
    for _ in 0..2 {
        harness
            .input_mut()
            .events
            .push(egui::Event::PointerMoved(start));
        harness.run_steps(1);
        for pressed in [true, false] {
            harness.input_mut().events.push(egui::Event::PointerButton {
                pos: start,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::default(),
            });
            harness.run_steps(1);
        }
        commands.extend(viewport_commands(&harness));
    }
    assert!(
        commands.contains(&egui::ViewportCommand::Maximized(false)),
        "double-clicking a maximized title bar must request restore: {commands:?}"
    );
}

#[test]
fn resize_edges_request_all_eight_directions_and_none_when_maximized() {
    let _guard = serial();
    let _scratch = scratch();
    let mut harness = harness(make_app(&egui::Context::default(), Vec::new()));
    let rect = harness.ctx.screen_rect();
    let cases = [
        (
            egui::pos2(rect.left() + 1.0, rect.center().y),
            egui::viewport::ResizeDirection::West,
        ),
        (
            egui::pos2(rect.right() - 1.0, rect.center().y),
            egui::viewport::ResizeDirection::East,
        ),
        (
            egui::pos2(rect.center().x, rect.top() + 1.0),
            egui::viewport::ResizeDirection::North,
        ),
        (
            egui::pos2(rect.center().x, rect.bottom() - 1.0),
            egui::viewport::ResizeDirection::South,
        ),
        (
            egui::pos2(rect.left() + 1.0, rect.top() + 1.0),
            egui::viewport::ResizeDirection::NorthWest,
        ),
        (
            egui::pos2(rect.right() - 1.0, rect.top() + 1.0),
            egui::viewport::ResizeDirection::NorthEast,
        ),
        (
            egui::pos2(rect.left() + 1.0, rect.bottom() - 1.0),
            egui::viewport::ResizeDirection::SouthWest,
        ),
        (
            egui::pos2(rect.right() - 1.0, rect.bottom() - 1.0),
            egui::viewport::ResizeDirection::SouthEast,
        ),
    ];
    for (at, direction) in cases {
        harness
            .input_mut()
            .events
            .push(egui::Event::PointerMoved(at));
        harness.input_mut().events.push(egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        });
        harness.run_steps(1);
        assert_eq!(
            viewport_commands(&harness),
            vec![egui::ViewportCommand::BeginResize(direction)],
            "the {direction:?} edge must request its matching resize"
        );
        harness.input_mut().events.push(egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        });
        harness
            .input_mut()
            .events
            .push(egui::Event::PointerMoved(rect.center()));
        harness.run_steps(1);
    }

    harness
        .input_mut()
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .maximized = Some(true);
    harness.run_steps(1);
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(rect.left_top()));
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: rect.left_top(),
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::default(),
    });
    harness.run_steps(1);
    assert!(
        !viewport_commands(&harness)
            .iter()
            .any(|command| matches!(command, egui::ViewportCommand::BeginResize(_))),
        "a maximized window must not start a resize from its edge"
    );
}

#[test]
fn a_crowded_minimum_title_bar_drops_the_toast_before_it_collides() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.java_list = vec![
        JavaInstall {
            path: "java21".to_string(),
            version: Some("21.0.1".to_string()),
        },
        JavaInstall {
            path: "java17".to_string(),
            version: Some("17.0.1".to_string()),
        },
    ];
    let toast_text =
        "Backup completed with a deliberately long status message that must not overlap the brand"
            .to_string();
    app.toasts.push(Toast {
        text: toast_text.clone(),
        error: false,
        until: f64::MAX,
    });
    let mut harness = harness_sized(app, egui::vec2(1020.0, 640.0));
    harness.run_steps(3);

    let brand = bounds(&harness, "CRAFTHOST");
    let settings = bounds(&harness, "Crafthost settings");
    assert!(
        brand.2 <= settings.0,
        "the crowded header must not overlap the brand: {brand:?} vs {settings:?}"
    );
    if let Some(toast) = harness.query_by_label(&toast_text) {
        let toast = toast.raw_bounds().expect("toast bounds");
        assert!(
            toast.x0 as f32 >= brand.2,
            "a shown toast must stay right of the brand: {toast:?} vs {brand:?}"
        );
    }
}

#[test]
fn empty_state_and_new_server_dialog() {
    let _guard = serial();
    let _scratch = scratch();

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.version_list = vec![VersionEntry {
        id: "1.21.4".to_string(),
        kind: "release".to_string(),
        url: String::new(),
    }];
    app.releases = vec!["1.21.4".to_string()];
    let mut harness = harness(app);

    snapshot(&mut harness, "01-empty-state");
    assert_inside(
        "empty state",
        "headline",
        bounds(&harness, "No servers yet"),
        screen(),
    );
    let start_steps = "Start here:\n1. Click Create a server.\n2. Pick a Minecraft version and a folder.\n3. Click Start. Crafthost downloads Java and the server jar for you.";
    assert!(
        harness.query_by_label(start_steps).is_some(),
        "the empty state must say what to do first"
    );

    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    assert!(
        harness.state().new.open,
        "the new-server dialog should open"
    );
    // Keep the committed snapshot free of this build machine's profile name.
    harness.state_mut().new.dir = r"C:\Crafthost-tests\servers\my-minecraft-server".to_string();
    harness.run_steps(2);
    assert_eq!(
        harness.state().new.version,
        "1.21.4",
        "the newest stable release should be selected by default"
    );

    snapshot(&mut harness, "02-new-server-dialog");
    bounds(&harness, "Server name");
    bounds(&harness, "Server folder");
    assert_inside(
        "new server dialog",
        "dialog title",
        bounds(&harness, "New Minecraft server"),
        screen(),
    );
    assert_inside(
        "new server dialog",
        "create button",
        bounds(&harness, "Create server"),
        screen(),
    );

    // Fill the form through the widgets, replacing the suggested values.
    let target = ui_root().join("servers").join("created-by-dialog");
    let _ = fs::remove_dir_all(&target);

    replace_text(&mut harness, "Server name", "Dialog Server");
    assert_eq!(
        harness.state().new.name,
        "Dialog Server",
        "typing into the name field should replace the suggestion"
    );

    let target_text = target.to_string_lossy().replace('\\', "/");
    replace_text(&mut harness, "Server folder", &target_text);
    assert_eq!(
        harness.state().new.dir.replace('\\', "/"),
        target_text,
        "typing into the folder field should be kept"
    );

    // Pick the version from the combo (found by role: its accessible name is the label).
    harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Minecraft version")
        .click();
    harness.run_steps(2);
    harness
        .get_all_by_label("1.21.4")
        .last()
        .expect("version option in the popup")
        .click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().new.version,
        "1.21.4",
        "choosing a version in the combo should reach the form state"
    );
    // Creation now requires an available version and starts its normal
    // download. Point it at a loopback metadata/jar server so this stays fast
    // and never touches Mojang.
    let (metadata_url, server) = tiny_migration_server();
    harness.state_mut().version_list = vec![VersionEntry {
        id: "1.21.4".to_string(),
        kind: "release".to_string(),
        url: metadata_url,
    }];
    harness.state_mut().releases = vec!["1.21.4".to_string()];
    harness.run_steps(1);

    harness.get_by_label("Create server").click();
    harness.run_steps(2);
    wait_for_jobs(&mut harness, 10_000);
    server.join().unwrap();

    let state = harness.state();
    assert_eq!(
        state.cfg.servers.len(),
        1,
        "creating through the dialog should add a server"
    );
    assert_eq!(
        state.cfg.servers[0].name, "Dialog Server",
        "the name typed into the form should be kept"
    );
    assert_eq!(
        state.cfg.servers[0].dir.canonicalize().unwrap(),
        target.canonicalize().unwrap(),
        "the folder typed into the form should be kept"
    );
    assert!(target.exists(), "the server folder should be created");
    assert!(
        target.join("server.jar").is_file(),
        "the loopback jar download should publish server.jar"
    );
    assert!(
        state.jobs.is_empty(),
        "the loopback jar download should settle before the assertions"
    );
    assert_eq!(
        state.selected.as_deref(),
        Some(state.cfg.servers[0].id.as_str())
    );

    snapshot(&mut harness, "03-first-server");

    // The next New-server form starts clean instead of pre-filling the folder
    // that was just created (it now exists and is not empty).
    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    assert!(
        harness.state().new.name.starts_with("My Minecraft server"),
        "the form should not reuse the name of the server just created, got {:?}",
        harness.state().new.name
    );
    assert!(
        !harness.state().new.dir.is_empty(),
        "the suggested folder must follow the default name"
    );
    harness.get_by_label("Cancel").click();
    harness.run_steps(2);
}

#[test]
fn a_server_created_by_the_cli_appears_without_a_restart() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, Vec::new());
    let mut harness = harness(app);
    harness.run_steps(1);
    assert!(harness.state().cfg.servers.is_empty());

    // The CLI loads the config, adds its server and atomically saves the file.
    let dir = ui_root().join("servers").join("from-the-cli");
    let mut cli = AppConfig::default();
    cli.servers
        .push(ServerConfig::new("From the CLI", dir.clone()));
    cli.try_save().expect("the CLI saves config.json");

    // The watcher thread checks the file twice a second and wakes the window.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while harness.state().cfg.servers.is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the desktop did not reload config.json"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
        harness.run_steps(1);
    }
    let state = harness.state();
    assert_eq!(
        state.cfg.servers.len(),
        1,
        "the desktop must reload config.json without a restart"
    );
    assert_eq!(state.cfg.servers[0].name, "From the CLI");
    assert!(
        state.cfg.servers[0].dir == dir,
        "the CLI entry must be kept exactly as written"
    );
    assert!(
        harness.get_all_by_label("From the CLI").last().is_some(),
        "the desktop server list must show the CLI server"
    );

    // Deleting in the CLI removes the entry from the open window too.
    AppConfig::default()
        .try_save()
        .expect("the CLI saves the empty list");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !harness.state().cfg.servers.is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the desktop did not drop a server removed by the CLI"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
        harness.run_steps(1);
    }
    let state = harness.state();
    assert!(
        state.cfg.servers.is_empty(),
        "a server removed by the CLI must leave the desktop list"
    );
    assert!(
        state.selected.is_none(),
        "the removed server cannot stay selected"
    );
}

#[test]
fn a_second_server_from_the_menu_gets_a_unique_name_and_folder() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let first_dir = server_dir("my-minecraft-server");
    let app = make_app(
        &ctx,
        vec![ServerConfig::new("My Minecraft server", first_dir)],
    );
    let mut harness = harness(app);

    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    let suggested = harness.state().new.name.clone();
    let suggested_dir = harness.state().new.dir.clone();
    assert_ne!(
        suggested, "My Minecraft server",
        "a taken default name must not be suggested again"
    );
    assert!(
        suggested.starts_with("My Minecraft server "),
        "the next free default keeps a readable name, got {suggested:?}"
    );
    assert!(
        suggested_dir.ends_with("-2"),
        "the folder must follow the unique name, got {suggested_dir:?}"
    );

    // Point the create at the scratch root; the suggested path is still the
    // owner's Documents folder, which a test must never create.
    let target = ui_root().join("servers").join("second-from-menu");
    let _ = fs::remove_dir_all(&target);
    harness.state_mut().new.dir = target.to_string_lossy().to_string();
    let (metadata_url, server) = tiny_migration_server();
    harness.state_mut().version_list = vec![VersionEntry {
        id: "1.21.4".to_string(),
        kind: "release".to_string(),
        url: metadata_url,
    }];
    harness.state_mut().releases = vec!["1.21.4".to_string()];
    harness.run_steps(1);

    harness.get_by_label("Create server").click();
    harness.run_steps(2);
    wait_for_jobs(&mut harness, 10_000);
    server.join().unwrap();

    let state = harness.state();
    assert_eq!(
        state.cfg.servers.len(),
        2,
        "the menu must create a second server instead of refusing the default"
    );
    assert_eq!(state.cfg.servers[1].name, suggested);
    assert_eq!(state.cfg.servers[1].dir, target);
}

fn create_server_through_new_dialog(
    harness: &mut Harness<'_, App>,
    name: &str,
    folder: &str,
    preset: Option<ServerPreset>,
) -> PathBuf {
    let dir = ui_root().join("servers").join(folder);
    let _ = fs::remove_dir_all(&dir);

    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    replace_text(harness, "Server name", name);
    let dir_text = dir.to_string_lossy().replace('\\', "/");
    replace_text(harness, "Server folder", &dir_text);

    if let Some(preset) = preset {
        harness
            .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Gameplay preset")
            .click();
        harness.run_steps(2);
        let option = format!("{} - {}", preset.label(), preset.tagline());
        harness
            .get_all_by_label(&option)
            .last()
            .unwrap_or_else(|| panic!("{option} should be offered in the New Server dialog"))
            .click();
        harness.run_steps(2);
        assert_eq!(
            harness.state().new.preset,
            Some(preset),
            "choosing a server type should reach the creation form"
        );
    }

    // Creation requires an available version and starts its normal download.
    // Serve a valid tiny jar over loopback so the helper exercises the real
    // one-click path without touching Mojang.
    let (metadata_url, server) = tiny_migration_server();
    harness.state_mut().new.version = "1.21.4".to_string();
    harness.state_mut().version_list = vec![VersionEntry {
        id: "1.21.4".to_string(),
        kind: "release".to_string(),
        url: metadata_url,
    }];
    harness.state_mut().releases = vec!["1.21.4".to_string()];
    harness.run_steps(1);

    harness.get_by_label("Create server").click();
    harness.run_steps(2);
    wait_for_jobs(harness, 10_000);
    server.join().unwrap();
    let created = harness
        .state()
        .cfg
        .servers
        .last()
        .expect("the dialog should create a server");
    assert_eq!(created.name, name);
    assert_eq!(created.dir, dir);
    dir
}

#[test]
fn create_server_is_disabled_until_a_version_is_available() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.new.version.clear();
    app.releases.clear();
    app.version_list.clear();
    let mut harness = harness(app);
    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    harness.state_mut().new.version.clear();
    harness.state_mut().releases.clear();
    harness.state_mut().version_list.clear();
    harness.run_steps(2);

    assert!(
        harness.get_by_label("Create server").is_disabled(),
        "Create server must not be clickable without an available version"
    );
    assert!(harness
        .query_by_label("Choose an available Minecraft version to enable Create server.")
        .is_some());
    assert!(harness.state().cfg.servers.is_empty());
    assert!(harness.state().jobs.is_empty());
}

#[test]
fn new_server_without_preset_leaves_properties_default() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, Vec::new());
    let mut harness = harness(app);

    let dir =
        create_server_through_new_dialog(&mut harness, "Vanilla creation", "new-vanilla", None);
    assert!(dir.join("server.properties").is_file());
    let props = Properties::load(&dir);
    assert!(
        props.port() >= 1024,
        "a usable port is chosen automatically"
    );
    assert!(
        props.get_or("motd", "").contains("Vanilla creation"),
        "the MOTD is derived from the server name"
    );
    assert_eq!(props.get_or("level-name", ""), "vanilla-creation");
    assert_eq!(props.get_or("max-players", ""), "20");
    assert_eq!(props.get_or("level-seed", ""), "");
    assert!(!props.get_bool("white-list", false));
    assert_eq!(props.get_or("gamemode", ""), "");
}

#[test]
fn new_server_defaults_and_busy_port_are_handled_in_the_dialog() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, Vec::new());
    let mut harness = harness(app);

    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    let form = &harness.state().new;
    assert!(form.port >= 1024, "a usable port should be selected");
    assert_eq!(form.players, 20);
    assert_eq!(form.ram, 4096);
    assert!(form.start_after_create);
    assert!(!form.invite_friends);
    assert!(
        !form.experimental,
        "snapshots/pre-releases must stay opt-in by default"
    );
    assert!(!form.geyser, "Geyser is an optional add-on");
    assert_eq!(form.bedrock_port, 19132);
    let free_port_label = format!("Port {} is free.", form.port);
    harness.get_by_label(&free_port_label);

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = listener.local_addr().unwrap().port();
    let target = ui_root().join("servers").join("busy-port");
    let _ = fs::remove_dir_all(&target);
    harness.state_mut().new.port = busy;
    harness.state_mut().new.port_auto = false;
    harness.state_mut().new.name = "Busy port".to_string();
    harness.state_mut().new.dir = target.to_string_lossy().to_string();
    harness.run_steps(1);
    harness.get_by_label("Create server").click();
    harness.run_steps(2);
    assert!(harness.state().cfg.servers.is_empty());
    assert!(!target.exists(), "a busy port must not create a folder");
    assert!(
        harness.state().toasts.iter().any(|toast| {
            toast.error && toast.text.contains(&busy.to_string()) && toast.text.contains("in use")
        }),
        "the warning should name the busy port: {:?}",
        harness
            .state()
            .toasts
            .iter()
            .map(|toast| &toast.text)
            .collect::<Vec<_>>()
    );
}

#[test]
fn paper_and_fabric_are_first_class_creation_options_with_java_guidance() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.java_list.clear();
    let mut harness = harness(app);
    harness.get_by_label("+ New server").click();
    harness.run_steps(2);

    harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Server software")
        .click();
    harness.run_steps(2);
    harness.get_all_by_label("Paper").last().unwrap().click();
    harness.run_steps(2);
    assert_eq!(harness.state().new.server_type, ServerFlavor::Paper);
    assert!(!harness.state().new.server_type.needs_loader());
    harness.get_by_label("Install Java 21 automatically");

    harness.state_mut().new.server_type = ServerFlavor::Fabric;
    harness.run_steps(2);
    assert_eq!(harness.state().new.server_type, ServerFlavor::Fabric);
    // Fabric has no Java installer, but it still needs a runtime to launch; the
    // New Server dialog must offer the managed install instead of a later dead
    // end at Start.
    scroll(&mut harness, egui::pos2(850.0, 520.0), -260.0);
    harness.get_by_label("Install Java 21 automatically");
}

#[test]
fn direct_forks_and_proxies_are_selectable_without_a_loader_list() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, Vec::new());
    let mut harness = harness(app);
    harness.get_by_label("+ New server").click();
    harness.run_steps(2);

    harness.state_mut().new.experimental = true;
    harness.run_steps(2);
    choose_server_software(&mut harness, "Purpur");
    assert_eq!(harness.state().new.server_type, ServerFlavor::Purpur);
    assert!(
        !harness.state().new.experimental,
        "the experimental toggle only applies to Vanilla and Paper"
    );
    assert!(harness
        .query_by_label("Show snapshots and pre-releases (experimental)")
        .is_none());
    assert!(harness
        .query_by_role_and_label(egui::accesskit::Role::ComboBox, "Loader version")
        .is_none());

    harness.state_mut().new.server_type = ServerFlavor::Paper;
    harness.run_steps(2);
    assert!(
        harness
            .query_by_label("Show snapshots and pre-releases (experimental)")
            .is_some(),
        "Paper publishes pre-release builds, so its experimental toggle stays available"
    );

    harness.state_mut().new.server_type = ServerFlavor::Velocity;
    harness.state_mut().new.proxy_version = "3.5.1".to_string();
    harness.run_steps(2);
    assert_eq!(harness.state().new.server_type, ServerFlavor::Velocity);
    assert!(harness
        .query_by_role_and_label(egui::accesskit::Role::ComboBox, "Proxy version")
        .is_some());
    assert!(!harness.state().new.server_type.needs_loader());
}

#[test]
fn pufferfish_versions_are_limited_to_its_published_patches() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.version_list = vec![
        VersionEntry {
            id: "26.3".to_string(),
            kind: "release".to_string(),
            url: String::new(),
        },
        VersionEntry {
            id: "1.21.4".to_string(),
            kind: "release".to_string(),
            url: String::new(),
        },
        VersionEntry {
            id: "1.21.8".to_string(),
            kind: "release".to_string(),
            url: String::new(),
        },
        VersionEntry {
            id: "1.21.10".to_string(),
            kind: "release".to_string(),
            url: String::new(),
        },
    ];
    app.releases = vec![
        "26.3".to_string(),
        "1.21.10".to_string(),
        "1.21.8".to_string(),
        "1.21.4".to_string(),
    ];
    app.new.open = true;
    app.new.server_type = ServerFlavor::Pufferfish;
    app.new.version = "26.3".to_string();
    app.source_versions_key = Some(ServerFlavor::Pufferfish);
    app.source_versions_list = app
        .source_versions_cache
        .get(&ServerFlavor::Pufferfish)
        .map(|catalog| catalog.stable.clone())
        .unwrap_or_default();
    let mut harness = harness(app);
    harness.run_steps(3);
    assert_eq!(
        harness.state().new.version,
        "1.21.10",
        "the default must move to the newest Pufferfish-published release"
    );
}

#[test]
fn every_non_loader_source_defaults_to_a_published_version() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.version_list = vec![
        VersionEntry {
            id: "26.3".to_string(),
            kind: "release".to_string(),
            url: String::new(),
        },
        VersionEntry {
            id: "1.21.10".to_string(),
            kind: "release".to_string(),
            url: String::new(),
        },
        VersionEntry {
            id: "1.21.4".to_string(),
            kind: "release".to_string(),
            url: String::new(),
        },
    ];
    app.releases = vec![
        "26.3".to_string(),
        "1.21.10".to_string(),
        "1.21.4".to_string(),
    ];
    app.new.open = true;
    let mut harness = harness(app);

    for (flavor, expected) in [
        (ServerFlavor::Vanilla, "26.3"),
        (ServerFlavor::Paper, "26.3"),
        (ServerFlavor::Spigot, "26.3"),
        (ServerFlavor::Bukkit, "26.3"),
        (ServerFlavor::Purpur, "26.3"),
        (ServerFlavor::Pufferfish, "1.21.10"),
        (ServerFlavor::Leaf, "26.3"),
        (ServerFlavor::Folia, "26.3"),
    ] {
        harness.state_mut().new.server_type = flavor;
        harness.state_mut().new.version.clear();
        harness.run_steps(3);
        assert_eq!(
            harness.state().new.version,
            expected,
            "{} must default to a version its source publishes",
            flavor.label()
        );
        assert!(
            !harness.get_by_label("Create server").is_disabled(),
            "{} should be creatable with its default version",
            flavor.label()
        );
    }

    for (flavor, expected) in [
        (ServerFlavor::Velocity, "3.5.1"),
        (ServerFlavor::BungeeCord, "latest"),
    ] {
        harness.state_mut().new.server_type = flavor;
        harness.state_mut().new.proxy_version.clear();
        harness.run_steps(3);
        assert_eq!(harness.state().new.proxy_version, expected);
        assert!(
            !harness.get_by_label("Create server").is_disabled(),
            "{} should be creatable with its default proxy version",
            flavor.label()
        );
    }
}

#[test]
fn buildtools_sources_only_offer_revisions_their_index_publishes() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.version_list.extend([
        VersionEntry {
            id: "26.3".to_string(),
            kind: "release".to_string(),
            url: String::new(),
        },
        VersionEntry {
            id: "1.21.8".to_string(),
            kind: "release".to_string(),
            url: String::new(),
        },
    ]);
    app.releases = vec![
        "26.3".to_string(),
        "1.21.8".to_string(),
        "1.21.4".to_string(),
    ];
    app.source_versions_cache.insert(
        ServerFlavor::Spigot,
        SourceCatalog {
            stable: vec!["1.21.4".to_string()],
            experimental: vec!["1.21.4".to_string()],
        },
    );
    app.new.open = true;
    app.new.server_type = ServerFlavor::Spigot;
    app.new.version = "26.3".to_string();
    let mut harness = harness(app);
    harness.run_steps(3);

    assert_eq!(
        harness.state().new.version,
        "1.21.4",
        "BuildTools revisions must be filtered to Spigot's published index"
    );
    assert!(!harness.get_by_label("Create server").is_disabled());
}

#[test]
fn paper_experimental_snapshots_need_the_toggle_and_fall_back_to_stable() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.version_list = vec![
        VersionEntry {
            id: "26.4-rc-1".to_string(),
            kind: "snapshot".to_string(),
            url: String::new(),
        },
        VersionEntry {
            id: "1.21.8".to_string(),
            kind: "release".to_string(),
            url: String::new(),
        },
        VersionEntry {
            id: "1.21.4".to_string(),
            kind: "release".to_string(),
            url: String::new(),
        },
        VersionEntry {
            id: "1.21.5".to_string(),
            kind: "release".to_string(),
            url: String::new(),
        },
    ];
    app.releases = vec![
        "1.21.8".to_string(),
        "1.21.4".to_string(),
        "1.21.5".to_string(),
    ];
    app.source_versions_cache.insert(
        ServerFlavor::Paper,
        SourceCatalog {
            stable: vec!["1.21.8".to_string()],
            experimental: vec![
                "1.21.8".to_string(),
                "1.21.5".to_string(),
                "26.4-rc-1".to_string(),
            ],
        },
    );
    app.new.open = true;
    app.new.server_type = ServerFlavor::Paper;
    app.new.version = "1.21.4".to_string();
    let mut harness = harness(app);
    harness.run_steps(3);
    assert_eq!(
        harness.state().new.version,
        "1.21.8",
        "a Paper version without a stable build must not be the default"
    );

    harness.state_mut().new.experimental = true;
    harness.state_mut().new.version = "26.4-rc-1".to_string();
    harness.run_steps(3);
    assert_eq!(harness.state().new.version, "26.4-rc-1");
    assert!(
        !harness.get_by_label("Create server").is_disabled(),
        "Paper publishes this pre-release and the toggle is on"
    );

    harness.state_mut().new.version = "1.21.5".to_string();
    harness.run_steps(3);
    assert_ne!(
        harness.state().new.version,
        "1.21.5",
        "an alpha-only release ID must not remain selectable as an experimental release",
    );
    assert!(!harness.get_by_label("Create server").is_disabled());

    harness.state_mut().new.experimental = false;
    harness.run_steps(3);
    assert_eq!(
        harness.state().new.version,
        "1.21.8",
        "turning the toggle off must not leave a snapshot ID in the form"
    );
    assert!(!harness.get_by_label("Create server").is_disabled());
}

#[test]
fn cached_source_stays_ready_while_another_catalog_loads() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.source_versions.spawn(|| {
        std::thread::sleep(Duration::from_millis(500));
        Ok(SourceCatalog::default())
    });
    app.source_versions_request = Some(ServerFlavor::Folia);
    app.new.open = true;
    app.new.server_type = ServerFlavor::Paper;
    app.new.version = "1.21.4".to_string();
    let mut harness = harness(app);
    harness.run_steps(2);

    assert_eq!(
        harness.state().source_versions_key,
        Some(ServerFlavor::Paper)
    );
    assert!(
        !harness.get_by_label("Create server").is_disabled(),
        "a cached Paper catalog must not wait for a different flavor's request"
    );
}

#[test]
fn failed_initial_server_download_removes_the_half_created_server() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("failed-initial-download");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("failed-initial", "Failed initial", &dir)],
    );
    let retry = NewServerForm {
        open: true,
        name: "Retry this server".to_string(),
        dir: server_dir("retry-failed-initial")
            .to_string_lossy()
            .to_string(),
        version: "1.21.4".to_string(),
        server_type: ServerFlavor::Paper,
        ..NewServerForm::default()
    };
    app.initial_retry = Some(retry);
    let mut harness = harness(app);
    let job = running_job(
        Some("failed-initial"),
        Some(&dir),
        JobKind::ServerDownload {
            server_id: "failed-initial".to_string(),
            version: "1.21.4".to_string(),
            software: "Paper".to_string(),
            initial: true,
            cancel: None,
            created_dir: true,
            geyser_port: None,
        },
    );
    {
        let mut progress = job.progress.lock().unwrap();
        progress.done = true;
        progress.error = Some("Paper download failed".to_string());
    }
    harness.state_mut().jobs.push(job);
    harness.run_steps(2);
    let state = harness.state();
    assert!(state.cfg.servers.is_empty());
    assert!(!dir.exists(), "the half-created folder must be removed");
    assert!(state.selected.is_none());
    assert_eq!(state.new.name, "Retry this server");
    assert_eq!(state.new.version, "1.21.4");
    assert_eq!(state.new.server_type, ServerFlavor::Paper);
    assert!(state.new.open, "the form should reopen for a retry");
    assert!(state
        .toasts
        .iter()
        .any(|toast| toast.text.contains("No server was created")));
}

#[test]
fn the_initial_download_banner_can_cancel_the_transfer() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("cancel-initial-download");
    let ctx = egui::Context::default();
    let app = make_app(
        &ctx,
        vec![server_config("cancel-initial", "Cancel initial", &dir)],
    );
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut harness = harness(app);
    let job = running_job(
        Some("cancel-initial"),
        Some(&dir),
        JobKind::ServerDownload {
            server_id: "cancel-initial".to_string(),
            version: "1.21.4".to_string(),
            software: "Paper".to_string(),
            initial: true,
            cancel: Some(cancel.clone()),
            created_dir: true,
            geyser_port: None,
        },
    );
    harness.state_mut().jobs.push(job);
    harness.run_steps(2);
    harness
        .get_by_role_and_label(egui::accesskit::Role::Button, "Cancel download")
        .click();
    harness.run_steps(2);
    assert!(cancel.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn failed_initial_download_keeps_a_preexisting_empty_folder() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("preexisting-empty-folder");
    fs::write(dir.join("server.properties"), "server-port=25566\n").unwrap();
    let ctx = egui::Context::default();
    let app = make_app(
        &ctx,
        vec![server_config("preexisting", "Preexisting folder", &dir)],
    );
    let mut harness = harness(app);
    let job = running_job(
        Some("preexisting"),
        Some(&dir),
        JobKind::ServerDownload {
            server_id: "preexisting".to_string(),
            version: "1.21.4".to_string(),
            software: "Paper".to_string(),
            initial: true,
            cancel: None,
            created_dir: false,
            geyser_port: None,
        },
    );
    {
        let mut progress = job.progress.lock().unwrap();
        progress.done = true;
        progress.error = Some("Paper download failed".to_string());
    }
    harness.state_mut().jobs.push(job);
    harness.run_steps(2);
    let state = harness.state();
    assert!(state.cfg.servers.is_empty());
    assert!(dir.is_dir(), "a user-chosen existing folder must survive");
    assert!(
        !dir.join("server.properties").exists(),
        "files added by the failed attempt must be removed"
    );
}

#[test]
fn invite_tunnel_follows_the_server_lifecycle() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("tunnel-lifecycle");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("tunnel-lifecycle", "Tunnel Server", &dir)],
    );
    app.cfg.find_mut("tunnel-lifecycle").unwrap().tunnel_enabled = true;
    app.server_ui
        .entry("tunnel-lifecycle".to_string())
        .or_default()
        .started_port = Some(25565);
    app.runtime("tunnel-lifecycle").shared.lock().status = Status::Running;
    app.tunnel_launcher = Arc::new(|_| {
        #[cfg(windows)]
        {
            std::process::Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-Command",
                    "Write-Output 'tcp://fake.a.pinggy.link:45678'; Start-Sleep -Seconds 5",
                ])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|error| error.to_string())
        }
        #[cfg(not(windows))]
        {
            std::process::Command::new("sh")
                .args(["-c", "echo tcp://fake.a.pinggy.link:45678; sleep 5"])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|error| error.to_string())
        }
    });

    app.start_tunnel("tunnel-lifecycle");
    let deadline = Instant::now() + Duration::from_secs(4);
    while app.tunnel_address("tunnel-lifecycle").is_none() && Instant::now() < deadline {
        app.tick(&ctx);
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        app.tunnel_address("tunnel-lifecycle").as_deref(),
        Some("fake.a.pinggy.link:45678")
    );
    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label("PUBLIC - fake.a.pinggy.link:45678");

    // The Pinggy branch uses the same invite-first public box, below the
    // provider radio and ahead of the relay warning.
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    let radio = bounds(&harness, "Pinggy quick tunnel - 60 minutes");
    let public = bounds(&harness, "fake.a.pinggy.link:45678");
    let copy = bounds(&harness, "Copy Pinggy address");
    assert!(
        radio.1 < public.1,
        "the Pinggy address must follow the provider radio: {radio:?} vs {public:?}"
    );
    assert!(
        public.1 < copy.1,
        "the Pinggy copy action must follow the address: {public:?} vs {copy:?}"
    );
    assert_inside("pinggy invite", "address", public, screen());
    assert_inside("pinggy invite", "copy", copy, screen());
    harness.get_by_label("Copy Pinggy address").click();
    harness.run_steps(1);
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text == "Copied fake.a.pinggy.link:45678."),
        "the Pinggy copy action must copy the tunnel address"
    );

    harness
        .state_mut()
        .tunnels
        .get_mut("tunnel-lifecycle")
        .unwrap()
        .backdate(Duration::from_secs(55 * 60));
    harness.run_steps(2);
    assert!(
        harness.state().toasts.iter().any(|toast| toast
            .text
            .contains("Pinggy's free session has about")
            && toast.text.contains("minutes left")),
        "Pinggy must warn in the main UI before its hour is up: {:?}",
        harness
            .state()
            .toasts
            .iter()
            .map(|toast| toast.text.as_str())
            .collect::<Vec<_>>()
    );
    harness.state_mut().stop_server("tunnel-lifecycle");
    assert!(
        harness.state().tunnels.is_empty(),
        "Stop must tear down the relay"
    );
    assert!(harness.state().tunnel_address("tunnel-lifecycle").is_none());
}

#[test]
fn new_servers_default_to_playit_and_playit_shows_primary_and_fallback() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("playit-addresses");
    let mut cfg = server_config("playit-addresses", "Playit test", &dir);
    cfg.tunnel_enabled = true;
    cfg.tunnel_provider = TunnelProvider::Playit;
    cfg.tunnel_fallback = true;
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.playit.set_secret_for_test(&"ab".repeat(32));
    fs::create_dir_all(&app.playit.paths.root).unwrap();
    fs::write(app.playit.paths.agent_path(), b"MZ test agent").unwrap();
    app.server_ui
        .entry("playit-addresses".to_string())
        .or_default()
        .started_port = Some(25565);
    app.runtime("playit-addresses").shared.lock().status = Status::Running;
    app.playit_servers.insert(
        "playit-addresses".to_string(),
        playit::ServerTunnels {
            primary: Some(playit::PublicTunnel {
                id: "primary".to_string(),
                address: "quiet-forest.joinmc.link".to_string(),
            }),
            fallback: Some(playit::PublicTunnel {
                id: "fallback".to_string(),
                address: "quiet-forest-2.joinmc.link".to_string(),
            }),
            bedrock: None,
            packs: None,
            warning: None,
        },
    );
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    harness.get_by_label("MINECRAFT JAVA ADDRESS");
    harness.get_by_label("quiet-forest.joinmc.link");
    harness.get_by_label("FALLBACK ADDRESS - quiet-forest-2.joinmc.link");
    assert!(harness.query_by_label("Copy fallback address").is_some());

    // The primary invite information comes before the raw tunnel controls and
    // is visible without scrolling, as in the approved screen.
    let eyebrow = bounds(&harness, "MINECRAFT JAVA ADDRESS");
    let address = bounds(&harness, "quiet-forest.joinmc.link");
    let copy = bounds(&harness, "Copy playit address");
    let raw_tcp = bounds(
        &harness,
        "Use raw TCP instead (Premium; for a custom non-Java TCP port)",
    );
    let fallback = bounds(&harness, "FALLBACK ADDRESS - quiet-forest-2.joinmc.link");
    let dashboard = bounds(&harness, "Open Playit dashboard");
    assert_inside("join invite", "playit dashboard", dashboard, screen());
    assert!(
        dashboard.1 < raw_tcp.1,
        "the dashboard action must stay with the tunnel settings: {dashboard:?} vs {raw_tcp:?}"
    );
    for (what, rect) in [
        ("invite eyebrow", eyebrow),
        ("public address", address),
        ("copy playit address", copy),
    ] {
        assert!(
            rect.1 < raw_tcp.1,
            "{what} must precede the raw tunnel controls: {rect:?} vs {raw_tcp:?}"
        );
        assert_inside("join invite", what, rect, screen());
    }
    assert!(
        fallback.1 < raw_tcp.1,
        "the fallback address must precede the raw tunnel controls: {fallback:?} vs {raw_tcp:?}"
    );
    // The playit account probe is a real network request, so its answer is not
    // stable enough for a pixel baseline. Keep the image for review and keep
    // the layout assertions above strict.
    snapshot_only(&mut harness, "27-playit-addresses");

    harness.get_by_label("Copy playit address").click();
    harness.run_steps(1);
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text == "Copied quiet-forest.joinmc.link."),
        "the moved primary copy button must copy the public address"
    );
    harness.get_by_label("Copy fallback address").click();
    harness.run_steps(1);
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text == "Copied fallback quiet-forest-2.joinmc.link."),
        "the fallback copy button must keep copying the fallback address"
    );

    let new = ServerConfig::new("new", PathBuf::from("new"));
    assert_eq!(new.tunnel_provider, TunnelProvider::Playit);
    let legacy: ServerConfig = serde_json::from_value(serde_json::json!({"id":"old"})).unwrap();
    assert_eq!(legacy.tunnel_provider, TunnelProvider::Pinggy);
}

#[test]
fn playit_raw_tcp_keeps_the_public_address_ahead_of_the_raw_controls() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("playit-raw-tcp");
    let mut cfg = server_config("playit-raw-tcp", "Raw TCP", &dir);
    cfg.tunnel_enabled = true;
    cfg.tunnel_provider = TunnelProvider::Playit;
    cfg.playit_tunnel = crafthost::model::PlayitTunnel::RawTcp;
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.playit_servers.insert(
        "playit-raw-tcp".to_string(),
        playit::ServerTunnels {
            primary: Some(playit::PublicTunnel {
                id: "tcp-primary".to_string(),
                address: "calm-tcp.joinmc.link:25566".to_string(),
            }),
            fallback: None,
            bedrock: None,
            packs: None,
            warning: None,
        },
    );
    app.server_ui
        .entry("playit-raw-tcp".to_string())
        .or_default()
        .started_port = Some(25565);
    app.runtime("playit-raw-tcp").shared.lock().status = Status::Running;
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    harness.get_by_label("PLAYIT ADDRESS");
    harness.get_by_label("calm-tcp.joinmc.link:25566");
    let copy = bounds(&harness, "Copy playit address");
    let raw = bounds(
        &harness,
        "Use raw TCP instead (Premium; for a custom non-Java TCP port)",
    );
    assert!(
        copy.1 < raw.1,
        "the raw TCP public address must precede the raw controls: {copy:?} vs {raw:?}"
    );
    assert_inside("join invite", "raw TCP copy", copy, screen());
}

#[test]
fn new_server_dialog_exposes_playit_default_and_pinggy_quick_options() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("playit-new-server");
    let ctx = egui::Context::default();
    let app = make_app(&ctx, vec![server_config("playit-new-server", "Pick", &dir)]);
    let mut harness = harness(app);
    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    harness
        .get_by_label("Invite friends without port forwarding")
        .click();
    harness.run_steps(2);
    scroll(&mut harness, egui::pos2(640.0, 480.0), -700.0);
    harness.get_by_label("playit.gg (recommended, stays up)");
    harness.get_by_label("Pinggy quick tunnel (60 minutes)");
    harness.get_by_label("Also create a second Minecraft Java address (same agent and network)");
    harness.get_by_label(
        "Tunnel type: Minecraft Java (free). It uses playit's name.joinmc.link address and needs no public port.",
    );
    harness.get_by_label("Set up playit.gg");
    snapshot(&mut harness, "29-new-server-playit-options");
}

#[test]
fn a_non_java_server_is_never_silently_given_the_free_java_tunnel() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("playit-proxy");
    let mut cfg = server_config("playit-proxy", "Proxy", &dir);
    cfg.software = "Velocity".to_string();
    cfg.tunnel_enabled = true;
    cfg.tunnel_provider = TunnelProvider::Playit;
    let ctx = egui::Context::default();
    let app = make_app(&ctx, vec![cfg]);
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    assert!(
            harness
                .query_by_label("Tunnel type: Minecraft Java (free). It gives a name.joinmc.link address without a public port; Crafthost gives playit the local server port.")
                .is_none(),
            "a proxy must not advertise the free Java tunnel"
        );
    harness.get_by_label("Use Pinggy quick tunnel").click();
    harness.run_steps(2);
    assert_eq!(
        harness
            .state()
            .cfg
            .find("playit-proxy")
            .unwrap()
            .tunnel_provider,
        TunnelProvider::Pinggy
    );
}

#[test]
fn a_bedrock_server_is_not_offered_a_tcp_tunnel_that_cannot_serve_udp() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("playit-bedrock");
    let mut cfg = server_config("playit-bedrock", "Bedrock", &dir);
    cfg.software = "Bedrock".to_string();
    cfg.tunnel_enabled = true;
    cfg.tunnel_provider = TunnelProvider::Playit;
    let ctx = egui::Context::default();
    let app = make_app(&ctx, vec![cfg]);
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    harness.get_by_label(
            "Bedrock uses UDP. Choose raw UDP to expose its server port; the free Minecraft Java tunnel cannot carry it.",
        );
    harness
        .get_by_label("Use raw UDP (plan-checked by playit) for Bedrock's UDP port")
        .click();
    harness.run_steps(2);
    assert_eq!(
        harness
            .state()
            .cfg
            .find("playit-bedrock")
            .unwrap()
            .playit_tunnel,
        crafthost::model::PlayitTunnel::RawUdp
    );
    assert!(
        harness
            .query_by_label("Use raw TCP (Premium) for this server's TCP port")
            .is_none(),
        "raw TCP cannot carry Bedrock's UDP listener"
    );
    assert!(
        harness.query_by_label("Use Pinggy quick tunnel").is_none(),
        "Pinggy TCP cannot carry Bedrock's UDP listener"
    );
}

#[test]
fn a_new_proxy_must_choose_raw_tcp_or_pinggy_for_playit() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("playit-proxy-new");
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config("playit-proxy-new", "Proxy", &dir)]);
    app.new.open = true;
    app.new.server_type = ServerFlavor::Velocity;
    app.new.proxy_version = "latest".to_string();
    app.new.invite_friends = true;
    app.new.invite_provider = TunnelProvider::Playit;
    app.new.invite_fallback = true;
    let mut harness = harness(app);
    harness.run_steps(2);
    scroll(&mut harness, egui::pos2(640.0, 480.0), -700.0);
    harness.get_by_label(
            "This is a proxy, not a standard Java game server. Crafthost will not silently give it the free Minecraft Java tunnel.",
        );
    harness.get_by_label("Use Pinggy quick tunnel");
    harness
        .get_by_label("Use raw TCP (Premium; exposes this server's TCP port)")
        .click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().new.invite_playit_tunnel,
        crafthost::model::PlayitTunnel::RawTcp
    );
}

#[test]
fn a_geyser_invite_warns_that_bedrock_udp_is_not_tunneled() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("playit-geyser");
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config("playit-geyser", "Geyser", &dir)]);
    app.new.open = true;
    app.new.server_type = ServerFlavor::Paper;
    app.new.version = "1.21.4".to_string();
    app.new.geyser = true;
    app.new.invite_friends = true;
    let mut harness = harness(app);
    harness.run_steps(2);
    scroll(&mut harness, egui::pos2(640.0, 480.0), -1000.0);
    harness.get_by_label(
            "The invite above is the Minecraft Java TCP tunnel. It does not expose Geyser's UDP Bedrock port; tick the raw UDP companion above if Bedrock players need it.",
        );
}

#[test]
fn playit_raw_udp_keeps_the_public_address_ahead_of_the_raw_controls() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("playit-raw-udp");
    let mut cfg = server_config("playit-raw-udp", "Raw UDP", &dir);
    cfg.software = "Paper".to_string();
    cfg.geyser = true;
    cfg.tunnel_enabled = true;
    cfg.tunnel_provider = TunnelProvider::Playit;
    cfg.playit_tunnel = crafthost::model::PlayitTunnel::RawUdp;
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.playit_servers.insert(
        "playit-raw-udp".to_string(),
        playit::ServerTunnels {
            primary: Some(playit::PublicTunnel {
                id: "udp-primary".to_string(),
                address: "calm-bedrock.joinmc.link:24566".to_string(),
            }),
            fallback: None,
            bedrock: None,
            packs: None,
            warning: None,
        },
    );
    app.server_ui
        .entry("playit-raw-udp".to_string())
        .or_default()
        .started_port = Some(25565);
    app.runtime("playit-raw-udp").shared.lock().status = Status::Running;
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    harness.get_by_label("PLAYIT UDP ADDRESS");
    harness.get_by_label("calm-bedrock.joinmc.link:24566");
    let copy = bounds(&harness, "Copy playit address");
    let raw = bounds(
        &harness,
        "Use raw UDP instead (plan-checked by playit; Bedrock/Geyser or another UDP port)",
    );
    assert!(
        copy.1 < raw.1,
        "the raw UDP public address must precede the raw controls: {copy:?} vs {raw:?}"
    );
    assert_inside("join invite", "raw UDP copy", copy, screen());
    harness.get_by_label("Copy playit address").click();
    harness.run_steps(1);
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text == "Copied calm-bedrock.joinmc.link:24566."),
        "the raw UDP public copy action must copy the tunnel address"
    );
}

#[test]
fn a_geyser_java_server_can_expose_bedrock_with_raw_udp() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("playit-geyser-udp");
    let mut cfg = server_config("playit-geyser-udp", "Geyser UDP", &dir);
    cfg.software = "Paper".to_string();
    cfg.geyser = true;
    cfg.bedrock_port = 19133;
    cfg.tunnel_enabled = true;
    cfg.tunnel_provider = TunnelProvider::Playit;
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.playit_servers.insert(
        "playit-geyser-udp".to_string(),
        playit::ServerTunnels {
            primary: Some(playit::PublicTunnel {
                id: "udp-primary".to_string(),
                address: "calm-bedrock.joinmc.link:24566".to_string(),
            }),
            fallback: None,
            bedrock: None,
            packs: None,
            warning: None,
        },
    );
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    harness.get_by_label(
            "Geyser is installed. Bedrock players need a UDP address: tick the companion above to keep Java and add Bedrock, or select raw UDP to replace Java with one UDP address.",
        );
    harness
        .get_by_label(
            "Use raw UDP instead (plan-checked by playit; Bedrock/Geyser or another UDP port)",
        )
        .click();
    harness.run_steps(2);
    harness.state_mut().playit_servers.insert(
        "playit-geyser-udp".to_string(),
        playit::ServerTunnels {
            primary: Some(playit::PublicTunnel {
                id: "udp-primary".to_string(),
                address: "calm-bedrock.joinmc.link:24566".to_string(),
            }),
            fallback: None,
            bedrock: None,
            packs: None,
            warning: None,
        },
    );
    harness.run_steps(2);
    let state = harness.state();
    assert_eq!(
        state.cfg.find("playit-geyser-udp").unwrap().playit_tunnel,
        crafthost::model::PlayitTunnel::RawUdp
    );
    assert_eq!(
        state.cfg.find("playit-geyser-udp").unwrap().bedrock_port,
        19133
    );
    // The address parser itself is covered by raw_udp_create_uses...; this
    // UI test proves the explicit selection persists as RawUdp with the
    // Geyser port. The dialog can clip longer address sections at 1280x720.
    assert!(harness.state().cfg.find("playit-geyser-udp").is_some());
}

#[test]
fn the_bedrock_companion_address_is_shown_with_the_java_address() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("playit-geyser-companion");
    let mut cfg = server_config("playit-geyser-companion", "Geyser companion", &dir);
    cfg.software = "Paper".to_string();
    cfg.tunnel_enabled = true;
    cfg.tunnel_provider = TunnelProvider::Playit;
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.playit.set_secret_for_test(&"ab".repeat(32));
    fs::create_dir_all(&app.playit.paths.root).unwrap();
    fs::write(app.playit.paths.agent_path(), b"MZ test agent").unwrap();
    app.server_ui
        .entry("playit-geyser-companion".to_string())
        .or_default()
        .started_port = Some(25565);
    app.runtime("playit-geyser-companion").shared.lock().status = Status::Running;
    app.playit_servers.insert(
        "playit-geyser-companion".to_string(),
        playit::ServerTunnels {
            primary: Some(playit::PublicTunnel {
                id: "java-primary".to_string(),
                address: "quiet-forest.joinmc.link".to_string(),
            }),
            fallback: None,
            bedrock: Some(playit::PublicTunnel {
                id: "bedrock-udp".to_string(),
                address: "calm-bedrock.joinmc.link:24566".to_string(),
            }),
            packs: None,
            warning: None,
        },
    );
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    harness.get_by_label("BEDROCK UDP ADDRESS - calm-bedrock.joinmc.link:24566");
    harness.get_by_label("MINECRAFT JAVA ADDRESS");
    harness.get_by_label("quiet-forest.joinmc.link");
    harness.get_by_label("Copy Bedrock address").click();
    harness.run_steps(1);
    assert!(
        harness.state().toasts.iter().any(|toast| {
            toast.text == "Copied Bedrock address calm-bedrock.joinmc.link:24566."
        }),
        "the Bedrock copy action must copy the companion address"
    );
}

#[test]
fn a_refused_bedrock_companion_can_be_turned_off_without_losing_java() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("playit-companion-refused");
    let mut cfg = server_config("playit-companion-refused", "Companion refused", &dir);
    cfg.tunnel_enabled = true;
    cfg.tunnel_provider = TunnelProvider::Playit;
    cfg.playit_bedrock = true;
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.playit.set_secret_for_test(&"ab".repeat(32));
    fs::create_dir_all(&app.playit.paths.root).unwrap();
    fs::write(app.playit.paths.agent_path(), b"MZ test agent").unwrap();
    app.server_ui
        .entry("playit-companion-refused".to_string())
        .or_default()
        .started_port = Some(25565);
    app.runtime("playit-companion-refused").shared.lock().status = Status::Running;
    let warning = "The primary address is live, but playit.gg refused the Bedrock UDP tunnel: playit.gg refused the tunnel: RequiresPlayitPremium.";
    app.playit_servers.insert(
        "playit-companion-refused".to_string(),
        playit::ServerTunnels {
            primary: Some(playit::PublicTunnel {
                id: "java-primary".to_string(),
                address: "quiet-forest.joinmc.link".to_string(),
            }),
            fallback: None,
            bedrock: None,
            packs: None,
            warning: Some(warning.to_string()),
        },
    );
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    harness.get_by_label("Turn off Bedrock companion").click();
    harness.run_steps(2);
    assert!(
        !harness
            .state()
            .cfg
            .find("playit-companion-refused")
            .unwrap()
            .playit_bedrock
    );
}

#[test]
fn geyser_java_can_opt_into_a_bedrock_companion_without_losing_java() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("playit-geyser-opt-in");
    let mut cfg = server_config("playit-geyser-opt-in", "Geyser opt-in", &dir);
    cfg.software = "Paper".to_string();
    cfg.geyser = true;
    cfg.tunnel_enabled = true;
    cfg.tunnel_provider = TunnelProvider::Playit;
    let ctx = egui::Context::default();
    let app = make_app(&ctx, vec![cfg]);
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    harness
        .get_by_label(
            "Also expose a Bedrock/Geyser UDP port with a raw UDP companion (plan-checked by playit)",
        )
        .click();
    harness.run_steps(2);
    let state = harness.state();
    let cfg = state.cfg.find("playit-geyser-opt-in").unwrap();
    assert_eq!(cfg.playit_tunnel, crafthost::model::PlayitTunnel::Auto);
    assert!(cfg.playit_bedrock);
    assert_eq!(cfg.bedrock_port, 19132);
}

#[test]
fn playit_email_verification_is_a_quiet_hint_not_a_block() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("playit-verify");
    let mut cfg = server_config("playit-verify", "Verify", &dir);
    cfg.tunnel_enabled = true;
    cfg.tunnel_provider = TunnelProvider::Playit;
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.playit.set_secret_for_test("secret");
    app.playit.account = Some(playit::AccountInfo {
        status: "email_not_verified".to_string(),
        tunnel_count: Some(0),
    });
    let agent = app.playit.paths.agent_path();
    fs::create_dir_all(agent.parent().unwrap()).unwrap();
    fs::write(&agent, b"test agent").unwrap();
    app.tunnel_errors.insert(
        "playit-verify".to_string(),
        "playit.gg asks for email verification: RequiresVerifiedAccount".to_string(),
    );
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);

    assert!(
        harness.query_by_label("Check again").is_some(),
        "the warning must offer a recheck"
    );
    assert!(
        harness.query_by_label("Open verification page").is_some(),
        "the warning must open the link playit asks for"
    );
    assert!(
        harness.query_by_label("Retry tunnel").is_none(),
        "email verification must not look like a hard tunnel failure"
    );
    assert!(
        harness
            .state()
            .cfg
            .find("playit-verify")
            .unwrap()
            .tunnel_enabled,
        "the invite option stays ticked while the account is unverified"
    );
}

#[test]
fn app_settings_switch_between_amber_and_classic() {
    let _guard = serial();
    let _scratch = scratch();
    theme::set_scheme(theme::ColorScheme::Amber);
    let mut harness = harness(make_app(&egui::Context::default(), Vec::new()));
    harness.get_by_label("Crafthost settings").click();
    harness.run_steps(2);
    harness.get_by_label("Classic").click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().cfg.color_scheme,
        theme::ColorScheme::Classic
    );
    assert_eq!(theme::scheme(), theme::ColorScheme::Classic);
    assert_eq!(theme::accent(), theme::CLASSIC.accent);

    harness.get_by_label("Amber").click();
    harness.run_steps(2);
    assert_eq!(harness.state().cfg.color_scheme, theme::ColorScheme::Amber);
    assert_eq!(theme::accent(), theme::AMBER.accent);
}

#[cfg(windows)]
#[test]
fn settings_offer_moving_between_installed_and_portable() {
    let _guard = serial();
    let _scratch = scratch();
    let mut app = make_app(&egui::Context::default(), Vec::new());
    app.update.install_method_override = Some(crafthost::update::InstallMethod::Portable);
    app.update.settings_open = true;
    let mut harness = harness(app);
    harness.run_steps(3);
    assert!(
        harness.query_by_label("Installation type").is_some(),
        "settings must show the installation type card"
    );
    assert!(
        harness.query_by_label("Move to installed").is_some(),
        "a portable copy must offer moving to installed"
    );
    assert!(
        harness
            .query_by_label(
                "Move to installed puts this app in the standard Crafthost folder and adds that folder to your user PATH. If this copy is already there, it is switched to installed in place and stays open. Otherwise Crafthost copies the app there, starts the new copy and removes the old copy after it closes."
            )
            .is_some(),
        "the move hint must explain the in-place switch for a copy already in the standard folder"
    );
    harness.state_mut().update.install_method_override =
        Some(crafthost::update::InstallMethod::Installed);
    harness.run_steps(3);
    assert!(
        harness.query_by_label("Move to portable...").is_some(),
        "an installed copy must offer moving to portable"
    );
}

#[test]
fn playit_paywall_error_offers_pinggy_instead_of_a_dead_retry() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("playit-paywall");
    let mut cfg = server_config("playit-paywall", "Paywall", &dir);
    cfg.tunnel_enabled = true;
    cfg.tunnel_provider = TunnelProvider::Playit;
    cfg.playit_tunnel = crafthost::model::PlayitTunnel::RawTcp;
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.tunnel_errors.insert(
        "playit-paywall".to_string(),
        "playit.gg refused the tunnel: RequiresPlayitPremium. Raw TCP is a Premium tunnel type."
            .to_string(),
    );
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    assert!(
        harness.query_by_label("Retry tunnel").is_none(),
        "a paywall refusal must not offer a retry that can only fail"
    );
    harness.get_by_label("Use Pinggy quick tunnel").click();
    harness.run_steps(2);
    assert_eq!(
        harness
            .state()
            .cfg
            .find("playit-paywall")
            .unwrap()
            .tunnel_provider,
        TunnelProvider::Pinggy
    );
    assert!(
        !harness.state().tunnel_errors.contains_key("playit-paywall"),
        "switching providers must clear the old playit refusal"
    );
}

#[test]
fn raw_playit_paywall_can_switch_to_the_free_minecraft_java_tunnel() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("playit-java-fallback");
    let mut cfg = server_config("playit-java-fallback", "Java fallback", &dir);
    cfg.tunnel_enabled = true;
    cfg.tunnel_provider = TunnelProvider::Playit;
    cfg.playit_tunnel = crafthost::model::PlayitTunnel::RawTcp;
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.tunnel_errors.insert(
        "playit-java-fallback".to_string(),
        "playit.gg refused the tunnel: RequiresPlayitPremium. [playit API: HTTP 400, \
             {\"status\":\"fail\",\"data\":\"RequiresPlayitPremium\"}]"
            .to_string(),
    );
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    harness
        .get_by_label("Use Minecraft Java tunnel (free)")
        .click();
    harness.run_steps(2);
    let cfg = harness.state().cfg.find("playit-java-fallback").unwrap();
    assert_eq!(cfg.tunnel_provider, TunnelProvider::Playit);
    assert_eq!(cfg.playit_tunnel, crafthost::model::PlayitTunnel::Auto);
    assert!(!harness
        .state()
        .tunnel_errors
        .contains_key("playit-java-fallback"));
}

#[test]
fn raw_udp_paywall_offers_the_free_java_tunnel_and_pinggy() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("playit-paywall-udp");
    let mut cfg = server_config("playit-paywall-udp", "UDP paywall", &dir);
    cfg.software = "Paper".to_string();
    cfg.tunnel_enabled = true;
    cfg.tunnel_provider = TunnelProvider::Playit;
    cfg.playit_tunnel = crafthost::model::PlayitTunnel::RawUdp;
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.tunnel_errors.insert(
        "playit-paywall-udp".to_string(),
        "playit.gg refused the tunnel: RequiresPlayitPremium. Raw tunnels such as raw TCP or raw UDP can require Premium."
            .to_string(),
    );
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    assert!(harness.query_by_label("Retry tunnel").is_none());
    harness.get_by_label("Use Pinggy quick tunnel");
    harness
        .get_by_label("Use Minecraft Java tunnel (free)")
        .click();
    harness.run_steps(2);
    assert_eq!(
        harness
            .state()
            .cfg
            .find("playit-paywall-udp")
            .unwrap()
            .playit_tunnel,
        crafthost::model::PlayitTunnel::Auto
    );
}

#[test]
fn playit_claim_dialog_shows_the_code_browser_button_and_retry_state() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("playit-claim");
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config("playit-claim", "Claim", &dir)]);
    app.playit.setup.open = true;
    {
        let mut progress = app.playit.setup.progress.lock().unwrap();
        progress.phase = playit::ClaimPhase::WaitingForUser;
        progress.code = Some("3f9a0c71be".to_string());
        progress.note = "Waiting for you to approve Crafthost on playit.gg.".to_string();
        progress.percent = 0.55;
    }
    app.playit.setup.active = true;
    let mut harness = harness(app);
    harness.run_steps(1);
    harness.get_by_label("3f9a0c71be");
    harness.get_by_label("Open claim page in browser");
    harness.get_by_label("Cancel setup");
    snapshot(&mut harness, "28-playit-claim");

    harness.state_mut().playit.setup.active = false;
    {
        let mut progress = harness.state_mut().playit.setup.progress.lock().unwrap();
        progress.phase = playit::ClaimPhase::Error;
        progress.note =
            "playit.gg was not confirmed within 10 minutes. Click Retry for a new claim code."
                .to_string();
    }
    harness.run_steps(1);
    harness.get_by_label("Retry");
    harness.get_by_label(
        "playit.gg was not confirmed within 10 minutes. Click Retry for a new claim code.",
    );
}

#[test]
fn stopping_a_playit_server_keeps_its_tunnel_and_last_address() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("playit-cleanup");
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config("playit-cleanup", "Cleanup", &dir)]);
    app.playit.set_secret_for_test(&"ab".repeat(32));
    let state_root = std::env::temp_dir().join(format!(
        "crafthost-playit-stop-state-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&state_root);
    app.playit.paths = playit::Paths::at(&state_root);
    let tunnels = playit::ServerTunnels {
        primary: Some(playit::PublicTunnel {
            id: "tunnel-cleanup".to_string(),
            address: "cleanup.joinmc.link:25565".to_string(),
        }),
        fallback: None,
        bedrock: None,
        packs: None,
        warning: None,
    };
    app.playit.remember_tunnels("playit-cleanup", &tunnels);
    app.playit_servers
        .insert("playit-cleanup".to_string(), tunnels);
    app.stop_tunnel("playit-cleanup");
    assert!(app.playit_servers.is_empty());
    assert_eq!(
        app.playit.last_address("playit-cleanup").as_deref(),
        Some("cleanup.joinmc.link:25565")
    );
    let _ = std::fs::remove_dir_all(&state_root);
}

#[test]
fn a_completed_pending_playit_tunnel_is_kept_when_the_server_stops() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("playit-pending-cleanup");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("playit-pending-cleanup", "Pending", &dir)],
    );
    app.playit.set_secret_for_test(&"ab".repeat(32));
    let result = Arc::new(Mutex::new(Some(Ok(playit::ServerTunnels {
        primary: Some(playit::PublicTunnel {
            id: "pending-tunnel".to_string(),
            address: "pending.joinmc.link:25565".to_string(),
        }),
        fallback: None,
        bedrock: None,
        packs: None,
        warning: None,
    }))));
    app.playit_pending.insert(
        "playit-pending-cleanup".to_string(),
        PendingPlayit {
            result,
            cancelled: Arc::new(AtomicBool::new(false)),
        },
    );
    app.stop_tunnel("playit-pending-cleanup");
    assert!(app.playit_pending.is_empty());
    assert!(app.playit_servers.is_empty());
}

#[test]
fn new_server_flow_applies_each_preset_to_the_created_properties() {
    let _guard = serial();
    let _scratch = scratch();

    type PresetCase<'a> = (ServerPreset, &'a str, [(&'a str, &'a str); 8]);
    let cases: [PresetCase; 4] = [
        (
            ServerPreset::Smp,
            "new-smp",
            [
                ("gamemode", "survival"),
                ("difficulty", "normal"),
                ("pvp", "true"),
                ("max-players", "20"),
                ("spawn-protection", "16"),
                ("hardcore", "false"),
                ("allow-flight", "false"),
                ("enable-command-block", "false"),
            ],
        ),
        (
            ServerPreset::Pvp,
            "new-pvp",
            [
                ("gamemode", "survival"),
                ("difficulty", "hard"),
                ("pvp", "true"),
                ("max-players", "32"),
                ("spawn-protection", "0"),
                ("hardcore", "false"),
                ("allow-flight", "false"),
                ("enable-command-block", "true"),
            ],
        ),
        (
            ServerPreset::Creative,
            "new-creative",
            [
                ("gamemode", "creative"),
                ("difficulty", "peaceful"),
                ("pvp", "false"),
                ("max-players", "20"),
                ("spawn-protection", "0"),
                ("hardcore", "false"),
                ("allow-flight", "true"),
                ("enable-command-block", "true"),
            ],
        ),
        (
            ServerPreset::Hardcore,
            "new-hardcore",
            [
                ("gamemode", "survival"),
                ("difficulty", "hard"),
                ("pvp", "true"),
                ("max-players", "10"),
                ("spawn-protection", "0"),
                ("hardcore", "true"),
                ("allow-flight", "false"),
                ("enable-command-block", "false"),
            ],
        ),
    ];

    for (preset, folder, expected) in cases {
        // A fresh app per case keeps each creation independent of the previous
        // dialog's popup/focus state while still driving the real flow.
        let ctx = egui::Context::default();
        let app = make_app(&ctx, Vec::new());
        let mut harness = harness(app);
        let dir = create_server_through_new_dialog(
            &mut harness,
            &format!("{} creation", preset.label()),
            folder,
            Some(preset),
        );
        let path = dir.join("server.properties");
        assert!(
            path.is_file(),
            "{} should write server.properties during creation",
            preset.label()
        );
        let props = Properties::load(&dir);
        for (key, value) in expected {
            assert_eq!(
                props.get_or(key, "<missing>"),
                value,
                "{} should write {key}={value} to the new server",
                preset.label()
            );
        }
        assert!(props.port() >= 1024);
        assert!(!props.get_or("motd", "").is_empty());
        assert!(!props.get_or("level-name", "").is_empty());
        assert_eq!(props.get_or("level-seed", ""), "");
        assert!(!props.get_bool("white-list", false));
    }
}

#[test]
fn tabs_render_and_console_sends_commands() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("tabs");
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config("tabs", "Tabs Server", &dir)]);

    // Pretend the server is running with history so every panel has content.
    {
        let runtime = app.runtime("tabs");
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(FailingStdin));
        inner.started_at = Some(Instant::now() - Duration::from_secs(3725));
        inner.players.push(Player {
            name: "Steve".to_string(),
            joined: "12:00:03".to_string(),
        });
        for text in [
            "[12:00:00] [Server thread/INFO]: Starting minecraft server version 1.21.4",
            "[12:00:01] [Server thread/INFO]: Preparing level \"world\"",
            "[12:00:02] [Server thread/WARN]: Can't keep up! Is the server overloaded?",
            "[12:00:03] [Server thread/INFO]: Done (2.345s)! For help, type \"help\"",
            "[12:00:04] [Server thread/INFO]: Steve joined the game",
        ] {
            let kind = if text.contains("WARN") {
                LogKind::Warn
            } else {
                LogKind::Info
            };
            inner.logs.push_back(LogLine {
                text: text.to_string(),
                kind,
                seq: 0,
                history: false,
            });
        }
    }

    let mut harness = harness(app);

    // Console tab, with a live server state.
    snapshot(&mut harness, "04-console-running");
    assert_inside(
        "console",
        "command input",
        bounds(&harness, "Live console"),
        screen(),
    );
    assert_inside("console", "send button", bounds(&harness, "Send"), screen());
    assert_inside(
        "console",
        "quick commands",
        bounds(&harness, "Quick:"),
        screen(),
    );
    assert!(
        bounds(&harness, "Send").3 < HEIGHT - 4.0,
        "the console input row must stay inside the window"
    );

    harness.get_by_label("Live console").type_text("list");
    harness.run_steps(2);
    assert_eq!(
        harness.state().console_input,
        "list",
        "typing should reach the input"
    );

    harness.get_by_label("Send").click();
    harness.run_steps(2);
    assert!(
        console_text(&harness, "tabs").contains("> list"),
        "the sent command should appear in the console"
    );
    assert!(
        harness.state().console_input.is_empty(),
        "the input should clear after sending"
    );
    // The runtime in this test has no process behind it; the UI must say so rather
    // than pretend the command was delivered (delivery itself: live test).
    assert!(
        console_text(&harness, "tabs").contains("No running server accepted that command."),
        "an offline console should report the undelivered command:\n{}",
        console_text(&harness, "tabs")
    );
    snapshot(&mut harness, "05-console-command-sent");

    // Players tab.
    harness.get_by_label("Players").click();
    harness.run_steps(2);
    assert_eq!(harness.state().tab, Tab::Players);
    assert_inside(
        "players",
        "player row",
        bounds(&harness, "Steve"),
        (theme::SIDEBAR_WIDTH, 0.0, WIDTH, HEIGHT),
    );
    assert_inside(
        "players",
        "kick button",
        bounds(&harness, "Kick"),
        (theme::SIDEBAR_WIDTH, 0.0, WIDTH, HEIGHT),
    );
    snapshot(&mut harness, "06-players-tab");

    // Settings tab: two columns that must not overlap.
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    assert_eq!(harness.state().tab, Tab::Settings);
    let runtime_heading = bounds(&harness, "Runtime");
    let props_heading = bounds(&harness, "Server properties");
    assert_inside(
        "settings",
        "setup card",
        bounds(&harness, "Switch software"),
        screen(),
    );
    assert_inside(
        "settings",
        "save runtime button",
        bounds(&harness, "Save runtime"),
        screen(),
    );
    assert_inside(
        "settings",
        "save properties button",
        bounds(&harness, "Save properties"),
        screen(),
    );
    assert_inside(
        "settings",
        "runtime column",
        runtime_heading,
        (theme::SIDEBAR_WIDTH, 0.0, WIDTH, HEIGHT),
    );
    assert_inside(
        "settings",
        "properties column",
        props_heading,
        (theme::SIDEBAR_WIDTH, 0.0, WIDTH, HEIGHT),
    );
    assert!(
        props_heading.0 > runtime_heading.2,
        "settings columns overlap: runtime ends at {:.1}, properties start at {:.1}",
        runtime_heading.2,
        props_heading.0
    );
    snapshot(&mut harness, "07-settings-tab");

    // Backups tab.
    harness.get_by_label("Backups").click();
    harness.run_steps(2);
    assert_eq!(harness.state().tab, Tab::Backups);
    snapshot(&mut harness, "08-backups-empty");
    assert_inside(
        "backups",
        "create button",
        bounds(&harness, "Create backup"),
        screen(),
    );

    // Quick-command buttons and Clear drive the same console.
    harness.get_by_label("Console").click();
    harness.run_steps(2);
    harness.get_by_label("save-all").click();
    harness.run_steps(2);
    assert!(
        console_text(&harness, "tabs").contains("> save-all"),
        "a quick-command button should send its command"
    );
    harness.get_by_label("Clear").click();
    harness.run_steps(2);
    assert!(
        console_text(&harness, "tabs").is_empty(),
        "Clear should empty the console log"
    );

    // The real minimum window size (src/main.rs: 1020x640): two columns, every
    // card action reachable, and the taller runtime card scrolls into view.
    const MIN: (f32, f32) = (1020.0, 640.0);
    let mut small = harness_sized(
        make_app(
            &egui::Context::default(),
            vec![server_config("tabs", "Tabs Server", &dir)],
        ),
        egui::vec2(MIN.0, MIN.1),
    );
    small.get_by_label("Settings").click();
    small.run_steps(2);
    for label in ["Save runtime", "Save properties", "Reload"] {
        assert_inside(
            "settings at minimum size",
            label,
            bounds(&small, label),
            (0.0, 0.0, MIN.0, MIN.1),
        );
    }
    let small_runtime = bounds(&small, "Runtime");
    let small_props = bounds(&small, "Server properties");
    assert!(
        small_props.0 > small_runtime.2,
        "columns overlap at minimum size: {small_runtime:?} vs {small_props:?}"
    );
    assert!(
        small_props.2 <= MIN.0,
        "properties column is clipped at the right edge: {small_props:?}"
    );
    snapshot_sized(
        &mut small,
        "09-settings-min-size",
        MIN.0 as u32,
        MIN.1 as u32,
    );

    let before = bounds(&small, "Delete or remove server...");
    assert!(
        before.3 > MIN.1,
        "this check assumes the runtime card starts below the fold: {before:?}"
    );
    scroll_label_to(&mut small, "Delete or remove server...", 400.0);
    let after = bounds(&small, "Delete or remove server...");
    assert!(
        after.1 >= 0.0 && after.3 <= MIN.1,
        "scrolling should bring the whole runtime card into view: {after:?}"
    );
    let open_after = small
        .get_all_by_label("Open folder")
        .filter_map(|node| node.raw_bounds())
        .map(|b| (b.x0 as f32, b.y0 as f32, b.x1 as f32, b.y1 as f32))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .expect("runtime Open folder control");
    assert_inside(
        "settings at minimum size",
        "runtime Open folder",
        open_after,
        (0.0, 0.0, MIN.0, MIN.1),
    );
    snapshot_sized(
        &mut small,
        "09a-settings-runtime-actions-min",
        MIN.0 as u32,
        MIN.1 as u32,
    );

    // The middle Java controls must also scroll fully into the window.
    for label in [
        "Version",
        "Maximum memory",
        "Initial memory",
        "Java runtime",
        "JVM arguments",
        "Server arguments",
        "EULA accepted",
    ] {
        scroll_label_to(&mut small, label, 360.0);
        assert_inside(
            "settings at minimum size",
            label,
            widest_bounds(&small, label),
            (0.0, 0.0, MIN.0, MIN.1),
        );
    }
}

#[test]
fn players_tab_shows_cached_faces_and_initials_at_minimum_size() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("player-heads");

    // Two players have a face on disk; the other two use the offline fallback.
    let cache = SkinCache::new(crafthost::model::player_faces_dir());
    // A checker makes a linear filter visibly wrong: at 3x, the first three
    // screen pixels must stay in one texel, then step to the next texel.
    let patterned = Face::from_pixels(std::array::from_fn(|index| {
        let x = index % 8;
        let y = index / 8;
        if (x + y) % 2 == 0 {
            [228, 72, 160, 255]
        } else {
            [240, 200, 40, 255]
        }
    }));
    cache
        .store("Steve", "069a79f444e94726a5befca90e38aaf5", &patterned)
        .unwrap();
    cache
        .store(
            "Alex",
            "61699b2ed3274a019f1e0ea8c3f06bc6",
            &Face::solid([72, 196, 220, 255]),
        )
        .unwrap();

    let mut app = make_app(
        &egui::Context::default(),
        vec![server_config("player-heads", "Player Heads", &dir)],
    );
    {
        let runtime = app.runtime("player-heads");
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        for (name, joined) in [
            ("Steve", "12:00:03"),
            ("Alex", "12:00:11"),
            ("Herobrine", "12:00:19"),
            ("Notch", "12:00:27"),
        ] {
            inner.players.push(Player {
                name: name.to_string(),
                joined: joined.to_string(),
            });
        }
    }
    app.tab = Tab::Players;
    app.show_server_list = false;

    let mut harness = harness_sized(app, egui::vec2(1020.0, 640.0));
    harness.run_steps(3);
    let image = snapshot_sized(&mut harness, "37-players-faces-min", 1020, 640);

    for name in ["Steve", "Alex", "Herobrine", "Notch"] {
        assert_inside(
            "players at minimum size",
            name,
            bounds(&harness, name),
            (0.0, 0.0, 1020.0, 640.0),
        );
        let head = bounds(&harness, &format!("{name} head"));
        assert_inside(
            "players at minimum size",
            &format!("{name} head"),
            head,
            (0.0, 0.0, 1020.0, 640.0),
        );
        assert!(
            (head.3 - head.1 - 24.0).abs() <= 0.5,
            "{name} head is not 24 px high: {head:?}"
        );
        assert!(
            head.2 < bounds(&harness, name).0,
            "{name} head must stay left of the name"
        );
    }
    assert_eq!(
        harness.get_all_by_label("Kick").count(),
        4,
        "every row keeps its actions"
    );

    // The cached checker uses nearest-neighbour scaling: pixels in one
    // 3x3 screen block match, and the next texel differs.
    let steve = bounds(&harness, "Steve head");
    let left = steve.0.floor() as u32;
    let top = steve.1.floor() as u32;
    let first = image.get_pixel(left + 1, top + 1).0;
    let same_texel = image.get_pixel(left + 2, top + 1).0;
    let next_texel = image.get_pixel(left + 4, top + 1).0;
    assert_eq!(first, same_texel, "one 8x8 texel must stay one block");
    assert_ne!(first, next_texel, "the next texel must not be smoothed in");

    let alex = bounds(&harness, "Alex head");
    let alex_pixel = image.get_pixel(
        ((alex.0 + alex.2) / 2.0).floor() as u32,
        ((alex.1 + alex.3) / 2.0).floor() as u32,
    );
    assert_eq!(alex_pixel.0, [72, 196, 220, 255]);

    // A missing face is a flat initials tile, never an empty image.
    let herobrine = bounds(&harness, "Herobrine head");
    let fallback = image.get_pixel((herobrine.0 + 3.0) as u32, (herobrine.1 + 3.0) as u32);
    assert_eq!(fallback.0, theme::card_color().to_array());
}

#[test]
fn players_tab_swaps_initials_for_a_late_face() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("late-face");

    let (release, wait) = mpsc::channel::<Face>();
    let wait = Arc::new(Mutex::new(wait));
    let fetcher: SkinFetcher = Arc::new(move |name| {
        let face = wait
            .lock()
            .map_err(|_| "the late face was lost".to_string())?
            .recv()
            .map_err(|_| "the late face was cancelled".to_string())?;
        Ok(FetchedFace {
            uuid: "11111111111111111111111111111111".to_string(),
            name: name.to_string(),
            face,
        })
    });

    let mut app = make_app(
        &egui::Context::default(),
        vec![server_config("late-face", "Late Face", &dir)],
    );
    app.player_faces.set_fetcher(fetcher);
    {
        let runtime = app.runtime("late-face");
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.players.push(Player {
            name: "Late".to_string(),
            joined: "12:00:03".to_string(),
        });
    }
    app.tab = Tab::Players;
    app.show_server_list = false;

    let mut harness = harness_sized(app, egui::vec2(1020.0, 640.0));
    harness.run_steps(3);
    let before = render(&mut harness);
    let head = bounds(&harness, "Late head");
    let corner = before.get_pixel((head.0 + 3.0) as u32, (head.1 + 3.0) as u32);
    assert_eq!(corner.0, theme::card_color().to_array());

    release
        .send(Face::solid([20, 220, 80, 255]))
        .expect("the fetch is waiting");
    harness.run_steps(6);
    let after = render(&mut harness);
    let head = bounds(&harness, "Late head");
    let face = after.get_pixel(
        ((head.0 + head.2) / 2.0).floor() as u32,
        ((head.1 + head.3) / 2.0).floor() as u32,
    );
    assert_eq!(face.0, [20, 220, 80, 255]);
}

#[test]
fn players_refresh_retries_a_failed_face() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("retry-face");

    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let fetcher: SkinFetcher = Arc::new(move |name| {
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err("Mojang was offline".to_string());
        }
        Ok(FetchedFace {
            uuid: "22222222222222222222222222222222".to_string(),
            name: name.to_string(),
            face: Face::solid([72, 196, 220, 255]),
        })
    });

    let mut app = make_app(
        &egui::Context::default(),
        vec![server_config("retry-face", "Retry Face", &dir)],
    );
    app.player_faces.set_fetcher(fetcher);
    {
        let runtime = app.runtime("retry-face");
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.players.push(Player {
            name: "Retry".to_string(),
            joined: "12:00:03".to_string(),
        });
    }
    app.tab = Tab::Players;
    app.show_server_list = false;

    let mut harness = harness_sized(app, egui::vec2(1020.0, 640.0));
    harness.run_steps(3);
    for _ in 0..100 {
        if calls.load(Ordering::SeqCst) >= 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    harness.get_by_label("Refresh").click();
    harness.run_steps(3);
    for _ in 0..100 {
        if calls.load(Ordering::SeqCst) >= 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    harness.run_steps(6);
    let image = render(&mut harness);
    let head = bounds(&harness, "Retry head");
    let face = image.get_pixel(
        ((head.0 + head.2) / 2.0).floor() as u32,
        ((head.1 + head.3) / 2.0).floor() as u32,
    );
    assert_eq!(face.0, [72, 196, 220, 255]);
}

#[test]
fn files_tab_browses_edits_creates_and_deletes_server_files() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("files");
    fs::create_dir_all(dir.join("plugins")).unwrap();
    fs::write(
        dir.join("plugins/example.yml"),
        "enabled: false\nmotd: old\n",
    )
    .unwrap();
    fs::write(dir.join("plugins/binary.dat"), [0xff, 0x00, 0xfe]).unwrap();
    fs::create_dir_all(dir.join("config")).unwrap();
    fs::write(dir.join("config/server.conf"), "max-players=20\n").unwrap();

    let app = make_app(
        &egui::Context::default(),
        vec![server_config("files", "Files Server", &dir)],
    );
    let mut harness = harness(app);
    harness.get_by_label("Files").click();
    harness.run_steps(2);
    assert_eq!(harness.state().tab, Tab::Files);

    let state = &harness.state().server_ui["files"].files;
    assert!(
        state.entries.iter().any(|entry| entry.name == "plugins"),
        "the Files tab should list the server folder: {:?}",
        state
            .entries
            .iter()
            .map(|entry| &entry.name)
            .collect::<Vec<_>>()
    );
    assert!(state
        .entries
        .iter()
        .any(|entry| entry.name == "server.properties"));
    let names: Vec<&str> = state
        .entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "config",
            "plugins",
            "world",
            "eula.txt",
            "server.jar",
            "server.properties",
        ],
        "folders first, then files, each alphabetical and case-insensitive"
    );
    for header in ["Name", "Size", "Last modified"] {
        harness.get_by_label(header);
    }
    assert!(
        harness.query_by_label("Open config").is_none(),
        "rows must no longer be labelled as per-row buttons"
    );
    assert!(harness.query_by_label("plugins").is_some());
    assert!(
        harness.get_by_label("Open").is_disabled(),
        "open needs a selected file"
    );
    assert!(
        harness.get_by_label("Delete...").is_disabled(),
        "delete needs a selected file"
    );
    assert_inside(
        "files",
        "header",
        bounds(&harness, "Server files"),
        screen(),
    );
    snapshot_only(&mut harness, "18-files-tab");

    // Open a real folder through its row.
    harness.get_by_label("plugins").click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().server_ui["files"].files.relative,
        PathBuf::from("plugins")
    );
    assert!(
        harness.state().server_ui["files"].files.selected.is_none(),
        "navigating clears the selected file"
    );
    assert!(harness.query_by_label("example.yml").is_some());

    // A click selects a file; the toolbar then acts on that selection.
    harness.get_by_label("example.yml").click();
    harness.run_steps(1);
    assert_eq!(
        harness.state().server_ui["files"].files.selected,
        Some(PathBuf::from("plugins/example.yml")),
        "clicking a file row selects it"
    );
    snapshot_only(&mut harness, "18b-files-selected");
    let (x0, y0, x1, y1) = bounds(&harness, "binary.dat");
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(egui::pos2(
            (x0 + x1) / 2.0,
            (y0 + y1) / 2.0,
        )));
    harness.run_steps(2);
    snapshot_only(&mut harness, "18b-files-hover");
    harness.get_by_label("Open").click();
    harness.run_steps(2);
    assert!(
        harness.state().server_ui["files"]
            .files
            .editor
            .as_ref()
            .is_some(),
        "the text editor should open for a UTF-8 file"
    );
    assert_inside(
        "files",
        "save button",
        bounds(&harness, "Save file"),
        screen(),
    );
    snapshot(&mut harness, "18b-files-editor");
    replace_text(&mut harness, "File contents", "enabled: true\nmotd: new\n");
    assert!(
        harness.state().server_ui["files"]
            .files
            .editor
            .as_ref()
            .is_some_and(|editor| editor.is_dirty()),
        "typing in the editor should mark it dirty"
    );
    harness.get_by_label("Save file").click();
    harness.run_steps(2);
    assert_eq!(
        fs::read_to_string(dir.join("plugins/example.yml")).unwrap(),
        "enabled: true\nmotd: new\n",
        "Save file must write the edited text to the real server folder"
    );
    assert!(
        !harness.state().server_ui["files"]
            .files
            .editor
            .as_ref()
            .unwrap()
            .is_dirty(),
        "a saved editor is no longer dirty"
    );
    assert!(
        harness
            .state()
            .toasts
            .last()
            .is_some_and(|toast| toast.text.contains("Saved plugins/example.yml")),
        "the save should be reported"
    );

    // Revert restores the last saved text, and closing returns to the list.
    replace_text(&mut harness, "File contents", "discard me\n");
    harness.get_by_label("Revert").click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().server_ui["files"]
            .files
            .editor
            .as_ref()
            .unwrap()
            .text,
        "enabled: true\nmotd: new\n"
    );
    harness.get_by_label("Close editor").click();
    harness.run_steps(2);
    assert!(
        harness.state().server_ui["files"].files.editor.is_none(),
        "Close editor should return to the file list"
    );

    // Binary files are refused instead of being pretend-edited.
    harness.get_by_label("binary.dat").click();
    harness.run_steps(1);
    harness.get_by_label("Open").click();
    harness.run_steps(2);
    assert!(harness.state().server_ui["files"].files.editor.is_none());
    assert!(
        harness
            .state()
            .toasts
            .last()
            .is_some_and(|toast| toast.error && toast.text.contains("binary")),
        "a binary file should be reported, not opened"
    );

    // Create a folder, enter it, and come back up.
    harness.get_by_label("New folder").click();
    harness.run_steps(2);
    replace_text(&mut harness, "Folder name", "generated");
    harness.get_by_label("Create folder").click();
    harness.run_steps(2);
    assert!(dir.join("plugins/generated").is_dir());
    assert!(harness.query_by_label("generated").is_some());
    harness.get_by_label("generated").click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().server_ui["files"].files.relative,
        PathBuf::from("plugins/generated")
    );
    assert!(harness.state().server_ui["files"].files.entries.is_empty());
    harness.get_by_label("This folder is empty.");
    // The parent breadcrumb segment navigates, not only the Up button.
    harness.get_by_label("plugins").click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().server_ui["files"].files.relative,
        PathBuf::from("plugins")
    );

    // Delete a real file only after the inline confirmation.
    harness.get_by_label("binary.dat").click();
    harness.run_steps(1);
    harness.get_by_label("Delete...").click();
    harness.run_steps(2);
    assert!(harness.query_by_label("Cancel delete").is_some());
    harness.get_by_label("Delete plugins/binary.dat? This cannot be undone.");
    assert!(
        harness.get_by_label("Delete").raw_bounds().is_some(),
        "the confirmation should name the file and offer a Delete action"
    );
    harness.get_by_label("Delete").click();
    harness.run_steps(2);
    assert!(!dir.join("plugins/binary.dat").exists());
    assert!(harness.query_by_label("binary.dat").is_none());
    assert!(
        harness
            .state()
            .toasts
            .last()
            .is_some_and(|toast| toast.text.contains("Deleted plugins/binary.dat")),
        "the delete should be reported"
    );

    // Root breadcrumb returns to the server folder.
    harness.get_by_label("Root").click();
    harness.run_steps(2);
    assert!(harness.state().server_ui["files"]
        .files
        .relative
        .as_os_str()
        .is_empty());
    assert!(harness.query_by_label("plugins").is_some());

    // Up returns to the parent folder without using a ".." row.
    harness.get_by_label("plugins").click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().server_ui["files"].files.relative,
        PathBuf::from("plugins")
    );
    harness.get_by_label("Up").click();
    harness.run_steps(2);
    assert!(harness.state().server_ui["files"]
        .files
        .relative
        .as_os_str()
        .is_empty());
    assert!(
        harness.query_by_label("..").is_none(),
        "parent navigation belongs in the breadcrumb, not the table"
    );

    // Refresh re-reads the folder without leaving the tab.
    fs::write(dir.join("refreshed.txt"), "added while watching\n").unwrap();
    harness.get_by_label("Refresh").click();
    harness.run_steps(2);
    assert!(
        harness.query_by_label("refreshed.txt").is_some(),
        "Refresh should pick up a file added on disk"
    );

    // Entering Files again re-reads a folder changed while another tab was open.
    fs::write(dir.join("while-away.txt"), "added elsewhere\n").unwrap();
    harness.get_by_label("Backups").click();
    harness.run_steps(2);
    harness.get_by_label("Files").click();
    harness.run_steps(2);
    assert!(
        harness.query_by_label("while-away.txt").is_some(),
        "entering the Files tab should refresh the listing"
    );

    // The same controls fit the real minimum window, including the editor.
    let mut small = harness_sized(
        make_app(
            &egui::Context::default(),
            vec![server_config("files", "Files Server", &dir)],
        ),
        egui::vec2(1020.0, 640.0),
    );
    small.get_by_label("Files").click();
    small.run_steps(2);
    for label in [
        "Server files",
        "New folder",
        "Refresh",
        "config",
        "eula.txt",
    ] {
        assert_inside(
            "files at minimum size",
            label,
            bounds(&small, label),
            (0.0, 0.0, 1020.0, 640.0),
        );
    }
    snapshot_only_sized(&mut small, "18c-files-narrow", 1020, 640);
    small.get_by_label("eula.txt").click();
    small.run_steps(1);
    small.get_by_label("Open").click();
    small.run_steps(2);
    for label in ["Save file", "Reload file", "Close editor"] {
        assert_inside(
            "files editor at minimum size",
            label,
            bounds(&small, label),
            (0.0, 0.0, 1020.0, 640.0),
        );
    }
    assert_inside(
        "files editor at minimum size",
        "File contents",
        bounds(&small, "File contents"),
        (0.0, 0.0, 1020.0, 640.0),
    );
}

#[test]
fn files_tab_keeps_columns_aligned_when_the_list_scrolls() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("files-scroll");
    fs::create_dir_all(dir.join("folder")).unwrap();
    for index in 0..40 {
        fs::write(dir.join(format!("scroll-{index:02}.txt")), "row\n").unwrap();
    }
    let app = make_app(
        &egui::Context::default(),
        vec![server_config("files-scroll", "Files Scroll", &dir)],
    );
    let mut harness = harness(app);
    harness.get_by_label("Files").click();
    harness.run_steps(2);
    assert!(
        harness.state().server_ui["files-scroll"]
            .files
            .entries
            .len()
            >= 40,
        "the folder should be tall enough to scroll"
    );

    let header = bounds(&harness, "Last modified");
    let row = bounds(&harness, "scroll-00.txt");
    assert!(
        (header.2 - row.2).abs() < 1.0,
        "the modified column must not shrink away from its heading: \
         header right {} vs row right {}",
        header.2,
        row.2
    );
    snapshot_only(&mut harness, "18d-files-scroll");
}

#[test]
fn files_tab_row_context_menu_opens_folders_and_files() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("files-context-menu");
    fs::create_dir_all(dir.join("notes")).unwrap();
    fs::write(dir.join("notes/todo.txt"), "todo\n").unwrap();
    let app = make_app(
        &egui::Context::default(),
        vec![server_config("files-context-menu", "Files Menu", &dir)],
    );
    let mut harness = harness(app);
    harness.get_by_label("Files").click();
    harness.run_steps(2);

    // A folder's menu offers opening that folder and performs it.
    let notes_row = bounds(&harness, "notes");
    secondary_click_label(&mut harness, "notes");
    click_menu_item(&mut harness, "Open folder", notes_row);
    assert_eq!(
        harness.state().server_ui["files-context-menu"]
            .files
            .relative,
        PathBuf::from("notes")
    );
    assert!(harness.query_by_label("todo.txt").is_some());

    // A file's menu offers opening and deleting that file.
    harness.get_by_label("Root").click();
    harness.run_steps(2);
    let eula_row = bounds(&harness, "eula.txt");
    secondary_click_label(&mut harness, "eula.txt");
    click_menu_item(&mut harness, "Open", eula_row);
    assert_eq!(
        harness.state().server_ui["files-context-menu"]
            .files
            .editor
            .as_ref()
            .map(|editor| editor.relative.clone()),
        Some(PathBuf::from("eula.txt")),
        "the context menu opens the file it belongs to"
    );
    harness.get_by_label("Close editor").click();
    harness.run_steps(2);

    let eula_row = bounds(&harness, "eula.txt");
    secondary_click_label(&mut harness, "eula.txt");
    click_menu_item(&mut harness, "Delete...", eula_row);
    assert_eq!(
        harness.state().server_ui["files-context-menu"]
            .files
            .pending_delete,
        Some(PathBuf::from("eula.txt")),
        "the context menu asks for the usual confirmation"
    );
    harness.get_by_label("Delete eula.txt? This cannot be undone.");
    harness.get_by_label("Cancel delete").click();
    harness.run_steps(2);
    assert!(harness.state().server_ui["files-context-menu"]
        .files
        .pending_delete
        .is_none());

    // Confirming the menu's delete performs the same real deletion.
    let eula_row = bounds(&harness, "eula.txt");
    secondary_click_label(&mut harness, "eula.txt");
    click_menu_item(&mut harness, "Delete...", eula_row);
    harness.get_by_label("Delete").click();
    harness.run_steps(2);
    assert!(!dir.join("eula.txt").exists());
}

#[test]
fn files_tab_renames_a_file_and_a_folder_in_place() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("files-rename");
    fs::create_dir_all(dir.join("notes")).unwrap();
    fs::write(dir.join("notes/keep.txt"), "keep\n").unwrap();
    fs::write(dir.join("eula.txt"), "eula\n").unwrap();
    fs::write(dir.join("taken.txt"), "taken\n").unwrap();
    let app = make_app(
        &egui::Context::default(),
        vec![server_config("files-rename", "Files Rename", &dir)],
    );
    let mut harness = harness(app);
    harness.get_by_label("Files").click();
    harness.run_steps(2);

    // A file is renamed through the toolbar field. Enter keeps the new name.
    harness.get_by_label("eula.txt").click();
    harness.run_steps(1);
    harness.get_by_label("Rename...").click();
    harness.run_steps(2);
    assert!(
        harness.state().server_ui["files-rename"]
            .files
            .rename
            .is_some(),
        "Rename... must open the name field"
    );
    snapshot_only(&mut harness, "18e-files-rename");
    // Type a replacement without selecting all first: the field opens with
    // the old name selected, so this must replace it, not append to it.
    harness
        .input_mut()
        .events
        .push(egui::Event::Text("eula-renamed.txt".to_string()));
    harness.run_steps(2);
    assert_eq!(
        harness.state().server_ui["files-rename"]
            .files
            .rename
            .as_ref()
            .map(|draft| draft.name.as_str()),
        Some("eula-renamed.txt"),
        "typing must replace the selected old name"
    );
    harness.press_key(egui::Key::Enter);
    harness.run_steps(2);
    assert!(dir.join("eula-renamed.txt").is_file());
    assert!(!dir.join("eula.txt").exists());
    assert_eq!(
        fs::read_to_string(dir.join("eula-renamed.txt")).unwrap(),
        "eula\n",
        "a rename must not change the file contents"
    );
    assert!(harness.query_by_label("eula-renamed.txt").is_some());
    assert!(harness.query_by_label("eula.txt").is_none());
    assert!(
        harness.state().server_ui["files-rename"]
            .files
            .rename
            .is_none(),
        "a successful rename closes the field"
    );
    assert!(
        harness
            .state()
            .toasts
            .last()
            .is_some_and(|toast| toast.text.contains("Renamed eula.txt to eula-renamed.txt")),
        "the rename should be reported"
    );

    // Escape cancels the field and leaves the file alone.
    harness.get_by_label("eula-renamed.txt").click();
    harness.run_steps(1);
    harness.get_by_label("Rename...").click();
    harness.run_steps(2);
    replace_text(&mut harness, "New name", "discarded.txt");
    harness.press_key(egui::Key::Escape);
    harness.run_steps(2);
    assert!(!dir.join("discarded.txt").exists());
    assert!(dir.join("eula-renamed.txt").is_file());
    assert!(harness.state().server_ui["files-rename"]
        .files
        .rename
        .is_none());

    // An existing target is refused, both files stay unchanged, and the
    // field stays open so the name can be corrected.
    harness.get_by_label("eula-renamed.txt").click();
    harness.run_steps(1);
    harness.get_by_label("Rename...").click();
    harness.run_steps(2);
    replace_text(&mut harness, "New name", "taken.txt");
    harness.press_key(egui::Key::Enter);
    harness.run_steps(2);
    assert!(harness.state().server_ui["files-rename"]
        .files
        .rename
        .is_some());
    assert!(
        harness
            .state()
            .toasts
            .last()
            .is_some_and(|toast| toast.error && toast.text.contains("already exists")),
        "an existing target must be a plain error, not a silent replace"
    );
    assert_eq!(
        fs::read_to_string(dir.join("eula-renamed.txt")).unwrap(),
        "eula\n"
    );
    assert_eq!(
        fs::read_to_string(dir.join("taken.txt")).unwrap(),
        "taken\n"
    );
    harness.press_key(egui::Key::Escape);
    harness.run_steps(2);
    assert!(harness.state().server_ui["files-rename"]
        .files
        .rename
        .is_none());

    // A folder is renamed through its row menu. The open folder stays root and
    // its contents move with it.
    let notes_row = bounds(&harness, "notes");
    secondary_click_label(&mut harness, "notes");
    click_menu_item(&mut harness, "Rename...", notes_row);
    replace_text(&mut harness, "New name", "notes-renamed");
    harness.press_key(egui::Key::Enter);
    harness.run_steps(2);
    assert!(dir.join("notes-renamed/keep.txt").is_file());
    assert!(!dir.join("notes").exists());
    assert!(harness.query_by_label("notes-renamed").is_some());
    assert!(
        harness.state().server_ui["files-rename"]
            .files
            .relative
            .as_os_str()
            .is_empty(),
        "renaming a folder must not navigate away from the current folder"
    );

    // Renaming a file inside an open subfolder updates that row without
    // closing the subfolder or reloading the listing.
    harness.get_by_label("notes-renamed").click();
    harness.run_steps(2);
    harness.get_by_label("keep.txt").click();
    harness.run_steps(1);
    harness.get_by_label("Rename...").click();
    harness.run_steps(2);
    replace_text(&mut harness, "New name", "kept.txt");
    // A new file appears on disk while the rename is open. A full reload on
    // success would show it; an in-place row update must not.
    fs::write(dir.join("notes-renamed/while-renaming.txt"), "new\n").unwrap();
    harness.press_key(egui::Key::Enter);
    harness.run_steps(2);
    assert!(dir.join("notes-renamed/kept.txt").is_file());
    assert!(!dir.join("notes-renamed/keep.txt").exists());
    assert_eq!(
        harness.state().server_ui["files-rename"].files.relative,
        PathBuf::from("notes-renamed"),
        "the open subfolder must stay open"
    );
    assert!(harness.query_by_label("kept.txt").is_some());
    assert!(
        harness.query_by_label("while-renaming.txt").is_none(),
        "a rename must update the row in place, not reload the folder"
    );
}

#[test]
fn renaming_a_scrolled_file_keeps_its_row_in_place() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("files-rename-scroll");
    for index in 0..40 {
        fs::write(dir.join(format!("scroll-{index:02}.txt")), "row\n").unwrap();
    }
    let app = make_app(
        &egui::Context::default(),
        vec![server_config(
            "files-rename-scroll",
            "Files Rename Scroll",
            &dir,
        )],
    );
    let mut harness = harness(app);
    harness.get_by_label("Files").click();
    harness.run_steps(2);
    // The tab content starts below the taller hero, so scroll inside the file
    // table itself rather than the page above it.
    scroll(&mut harness, egui::pos2(700.0, 620.0), -2000.0);
    harness.run_steps(2);

    harness.get_by_label("scroll-39.txt").click();
    harness.run_steps(1);
    let before = bounds(&harness, "scroll-39.txt");
    assert!(
        before.1 > 300.0 && before.3 < 800.0,
        "the last row should be visible after scrolling: {before:?}"
    );
    harness.get_by_label("Rename...").click();
    harness.run_steps(2);
    replace_text(&mut harness, "New name", "scroll-39-renamed.txt");
    harness.press_key(egui::Key::Enter);
    harness.run_steps(2);

    let after = bounds(&harness, "scroll-39-renamed.txt");
    assert!(
        (after.1 - before.1).abs() < 1.5,
        "the scrolled row moved from y={} to y={}",
        before.1,
        after.1
    );
}

#[test]
fn files_tab_breadcrumb_navigation_ends_a_folder_click_gesture() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("files-guard-breadcrumb");
    fs::create_dir_all(dir.join("alpha")).unwrap();
    let app = make_app(
        &egui::Context::default(),
        vec![server_config("files-guard-breadcrumb", "Files Guard", &dir)],
    );
    let mut harness = harness(app);
    harness.get_by_label("Files").click();
    harness.run_steps(2);

    // Open alpha, go back to Root, then click alpha again quickly at the same
    // screen position. The old gesture must not swallow the deliberate click.
    click_label_with(&mut harness, "alpha", egui::PointerButton::Primary);
    assert_eq!(
        harness.state().server_ui["files-guard-breadcrumb"]
            .files
            .relative,
        PathBuf::from("alpha")
    );
    click_label_with(&mut harness, "Root", egui::PointerButton::Primary);
    assert!(harness.state().server_ui["files-guard-breadcrumb"]
        .files
        .relative
        .as_os_str()
        .is_empty());
    click_label_with(&mut harness, "alpha", egui::PointerButton::Primary);
    assert_eq!(
        harness.state().server_ui["files-guard-breadcrumb"]
            .files
            .relative,
        PathBuf::from("alpha"),
        "a guard from the previous folder must not block this click"
    );
}

#[test]
fn files_tab_folder_double_click_does_not_open_the_next_folder() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("files-double-folder");
    fs::create_dir_all(dir.join("alpha/beta")).unwrap();
    let app = make_app(
        &egui::Context::default(),
        vec![server_config("files-double-folder", "Files Double", &dir)],
    );
    let mut harness = harness(app);
    harness.get_by_label("Files").click();
    harness.run_steps(2);

    double_click_label(&mut harness, "alpha");
    assert_eq!(
        harness.state().server_ui["files-double-folder"]
            .files
            .relative,
        PathBuf::from("alpha"),
        "the second click of a folder double-click must not open beta"
    );
    assert!(
        harness.state().server_ui["files-double-folder"]
            .files
            .selected
            .is_none(),
        "the second click must not select a row in the opened folder"
    );
}

#[test]
fn files_tab_folder_double_click_does_not_open_the_file_under_the_cursor() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("files-double-file");
    fs::create_dir_all(dir.join("alpha")).unwrap();
    fs::write(dir.join("alpha/secret.txt"), "keep me closed\n").unwrap();
    let app = make_app(
        &egui::Context::default(),
        vec![server_config("files-double-file", "Files Double", &dir)],
    );
    let mut harness = harness(app);
    harness.get_by_label("Files").click();
    harness.run_steps(2);

    double_click_label(&mut harness, "alpha");
    assert_eq!(
        harness.state().server_ui["files-double-file"]
            .files
            .relative,
        PathBuf::from("alpha")
    );
    assert!(
        harness.state().server_ui["files-double-file"]
            .files
            .editor
            .is_none(),
        "the second click must not open secret.txt"
    );
    assert!(
        harness.state().server_ui["files-double-file"]
            .files
            .selected
            .is_none(),
        "the second click must not select secret.txt"
    );
}

#[test]
fn files_tab_slow_folder_double_click_does_not_open_the_file_under_the_cursor() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("files-slow-double");
    fs::create_dir_all(dir.join("alpha")).unwrap();
    fs::write(dir.join("alpha/secret.txt"), "keep me closed\n").unwrap();
    let app = make_app(
        &egui::Context::default(),
        vec![server_config("files-slow-double", "Files Slow", &dir)],
    );
    let mut harness = harness(app);
    harness.get_by_label("Files").click();
    harness.run_steps(2);

    // A 0.4 s gap is slow for egui's double-click detector but still a normal
    // double-click; the folder guard must cover it too.
    double_click_label_with_gap(&mut harness, "alpha", 12);
    assert_eq!(
        harness.state().server_ui["files-slow-double"]
            .files
            .relative,
        PathBuf::from("alpha")
    );
    assert!(harness.state().server_ui["files-slow-double"]
        .files
        .editor
        .is_none());
    assert!(harness.state().server_ui["files-slow-double"]
        .files
        .selected
        .is_none());
}

#[test]
fn files_tab_folder_triple_click_does_not_activate_the_next_row() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("files-triple");
    fs::create_dir_all(dir.join("alpha")).unwrap();
    fs::write(dir.join("alpha/secret.txt"), "keep me closed\n").unwrap();
    let app = make_app(
        &egui::Context::default(),
        vec![server_config("files-triple", "Files Triple", &dir)],
    );
    let mut harness = harness(app);
    harness.get_by_label("Files").click();
    harness.run_steps(2);

    triple_click_label(&mut harness, "alpha");
    assert_eq!(
        harness.state().server_ui["files-triple"].files.relative,
        PathBuf::from("alpha"),
        "the third click must not reopen or navigate a row in alpha"
    );
    assert!(
        harness.state().server_ui["files-triple"]
            .files
            .editor
            .is_none(),
        "the third click must not open secret.txt"
    );
    assert!(harness.state().server_ui["files-triple"]
        .files
        .selected
        .is_none());
}

#[test]
fn files_tab_file_double_click_still_opens_the_editor() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("files-double-open");
    fs::write(dir.join("notes.txt"), "hello\n").unwrap();
    let app = make_app(
        &egui::Context::default(),
        vec![server_config("files-double-open", "Files Double", &dir)],
    );
    let mut harness = harness(app);
    harness.get_by_label("Files").click();
    harness.run_steps(2);

    double_click_label(&mut harness, "notes.txt");
    assert_eq!(
        harness.state().server_ui["files-double-open"]
            .files
            .editor
            .as_ref()
            .map(|editor| editor.relative.clone()),
        Some(PathBuf::from("notes.txt")),
        "double-clicking a file should still open it"
    );
}

#[test]
fn files_tab_names_the_reason_when_a_folder_cannot_be_read() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("files-error");
    fs::create_dir_all(dir.join("plugins/vanishing")).unwrap();
    let app = make_app(
        &egui::Context::default(),
        vec![server_config("files-error", "Files Error", &dir)],
    );
    let mut harness = harness(app);

    harness.get_by_label("Files").click();
    harness.run_steps(2);
    harness.get_by_label("plugins").click();
    harness.run_steps(2);
    harness.get_by_label("vanishing").click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().server_ui["files-error"].files.relative,
        PathBuf::from("plugins/vanishing")
    );
    harness.get_by_label("This folder is empty.");

    // The folder disappears underneath the open browser; Refresh must report
    // the real reason instead of showing a blank or empty table.
    fs::remove_dir_all(dir.join("plugins/vanishing")).unwrap();
    harness.get_by_label("Refresh").click();
    harness.run_steps(2);
    let error = harness.state().server_ui["files-error"]
        .files
        .error
        .clone()
        .expect("a missing folder should produce an error");
    assert!(
        error.contains("Could not open plugins/vanishing"),
        "the error should name the folder: {error}"
    );
    harness.get_by_label(&error);
    assert!(
        harness.query_by_label("This folder is empty.").is_none(),
        "an unreadable folder is an error, not an empty folder"
    );

    // Up recovers to the parent and clears the error.
    harness.get_by_label("Up").click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().server_ui["files-error"].files.relative,
        PathBuf::from("plugins")
    );
    assert!(harness.state().server_ui["files-error"]
        .files
        .error
        .is_none());
    harness.get_by_label("This folder is empty.");
}

#[test]
fn files_tab_writes_wait_for_a_background_job() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("files-busy");
    fs::create_dir_all(dir.join("plugins")).unwrap();
    fs::write(dir.join("plugins/example.yml"), "enabled: false\n").unwrap();

    let mut app = make_app(
        &egui::Context::default(),
        vec![server_config("files-busy", "Files Busy", &dir)],
    );
    app.jobs.push(running_job(
        Some("files-busy"),
        Some(&dir),
        JobKind::Restore {
            server_id: "files-busy".to_string(),
            archive_name: "backup-test.zip".to_string(),
        },
    ));
    let mut harness = harness(app);
    harness.get_by_label("Files").click();
    harness.run_steps(2);
    assert!(harness.query_by_label("folder busy").is_some());
    assert!(harness.get_by_label("New folder").is_disabled());
    assert!(harness.get_by_label("Delete...").is_disabled());

    harness.get_by_label("plugins").click();
    harness.run_steps(2);
    assert!(harness.query_by_label("Delete example.yml").is_none());
    harness.get_by_label("example.yml").click();
    harness.run_steps(1);
    harness.get_by_label("Open").click();
    harness.run_steps(2);
    assert!(harness.get_by_label("Save file").is_disabled());
    assert!(harness
        .query_by_label(
            "A background job is using this folder. Saving is disabled until it finishes."
        )
        .is_some());

    replace_text(&mut harness, "File contents", "enabled: true\n");
    assert!(harness.state().server_ui["files-busy"]
        .files
        .editor
        .as_ref()
        .unwrap()
        .is_dirty());
    harness.get_by_label("Save file").click();
    harness.run_steps(2);
    assert_eq!(
        fs::read_to_string(dir.join("plugins/example.yml")).unwrap(),
        "enabled: false\n",
        "a disabled Save must not write while a job owns the folder"
    );

    // Finishing the job unlocks writes and refreshes a listing that changed
    // while the job owned the folder.
    fs::write(dir.join("plugins/after.txt"), "arrived while busy\n").unwrap();
    harness.state_mut().jobs[0].finished = true;
    harness.run_steps(2);
    assert!(!harness.get_by_label("Save file").is_disabled());
    assert!(harness.query_by_label("folder busy").is_none());
    harness.get_by_label("Close editor").click();
    harness.run_steps(2);
    assert!(!harness.get_by_label("New folder").is_disabled());
    assert!(
        !harness.get_by_label("Delete...").is_disabled(),
        "the selected row unlocks the toolbar actions"
    );
    assert!(
        harness.query_by_label("after.txt").is_some(),
        "finishing a folder-owning job should refresh the listing"
    );
}

#[test]
fn files_server_properties_save_refreshes_settings_and_refuses_a_dirty_draft() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("files-properties");
    let original = fs::read_to_string(dir.join("server.properties")).unwrap();

    let mut harness = harness(make_app(
        &egui::Context::default(),
        vec![server_config("files-properties", "Files Properties", &dir)],
    ));
    // Settings holds an unsaved MOTD edit.
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    harness.get_by_label("MOTD").type_text("Unsaved settings");
    harness.run_steps(2);

    harness.get_by_label("Files").click();
    harness.run_steps(2);
    harness.get_by_label("server.properties").click();
    harness.run_steps(1);
    harness.get_by_label("Open").click();
    harness.run_steps(2);
    assert!(harness
        .query_by_label(
            "server.properties differs from the copy Settings is holding. Save or reload it in Settings, then use Reload file here."
        )
        .is_some());
    replace_text(
        &mut harness,
        "File contents",
        "# test server\nserver-port=25566\nmotd=Via Files\nlevel-name=world\nmax-players=20\n",
    );
    harness.get_by_label("Save file").click();
    harness.run_steps(2);
    assert_eq!(
        fs::read_to_string(dir.join("server.properties")).unwrap(),
        original,
        "a save must not overwrite the file while Settings holds a differing copy"
    );
    assert!(harness
        .state()
        .toasts
        .last()
        .is_some_and(|toast| toast.text.contains("differs")));
    harness.get_by_label("Close editor").click();
    harness.run_steps(2);

    // The same conflict blocks deleting server.properties, with copy that
    // does not point at the editor-only Reload file button.
    harness.get_by_label("server.properties").click();
    harness.run_steps(1);
    harness.get_by_label("Delete...").click();
    harness.run_steps(2);
    assert!(harness
        .query_by_label(
            "server.properties differs from the copy Settings is holding. Save or reload it in Settings before deleting this file."
        )
        .is_some());
    assert!(
        harness.query_by_label("Delete").is_none(),
        "the blocked delete must not offer a Delete action"
    );
    assert!(
        harness.query_by_label("Reload file").is_none(),
        "the blocked delete must not point at a control that is not on screen"
    );
    harness.get_by_label("Cancel delete").click();
    harness.run_steps(2);

    // Reloading Settings discards the draft, so the raw save is allowed and
    // must refresh the cached port used by the header and Test join.
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    harness.get_by_label("Reload").click();
    harness.run_steps(2);
    harness.get_by_label("Files").click();
    harness.run_steps(2);
    harness.get_by_label("server.properties").click();
    harness.run_steps(1);
    harness.get_by_label("Open").click();
    harness.run_steps(2);
    replace_text(
        &mut harness,
        "File contents",
        "# test server\nserver-port=25566\nmotd=Via Files\nlevel-name=world\nmax-players=20\n",
    );
    harness.get_by_label("Save file").click();
    harness.run_steps(2);
    let saved = fs::read_to_string(dir.join("server.properties")).unwrap();
    assert!(saved.contains("server-port=25566"));
    assert!(saved.contains("motd=Via Files"));
    assert!(harness.query_by_label("port 25566").is_some());
    assert_eq!(
        harness.state().join_address("files-properties").as_deref(),
        Some("127.0.0.1:25566")
    );
    assert_eq!(
        harness.state().server_ui["files-properties"]
            .props
            .get_or("server-port", ""),
        "25566"
    );

    // Settings really renders the values saved through Files.
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    assert_eq!(
        harness.get_by_label("MOTD").value().as_deref(),
        Some("Via Files")
    );
}

#[test]
fn files_editor_reload_recovers_a_file_settings_saved_underneath_it() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("files-reload");
    let app = make_app(
        &egui::Context::default(),
        vec![server_config("files-reload", "Files Reload", &dir)],
    );
    let mut harness = harness(app);

    harness.get_by_label("Files").click();
    harness.run_steps(2);
    harness.get_by_label("server.properties").click();
    harness.run_steps(1);
    harness.get_by_label("Open").click();
    harness.run_steps(2);
    replace_text(
        &mut harness,
        "File contents",
        "# test server\nserver-port=25566\nmotd=Via Files\nlevel-name=world\nmax-players=20\n",
    );
    harness.get_by_label("Save file").click();
    harness.run_steps(2);
    assert_eq!(Properties::load(&dir).port(), 25566);

    // Settings saves a different port underneath the still-open editor.
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    harness
        .state_mut()
        .server_ui
        .get_mut("files-reload")
        .unwrap()
        .props
        .set("server-port", "25567");
    harness.run_steps(2);
    harness.get_by_label("Save properties").click();
    harness.run_steps(2);
    assert_eq!(Properties::load(&dir).port(), 25567);

    // The stale editor refuses; Reload file adopts the Settings write.
    harness.get_by_label("Files").click();
    harness.run_steps(2);
    harness.get_by_label("Save file").click();
    harness.run_steps(2);
    assert!(
        harness
            .state()
            .toasts
            .last()
            .is_some_and(|toast| toast.text.contains("changed on disk")),
        "a stale editor must not overwrite the Settings save"
    );
    assert_eq!(Properties::load(&dir).port(), 25567);
    harness.get_by_label("Reload file").click();
    harness.run_steps(2);
    let reloaded = harness.state().server_ui["files-reload"]
        .files
        .editor
        .as_ref()
        .unwrap();
    assert!(reloaded.text.contains("server-port=25567"));
    assert!(!reloaded.is_dirty());
    assert!(harness
        .state()
        .toasts
        .last()
        .is_some_and(|toast| toast.text.contains("Reloaded server.properties")));
    harness.get_by_label("Save file").click();
    harness.run_steps(2);
    assert_eq!(Properties::load(&dir).port(), 25567);
}

#[cfg(windows)]
#[test]
fn files_case_variant_server_properties_refreshes_the_port() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("files-case-props");
    let content = fs::read_to_string(dir.join("server.properties")).unwrap();
    fs::remove_file(dir.join("server.properties")).unwrap();
    fs::write(dir.join("Server.properties"), content).unwrap();

    let mut harness = harness(make_app(
        &egui::Context::default(),
        vec![server_config(
            "files-case-props",
            "Files Case Properties",
            &dir,
        )],
    ));
    harness.get_by_label("Files").click();
    harness.run_steps(2);
    assert!(harness.query_by_label("server.properties").is_none());
    harness.get_by_label("Server.properties").click();
    harness.run_steps(1);
    harness.get_by_label("Open").click();
    harness.run_steps(2);
    replace_text(
        &mut harness,
        "File contents",
        "# test server\nserver-port=25566\nmotd=Case Variant\nlevel-name=world\nmax-players=20\n",
    );
    harness.get_by_label("Save file").click();
    harness.run_steps(2);
    assert_eq!(Properties::load(&dir).port(), 25566);
    assert!(harness.query_by_label("port 25566").is_some());
    assert_eq!(
        harness.state().join_address("files-case-props").as_deref(),
        Some("127.0.0.1:25566")
    );
}

#[test]
fn files_installs_a_plugin_jar_and_refuses_unsafe_states() {
    let _guard = serial();
    let _scratch = scratch();
    let incoming = ui_root().join("incoming");
    let _ = fs::remove_dir_all(&incoming);
    fs::create_dir_all(&incoming).unwrap();
    // The source deliberately lives outside the server folder and has a space
    // in its name; only the destination is confined to the server.
    let source = incoming.join("My Plugin.jar");
    fs::write(&source, b"first-jar-bytes").unwrap();
    let source_text = source.to_string_lossy().into_owned();

    let dir = server_dir("files-install");
    let mut harness = harness(make_app(
        &egui::Context::default(),
        vec![server_config("files-install", "Files Install", &dir)],
    ));
    harness.get_by_label("Files").click();
    harness.run_steps(2);
    harness.get_by_label("Install file...").click();
    harness.run_steps(2);
    replace_text(&mut harness, "Source path", &source_text);
    for label in ["Source path", "Install file", "Cancel install"] {
        assert_inside("files install", label, bounds(&harness, label), screen());
    }
    assert_inside(
        "files install",
        "Install into",
        combo_bounds(&harness, "Install into"),
        screen(),
    );
    harness.get_by_label("Install file").click();
    harness.run_steps(2);
    wait_for_jobs(&mut harness, 5000);

    let destination = dir.join("plugins/My Plugin.jar");
    assert_eq!(fs::read(&destination).unwrap(), b"first-jar-bytes");
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("Installed My Plugin.jar into plugins.")),
        "the completed install should report its destination"
    );
    let files = &harness
        .state()
        .server_ui
        .get("files-install")
        .expect("server ui")
        .files;
    assert_eq!(files.relative, PathBuf::from("plugins"));
    assert!(
        harness.query_by_label("My Plugin.jar").is_some(),
        "the installed jar should be visible in the plugins listing"
    );
    assert!(
        fs::read_dir(dir.join("plugins")).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".crafthost-")
        }),
        "a successful install must not leave temp or backup files"
    );

    // A second install is refused until the user explicitly replaces the JAR.
    fs::write(&source, b"second-jar-bytes").unwrap();
    harness.get_by_label("Install file...").click();
    harness.run_steps(2);
    replace_text(&mut harness, "Source path", &source_text);
    harness.get_by_label("Install file").click();
    harness.run_steps(2);
    assert!(
        harness.query_by_label("Replace My Plugin.jar").is_some(),
        "an existing destination must ask for replacement"
    );
    assert!(
        harness
            .query_by_label("plugins/My Plugin.jar already exists. Replace it?")
            .is_some(),
        "the overwrite confirmation should name the destination"
    );
    assert_eq!(fs::read(&destination).unwrap(), b"first-jar-bytes");
    harness.get_by_label("Replace My Plugin.jar").click();
    harness.run_steps(2);
    wait_for_jobs(&mut harness, 5000);
    assert_eq!(fs::read(&destination).unwrap(), b"second-jar-bytes");

    // Mods are the only destination that accepts a .zip, and a missing mods/
    // folder is created by the same install path.
    let mod_source = incoming.join("Pack.zip");
    fs::write(&mod_source, b"mod-zip-bytes").unwrap();
    let mod_source_text = mod_source.to_string_lossy().into_owned();
    let mods_dir = server_dir("files-install-mod");
    let mut mods = harness_sized(
        make_app(
            &egui::Context::default(),
            vec![server_config(
                "files-install-mod",
                "Files Install Mod",
                &mods_dir,
            )],
        ),
        egui::vec2(WIDTH, HEIGHT),
    );
    mods.get_by_label("Files").click();
    mods.run_steps(2);
    mods.get_by_label("Install file...").click();
    mods.run_steps(2);
    replace_text(&mut mods, "Source path", &mod_source_text);
    mods.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Install into")
        .click();
    mods.run_steps(2);
    mods.get_all_by_label("Mods (mods/)")
        .last()
        .expect("the Mods destination option should be in the combo")
        .click();
    mods.run_steps(2);
    mods.get_by_label("Install file").click();
    mods.run_steps(2);
    wait_for_jobs(&mut mods, 5000);
    assert_eq!(
        fs::read(mods_dir.join("mods/Pack.zip")).unwrap(),
        b"mod-zip-bytes"
    );
    assert!(mods
        .state()
        .toasts
        .iter()
        .any(|toast| toast.text.contains("Installed Pack.zip into mods.")));
    assert!(
        mods.query_by_label("Pack.zip").is_some(),
        "the installed zip should be visible in the mods listing"
    );

    // The form itself must fit the smallest supported window.
    let small_dir = server_dir("files-install-small");
    let mut small = harness_sized(
        make_app(
            &egui::Context::default(),
            vec![server_config(
                "files-install-small",
                "Files Install Small",
                &small_dir,
            )],
        ),
        egui::vec2(1020.0, 640.0),
    );
    small.get_by_label("Files").click();
    small.run_steps(2);
    small.get_by_label("Install file...").click();
    small.run_steps(2);
    let small_screen = (0.0, 0.0, 1020.0, 640.0);
    for label in ["Source path", "Install file", "Cancel install"] {
        assert_inside(
            "files install small",
            label,
            bounds(&small, label),
            small_screen,
        );
    }
    assert_inside(
        "files install small",
        "Install into",
        combo_bounds(&small, "Install into"),
        small_screen,
    );

    // A running server refuses before touching the source.
    let running_dir = server_dir("files-install-running");
    let mut running_app = make_app(
        &egui::Context::default(),
        vec![server_config(
            "files-install-running",
            "Files Install Running",
            &running_dir,
        )],
    );
    {
        let runtime = running_app.runtime("files-install-running");
        runtime.shared.lock().status = Status::Running;
    }
    let mut running = harness_sized(running_app, egui::vec2(WIDTH, HEIGHT));
    running.get_by_label("Files").click();
    running.run_steps(2);
    running.get_by_label("Install file...").click();
    running.run_steps(2);
    replace_text(&mut running, "Source path", &source_text);
    running.get_by_label("Install file").click();
    running.run_steps(2);
    assert!(
        running
            .state()
            .toasts
            .last()
            .is_some_and(|toast| toast.text
                == "Stop the server before installing plugins or mods."),
        "the running server must refuse the install with a specific toast"
    );
    // The same sentence is also the visible form warning; the toast assertion
    // above is the refusal, and the destination must still be absent.
    assert!(!running_dir.join("plugins/My Plugin.jar").exists());

    // A second config for the same folder contributes its live Running state
    // to the guard, even when the selected config itself is stopped.
    let duplicate_dir = server_dir("files-install-duplicate");
    let mut duplicate_app = make_app(
        &egui::Context::default(),
        vec![
            server_config("files-install-owner", "Install Owner", &duplicate_dir),
            server_config("files-install-alias", "Install Alias", &duplicate_dir),
        ],
    );
    duplicate_app.selected = Some("files-install-alias".to_string());
    duplicate_app
        .runtime("files-install-owner")
        .shared
        .lock()
        .status = Status::Running;
    let mut duplicate = harness_sized(duplicate_app, egui::vec2(WIDTH, HEIGHT));
    duplicate.get_by_label("Files").click();
    duplicate.run_steps(2);
    duplicate.get_by_label("Install file...").click();
    duplicate.run_steps(2);
    replace_text(&mut duplicate, "Source path", &source_text);
    duplicate.get_by_label("Install file").click();
    duplicate.run_steps(2);
    assert!(
        duplicate
            .state()
            .toasts
            .last()
            .is_some_and(|toast| toast.text
                == "Stop the server before installing plugins or mods."),
        "a JVM under a duplicate config for the same folder must refuse the install"
    );
    assert!(!duplicate_dir.join("plugins/My Plugin.jar").exists());

    // A folder-owning restore/migration job refuses through the same guard.
    let busy_dir = server_dir("files-install-busy");
    let mut busy_app = make_app(
        &egui::Context::default(),
        vec![server_config(
            "files-install-busy",
            "Files Install Busy",
            &busy_dir,
        )],
    );
    busy_app.jobs.push(running_job(
        Some("files-install-busy"),
        Some(&busy_dir),
        JobKind::Restore {
            server_id: "files-install-busy".to_string(),
            archive_name: "test.zip".to_string(),
        },
    ));
    let mut busy = harness_sized(busy_app, egui::vec2(WIDTH, HEIGHT));
    busy.get_by_label("Files").click();
    busy.run_steps(2);
    busy.get_by_label("Install file...").click();
    busy.run_steps(2);
    replace_text(&mut busy, "Source path", &source_text);
    busy.get_by_label("Install file").click();
    busy.run_steps(2);
    assert!(
        busy.state()
            .toasts
            .last()
            .is_some_and(|toast| toast.text
                == "Wait for the background job to finish before installing files."),
        "an in-flight folder job must refuse the install with a specific toast"
    );
    assert!(busy
        .query_by_label(
            "A background job is using this folder. Wait for it to finish before installing."
        )
        .is_some());
    assert!(!busy_dir.join("plugins/My Plugin.jar").exists());

    // Start waits for an install as well, so the server cannot boot while a
    // plugin/mod is briefly missing from the folder during a swap.
    busy.state_mut().jobs.clear();
    busy.state_mut().jobs.push(running_job(
        Some("files-install-busy"),
        Some(&busy_dir),
        JobKind::InstallFile {
            server_id: "files-install-busy".to_string(),
            relative: PathBuf::from("plugins/My Plugin.jar"),
            source: source.clone(),
        },
    ));
    busy.state_mut().start_server("files-install-busy");
    assert_eq!(
        busy.state().status_of("files-install-busy"),
        Status::Stopped,
        "an in-flight install must block Start"
    );
    assert!(
        busy.state().toasts.last().is_some_and(|toast| toast.text
            == "Wait for the plugin/mod install to finish before starting the server."),
        "Start should explain that the install is still running"
    );

    // A Modrinth download is an install too; it must block Start through the
    // same in-flight predicate.
    busy.state_mut().jobs.clear();
    busy.state_mut().jobs.push(running_job(
        Some("files-install-busy"),
        Some(&busy_dir),
        JobKind::CatalogInstall {
            server_id: "files-install-busy".to_string(),
            relatives: vec![PathBuf::from("plugins/Catalog.jar")],
            project: "Catalog Plugin".to_string(),
            cancel: Arc::new(AtomicBool::new(false)),
        },
    ));
    busy.state_mut().start_server("files-install-busy");
    assert_eq!(
        busy.state().status_of("files-install-busy"),
        Status::Stopped,
        "an in-flight catalog install must block Start"
    );
    assert!(
        busy.state().toasts.last().is_some_and(|toast| toast.text
            == "Wait for the plugin/mod install to finish before starting the server."),
        "Start should explain that the catalog install is still running"
    );

    // A copy that fails after the form closed reopens it with the source and
    // destination, so the specific error can be retried without retyping.
    let ctx = busy.state().ctx.clone();
    busy.state_mut().jobs.clear();
    let failed = running_job(
        Some("files-install-busy"),
        Some(&busy_dir),
        JobKind::InstallFile {
            server_id: "files-install-busy".to_string(),
            relative: PathBuf::from("mods/Broken.zip"),
            source: PathBuf::from(&source_text),
        },
    );
    {
        let mut progress = failed.progress.lock().unwrap();
        progress.done = true;
        progress.error = Some("disk full".to_string());
    }
    busy.state_mut().jobs.push(failed);
    busy.state_mut().tick(&ctx);
    let files = &busy
        .state()
        .server_ui
        .get("files-install-busy")
        .expect("server ui")
        .files;
    assert!(
        files.install_open,
        "a failed install should reopen the form"
    );
    assert_eq!(files.install_source, source_text);
    assert_eq!(files.install_destination, InstallDestination::Mods);
    assert!(files.install_replace.is_none());
    assert!(
        busy.state()
            .toasts
            .last()
            .is_some_and(|toast| toast.text.contains("disk full")),
        "the failure toast should carry the specific copy error"
    );

    // A success for one job must not close a different form the user opened
    // while that job was finishing; only the starting request closes its form.
    let completed = running_job(
        Some("files-install-busy"),
        Some(&busy_dir),
        JobKind::InstallFile {
            server_id: "files-install-busy".to_string(),
            relative: PathBuf::from("plugins/Done.jar"),
            source: PathBuf::from(&source_text),
        },
    );
    {
        let mut progress = completed.progress.lock().unwrap();
        progress.done = true;
    }
    busy.state_mut().jobs.clear();
    busy.state_mut().jobs.push(completed);
    busy.state_mut().tick(&ctx);
    let files = &busy
        .state()
        .server_ui
        .get("files-install-busy")
        .expect("server ui")
        .files;
    assert!(
        files.install_open,
        "another job's success must not close a newly opened form"
    );
    assert_eq!(files.install_source, source_text);
    assert_eq!(files.install_destination, InstallDestination::Mods);
}

fn browse_request_path(stream: &mut std::net::TcpStream) -> String {
    let mut request = Vec::new();
    let mut chunk = [0u8; 2048];
    loop {
        let read = stream.read(&mut chunk).unwrap_or(0);
        if read == 0 {
            break;
        }
        request.extend_from_slice(&chunk[..read]);
        if request.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&request)
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/")
        .to_string()
}

fn write_response(stream: &mut std::net::TcpStream, status: &str, content_type: &str, body: &[u8]) {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .unwrap();
    stream.write_all(body).unwrap();
}

fn browse_response(stream: &mut std::net::TcpStream, content_type: &str, body: &[u8]) {
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .unwrap();
    stream.write_all(body).unwrap();
}

/// Serves the Modrinth v2 endpoints the browse tab uses. The project has only
/// a 26.3 build, while the server is 26.4, so the nearest-version path is real.
type BrowseHttpServer = (
    u16,
    Arc<Mutex<Vec<String>>>,
    Arc<AtomicBool>,
    std::thread::JoinHandle<()>,
);

fn browse_http() -> BrowseHttpServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let keep_running = stop.clone();
    let handle = std::thread::spawn(move || {
        while !keep_running.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // Windows can let an accepted socket inherit the listener's
                    // nonblocking mode. Handle this request as a normal blocking
                    // connection, or the request read can lose the path.
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(3)))
                        .unwrap();
                    let path = browse_request_path(&mut stream);
                    seen.lock().unwrap().push(path.clone());
                    if path.starts_with("/search") {
                        let offset = path
                            .split("offset=")
                            .nth(1)
                            .and_then(|value| value.split('&').next())
                            .and_then(|value| value.parse::<usize>().ok())
                            .unwrap_or(0);
                        let client_only = path.contains("client-pack");
                        let server_pack = path.contains("server-pack");
                        let mut hits = Vec::new();
                        let total = if client_only || server_pack { 1 } else { 25 };
                        for index in offset..(offset + 20).min(total) {
                            let (slug, title, versions, project_type, server_side) = if server_pack
                            {
                                (
                                    "server-pack".to_string(),
                                    "Server Pack".to_string(),
                                    "26.4",
                                    "modpack",
                                    "required",
                                )
                            } else if client_only {
                                (
                                    "client-pack".to_string(),
                                    "Client Pack".to_string(),
                                    "26.4",
                                    "modpack",
                                    "unsupported",
                                )
                            } else if index == 0 {
                                (
                                    "multiverse-core".to_string(),
                                    "Multiverse-Core".to_string(),
                                    "26.4",
                                    "plugin",
                                    "required",
                                )
                            } else if index == 24 {
                                (
                                    "legacy-pack".to_string(),
                                    "Legacy Pack".to_string(),
                                    "26.3",
                                    "plugin",
                                    "required",
                                )
                            } else {
                                (
                                    format!("project-{index}"),
                                    format!("Test Project {index}"),
                                    "26.4",
                                    "plugin",
                                    "required",
                                )
                            };
                            hits.push(format!(
                                r#"{{"project_id":"id-{index}","slug":"{slug}","title":"{title}","description":"A small plugin that adds useful commands and a friendly admin menu.","author":"PlayerOne","downloads":12345,"icon_url":"","latest_version":"v1","versions":["{versions}"],"categories":["paper","fabric","adventure"],"project_type":"{project_type}","server_side":"{server_side}"}}"#
                            ));
                        }
                        let body = format!(
                            r#"{{"hits":[{}],"total_hits":{total},"offset":{offset},"limit":20}}"#,
                            hits.join(",")
                        );
                        browse_response(&mut stream, "application/json", body.as_bytes());
                    } else if path.starts_with("/tag/game_version") {
                        browse_response(
                            &mut stream,
                            "application/json",
                            br#"[{"game_version":"26.4","version_type":"release"},{"game_version":"26.3","version_type":"release"}]"#,
                        );
                    } else if path.starts_with("/tag/loader") {
                        browse_response(
                            &mut stream,
                            "application/json",
                            br#"[{"name":"paper","supported_project_types":["plugin"]},{"name":"fabric","supported_project_types":["mod"]}]"#,
                        );
                    } else if path.starts_with("/tag/category") {
                        browse_response(
                            &mut stream,
                            "application/json",
                            br#"[{"name":"Adventure","project_type":"plugin","header":"categories"}]"#,
                        );
                    } else if path.starts_with("/project/server-pack/version") {
                        let size = include_bytes!("fixtures/server-pack.mrpack").len();
                        let body = format!(
                            r#"[{{"id":"v1","name":"Release","version_number":"1.0","version_type":"release","game_versions":["26.4"],"loaders":["fabric"],"date_published":"2026-12-01T00:00:00Z","environment":"server","files":[{{"url":"http://127.0.0.1:{port}/download/server-pack.mrpack","filename":"server-pack.mrpack","primary":true,"size":{size}}}],"dependencies":[]}}]"#
                        );
                        browse_response(&mut stream, "application/json", body.as_bytes());
                    } else if path.starts_with("/project/") && path.ends_with("/version") {
                        let body = format!(
                            r#"[{{"id":"v1","name":"Release","version_number":"5.4.1","version_type":"release","game_versions":["26.3"],"loaders":["paper"],"date_published":"2026-12-01T00:00:00Z","environment":"server","files":[{{"url":"http://127.0.0.1:{port}/download/Multiverse-Core-5.4.1.jar","filename":"Multiverse-Core-5.4.1.jar","primary":true,"size":1024}}],"dependencies":[]}}]"#
                        );
                        browse_response(&mut stream, "application/json", body.as_bytes());
                    } else if path.starts_with("/download/") {
                        browse_response(
                            &mut stream,
                            "application/java-archive",
                            b"PK\x03\x04test-jar",
                        );
                    } else {
                        browse_response(&mut stream, "text/plain", b"not found");
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (port, requests, stop, handle)
}

#[test]
fn mods_browse_tab_shows_a_dense_list_and_offers_the_nearest_build() {
    let _guard = serial();
    let _scratch = scratch();
    let (port, requests, stop, server) = browse_http();
    let dir = server_dir("mods-browse");
    let mut cfg = server_config("mods-browse", "Browse Server", &dir);
    cfg.software = "Paper".to_string();
    cfg.version = "26.4".to_string();
    let mut app = make_app(&egui::Context::default(), vec![cfg]);
    app.catalog_base = format!("http://127.0.0.1:{port}");
    let mut harness = harness(app);

    harness.get_by_label("Mods & Plugins").click();
    harness.run_steps(2);
    assert_eq!(harness.state().tab, Tab::Mods);
    wait_until(&mut harness, Duration::from_secs(8), |harness| {
        harness
            .state()
            .server_ui
            .get("mods-browse")
            .is_some_and(|state| !state.catalog.browse.results.is_empty())
    });
    render(&mut harness);
    assert!(harness.query_by_label("Multiverse-Core").is_some());
    assert!(harness.query_by_label("20 shown").is_some());
    assert!(
        harness
            .query_by_label("Not for this server version")
            .is_none(),
        "the server-version filter must hide projects that do not support 26.4"
    );
    let browse = &harness
        .state()
        .server_ui
        .get("mods-browse")
        .unwrap()
        .catalog
        .browse;
    assert_eq!(
        browse.game_version.as_deref(),
        Some("26.4"),
        "the game-version filter starts on the server's version"
    );
    assert_eq!(
        browse.loader.as_deref(),
        Some("paper"),
        "the loader filter starts on the server's loader"
    );
    assert!(harness.query_by_label("Game version").is_some());
    assert!(harness.query_by_label("Loader").is_some());
    assert!(harness.query_by_label("Category").is_some());
    assert!(
        harness.query_by_label("Search Modrinth").is_some(),
        "the search field should be present without a Search button"
    );
    snapshot_only(&mut harness, "mods_browse_list");

    replace_text(&mut harness, "Search Modrinth", "multiverse");
    wait_until(&mut harness, Duration::from_secs(8), |harness| {
        requests
            .lock()
            .unwrap()
            .iter()
            .any(|path| path.contains("query=multiverse"))
            && harness
                .state()
                .server_ui
                .get("mods-browse")
                .is_some_and(|state| {
                    state.catalog.browse.query == "multiverse"
                        && !state.catalog.browse.page.running()
                        && !state.catalog.browse.results.is_empty()
                })
    });
    render(&mut harness);
    harness.get_by_label("Multiverse-Core").click();
    harness.run_steps(2);
    wait_until(&mut harness, Duration::from_secs(8), |harness| {
        harness
            .state()
            .server_ui
            .get("mods-browse")
            .and_then(|state| state.catalog.browse.detail.as_ref())
            .is_some_and(|detail| detail.loaded && detail.error.is_none())
    });
    render(&mut harness);
    assert!(
        harness.query_by_label("Open on Modrinth").is_some(),
        "the detail view must offer the project in the system browser on every platform"
    );
    assert!(harness
        .query_by_label("Install Multiverse-Core-5.4.1.jar")
        .is_some());
    assert!(
        harness
            .get_all_by_label("Cannot install this build: Not compatible with Minecraft 26.4: this build is for Minecraft 26.3. No file will be placed.")
            .next()
            .is_some(),
        "the detail view must explain why the nearest build does not fit"
    );
    assert!(harness
        .query_by_label("Change the server version in Settings")
        .is_some());
    snapshot_only(&mut harness, "mods_browse_detail");
    // The install button is disabled for a mismatched build and places no file.
    harness
        .get_by_label("Install Multiverse-Core-5.4.1.jar")
        .click();
    harness.run_steps(2);
    assert!(harness.state().jobs.is_empty());
    assert!(!dir.join("plugins/Multiverse-Core-5.4.1.jar").exists());
    harness.get_by_label("Back to results").click();
    wait_until(&mut harness, Duration::from_secs(8), |harness| {
        harness
            .state()
            .server_ui
            .get("mods-browse")
            .is_some_and(|state| state.catalog.browse.detail.is_none())
    });
    render(&mut harness);
    for _ in 0..4 {
        scroll(&mut harness, egui::pos2(800.0, 650.0), -600.0);
        harness.run_steps(3);
    }
    wait_until(&mut harness, Duration::from_secs(8), |harness| {
        harness
            .state()
            .server_ui
            .get("mods-browse")
            .is_some_and(|state| state.catalog.browse.results.len() >= 24)
    });
    render(&mut harness);
    assert!(harness.query_by_label("Test Project 23").is_some());
    assert!(
        harness.query_by_label("Legacy Pack").is_none(),
        "a project for another game version must not enter the filtered list"
    );
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .any(|path| path.contains("offset=20")),
        "reaching the end must request the next page"
    );
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .any(|path| path.starts_with("/project/multiverse-core/version")),
        "the detail view must ask the source for live versions"
    );
    stop.store(true, Ordering::Relaxed);
    server.join().unwrap();
}

#[test]
fn client_only_modpack_and_shader_show_a_clear_notice_before_install() {
    let _guard = serial();
    let _scratch = scratch();
    let (port, requests, stop, server) = browse_http();
    let dir = server_dir("mods-browse-client");
    let mut cfg = server_config("mods-browse-client", "Client Browse", &dir);
    cfg.software = "Fabric".to_string();
    cfg.version = "26.4".to_string();
    let mut app = make_app(&egui::Context::default(), vec![cfg]);
    app.catalog_base = format!("http://127.0.0.1:{port}");
    let mut harness = harness(app);

    harness.get_by_label("Mods & Plugins").click();
    harness.run_steps(2);
    wait_until(&mut harness, Duration::from_secs(8), |harness| {
        harness
            .state()
            .server_ui
            .get("mods-browse-client")
            .is_some_and(|state| !state.catalog.browse.results.is_empty())
    });

    harness.get_by_label("Modpacks").click();
    harness.run_steps(2);
    wait_until(&mut harness, Duration::from_secs(8), |harness| {
        requests
            .lock()
            .unwrap()
            .iter()
            .any(|path| path.contains("modpack"))
            && harness
                .state()
                .server_ui
                .get("mods-browse-client")
                .is_some_and(|state| {
                    state.catalog.browse.kind == crafthost::content_source::ContentKind::Modpacks
                        && !state.catalog.browse.page.running()
                })
    });
    render(&mut harness);
    harness.get_by_label("Multiverse-Core").click();
    wait_until(&mut harness, Duration::from_secs(8), |harness| {
        harness
            .state()
            .server_ui
            .get("mods-browse-client")
            .and_then(|state| state.catalog.browse.detail.as_ref())
            .is_some_and(|detail| detail.loaded && detail.error.is_none())
    });
    render(&mut harness);
    // A project that declares a server part shows the modpack section, not the
    // client-side notice. This stub has no .mrpack build, so no install button.
    assert!(harness
        .query_by_label("Modpack with a server part")
        .is_some());
    assert!(harness
        .query_by_label("Modpack server install is not available")
        .is_none());
    assert!(harness
        .query_by_label("Install Multiverse-Core-5.4.1.jar")
        .is_none());

    harness.get_by_label("Back to results").click();
    harness.run_steps(2);
    replace_text(&mut harness, "Search Modrinth", "client-pack");
    wait_until(&mut harness, Duration::from_secs(8), |harness| {
        harness
            .state()
            .server_ui
            .get("mods-browse-client")
            .is_some_and(|state| {
                !state.catalog.browse.page.running()
                    && state
                        .catalog
                        .browse
                        .results
                        .iter()
                        .any(|hit| hit.slug == "client-pack")
            })
    });
    render(&mut harness);
    harness.get_by_label("Client Pack").click();
    wait_until(&mut harness, Duration::from_secs(8), |harness| {
        harness
            .state()
            .server_ui
            .get("mods-browse-client")
            .and_then(|state| state.catalog.browse.detail.as_ref())
            .is_some_and(|detail| detail.loaded && detail.error.is_none())
    });
    render(&mut harness);
    assert!(harness
        .query_by_label("Client-side modpack - not installed on this server")
        .is_some());
    assert!(harness
        .query_by_label("This modpack only runs in the game client. Crafthost does not install it on this server. Every player must install it in their own client.")
        .is_some());
    assert!(harness
        .query_by_label("Install Multiverse-Core-5.4.1.jar")
        .is_none());

    harness.get_by_label("Back to results").click();
    harness.run_steps(2);
    harness.get_by_label("Shaders").click();
    harness.run_steps(2);
    wait_until(&mut harness, Duration::from_secs(8), |harness| {
        harness
            .state()
            .server_ui
            .get("mods-browse-client")
            .is_some_and(|state| {
                state.catalog.browse.kind == crafthost::content_source::ContentKind::Shaders
                    && !state.catalog.browse.page.running()
                    && !state.catalog.browse.results.is_empty()
            })
    });
    render(&mut harness);
    harness.get_by_label("Client Pack").click();
    wait_until(&mut harness, Duration::from_secs(8), |harness| {
        harness
            .state()
            .server_ui
            .get("mods-browse-client")
            .and_then(|state| state.catalog.browse.detail.as_ref())
            .is_some_and(|detail| detail.loaded && detail.error.is_none())
    });
    render(&mut harness);
    assert!(harness
        .query_by_label("Client-side shader - not installed on this server")
        .is_some());
    assert!(harness
        .query_by_label("Shaders only run in the game client. Crafthost does not install this shader on this server. Every player must install it in their own client.")
        .is_some());
    assert!(harness
        .query_by_label("Install Multiverse-Core-5.4.1.jar")
        .is_none());

    harness.get_by_label("Back to results").click();
    harness.run_steps(2);
    harness.get_by_label("Modpacks").click();
    harness.run_steps(2);
    replace_text(&mut harness, "Search Modrinth", "server-pack");
    wait_until(&mut harness, Duration::from_secs(8), |harness| {
        harness
            .state()
            .server_ui
            .get("mods-browse-client")
            .is_some_and(|state| {
                !state.catalog.browse.page.running()
                    && state
                        .catalog
                        .browse
                        .results
                        .iter()
                        .any(|hit| hit.slug == "server-pack")
            })
    });
    render(&mut harness);
    harness.get_by_label("Server Pack").click();
    wait_until(&mut harness, Duration::from_secs(8), |harness| {
        harness
            .state()
            .server_ui
            .get("mods-browse-client")
            .and_then(|state| state.catalog.browse.detail.as_ref())
            .is_some_and(|detail| detail.loaded && detail.error.is_none())
    });
    render(&mut harness);
    assert!(harness
        .query_by_label("Modpack with a server part")
        .is_some());
    assert!(harness.query_by_label("Install server part").is_some());
    assert!(harness
        .query_by_label("Modpack server install is not available")
        .is_none());

    stop.store(true, Ordering::Relaxed);
    server.join().unwrap();
}

#[test]
#[ignore = "hits the live Modrinth API; run only for a live layout screenshot"]
fn mods_browse_live_snapshot() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("mods-browse-live");
    let mut cfg = server_config("mods-browse-live", "Browse Live", &dir);
    cfg.software = "Paper".to_string();
    cfg.version = "26.4".to_string();
    let app = make_app(&egui::Context::default(), vec![cfg]);
    let mut harness = harness(app);
    harness.get_by_label("Mods & Plugins").click();
    harness.run_steps(2);
    replace_text(&mut harness, "Search Modrinth", "Multiverse-Core");
    wait_until(&mut harness, Duration::from_secs(25), |harness| {
        harness.query_by_label("Multiverse-Core").is_some()
    });
    std::thread::sleep(Duration::from_secs(1));
    harness.run_steps(4);
    snapshot_only(&mut harness, "mods_browse_live_list");
    harness.get_by_label("Multiverse-Core").click();
    wait_until(&mut harness, Duration::from_secs(25), |harness| {
        harness
            .query_by_label("Install Multiverse-Core-5.8.3-pre.jar")
            .is_some()
            || harness
                .query_by_label("Change the server version in Settings")
                .is_some()
    });
    std::thread::sleep(Duration::from_secs(1));
    harness.run_steps(4);
    snapshot_only(&mut harness, "mods_browse_live_detail");
}

#[test]
fn mods_browse_falls_back_to_the_curated_list_when_modrinth_is_offline() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("mods-fallback");
    let mut cfg = server_config("mods-fallback", "Fallback Server", &dir);
    cfg.software = "Fabric".to_string();
    cfg.version = "1.21.4".to_string();
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let mut app = make_app(&egui::Context::default(), vec![cfg]);
    app.catalog_base = format!("http://127.0.0.1:{port}");
    let mut harness = harness(app);

    harness.get_by_label("Mods & Plugins").click();
    harness.run_steps(2);
    wait_until(&mut harness, Duration::from_secs(12), |harness| {
        harness
            .state()
            .server_ui
            .get("mods-fallback")
            .is_some_and(|state| {
                let browse = &state.catalog.browse;
                browse.searched && !browse.page.running() && browse.fallback
            })
    });
    render(&mut harness);
    assert!(
        harness
            .query_by_label(
                "Modrinth is unreachable. Showing the built-in curated list for this server; \
                 project details, installs and update checks need the Modrinth API."
            )
            .is_some(),
        "the fallback list must explain why it is shown"
    );
    assert!(harness.query_by_label("Lithium").is_some());
    assert!(harness.query_by_label("Fabric API").is_some());
    assert!(
        harness.query_by_label("Create").is_none(),
        "a Forge-only fallback project must not show on a Fabric server"
    );
    assert!(harness.query_by_label("Retry Modrinth").is_some());

    replace_text(&mut harness, "Search Modrinth", "lithium");
    wait_until(&mut harness, Duration::from_secs(12), |harness| {
        harness
            .state()
            .server_ui
            .get("mods-fallback")
            .is_some_and(|state| {
                let browse = &state.catalog.browse;
                browse.fallback && browse.results.len() == 1 && browse.results[0].slug == "lithium"
            })
    });
    render(&mut harness);
    assert!(harness.query_by_label("Lithium").is_some());
    assert!(
        harness.query_by_label("Fabric API").is_none(),
        "the typed query must filter the fallback list"
    );
}

#[test]
fn installed_mod_offers_a_direct_update_button_for_an_available_build() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("mods-update-button");
    fs::create_dir_all(dir.join("mods")).unwrap();
    fs::write(dir.join("mods/lithium.jar"), b"old build").unwrap();
    fs::write(dir.join("mods/JEI.jar"), b"already current build").unwrap();
    let mut cfg = server_config("mods-update-button", "Update Server", &dir);
    cfg.software = "Fabric".to_string();
    cfg.version = "1.21.4".to_string();
    let mut app = make_app(&egui::Context::default(), vec![cfg]);
    app.catalog_base = "http://127.0.0.1:9".to_string();
    let mut harness = harness(app);
    harness.get_by_label("Mods & Plugins").click();
    harness.run_steps(2);
    harness.get_by_label("Installed").click();
    harness.run_steps(2);
    let choice = crafthost::content_source::VersionChoice {
        version: crafthost::content_source::ProjectVersion {
            id: "new-version".to_string(),
            version_number: "0.15.0".to_string(),
            game_versions: vec!["1.21.4".to_string()],
            loaders: vec!["fabric".to_string()],
            environment: "server_only".to_string(),
            files: vec![crafthost::content_source::VersionFile {
                url: "http://127.0.0.1:9/lithium-0.15.0.jar".to_string(),
                filename: "lithium-0.15.0.jar".to_string(),
                primary: true,
                size: 12,
            }],
            ..Default::default()
        },
        game_version: "1.21.4".to_string(),
        exact: true,
        relation: crafthost::content_source::VersionRelation::Exact,
        file: crafthost::content_source::VersionFile {
            url: "http://127.0.0.1:9/lithium-0.15.0.jar".to_string(),
            filename: "lithium-0.15.0.jar".to_string(),
            primary: true,
            size: 12,
        },
    };
    let record = crafthost::content_install::InstallRecord {
        project_id: "gvQqBUqZ".to_string(),
        slug: "lithium".to_string(),
        title: "Lithium".to_string(),
        version_id: "old-version".to_string(),
        version_number: "0.14.0".to_string(),
        game_version: "1.21.4".to_string(),
        loader: "fabric".to_string(),
        kind: crafthost::content_install::InstallContentKind::Mods,
        file_name: "lithium.jar".to_string(),
        installed_at_unix: 1,
        required_dependencies: Vec::new(),
    };
    let browse = &mut harness
        .state_mut()
        .server_ui
        .get_mut("mods-update-button")
        .unwrap()
        .catalog
        .browse;
    browse.show_installed = true;
    browse.records = vec![record];
    browse.records_loaded = true;
    browse.update_check_key =
        Some("mods-update-button|Fabric|1.21.4|lithium.jar:old-version".to_string());
    browse.update_hints.insert(
        "lithium.jar".to_string(),
        "Update available: 0.15.0".to_string(),
    );
    browse
        .update_choices
        .insert("lithium.jar".to_string(), choice);
    browse.installed_rows_loaded = false;
    render(&mut harness);
    let browse = &harness
        .state()
        .server_ui
        .get("mods-update-button")
        .unwrap()
        .catalog
        .browse;
    assert_eq!(
        browse.update_hints.get("lithium.jar").map(String::as_str),
        Some("Update available: 0.15.0")
    );
    let update = harness.get_by_label("Update");
    assert!(!update.is_disabled(), "the update button must be clickable");
    update.click();
    harness.run_steps(2);
    let browse = &harness
        .state()
        .server_ui
        .get("mods-update-button")
        .unwrap()
        .catalog
        .browse;
    assert!(
        browse.records.is_empty(),
        "clicking Update must start the install and reload source records"
    );
    assert!(
        !harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.error && toast.text.contains("Cannot install")),
        "the injected update choice is compatible and must not be refused"
    );
    wait_for_jobs(&mut harness, 5_000);
}

#[test]
fn mrpack_import_preparation_detects_loader_and_prefills_the_new_server_form() {
    let _guard = serial();
    let _scratch = scratch();
    let path = ui_root().join("fixtures/prepared-neoforge.mrpack");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = fs::File::create(&path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("modrinth.index.json", options).unwrap();
    zip.write_all(
        br#"{"formatVersion":1,"game":"minecraft","versionId":"3.2","name":"Prepared NeoForge Pack","files":[{"path":"mods/server.jar","hashes":{"sha1":"0000000000000000000000000000000000000000"},"env":{"client":"required","server":"required"},"downloads":["https://cdn.example.test/server.jar"]},{"path":"mods/client.jar","hashes":{"sha1":"0000000000000000000000000000000000000000"},"env":{"client":"required","server":"unsupported"},"downloads":["https://cdn.example.test/client.jar"]}],"dependencies":{"minecraft":"1.21.4","neoforge":"21.4.10"}}"#,
    )
    .unwrap();
    zip.finish().unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.open_new_server();
    app.prepare_mrpack_file(&path);
    assert_eq!(app.new.server_type, ServerFlavor::NeoForge);
    assert_eq!(app.new.version, "1.21.4");
    assert_eq!(app.new.loader_version, "21.4.10");
    assert_eq!(app.new.name, "Prepared NeoForge Pack");
    assert!(app.new.dir.contains("prepared-neoforge-pack"));
    let preview = app.new.mrpack_preview.as_ref().expect("preview stored");
    assert_eq!(preview.server_files, 1);
    assert_eq!(preview.skipped_client_only, 1);

    let mut harness = harness(app);
    render(&mut harness);
    assert!(harness.query_by_label("Modpack import prepared").is_some());
    assert!(
        harness
            .query_by_label(
                "Prepared NeoForge Pack 3.2: NeoForge 1.21.4 (loader 21.4.10) - 1 server file, 1 client-only skipped."
            )
            .is_some(),
        "the preparation must show detected loader, version and file counts"
    );
    assert!(
        harness
            .query_by_label(
                "Create server installs this loader and Minecraft version first, then writes a backup and installs the modpack files. Existing files that would be replaced stop the install and are listed."
            )
            .is_some(),
        "preparation must explain the install, backup and conflict check"
    );
    assert!(harness.query_by_label("Import modpack (.mrpack)").is_some());
}

#[test]
fn mrpack_created_server_installs_backup_and_reports_existing_mod_conflict() {
    let _guard = serial();
    let _scratch = scratch();
    let fixture_dir = ui_root().join("fixtures/mrpack-install");
    let _ = fs::remove_dir_all(&fixture_dir);
    fs::create_dir_all(&fixture_dir).unwrap();
    let mod_bytes = b"installed mod payload".to_vec();
    let mod_file = fixture_dir.join("source-mod.jar");
    fs::write(&mod_file, &mod_bytes).unwrap();
    let mod_sha1 = crafthost::content_install::sha1_file(&mod_file).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let served = mod_bytes.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let read = stream.read(&mut chunk).unwrap_or(0);
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    served.len()
                )
                .as_bytes(),
            );
            let _ = stream.write_all(&served);
        }
    });
    let pack_path = fixture_dir.join("install-me.mrpack");
    {
        let file = fs::File::create(&pack_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("modrinth.index.json", options).unwrap();
        zip.write_all(
            format!(
                r#"{{"formatVersion":1,"game":"minecraft","versionId":"1.0","name":"Install Me Pack","files":[{{"path":"mods/server-mod.jar","hashes":{{"sha1":"{mod_sha1}"}},"env":{{"client":"required","server":"required"}},"downloads":["http://127.0.0.1:{port}/mods/server-mod.jar"],"fileSize":{}}}],"dependencies":{{"minecraft":"1.21.4","fabric-loader":"0.16.10"}}}}"#,
                mod_bytes.len()
            )
            .as_bytes(),
        )
        .unwrap();
        zip.start_file("overrides/config/pack.cfg", options)
            .unwrap();
        zip.write_all(b"pack=true\n").unwrap();
        zip.finish().unwrap();
    }

    let (loader_port, _requests) = loader_http(false);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let quilt_launcher = tiny_launcher_jar();
    let mut app = make_app(&egui::Context::default(), Vec::new());
    app.loader_sources = crafthost::loader::Sources {
        fabric: format!("http://127.0.0.1:{loader_port}/fabric/v2"),
        quilt: format!("http://127.0.0.1:{loader_port}/quilt/v3"),
        forge: format!("http://127.0.0.1:{loader_port}/forge"),
        neoforge: format!("http://127.0.0.1:{loader_port}/neoforge"),
    };
    app.software_sources.modrinth = format!("http://127.0.0.1:{loader_port}");
    app.java_list = vec![JavaInstall {
        path: "C:/fake/java.exe".to_string(),
        version: Some("21.0.1".to_string()),
    }];
    app.installer_runner = loader_installer_double(quilt_launcher, calls);
    let mut harness = harness(app);
    let target = ui_root().join("servers/mrpack-installed");
    open_new_server_for_loader(&mut harness, "Initial", &target);
    harness.state_mut().prepare_mrpack_file(&pack_path);
    harness.state_mut().new.start_after_create = false;
    wait_for_loader_list(&mut harness, "Fabric");
    harness.get_by_label("Create server").click();
    wait_until(&mut harness, Duration::from_secs(20), |harness| {
        harness.state().cfg.servers.len() == 1
            && harness.state().jobs.is_empty()
            && harness.state().cfg.servers[0]
                .dir
                .join("mods/server-mod.jar")
                .is_file()
    });
    let server = harness.state().cfg.servers[0].clone();
    assert_eq!(
        fs::read(server.dir.join("mods/server-mod.jar")).unwrap(),
        mod_bytes
    );
    assert_eq!(
        fs::read_to_string(server.dir.join("config/pack.cfg")).unwrap(),
        "pack=true\n"
    );
    let backups_before = fs::read_dir(crafthost::backup::backups_dir(&server.dir))
        .map(|entries| entries.flatten().count())
        .unwrap_or(0);
    assert!(
        backups_before >= 1,
        "the modpack install must write a backup first"
    );

    harness
        .state_mut()
        .start_local_modpack_install(&server.id, &pack_path);
    wait_until(&mut harness, Duration::from_secs(10), |harness| {
        harness.state().jobs.is_empty()
            && harness
                .state()
                .toasts
                .iter()
                .any(|toast| toast.error && toast.text.contains("mods/server-mod.jar"))
    });
    assert!(
        harness.state().toasts.iter().any(|toast| toast.error
            && toast.text.contains("already exist")
            && toast.text.contains("No files were changed")),
        "an existing mod must be reported before anything is written"
    );
    assert_eq!(
        fs::read(server.dir.join("mods/server-mod.jar")).unwrap(),
        mod_bytes
    );
    let backups_after = fs::read_dir(crafthost::backup::backups_dir(&server.dir))
        .map(|entries| entries.flatten().count())
        .unwrap_or(0);
    assert_eq!(
        backups_after, backups_before,
        "a conflict must stop before writing another backup or any pack file"
    );
}

fn write_resource_pack(path: &Path, description: &str, files: &[(&str, &[u8])]) {
    write_resource_pack_with_meta(
        path,
        format!(r#"{{"pack":{{"pack_format":15,"description":"{description}"}}}}"#).as_bytes(),
        files,
    );
}

fn write_resource_pack_with_meta(path: &Path, meta: &[u8], files: &[(&str, &[u8])]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let file = fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("pack.mcmeta", options).unwrap();
    zip.write_all(meta).unwrap();
    for (name, bytes) in files {
        zip.start_file(*name, options).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap();
}

#[test]
fn several_required_resource_packs_are_merged_and_served_with_a_real_hash() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("mods-serve-pack");
    write_resource_pack(
        &dir.join("resourcepacks/Alpha.zip"),
        "Alpha",
        &[("assets/shared.txt", b"alpha"), ("assets/a.txt", b"a")],
    );
    write_resource_pack(
        &dir.join("resourcepacks/Zulu.zip"),
        "Zulu",
        &[("assets/shared.txt", b"zulu"), ("assets/z.txt", b"z")],
    );
    fs::write(
        dir.join("server.properties"),
        "motd=Hello\nlevel-name=world\nrequire-resource-pack=false\n",
    )
    .unwrap();
    let mut cfg = server_config("mods-serve-pack", "Pack Server", &dir);
    cfg.software = "Paper".to_string();
    cfg.version = "26.4".to_string();
    let app = make_app(&egui::Context::default(), vec![cfg]);
    let mut harness = harness(app);

    harness.get_by_label("Mods & Plugins").click();
    harness.run_steps(2);
    harness.get_by_label("Resource Packs").click();
    harness.run_steps(2);
    harness.get_by_label("Installed").click();
    harness.run_steps(2);
    assert!(harness.query_by_label("Alpha.zip").is_some());
    harness.get_all_by_label("Use").next().unwrap().click();
    harness.run_steps(1);
    harness.get_all_by_label("Use").last().unwrap().click();
    harness.run_steps(1);
    assert_eq!(
        harness
            .state()
            .server_ui
            .get("mods-serve-pack")
            .unwrap()
            .catalog
            .browse
            .selected_packs
            .len(),
        2,
        "both resource packs must be selected"
    );
    harness.run_steps(2);
    harness.get_by_label("Serve required pack (2)").click();
    harness.run_steps(2);
    assert!(harness
        .query_by_label("Serve 2 required packs as one pack")
        .is_some());
    assert!(harness.query_by_label("Pack link").is_some());
    assert!(
        harness
            .query_by_label("https://example.com/pack.zip")
            .is_none(),
        "the link must be prefilled, not a placeholder"
    );
    assert!(harness
        .query_by_label(
            "This computer only. Tick network sharing to let friends on your network use it."
        )
        .is_some());
    assert!(
        !harness.state().pack_lan,
        "network sharing must be off until the owner ticks it"
    );
    assert!(
        harness
            .query_by_label("Let players on this network download this pack")
            .is_some(),
        "the LAN choice and its firewall warning must be visible before it can be turned on"
    );
    assert!(
        harness
            .state()
            .pack_host
            .as_ref()
            .is_some_and(|host| host.address().ip().is_loopback()),
        "the default pack listener stays on loopback, so Windows does not prompt"
    );
    snapshot_only(&mut harness, "mods_serve_required_pack");
    harness.get_by_label("Require it").click();
    harness.run_steps(2);
    harness.get_by_label("Save and serve").click();
    harness.run_steps(3);
    let props = Properties::load(&dir);
    let url = props.get("resource-pack").expect("pack URL");
    assert!(
        url.starts_with("http://127.0.0.1:")
            && url.ends_with("/packs/mods-serve-pack/required.zip"),
        "a local-only pack link must stay on loopback: {url}"
    );
    assert!(!url.contains("example.com"));
    let merged = crafthost::model::data_dir().join("served-packs/mods-serve-pack/required.zip");
    let expected = crafthost::content_install::sha1_file(&merged).expect("real merged hash");
    assert_eq!(props.get("resource-pack-sha1"), Some(expected.as_str()));
    assert!(props.get_bool("require-resource-pack", false));
    let source = fs::File::open(&merged).unwrap();
    let mut archive = zip::ZipArchive::new(source).unwrap();
    let mut meta = 0;
    for index in 0..archive.len() {
        if archive.by_index(index).unwrap().name() == "pack.mcmeta" {
            meta += 1;
        }
    }
    assert_eq!(meta, 1, "the merged pack has exactly one pack.mcmeta");
    let mut shared = String::new();
    archive
        .by_name("assets/shared.txt")
        .unwrap()
        .read_to_string(&mut shared)
        .unwrap();
    assert_eq!(shared, "alpha", "the top row wins when files collide");
}

#[test]
fn a_data_pack_dialog_never_reuses_the_resource_pack_row() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("mods-pack-row");
    write_resource_pack(
        &dir.join("resourcepacks/Fast Better Grass.zip"),
        "Grass",
        &[("assets/grass.txt", b"grass")],
    );
    fs::create_dir_all(dir.join("world/datapacks")).unwrap();
    fs::write(dir.join("world/datapacks/VeinMiner.zip"), b"PK\x03\x04data").unwrap();
    let mut cfg = server_config("mods-pack-row", "Row Server", &dir);
    cfg.software = "Paper".to_string();
    cfg.version = "26.4".to_string();
    let app = make_app(&egui::Context::default(), vec![cfg]);
    let mut harness = harness(app);

    harness.get_by_label("Mods & Plugins").click();
    harness.run_steps(2);
    harness.get_by_label("Resource Packs").click();
    harness.run_steps(2);
    harness.get_by_label("Installed").click();
    harness.run_steps(2);
    harness.get_by_label("Serve this pack").click();
    harness.run_steps(2);
    assert!(harness
        .query_by_label("Serve Fast Better Grass.zip to players")
        .is_some());

    harness.get_by_label("Data Packs").click();
    harness.run_steps(2);
    harness.get_by_label("Installed").click();
    harness.run_steps(2);
    harness.get_by_label("Data pack details").click();
    harness.run_steps(2);
    assert!(harness.query_by_label("Data pack installed").is_some());
    assert!(harness
        .query_by_label(
            "VeinMiner.zip is active in world. Minecraft loads it when the world starts."
        )
        .is_some());
    assert!(
        harness
            .query_by_label("Serve Fast Better Grass.zip to players")
            .is_none(),
        "the data-pack dialog must use the clicked row, not the old resource pack"
    );
    assert!(harness.query_by_label("Pack link").is_none());
    snapshot_only(&mut harness, "mods_data_pack_details");
}

#[test]
fn installed_resource_packs_are_checked_before_serving_and_modern_formats_work() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("mods-pack-check");
    write_resource_pack_with_meta(
        &dir.join("resourcepacks/A-Dark.zip"),
        br#"{"pack":{"min_format":[93],"max_format":[97],"description":"Dark"}}"#,
        &[("assets/dark.txt", b"dark")],
    );
    write_resource_pack(
        &dir.join("resourcepacks/B-Legacy.zip"),
        "Legacy",
        &[("assets/legacy.txt", b"legacy")],
    );
    write_resource_pack_with_meta(
        &dir.join("resourcepacks/C-NoFormat.zip"),
        br#"{"pack":{"description":"No format"}}"#,
        &[("assets/none.txt", b"none")],
    );
    let nested = dir.join("resourcepacks/D-Nested.zip");
    let file = fs::File::create(&nested).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("Default-Dark-Mode/pack.mcmeta", options)
        .unwrap();
    zip.write_all(br#"{"pack":{"pack_format":15}}"#).unwrap();
    zip.finish().unwrap();
    fs::write(dir.join("resourcepacks/readme.txt"), "not a pack").unwrap();

    let mut cfg = server_config("mods-pack-check", "Pack Check Server", &dir);
    cfg.software = "Paper".to_string();
    cfg.version = "26.4".to_string();
    let app = make_app(&egui::Context::default(), vec![cfg]);
    let mut harness = harness(app);

    harness.get_by_label("Mods & Plugins").click();
    harness.run_steps(2);
    harness.get_by_label("Resource Packs").click();
    harness.run_steps(2);
    harness.get_by_label("Installed").click();
    harness.run_steps(2);

    assert!(harness
        .query_by_label("Cannot serve: pack.mcmeta does not declare a pack format.")
        .is_some());
    assert!(harness
        .query_by_label("Cannot serve: pack.mcmeta is not at the zip root.")
        .is_some());
    assert!(
        harness
            .query_by_label("Why some resource packs cannot be served")
            .is_some(),
        "the Installed tab must explain why a pack cannot be served"
    );
    assert!(harness
        .query_by_label(
            "2 installed resource packs cannot be served; the reason is shown on its row."
        )
        .is_some());
    assert!(harness.query_by_label("A-Dark.zip").is_some());
    assert!(harness.query_by_label("B-Legacy.zip").is_some());
    assert!(harness.query_by_label("readme.txt").is_none());

    let serve_states: Vec<bool> = harness
        .get_all_by_label("Serve this pack")
        .map(|node| node.is_disabled())
        .collect();
    assert_eq!(
        serve_states,
        vec![false, false, true, true],
        "only the two valid packs may be served"
    );
    let use_states: Vec<bool> = harness
        .get_all_by_label("Use")
        .map(|node| node.is_disabled())
        .collect();
    assert_eq!(use_states, vec![false, false, true, true]);

    harness.get_all_by_label("Use").next().unwrap().click();
    harness.run_steps(1);
    harness.get_all_by_label("Use").nth(1).unwrap().click();
    harness.run_steps(2);
    assert_eq!(
        harness
            .state()
            .server_ui
            .get("mods-pack-check")
            .unwrap()
            .catalog
            .browse
            .selected_packs,
        vec!["A-Dark.zip".to_string(), "B-Legacy.zip".to_string()]
    );
    harness.get_by_label("Serve required pack (2)");
    harness
        .get_all_by_label("Serve this pack")
        .next()
        .unwrap()
        .click();
    harness.run_steps(2);
    assert!(harness
        .query_by_label("Serve A-Dark.zip to players")
        .is_some());
}

#[test]
fn console_loads_the_tail_of_the_servers_latest_log() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("history");
    fs::create_dir_all(dir.join("logs")).unwrap();
    let mut log = String::new();
    for i in 0..1_500 {
        log.push_str(&format!(
            "[12:00:00] [Server thread/INFO]: history line {i}\n"
        ));
    }
    fs::write(dir.join("logs/latest.log"), log).unwrap();

    let app = make_app(
        &egui::Context::default(),
        vec![server_config("history", "History Server", &dir)],
    );
    let mut harness = harness(app);
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);

    let text = console_text(&harness, "history");
    assert!(
        text.contains("--- logs/latest.log: 1000 lines ---"),
        "the console should mark the imported history:\n{text}"
    );
    assert!(
        text.contains("history line 1499"),
        "the newest log line should be present:\n{text}"
    );
    assert!(
        text.contains("history line 500"),
        "the tail should start at the 500th of 1500 lines:\n{text}"
    );
    assert!(
        !text.contains("history line 499\n"),
        "only the requested tail should be imported:\n{text}"
    );
    assert!(
        !text.contains("history line 0\n"),
        "old history must not leak into the imported tail:\n{text}"
    );

    let path = dir.join("logs/latest.log");
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    let text = console_text(&harness, "history");
    assert_eq!(
        text.matches("history line 1499").count(),
        1,
        "an unchanged log must not be appended twice:\n{text}"
    );
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("No new lines")),
        "an unchanged log should say there is nothing new"
    );

    let mut updated = fs::read_to_string(&path).unwrap();
    updated.push_str("[12:00:01] [Server thread/INFO]: appended after the first load\n");
    fs::write(&path, updated).unwrap();
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    let text = console_text(&harness, "history");
    assert_eq!(
        text.matches("appended after the first load").count(),
        1,
        "a new line should be imported exactly once:\n{text}"
    );
    assert_eq!(
        text.matches("history line 1499").count(),
        1,
        "the overlapping tail must not be imported again:\n{text}"
    );
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("Loaded 1 new line")),
        "the toast should count only the appended line"
    );

    fs::remove_file(&path).unwrap();
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("No logs/latest.log")),
        "a missing log should be reported instead of silently doing nothing"
    );

    fs::write(
        &path,
        "[12:00:00] [Server thread/INFO]: recreated after missing\n",
    )
    .unwrap();
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    assert!(
        console_text(&harness, "history").contains("recreated after missing"),
        "a recreated log must load after a missing result"
    );

    fs::write(&path, "").unwrap();
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("logs/latest.log is empty")),
        "an empty log should be reported"
    );

    fs::remove_file(&path).unwrap();
    fs::create_dir_all(&path).unwrap();
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("Could not read logs/latest.log")),
        "an unreadable log should report the error instead of staying silent"
    );
    fs::remove_dir_all(&path).unwrap();

    fs::write(
        &path,
        "[12:00:00] [Server thread/INFO]: after clear reload\n",
    )
    .unwrap();
    harness.get_by_label("Clear").click();
    harness.run_steps(2);
    assert!(
        console_text(&harness, "history").is_empty(),
        "Clear should empty the console"
    );
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    assert!(
        console_text(&harness, "history").contains("after clear reload"),
        "Clear must forget the imported tail so the next load re-imports"
    );
}

#[test]
fn console_history_deduplicates_live_output_and_keeps_older_lines() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("history-live");
    fs::create_dir_all(dir.join("logs")).unwrap();
    let line = |i: usize| format!("[12:00:00] [Server thread/INFO]: live history line {i}");
    let mut log = String::new();
    // The file is one line ahead of the console: 1500 has been written but has
    // not reached the displayed cache yet.
    for i in 0..=1_500 {
        log.push_str(&line(i));
        log.push('\n');
    }
    let path = dir.join("logs/latest.log");
    fs::write(&path, log).unwrap();

    let mut app = make_app(
        &egui::Context::default(),
        vec![server_config("history-live", "Live History", &dir)],
    );
    {
        let runtime = app.runtime("history-live");
        runtime.shared.lock().status = Status::Running;
        // The console already shows the newest 499 lines, with a system notice
        // in the middle, exactly as the live stream would leave it.
        for i in 1_001..1_500 {
            if i == 1_201 {
                runtime.shared.push(LogKind::System, "server notice");
            }
            runtime.shared.push(LogKind::Info, line(i));
        }
    }
    let mut harness = harness(app);
    harness.run_steps(2);
    assert_eq!(harness.state().status_of("history-live"), Status::Running);

    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    let text = console_text(&harness, "history-live");
    assert!(
        text.contains("--- logs/latest.log: 500 lines ---"),
        "only the 500 older lines should be imported while the console is live:\n{text}"
    );
    for i in 1_001..=1_499 {
        assert_eq!(
            text.matches(&format!("live history line {i}")).count(),
            1,
            "visible live line {i} must appear exactly once:\n{text}"
        );
    }
    for i in 501..=1_000 {
        assert_eq!(
            text.matches(&format!("live history line {i}")).count(),
            1,
            "imported older line {i} must appear exactly once:\n{text}"
        );
    }
    assert_eq!(
        text.matches("live history line 1500").count(),
        0,
        "the newest file line is still in flight and must be left to the live reader:\n{text}"
    );
    assert!(
        !text.contains("live history line 500\n"),
        "the reader window must still be respected:\n{text}"
    );
    assert!(
        harness
            .state()
            .toasts
            .last()
            .is_some_and(|toast| toast.text.contains("Loaded 500 new lines")),
        "the toast should count only the older unseen lines"
    );

    // Clicking again before the in-flight line arrives must still not import
    // it. The only anchor may now be in the previously consumed prefix, not in
    // the newly appended suffix.
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    let text = console_text(&harness, "history-live");
    assert_eq!(
        text.matches("live history line 1500").count(),
        0,
        "a repeated live click must not import the in-flight line:\n{text}"
    );
    assert!(
        harness
            .state()
            .toasts
            .last()
            .is_some_and(|toast| toast.text.contains("No new lines")),
        "a repeated click should report nothing new while the line is in flight"
    );

    // The line that was in flight arrives through the live path. It must show
    // up exactly once, not once from the import and again from the stream.
    {
        let runtime = harness.state_mut().runtime("history-live");
        runtime.shared.push(LogKind::Info, line(1_500));
    }
    harness.run_steps(2);
    let text = console_text(&harness, "history-live");
    assert_eq!(
        text.matches("live history line 1500").count(),
        1,
        "the in-flight line must appear exactly once after the live reader delivers it:\n{text}"
    );

    // A line appended after the first load is in flight as well. The click
    // must leave it alone; the live reader then adds it exactly once.
    let mut updated = fs::read_to_string(&path).unwrap();
    updated.push_str(&line(1_501));
    updated.push('\n');
    fs::write(&path, updated).unwrap();
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    let text = console_text(&harness, "history-live");
    assert_eq!(
        text.matches("live history line 1501").count(),
        0,
        "a live click must not import a line the reader is about to deliver:\n{text}"
    );
    assert!(
        harness
            .state()
            .toasts
            .last()
            .is_some_and(|toast| toast.text.contains("No new lines")),
        "the in-flight line should not be reported as imported"
    );
    {
        let runtime = harness.state_mut().runtime("history-live");
        runtime.shared.push(LogKind::Info, line(1_501));
    }
    harness.run_steps(2);
    let text = console_text(&harness, "history-live");
    assert_eq!(
        text.matches("live history line 1501").count(),
        1,
        "the second in-flight line must also appear exactly once:\n{text}"
    );

    // A line written while the console was not streaming is genuinely unseen
    // and must still be imported.
    let mut updated = fs::read_to_string(&path).unwrap();
    updated.push_str(&line(1_502));
    updated.push('\n');
    fs::write(&path, updated).unwrap();
    {
        let runtime = harness.state_mut().runtime("history-live");
        runtime.shared.lock().status = Status::Stopped;
        runtime.shared.bump();
    }
    harness.run_steps(2);
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    let text = console_text(&harness, "history-live");
    assert_eq!(
        text.matches("live history line 1502").count(),
        1,
        "a line the console never showed must be imported:\n{text}"
    );
    assert!(
        harness
            .state()
            .toasts
            .last()
            .is_some_and(|toast| toast.text.contains("Loaded 1 new line")),
        "the toast should count only the unseen line"
    );
}

#[test]
fn console_history_recovers_a_line_left_to_the_live_reader() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("history-recover");
    fs::create_dir_all(dir.join("logs")).unwrap();
    let line = |i: usize| format!("[12:00:00] [Server thread/INFO]: recover history line {i}");
    let mut log = String::new();
    for i in 1..=4 {
        log.push_str(&line(i));
        log.push('\n');
    }
    let path = dir.join("logs/latest.log");
    fs::write(&path, log).unwrap();

    let mut app = make_app(
        &egui::Context::default(),
        vec![server_config("history-recover", "Recover History", &dir)],
    );
    {
        let runtime = app.runtime("history-recover");
        runtime.shared.lock().status = Status::Running;
        runtime.shared.push(LogKind::Info, line(2));
        runtime.shared.push(LogKind::Info, line(3));
    }
    let mut harness = harness(app);
    harness.run_steps(2);

    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    let text = console_text(&harness, "history-recover");
    assert_eq!(
        text.matches("recover history line 4").count(),
        0,
        "the newest line is still in flight and must be left to the reader:\n{text}"
    );
    assert_eq!(
        text.matches("recover history line 1").count(),
        1,
        "the older unseen line should import:\n{text}"
    );

    // A second click while the line is still in flight must not import or
    // consume it.
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    assert_eq!(
        console_text(&harness, "history-recover")
            .matches("recover history line 4")
            .count(),
        0,
        "the repeated click must still leave the in-flight line alone"
    );

    // The reader never delivered it; stopping must make it recoverable.
    {
        let runtime = harness.state_mut().runtime("history-recover");
        runtime.shared.lock().status = Status::Stopped;
        runtime.shared.bump();
    }
    harness.run_steps(2);
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    let text = console_text(&harness, "history-recover");
    assert_eq!(
        text.matches("recover history line 4").count(),
        1,
        "a line left to the live reader must be recoverable after a stop:\n{text}"
    );
    for i in 1..=3 {
        assert_eq!(
            text.matches(&format!("recover history line {i}")).count(),
            1,
            "line {i} must not be duplicated or lost:\n{text}"
        );
    }
    assert!(
        harness
            .state()
            .toasts
            .last()
            .is_some_and(|toast| toast.text.contains("Loaded 1 new line")),
        "the recovered line should be reported as the one new line"
    );
}

#[test]
fn console_history_imports_the_gap_between_live_and_imported_blocks() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("history-gap");
    fs::create_dir_all(dir.join("logs")).unwrap();
    let line = |i: usize| format!("[12:00:00] [Server thread/INFO]: gap history line {i}");
    let mut log = String::new();
    for i in 1..=12 {
        log.push_str(&line(i));
        log.push('\n');
    }
    let path = dir.join("logs/latest.log");
    fs::write(&path, log).unwrap();

    let mut app = make_app(
        &egui::Context::default(),
        vec![server_config("history-gap", "Gap History", &dir)],
    );
    {
        let runtime = app.runtime("history-gap");
        runtime.shared.lock().status = Status::Running;
        // Live output sits above the appended history. The imported block is
        // 1..=5 and the live lines are 10..=12, leaving 6..=9 unseen.
        for i in 10..=12 {
            runtime.shared.push(LogKind::Info, line(i));
        }
        let imported: Vec<String> = (1..=5).map(line).collect();
        runtime.import_log("logs/latest.log", &imported);
    }
    let mut harness = harness(app);
    harness.run_steps(2);

    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    let text = console_text(&harness, "history-gap");
    assert!(
        text.contains("--- logs/latest.log: 4 lines ---"),
        "the four-line gap should be imported:\n{text}"
    );
    for i in 1..=12 {
        let expected = format!("gap history line {i}");
        assert_eq!(
            text.lines()
                .filter(|line| line.ends_with(&expected))
                .count(),
            1,
            "line {i} must appear exactly once despite the live/imported ordering:\n{text}"
        );
    }
}

#[test]
fn console_history_clear_while_running_waits_for_a_live_anchor() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("history-clear-live");
    fs::create_dir_all(dir.join("logs")).unwrap();
    let line = |i: usize| format!("[12:00:00] [Server thread/INFO]: clear live line {i}");
    let mut log = String::new();
    for i in 1..=4 {
        log.push_str(&line(i));
        log.push('\n');
    }
    let path = dir.join("logs/latest.log");
    fs::write(&path, log).unwrap();

    let mut app = make_app(
        &egui::Context::default(),
        vec![server_config("history-clear-live", "Clear Live", &dir)],
    );
    {
        let runtime = app.runtime("history-clear-live");
        runtime.shared.lock().status = Status::Running;
        runtime.shared.push(LogKind::Info, line(3));
        runtime.shared.push(LogKind::Info, line(4));
    }
    let mut harness = harness(app);
    harness.run_steps(2);

    harness.get_by_label("Clear").click();
    harness.run_steps(2);
    assert!(
        console_text(&harness, "history-clear-live").is_empty(),
        "Clear should empty the console"
    );

    // With no live line from the current file tail, the newest file lines may
    // still be in flight. Importing them now would duplicate them when the
    // reader catches up, so the load waits.
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    assert!(
        console_text(&harness, "history-clear-live").is_empty(),
        "a cleared live console must not import the in-flight tail"
    );
    assert!(
        harness
            .state()
            .toasts
            .last()
            .is_some_and(|toast| toast.text.contains("Waiting for live output")),
        "the empty live console should report that it is waiting"
    );

    // Once a newer live line anchors the tail, the older unseen lines are safe
    // to import and the visible live line stays untouched.
    let mut updated = fs::read_to_string(&path).unwrap();
    updated.push_str(&line(5));
    updated.push('\n');
    fs::write(&path, updated).unwrap();
    {
        let runtime = harness.state_mut().runtime("history-clear-live");
        runtime.shared.push(LogKind::Info, line(5));
    }
    harness.run_steps(2);
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    let text = console_text(&harness, "history-clear-live");
    assert!(
        text.contains("--- logs/latest.log: 4 lines ---"),
        "the four older lines should now be imported:\n{text}"
    );
    for i in 1..=4 {
        assert_eq!(
            text.matches(&format!("clear live line {i}")).count(),
            1,
            "older line {i} must appear exactly once:\n{text}"
        );
    }
    assert_eq!(
        text.matches("clear live line 5").count(),
        1,
        "the visible live anchor must not be duplicated:\n{text}"
    );
    assert!(
        harness
            .state()
            .toasts
            .last()
            .is_some_and(|toast| toast.text.contains("Loaded 4 new lines")),
        "the toast should count only the older unseen lines"
    );
}

#[test]
fn console_history_repeated_line_does_not_move_the_live_frontier_past_the_file() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("history-repeat-frontier");
    fs::create_dir_all(dir.join("logs")).unwrap();
    let repeated = "[12:00:00] [Server thread/INFO]: repeated frontier output";
    let line = |i: usize| format!("[12:00:00] [Server thread/INFO]: frontier line {i}");
    let mut log = String::new();
    log.push_str(repeated);
    log.push('\n');
    log.push_str(&line(2));
    log.push('\n');
    log.push_str(&line(3));
    log.push('\n');
    log.push_str(repeated);
    log.push('\n');
    log.push_str(&line(5));
    log.push('\n');
    fs::write(dir.join("logs/latest.log"), log).unwrap();

    let mut app = make_app(
        &egui::Context::default(),
        vec![server_config(
            "history-repeat-frontier",
            "Repeat Frontier",
            &dir,
        )],
    );
    {
        let runtime = app.runtime("history-repeat-frontier");
        runtime.shared.lock().status = Status::Running;
        // The reader has delivered the first A and B. C, the second A and D are
        // already in the file but not in the console yet.
        runtime.shared.push(LogKind::Info, repeated);
        runtime.shared.push(LogKind::Info, line(2));
    }
    let mut harness = harness(app);
    harness.run_steps(2);

    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    let text = console_text(&harness, "history-repeat-frontier");
    assert_eq!(
        text.matches(&line(3)).count(),
        0,
        "the line after the newest visible one is still in flight:\n{text}"
    );
    assert!(
        !text.contains("--- logs/latest.log:"),
        "nothing is older than the newest visible line yet:\n{text}"
    );

    // The reader catches up with the rest of the file. Every line appears
    // exactly once, including both copies of the repeated line.
    {
        let runtime = harness.state_mut().runtime("history-repeat-frontier");
        runtime.shared.push(LogKind::Info, line(3));
        runtime.shared.push(LogKind::Info, repeated);
        runtime.shared.push(LogKind::Info, line(5));
    }
    harness.run_steps(2);
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    let text = console_text(&harness, "history-repeat-frontier");
    assert_eq!(
        text.matches(repeated).count(),
        2,
        "both file copies of the repeated line must appear exactly once:\n{text}"
    );
    for i in [2, 3, 5] {
        assert_eq!(
            text.matches(&line(i)).count(),
            1,
            "line {i} must appear exactly once:\n{text}"
        );
    }
    assert!(
        harness
            .state()
            .toasts
            .last()
            .is_some_and(|toast| toast.text.contains("No new lines")),
        "a load after the reader catches up should import nothing"
    );
}

#[test]
fn console_history_rotation_and_truncation_with_repeated_lines_import_the_missing_copy_once() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("history-rotate");
    fs::create_dir_all(dir.join("logs")).unwrap();
    let repeated = "[12:00:00] [Server thread/INFO]: rotation repeated output";
    let line = |i: usize| format!("[12:00:00] [Server thread/INFO]: rotation line {i}");
    let path = dir.join("logs/latest.log");
    let mut log = String::new();
    log.push_str(repeated);
    log.push('\n');
    for i in 1..=3 {
        log.push_str(&line(i));
        log.push('\n');
    }
    fs::write(&path, log).unwrap();

    let mut app = make_app(
        &egui::Context::default(),
        vec![server_config("history-rotate", "Rotation History", &dir)],
    );
    {
        let runtime = app.runtime("history-rotate");
        runtime.shared.lock().status = Status::Running;
        // Only the newest old-file line is on screen; it is the live frontier.
        runtime.shared.push(LogKind::Info, line(3));
    }
    let mut harness = harness(app);
    harness.run_steps(2);

    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    let text = console_text(&harness, "history-rotate");
    assert!(
        text.contains("--- logs/latest.log: 3 lines ---"),
        "the first load should import the three older lines:\n{text}"
    );
    assert_eq!(
        text.matches(repeated).count(),
        1,
        "the repeated line must be imported once:\n{text}"
    );

    // The log is rotated to a new run with two identical lines and one line
    // reused from the old file. The live console still shows only the old
    // line 3, which no longer anchors the new tail.
    let mut rotated = String::new();
    rotated.push_str(repeated);
    rotated.push('\n');
    rotated.push_str(repeated);
    rotated.push('\n');
    rotated.push_str(&line(1));
    rotated.push('\n');
    fs::write(&path, rotated).unwrap();

    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    let text = console_text(&harness, "history-rotate");
    assert_eq!(
        text.matches(repeated).count(),
        1,
        "a rotated file with no live anchor must wait:\n{text}"
    );
    assert!(
        harness
            .state()
            .toasts
            .last()
            .is_some_and(|toast| toast.text.contains("Waiting for live output")),
        "the load should say that it is waiting for a live anchor"
    );

    // Stopping makes the whole unseen tail loadable. The imported block already
    // holds one copy of the repeated line and one copy of line 1, so only the
    // second repeated line is missing.
    {
        let runtime = harness.state_mut().runtime("history-rotate");
        runtime.shared.lock().status = Status::Stopped;
        runtime.shared.bump();
    }
    harness.run_steps(2);
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    let text = console_text(&harness, "history-rotate");
    assert_eq!(
        text.matches(repeated).count(),
        2,
        "the missing copy of the repeated line should import exactly once:\n{text}"
    );
    assert_eq!(
        text.lines()
            .filter(|line| line.ends_with("rotation line 1"))
            .count(),
        1,
        "a line already imported must not be imported again:\n{text}"
    );
    assert!(
        harness
            .state()
            .toasts
            .last()
            .is_some_and(|toast| toast.text.contains("Loaded 1 new line")),
        "only the second repeated line should be reported"
    );

    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    assert_eq!(
        console_text(&harness, "history-rotate")
            .matches(repeated)
            .count(),
        2,
        "a repeated load must not duplicate the recovered line"
    );

    // Truncation: the file shrinks to content the console already shows, so
    // the repeated line must not be imported a third time.
    fs::write(&path, format!("{repeated}\n")).unwrap();
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    let text = console_text(&harness, "history-rotate");
    assert_eq!(
        text.matches(repeated).count(),
        2,
        "a truncated file must not duplicate the repeated line:\n{text}"
    );
    assert!(
        harness
            .state()
            .toasts
            .last()
            .is_some_and(|toast| toast.text.contains("No new lines")),
        "a truncation to already shown content should add nothing"
    );
}

#[test]
fn console_history_ignores_a_live_anchor_from_before_the_log_rotated() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("history-old-anchor");
    fs::create_dir_all(dir.join("logs")).unwrap();
    let repeated = "[12:00:00] [Server thread/INFO]: rotated anchor output";
    let unseen = "[12:00:00] [Server thread/INFO]: rotated new line";
    let path = dir.join("logs/latest.log");
    fs::write(&path, format!("{repeated}\n")).unwrap();

    let mut app = make_app(
        &egui::Context::default(),
        vec![server_config("history-old-anchor", "Old Anchor", &dir)],
    );
    {
        let runtime = app.runtime("history-old-anchor");
        runtime.shared.lock().status = Status::Running;
        runtime.shared.push(LogKind::Info, repeated);
    }
    let mut harness = harness(app);
    harness.run_steps(2);

    // The first load records the old live line's sequence and consumes the
    // one-line tail.
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    assert_eq!(
        console_text(&harness, "history-old-anchor")
            .matches(repeated)
            .count(),
        1
    );

    // The file is replaced while the server keeps running. Its tail repeats
    // the old live line after an unseen line, but the old line predates the
    // rotation and must not anchor the new file.
    fs::write(&path, format!("{unseen}\n{repeated}\n")).unwrap();
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    let text = console_text(&harness, "history-old-anchor");
    assert_eq!(
        text.matches(unseen).count(),
        0,
        "the unseen line must not be imported from an old anchor:\n{text}"
    );
    assert!(
        harness
            .state()
            .toasts
            .last()
            .is_some_and(|toast| toast.text.contains("Waiting for live output")),
        "the old live line should not anchor the rotated file"
    );

    // The new run delivers the unseen line; the old anchor never causes it to
    // be imported as well.
    {
        let runtime = harness.state_mut().runtime("history-old-anchor");
        runtime.shared.push(LogKind::Info, unseen);
    }
    harness.run_steps(2);
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    let text = console_text(&harness, "history-old-anchor");
    assert_eq!(
        text.matches(unseen).count(),
        1,
        "the delivered line must appear exactly once:\n{text}"
    );

    // The new run then delivers the repeated line. The console keeps the old
    // copy from the previous run, so two occurrences are expected and no
    // import may add a third.
    {
        let runtime = harness.state_mut().runtime("history-old-anchor");
        runtime.shared.push(LogKind::Info, repeated);
    }
    harness.run_steps(2);
    harness.get_by_label("Load latest.log").click();
    harness.run_steps(2);
    let text = console_text(&harness, "history-old-anchor");
    assert_eq!(
        text.matches(repeated).count(),
        2,
        "the old and new run lines must each appear once:\n{text}"
    );
}

#[test]
fn player_moderation_actions_send_live_server_commands() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("moderation");
    let sent = Arc::new(Mutex::new(Vec::new()));
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("moderation", "Moderation Server", &dir)],
    );
    {
        let runtime = app.runtime("moderation");
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
    }
    let mut harness = harness(app);
    harness.get_by_label("Players").click();
    harness.run_steps(2);

    replace_text(&mut harness, "Player name", "Alex");
    harness.run_steps(2);
    harness.get_by_label("Whitelist add").click();
    harness.run_steps(2);
    assert_eq!(
        String::from_utf8(sent.lock().unwrap_or_else(|e| e.into_inner()).clone()).unwrap(),
        "whitelist add Alex\n"
    );
    assert_eq!(
        harness
            .state()
            .server_ui
            .get("moderation")
            .map(|state| state.moderation_name.as_str()),
        Some("Alex"),
        "the moderation target should stay in the field for the next action"
    );

    harness.get_by_label("Ban").click();
    harness.run_steps(2);
    assert_eq!(
        String::from_utf8(sent.lock().unwrap_or_else(|e| e.into_inner()).clone()).unwrap(),
        "whitelist add Alex\nban Alex\n"
    );
    assert!(
        harness
            .state()
            .runtimes
            .get("moderation")
            .map(|runtime| runtime
                .cache
                .logs
                .iter()
                .any(|line| line.text == "> ban Alex"))
            .unwrap_or(false),
        "the command should also be visible in the console log"
    );

    // Only a fully Running server can accept these commands. Starting and
    // Stopping are transitional and must not pretend a command was delivered.
    for status in [Status::Starting, Status::Stopping, Status::Stopped] {
        let runtime = harness.state_mut().runtime("moderation");
        runtime.shared.lock().status = status;
        runtime.cache.status = status;
        harness.run_steps(2);
        assert!(
            harness.get_by_label("Whitelist add").is_disabled(),
            "moderation must be disabled while {status:?}"
        );
    }
    let runtime = harness.state_mut().runtime("moderation");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    harness.run_steps(2);
    assert!(
        !harness.get_by_label("Whitelist add").is_disabled(),
        "moderation should be available again once Running"
    );
}

#[test]
fn whitelist_26_3_default_is_visible_and_can_be_turned_off() {
    let _guard = serial();
    let _scratch = scratch();

    let mut fixture = WhitelistFixture::new(
        "whitelist-263",
        Some("26.3"),
        "server-port=25565\n",
        Status::Stopped,
        WhitelistReply::None,
    );
    // 26.3 defaults the missing key to true; one click turns it off.
    fixture.harness.get_by_label("Whitelist enabled").click();
    fixture.harness.run_steps(2);
    fixture.save();
    assert!(
        !fixture.props().get_bool("white-list", false),
        "the visible 26.3 default must be saved as false when turned off"
    );
    fixture.finish();
}

#[test]
fn whitelist_off_save_persists_false_for_the_next_start() {
    let _guard = serial();
    let _scratch = scratch();

    let mut fixture = WhitelistFixture::new(
        "whitelist-persist",
        None,
        "# test server\nserver-port=25565\nwhite-list=true\nenforce-whitelist=true\n",
        Status::Stopped,
        WhitelistReply::None,
    );
    fixture.harness.get_by_label("Whitelist enabled").click();
    fixture.harness.run_steps(2);
    fixture.save();

    let props = fixture.props();
    assert!(
        !props.get_bool("white-list", true),
        "saving the unchecked toggle must write white-list=false"
    );
    assert_eq!(
        props.get("enforce-whitelist"),
        Some("true"),
        "an unrelated whitelist key must be preserved"
    );
    let dir = fixture.dir.clone();
    fixture.finish();

    // Opening the app again reads the value a restart would use.
    let mut restarted = make_app(
        &egui::Context::default(),
        vec![server_config(
            "whitelist-persist",
            "Whitelist Persist",
            &dir,
        )],
    );
    restarted.tab = Tab::Settings;
    let mut restarted_harness = harness(restarted);
    restarted_harness.run_steps(2);
    let loaded = &restarted_harness
        .state()
        .server_ui
        .get("whitelist-persist")
        .expect("settings state")
        .props;
    assert!(
        !loaded.get_bool("white-list", true),
        "the next start must load the saved false value"
    );
}

#[test]
fn whitelist_off_save_reconciles_a_running_server_with_stale_memory() {
    let _guard = serial();
    let _scratch = scratch();

    let mut fixture = WhitelistFixture::new(
        "whitelist-stale",
        None,
        "# test server\nserver-port=25565\nwhite-list=false\nenforce-whitelist=true\n",
        Status::Running,
        WhitelistReply::Normal,
    );
    // The file already says false, but the JVM may still hold the old true
    // value. Saving the untouched off value must reconcile it anyway.
    fixture.save();
    assert_eq!(
        fixture.bytes(),
        "whitelist off\n",
        "Save must reconcile a running server even when the file already matches"
    );
    assert!(!fixture.props().get_bool("white-list", true));
    fixture.finish();
}

#[test]
fn whitelist_on_save_applies_live_and_persists() {
    let _guard = serial();
    let _scratch = scratch();

    let mut fixture = WhitelistFixture::new(
        "whitelist-on",
        None,
        "# test server\nserver-port=25565\nwhite-list=false\n",
        Status::Running,
        WhitelistReply::Normal,
    );
    fixture.harness.get_by_label("Whitelist enabled").click();
    fixture.harness.run_steps(2);
    fixture.save();
    assert_eq!(fixture.bytes(), "whitelist on\n");
    assert!(fixture.props().get_bool("white-list", false));
    fixture.finish();
}

#[test]
fn whitelist_on_save_reconciles_a_running_server_with_stale_memory() {
    let _guard = serial();
    let _scratch = scratch();

    let mut fixture = WhitelistFixture::new(
        "whitelist-on-stale",
        None,
        "# test server\nserver-port=25565\nwhite-list=true\n",
        Status::Running,
        WhitelistReply::Normal,
    );
    fixture.save();
    assert_eq!(
        fixture.bytes(),
        "whitelist on\n",
        "an on save must reconcile a JVM that was turned off from the console"
    );
    assert!(fixture.props().get_bool("white-list", false));
    assert!(
        fixture.toast("whitelist on") && fixture.toast("applied"),
        "the UI must say the stale on value was applied"
    );
    fixture.finish();
}

#[test]
fn live_whitelist_reconcile_does_not_clobber_other_properties() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "whitelist-no-clobber";
    let dir = ui_root().join("servers").join(id);
    // `whitelist off` makes the server rewrite the whole file from its own
    // startup copy. That happens before its reply, so the app's later write
    // must be the one that survives.
    let rewrite_dir = dir.clone();
    let mut fixture = WhitelistFixture::new(
        id,
        None,
        "# test server\nserver-port=25565\nwhite-list=true\nenforce-whitelist=true\nmotd=Old MOTD\n",
        Status::Running,
        WhitelistReply::After(Box::new(move || {
            fs::write(
                rewrite_dir.join("server.properties"),
                "# server rewrite\nserver-port=25565\nwhite-list=false\nenforce-whitelist=true\nmotd=Old MOTD\n",
            )
            .unwrap();
        })),
    );
    replace_text(&mut fixture.harness, "MOTD", "New MOTD");
    fixture.harness.get_by_label("Whitelist enabled").click();
    fixture.harness.run_steps(2);
    fixture.save();
    fixture.finish();

    // A late rewrite after the confirmed reply must not win while the server
    // is still running either.
    fixture.rewrite(
        "# late rewrite\nserver-port=25565\nwhite-list=true\nenforce-whitelist=true\nmotd=Old MOTD\n",
    );
    fixture.harness.run_steps(10);

    let props = fixture.props();
    assert_eq!(props.get("motd"), Some("New MOTD"));
    assert_eq!(props.get("enforce-whitelist"), Some("true"));
    assert!(!props.get_bool("white-list", true));
}

#[test]
fn whitelist_save_reaches_the_runtime_that_owns_the_folder() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("whitelist-duplicate-folder");
    fs::write(
        dir.join("server.properties"),
        "# test server\nserver-port=25565\nwhite-list=true\n",
    )
    .unwrap();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![
            server_config("duplicate-a", "Duplicate A", &dir),
            server_config("duplicate-b", "Duplicate B", &dir),
        ],
    );
    app.selected = Some("duplicate-a".to_string());
    app.tab = Tab::Settings;
    let shared = app.runtime("duplicate-b").shared.clone();
    {
        let runtime = app.runtime("duplicate-b");
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
    }
    let reply = reply_to_whitelist(shared, sent.clone(), || {});
    let mut harness = harness(app);
    harness.run_steps(2);

    harness.get_by_label("Whitelist enabled").click();
    harness.run_steps(2);
    harness.get_by_label("Save properties").click();
    harness.run_steps(2);
    reply.join().expect("the duplicate runtime must answer");

    assert_eq!(
        String::from_utf8(sent.lock().unwrap_or_else(|e| e.into_inner()).clone()).unwrap(),
        "whitelist off\n",
        "the save must reach the running runtime for this folder"
    );
    assert!(!Properties::load(&dir).get_bool("white-list", true));
}

#[test]
fn explicit_files_save_takes_ownership_from_a_pending_repair() {
    let _guard = serial();
    let _scratch = scratch();

    let mut fixture = WhitelistFixture::new(
        "whitelist-files-owner",
        None,
        "# test server\nserver-port=25565\nwhite-list=true\nmotd=Old MOTD\n",
        Status::Running,
        WhitelistReply::None,
    );
    replace_text(&mut fixture.harness, "MOTD", "New MOTD");
    fixture.harness.get_by_label("Whitelist enabled").click();
    fixture.harness.run_steps(2);
    fixture.save();

    // The settings save left a pending repair. An explicit Files edit is a
    // newer owner and must not be overwritten by that repair.
    fixture.harness.get_by_label("Files").click();
    fixture.harness.run_steps(2);
    fixture.harness.get_by_label("server.properties").click();
    fixture.harness.run_steps(1);
    fixture.harness.get_by_label("Open").click();
    fixture.harness.run_steps(2);
    let manual = "server-port=25565\nmotd=Manual\nwhite-list=true\n";
    replace_text(&mut fixture.harness, "File contents", manual);
    fixture.harness.get_by_label("Save file").click();
    fixture.harness.run_steps(10);

    assert_eq!(
        fs::read_to_string(fixture.dir.join("server.properties")).unwrap(),
        manual,
        "the explicit file edit must own the file, not the stale repair"
    );
    fixture.finish();
}

#[test]
fn unconfirmed_live_whitelist_change_still_persists_and_repairs_the_file() {
    let _guard = serial();
    let _scratch = scratch();

    let mut fixture = WhitelistFixture::new(
        "whitelist-unconfirmed",
        None,
        "# test server\nserver-port=25565\nwhite-list=true\nenforce-whitelist=true\nmotd=Old MOTD\n",
        Status::Running,
        WhitelistReply::None,
    );
    replace_text(&mut fixture.harness, "MOTD", "New MOTD");
    fixture.harness.get_by_label("Whitelist enabled").click();
    fixture.harness.run_steps(2);
    fixture.save();

    let props = fixture.props();
    assert!(
        !props.get_bool("white-list", true),
        "without a server reply the save must still persist false"
    );
    assert_eq!(props.get("motd"), Some("New MOTD"));
    assert!(
        fixture.toast("did not confirm") && fixture.toast("Restart"),
        "the UI must say that a restart is needed for the live whitelist"
    );

    // A late server rewrite from its in-memory copy must not win.
    fixture.rewrite(
        "# server rewrite\nserver-port=25565\nwhite-list=true\nenforce-whitelist=true\nmotd=Old MOTD\n",
    );
    fixture.harness.run_steps(10);
    let repaired = fixture.props();
    assert!(!repaired.get_bool("white-list", true));
    assert_eq!(repaired.get("motd"), Some("New MOTD"));

    // A stop/start cycle re-reads the repaired file, and the stop settles the
    // repair even if the server wrote its stale copy during shutdown.
    fixture.set_status(Status::Stopped);
    fixture.harness.run_steps(10);
    assert!(!fixture.props().get_bool("white-list", true));
    fixture.harness.state_mut().load_server(&fixture.id);
    assert!(
        !fixture
            .harness
            .state()
            .server_ui
            .get(&fixture.id)
            .expect("settings state")
            .props
            .get_bool("white-list", true),
        "the simulated restart must load the persisted false value"
    );
    fixture.finish();
}

#[test]
fn whitelist_off_save_applies_live_and_survives_reload() {
    let _guard = serial();
    let _scratch = scratch();

    let mut fixture = WhitelistFixture::new(
        "whitelist-live",
        None,
        "# test server\nserver-port=25565\nwhite-list=true\nenforce-whitelist=true\n",
        Status::Running,
        WhitelistReply::Normal,
    );
    fixture.harness.get_by_label("Whitelist enabled").click();
    fixture.harness.run_steps(2);
    fixture.save();

    assert_eq!(
        fixture.bytes(),
        "whitelist off\n",
        "the running server must receive the live whitelist command"
    );
    assert!(
        !fixture.props().get_bool("white-list", true),
        "the on-disk value must stay false after the live command"
    );
    assert!(
        fixture.toast("whitelist off") && fixture.toast("applied"),
        "the UI must say the change was applied to the running server"
    );
    fixture.finish();

    // A shutdown rewrite from the JVM must not undo the saved value either.
    fixture.rewrite(
        "# shutdown rewrite\nserver-port=25565\nwhite-list=true\nenforce-whitelist=true\n",
    );
    fixture.set_status(Status::Stopped);
    fixture.harness.run_steps(10);
    assert!(!fixture.props().get_bool("white-list", true));

    // Reloading the server state, as the next start does, reads false.
    fixture.harness.state_mut().load_server(&fixture.id);
    assert!(
        !fixture
            .harness
            .state()
            .server_ui
            .get(&fixture.id)
            .expect("settings state")
            .props
            .get_bool("white-list", true),
        "reloading for a restart must keep the whitelist off"
    );
}

#[test]
fn saving_off_writes_explicit_false_when_the_white_list_key_is_absent() {
    let _guard = serial();
    let _scratch = scratch();

    let mut fixture = WhitelistFixture::new(
        "whitelist-missing-key",
        Some("1.20.1"),
        "server-port=25565\n",
        Status::Stopped,
        WhitelistReply::None,
    );
    fixture.save();
    assert_eq!(
        fixture.props().get("white-list"),
        Some("false"),
        "saving an off toggle must write the key, not rely on its default"
    );
    fixture.finish();
}

#[test]
fn changing_whitelist_off_while_transitional_persists_and_requests_restart() {
    let _guard = serial();
    let _scratch = scratch();

    let mut fixture = WhitelistFixture::new(
        "whitelist-transitional-change",
        None,
        "# test server\nserver-port=25565\nwhite-list=true\n",
        Status::Starting,
        WhitelistReply::None,
    );
    fixture.harness.get_by_label("Whitelist enabled").click();
    fixture.harness.run_steps(2);
    fixture.save();
    assert!(
        !fixture.props().get_bool("white-list", true),
        "a transitional off save must persist false"
    );
    assert!(
        fixture.toast("starting or stopping") && fixture.toast("Restart"),
        "the UI must explain that the transitional save needs a restart"
    );
    fixture.finish();
}

#[test]
fn changing_whitelist_off_while_stopping_persists_and_requests_restart() {
    let _guard = serial();
    let _scratch = scratch();

    let mut fixture = WhitelistFixture::new(
        "whitelist-stopping-change",
        None,
        "# test server\nserver-port=25565\nwhite-list=true\n",
        Status::Stopping,
        WhitelistReply::None,
    );
    fixture.harness.get_by_label("Whitelist enabled").click();
    fixture.harness.run_steps(2);
    fixture.save();
    assert!(
        !fixture.props().get_bool("white-list", true),
        "a stopping off save must persist false"
    );
    assert!(
        fixture.toast("starting or stopping") && fixture.toast("Restart"),
        "the UI must explain that the stopping save needs a restart"
    );
    fixture.finish();
}

#[test]
fn motd_only_transitional_save_does_not_claim_a_whitelist_restart() {
    let _guard = serial();
    let _scratch = scratch();

    let mut fixture = WhitelistFixture::new(
        "whitelist-transitional-motd",
        None,
        "# test server\nserver-port=25565\nwhite-list=true\n",
        Status::Starting,
        WhitelistReply::None,
    );
    replace_text(&mut fixture.harness, "MOTD", "New MOTD");
    fixture.harness.run_steps(2);
    fixture.save();
    assert_eq!(fixture.props().get("motd"), Some("New MOTD"));
    assert!(
        fixture.toast("starting or stopping"),
        "the transition warning must still be shown"
    );
    assert!(
        !fixture.toast("Restart it to apply the whitelist"),
        "an unchanged whitelist must not promise a whitelist restart"
    );
    fixture.finish();
}

#[test]
fn transitional_stale_whitelist_save_is_persisted_and_explained() {
    let _guard = serial();
    let _scratch = scratch();

    let mut fixture = WhitelistFixture::new(
        "whitelist-transitional",
        None,
        "# test server\nserver-port=25565\nwhite-list=false\nenforce-whitelist=true\n",
        Status::Starting,
        WhitelistReply::None,
    );
    fixture.save();
    assert!(!fixture.props().get_bool("white-list", true));
    assert!(
        fixture.toast("starting or stopping") && fixture.toast("Restart"),
        "a save while starting must not silently do nothing"
    );

    // The server may still write its old in-memory copy while it transitions.
    fixture
        .rewrite("# server rewrite\nserver-port=25565\nwhite-list=true\nenforce-whitelist=true\n");
    fixture.harness.run_steps(10);
    assert!(!fixture.props().get_bool("white-list", true));

    // Once started, no command is sent; the save stays pending until stop and
    // the UI always said a restart is required.
    fixture.set_status(Status::Running);
    fixture.harness.run_steps(6);
    assert_eq!(fixture.bytes(), "");
    assert!(!fixture.props().get_bool("white-list", true));

    // The same explicit path exists while stopping; the final write happens
    // after the process is gone, so a shutdown rewrite cannot win.
    fixture.set_status(Status::Stopping);
    fixture.save();
    assert!(!fixture.props().get_bool("white-list", true));
    assert!(fixture.toast("starting or stopping") && fixture.toast("Restart"));
    fixture.rewrite(
        "# shutdown rewrite\nserver-port=25565\nwhite-list=true\nenforce-whitelist=true\n",
    );
    fixture.set_status(Status::Stopped);
    fixture.harness.run_steps(10);
    assert!(!fixture.props().get_bool("white-list", true));
    fixture.harness.state_mut().load_server(&fixture.id);
    assert!(
        !fixture
            .harness
            .state()
            .server_ui
            .get(&fixture.id)
            .expect("settings state")
            .props
            .get_bool("white-list", true),
        "the next start must read the persisted false value"
    );
    fixture.finish();
}

#[test]
fn console_sends_the_exact_typed_command_and_arguments() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "console-exact";
    let dir = server_dir(id);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Console Exact", &dir)]);
    {
        let runtime = app.runtime(id);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
    }
    let mut harness = harness(app);
    harness.run_steps(2);

    for command in [
        "op LittleNight_GHG",
        "whitelist add LittleNight_GHG",
        "say hello world",
        "  say hello world  ",
    ] {
        harness.get_by_label("Live console").type_text(command);
        harness.run_steps(2);
        assert_eq!(harness.state().console_input, command);
        harness.get_by_label("Send").click();
        harness.run_steps(2);
        assert!(harness.state().console_input.is_empty());
    }
    assert_eq!(
        String::from_utf8(sent.lock().unwrap_or_else(|e| e.into_inner()).clone()).unwrap(),
        "op LittleNight_GHG\nwhitelist add LittleNight_GHG\nsay hello world\n  say hello world  \n",
        "the exact typed commands and arguments must reach stdin"
    );

    let before = sent.lock().unwrap_or_else(|e| e.into_inner()).clone();
    harness.get_by_label("Send").click();
    harness.run_steps(2);
    assert_eq!(
        *sent.lock().unwrap_or_else(|e| e.into_inner()),
        before,
        "an empty line must send nothing"
    );
}

#[test]
fn rendered_system_chat_never_becomes_console_input() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "console-system-chat";
    let dir = server_dir(id);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Console Chat", &dir)]);
    {
        let runtime = app.runtime(id);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
        drop(inner);
        runtime
            .shared
            .push(LogKind::System, "System chat: LittleNight_GHG");
    }
    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(
        console_text(&harness, id).contains("System chat: LittleNight_GHG"),
        "the app's rendered system chat must remain visible"
    );
    assert!(
        harness.state().console_input.is_empty(),
        "a rendered system-chat line must not become the input"
    );

    harness
        .get_by_label("Live console")
        .type_text("op LittleNight_GHG");
    harness.run_steps(2);
    harness.get_by_label("Send").click();
    harness.run_steps(2);
    assert_eq!(
        String::from_utf8(sent.lock().unwrap_or_else(|e| e.into_inner()).clone()).unwrap(),
        "op LittleNight_GHG\n",
        "the rendered chat text must not prefix the typed command"
    );
}

#[test]
fn player_rows_with_chat_prefixes_cannot_build_commands() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "player-prefixed-row";
    let dir = server_dir(id);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Prefixed Row", &dir)]);
    {
        let runtime = app.runtime(id);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
        inner.players.push(Player {
            name: "System chat: LittleNight_GHG".to_string(),
            joined: "12:00:00".to_string(),
        });
    }
    let mut harness = harness(app);
    harness.get_by_label("Players").click();
    harness.run_steps(2);
    assert!(
        harness.get_by_label("Op").is_disabled(),
        "a multi-word log-derived name must not build an Op command"
    );
    assert!(
        harness.get_by_label("Kick").is_disabled(),
        "a multi-word log-derived name must not build a Kick command"
    );
    assert!(
        sent.lock().unwrap_or_else(|e| e.into_inner()).is_empty(),
        "no command may be sent from a prefixed log row"
    );
}

#[test]
fn settings_edits_save_and_dialogs_render() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("settings");
    let ctx = egui::Context::default();
    let app = make_app(
        &ctx,
        vec![server_config("settings", "Settings Server", &dir)],
    );
    let mut harness = harness(app);

    harness.get_by_label("Settings").click();
    harness.run_steps(2);

    // Drawing the tab must not invent property keys the user never touched.
    let draft_props = &harness.state().server_ui.get("settings").unwrap().props;
    assert_eq!(
        draft_props.get_or("gamemode", ""),
        "",
        "rendering settings must not add a gamemode key"
    );
    assert_eq!(
        draft_props.get_or("difficulty", ""),
        "",
        "rendering settings must not add a difficulty key"
    );

    harness
        .get_by_label("MOTD")
        .type_text("Edited through the UI");
    harness.get_by_label("Hardcore").click();
    harness.get_by_label("Command blocks").click();
    harness.run_steps(2);
    harness.get_by_label("Save properties").click();
    harness.run_steps(2);

    // Toasts are shown in the header and must not cover any action button.
    let toast = bounds(&harness, "server.properties saved.");
    let start = bounds(&harness, "Start server");
    assert!(toast.3 <= 60.0, "toasts belong in the header: {toast:?}");
    let overlaps = toast.0 < start.2 && toast.2 > start.0 && toast.1 < start.3 && toast.3 > start.1;
    assert!(
        !overlaps,
        "toast {toast:?} overlaps the Start button {start:?}"
    );

    let saved = Properties::load(&dir);
    assert!(
        saved.get_or("motd", "").contains("Edited through the UI"),
        "MOTD should be written to server.properties, got {:?}",
        saved.get_or("motd", "")
    );
    assert!(
        fs::read_to_string(dir.join("server.properties"))
            .unwrap()
            .contains("# test server"),
        "saving should preserve comments in server.properties"
    );
    assert!(
        saved.get_bool("hardcore", false),
        "the Hardcore toggle should be saved"
    );
    assert!(
        saved.get_bool("enable-command-block", false),
        "the Command blocks toggle should be saved"
    );

    // Delete/remove confirmation.
    harness.get_by_label("Delete or remove server...").click();
    harness.run_steps(2);
    assert!(harness.state().show_remove.is_some());
    assert_inside(
        "delete dialog",
        "dialog title",
        bounds(&harness, "Delete server"),
        screen(),
    );
    snapshot(&mut harness, "10-remove-server-dialog");
    harness.get_by_label("Cancel").click();
    harness.run_steps(2);
    assert!(harness.state().show_remove.is_none());
    assert_eq!(
        harness.state().cfg.servers.len(),
        1,
        "cancel keeps the server"
    );

    // EULA prompt: pressing Start without eula.txt.
    fs::remove_file(dir.join("eula.txt")).unwrap();
    harness.get_by_label("Console").click();
    harness.run_steps(1);
    harness.get_by_label("Start server").click();
    harness.run_steps(2);
    assert!(
        harness.state().eula_prompt.is_some(),
        "starting without an accepted EULA should prompt"
    );
    let eula_image = snapshot(&mut harness, "11-eula-dialog");
    let link = bounds(&harness, "Read the Minecraft EULA");
    assert!(
        accent_pixels(&eula_image, link) > 20,
        "the EULA link should be drawn in the accent colour"
    );
    let accept = bounds(&harness, "Accept and start");
    let disabled_fill = pixel_at(&eula_image, accept.0 + 12.0, (accept.1 + accept.3) / 2.0);
    assert!(
        disabled_fill[1] < 120,
        "the disabled Accept button must not look enabled: {disabled_fill:?}"
    );
    harness.get_by_label("Cancel").click();
    harness.run_steps(2);
    assert!(harness.state().eula_prompt.is_none());
    assert!(
        !harness.state().status_of("settings").is_active(),
        "cancelling the EULA must not start the server"
    );
    assert!(
        !dir.join("eula.txt").exists(),
        "cancelling the EULA must not write eula.txt"
    );

    // Now accept it: the prompt's checkbox and button must write eula.txt and
    // hand over to the start path (which stops for the missing Java runtime).
    harness.get_by_label("Start server").click();
    harness.run_steps(2);
    assert!(harness.state().eula_prompt.is_some());
    harness
        .get_by_label("I have read and accept the Minecraft End User License Agreement")
        .click();
    harness.run_steps(2);
    assert!(harness.state().eula_agree, "the checkbox should be checked");
    let enabled_image = render(&mut harness);
    let enabled_fill = pixel_at(&enabled_image, accept.0 + 12.0, (accept.1 + accept.3) / 2.0);
    assert!(
        enabled_fill[1] > 150,
        "the enabled Accept button should be accent-coloured: {enabled_fill:?}"
    );
    harness.get_by_label("Accept and start").click();
    harness.run_steps(3);
    assert!(
        harness.state().eula_prompt.is_none(),
        "accepting should close the prompt"
    );
    assert!(
        minecraft::eula_accepted(&dir),
        "accepting should write eula=true to eula.txt"
    );
    assert!(
        !harness.state().status_of("settings").is_active(),
        "a placeholder jar without Java must not come online"
    );
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|t| t.text.contains("No Java runtime found")),
        "accepting should hand over to the start path, which reports the missing Java: {:?}",
        harness
            .state()
            .toasts
            .iter()
            .map(|t| &t.text)
            .collect::<Vec<_>>()
    );

    // Save runtime commits the draft: auto-restart and JVM args reach config.json.
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    harness
        .get_by_label("Restart automatically after a crash")
        .click();
    replace_text(&mut harness, "JVM arguments", "-XX:+UseSerialGC");
    harness.run_steps(2);
    harness.get_by_label("Save runtime").click();
    harness.run_steps(2);
    let stored = AppConfig::load();
    let saved = stored.find("settings").expect("server in config.json");
    assert!(
        saved.auto_restart,
        "Save runtime should persist the auto-restart toggle"
    );
    assert_eq!(saved.jvm_args, "-XX:+UseSerialGC");
    let draft = harness
        .state()
        .server_ui
        .get("settings")
        .and_then(|u| u.draft.clone())
        .expect("settings keeps a draft");
    assert_eq!(
        draft.jvm_args, "-XX:+UseSerialGC",
        "the saved draft should match what was typed"
    );
}

#[test]
fn remote_server_identity_card_does_not_edit_local_files() {
    use crafthost::node::{NodeRecord, NodeStatus};

    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let remote_dir =
        std::env::temp_dir().join(format!("crafthost-remote-identity-{}", std::process::id()));
    let _ = fs::remove_dir_all(&remote_dir);
    let mut cfg = server_config("remote-identity", "Remote Identity", &remote_dir);
    cfg.node_id = "remote-node-identity".to_string();
    let mut app = make_app(&ctx, vec![cfg]);
    app.show_server_list = false;
    app.identity_persisted = false;
    app.nodes.nodes.push(NodeRecord {
        id: "remote-node-identity".to_string(),
        name: "Build box".to_string(),
        address: "https://node.example.test:38412".to_string(),
        certificate_fingerprint: "ab".repeat(32),
        agent_version: "0.4.4".to_string(),
        protocol_version: crafthost::node::PROTOCOL_VERSION,
        last_seen: 1_700_000_000,
        status: NodeStatus::Online,
        token_hash: crafthost::node::token::hash_token(&"88".repeat(32)),
        ..Default::default()
    });
    app.load_server("remote-identity");
    app.tab = Tab::Settings;
    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label(
        "MOTD and server icon for a server on another node are not edited here. Use the web panel or the Files tab on that server.",
    );
    assert!(
        harness.query_by_label("Save MOTD").is_none(),
        "a remote server must not show the local MOTD Save button"
    );
    assert!(!remote_dir.exists(), "the local folder must not be touched");
}

#[test]
fn remote_server_mods_tab_points_to_the_web_panel() {
    use crafthost::node::{NodeRecord, NodeStatus};

    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let remote_dir =
        std::env::temp_dir().join(format!("crafthost-remote-mods-{}", std::process::id()));
    let _ = fs::remove_dir_all(&remote_dir);
    let mut cfg = server_config("remote-mods", "Remote Mods", &remote_dir);
    cfg.node_id = "remote-node-mods".to_string();
    let mut app = make_app(&ctx, vec![cfg]);
    app.show_server_list = false;
    app.identity_persisted = false;
    app.nodes.nodes.push(NodeRecord {
        id: "remote-node-mods".to_string(),
        name: "Build box".to_string(),
        address: "https://node.example.test:38412".to_string(),
        certificate_fingerprint: "ab".repeat(32),
        agent_version: "0.4.4".to_string(),
        protocol_version: crafthost::node::PROTOCOL_VERSION,
        last_seen: 1_700_000_000,
        status: NodeStatus::Online,
        token_hash: crafthost::node::token::hash_token(&"33".repeat(32)),
        ..Default::default()
    });
    app.load_server("remote-mods");
    app.tab = Tab::Mods;
    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label(
        "Mods & Plugins for a server on another node (Build box) are managed in the web panel. The web panel searches Modrinth and changes content on that node while the node is reachable.",
    );
    assert!(
        harness
            .query_by_label("Open Mods & Plugins in the web panel")
            .is_some(),
        "a remote server must offer the web panel button for Mods & Plugins"
    );
    assert!(harness.query_by_label("Browse content").is_none());
    assert!(!remote_dir.exists(), "the local folder must not be touched");
}

#[test]
fn offline_node_tabs_explain_the_node_instead_of_view_only() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let remote_dir =
        std::env::temp_dir().join(format!("crafthost-offline-tabs-{}", std::process::id()));
    let _ = fs::remove_dir_all(&remote_dir);
    let mut cfg = server_config("remote-offline", "Remote Offline", &remote_dir);
    cfg.node_id = "offline-node".to_string();
    let mut app = make_app(&ctx, vec![cfg]);
    app.show_server_list = false;
    app.identity_persisted = false;
    app.load_server("remote-offline");
    app.tab = Tab::Backups;
    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label("Node offline");
    assert!(
        harness.query_by_label("View only").is_none(),
        "an offline node must not be described as view-only access"
    );

    harness.state_mut().tab = Tab::Settings;
    harness.run_steps(2);
    harness.get_by_label("Node offline - settings are read-only until the node reconnects.");
    harness.get_by_label(
        "Node offline - scheduled commands cannot be changed until the node reconnects.",
    );
    assert!(
        harness
            .query_by_label("View only - scheduled commands cannot be changed.")
            .is_none(),
        "an offline node must not be described as view-only access"
    );
    assert!(
        harness
            .query_by_label(
                "View only - settings are read-only. Ask the server owner for control to make changes."
            )
            .is_none(),
        "an offline node must not be described as view-only access"
    );

    harness.state_mut().tab = Tab::Files;
    harness.run_steps(2);
    harness.get_by_label("Node offline");
    assert!(harness.query_by_label("View only").is_none());
    assert!(!remote_dir.exists());
}

#[test]
fn server_list_summary_mentions_offline_nodes() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let remote_dir =
        std::env::temp_dir().join(format!("crafthost-node-summary-{}", std::process::id()));
    let _ = fs::remove_dir_all(&remote_dir);
    let mut cfg = server_config("remote-summary", "Remote Offline", &remote_dir);
    cfg.node_id = "missing-node".to_string();
    let mut app = make_app(&ctx, vec![cfg]);
    app.show_server_list = true;
    app.identity_persisted = false;
    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label(
        "One server in this library. Remote Offline is on an offline node. Open Remote Offline to see the console, players, files and backups.",
    );
    harness.get_by_label("Node offline");
}

#[test]
fn server_card_shows_the_node_name_for_remote_servers() {
    use crafthost::node::{NodeRecord, NodeStatus};

    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let remote_dir =
        std::env::temp_dir().join(format!("crafthost-node-chip-{}", std::process::id()));
    let _ = fs::remove_dir_all(&remote_dir);
    let mut cfg = server_config("remote-chip", "Remote Chip", &remote_dir);
    cfg.node_id = "remote-node-chip".to_string();
    let mut app = make_app(&ctx, vec![cfg]);
    app.show_server_list = true;
    app.identity_persisted = false;
    app.nodes.nodes.push(NodeRecord {
        id: "remote-node-chip".to_string(),
        name: "Build box".to_string(),
        address: "https://node.example.test:38412".to_string(),
        certificate_fingerprint: "ab".repeat(32),
        agent_version: "0.4.4".to_string(),
        protocol_version: crafthost::node::PROTOCOL_VERSION,
        last_seen: 1_700_000_000,
        status: NodeStatus::Online,
        token_hash: crafthost::node::token::hash_token(&"22".repeat(32)),
        ..Default::default()
    });
    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label("node Build box");
    // A background health probe can finish at different times on different
    // systems. Accept either summary so the test checks the node chip and the
    // library wording without depending on the probe timing.
    let summary = if harness.state().server_node_offline("remote-chip") {
        "One server in this library. Remote Chip is on an offline node. Open Remote Chip to see the console, players, files and backups."
    } else {
        "One server in this library. Remote Chip is stopped. Open Remote Chip to see the console, players, files and backups."
    };
    harness.get_by_label(summary);
}

#[test]
fn server_list_opens_a_server_and_returns_to_the_list() {
    let _guard = serial();
    let _scratch = scratch();
    let alpha = server_dir("list-alpha");
    let beta = server_dir("list-beta");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![
            server_config("list-alpha", "Alpha", &alpha),
            server_config("list-beta", "Beta", &beta),
        ],
    );
    app.show_server_list = true;
    let alpha_runtime = app.runtime("list-alpha");
    alpha_runtime.shared.lock().status = Status::Running;
    alpha_runtime.refresh();
    let mut harness = harness(app);
    harness.run_steps(2);

    harness.get_by_label("YOUR LIBRARY");
    harness.get_by_label(
        "Two servers on this computer. Alpha is online; Beta is stopped. Open Alpha to see the console, players, files and backups.",
    );
    assert_eq!(
        harness.get_all_by_label("Alpha").count(),
        2,
        "the sidebar and the card both name Alpha"
    );
    assert_eq!(harness.get_all_by_label("Beta").count(), 2);
    for stat in ["PLAYERS", "UPTIME", "MEMORY", "JAVA"] {
        assert_eq!(
            harness.get_all_by_label(stat).count(),
            2,
            "each server card shows the {stat} stat"
        );
    }
    for label in ["Online", "Offline", "Play", "Start", "Stop"] {
        harness.get_by_label(label);
    }
    assert_eq!(
        harness.get_all_by_label("+ New server").count(),
        2,
        "the sidebar and the page header both offer + New server"
    );
    snapshot(&mut harness, "33-server-list");

    // The cards have the real actions; the first card belongs to Alpha.
    harness
        .get_all_by_label("Open console")
        .next()
        .expect("Alpha's card action")
        .click();
    harness.run_steps(2);
    assert!(!harness.state().show_server_list);
    assert_eq!(harness.state().selected.as_deref(), Some("list-alpha"));

    harness.get_by_label("Open All servers").click();
    harness.run_steps(2);
    assert!(harness.state().show_server_list);

    harness
        .get_all_by_label("Open console")
        .last()
        .expect("Beta's card action")
        .click();
    harness.run_steps(2);
    assert_eq!(harness.state().selected.as_deref(), Some("list-beta"));

    harness.get_by_label("Open All servers").click();
    harness.run_steps(2);
    harness
        .get_all_by_label("+ New server")
        .last()
        .expect("the header + New server action")
        .click();
    harness.run_steps(2);
    assert!(harness.state().new.open, "the list's action opens the form");
}

#[test]
fn dialogs_fit_the_minimum_window() {
    let _guard = serial();
    let _scratch = scratch();
    const MIN: (f32, f32) = (1020.0, 640.0);
    let area = (0.0, 0.0, MIN.0, MIN.1);

    // The delete dialog renders the absolute server folder, so this snapshot
    // cannot use the per-process UI root. A fixed neutral path keeps the
    // baseline deterministic and free of the build user's profile name.
    let dir = PathBuf::from(r"C:\Crafthost-tests\crafthost-ui-dialogs-min");
    let _stable = Scratch(dir.clone());
    prepare_server_dir(&dir);
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("dialogs-min", "Tiny Window", &dir)],
    );
    app.version_list = vec![VersionEntry {
        id: "1.21.4".to_string(),
        kind: "release".to_string(),
        url: String::new(),
    }];
    app.releases = vec!["1.21.4".to_string()];
    let mut harness = harness_sized(app, egui::vec2(MIN.0, MIN.1));

    // New-server dialog.
    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    harness.state_mut().new.dir = r"C:\Crafthost-tests\servers\new-server-min".to_string();
    harness.run_steps(2);
    for label in ["New Minecraft server", "Create server", "Cancel"] {
        assert_inside(
            "new server at minimum size",
            label,
            bounds(&harness, label),
            area,
        );
    }
    snapshot_sized(
        &mut harness,
        "20-new-server-dialog-min",
        MIN.0 as u32,
        MIN.1 as u32,
    );
    harness.get_by_label("Cancel").click();
    harness.run_steps(2);

    // Remove-server dialog.
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    harness.get_by_label("Delete or remove server...").click();
    harness.run_steps(2);
    for label in [
        "Delete server",
        "Delete server and files",
        "Remove from app, keep files",
        "Cancel",
    ] {
        assert_inside(
            "remove dialog at minimum size",
            label,
            bounds(&harness, label),
            area,
        );
    }
    snapshot_sized(
        &mut harness,
        "21-remove-dialog-min",
        MIN.0 as u32,
        MIN.1 as u32,
    );
    harness.get_by_label("Cancel").click();
    harness.run_steps(2);

    // EULA dialog.
    fs::remove_file(dir.join("eula.txt")).unwrap();
    harness.get_by_label("Console").click();
    harness.run_steps(1);
    harness.get_by_label("Start server").click();
    harness.run_steps(2);
    for label in ["Minecraft EULA", "Accept and start", "Cancel"] {
        assert_inside(
            "EULA dialog at minimum size",
            label,
            bounds(&harness, label),
            area,
        );
    }
    snapshot_sized(
        &mut harness,
        "22-eula-dialog-min",
        MIN.0 as u32,
        MIN.1 as u32,
    );
    harness.get_by_label("Cancel").click();
    harness.run_steps(2);

    // Restore and delete-backup dialogs (with a real backup in place).
    harness.get_by_label("Backups").click();
    harness.run_steps(2);
    harness.get_by_label("Create backup").click();
    wait_for_jobs(&mut harness, 30_000);
    harness.get_by_label("Restore").click();
    harness.run_steps(2);
    for label in ["Restore backup", "Restore now", "Cancel"] {
        assert_inside(
            "restore dialog at minimum size",
            label,
            bounds(&harness, label),
            area,
        );
    }
    snapshot_sized(
        &mut harness,
        "23-restore-dialog-min",
        MIN.0 as u32,
        MIN.1 as u32,
    );
    harness.get_by_label("Cancel").click();
    harness.run_steps(2);

    harness.get_by_label("Delete").click();
    harness.run_steps(2);
    for label in ["Delete backup", "Cancel"] {
        assert_inside(
            "delete dialog at minimum size",
            label,
            bounds(&harness, label),
            area,
        );
    }
    let confirm = harness
        .get_all_by_label("Delete")
        .last()
        .expect("confirm button");
    let rect = confirm.raw_bounds().expect("confirm button bounds");
    assert_inside(
        "delete dialog at minimum size",
        "Delete",
        (
            rect.x0 as f32,
            rect.y0 as f32,
            rect.x1 as f32,
            rect.y1 as f32,
        ),
        area,
    );
    snapshot_sized(
        &mut harness,
        "24-delete-dialog-min",
        MIN.0 as u32,
        MIN.1 as u32,
    );
    harness.get_all_by_label("Cancel").last().unwrap().click();
    harness.run_steps(2);

    // App-level settings fit the minimum window and open from the top bar.
    // The grouped settings list scrolls inside the window, so the Updates
    // card sits below the first viewport. Scroll to it and check that the
    // card and the pinned Close button fit the minimum window at any font
    // metrics (headless xvfb on Linux uses taller glyphs than Windows).
    harness.get_by_label("Crafthost settings").click();
    harness.run_steps(2);
    assert_inside(
        "app settings at minimum size",
        "Close",
        bounds(&harness, "Close"),
        area,
    );
    scroll_label_to(&mut harness, "Check for updates", 300.0);
    for label in ["Updates", "Current version", "Check for updates", "Close"] {
        assert_inside(
            "app settings at minimum size",
            label,
            bounds(&harness, label),
            area,
        );
    }
    harness.get_by_label("Close").click();
    harness.run_steps(2);
}

#[test]
fn setup_dialogs_fit_the_minimum_window() {
    let _guard = serial();
    let _scratch = scratch();
    const MIN: (f32, f32) = (1020.0, 640.0);
    let area = (0.0, 0.0, MIN.0, MIN.1);

    let dir = server_dir("setup-min");
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config("setup-min", "Setup Min", &dir)]);
    app.open_migration("setup-min");
    let mut harness = harness_sized(app, egui::vec2(MIN.0, MIN.1));

    for label in ["Switch server software", "Switch server", "Cancel"] {
        assert_inside(
            "migration dialog at minimum size",
            label,
            bounds(&harness, label),
            area,
        );
    }
    harness.get_by_label("Cancel").click();
    harness.run_steps(2);

    harness.state_mut().open_presets("setup-min");
    harness.run_steps(2);
    for label in ["Apply SMP", "Apply Hardcore", "Close"] {
        assert_inside(
            "presets dialog at minimum size",
            label,
            bounds(&harness, label),
            area,
        );
    }
    harness.get_by_label("Close").click();
    harness.run_steps(2);

    harness.state_mut().open_multiworld("setup-min");
    harness.run_steps(2);
    for label in ["Multiworld setup", "Set up worlds", "Cancel"] {
        assert_inside(
            "multiworld dialog at minimum size",
            label,
            bounds(&harness, label),
            area,
        );
    }
}

#[test]
fn multiworld_failure_rows_fit_the_minimum_window() {
    let _guard = serial();
    let _scratch = scratch();
    const MIN: (f32, f32) = (1020.0, 640.0);
    let area = (0.0, 0.0, MIN.0, MIN.1);
    let dir = server_dir("setup-failures");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("setup-failures", "Setup Failures", &dir)],
    );
    app.tab = Tab::Settings;
    app.server_ui
        .get_mut("setup-failures")
        .expect("server ui")
        .world_commands = vec![
        WorldCommand {
            world: "pvp".to_string(),
            command: "mv create pvp normal".to_string(),
            state: WorldCommandState::Failed(
                "the /mv command was not recognized; check that Multiverse-Core loaded".to_string(),
            ),
            send_at: 0.0,
            sent_at: None,
            after_seq: 0,
            capture_id: None,
        },
        WorldCommand {
            world: "creative".to_string(),
            command: "mv create creative normal".to_string(),
            state: WorldCommandState::Failed(
                "no response from Multiverse after 5 minutes".to_string(),
            ),
            send_at: 0.0,
            sent_at: None,
            after_seq: 0,
            capture_id: None,
        },
    ];
    let mut harness = harness_sized(app, egui::vec2(MIN.0, MIN.1));
    harness.run_steps(2);
    for label in [
        "Multiworld failed: pvp (the /mv command was not recognized; check that Multiverse-Core loaded).",
        "Multiworld failed: creative (no response from Multiverse after 5 minutes).",
        "Retry failed",
    ] {
        assert_inside(
            "multiworld failure row at minimum size",
            label,
            bounds(&harness, label),
            area,
        );
    }
}

#[test]
fn backup_and_restore_through_ui() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("backups");
    let ctx = egui::Context::default();
    let app = make_app(&ctx, vec![server_config("backups", "Backup Server", &dir)]);
    let mut harness = harness(app);

    harness.get_by_label("Backups").click();
    harness.run_steps(2);

    harness.get_by_label("Create backup").click();
    wait_for_jobs(&mut harness, 30_000);
    let count = harness
        .state()
        .server_ui
        .get("backups")
        .map(|u| u.backups.len())
        .unwrap_or(0);
    assert_eq!(count, 1, "one backup should be listed after creating it");
    assert!(
        harness.state().server_ui.get("backups").is_some_and(|u| u
            .backups
            .iter()
            .any(|backup| backup.reason == crafthost::backup::Reason::Manual)),
        "a created backup must be listed as a manual archive"
    );
    assert_inside(
        "backups",
        "backup row",
        bounds(&harness, "Restore"),
        (theme::SIDEBAR_WIDTH, 0.0, WIDTH, HEIGHT),
    );
    assert_inside(
        "backups",
        "reason chip",
        bounds(&harness, "Manual"),
        (theme::SIDEBAR_WIDTH, 0.0, WIDTH, HEIGHT),
    );
    assert!(
        harness
            .query_by_role_and_label(egui::accesskit::Role::ComboBox, "Keep for at least")
            .is_some(),
        "the retention setting must offer a day window"
    );
    snapshot(&mut harness, "12-backups-list");

    fs::write(dir.join("world/level.dat"), b"changed level").unwrap();
    fs::write(dir.join("world/region/r.9.9.mca"), b"stale chunk").unwrap();
    harness.get_by_label("Restore").click();
    harness.run_steps(2);
    assert!(
        harness
            .state()
            .server_ui
            .get("backups")
            .and_then(|u| u.confirm_restore.clone())
            .is_some(),
        "Restore should open the confirmation dialog"
    );
    assert!(
        harness
            .query_by_label("This replaces the current world of Backup Server. Continue?")
            .is_some(),
        "the dialog must say in plain words what the restore replaces"
    );
    snapshot(&mut harness, "13-restore-dialog");

    harness.get_by_label("Restore now").click();
    wait_for_jobs(&mut harness, 30_000);
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| !toast.error && toast.text.starts_with("Restored world from backup-")),
        "restore completion should name the world and archive: {:?}",
        harness
            .state()
            .toasts
            .iter()
            .map(|toast| toast.text.as_str())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        fs::read(dir.join("world/level.dat")).unwrap(),
        b"original level",
        "restoring should put the backed-up world back"
    );
    assert!(
        !dir.join("world/region/r.9.9.mca").exists(),
        "restoring should replace the whole world folder"
    );
    assert!(
        harness
            .state()
            .server_ui
            .get("backups")
            .and_then(|u| u.confirm_restore.clone())
            .is_none(),
        "the restore dialog should close"
    );
    let after_restore = harness.state().server_ui.get("backups").unwrap();
    assert_eq!(
        after_restore.backups.len(),
        2,
        "the restore must keep the replaced world as a before-restore backup"
    );
    assert!(
        after_restore
            .backups
            .iter()
            .any(|backup| backup.reason == crafthost::backup::Reason::BeforeRestore),
        "the undo copy must be listed with its reason"
    );

    harness
        .get_all_by_label("Delete")
        .next()
        .expect("a delete button on the first row")
        .click();
    harness.run_steps(2);
    snapshot(&mut harness, "14-delete-backup-dialog");
    harness
        .get_all_by_label("Delete")
        .last()
        .expect("confirm button in the dialog")
        .click();
    harness.run_steps(2);
    assert_eq!(
        harness
            .state()
            .server_ui
            .get("backups")
            .map(|u| u.backups.len())
            .unwrap_or(0),
        1,
        "confirming should delete one archive and keep the undo copy"
    );
    snapshot(&mut harness, "15-backups-after-delete");
}

#[test]
fn automatic_backup_policy_saves_runs_and_prunes() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("automatic-backups");
    let backup_dir = crafthost::backup::backups_dir(&dir);
    fs::create_dir_all(&backup_dir).unwrap();
    for stamp in [
        "20200101-000000",
        "20200102-000000",
        "20200103-000000",
        "20200104-000000",
        "20200105-000000",
    ] {
        fs::write(backup_dir.join(format!("auto-backup-{stamp}.zip")), b"old").unwrap();
    }
    let manual = backup_dir.join("backup-20200101-000000.zip");
    fs::write(&manual, b"manual").unwrap();

    let ctx = egui::Context::default();
    let app = make_app(
        &ctx,
        vec![server_config(
            "automatic-backups",
            "Automatic Backups",
            &dir,
        )],
    );
    let mut harness = harness(app);
    // Opening Settings first creates a draft snapshot. Changing the policy from
    // the Backups tab and then saving/starting must not restore that old value.
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    harness.get_by_label("Backups").click();
    harness.run_steps(2);
    assert!(
        harness
            .query_by_role_and_label(egui::accesskit::Role::ComboBox, "Automatic backups")
            .is_some(),
        "automatic backups must expose a labeled interval control"
    );

    // Change the real control, not just the config behind it.
    harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Automatic backups")
        .click();
    harness.run_steps(2);
    harness.get_by_label("Every 1 hour").click();
    harness.run_steps(2);
    assert_eq!(
        harness
            .state()
            .cfg
            .schedules("automatic-backups")
            .backup
            .interval_minutes,
        60
    );
    assert_eq!(
        AppConfig::load()
            .schedules("automatic-backups")
            .backup
            .interval_minutes,
        60,
        "the automatic-backup policy must be persisted"
    );
    harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Keep automatic backups")
        .click();
    harness.run_steps(2);
    harness.get_by_label("2 backups").click();
    harness.run_steps(2);
    assert_eq!(
        harness
            .state()
            .cfg
            .schedules("automatic-backups")
            .backup
            .retention,
        2
    );
    assert_eq!(
        AppConfig::load()
            .schedules("automatic-backups")
            .backup
            .retention,
        2,
        "the retention control must be persisted"
    );

    // Saving the older Settings draft must preserve the newer backup policy.
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    harness.get_by_label("Save runtime").click();
    harness.run_steps(2);
    assert_eq!(
        harness
            .state()
            .cfg
            .schedules("automatic-backups")
            .backup
            .interval_minutes,
        60,
        "Save runtime must not revert the Backups-tab policy"
    );
    assert_eq!(
        harness
            .state()
            .cfg
            .schedules("automatic-backups")
            .backup
            .retention,
        2
    );
    assert_eq!(
        AppConfig::load()
            .schedules("automatic-backups")
            .backup
            .interval_minutes,
        60,
        "the saved config must keep the new policy"
    );
    assert_eq!(
        AppConfig::load()
            .schedules("automatic-backups")
            .backup
            .retention,
        2
    );
    harness.get_by_label("Backups").click();
    harness.run_steps(2);
    assert!(
        harness
            .query_by_label(
                "waiting for the server to be Running. Manual and before-restore archives are never removed.",
            )
            .is_some(),
        "an interval on a stopped server must wait for Running"
    );
    assert!(
        harness
            .state()
            .cfg
            .schedules("automatic-backups")
            .backup
            .next_run
            .is_none(),
        "a stopped server must not have a due automatic backup"
    );

    let runtime = harness.state_mut().runtime("automatic-backups");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    harness.run_steps(2);
    let naturally_scheduled = harness
        .state()
        .cfg
        .schedules("automatic-backups")
        .backup
        .next_run
        .expect("a Running server should arm the interval timer");
    assert!(
        naturally_scheduled > harness.state().schedule_now,
        "the first automatic run must wait for the interval"
    );
    assert!(
        harness.state().jobs.is_empty(),
        "arming the timer must not create a backup immediately"
    );

    // Fake clock: move exactly to the persisted due second and prove one run.
    harness.state_mut().schedule_clock_fixed = true;
    harness.state_mut().schedule_now = naturally_scheduled;
    harness.run_steps(2);
    wait_for_jobs(&mut harness, 30_000);

    let backups = crafthost::backup::list(&dir);
    let automatic: Vec<_> = backups
        .iter()
        .filter(|backup| backup.reason == crafthost::backup::Reason::Scheduled)
        .collect();
    assert_eq!(
        automatic.len(),
        2,
        "the new backup plus the newest old automatic archive should remain"
    );
    assert!(
        backups
            .iter()
            .any(|backup| backup.name == "backup-20200101-000000.zip"),
        "automatic retention must not delete manual backups"
    );
    for old in ["20200101-000000", "20200104-000000"] {
        assert!(
            !backup_dir.join(format!("auto-backup-{old}.zip")).exists(),
            "archives beyond the configured keep count should be pruned"
        );
    }
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| !toast.error && toast.text.contains("Automatic backup saved")),
        "the automatic run should report its result"
    );
    let next = harness
        .state()
        .cfg
        .schedules("automatic-backups")
        .backup
        .next_run
        .expect("the next automatic backup must be scheduled");
    assert!(
        next > harness.state().schedule_now,
        "the next run must be in the future, not a busy loop"
    );
    let last = AppConfig::load()
        .schedules("automatic-backups")
        .backup
        .last_run
        .expect("the automatic run outcome must be persisted");
    assert_eq!(last.outcome, crafthost::schedule::RunOutcome::Success);

    // A short stop keeps a still-future timer. Starting and stopping are not
    // backup-ready states, so once the due time is missed the timer is cleared
    // and a later Running transition arms fresh instead of catching up.
    let runtime = harness.state_mut().runtime("automatic-backups");
    runtime.shared.lock().status = Status::Starting;
    runtime.cache.status = Status::Starting;
    harness.state_mut().schedule_now = next - 1;
    harness.run_steps(2);
    assert_eq!(
        harness
            .state()
            .cfg
            .schedules("automatic-backups")
            .backup
            .next_run,
        Some(next),
        "a short stop must preserve the future timer"
    );
    for status in [Status::Starting, Status::Stopped] {
        harness.state_mut().schedule_now = next + 1;
        let runtime = harness.state_mut().runtime("automatic-backups");
        runtime.shared.lock().status = status;
        runtime.cache.status = status;
        harness.run_steps(2);
        assert!(
            harness
                .state()
                .cfg
                .schedules("automatic-backups")
                .backup
                .next_run
                .is_none(),
            "{status:?} must clear a timer whose due time was missed"
        );
    }
    let runtime = harness.state_mut().runtime("automatic-backups");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    harness.run_steps(2);
    let rescheduled = harness
        .state()
        .cfg
        .schedules("automatic-backups")
        .backup
        .next_run
        .expect("Running must schedule a fresh backup after a stop");
    assert!(rescheduled > harness.state().schedule_now);

    // Check reconstruction last. This second App ticks the shared config file,
    // and its watcher notification must not arrive while the harness above is
    // still asserting its in-memory timer.
    let mut restored = App::with_config(&egui::Context::default(), AppConfig::load());
    restored.schedule_clock_fixed = true;
    restored.schedule_now = rescheduled - 1;
    restored.tick(&egui::Context::default());
    let restored_policy = restored.cfg.schedules("automatic-backups").backup;
    assert_eq!(restored_policy.interval_minutes, 60);
    assert_eq!(restored_policy.retention, 2);
    assert_eq!(
        restored_policy.next_run,
        Some(rescheduled),
        "a future next run must survive reconstruction and a stopped tick"
    );
    assert_eq!(
        restored_policy.last_run.as_ref().map(|run| run.outcome),
        Some(crafthost::schedule::RunOutcome::Success),
        "interval, retention, next run and outcome must survive app reconstruction"
    );
    restored.schedule_now = rescheduled + 1;
    restored.tick(&egui::Context::default());
    assert_eq!(
        restored.cfg.schedules("automatic-backups").backup.next_run,
        None,
        "a due time missed while stopped must clear instead of catching up"
    );
}

#[test]
fn delete_server_removes_files_backups_tunnel_jobs_and_config() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "delete-everything";
    let dir = server_dir(id);
    fs::create_dir_all(dir.join("logs")).unwrap();
    fs::write(dir.join("logs/latest.log"), b"delete me").unwrap();
    fs::create_dir_all(dir.join("plugins")).unwrap();
    fs::write(dir.join("plugins/example.jar"), b"jar").unwrap();
    fs::create_dir_all(dir.join("backups")).unwrap();
    fs::write(dir.join("backups/backup.zip"), b"inside").unwrap();
    let external = backup::external_backups_dir(id).expect("safe server id");
    fs::create_dir_all(&external).unwrap();
    fs::write(external.join("auto-backup.zip"), b"outside").unwrap();

    let java = ui_root().join("delete-java/bin/java.exe");
    fs::create_dir_all(java.parent().unwrap()).unwrap();
    fs::write(&java, b"fake java").unwrap();
    let mut cfg = server_config(id, "Delete Everything", &dir);
    cfg.firewall_java_paths = vec![r"C:\Old Java\bin\java.exe".to_string()];
    cfg.java_path = java.to_string_lossy().to_string();

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    let firewall_calls = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
    let recorded = firewall_calls.clone();
    app.firewall_remover = Arc::new(move |path| {
        recorded
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(path.to_path_buf());
        Ok(())
    });
    let mut schedules = ServerSchedules::default();
    schedules.backup.interval_minutes = 30;
    app.set_schedules(id, schedules);
    app.jobs.push(running_job(
        Some(id),
        Some(&dir),
        JobKind::Migration {
            server_id: id.to_string(),
            version: "1.21.4".to_string(),
            software: "Paper".to_string(),
            jar: "server.jar".to_string(),
            cancel: Default::default(),
            report: Default::default(),
        },
    ));
    // A background worker must finish before hard delete may touch its
    // folder; finished job bookkeeping is still removed here.
    app.jobs.last_mut().unwrap().finished = true;

    // Attach a real fake tunnel child, then delete while it is live. Its
    // Stop path must close the child before the folder disappears.
    let tunnel_pid = Arc::new(Mutex::new(None));
    let tunnel_pid_slot = tunnel_pid.clone();
    let launcher: tunnel::Launcher = Arc::new(move |_port| {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let child = std::process::Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-Command",
                    "Write-Output 'tcp://fake.a.pinggy.link:45678'; Start-Sleep -Seconds 30",
                ])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|error| error.to_string())?;
            *tunnel_pid_slot.lock().unwrap() = Some(child.id());
            Ok(child)
        }
        #[cfg(not(windows))]
        {
            let child = std::process::Command::new("sh")
                .args(["-c", "echo tcp://fake.a.pinggy.link:45678; sleep 30"])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|error| error.to_string())?;
            *tunnel_pid_slot.lock().unwrap() = Some(child.id());
            Ok(child)
        }
    });
    app.tunnels.insert(
        id.to_string(),
        tunnel::Tunnel::start(25565, &launcher).expect("fake tunnel starts"),
    );

    let mut harness = harness(app);
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    harness.get_by_label("Delete or remove server...").click();
    harness.run_steps(2);
    assert_inside(
        "delete dialog",
        "dialog title",
        bounds(&harness, "Delete server"),
        screen(),
    );
    harness.get_by_label("Delete server and files").click();
    harness.run_steps(2);

    assert!(!dir.exists(), "the server folder must be gone");
    assert!(
        !external.exists(),
        "the external backup folder for this server must be gone"
    );
    let saved = AppConfig::load();
    assert!(saved.servers.is_empty(), "the config entry must be gone");
    assert_eq!(saved.schedules(id).backup.interval_minutes, 0);
    assert!(saved.schedules(id).backup.next_run.is_none());
    let state = harness.state();
    assert!(state.jobs.is_empty(), "pending jobs must be gone");
    assert!(state.tunnels.is_empty(), "the tunnel must be gone");
    assert!(state.server_ui.is_empty());
    assert!(state.selected.is_none());
    assert_eq!(
        *firewall_calls.lock().unwrap(),
        vec![PathBuf::from(r"C:\Old Java\bin\java.exe"), java.clone()],
        "both the rule history and the current runtime must be removed"
    );
    assert!(
        state
            .toasts
            .iter()
            .any(|toast| toast.text.contains("Deleted \"Delete Everything\"")),
        "the delete result should be visible"
    );
    let tunnel_pid = tunnel_pid.lock().unwrap().expect("tunnel child pid");
    assert!(!pid_alive(tunnel_pid), "the tunnel child must not survive");

    // Nothing may reappear when the app is rebuilt from disk.
    let reloaded = App::with_config(&ctx, AppConfig::load());
    assert!(reloaded.cfg.find(id).is_none());
    assert!(!dir.exists());
}

#[test]
fn delete_cancels_and_awaits_real_folder_workers() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "delete-busy-job";
    let dir = server_dir(id);
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Busy Job", &dir)]);

    // One worker honours cancellation and writes one last marker before it
    // exits. The other ignores cancellation for a while, emulating a backup or
    // restore that must finish its current atomic step. Delete must join both
    // before it removes the folder.
    let cancellable = Arc::new(AtomicBool::new(false));
    let cancellable_finished = Arc::new(AtomicBool::new(false));
    let cancellable_started = Arc::new(AtomicBool::new(false));
    let cancellable_dir = dir.clone();
    let cancellable_cancel = cancellable.clone();
    let cancellable_done = cancellable_finished.clone();
    let cancellable_seen = cancellable_started.clone();
    let cancellable_worker = std::thread::spawn(move || {
        cancellable_seen.store(true, Ordering::SeqCst);
        while !cancellable_cancel.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(2));
        }
        fs::write(cancellable_dir.join("late-cancellable.txt"), b"late").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        cancellable_done.store(true, Ordering::SeqCst);
    });
    while !cancellable_started.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut cancellable_job = running_job(
        Some(id),
        Some(&dir),
        JobKind::InstallFile {
            server_id: id.to_string(),
            relative: PathBuf::from("late-cancellable.txt"),
            source: PathBuf::from("unused"),
        },
    );
    cancellable_job.cancel = cancellable.clone();
    cancellable_job.worker = Some(cancellable_worker);
    app.jobs.push(cancellable_job);

    let blocking_finished = Arc::new(AtomicBool::new(false));
    let blocking_started = Arc::new(AtomicBool::new(false));
    let blocking_dir = dir.clone();
    let blocking_done = blocking_finished.clone();
    let blocking_seen = blocking_started.clone();
    let blocking_worker = std::thread::spawn(move || {
        blocking_seen.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(120));
        fs::write(blocking_dir.join("late-blocking.txt"), b"late").unwrap();
        blocking_done.store(true, Ordering::SeqCst);
    });
    while !blocking_started.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut blocking_job = running_job(
        Some(id),
        Some(&dir),
        JobKind::Migration {
            server_id: id.to_string(),
            version: "1.21.4".to_string(),
            software: "Paper".to_string(),
            jar: "server.jar".to_string(),
            cancel: Default::default(),
            report: Default::default(),
        },
    );
    blocking_job.worker = Some(blocking_worker);
    app.jobs.push(blocking_job);

    let delete_started = Instant::now();
    app.delete_server(id, false).expect("hard delete succeeds");
    let delete_elapsed = delete_started.elapsed();

    assert!(
        delete_elapsed >= Duration::from_millis(80),
        "delete must wait for the non-cancellable worker, took {delete_elapsed:?}"
    );
    assert!(cancellable.load(Ordering::SeqCst));
    assert!(cancellable_finished.load(Ordering::SeqCst));
    assert!(blocking_finished.load(Ordering::SeqCst));
    assert!(app.cfg.find(id).is_none());
    assert!(app.jobs.is_empty(), "all matching jobs must be removed");
    assert!(!dir.exists(), "the server folder must be gone");

    // A worker that was not joined could recreate the folder after deletion.
    std::thread::sleep(Duration::from_millis(100));
    assert!(!dir.exists(), "no worker may recreate the deleted folder");
    assert!(AppConfig::load().find(id).is_none());
}

#[test]
fn a_spawned_cancellable_folder_job_is_cancelled_and_joined() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "delete-spawned-job";
    let dir = server_dir(id);
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Spawned Job", &dir)]);

    let cancel = Arc::new(AtomicBool::new(false));
    let started = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicBool::new(false));
    let worker_cancel = cancel.clone();
    let worker_started = started.clone();
    let worker_finished = finished.clone();
    let worker_dir = dir.clone();
    app.spawn_job(
        "Spawned folder worker",
        Some(id.to_string()),
        Some(dir.clone()),
        JobKind::ServerDownload {
            server_id: id.to_string(),
            version: "1.21.4".to_string(),
            software: "Vanilla".to_string(),
            initial: false,
            cancel: Some(cancel.clone()),
            created_dir: false,
            geyser_port: None,
        },
        Box::new(move |_| {
            worker_started.store(true, Ordering::SeqCst);
            while !worker_cancel.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            // Give delete time to remove the folder if it failed to join us.
            std::thread::sleep(Duration::from_millis(30));
            fs::write(worker_dir.join("spawned-late.txt"), b"late").unwrap();
            worker_finished.store(true, Ordering::SeqCst);
            Ok(())
        }),
    );
    while !started.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(1));
    }

    app.delete_server(id, false).expect("hard delete succeeds");

    assert!(cancel.load(Ordering::SeqCst));
    assert!(finished.load(Ordering::SeqCst));
    assert!(app.cfg.find(id).is_none());
    assert!(app.jobs.is_empty());
    assert!(!dir.exists());
    std::thread::sleep(Duration::from_millis(80));
    assert!(
        !dir.exists(),
        "the spawned worker must not recreate the folder"
    );
}

#[test]
fn a_failed_config_save_leaves_the_server_and_folder_untouched() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "delete-save-failure";
    let dir = server_dir(id);
    let java = ui_root().join("save-failure-java/bin/java.exe");
    fs::create_dir_all(java.parent().unwrap()).unwrap();
    fs::write(&java, b"fake java").unwrap();
    let ctx = egui::Context::default();
    let mut config = server_config(id, "Save Failure", &dir);
    config.java_path = java.to_string_lossy().to_string();
    let mut app = make_app(&ctx, vec![config]);
    let removed = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
    let recorded = removed.clone();
    app.firewall_remover = Arc::new(move |path| {
        recorded
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(path.to_path_buf());
        Ok(())
    });

    let config = config_path();
    let _ = fs::remove_file(&config);
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::create_dir(&config).unwrap();

    let error = app.delete_server(id, false).unwrap_err();
    assert!(error.contains("could not save"), "{error}");
    assert!(dir.join("world/level.dat").is_file(), "files must survive");
    assert!(
        app.cfg.find(id).is_some(),
        "the in-memory entry is rolled back"
    );
    assert!(
        removed.lock().unwrap().is_empty(),
        "the firewall rule must not be removed when the config save fails"
    );

    let _ = fs::remove_dir(&config);
}

#[test]
fn deleting_one_server_keeps_a_shared_java_firewall_rule() {
    let _guard = serial();
    let _scratch = scratch();

    let java = ui_root().join("shared-java/bin/java.exe");
    fs::create_dir_all(java.parent().unwrap()).unwrap();
    fs::write(&java, b"fake java").unwrap();

    let first_dir = server_dir("shared-java-first");
    let second_dir = server_dir("shared-java-second");
    let mut first = server_config("shared-java-first", "First", &first_dir);
    first.java_path = java.to_string_lossy().to_string();
    let mut second = server_config("shared-java-second", "Second", &second_dir);
    second.java_path = first.java_path.clone();

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![first, second]);
    let firewall_calls = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
    let recorded = firewall_calls.clone();
    app.firewall_remover = Arc::new(move |path| {
        recorded
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(path.to_path_buf());
        Ok(())
    });

    app.delete_server("shared-java-first", false)
        .expect("first server delete");
    assert!(!first_dir.exists());
    assert!(
        firewall_calls.lock().unwrap().is_empty(),
        "the shared Java rule is still needed by the second server"
    );
    assert!(app.cfg.find("shared-java-second").is_some());

    app.delete_server("shared-java-second", false)
        .expect("second server delete");
    assert!(!second_dir.exists());
    assert_eq!(
        *firewall_calls.lock().unwrap(),
        vec![java.clone()],
        "only the last server using that Java may remove its rule"
    );
}

#[test]
fn soft_remove_keeps_the_folder_backups_and_firewall_rule() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "soft-remove";
    let dir = server_dir(id);
    let external = backup::external_backups_dir(id).expect("safe server id");
    fs::create_dir_all(&external).unwrap();
    fs::write(external.join("keep.zip"), b"keep").unwrap();
    let java = ui_root().join("soft-java/bin/java.exe");
    fs::create_dir_all(java.parent().unwrap()).unwrap();
    fs::write(&java, b"fake java").unwrap();
    let mut cfg = server_config(id, "Soft Remove", &dir);
    cfg.java_path = java.to_string_lossy().to_string();

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    let firewall_calls = Arc::new(Mutex::new(0usize));
    let recorded = firewall_calls.clone();
    app.firewall_remover = Arc::new(move |_| {
        *recorded.lock().unwrap() += 1;
        Ok(())
    });

    let mut harness = harness(app);
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    harness.get_by_label("Delete or remove server...").click();
    harness.run_steps(2);
    harness.get_by_label("Remove from app, keep files").click();
    harness.run_steps(2);

    assert!(dir.join("world/level.dat").is_file(), "files must stay");
    assert!(dir.join("server.jar").is_file());
    assert!(external.join("keep.zip").is_file());
    assert_eq!(*firewall_calls.lock().unwrap(), 0);
    assert!(AppConfig::load().find(id).is_none());
    assert!(harness.state().cfg.find(id).is_none());
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("left untouched")),
        "the soft path should say the files were kept"
    );
}

#[test]
fn deleting_a_running_server_force_kills_the_process() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "delete-running";
    let dir = server_dir(id);
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Delete Running", &dir)]);
    let runtime = app.runtime(id);
    #[cfg(windows)]
    let child = {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()
            .expect("fake java process")
    };
    #[cfg(not(windows))]
    let child = std::process::Command::new("sh")
        .args(["-c", "sleep 30"])
        .spawn()
        .expect("fake java process");
    let pid = child.id();
    {
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.child = Some(child);
        // No console: Stop reports Failed, so delete takes the force path
        // immediately instead of waiting out the graceful deadline.
        inner.stdin = None;
    }
    runtime.cache.status = Status::Running;
    assert!(pid_alive(pid));
    let kill_probe = runtime.shared.clone();

    let outcome = app.delete_server(id, false).expect("hard delete succeeds");
    assert!(
        kill_probe.kill_count() > 0,
        "the no-console path must take the force-kill branch"
    );
    assert!(outcome.warnings.is_empty());
    assert!(!pid_alive(pid), "the fake Java process must be gone");
    assert!(!dir.exists());
    assert!(app.cfg.find(id).is_none());
}

#[cfg(windows)]
fn fake_java(dir: &Path, marker: &Path, value: &str) -> std::process::Child {
    use std::os::windows::process::CommandExt;
    // A batch file starts at once, unlike Windows PowerShell, which can take
    // longer than the delete grace to boot on a busy machine. It reads one
    // line from stdin and opens no window, like the real fake Java did.
    let script = dir.join("fake-java.cmd");
    std::fs::write(
        &script,
        "@echo off\r\nset /p line=\r\nif \"%line%\"==\"stop\" (\r\n  >\"%CRAFTHOST_FAKE_MARKER%\" echo %CRAFTHOST_FAKE_VALUE%\r\n  exit /b 0\r\n)\r\nping -n 31 127.0.0.1 >nul\r\n",
    )
    .unwrap();
    std::process::Command::new("cmd.exe")
        .arg("/c")
        .arg(&script)
        .env("CRAFTHOST_FAKE_MARKER", marker)
        .env("CRAFTHOST_FAKE_VALUE", value)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn()
        .expect("fake java process")
}

#[test]
fn deleting_a_running_server_uses_the_graceful_stop_path() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "delete-graceful";
    let dir = server_dir(id);
    let marker = ui_root().join("graceful-stop-marker.txt");
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Delete Graceful", &dir)]);
    app.delete_grace = Duration::from_secs(3);

    let runtime = app.runtime(id);
    #[cfg(windows)]
    let mut child = fake_java(&dir, &marker, "graceful");
    #[cfg(not(windows))]
    let mut child = std::process::Command::new("sh")
        .args([
            "-c",
            "IFS= read -r line; if [ \"$line\" = stop ]; then printf graceful > \"$CRAFTHOST_GRACEFUL_MARKER\"; exit 0; fi; sleep 30",
        ])
        .env("CRAFTHOST_GRACEFUL_MARKER", &marker)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("fake java process");
    let pid = child.id();
    let stdin = child.stdin.take().expect("fake java stdin");
    {
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.child = Some(child);
        // This is the real console write path, unlike the force-kill test.
        inner.stdin = Some(Box::new(stdin));
    }
    runtime.cache.status = Status::Running;
    let kill_probe = runtime.shared.clone();

    // Mimic Runtime's waiter thread: leave the child in Shared while it is
    // alive so `stop()` still sees a process, then record its real exit.
    let shared = runtime.shared.clone();
    let watcher = std::thread::spawn(move || loop {
        let exited = {
            let mut inner = shared.lock();
            inner
                .child
                .as_mut()
                .map(|child| matches!(child.try_wait(), Ok(Some(_))))
                .unwrap_or(true)
        };
        if exited {
            let mut inner = shared.lock();
            if let Some(mut child) = inner.child.take() {
                let _ = child.wait();
            }
            inner.status = Status::Stopped;
            inner.stopped_at = Some(Instant::now());
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    });

    let started = Instant::now();
    let outcome = app.delete_server(id, false).expect("hard delete succeeds");
    let elapsed = started.elapsed();
    watcher.join().unwrap();

    assert!(outcome.warnings.is_empty());
    assert!(marker.is_file(), "the fake process must receive `stop`");
    assert_eq!(fs::read_to_string(&marker).unwrap().trim(), "graceful");
    assert!(
        elapsed < Duration::from_secs(2),
        "graceful exit must not fall through to the force-kill deadline: {elapsed:?}"
    );
    assert!(!pid_alive(pid), "no java child may survive");
    assert_eq!(
        kill_probe.kill_count(),
        0,
        "a process that exited after `stop` must not be force-killed"
    );
    assert!(!dir.exists());
    assert!(app.cfg.find(id).is_none());
}

#[test]
fn deleting_a_running_server_waits_then_force_kills() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "delete-timeout-force";
    let dir = server_dir(id);
    let marker = ui_root().join("timeout-stop-marker.txt");
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Delete Timeout", &dir)]);
    app.delete_grace = Duration::from_secs(2);

    let runtime = app.runtime(id);
    #[cfg(windows)]
    let mut child = fake_java(&dir, &marker, "stop-received");
    #[cfg(not(windows))]
    let mut child = std::process::Command::new("sh")
        .args([
            "-c",
            "IFS= read -r line; if [ \"$line\" = stop ]; then printf stop-received > \"$CRAFTHOST_TIMEOUT_MARKER\"; fi; sleep 30",
        ])
        .env("CRAFTHOST_TIMEOUT_MARKER", &marker)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("fake java process");
    let pid = child.id();
    let stdin = child.stdin.take().expect("fake java stdin");
    {
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.child = Some(child);
        inner.stdin = Some(Box::new(stdin));
    }
    runtime.cache.status = Status::Running;
    let kill_probe = runtime.shared.clone();

    let started = Instant::now();
    let outcome = app.delete_server(id, false).expect("hard delete succeeds");
    let elapsed = started.elapsed();

    assert!(outcome.warnings.is_empty());
    assert!(marker.is_file(), "the process must receive `stop` first");
    assert_eq!(fs::read_to_string(&marker).unwrap().trim(), "stop-received");
    assert!(
        elapsed >= Duration::from_millis(1900),
        "delete must wait out the graceful deadline: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(6),
        "force-kill must not add a large extra delay: {elapsed:?}"
    );
    assert!(
        kill_probe.kill_count() > 0,
        "a process that ignores `stop` must be force-killed after the wait"
    );
    assert!(!pid_alive(pid), "no java child may survive");
    assert!(!dir.exists());
    assert!(app.cfg.find(id).is_none());
}

#[test]
fn scheduled_commands_run_from_settings_and_reach_server_stdin() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("scheduled-command");
    let id = "scheduled-command";
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Scheduled Command", &dir)]);
    let sent = Arc::new(Mutex::new(Vec::new()));
    {
        let runtime = app.runtime(id);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
    }
    let base = 6_000_000_000_i64;
    app.schedule_clock_fixed = true;
    app.schedule_now = base;

    let mut harness = harness(app);
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    // The command card follows the restart card at the bottom of Settings.
    scroll(&mut harness, egui::pos2(700.0, 500.0), -1_400.0);
    harness.run_steps(2);
    assert!(
        harness.query_by_label("Scheduled commands").is_some(),
        "Settings must show the scheduled command card"
    );

    harness.get_by_label("Add command").click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().cfg.schedules(id).commands.len(),
        1,
        "the Add button must persist one real task"
    );
    replace_text(&mut harness, "Scheduled command 1", "save-all");
    harness.run_steps(2);

    let configured = harness.state().cfg.schedules(id);
    assert_eq!(configured.commands[0].command, "save-all");
    let next = configured.commands[0]
        .next_run
        .expect("a Running tick must arm the command");
    assert_eq!(next, base + 3_600, "the default is every hour");
    assert!(
        sent.lock().unwrap_or_else(|e| e.into_inner()).is_empty(),
        "arming must not run the command early"
    );
    harness.state_mut().schedule_now = next;
    harness.run_steps(1);
    assert_eq!(
        String::from_utf8(sent.lock().unwrap_or_else(|e| e.into_inner()).clone()).unwrap(),
        "save-all\n",
        "the due command must reach the server's stdin exactly once"
    );
    let persisted = AppConfig::load().schedules(id);
    let task = persisted
        .commands
        .first()
        .expect("the task must survive a config reload");
    assert_eq!(
        task.last_run.as_ref().map(|run| run.outcome),
        Some(crafthost::schedule::RunOutcome::Success)
    );
    assert_eq!(
        task.next_run,
        Some(next + 3_600),
        "the executed task must re-arm a fresh future run"
    );

    // A stopped server must not run a due command. The missed run is cleared,
    // not caught up when the server returns.
    {
        let runtime = harness.state_mut().runtime(id);
        runtime.shared.lock().status = Status::Stopped;
        runtime.cache.status = Status::Stopped;
    }
    let before = sent.lock().unwrap_or_else(|e| e.into_inner()).clone();
    harness.state_mut().schedule_now = next + 3_600;
    harness.run_steps(1);
    assert_eq!(
        sent.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        before,
        "a stopped server must not receive the timed command"
    );
    assert_eq!(
        harness.state().cfg.schedules(id).commands[0].next_run,
        None,
        "the missed run must be dropped instead of caught up"
    );
}

#[test]
fn a_duplicate_config_runs_its_timed_command_on_the_folder_runtime() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("scheduled-duplicate");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![
            server_config("scheduled-dup-a", "Scheduled Dup A", &dir),
            server_config("scheduled-dup-b", "Scheduled Dup B", &dir),
        ],
    );
    let sent = Arc::new(Mutex::new(Vec::new()));
    {
        let runtime = app.runtime("scheduled-dup-a");
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
        drop(inner);
        runtime.cache.status = Status::Running;
    }
    let base = 6_200_000_000_i64;
    app.schedule_clock_fixed = true;
    app.schedule_now = base;
    let mut schedules = ServerSchedules::default();
    schedules.commands.push(crafthost::schedule::CommandTask {
        id: 1,
        command: "say duplicate".to_string(),
        mode: crafthost::schedule::CommandMode::EveryMinutes { minutes: 30 },
        next_run: None,
        last_run: None,
    });
    app.cfg
        .schedules
        .insert_loaded("scheduled-dup-b".to_string(), schedules);

    app.tick_schedules();
    let next = app.cfg.schedules("scheduled-dup-b").commands[0]
        .next_run
        .expect("the folder's running JVM must arm the duplicate config");
    assert_eq!(next, base + 30 * 60);
    app.schedule_now = next;
    app.tick_schedules();

    assert_eq!(
        String::from_utf8(sent.lock().unwrap_or_else(|e| e.into_inner()).clone()).unwrap(),
        "say duplicate\n",
        "the duplicate config must use the runtime that owns the folder"
    );
    let task = app
        .cfg
        .schedules("scheduled-dup-b")
        .commands
        .into_iter()
        .next()
        .unwrap();
    assert_eq!(
        task.last_run.as_ref().map(|run| run.outcome),
        Some(crafthost::schedule::RunOutcome::Success)
    );
}

#[test]
fn a_timed_command_with_failed_stdin_records_the_failed_outcome() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "scheduled-command-fail";
    let dir = server_dir(id);
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Scheduled Fail", &dir)]);
    {
        let runtime = app.runtime(id);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(FailingStdin));
        drop(inner);
        runtime.cache.status = Status::Running;
    }
    let base = 6_300_000_000_i64;
    app.schedule_clock_fixed = true;
    app.schedule_now = base;
    let mut schedules = ServerSchedules::default();
    schedules.commands.push(crafthost::schedule::CommandTask {
        id: 1,
        command: "save-all".to_string(),
        mode: crafthost::schedule::CommandMode::EveryMinutes { minutes: 60 },
        next_run: Some(base),
        last_run: None,
    });
    app.cfg.schedules.insert_loaded(id.to_string(), schedules);

    app.tick_schedules();
    let task = app.cfg.schedules(id).commands.into_iter().next().unwrap();
    let last = task.last_run.expect("a failed send must be recorded");
    assert_eq!(last.outcome, crafthost::schedule::RunOutcome::Failed);
    assert!(
        last.detail.contains("Not sent: save-all"),
        "the outcome must name the command that did not reach stdin: {}",
        last.detail
    );
    assert!(
        task.next_run.is_some_and(|next| next > base),
        "a failed send must not stop the scheduler from re-arming"
    );
}

/// Starts a real child that appends every stdin line to `marker` and stays
/// alive until the test kills it.
fn line_reading_child(marker: &Path) -> std::process::Child {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-Command",
                "while (($line = [Console]::In.ReadLine()) -ne $null) { Add-Content -Path $env:CRAFTHOST_COMMAND_MARKER -Value $line }",
            ])
            .env("CRAFTHOST_COMMAND_MARKER", marker)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()
            .expect("fake java process")
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("sh")
            .args([
                "-c",
                "while IFS= read -r line; do printf '%s\\n' \"$line\" >> \"$CRAFTHOST_COMMAND_MARKER\"; done",
            ])
            .env("CRAFTHOST_COMMAND_MARKER", marker)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("fake java process")
    }
}

/// Waits for a real runtime start to exit and for one of its output lines.
fn wait_for_real_output(runtime: &Runtime, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (stopped, seen) = {
            let inner = runtime.shared.lock();
            (
                inner.status == Status::Stopped,
                inner.logs.iter().any(|line| line.text.contains(needle)),
            )
        };
        if stopped && seen {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "a real start did not log {needle:?} and stop in time"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn console_sends_the_typed_command_to_a_real_child_stdin() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "console-child";
    let dir = server_dir(id);
    let marker = ui_root().join("console-child-marker.txt");
    let _ = fs::remove_file(&marker);
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Console Child", &dir)]);

    let mut child = line_reading_child(&marker);
    let stdin = child.stdin.take().expect("fake java stdin");
    {
        let runtime = app.runtime(id);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.child = Some(child);
        inner.stdin = Some(Box::new(stdin));
        drop(inner);
        runtime.cache.status = Status::Running;
    }

    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(
        harness
            .query_by_label("Online - commands go to the console")
            .is_some(),
        "a running console must say that commands are delivered"
    );
    assert!(!harness.get_by_label("Live console").is_disabled());
    assert!(!harness.get_by_label("Send").is_disabled());

    harness.get_by_label("Live console").type_text("say hello");
    harness.run_steps(2);
    assert_eq!(harness.state().console_input, "say hello");

    harness.get_by_label("Send").click();
    harness.run_steps(2);
    assert!(
        console_text(&harness, id).contains("> say hello"),
        "the sent command must be echoed into the scrollback:\n{}",
        console_text(&harness, id)
    );
    assert!(
        harness.state().console_input.is_empty(),
        "the input must clear after the command is sent"
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    while !marker.is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        marker.is_file(),
        "the real child process must receive the Send command"
    );

    // Enter must take the same path and write the exact text too.
    harness.get_by_label("Live console").type_text("list");
    harness.run_steps(2);
    harness.press_key(egui::Key::Enter);
    harness.run_steps(2);
    assert!(
        console_text(&harness, id).contains("> list"),
        "an Enter command must be echoed into the scrollback:\n{}",
        console_text(&harness, id)
    );
    assert!(harness.state().console_input.is_empty());

    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let count = fs::read_to_string(&marker)
            .unwrap_or_default()
            .lines()
            .count();
        if count >= 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let lines = fs::read_to_string(&marker).unwrap_or_default();
    assert_eq!(
        lines.lines().collect::<Vec<_>>(),
        vec!["say hello", "list"],
        "the real child must read the exact Send and Enter commands"
    );

    let runtime = harness.state_mut().runtime(id);
    let mut inner = runtime.shared.lock();
    inner.stdin = None;
    if let Some(mut child) = inner.child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    inner.status = Status::Stopped;
}

#[test]
fn a_stopped_console_disables_input_and_writes_nothing() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "console-stopped";
    let dir = server_dir(id);
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Stopped Console", &dir)]);
    let sent = Arc::new(Mutex::new(Vec::new()));
    {
        let runtime = app.runtime(id);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Stopped;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
        drop(inner);
        runtime.cache.status = Status::Stopped;
    }

    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(
        harness
            .query_by_label("Stopped - input disabled; start the server")
            .is_some(),
        "a stopped console must say why input is unavailable"
    );
    assert!(harness.get_by_label("Live console").is_disabled());
    assert!(harness.get_by_label("Send").is_disabled());

    // A real click on the disabled field must not focus it, so typed text goes
    // nowhere; a real click on Send must not submit.
    let input_at = label_center(&harness, "Live console");
    pointer_click(&mut harness, input_at, egui::PointerButton::Primary);
    harness
        .input_mut()
        .events
        .push(egui::Event::Text("save-all".to_string()));
    harness.run_steps(2);
    assert_eq!(harness.state().console_input, "");

    harness.state_mut().console_input = "save-all".to_string();
    let send_at = label_center(&harness, "Send");
    pointer_click(&mut harness, send_at, egui::PointerButton::Primary);
    harness.run_steps(2);
    assert!(
        sent.lock().unwrap_or_else(|e| e.into_inner()).is_empty(),
        "a stopped server must not receive console bytes"
    );
    assert_eq!(
        harness.state().console_input,
        "save-all",
        "a disabled Send must not clear the field"
    );
}

#[test]
fn a_starting_or_stopping_console_stays_disabled() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "console-transition";
    let dir = server_dir(id);
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Transition Console", &dir)]);
    let sent = Arc::new(Mutex::new(Vec::new()));
    {
        let runtime = app.runtime(id);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Starting;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
        drop(inner);
        runtime.cache.status = Status::Starting;
    }

    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(
        harness
            .query_by_label("Starting - input disabled until ready")
            .is_some(),
        "a starting console must say that input is not ready"
    );
    assert!(harness.get_by_label("Live console").is_disabled());
    assert!(harness.get_by_label("Send").is_disabled());

    let input_at = label_center(&harness, "Live console");
    pointer_click(&mut harness, input_at, egui::PointerButton::Primary);
    harness
        .input_mut()
        .events
        .push(egui::Event::Text("save-all".to_string()));
    harness.run_steps(2);
    assert_eq!(harness.state().console_input, "");

    {
        let runtime = harness.state_mut().runtime(id);
        runtime.shared.lock().status = Status::Stopping;
        runtime.shared.bump();
    }
    harness.run_steps(2);
    assert!(
        harness
            .query_by_label("Stopping - input disabled")
            .is_some(),
        "a stopping console must say that input is unavailable"
    );
    assert!(harness.get_by_label("Send").is_disabled());

    harness.state_mut().console_input = "save-all".to_string();
    let send_at = label_center(&harness, "Send");
    pointer_click(&mut harness, send_at, egui::PointerButton::Primary);
    harness.run_steps(2);
    assert!(
        sent.lock().unwrap_or_else(|e| e.into_inner()).is_empty(),
        "a dying server must not receive console bytes"
    );
}

#[test]
fn console_scrollback_survives_a_real_restart_and_stays_per_server() {
    let _guard = serial();
    let _scratch = scratch();

    let id_a = "console-history-a";
    let id_b = "console-history-b";
    let dir_a = server_dir(id_a);
    let dir_b = server_dir(id_b);
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![
            server_config(id_a, "History A", &dir_a),
            server_config(id_b, "History B", &dir_b),
        ],
    );
    app.selected = Some(id_a.to_string());
    app.tab = Tab::Console;

    let mut cfg = server_config(id_a, "History A", &dir_a);
    cfg.pro_mode = true;
    #[cfg(windows)]
    let program = "cmd.exe";
    #[cfg(not(windows))]
    let program = "sh";
    #[cfg(windows)]
    let (first, second) = ("/c echo first-run", "/c echo second-run");
    #[cfg(not(windows))]
    let (first, second) = ("-c 'echo first-run'", "-c 'echo second-run'");

    {
        let runtime = app.runtime(id_a);
        cfg.pro_launch_override = first.to_string();
        runtime
            .start(&cfg, program, None, 25565)
            .expect("the first real run starts");
        wait_for_real_output(runtime, "first-run");

        cfg.pro_launch_override = second.to_string();
        runtime
            .start(&cfg, program, None, 25565)
            .expect("the second real run starts");
        wait_for_real_output(runtime, "second-run");
    }
    {
        let runtime = app.runtime(id_b);
        runtime.shared.push(LogKind::Info, "B only line");
        runtime.shared.lock().status = Status::Running;
        runtime.shared.bump();
    }

    let mut harness = harness(app);
    harness.run_steps(2);
    let text = console_text(&harness, id_a);
    assert!(
        text.contains("first-run"),
        "the first run is missing:\n{text}"
    );
    assert!(
        text.contains("second-run"),
        "the second run is missing:\n{text}"
    );
    assert!(!text.contains("B only line"));
    assert!(
        harness.query_by_label("first-run").is_some(),
        "the first run must be rendered in the scrollback"
    );
    assert!(
        harness.query_by_label("second-run").is_some(),
        "the second run must be rendered in the scrollback"
    );

    // A real draft typed for A must not follow the user to B.
    {
        let runtime = harness.state_mut().runtime(id_a);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(FailingStdin));
        drop(inner);
        runtime.shared.bump();
    }
    harness.run_steps(2);
    harness
        .get_by_label("Live console")
        .type_text("draft for A");
    harness.run_steps(2);
    assert_eq!(harness.state().console_input, "draft for A");

    let at = label_center(&harness, "History B");
    pointer_click(&mut harness, at, egui::PointerButton::Primary);
    harness.run_steps(2);
    assert_eq!(harness.state().selected.as_deref(), Some(id_b));
    assert!(
        harness.state().console_input.is_empty(),
        "server A's draft must not follow the switch to B"
    );
    assert!(
        harness.query_by_label("B only line").is_some(),
        "server B's own line must render"
    );
    assert!(
        harness.query_by_label("first-run").is_none(),
        "server B showed server A's rendered scrollback"
    );

    let at = label_center(&harness, "History A");
    pointer_click(&mut harness, at, egui::PointerButton::Primary);
    harness.run_steps(2);
    let text = console_text(&harness, id_a);
    assert!(text.contains("first-run"), "the old run was lost on return");
    assert!(text.contains("second-run"));
    assert!(!text.contains("B only line"));
    assert!(harness.query_by_label("first-run").is_some());
    assert!(harness.query_by_label("B only line").is_none());
}

#[test]
fn a_duplicate_config_console_uses_the_runtime_that_owns_the_folder() {
    let _guard = serial();
    let _scratch = scratch();

    let id_owner = "console-owner";
    let id_alias = "console-alias";
    let dir = server_dir(id_owner);
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![
            server_config(id_owner, "Console Owner", &dir),
            server_config(id_alias, "Console Alias", &dir),
        ],
    );
    let sent = Arc::new(Mutex::new(Vec::new()));
    {
        let runtime = app.runtime(id_owner);
        {
            let mut inner = runtime.shared.lock();
            inner.status = Status::Running;
            inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
        }
        runtime.shared.push(LogKind::Info, "owner console line");
        runtime.shared.bump();
        runtime.cache.status = Status::Running;
    }
    app.selected = Some(id_alias.to_string());
    app.tab = Tab::Console;

    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(
        harness
            .query_by_label("Online - commands go to the console")
            .is_some(),
        "the duplicate config must show the live owner's state"
    );
    assert!(harness.query_by_label("owner console line").is_some());
    assert!(!harness.get_by_label("Send").is_disabled());

    harness.get_by_label("Live console").type_text("list");
    harness.run_steps(2);
    harness.get_by_label("Send").click();
    harness.run_steps(2);
    assert_eq!(
        String::from_utf8(sent.lock().unwrap_or_else(|e| e.into_inner()).clone()).unwrap(),
        "list\n",
        "the duplicate's console must write to the live owner's stdin"
    );
    assert!(console_text(&harness, id_owner).contains("> list"));
}

#[test]
fn console_controls_fit_the_minimum_window() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "console-min";
    let dir = server_dir(id);
    let ctx = egui::Context::default();
    let app = make_app(&ctx, vec![server_config(id, "Console Min", &dir)]);
    let mut harness = harness_sized(app, egui::vec2(1020.0, 640.0));
    harness.run_steps(2);

    let window = (theme::SIDEBAR_WIDTH, 0.0, 1020.0, 640.0);
    assert_inside(
        "console min",
        "command input",
        bounds(&harness, "Live console"),
        window,
    );
    assert_inside(
        "console min",
        "send button",
        bounds(&harness, "Send"),
        window,
    );
    assert_inside(
        "console min",
        "quick commands",
        bounds(&harness, "Quick:"),
        window,
    );
    assert!(
        bounds(&harness, "Quick:").3 < 640.0 - 4.0,
        "the quick-command row must not be clipped at the minimum height"
    );
}

#[test]
fn a_timed_command_reaches_a_real_child_process_stdin() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "scheduled-command-child";
    let dir = server_dir(id);
    let marker = ui_root().join("scheduled-command-marker.txt");
    let _ = fs::remove_file(&marker);
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Scheduled Child", &dir)]);

    let mut child = line_reading_child(&marker);
    let stdin = child.stdin.take().expect("fake java stdin");
    {
        let runtime = app.runtime(id);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.child = Some(child);
        inner.stdin = Some(Box::new(stdin));
        drop(inner);
        runtime.cache.status = Status::Running;
    }
    let base = 6_400_000_000_i64;
    app.schedule_clock_fixed = true;
    app.schedule_now = base;
    let mut schedules = ServerSchedules::default();
    schedules.commands.push(crafthost::schedule::CommandTask {
        id: 1,
        command: "save-all".to_string(),
        mode: crafthost::schedule::CommandMode::EveryMinutes { minutes: 60 },
        next_run: None,
        last_run: None,
    });
    app.cfg.schedules.insert_loaded(id.to_string(), schedules);

    app.tick_schedules();
    let next = app.cfg.schedules(id).commands[0]
        .next_run
        .expect("a Running tick arms the command");
    app.schedule_now = next;
    app.tick_schedules();

    let deadline = Instant::now() + Duration::from_secs(10);
    while !marker.is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        marker.is_file(),
        "the real child process must receive the scheduled command"
    );
    // PowerShell holds the marker while Add-Content writes it. Reading during
    // that moment is a sharing violation on Windows, so retry until the full
    // line is visible instead of failing a real child-process delivery.
    let mut seen = String::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(text) = fs::read_to_string(&marker) {
            seen = text;
            if seen.trim() == "save-all" {
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "the real child process wrote {seen:?}, not save-all"
        );
        std::thread::sleep(Duration::from_millis(25));
    }

    let runtime = app.runtime(id);
    let mut inner = runtime.shared.lock();
    inner.stdin = None;
    if let Some(mut child) = inner.child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    inner.status = Status::Stopped;
}

#[test]
fn scheduled_restart_warns_then_stops_and_persists() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("scheduled-restart");
    let id = "scheduled-restart";
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Scheduled Restart", &dir)]);
    let sent = Arc::new(Mutex::new(Vec::new()));
    {
        let runtime = app.runtime(id);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
    }

    // A far-future clock keeps the persisted timestamp meaningful even if the
    // test harness is later reconstructed through App::with_config.
    let base = 4_000_000_000_i64;
    app.schedule_clock_fixed = true;
    app.schedule_now = base;

    let mut harness = harness(app);
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    assert!(
        harness.query_by_label("Scheduled restart").is_some(),
        "Settings must show the restart schedule card"
    );
    assert!(
        harness
            .query_by_role_and_label(egui::accesskit::Role::ComboBox, "Restart schedule")
            .is_some(),
        "the restart schedule control must be visible"
    );
    // The schedule card is below the runtime/properties columns; scroll it into
    // view before driving its real widgets.
    scroll(&mut harness, egui::pos2(700.0, 500.0), -700.0);
    harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Restart schedule")
        .click();
    harness.run_steps(2);
    harness.get_by_label("Every N hours").click();
    harness.run_steps(2);
    harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Warn players at")
        .click();
    harness.run_steps(2);
    harness.get_by_label("10 seconds").click();
    harness.run_steps(2);
    // Close the preset popup so the snapshot shows the card, not the menu.
    harness.press_key(egui::Key::Escape);
    harness.run_steps(2);

    let configured = harness.state().cfg.schedules(id).restart;
    assert_eq!(configured.mode, RestartMode::EveryHours { hours: 12 });
    assert_eq!(configured.warn_seconds, vec![10]);
    snapshot(&mut harness, "25-restart-schedule");

    let next = configured
        .next_run
        .expect("Running should arm the restart schedule");
    assert_eq!(next, base + 12 * 3600);
    assert_eq!(
        AppConfig::load().schedules(id).restart.next_run,
        Some(next),
        "the next restart must be persisted after arming"
    );

    // The configured lead time is a real `say` command, not a toast.
    harness.state_mut().schedule_now = next - 10;
    harness.run_steps(1);
    assert_eq!(
        String::from_utf8(sent.lock().unwrap_or_else(|e| e.into_inner()).clone()).unwrap(),
        "say Server restarting in 10 seconds\n"
    );

    harness.state_mut().schedule_now = next;
    harness.run_steps(1);
    let commands =
        String::from_utf8(sent.lock().unwrap_or_else(|e| e.into_inner()).clone()).unwrap();
    assert!(
        commands.ends_with("stop\n"),
        "the due restart must write the real graceful stop command: {commands:?}"
    );
    assert!(
        harness
            .state()
            .server_ui
            .get(id)
            .and_then(|state| state.restart_at)
            .is_some(),
        "the scheduled stop must enter the same relaunch path as Restart"
    );
    let persisted = AppConfig::load().schedules(id).restart;
    let persisted_last = persisted
        .last_run
        .as_ref()
        .expect("the executed restart must persist a resolved outcome");
    assert_eq!(
        persisted_last.outcome,
        crafthost::schedule::RunOutcome::Success,
        "the completed stop action must not remain stuck at Requested"
    );
    assert!(persisted_last.detail.contains("Relaunch not observed"));
    assert_eq!(persisted.mode, RestartMode::EveryHours { hours: 12 });
    assert_eq!(persisted.warn_seconds, vec![10]);
    let fresh_next = persisted
        .next_run
        .expect("completion must leave a fresh future timer");
    assert!(fresh_next > next);

    // The stopped card still reveals the persisted next time and explains that
    // it will fire once the server is Running again.
    harness.run_steps(2);
    snapshot(&mut harness, "26-restart-schedule-stopped");

    // Reconstructing the app from disk proves the schedule was not only stored
    // in an in-memory UI field. A stopped tick before the due time must keep the
    // still-future timer rather than erasing it.
    let restored = AppConfig::load();
    let mut reloaded = App::with_config(&egui::Context::default(), restored);
    reloaded.schedule_clock_fixed = true;
    reloaded.schedule_now = next;
    reloaded.tick(&egui::Context::default());
    let reloaded_restart = reloaded.cfg.schedules(id).restart;
    assert_eq!(reloaded_restart.mode, RestartMode::EveryHours { hours: 12 });
    assert_eq!(
        reloaded_restart.next_run,
        Some(fresh_next),
        "a future persisted next-run must survive an app restart and a stopped tick"
    );
    assert_eq!(
        reloaded_restart.last_run.as_ref().map(|run| run.outcome),
        Some(crafthost::schedule::RunOutcome::Success)
    );
}

#[test]
fn off_restart_schedule_still_shows_last_resolved_outcome() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("off-restart-outcome");
    let id = "off-restart-outcome";
    let mut app = make_app(
        &egui::Context::default(),
        vec![server_config(id, "Off Restart Outcome", &dir)],
    );
    let mut schedules = ServerSchedules::default();
    schedules.restart.mode = RestartMode::Off;
    schedules.restart.last_run = Some(crafthost::schedule::LastRun {
        at: 123,
        outcome: crafthost::schedule::RunOutcome::Success,
        detail: "Relaunch not observed".to_string(),
    });
    app.cfg.schedules.insert_loaded(id.to_string(), schedules);

    let mut harness = harness(app);
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    scroll(&mut harness, egui::pos2(700.0, 500.0), -700.0);
    let expected = format!(
        "Last restart: {} - Stop accepted - Relaunch not observed",
        crafthost::schedule::format_time(123)
    );
    assert!(
        harness.query_by_label(&expected).is_some(),
        "turning the schedule Off must not hide the last resolved outcome"
    );
}

#[test]
fn scheduled_restart_records_failed_outcome_when_stop_cannot_be_sent() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("failed-scheduled-restart");
    let id = "failed-scheduled-restart";
    let mut app = make_app(
        &egui::Context::default(),
        vec![server_config(id, "Failed Scheduled Restart", &dir)],
    );
    {
        let runtime = app.runtime(id);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(FailingStdin));
    }
    let base = 5_000_000_000_i64;
    app.schedule_clock_fixed = true;
    app.schedule_now = base;
    let mut schedules = ServerSchedules::default();
    schedules.restart.mode = RestartMode::EveryHours { hours: 1 };
    schedules.restart.warn_seconds.clear();
    app.set_schedules(id, schedules);

    let mut harness = harness(app);
    harness.run_steps(1);
    let next = harness
        .state()
        .cfg
        .schedules(id)
        .restart
        .next_run
        .expect("the Running tick must arm the restart");
    assert_eq!(next, base + 3_600);

    harness.state_mut().schedule_now = next;
    harness.run_steps(1);

    let persisted = AppConfig::load().schedules(id).restart;
    let last = persisted
        .last_run
        .as_ref()
        .expect("a failed restart action must persist its outcome");
    assert_eq!(last.outcome, crafthost::schedule::RunOutcome::Failed);
    assert!(
        last.detail.contains("could not send stop"),
        "the persisted detail must name the delivery failure: {}",
        last.detail
    );
    assert!(
        persisted.next_run.is_some_and(|fresh| fresh > next),
        "a failed action must not stop the scheduler from re-arming"
    );
    assert_eq!(
        harness.state().status_of(id),
        Status::Running,
        "a failed stop must leave the server Running so it can be retried"
    );
    assert!(
        harness
            .state()
            .server_ui
            .get(id)
            .and_then(|state| state.restart_at)
            .is_none(),
        "a failed stop must not arm a relaunch"
    );
}

#[test]
fn automatic_backup_skipped_by_another_job_records_an_aborted_outcome() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("skipped-auto-backup");
    let id = "skipped-auto-backup";
    let mut app = make_app(
        &egui::Context::default(),
        vec![server_config(id, "Skipped Auto Backup", &dir)],
    );
    {
        let runtime = app.runtime(id);
        runtime.shared.lock().status = Status::Running;
        runtime.cache.status = Status::Running;
    }
    let base = 6_000_000_000_i64;
    app.schedule_clock_fixed = true;
    app.schedule_now = base;
    let mut schedules = ServerSchedules::default();
    schedules.backup.interval_minutes = 15;
    app.set_schedules(id, schedules);
    app.jobs.push(running_job(
        Some(id),
        Some(&dir),
        JobKind::ServerDownload {
            server_id: id.to_string(),
            version: "1.21.4".to_string(),
            software: "Vanilla".to_string(),
            initial: false,
            cancel: None,
            created_dir: false,
            geyser_port: None,
        },
    ));

    let mut harness = harness(app);
    harness.run_steps(1);
    let next = harness
        .state()
        .cfg
        .schedules(id)
        .backup
        .next_run
        .expect("the Running tick must arm the backup");
    assert_eq!(next, base + 15 * 60);

    harness.state_mut().schedule_now = next;
    harness.run_steps(1);

    let persisted = AppConfig::load().schedules(id).backup;
    let last = persisted
        .last_run
        .as_ref()
        .expect("a skipped automatic backup must record its outcome");
    assert_eq!(last.outcome, crafthost::schedule::RunOutcome::Aborted);
    assert!(
        last.detail.contains("Automatic backup skipped"),
        "the outcome must say the run was skipped: {}",
        last.detail
    );
    assert!(
        persisted.next_run.is_some_and(|fresh| fresh > next),
        "a skipped run still advances the schedule"
    );
}

#[test]
fn restart_reports_aborted_when_the_runtime_stopped_after_the_frame_cache() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("aborted-scheduled-restart");
    let id = "aborted-scheduled-restart";
    let mut app = make_app(
        &egui::Context::default(),
        vec![server_config(id, "Aborted Scheduled Restart", &dir)],
    );
    {
        let runtime = app.runtime(id);
        // The frame cache still says Running, but the authoritative runtime has
        // already stopped. This is the race the typed stop disposition covers.
        runtime.cache.status = Status::Running;
    }
    let result = app.restart_server(id);
    assert_eq!(
        result,
        crafthost::schedule::RestartResult::AbortedNotRunning
    );
    assert!(
        app.server_ui
            .get(id)
            .and_then(|state| state.restart_at)
            .is_none(),
        "an aborted restart must not schedule a relaunch"
    );
    assert!(
        app.toasts.is_empty(),
        "the stopped check must not produce a success toast"
    );
}

#[test]
fn scheduled_restart_action_persists_aborted_when_running_disappears_after_status_snapshot() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("aborted-schedule-action");
    let id = "aborted-schedule-action";
    let mut app = make_app(
        &egui::Context::default(),
        vec![server_config(id, "Aborted Schedule Action", &dir)],
    );
    let base = 7_000_000_000_i64;
    app.schedule_clock_fixed = true;
    app.schedule_now = base;
    {
        let runtime = app.runtime(id);
        // The status snapshot used by the scheduler still says Running, while
        // the authoritative runtime has already moved to Stopping. The
        // scheduled action must abort and persist that fact, not claim a
        // successful stop merely because Stopping is still "active".
        runtime.cache.status = Status::Running;
        runtime.shared.lock().status = Status::Stopping;
    }
    let mut schedules = ServerSchedules::default();
    schedules.restart.mode = RestartMode::EveryHours { hours: 1 };
    schedules.restart.warn_seconds.clear();
    schedules.restart.next_run = Some(base);
    app.cfg.schedules.insert_loaded(id.to_string(), schedules);

    app.tick_schedules();

    let persisted = AppConfig::load().schedules(id).restart;
    let last = persisted
        .last_run
        .as_ref()
        .expect("the aborted schedule action must persist an outcome");
    assert_eq!(last.outcome, crafthost::schedule::RunOutcome::Aborted);
    assert_eq!(last.detail, "Restart aborted: server was not Running");
    assert_eq!(persisted.next_run, Some(base + 3_600));
    assert!(
        app.server_ui
            .get(id)
            .and_then(|state| state.restart_at)
            .is_none(),
        "an aborted scheduled restart must not arm a relaunch"
    );
    assert!(
        app.toasts.is_empty(),
        "an aborted scheduled restart must not show a success toast"
    );
}

#[test]
fn stale_schedules_are_not_caught_up_on_restart() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("stale-schedules");
    let mut config = AppConfig {
        servers: vec![server_config("stale-schedules", "Stale Schedules", &dir)],
        ..Default::default()
    };
    let mut schedules = ServerSchedules::default();
    schedules.backup.interval_minutes = 15;
    schedules.backup.next_run = Some(1);
    schedules.backup.last_run = Some(crafthost::schedule::LastRun {
        at: 0,
        outcome: crafthost::schedule::RunOutcome::Success,
        detail: "before restart".to_string(),
    });
    schedules.restart.mode = RestartMode::EveryHours { hours: 1 };
    schedules.restart.next_run = Some(2);
    schedules.restart.last_run = Some(crafthost::schedule::LastRun {
        at: 0,
        outcome: crafthost::schedule::RunOutcome::Requested,
        detail: "Restart requested (Every hour)".to_string(),
    });
    config
        .schedules
        .insert_loaded("stale-schedules".to_string(), schedules);

    let app = App::with_config(&egui::Context::default(), config);
    let restored = app.cfg.schedules("stale-schedules");
    assert_eq!(
        restored.backup.next_run, None,
        "a due backup from before the app restart must not run as a catch-up"
    );
    assert_eq!(
        restored.restart.next_run, None,
        "a due restart from before the app restart must not run as a catch-up"
    );
    assert_eq!(
        restored.backup.last_run.as_ref().map(|run| run.outcome),
        Some(crafthost::schedule::RunOutcome::Success),
        "clearing a stale timer must preserve the historical outcome"
    );
    assert_eq!(
        restored.restart.last_run.as_ref().map(|run| run.outcome),
        Some(crafthost::schedule::RunOutcome::Unknown),
        "a legacy Requested record must be resolved during load normalization"
    );
    let on_disk = AppConfig::load().schedules("stale-schedules");
    assert_eq!(
        on_disk.restart.last_run.as_ref().map(|run| run.outcome),
        Some(crafthost::schedule::RunOutcome::Unknown),
        "the resolved legacy outcome must be normalized on disk"
    );
    assert_eq!(
        on_disk.backup.next_run, None,
        "the expired timer must be normalized on disk, not only in memory"
    );
    assert_eq!(on_disk.restart.next_run, None);
}

#[test]
fn stopped_lifecycle_controls_are_safe() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("stopped");
    let app = make_app(
        &egui::Context::default(),
        vec![server_config("stopped", "Stopped Server", &dir)],
    );
    let mut harness = harness(app);

    // A stopped server offers Start only: there is no Kill/Restart to mis-click.
    assert!(harness.query_by_label("Start server").is_some());
    assert!(
        harness.query_by_label("Kill").is_none() && harness.query_by_label("Restart").is_none(),
        "lifecycle stop controls must not be shown while stopped"
    );

    // The actions themselves are safe no-ops and keep the panel stopped.
    harness.state_mut().kill_server("stopped");
    harness.run_steps(2);
    assert_eq!(harness.state().status_of("stopped"), Status::Stopped);
    assert!(harness
        .state()
        .runtimes
        .get("stopped")
        .map(|runtime| runtime.pid().is_none())
        .unwrap_or(true));
    assert!(harness.query_by_label("Start server").is_some());
    assert!(harness.query_by_label("Kill").is_none());

    harness.state_mut().restart_server("stopped");
    harness.run_steps(3);
    assert_eq!(
        harness.state().status_of("stopped"),
        Status::Stopped,
        "restarting a stopped server must not fake a running state"
    );
    assert!(
        harness.state().jobs.is_empty(),
        "restarting a stopped server must not start a background job"
    );
    assert!(
        harness.state().toasts.is_empty(),
        "Restart on a stopped server must not attempt a launch"
    );
    assert!(harness
        .state()
        .runtimes
        .get("stopped")
        .map(|runtime| runtime.pid().is_none())
        .unwrap_or(true));
    assert!(harness.query_by_label("Start server").is_some());

    // An explicit Stop cancels a pending relaunch instead of letting it fire.
    harness
        .state_mut()
        .server_ui
        .entry("stopped".to_string())
        .or_default()
        .restart_at = Some(0.0);
    harness.state_mut().stop_server("stopped");
    assert!(
        harness
            .state()
            .server_ui
            .get("stopped")
            .unwrap()
            .restart_at
            .is_none(),
        "Stop should cancel a pending start"
    );
    harness.run_steps(2);
    assert_eq!(harness.state().status_of("stopped"), Status::Stopped);
    assert!(harness.state().toasts.is_empty());
}

#[test]
fn crashed_server_schedules_and_attempts_auto_restart() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("auto");
    let mut cfg = server_config("auto", "Auto Restart Server", &dir);
    cfg.auto_restart = true;
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);

    // The JVM is gone and the app saw an unexpected exit.
    {
        let runtime = app.runtime("auto");
        let mut inner = runtime.shared.lock();
        inner.status = Status::Stopped;
        inner.crashed = true;
        inner.user_stopped = false;
        inner.exit_note = Some("boom".to_string());
    }
    {
        let runtime = app.runtimes.get_mut("auto").unwrap();
        runtime.cache.crashed = true;
    }

    let mut harness = harness(app);
    harness.run_steps(3);

    let scheduled = harness
        .state()
        .server_ui
        .get("auto")
        .and_then(|state| state.restart_at);
    assert!(
        scheduled.is_some(),
        "a crash with auto-restart must schedule a relaunch"
    );
    assert!(
        harness
            .state()
            .server_ui
            .get("auto")
            .unwrap()
            .auto_restarted
    );

    // Pretend the delay elapsed: the relaunch must be attempted. There is no
    // Java runtime in the harness, so it surfaces as a toast, not a process.
    harness
        .state_mut()
        .server_ui
        .get_mut("auto")
        .unwrap()
        .restart_at = Some(0.0);
    harness.run_steps(3);
    let state = harness.state();
    assert!(state.server_ui.get("auto").unwrap().restart_at.is_none());
    assert!(
        state.toasts.iter().any(|toast| toast.text.contains("Java")),
        "the due auto-restart should attempt a launch"
    );
    assert_eq!(state.status_of("auto"), Status::Stopped);
    assert!(state.jobs.is_empty());
}

#[test]
fn kill_after_crash_does_not_relaunch() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("crash-kill");
    let mut cfg = server_config("crash-kill", "Crash Kill Server", &dir);
    cfg.auto_restart = true;
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    {
        let runtime = app.runtime("crash-kill");
        let mut inner = runtime.shared.lock();
        inner.status = Status::Stopped;
        inner.crashed = true;
        inner.user_stopped = false;
        inner.exit_note = Some("boom".to_string());
    }
    {
        let runtime = app.runtimes.get_mut("crash-kill").unwrap();
        runtime.cache.crashed = true;
    }

    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(
        harness
            .state()
            .server_ui
            .get("crash-kill")
            .and_then(|state| state.restart_at)
            .is_some(),
        "the crash should have scheduled a relaunch"
    );

    harness.state_mut().kill_server("crash-kill");
    assert!(harness
        .state()
        .server_ui
        .get("crash-kill")
        .unwrap()
        .restart_at
        .is_none());
    harness.run_steps(10);
    assert!(
        harness.state().toasts.is_empty(),
        "Kill must cancel the pending automatic relaunch"
    );
    assert_eq!(harness.state().status_of("crash-kill"), Status::Stopped);
    assert!(harness.state().jobs.is_empty());
}

#[test]
fn disabling_auto_restart_cancels_pending_relaunch() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("crash-off");
    let mut cfg = server_config("crash-off", "Crash Off Server", &dir);
    cfg.auto_restart = true;
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    {
        let runtime = app.runtime("crash-off");
        let mut inner = runtime.shared.lock();
        inner.status = Status::Stopped;
        inner.crashed = true;
        inner.user_stopped = false;
        inner.exit_note = Some("boom".to_string());
    }
    {
        let runtime = app.runtimes.get_mut("crash-off").unwrap();
        runtime.cache.crashed = true;
    }

    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(harness
        .state()
        .server_ui
        .get("crash-off")
        .and_then(|state| state.restart_at)
        .is_some());

    // The user unchecks "Restart automatically after a crash" while the timer
    // runs. The toggle is an unsaved settings draft at this point.
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    harness
        .get_by_label("Restart automatically after a crash")
        .click();
    harness.run_steps(2);
    assert!(
        !harness
            .state()
            .server_ui
            .get("crash-off")
            .and_then(|state| state.draft.as_ref())
            .map(|draft| draft.auto_restart)
            .unwrap_or(true),
        "the settings checkbox should hold the unsaved change"
    );
    harness
        .state_mut()
        .server_ui
        .get_mut("crash-off")
        .unwrap()
        .restart_at = Some(0.0);
    harness.run_steps(3);

    assert!(harness
        .state()
        .server_ui
        .get("crash-off")
        .unwrap()
        .restart_at
        .is_none());
    assert!(
        harness.state().toasts.is_empty(),
        "turning automatic restarts off must cancel the plan, not launch"
    );
    assert_eq!(harness.state().status_of("crash-off"), Status::Stopped);
}

#[test]
fn stopped_schedules_do_not_wake_the_app_forever() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("stopped-schedule-wake");
    let ctx = settled_ctx();
    let mut config = AppConfig {
        servers: vec![server_config(
            "stopped-schedule-wake",
            "Stopped Schedule",
            &dir,
        )],
        ..Default::default()
    };
    let mut schedules = ServerSchedules::default();
    schedules.restart.mode = RestartMode::EveryHours { hours: 1 };
    schedules.restart.next_run = Some(crafthost::schedule::unix_now() + 3600);
    config
        .schedules
        .insert_loaded("stopped-schedule-wake".to_string(), schedules);
    let mut app = App::with_config(&ctx, config);
    app.tick(&ctx);
    assert!(
        !ctx.has_requested_repaint(),
        "a future schedule on a stopped server must not poll at 600 ms forever"
    );
}

#[test]
fn pending_restart_requests_repaint() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("wake");
    let ctx = settled_ctx();
    let mut app = make_app(&ctx, vec![server_config("wake", "Wake Server", &dir)]);
    app.server_ui
        .entry("wake".to_string())
        .or_default()
        .restart_at = Some(60.0);

    app.tick(&ctx);
    assert!(
        ctx.has_requested_repaint(),
        "a pending timed restart must wake an idle app"
    );
}

#[test]
fn toasts_and_settled_crashes_do_not_wake_forever() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("wake-state");
    let ctx = settled_ctx();
    let mut app = make_app(&ctx, vec![server_config("wake-state", "Wake State", &dir)]);
    app.toast("Saved.", false);
    assert!(
        ctx.has_requested_repaint(),
        "a new toast must request the frame that will show it"
    );
    // Consume that frame; the toast should then keep the app waking until it
    // expires, even when the user is not touching the window.
    for _ in 0..2 {
        let _ = ctx.run(egui::RawInput::default(), |_| {});
    }
    app.tick(&ctx);
    assert!(
        ctx.has_requested_repaint(),
        "a visible toast must keep the app awake while it expires"
    );

    // A crash with automatic restarts off is fully reflected in the cache: no
    // timer is pending, so the app must go back to sleep.
    let ctx = settled_ctx();
    let mut app = make_app(&ctx, vec![server_config("wake-state", "Wake State", &dir)]);
    {
        let runtime = app.runtime("wake-state");
        let mut inner = runtime.shared.lock();
        inner.status = Status::Stopped;
        inner.crashed = true;
        inner.exit_note = Some("boom".to_string());
    }
    {
        let runtime = app.runtimes.get_mut("wake-state").unwrap();
        runtime.cache.crashed = true;
    }
    app.tick(&ctx);
    assert!(
        !ctx.has_requested_repaint(),
        "a crashed server with no planned relaunch must not keep waking the app"
    );
}

#[test]
fn restart_commits_draft_and_header_shows_launched_settings() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("lifecycle");
    let stored = server_config("lifecycle", "Lifecycle Server", &dir);
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![stored.clone()]);

    // A process is online, launched with the stored settings (1.21.4, 2048 MB,
    // port 25565).
    {
        let mut launched = stored.clone();
        launched.memory_min_mb = 1024;
        launched.memory_max_mb = 2048;
        let runtime = app.runtime("lifecycle");
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.started_at = Some(Instant::now() - Duration::from_secs(10));
        inner.started_with = Some(launched);
    }
    // The user then changed version, heap and port without saving: a draft.
    let mut draft = stored.clone();
    draft.memory_min_mb = 2048;
    draft.memory_max_mb = 6144;
    draft.version = "9.9.9".to_string();
    draft.jar = "draft-only.jar".to_string();
    {
        let state = app.server_ui.entry("lifecycle".to_string()).or_default();
        state.draft = Some(draft);
        state.port = 25599;
        state.started_port = Some(25565);
    }

    let mut harness = harness(app);

    // Every header field describes the launched process, never the draft.
    assert!(
        harness.query_by_label("2048 MB").is_some(),
        "the header should show the heap the process was started with"
    );
    assert!(
        harness.query_by_label("6144 MB").is_none(),
        "an unsaved draft must not masquerade as running memory"
    );
    assert!(harness.query_by_label("MC 1.21.4").is_some());
    assert!(
        harness.query_by_label("MC 9.9.9").is_none(),
        "an unsaved version draft must not masquerade as the running version"
    );
    assert!(harness.query_by_label("port 25565").is_some());
    assert!(
        harness.query_by_label("port 25599").is_none(),
        "an unsaved port draft must not masquerade as the running port"
    );
    assert!(harness.query_by_label("ready").is_some());
    assert!(
        harness.query_by_label("missing").is_none(),
        "the running header must report the launched jar, not a draft jar name"
    );

    // Restart commits the pending draft before relaunching.
    harness.get_by_label("Restart").click();
    harness.run_steps(2);
    let saved = AppConfig::load()
        .find("lifecycle")
        .cloned()
        .expect("saved config");
    assert_eq!(
        saved.memory_max_mb, 6144,
        "Restart should commit pending settings edits before launching"
    );
    assert_eq!(
        harness.state().status_of("lifecycle"),
        Status::Stopped,
        "without a Java runtime the relaunch must fail cleanly"
    );
    assert!(harness.query_by_label("Start server").is_some());
    assert!(harness.query_by_label("Kill").is_none());

    // Once the restart timer elapses the start attempt fails (no Java) and the
    // panel ends stopped, with the committed heap shown.
    harness.run_steps(220);
    assert_eq!(harness.state().status_of("lifecycle"), Status::Stopped);
    assert!(harness.state().jobs.is_empty());
    assert!(harness.query_by_label("6144 MB").is_some());
}

fn write_plugin_jar(path: &Path) {
    let file = fs::File::create(path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    writer
        .start_file("plugin.yml", zip::write::SimpleFileOptions::default())
        .unwrap();
    writer.write_all(b"name: Multiverse-Core").unwrap();
    writer.finish().unwrap();
}

/// Serves one Mojang-style metadata document and one small jar over loopback.
/// The migration UI test uses it to run the complete download/swap path without
/// touching the network or a real Minecraft distribution.
fn tiny_migration_server() -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let jar_url = format!("http://{address}/server.jar");
    let metadata = format!("{{\"downloads\":{{\"server\":{{\"url\":\"{jar_url}\"}}}}}}");
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        writer
            .start_file(
                "META-INF/MANIFEST.MF",
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        writer.write_all(&vec![b'x'; 4096]).unwrap();
        writer.finish().unwrap();
    }
    let jar = cursor.into_inner();
    let handle = std::thread::spawn(move || {
        for stream in listener.incoming().take(2) {
            let mut stream = stream.unwrap();
            let mut request = [0u8; 4096];
            let read = stream.read(&mut request).unwrap_or(0);
            let request = String::from_utf8_lossy(&request[..read]);
            let (content_type, body) = if request.starts_with("GET /meta ") {
                ("application/json", metadata.as_bytes())
            } else {
                ("application/java-archive", jar.as_slice())
            };
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(body).unwrap();
        }
    });
    (format!("http://{address}/meta"), handle)
}

/// Serves a minimal Paper v3 builds response plus a valid server jar, so the
/// Paper direct-create branch runs without touching fill.papermc.io.
fn tiny_paper_server() -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let jar_url = format!("http://{address}/paper.jar");
    let builds = serde_json::json!([{
        "channel": "STABLE",
        "downloads": {
            "server:default": {
                "url": jar_url,
                "checksums": { "sha256": "" }
            }
        }
    }])
    .to_string();
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        writer
            .start_file(
                "META-INF/MANIFEST.MF",
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        writer.write_all(&vec![b'x'; 4096]).unwrap();
        writer.finish().unwrap();
    }
    let jar = cursor.into_inner();
    let handle = std::thread::spawn(move || {
        for stream in listener.incoming().take(2) {
            let mut stream = stream.unwrap();
            let mut request = [0u8; 4096];
            let read = stream.read(&mut request).unwrap_or(0);
            let request = String::from_utf8_lossy(&request[..read]);
            let (content_type, body) = if request.contains("/builds ") {
                ("application/json", builds.as_bytes().to_vec())
            } else {
                ("application/java-archive", jar.clone())
            };
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(&body).unwrap();
        }
    });
    (format!("http://{address}/v3"), handle)
}

/// Serves metadata whose jar URL always answers 500, so the download failure
/// path can be exercised without the network.
fn failing_jar_server() -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let metadata =
        format!("{{\"downloads\":{{\"server\":{{\"url\":\"http://{address}/broken\"}}}}}}");
    let handle = std::thread::spawn(move || {
        for stream in listener.incoming().take(2) {
            let mut stream = stream.unwrap();
            let mut request = [0u8; 4096];
            let read = stream.read(&mut request).unwrap_or(0);
            let request = String::from_utf8_lossy(&request[..read]);
            if request.starts_with("GET /meta ") {
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    metadata.len(),
                    metadata
                )
                .unwrap();
            } else {
                let body = b"blocked by the test server";
                write!(
                    stream,
                    "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(body).unwrap();
            }
        }
    });
    (format!("http://{address}/meta"), handle)
}

/// Like `tiny_migration_server`, but the jar response waits a moment so the
/// New Server dialog's live step can be observed while creation is running.
fn slow_migration_server() -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let jar_url = format!("http://{address}/server.jar");
    let metadata = format!("{{\"downloads\":{{\"server\":{{\"url\":\"{jar_url}\"}}}}}}");
    let handle = std::thread::spawn(move || {
        for stream in listener.incoming().take(2) {
            let mut stream = stream.unwrap();
            let mut request = [0u8; 4096];
            let read = stream.read(&mut request).unwrap_or(0);
            let request = String::from_utf8_lossy(&request[..read]);
            let (content_type, body) = if request.starts_with("GET /meta ") {
                ("application/json", metadata.as_bytes().to_vec())
            } else {
                std::thread::sleep(Duration::from_millis(600));
                ("application/java-archive", vec![b'x'; 1024])
            };
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(&body).unwrap();
        }
    });
    (format!("http://{address}/meta"), handle)
}

fn running_job(server: Option<&str>, dir: Option<&Path>, kind: JobKind) -> crafthost::app::Job {
    crafthost::app::Job {
        label: "test job".to_string(),
        server: server.map(str::to_string),
        dir: dir.map(Path::to_path_buf),
        progress: std::sync::Arc::new(std::sync::Mutex::new(JobProgress {
            fraction: 0.0,
            message: "working".to_string(),
            done: false,
            error: None,
        })),
        kind,
        finished: false,
        cancel: Arc::new(AtomicBool::new(false)),
        worker: None,
    }
}

#[test]
fn download_without_a_version_opens_settings_instead_of_new_server() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("no-version");
    fs::remove_file(dir.join("server.jar")).unwrap();
    let mut cfg = server_config("no-version", "No Version", &dir);
    cfg.version.clear();

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    // A loaded version list must not make a versionless server download the
    // latest release behind the user's back.
    app.version_list = vec![VersionEntry {
        id: "1.21.4".to_string(),
        kind: "release".to_string(),
        url: String::new(),
    }];
    app.releases = vec!["1.21.4".to_string()];
    let mut harness = harness(app);

    assert!(
        harness.query_by_label("Download jar").is_some(),
        "a server without a jar should offer the download"
    );
    harness.get_by_label("Download jar").click();
    harness.run_steps(3);

    let state = harness.state();
    assert_eq!(
        state.tab,
        Tab::Settings,
        "picking a version belongs in Settings, not in the new-server form"
    );
    assert!(
        !state.new.open,
        "Download jar must not open the new-server dialog"
    );
    assert!(
        state.jobs.is_empty(),
        "no download may start before a version is chosen"
    );
    assert!(
        harness
            .query_by_label("Choose a Minecraft version in Settings, then press Download.")
            .is_some(),
        "the user should be told how to continue"
    );

    // The Settings Download button must require a chosen version too.
    harness.get_by_label("Download").click();
    harness.run_steps(2);
    assert!(
        harness.state().jobs.is_empty(),
        "Settings must not download a release that was never chosen"
    );
    assert!(
        harness
            .query_by_label("Choose a Minecraft version first.")
            .is_some(),
        "Settings should ask for a version instead of guessing"
    );
}

#[test]
fn restore_is_refused_while_the_server_is_running() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("restore-running");
    let archive = manual_archive(&dir, "test");
    fs::write(dir.join("world/level.dat"), b"changed after backup").unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("restore-running", "Restore Running", &dir)],
    );
    {
        // The panel reports Running even though no JVM exists behind it.
        let runtime = app.runtime("restore-running");
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.started_at = Some(Instant::now());
    }
    {
        let state = app
            .server_ui
            .entry("restore-running".to_string())
            .or_default();
        state.confirm_restore = Some(archive);
    }
    let mut harness = harness(app);

    assert!(harness.query_by_label("Restore now").is_some());
    harness.get_by_label("Restore now").click();
    harness.run_steps(3);

    assert_eq!(
        fs::read(dir.join("world/level.dat")).unwrap(),
        b"changed after backup",
        "a running server's world must not be replaced"
    );
    assert!(
        harness
            .state()
            .server_ui
            .get("restore-running")
            .unwrap()
            .confirm_restore
            .is_none(),
        "the refused confirmation should close"
    );
    assert!(
        harness
            .query_by_label("Stop the server before restoring a backup.")
            .is_some(),
        "the refusal should be visible"
    );
}

#[test]
fn unsaved_properties_port_is_not_shown_as_launched() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("port-draft");
    let ctx = egui::Context::default();
    let app = make_app(&ctx, vec![server_config("port-draft", "Port Draft", &dir)]);
    let mut harness = harness(app);

    harness.get_by_label("Settings").click();
    harness.run_steps(2);

    // Edit the port in the properties editor without pressing Save.
    {
        let state = harness.state_mut().server_ui.get_mut("port-draft").unwrap();
        state.props.set("server-port", "25566");
    }
    harness.run_steps(2);
    assert!(
        harness.query_by_label("port 25565").is_some(),
        "the stopped header must report the port that is on disk"
    );
    assert!(
        harness.query_by_label("port 25566").is_none(),
        "an unsaved properties edit must not look like the launch port"
    );

    harness.get_by_label("Save properties").click();
    harness.run_steps(2);
    assert!(
        harness.query_by_label("port 25566").is_some(),
        "saving properties should update the reported port"
    );
    assert_eq!(Properties::load(&dir).port(), 25566);
}

#[test]
fn a_too_new_java_is_reported_for_legacy_forge_before_launch() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("legacy-forge-too-new");
    let mut cfg = server_config("legacy-forge-too-new", "Legacy Forge", &dir);
    cfg.software = "Forge".to_string();
    cfg.version = "1.12.2".to_string();
    cfg.jar = "server.jar".to_string();
    cfg.launch_args.clear();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.java_list = vec![JavaInstall {
        path: r"C:\missing-java-21\bin\java.exe".to_string(),
        version: Some("21.0.13".to_string()),
    }];
    let mut harness = harness(app);
    harness.state_mut().start_server("legacy-forge-too-new");
    harness.run_steps(2);

    assert_eq!(
        harness.state().status_of("legacy-forge-too-new"),
        Status::Stopped
    );
    assert!(
        harness
            .state()
            .runtimes
            .get("legacy-forge-too-new")
            .and_then(|runtime| runtime.pid())
            .is_none(),
        "no Java process should start when Java is too new"
    );
    assert!(
        harness.state().toasts.iter().any(|toast| {
            toast.error
                && toast.text.contains("needs Java 8 exactly")
                && toast.text.contains("too new")
        }),
        "the user should be told that Java 21 is too new: {:?}",
        harness
            .state()
            .toasts
            .iter()
            .map(|toast| toast.text.as_str())
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_jar_that_needs_java_25_refuses_to_launch_on_java_21() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("java25-required");
    let file = fs::File::create(dir.join("server.jar")).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    zip.start_file(
        "net/minecraft/bundler/Main.class",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    zip.write_all(&[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 69])
        .unwrap();
    zip.finish().unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("java25-required", "Needs 25", &dir)],
    );
    app.java_list = vec![JavaInstall {
        path: r"C:\missing-java-21\bin\java.exe".to_string(),
        version: Some("21.0.13".to_string()),
    }];
    let mut harness = harness(app);
    harness.state_mut().start_server("java25-required");
    harness.run_steps(2);

    assert_eq!(
        harness.state().status_of("java25-required"),
        Status::Stopped,
        "a Java 21 runtime must not be launched into a Java 25 jar"
    );
    assert!(
        harness
            .state()
            .runtimes
            .get("java25-required")
            .and_then(|runtime| runtime.pid())
            .is_none(),
        "no Java process should be created before the Java check passes"
    );
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.error && toast.text.contains("needs Java 25")),
        "the user should be told which Java is required: {:?}",
        harness
            .state()
            .toasts
            .iter()
            .map(|toast| toast.text.as_str())
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_java_25_jar_switches_to_an_installed_java_25() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("java25-switch");
    let file = fs::File::create(dir.join("server.jar")).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    zip.start_file(
        "net/minecraft/bundler/Main.class",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    zip.write_all(&[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 69])
        .unwrap();
    zip.finish().unwrap();

    let java21 = ui_root().join("fake-java21/bin/java.exe");
    let java25 = ui_root().join("fake-java25/bin/java.exe");
    for path in [&java21, &java25] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"fake").unwrap();
    }

    let ctx = egui::Context::default();
    let mut cfg = server_config("java25-switch", "Switches to 25", &dir);
    cfg.java_path = java21.to_string_lossy().to_string();
    let mut app = make_app(&ctx, vec![cfg]);
    app.java_list = vec![
        JavaInstall {
            path: java25.to_string_lossy().to_string(),
            version: Some("25.0.5".to_string()),
        },
        JavaInstall {
            path: java21.to_string_lossy().to_string(),
            version: Some("21.0.13".to_string()),
        },
    ];
    let mut harness = harness(app);
    assert!(
        harness.query_by_label("Java 25").is_some(),
        "the server header should show the runtime Start will use"
    );
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    assert!(
        harness.query_by_label("Start will use Java 25").is_some(),
        "Settings should say Start will switch to Java 25"
    );

    harness.state_mut().start_server("java25-switch");
    harness.run_steps(2);

    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("Using Java 25")),
        "the selected Java 21 should be replaced by the installed Java 25: {:?}",
        harness
            .state()
            .toasts
            .iter()
            .map(|toast| toast.text.as_str())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        harness
            .state()
            .cfg
            .find("java25-switch")
            .map(|cfg| cfg.java_path.clone()),
        Some(java25.to_string_lossy().to_string()),
        "the automatic switch should be committed, not just used for this launch"
    );
    assert!(
        harness
            .state()
            .runtimes
            .get("java25-switch")
            .and_then(|runtime| runtime.pid())
            .is_none(),
        "the fake Java should not leave a process behind"
    );
}

#[test]
fn server_header_java_chip_fits_the_minimum_window() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("java-chip-min");
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config("java-chip-min", "Chip", &dir)]);
    app.cfg.find_mut("java-chip-min").unwrap().version = "26.3".to_string();
    app.java_list = vec![
        JavaInstall {
            path: r"C:\fake-java-25\bin\java.exe".to_string(),
            version: Some("25.0.5".to_string()),
        },
        JavaInstall {
            path: r"C:\fake-java-21\bin\java.exe".to_string(),
            version: Some("21.0.13".to_string()),
        },
    ];
    let harness = harness_sized(app, egui::vec2(1020.0, 640.0));
    let chip = bounds(&harness, "Java 25");
    let start = bounds(&harness, "Start server");
    assert_inside(
        "minimum header",
        "selected Java chip",
        chip,
        (theme::SIDEBAR_WIDTH, 0.0, 1020.0, 640.0),
    );
    assert!(
        chip.2 < start.0,
        "the Java chip {chip:?} overlaps Start {start:?}"
    );
}

#[test]
fn automatic_java_uses_the_lowest_compatible_runtime() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("java-lowest");
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config("java-lowest", "Lowest", &dir)]);
    app.java_list = vec![
        JavaInstall {
            path: r"C:\fake-java-25\bin\java.exe".to_string(),
            version: Some("25.0.5".to_string()),
        },
        JavaInstall {
            path: r"C:\fake-java-21\bin\java.exe".to_string(),
            version: Some("21.0.13".to_string()),
        },
    ];
    let cfg = app.cfg.find("java-lowest").unwrap().clone();
    assert_eq!(
        app.java_for(&cfg, Some(21)),
        Some(r"C:\fake-java-21\bin\java.exe".to_string()),
        "an older server should not be pushed onto Java 25"
    );
    assert_eq!(
        app.java_for(&cfg, Some(25)),
        Some(r"C:\fake-java-25\bin\java.exe".to_string()),
        "a Java 25 jar should still select Java 25"
    );
}

#[test]
fn loader_start_java_requirement_follows_the_game() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("loader-java-game");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("loader-java-game", "Loader Java", &dir)],
    );
    if let Some(cfg) = app.cfg.find_mut("loader-java-game") {
        cfg.software = "Fabric".to_string();
    }
    app.java_list = vec![
        JavaInstall {
            path: r"C:\fake-java-25\bin\java.exe".to_string(),
            version: Some("25.0.5".to_string()),
        },
        JavaInstall {
            path: r"C:\fake-java-21\bin\java.exe".to_string(),
            version: Some("21.0.13".to_string()),
        },
        JavaInstall {
            path: r"C:\fake-java-17\bin\java.exe".to_string(),
            version: Some("17.0.12".to_string()),
        },
    ];
    let jar = dir.join("fabric-server-launch.jar");
    for (version, required) in [("1.20.1", 17), ("1.21.4", 21), ("26.3", 25)] {
        app.cfg.find_mut("loader-java-game").unwrap().version = version.to_string();
        assert_eq!(
            app.required_java_for("loader-java-game", &jar),
            Some(required),
            "{version} should require Java {required} even though the launcher has no game classes"
        );
        let cfg = app.cfg.find("loader-java-game").unwrap().clone();
        assert_eq!(
            app.java_for(&cfg, Some(required)),
            Some(format!(r"C:\fake-java-{required}\bin\java.exe")),
            "the lowest compatible runtime should be selected for Java {required}"
        );
    }
}

#[test]
fn header_offers_java_25_when_only_java_21_is_installed() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("java25-header");
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config("java25-header", "Header", &dir)]);
    app.cfg.find_mut("java25-header").unwrap().version = "26.3".to_string();
    app.java_list = vec![JavaInstall {
        path: r"C:\missing-java-21\bin\java.exe".to_string(),
        version: Some("21.0.13".to_string()),
    }];
    let harness = harness(app);
    assert!(
        harness.query_by_label("Java 21.0.13").is_some(),
        "the detected Java 21 should be shown"
    );
    assert!(
        harness.query_by_label("Install Java 25").is_some(),
        "a Java 21-only user should get the Java 25 install action in the header"
    );
}

#[test]
fn a_jar_dropped_after_settings_were_opened_is_still_checked() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("java-late-jar");
    fs::remove_file(dir.join("server.jar")).unwrap();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, vec![server_config("java-late-jar", "Late jar", &dir)]);
    let mut harness = harness(app);
    harness.get_by_label("Settings").click();
    harness.run_steps(2);

    // Settings cached "no jar" for this path. Dropping a Java 25 jar there must
    // invalidate that cache instead of launching the old Java 21.
    let file = fs::File::create(dir.join("server.jar")).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    zip.start_file(
        "net/minecraft/bundler/Main.class",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    zip.write_all(&[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 69])
        .unwrap();
    zip.finish().unwrap();
    harness.state_mut().java_list = vec![JavaInstall {
        path: r"C:\missing-java-21\bin\java.exe".to_string(),
        version: Some("21.0.13".to_string()),
    }];

    harness.get_by_label("Start server").click();
    harness.run_steps(2);
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.error && toast.text.contains("needs Java 25")),
        "a jar that appears after the cache was filled must be checked: {:?}",
        harness
            .state()
            .toasts
            .iter()
            .map(|toast| toast.text.as_str())
            .collect::<Vec<_>>()
    );
    assert!(
        harness
            .state()
            .runtimes
            .get("java-late-jar")
            .and_then(|runtime| runtime.pid())
            .is_none(),
        "no process should start for the incompatible jar"
    );
}

#[test]
fn duplicate_downloads_and_java_installs_are_refused() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("duplicate");
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config("duplicate", "Duplicate", &dir)]);

    app.jobs.push(running_job(
        Some("duplicate"),
        Some(&dir),
        JobKind::Backup {
            server_id: "duplicate".to_string(),
            automatic: false,
            resume_saves: false,
            outcome: Arc::new(Mutex::new(None)),
        },
    ));
    let before = app.jobs.len();
    app.download_version("duplicate", "1.21.4".to_string());
    assert_eq!(app.jobs.len(), before, "a second download must be refused");
    assert!(
        app.toasts.last().map(|toast| toast.error).unwrap_or(false),
        "the refusal should be visible"
    );

    app.jobs.push(running_job(
        None,
        None,
        JobKind::Java {
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            result: Arc::new(Mutex::new(None)),
        },
    ));
    let before = app.jobs.len();
    app.install_java(21);
    assert_eq!(
        app.jobs.len(),
        before,
        "a second Java install must be refused"
    );

    let harness = harness(app);
    assert!(
        harness.query_by_label("Installing Java...").is_some(),
        "the header should show the running install"
    );
    assert!(
        harness.query_by_label("Install Java 25").is_none(),
        "a second install must not be offered while one is running"
    );
}

#[test]
fn settings_version_fetch_keeps_the_app_awake_and_shows_progress() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("versions-pending");
    let ctx = settled_ctx();
    let mut app = make_app(
        &ctx,
        vec![server_config("versions-pending", "Versions Pending", &dir)],
    );
    // An empty, pending catalog. It never touches the network in this test.
    app.version_list.clear();
    app.releases.clear();
    app.versions_attempted = true;
    app.versions.spawn(|| {
        std::thread::sleep(Duration::from_secs(10));
        Ok(Vec::new())
    });
    app.tick(&ctx);
    assert!(
        ctx.has_requested_repaint(),
        "a pending version fetch must keep the app awake"
    );

    let mut harness = harness(app);
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    assert!(
        harness
            .query_by_label("Fetching versions from Mojang...")
            .is_some(),
        "Settings should show that the version list is loading"
    );
}

#[test]
fn download_is_refused_while_the_server_is_running() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("download-running");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("download-running", "Download Running", &dir)],
    );
    app.runtime("download-running").cache.status = Status::Running;
    app.download_version("download-running", "1.21.4".to_string());

    assert!(
        app.jobs.is_empty(),
        "a running server's jar must not be replaced"
    );
    assert_eq!(
        app.toasts.last().map(|toast| toast.text.as_str()),
        Some("Stop the server before replacing its jar.")
    );
}

#[test]
fn delete_is_hidden_while_a_backup_job_owns_the_folder() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("backup-busy-delete");
    let archive = manual_archive(&dir, "test");
    assert!(
        archive.is_file(),
        "the test needs a real archive row with its Delete button"
    );
    let ctx = settled_ctx();
    let mut app = make_app(
        &ctx,
        vec![server_config(
            "backup-busy-delete",
            "Backup Busy Delete",
            &dir,
        )],
    );
    app.refresh_backups("backup-busy-delete");
    let job = running_job(
        Some("backup-busy-delete"),
        Some(&dir),
        JobKind::Backup {
            server_id: "backup-busy-delete".to_string(),
            automatic: false,
            resume_saves: false,
            outcome: Arc::new(Mutex::new(None)),
        },
    );
    app.jobs.push(job);

    let mut harness = harness(app);
    harness.get_by_label("Backups").click();
    harness.run_steps(2);
    let archive_name = archive
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap();
    assert!(
        harness.query_by_label("World backups").is_some(),
        "the Backups tab must render before its actions are checked"
    );
    assert!(
        harness.query_by_label(&archive_name).is_some(),
        "the archive row must render before its actions are checked"
    );
    assert!(
        harness.query_by_label("Delete").is_none(),
        "archive deletion must be unavailable while a backup job owns the folder"
    );
    assert!(
        harness.query_by_label("Create backup").is_none(),
        "backup creation must be unavailable while one is already running"
    );

    // A confirmation opened before the job started must not delete the archive
    // while that job owns the folder.
    {
        let state = harness.state_mut();
        state.jobs.clear();
        state
            .server_ui
            .entry("backup-busy-delete".to_string())
            .or_default()
            .confirm_backup_delete = Some(archive.clone());
        state.jobs.push(running_job(
            Some("backup-busy-delete"),
            Some(&dir),
            JobKind::Backup {
                server_id: "backup-busy-delete".to_string(),
                automatic: false,
                resume_saves: false,
                outcome: Arc::new(Mutex::new(None)),
            },
        ));
    }
    harness.run_steps(2);
    harness
        .get_all_by_label("Delete")
        .last()
        .expect("delete confirmation button")
        .click();
    harness.run_steps(2);
    assert!(
        archive.is_file(),
        "a background job must prevent an already-confirmed delete"
    );
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.error && toast.text.contains("background job")),
        "the refused delete should explain why: {:?}",
        harness
            .state()
            .toasts
            .iter()
            .map(|toast| toast.text.as_str())
            .collect::<Vec<_>>()
    );
    assert!(
        harness
            .state()
            .server_ui
            .get("backup-busy-delete")
            .and_then(|state| state.confirm_backup_delete.as_ref())
            .is_some(),
        "the confirmation stays open so it can be retried after the job"
    );

    // Once the job is gone, the same confirmation deletes the archive.
    harness.state_mut().jobs.clear();
    harness
        .get_all_by_label("Delete")
        .last()
        .expect("delete confirmation button")
        .click();
    harness.run_steps(2);
    assert!(
        !archive.exists(),
        "the confirmation should delete once the folder is free"
    );
}

#[cfg(windows)]
#[test]
fn loopback_bound_server_skips_the_firewall_prompt() {
    let _guard = serial();
    let _scratch = scratch();

    for (id, bind) in [
        ("loopback-v4", "127.0.0.1"),
        ("loopback-v6", "[::1]"),
        ("loopback-localhost", "localhost"),
    ] {
        let dir = server_dir(id);
        fs::write(
            dir.join("server.properties"),
            format!("server-ip={bind}\nserver-port=25599\n"),
        )
        .unwrap();
        let fake_java = dir.join("fake-java.exe");
        fs::write(&fake_java, b"not an executable").unwrap();
        let ctx = settled_ctx();
        let mut app = make_app(&ctx, vec![server_config(id, id, &dir)]);
        app.cfg.find_mut(id).unwrap().java_path = fake_java.to_string_lossy().to_string();
        app.java_list = vec![JavaInstall {
            path: fake_java.to_string_lossy().to_string(),
            version: Some("21.0.1".to_string()),
        }];
        app.firewall_override = Some(false);

        app.start_server(id);
        assert!(
            app.firewall_prompt.is_none(),
            "{id} binds {bind} and must not ask for a firewall rule"
        );
    }

    let dir = server_dir("public-bind");
    fs::write(
        dir.join("server.properties"),
        "server-ip=0.0.0.0\nserver-port=25599\n",
    )
    .unwrap();
    let fake_java = dir.join("fake-java.exe");
    fs::write(&fake_java, b"not an executable").unwrap();
    let ctx = settled_ctx();
    let mut app = make_app(
        &ctx,
        vec![server_config("public-bind", "public-bind", &dir)],
    );
    app.cfg.find_mut("public-bind").unwrap().java_path = fake_java.to_string_lossy().to_string();
    app.java_list = vec![JavaInstall {
        path: fake_java.to_string_lossy().to_string(),
        version: Some("21.0.1".to_string()),
    }];
    app.firewall_override = Some(false);
    app.start_server("public-bind");
    assert!(
        app.firewall_prompt.is_some(),
        "a server listening on all interfaces still asks for a firewall rule"
    );
}

#[cfg(windows)]
#[test]
fn starting_without_a_firewall_rule_offers_a_one_time_rule() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("firewall-prompt");
    let fake_java = dir.join("fake-java.exe");
    fs::write(&fake_java, b"not an executable").unwrap();
    let ctx = settled_ctx();
    let mut app = make_app(
        &ctx,
        vec![server_config("firewall-prompt", "Firewall Prompt", &dir)],
    );
    app.cfg.find_mut("firewall-prompt").unwrap().java_path =
        fake_java.to_string_lossy().to_string();
    app.java_list = vec![JavaInstall {
        path: fake_java.to_string_lossy().to_string(),
        version: Some("21.0.1".to_string()),
    }];
    app.firewall_override = Some(false);

    app.start_server("firewall-prompt");
    assert!(
        app.firewall_prompt.is_some(),
        "a missing firewall rule must ask before Java starts"
    );
    assert_eq!(
        app.status_of("firewall-prompt"),
        Status::Stopped,
        "the server must not start until the firewall question is answered"
    );

    let mut harness = harness(app);
    assert!(
        harness
            .query_by_label("Stop Windows Firewall from asking about Java?")
            .is_some(),
        "the choice should be explained in its own dialog"
    );
    harness.get_by_label("Start without rule").click();
    harness.run_steps(2);
    assert!(
        harness.state().firewall_prompt.is_none(),
        "starting without the rule should close the question"
    );
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.error && toast.text.contains("Could not launch Java")),
        "starting without a rule still goes through the normal launch path"
    );

    // The same Java is not asked about again after choosing to start without a
    // rule, until the app restarts or the user re-enables the question.
    harness.state_mut().start_server("firewall-prompt");
    assert!(
        harness.state().firewall_prompt.is_none(),
        "Start without rule should not re-ask for the same Java this session"
    );
    assert_eq!(
        harness.state().status_of("firewall-prompt"),
        Status::Stopped,
        "the fake Java still fails to launch, but no prompt is involved"
    );

    // Cancelling leaves the server stopped, and a Java that already has a rule
    // never opens the question at all.
    harness.state_mut().firewall_skipped.clear();
    harness.state_mut().start_server("firewall-prompt");
    harness.run_steps(2);
    harness.get_by_label("Cancel").click();
    harness.run_steps(2);
    assert!(harness.state().firewall_prompt.is_none());
    assert_eq!(
        harness.state().status_of("firewall-prompt"),
        Status::Stopped
    );
    harness.state_mut().firewall_override = Some(true);
    harness.state_mut().start_server("firewall-prompt");
    assert!(
        harness.state().firewall_prompt.is_none(),
        "an existing rule must not prompt again"
    );

    // A refused administrator prompt must leave the server stopped instead of
    // launching Java into the Windows firewall question anyway.
    harness.state_mut().toasts.clear();
    harness.state_mut().firewall_override = Some(false);
    harness.state_mut().firewall_skipped.clear();
    harness.state_mut().start_server("firewall-prompt");
    assert!(harness.state().firewall_prompt.is_some());
    harness.state_mut().firewall_prompt = None;
    harness
        .state_mut()
        .firewall_pending_start
        .replace("firewall-prompt".to_string());
    harness
        .state_mut()
        .firewall
        .spawn(|| Err("Administrator approval was cancelled.".to_string()));
    // Wait for the helper result instead of guessing a fixed delay, then let
    // the frame consume it.
    for _ in 0..200 {
        if !harness.state().firewall.running() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    harness.step();
    assert_eq!(
        harness.state().status_of("firewall-prompt"),
        Status::Stopped,
        "a cancelled approval must not start the server"
    );
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.error && toast.text.contains("cancelled")),
        "the cancelled approval should be reported: {:?}",
        harness
            .state()
            .toasts
            .iter()
            .map(|toast| toast.text.as_str())
            .collect::<Vec<_>>()
    );
    assert!(
        !harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("Could not launch Java")),
        "a cancelled approval must not even attempt to launch Java"
    );

    // A successful approval records the exact Java path. Deleting the server
    // later must be able to remove this rule even after an automatic runtime
    // switch changed `java_path`.
    harness.state_mut().firewall_override = Some(false);
    harness.state_mut().firewall_skipped.clear();
    harness.state_mut().start_server("firewall-prompt");
    let prompt = harness
        .state_mut()
        .firewall_prompt
        .take()
        .expect("the one-time firewall prompt");
    harness.state_mut().firewall_pending_start = Some(prompt.server_id.clone());
    harness.state_mut().firewall_pending_java = Some(prompt.java.clone());
    harness.state_mut().firewall.spawn(|| Ok(0));
    for _ in 0..200 {
        if !harness.state().firewall.running() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    harness.step();
    assert!(
        harness
            .state()
            .cfg
            .find("firewall-prompt")
            .is_some_and(|cfg| cfg
                .firewall_java_paths
                .iter()
                .any(|java| java.eq_ignore_ascii_case(&prompt.java))),
        "the successful rule must be remembered for deletion"
    );
    assert!(
        AppConfig::load()
            .find("firewall-prompt")
            .is_some_and(|cfg| cfg
                .firewall_java_paths
                .iter()
                .any(|java| java.eq_ignore_ascii_case(&prompt.java))),
        "the rule history must survive a restart"
    );
}

#[test]
fn restore_job_blocks_other_work_and_shows_progress() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("restore-busy");
    let archive = manual_archive(&dir, "test");
    let ctx = settled_ctx();
    let mut app = make_app(
        &ctx,
        vec![server_config("restore-busy", "Restore Busy", &dir)],
    );
    let mut job = running_job(
        Some("restore-busy"),
        Some(&dir),
        JobKind::Restore {
            server_id: "restore-busy".to_string(),
            archive_name: "backup-test.zip".to_string(),
        },
    );
    job.label = "Restoring Restore Busy".to_string();
    app.jobs.push(job);
    app.tick(&ctx);
    assert!(
        ctx.has_requested_repaint(),
        "a restore job must keep the app awake while it runs"
    );
    assert!(
        !app.can_close(),
        "closing mid-restore must wait for the swap to finish"
    );

    let mut harness = harness(app);
    harness.get_by_label("Backups").click();
    harness.run_steps(2);
    assert!(
        harness.query_by_label("Restoring Restore Busy").is_some(),
        "the panel should show the restore job"
    );
    assert!(
        harness.query_by_label("from backup-test.zip").is_some(),
        "the in-flight row should name the archive being restored"
    );
    assert!(
        harness.query_by_label("working").is_some(),
        "the restore progress text should be visible"
    );
    assert!(
        harness.query_by_label("Create backup").is_none(),
        "backup creation must be unavailable during a restore"
    );
    assert!(
        harness.query_by_label("Delete").is_none(),
        "archive deletion must be unavailable while a restore reads it"
    );

    harness
        .input_mut()
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .events = vec![egui::ViewportEvent::Close];
    harness.run_steps(1);
    fn cancel(harness: &Harness<'_, App>) -> bool {
        harness
            .output()
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .is_some_and(|output| {
                output
                    .commands
                    .iter()
                    .any(|command| matches!(command, egui::ViewportCommand::CancelClose))
            })
    }
    assert!(
        cancel(&harness),
        "closing during a restore must cancel the close request"
    );
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.error && toast.text.contains("Wait for it to finish before closing")),
        "the deferred close should be explained"
    );
    harness
        .input_mut()
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .events
        .clear();

    harness.get_by_label("Start server").click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().status_of("restore-busy"),
        Status::Stopped,
        "a restore must block starting the server"
    );
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.error && toast.text.contains("restore is running")),
        "the refused start should be explained"
    );

    let before = harness.state().jobs.len();
    harness
        .state_mut()
        .download_version("restore-busy", "1.21.4".to_string());
    assert_eq!(
        harness.state().jobs.len(),
        before,
        "a restore must refuse a download"
    );
    harness.state_mut().create_backup("restore-busy");
    assert_eq!(
        harness.state().jobs.len(),
        before,
        "a restore must refuse a backup"
    );
    assert!(
        !harness
            .state_mut()
            .request_restore("restore-busy", archive.clone()),
        "a restore must refuse a second restore"
    );
    assert_eq!(harness.state().jobs.len(), before);

    harness.state_mut().jobs.clear();
    assert!(
        harness.state().can_close(),
        "the window may close once the restore is gone"
    );
    harness
        .input_mut()
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .events = vec![egui::ViewportEvent::Close];
    harness.run_steps(1);
    assert!(
        !cancel(&harness),
        "a normal close request must not be cancelled once the restore is gone"
    );
}

#[test]
fn restore_refuses_a_live_starting_runtime_even_with_a_stale_cache() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("restore-live-starting");
    let archive = manual_archive(&dir, "test");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config(
            "restore-live-starting",
            "Restore Live Starting",
            &dir,
        )],
    );
    app.tick(&ctx);
    assert_eq!(app.status_of("restore-live-starting"), Status::Stopped);

    // The cache still says Stopped, but the runtime reports Starting.
    app.runtime("restore-live-starting").shared.lock().status = Status::Starting;

    assert!(
        !app.request_restore("restore-live-starting", archive),
        "confirmation must consult the live runtime status"
    );
    assert!(
        app.jobs.is_empty(),
        "no restore job may start under a launching server"
    );
    assert!(
        app.toasts
            .iter()
            .any(|toast| toast.error && toast.text.contains("Stop the server")),
        "the refusal should explain why"
    );
}

#[test]
fn request_restore_names_the_server_and_archive() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("restore-label");
    let archive = manual_archive(&dir, "test");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("restore-label", "Restore Label", &dir)],
    );

    assert!(app.request_restore("restore-label", archive));
    let job = app.jobs.first().expect("restore job should be enqueued");
    assert_eq!(job.label, "Restoring Restore Label");
    assert!(
        matches!(&job.kind, JobKind::Restore { archive_name, .. } if archive_name.starts_with("backup-")),
        "the job should carry the archive it restores"
    );
    assert!(!app.can_close());

    let mut harness = harness(app);
    wait_for_jobs(&mut harness, 30_000);
    assert!(harness.state().can_close());
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| !toast.error && toast.text.starts_with("Restored world from backup-")),
        "the production job should complete with its world and archive: {:?}",
        harness
            .state()
            .toasts
            .iter()
            .map(|toast| toast.text.as_str())
            .collect::<Vec<_>>()
    );
}

#[test]
fn restore_guards_cover_a_duplicate_config_for_the_same_folder() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("restore-duplicate");
    let archive = manual_archive(&dir, "test");
    let ctx = settled_ctx();
    let mut app = make_app(
        &ctx,
        vec![
            server_config("duplicate-a", "Duplicate A", &dir),
            server_config("duplicate-b", "Duplicate B", &dir),
        ],
    );
    let mut job = running_job(
        Some("duplicate-a"),
        Some(&dir),
        JobKind::Restore {
            server_id: "duplicate-a".to_string(),
            archive_name: "backup-test.zip".to_string(),
        },
    );
    job.label = "Restoring Duplicate A".to_string();
    app.jobs.push(job);
    app.tick(&ctx);

    app.selected = Some("duplicate-b".to_string());
    let mut harness = harness(app);
    assert!(
        harness.query_by_label("Restoring Duplicate A").is_some(),
        "selecting the duplicate must still show the named restore row"
    );
    let app = harness.state_mut();

    assert!(
        !app.request_restore("duplicate-b", archive.clone()),
        "a second config for the same folder must not start another restore"
    );
    app.start_server("duplicate-b");
    assert_eq!(
        app.status_of("duplicate-b"),
        Status::Stopped,
        "a restore in the shared folder must block Start for the duplicate"
    );
    let before = app.jobs.len();
    app.download_version("duplicate-b", "1.21.4".to_string());
    assert_eq!(app.jobs.len(), before, "download must be refused");
    app.create_backup("duplicate-b");
    assert_eq!(app.jobs.len(), before, "backup must be refused");

    // A runtime reporting Running under the other config must also block
    // confirmation, even when this config's cached status is still Stopped.
    app.jobs.clear();
    app.runtime("duplicate-a").shared.lock().status = Status::Running;
    assert!(
        !app.request_restore("duplicate-b", archive),
        "the live status of every config in the folder must be checked"
    );
    assert!(app.jobs.is_empty());
}

#[test]
fn a_job_keeps_its_folder_guard_after_its_config_is_removed() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("guard-orphan");
    let archive = manual_archive(&dir, "test");
    let ctx = settled_ctx();
    let mut app = make_app(
        &ctx,
        vec![
            server_config("orphan-a", "Orphan A", &dir),
            server_config("orphan-b", "Orphan B", &dir),
        ],
    );
    let mut job = running_job(
        Some("orphan-a"),
        Some(&dir),
        JobKind::Backup {
            server_id: "orphan-a".to_string(),
            automatic: false,
            resume_saves: false,
            outcome: Arc::new(Mutex::new(None)),
        },
    );
    job.label = "Backing up Orphan A".to_string();
    app.jobs.push(job);

    // The config that started the job is removed while the job still runs. A
    // duplicate config for the same folder must inherit the folder guard from
    // the job's captured directory, not from the vanished config.
    app.cfg.servers.retain(|server| server.id != "orphan-a");

    assert!(
        !app.request_restore("orphan-b", archive),
        "a duplicate config must still refuse a restore while the orphaned job runs"
    );
    assert_eq!(app.jobs.len(), 1, "no restore job may be added");
    let before = app.jobs.len();
    app.download_version("orphan-b", "1.21.4".to_string());
    assert_eq!(
        app.jobs.len(),
        before,
        "a download must be refused too: the orphaned job still owns the folder"
    );
    app.create_backup("orphan-b");
    assert_eq!(
        app.jobs.len(),
        before,
        "a backup must be refused while another job owns the folder"
    );
    assert!(
        app.toasts
            .iter()
            .any(|toast| toast.error && toast.text.contains("background job")),
        "the refusal should be visible: {:?}",
        app.toasts
            .iter()
            .map(|toast| toast.text.as_str())
            .collect::<Vec<_>>()
    );

    // The same scope must still protect Start when the orphaned job is a restore.
    app.jobs.clear();
    let mut orphan_restore = running_job(
        Some("orphan-a"),
        Some(&dir),
        JobKind::Restore {
            server_id: "orphan-a".to_string(),
            archive_name: "backup-orphan.zip".to_string(),
        },
    );
    orphan_restore.label = "Restoring Orphan A".to_string();
    app.jobs.push(orphan_restore);
    app.start_server("orphan-b");
    assert_eq!(
        app.status_of("orphan-b"),
        Status::Stopped,
        "an orphaned restore must still block Start for a duplicate config"
    );
}

#[test]
fn panicked_restore_failure_says_where_the_old_world_may_be() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("restore-panic");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("restore-panic", "Restore Panic", &dir)],
    );
    let job = running_job(
        Some("restore-panic"),
        Some(&dir),
        JobKind::Restore {
            server_id: "restore-panic".to_string(),
            archive_name: "backup-panic.zip".to_string(),
        },
    );
    {
        let mut progress = job.progress.lock().unwrap_or_else(|e| e.into_inner());
        progress.done = true;
        progress.error = Some("background job panicked: injected".to_string());
    }
    app.jobs.push(job);
    app.tick(&ctx);

    let failure = app
        .restore_failures
        .first()
        .expect("a panicked restore must open the failure dialog");
    assert!(
        failure.detail.contains(".crafthost-restore-old-"),
        "the panic detail should name the possible recovery folder: {}",
        failure.detail
    );
    let detail = failure.detail.clone();
    let harness = harness(app);
    assert!(
        harness.query_by_label(&detail).is_some(),
        "the dialog must show the recovery hint, not only the toast"
    );
}

#[test]
fn restore_failure_dialog_shows_the_full_rollback_detail() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("restore-detail");
    let detail = concat!(
        "could not install the restored worlds; rollback also failed: ",
        "the previous world was kept in ",
        r"C:\Users\Someone\servers\minecraft\crafthost-restore-old-12345: ",
        "access denied"
    )
    .to_string();
    assert!(detail.len() > 96, "the header toast would truncate this");

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("restore-detail", "Restore Detail", &dir)],
    );
    let job = running_job(
        Some("restore-detail"),
        Some(&dir),
        JobKind::Restore {
            server_id: "restore-detail".to_string(),
            archive_name: "backup-broken.zip".to_string(),
        },
    );
    {
        let mut progress = job.progress.lock().unwrap_or_else(|e| e.into_inner());
        progress.done = true;
        progress.error = Some(detail.clone());
    }
    app.jobs.push(job);

    // A second failure queues behind the first, and a later successful restore
    // must not erase either unread failure.
    let second_detail = "second restore failed: previous world kept in .crafthost-restore-old-2";
    let second = running_job(
        Some("restore-detail"),
        Some(&dir),
        JobKind::Restore {
            server_id: "restore-detail".to_string(),
            archive_name: "backup-second.zip".to_string(),
        },
    );
    {
        let mut progress = second.progress.lock().unwrap_or_else(|e| e.into_inner());
        progress.done = true;
        progress.error = Some(second_detail.to_string());
    }
    app.jobs.push(second);
    let success = running_job(
        Some("restore-detail"),
        Some(&dir),
        JobKind::Restore {
            server_id: "restore-detail".to_string(),
            archive_name: "backup-good.zip".to_string(),
        },
    );
    {
        let mut progress = success.progress.lock().unwrap_or_else(|e| e.into_inner());
        progress.done = true;
        progress.message = "world".to_string();
    }
    app.jobs.push(success);
    app.tick(&ctx);
    assert!(app.jobs.is_empty());
    assert_eq!(
        app.restore_failures.len(),
        2,
        "a later success must not clear unread failures"
    );

    let mut harness = harness(app);
    assert!(
        harness.query_by_label(&detail).is_some(),
        "the failure dialog must show the whole rollback/recovery detail"
    );
    assert!(
        harness.query_by_label(second_detail).is_none(),
        "the second failure waits until the first dialog is closed"
    );
    assert!(
        harness
            .query_by_label("1 more failed restore queued.")
            .is_some(),
        "the dialog should say another failure is waiting"
    );
    harness
        .get_all_by_label("Close")
        .last()
        .expect("failure dialog close button")
        .click();
    harness.run_steps(2);
    assert!(
        harness.query_by_label(second_detail).is_some(),
        "closing the first dialog shows the queued failure"
    );
    harness
        .get_all_by_label("Close")
        .last()
        .expect("second failure dialog close button")
        .click();
    harness.run_steps(2);
    assert!(
        harness.state().restore_failures.is_empty(),
        "closing every failure dialog drains the queue"
    );
}

#[test]
fn failed_restore_reports_the_job_error_and_keeps_the_world() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("restore-failure-ui");
    let backups = dir.join("backups");
    fs::create_dir_all(&backups).unwrap();
    let archive = backups.join("broken.zip");
    {
        use std::io::Write;
        let file = fs::File::create(&archive).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("world/level.dat", opts).unwrap();
        zip.write_all(b"backup world").unwrap();
        zip.start_file("world/region", opts).unwrap();
        zip.write_all(b"not a folder").unwrap();
        zip.start_file("world/region/r.9.9.mca", opts).unwrap();
        zip.write_all(b"cannot extract").unwrap();
        zip.finish().unwrap();
    }

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("restore-failure-ui", "Restore Failure", &dir)],
    );
    app.server_ui
        .entry("restore-failure-ui".to_string())
        .or_default()
        .confirm_restore = Some(archive);
    let mut harness = harness(app);

    harness.get_by_label("Restore now").click();
    wait_for_jobs(&mut harness, 30_000);

    assert_eq!(
        fs::read(dir.join("world/level.dat")).unwrap(),
        b"original level",
        "a failed restore must leave the current world untouched"
    );
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.error && toast.text.contains("Restore Failure failed")),
        "the failure toast should reach the user: {:?}",
        harness
            .state()
            .toasts
            .iter()
            .map(|toast| toast.text.as_str())
            .collect::<Vec<_>>()
    );
    assert!(
        harness
            .query_by_label("Could not restore broken.zip.")
            .is_some(),
        "the failure dialog should open for the archive"
    );
    assert!(
        harness
            .state()
            .restore_failures
            .first()
            .is_some_and(|failure| !failure.detail.trim().is_empty()),
        "the failure dialog should carry the archive error"
    );
    assert!(
        !harness.state().restore_failures.is_empty(),
        "the failure should stay visible until closed"
    );
    harness
        .get_all_by_label("Close")
        .last()
        .expect("failure dialog close button")
        .click();
    harness.run_steps(2);
    assert!(
        harness.state().restore_failures.is_empty(),
        "Close should dismiss the failure dialog"
    );
    assert!(
        harness
            .query_by_label("Could not restore broken.zip.")
            .is_none(),
        "the closed failure dialog should be gone"
    );
    assert!(
        harness.query_by_label("Restore now").is_none(),
        "the confirmation should close when the job starts"
    );
    assert!(
        fs::read_dir(&dir).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".crafthost-restore")),
        "a failed background restore must clean up its staging folders"
    );
}

#[test]
fn preset_dialog_applies_gameplay_and_keeps_identity() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("presets");
    fs::write(
        dir.join("server.properties"),
        "server-port=25666\nmotd=Keep me\nlevel-name=world\nlevel-seed=42\nwhite-list=true\n",
    )
    .unwrap();
    let cfg = server_config("presets", "Presets", &dir);

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.tab = Tab::Settings;
    let mut harness = harness(app);
    assert!(
        harness.query_by_label("Switch software").is_some(),
        "the Setup card is visible at the top of Settings"
    );
    harness.get_by_label("Server presets").click();
    harness.run_steps(2);
    assert!(harness.query_by_label("Apply SMP").is_some());
    assert!(harness.query_by_label("Apply PvP").is_some());

    harness.get_by_label("Apply PvP").click();
    harness.run_steps(2);

    let props = Properties::load(&dir);
    assert_eq!(props.get_or("gamemode", ""), "survival");
    assert_eq!(props.get_or("difficulty", ""), "hard");
    assert_eq!(props.get_or("spawn-protection", ""), "0");
    assert!(props.get_bool("enable-command-block", false));
    assert_eq!(props.port(), 25666, "a preset must not change the port");
    assert_eq!(props.get_or("motd", ""), "Keep me");
    assert_eq!(props.get_or("level-name", ""), "world");
    assert_eq!(props.get_or("level-seed", ""), "42");
    assert!(props.get_bool("white-list", false));
    assert!(!harness.state().show_presets, "applying closes the dialog");
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("PvP preset applied")),
        "the applied preset should be confirmed"
    );
}

#[test]
fn preset_refuses_to_discard_unsaved_properties() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("preset-unsaved");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("preset-unsaved", "Preset unsaved", &dir)],
    );
    app.server_ui
        .entry("preset-unsaved".to_string())
        .or_default()
        .props
        .set("motd", "Unsaved MOTD");
    app.open_presets("preset-unsaved");
    let mut harness = harness(app);

    harness.get_by_label("Apply PvP").click();
    harness.run_steps(2);

    assert_eq!(
        Properties::load(&dir).get_or("motd", ""),
        "A Minecraft server",
        "a refused preset must not write over the file"
    );
    assert_eq!(
        harness
            .state()
            .server_ui
            .get("preset-unsaved")
            .unwrap()
            .props
            .get_or("motd", ""),
        "Unsaved MOTD",
        "the editor draft must be kept"
    );
    assert!(
        harness.state().show_presets,
        "the dialog must stay open so the user can save or reload first"
    );
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.error && toast.text.contains("unsaved server.properties")),
        "the refusal must explain what to do: {:?}",
        harness
            .state()
            .toasts
            .iter()
            .map(|toast| &toast.text)
            .collect::<Vec<_>>()
    );
}

#[test]
fn migration_dialog_offers_a_target_and_poll_updates_the_config() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("migration-ui");
    let mut cfg = server_config("migration-ui", "Migration", &dir);
    // An args-file Forge server has no single configured jar. Migration must
    // install a normal jar and clear the old @args target on success.
    cfg.jar.clear();
    cfg.software = "Forge".to_string();
    cfg.launch_args = "libraries/net/minecraftforge/forge/1.21.4-54.0.0/win_args.txt".into();

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.version_list.push(VersionEntry {
        id: "1.21.5".to_string(),
        kind: "release".to_string(),
        url: String::new(),
    });
    app.releases.push("1.21.5".to_string());
    app.open_migration("migration-ui");
    assert_eq!(app.migration.target_version, "1.21.5");
    assert_eq!(
        app.migration.software,
        crafthost::migration::Software::Forge
    );

    // A finished migration is committed through poll_jobs, exactly like a real
    // background download. No network or jar is needed to test the handoff.
    let job = running_job(
        Some("migration-ui"),
        Some(&dir),
        JobKind::Migration {
            server_id: "migration-ui".to_string(),
            version: "1.21.5".to_string(),
            software: "Paper".to_string(),
            jar: "server.jar".to_string(),
            cancel: Default::default(),
            report: Default::default(),
        },
    );
    job.progress.lock().unwrap().message =
        "1 worlds, 0 players, 0 plugins, 0 resource packs; backup pre-migration.zip".to_string();
    job.progress.lock().unwrap().done = true;
    app.jobs.push(job);
    let mut harness = harness(app);

    assert!(harness.query_by_label("Switch server software").is_some());
    assert!(harness.query_by_label("Target Minecraft version").is_some());
    assert!(harness.query_by_label("Switch server").is_some());
    wait_until(&mut harness, Duration::from_secs(3), |h| {
        h.state().jobs.is_empty()
    });
    let saved = harness
        .state()
        .cfg
        .find("migration-ui")
        .expect("server still configured");
    assert_eq!(saved.version, "1.21.5");
    assert_eq!(saved.software, "Paper");
    assert_eq!(saved.jar, "server.jar");
    assert!(
        saved.launch_args.is_empty(),
        "migration must not keep a Forge args-file launch"
    );
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("Switched to Minecraft 1.21.5")),
        "migration completion should name the new version"
    );
}

#[test]
fn switch_dialog_offers_only_versions_published_by_the_chosen_loader() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("switch-filtered");
    let mut cfg = server_config("switch-filtered", "Switch Filtered", &dir);
    cfg.software = "Vanilla".to_string();
    cfg.version = "1.21.4".to_string();

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.releases = vec![
        "26.3".to_string(),
        "1.21.4".to_string(),
        "1.21.1".to_string(),
    ];
    app.source_versions_cache.insert(
        ServerFlavor::Forge,
        SourceCatalog {
            stable: vec!["1.21.4".to_string(), "1.21.1".to_string()],
            experimental: vec!["1.21.4".to_string(), "1.21.1".to_string()],
        },
    );
    app.open_migration("switch-filtered");
    app.migration.software = crafthost::migration::Software::Forge;
    let mut harness = harness(app);
    harness.run_steps(3);

    let migration = &harness.state().migration;
    assert_eq!(
        migration.versions,
        vec!["1.21.4".to_string(), "1.21.1".to_string()]
    );
    assert_eq!(
        migration.target_version, "1.21.1",
        "a version without a Forge build must not stay selected"
    );
    harness.get_by_label("Switch server");
}

#[test]
fn switch_dialog_explains_a_missing_loader_version_list_and_offers_retry() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("switch-list-error");
    let mut cfg = server_config("switch-list-error", "Switch Error", &dir);
    cfg.software = "Vanilla".to_string();
    cfg.version = "1.21.4".to_string();

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.loader_sources.quilt = format!("http://127.0.0.1:{port}/quilt/v3");
    app.source_versions_cache.remove(&ServerFlavor::Quilt);
    app.open_migration("switch-list-error");
    app.migration.software = crafthost::migration::Software::Quilt;
    let mut harness = harness(app);
    wait_until(&mut harness, Duration::from_secs(8), |h| {
        h.state().migration.versions_error.is_some()
    });
    harness.run_steps(2);
    let error = harness
        .state()
        .migration
        .versions_error
        .clone()
        .expect("missing loader list should explain the failure");
    assert!(
        error.contains("check your internet connection or firewall"),
        "network hint missing: {error}"
    );
    assert!(error.contains("press Retry"));
    harness.get_by_label("Retry");
}

#[test]
fn switch_dialog_marks_same_paper_version_as_build_update() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("switch-same-build");
    let mut cfg = server_config("switch-same", "Switch Same Build", &dir);
    cfg.software = "Paper".to_string();
    cfg.version = "1.21.4".to_string();

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.releases = vec!["1.21.4".to_string(), "1.21.5".to_string()];
    app.open_migration("switch-same");
    app.migration.target_version = "1.21.4".to_string();
    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label("Update to latest build");
    harness.get_by_label(
        "Same software and version: Crafthost installs the latest Paper build as a normal switch with a safety backup. Plugins and worlds stay.",
    );
}

#[test]
fn switch_dialog_and_saved_report_are_readable() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("switch-ui");
    fs::create_dir_all(dir.join("plugins")).unwrap();
    fs::write(dir.join("plugins/ExamplePlugin.jar"), b"plugin").unwrap();
    let mut cfg = server_config("switch-ui", "Switch UI", &dir);
    cfg.software = "Paper".to_string();
    cfg.version = "1.21.4".to_string();

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.releases = vec!["1.21.4".to_string(), "1.21.5".to_string()];
    app.open_migration("switch-ui");
    assert_eq!(
        app.migration.software,
        crafthost::migration::Software::Paper
    );
    assert_eq!(crafthost::migration::Software::ALL.len(), 6);
    let mut harness = harness(app);
    harness.run_steps(2);
    snapshot(&mut harness, "39-switch-dialog");

    let report = crafthost::migration::Report {
        source_version: "1.21.4".to_string(),
        target_version: "1.21.5".to_string(),
        software: crafthost::migration::Software::Fabric,
        source_software: Some(crafthost::migration::Software::Paper),
        backup: dir.join("switch-backup.zip"),
        previous_jar: Some(dir.join("server.jar.previous-1.21.4")),
        assets: crafthost::migration::inspect(&dir),
        target_jar: "fabric-server-launch.jar".to_string(),
        target_launch_args: String::new(),
        loader_build: Some("0.20.1".to_string()),
        world_version: Some("1.21.4".to_string()),
        downgrade_warning: None,
        content: vec![
            crafthost::migration::ContentOutcome {
                file: "ExamplePlugin.jar".to_string(),
                project: "Example Plugin".to_string(),
                action: crafthost::migration::ContentAction::Moved,
                reason: "A matching mod build was found on Modrinth. The old file is kept at plugins-disabled/ExamplePlugin.jar.".to_string(),
                new_file: Some("mods/ExamplePlugin-fabric.jar".to_string()),
            },
            crafthost::migration::ContentOutcome {
                file: "KeptMod.jar".to_string(),
                project: "Kept Mod".to_string(),
                action: crafthost::migration::ContentAction::Kept,
                reason: "Same mod family and Minecraft version.".to_string(),
                new_file: None,
            },
            crafthost::migration::ContentOutcome {
                file: "OldPlugin.jar".to_string(),
                project: "Old Plugin".to_string(),
                action: crafthost::migration::ContentAction::Disabled,
                reason: "No Fabric build was found; the old file was disabled.".to_string(),
                new_file: Some("plugins-disabled/OldPlugin.jar".to_string()),
            },
            crafthost::migration::ContentOutcome {
                file: "Broken.jar".to_string(),
                project: "Broken".to_string(),
                action: crafthost::migration::ContentAction::Skipped,
                reason: "The download failed; the old file was disabled at mods-disabled/Broken.jar.".to_string(),
                new_file: None,
            },
        ],
        notes: vec!["Modrinth was checked for every file.".to_string()],
        completed_at_unix: 1,
        updated_records: Vec::new(),
    };
    let path = crafthost::migration::report_path(&crafthost::model::data_dir(), "switch-ui");
    crafthost::migration::save_report(&path, &report).unwrap();
    harness.state_mut().show_migration = false;
    harness.state_mut().open_switch_report("switch-ui");
    harness.run_steps(2);
    snapshot(&mut harness, "40-switch-report");
    assert!(harness.query_by_label("Switch report").is_some());
    assert!(
        harness
            .query_by_label(&format!(
                "Safety backup: {}",
                dir.join("switch-backup.zip").display()
            ))
            .is_some(),
        "the report must show where the safety backup is"
    );
    assert!(
        harness.query_by_label("CHANGED").is_some(),
        "the report must name a changed file"
    );
    assert!(
        harness.query_by_label("OldPlugin.jar").is_some(),
        "the report must name each skipped or disabled file"
    );

    // A running server must say why it cannot switch and offer the stop action.
    {
        let runtime = harness.state_mut().runtime("switch-ui");
        runtime.shared.lock().status = Status::Running;
    }
    harness.state_mut().show_switch_report = false;
    harness.state_mut().open_migration("switch-ui");
    harness.run_steps(2);
    snapshot(&mut harness, "41-switch-running");
    assert!(harness
        .query_by_label("Stop the server before switching its software.")
        .is_some());
    assert!(harness.query_by_label("Stop server").is_some());
    let before = harness.state().jobs.len();
    harness.state_mut().migrate_server(
        "switch-ui",
        "1.21.5".to_string(),
        crafthost::migration::Software::Paper,
    );
    assert_eq!(
        harness.state().jobs.len(),
        before,
        "a running server must not start a switch"
    );
    assert!(harness
        .state()
        .toasts
        .iter()
        .any(|toast| toast.error && toast.text.contains("Stop the server")));
}

#[test]
fn switch_progress_dialog_cancels_safely_and_hides_cancel_during_apply() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("switch-progress");
    let cfg = server_config("switch-progress", "Switch Progress", &dir);
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    let cancel = Arc::new(AtomicBool::new(false));
    let job_cancel = cancel.clone();
    let job = running_job(
        Some("switch-progress"),
        Some(&dir),
        JobKind::Migration {
            server_id: "switch-progress".to_string(),
            version: "1.21.5".to_string(),
            software: "Vanilla".to_string(),
            jar: "server.jar".to_string(),
            cancel: job_cancel,
            report: Default::default(),
        },
    );
    {
        let mut progress = job.progress.lock().unwrap();
        progress.fraction = 0.45;
        progress.message = "Downloading the Vanilla server".to_string();
    }
    app.jobs.push(job);
    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(harness.query_by_label("Switching server").is_some());
    assert!(harness.query_by_label("Cancel switch").is_some());
    harness.get_by_label("Cancel switch").click();
    harness.run_steps(2);
    assert!(
        cancel.load(Ordering::SeqCst),
        "Cancel must set the job flag"
    );
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("server files stay unchanged")),
        "Cancel should explain that the server stays unchanged"
    );
    assert!(harness
        .query_by_label("Cancelling the switch without changing the server...")
        .is_some());

    // Finish the synthetic job as a safe cancellation so poll_jobs cleans it.
    {
        let job = harness.state_mut().jobs.last_mut().unwrap();
        let mut progress = job.progress.lock().unwrap();
        progress.done = true;
        progress.error = Some("Switch cancelled. Nothing was changed.".to_string());
    }
    wait_for_jobs(&mut harness, 3_000);
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| !toast.error && toast.text.contains("Switch cancelled")),
        "a cancelled switch is reported as information, not a crash"
    );

    // During the short apply step the Cancel button is gone and the dialog says so.
    let job = running_job(
        Some("switch-progress"),
        Some(&dir),
        JobKind::Migration {
            server_id: "switch-progress".to_string(),
            version: "1.21.5".to_string(),
            software: "Vanilla".to_string(),
            jar: "server.jar".to_string(),
            cancel: Default::default(),
            report: Default::default(),
        },
    );
    {
        let mut progress = job.progress.lock().unwrap();
        progress.fraction = crafthost::migration::COMMIT_FRACTION;
        progress.message = "Applying the new server software and content (final step)".to_string();
    }
    harness.state_mut().jobs.push(job);
    harness.run_steps(2);
    assert!(harness.query_by_label("Cancel switch").is_none());
    assert!(harness
        .query_by_label("Applying the prepared files. This last step finishes the switch.")
        .is_some());
}

#[test]
fn saving_a_new_jar_clears_a_forge_args_launch() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("settings-jar-shape");
    let mut cfg = server_config("settings-jar-shape", "Jar shape", &dir);
    cfg.jar.clear();
    cfg.software = "Forge".to_string();
    cfg.launch_args = "libraries/net/minecraftforge/forge/1.21.4-54.0.0/win_args.txt".into();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    let mut edit = app
        .cfg
        .find("settings-jar-shape")
        .expect("stored server")
        .clone();
    edit.jar = "server.jar".to_string();
    edit.software = "Vanilla".to_string();
    app.save_runtime_config("settings-jar-shape", &edit);
    let saved = app.cfg.find("settings-jar-shape").expect("saved server");
    assert_eq!(saved.jar, "server.jar");
    assert_eq!(saved.software, "Vanilla");
    assert!(
        saved.launch_args.is_empty(),
        "a normal jar must not keep the old Forge args-file launch"
    );
}

#[test]
fn migration_button_runs_the_real_backup_and_jar_swap() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("migration-live");
    let cfg = server_config("migration-live", "Migration live", &dir);
    let (url, server) = tiny_migration_server();

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.version_list.push(VersionEntry {
        id: "1.21.5".to_string(),
        kind: "release".to_string(),
        url,
    });
    app.releases = vec!["1.21.4".to_string(), "1.21.5".to_string()];
    app.open_migration("migration-live");
    let mut harness = harness(app);
    assert_eq!(harness.state().migration.target_version, "1.21.5");

    harness.get_by_label("Switch server").click();
    wait_for_jobs(&mut harness, 30_000);
    server.join().unwrap();

    let state = harness.state();
    let saved = state.cfg.find("migration-live").expect("saved server");
    assert_eq!(saved.version, "1.21.5");
    assert_eq!(saved.software, "Vanilla");
    let previous = dir.join("server.jar.previous-1.21.4");
    assert_eq!(fs::read(&previous).unwrap(), b"placeholder jar");
    assert!(
        fs::metadata(dir.join("server.jar")).unwrap().len() > 4096,
        "the target jar should be installed"
    );
    let backups = state
        .server_ui
        .get("migration-live")
        .map(|ui| ui.backups.len())
        .unwrap_or(0);
    assert_eq!(backups, 1, "the pre-migration backup should be listed");
    assert!(
        state
            .toasts
            .iter()
            .any(|toast| toast.text.contains("Switched to Minecraft 1.21.5")),
        "completion should be visible: {:?}",
        state
            .toasts
            .iter()
            .map(|toast| &toast.text)
            .collect::<Vec<_>>()
    );
    assert!(state
        .server_ui
        .get("migration-live")
        .unwrap()
        .world_commands
        .is_empty());
    assert!(
        !dir.join(".crafthost-migration-download.jar").exists(),
        "the staging jar should be gone"
    );
}

#[test]
fn setup_dialogs_keep_the_server_they_were_opened_for() {
    let _guard = serial();
    let _scratch = scratch();
    let dir_a = server_dir("setup-target-a");
    let dir_b = server_dir("setup-target-b");
    fs::create_dir_all(dir_a.join("plugins")).unwrap();
    write_plugin_jar(&dir_a.join("plugins/Multiverse-Core-5.8.2.jar"));
    let mut a = server_config("setup-target-a", "Target A", &dir_a);
    a.software = "Paper".to_string();
    let b = server_config("setup-target-b", "Target B", &dir_b);

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![a, b]);
    app.tab = Tab::Settings;
    app.open_migration("setup-target-a");
    let mut harness = harness(app);
    harness.state_mut().selected = Some("setup-target-b".to_string());
    harness.run_steps(2);
    assert_eq!(
        harness.state().migration_server.as_deref(),
        Some("setup-target-a"),
        "changing the sidebar must not retarget an open migration dialog"
    );
    harness.get_by_label("Cancel").click();
    harness.run_steps(2);

    harness.state_mut().open_presets("setup-target-a");
    harness.state_mut().selected = Some("setup-target-b".to_string());
    harness.run_steps(2);
    harness.get_by_label("Apply SMP").click();
    harness.run_steps(2);
    let props_a = Properties::load(&dir_a);
    let props_b = Properties::load(&dir_b);
    assert_eq!(props_a.get_or("gamemode", ""), "survival");
    assert_eq!(props_b.get_or("gamemode", ""), "");

    harness.state_mut().open_multiworld("setup-target-a");
    harness.run_steps(2);
    harness.get_by_label("Set up worlds").click();
    harness.run_steps(2);
    assert_eq!(
        harness
            .state()
            .server_ui
            .get("setup-target-a")
            .map(|ui| ui.world_commands.len())
            .unwrap_or(0),
        2,
        "the multiworld queue belongs to the dialog's server"
    );
    assert!(harness
        .state()
        .server_ui
        .get("setup-target-b")
        .map(|ui| ui.world_commands.is_empty())
        .unwrap_or(true));
}

#[test]
fn multiworld_uses_the_unsaved_settings_version() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("migration-draft");
    fs::create_dir_all(dir.join("plugins")).unwrap();
    write_plugin_jar(&dir.join("plugins/Multiverse-Core-5.8.2.jar"));
    let mut cfg = server_config("migration-draft", "Draft Server", &dir);
    cfg.software = "Paper".to_string();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg.clone()]);
    let mut draft = cfg;
    draft.version = "1.21.5".to_string();
    app.server_ui
        .entry("migration-draft".to_string())
        .or_default()
        .draft = Some(draft);
    app.start_multiworld_setup(
        "migration-draft",
        vec![crafthost::multiworld::WorldSpec::new(
            "arena",
            crafthost::multiworld::WorldEnvironment::Normal,
        )
        .unwrap()],
    );
    assert_eq!(
        app.cfg.find("migration-draft").unwrap().version,
        "1.21.5",
        "the job must use the version the user sees in Settings"
    );
    assert_eq!(
        app.server_ui.get("migration-draft").map(|state| state
            .world_commands
            .iter()
            .map(|command| command.command.clone())
            .collect::<Vec<_>>()),
        Some(vec!["mv create arena normal".to_string()])
    );
}

#[test]
fn unknown_loader_migration_requires_an_explicit_acknowledgement() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("unknown-loader");
    let mut cfg = server_config("unknown-loader", "Spigot server", &dir);
    cfg.software = "Spigot".to_string();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.open_migration("unknown-loader");
    let mut harness = harness(app);

    assert!(
        harness.get_by_label("Switch server").is_disabled(),
        "an unsupported loader must not be migrated by default"
    );
    assert!(
        harness
            .query_by_label("I understand and want to replace the loader jar")
            .is_some(),
        "the dialog must require an explicit loader-replacement confirmation"
    );
    harness
        .get_by_label("I understand and want to replace the loader jar")
        .click();
    harness.run_steps(2);
    assert!(harness.state().migration.acknowledge_loader);
    assert!(
        !harness.get_by_label("Switch server").is_disabled(),
        "confirmation should enable migration"
    );

    // The same check is enforced outside the dialog: a programmatic call
    // without the acknowledgement must not replace a Forge jar.
    harness.state_mut().migration.acknowledge_loader = false;
    let before = harness.state().jobs.len();
    harness.state_mut().migrate_server(
        "unknown-loader",
        "1.21.4".to_string(),
        crafthost::migration::Software::Vanilla,
    );
    assert_eq!(
        harness.state().jobs.len(),
        before,
        "an unacknowledged loader migration must not start"
    );
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.error && toast.text.contains("Confirm the loader replacement")),
        "the refusal should explain the missing confirmation"
    );
}

#[test]
fn properties_save_is_blocked_during_a_background_job() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("props-job");
    let cfg = server_config("props-job", "Properties job", &dir);
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.jobs.push(running_job(
        Some("props-job"),
        Some(&dir),
        JobKind::Migration {
            server_id: "props-job".to_string(),
            version: "1.21.4".to_string(),
            software: "Vanilla".to_string(),
            jar: "server.jar".to_string(),
            cancel: Default::default(),
            report: Default::default(),
        },
    ));
    app.server_ui
        .entry("props-job".to_string())
        .or_default()
        .props
        .set("motd", "Draft during job");
    app.tab = Tab::Settings;
    let mut harness = harness(app);

    harness.get_by_label("Save properties").click();
    harness.run_steps(2);
    assert_eq!(
        Properties::load(&dir).get_or("motd", ""),
        "A Minecraft server",
        "a background job must prevent writing the properties draft"
    );
    assert!(harness
        .state()
        .toasts
        .iter()
        .any(|toast| toast.error && toast.text.contains("before saving server.properties")));
}

#[test]
fn migration_is_refused_while_a_migration_job_is_running() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("migration-guard");
    let cfg = server_config("migration-guard", "Migration guard", &dir);
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.version_list.push(VersionEntry {
        id: "1.21.5".to_string(),
        kind: "release".to_string(),
        url: String::new(),
    });
    let job = running_job(
        Some("migration-guard"),
        Some(&dir),
        JobKind::Migration {
            server_id: "migration-guard".to_string(),
            version: "1.21.5".to_string(),
            software: "Paper".to_string(),
            jar: "server.jar".to_string(),
            cancel: Default::default(),
            report: Default::default(),
        },
    );
    app.jobs.push(job);
    let before = app.jobs.len();
    app.migrate_server(
        "migration-guard",
        "1.21.5".to_string(),
        crafthost::migration::Software::Paper,
    );
    assert_eq!(app.jobs.len(), before, "no second migration may start");
    assert!(
        !app.can_close(),
        "closing during a migration could interrupt the jar swap"
    );
    assert!(
        app.toasts
            .iter()
            .any(|toast| toast.error && toast.text.contains("Wait for the running background job")),
        "the refusal should explain why: {:?}",
        app.toasts
            .iter()
            .map(|toast| &toast.text)
            .collect::<Vec<_>>()
    );
}

#[test]
fn multiworld_setup_queues_world_commands_for_a_paper_server() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("multiworld");
    fs::create_dir_all(dir.join("plugins")).unwrap();
    write_plugin_jar(&dir.join("plugins/Multiverse-Core-5.8.2.jar"));
    let mut cfg = server_config("multiworld", "Paper Worlds", &dir);
    cfg.software = "Paper".to_string();

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.tab = Tab::Settings;
    let mut harness = harness(app);
    harness.get_by_label("Multiworld").click();
    harness.run_steps(2);
    assert_eq!(harness.state().multiworld.worlds.len(), 2);

    assert!(harness.query_by_label("Multiworld setup").is_some());
    assert!(harness.query_by_label("Worlds to create").is_some());
    assert!(harness
        .query_by_label("Multiverse-Core detected in plugins/.")
        .is_some());
    harness.get_by_label("Set up worlds").click();
    harness.run_steps(2);

    assert!(!harness.state().show_multiworld);
    assert!(
        harness.state().jobs.is_empty(),
        "the plugin is already installed"
    );
    let pending: Vec<String> = harness
        .state()
        .server_ui
        .get("multiworld")
        .expect("server ui")
        .world_commands
        .iter()
        .map(|command| command.command.clone())
        .collect();
    assert_eq!(
        pending,
        vec![
            "mv create pvp normal".to_string(),
            "mv create creative normal".to_string()
        ]
    );
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("Crafthost will create pvp, creative")),
        "the queued worlds should be confirmed"
    );

    // A second setup pass must append to the queue, not replace worlds that have
    // not been created yet.
    harness.state_mut().open_multiworld("multiworld");
    harness.run_steps(2);
    replace_text(&mut harness, "New world name", "arena");
    harness.get_by_label("Add world").click();
    harness.run_steps(2);
    harness.get_by_label("Set up worlds").click();
    harness.run_steps(2);
    let pending: Vec<String> = harness
        .state()
        .server_ui
        .get("multiworld")
        .expect("server ui")
        .world_commands
        .iter()
        .map(|command| command.command.clone())
        .collect();
    assert_eq!(
        pending,
        vec![
            "mv create pvp normal".to_string(),
            "mv create creative normal".to_string(),
            "mv create arena normal".to_string()
        ],
        "a later setup must append new worlds instead of erasing the queue"
    );
}

#[test]
fn multiworld_confirms_world_results_and_retries_failures() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("multiworld-confirm");
    fs::create_dir_all(dir.join("plugins")).unwrap();
    write_plugin_jar(&dir.join("plugins/Multiverse-Core-5.8.2.jar"));
    let mut cfg = server_config("multiworld-confirm", "Multiworld confirm", &dir);
    cfg.software = "Paper".to_string();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.tab = Tab::Settings;
    app.open_multiworld("multiworld-confirm");
    let mut harness = harness(app);

    harness.get_by_label("Set up worlds").click();
    harness.run_steps(2);
    // Fill the visible console cache first: the result cursor must still find a
    // line that arrives after the cache has stopped growing.
    let after_seq = {
        let runtime = harness.state_mut().runtime("multiworld-confirm");
        runtime.shared.lock().status = Status::Running;
        runtime.shared.bump();
        for i in 0..1_300 {
            runtime
                .shared
                .push(LogKind::Info, format!("filler line {i}"));
        }
        runtime.last_log_seq()
    };
    {
        let state = harness
            .state_mut()
            .server_ui
            .get_mut("multiworld-confirm")
            .expect("server ui");
        assert_eq!(state.world_commands.len(), 2);
        state.world_commands[0].state = WorldCommandState::Sent;
        state.world_commands[0].sent_at = Some(0.0);
        state.world_commands[0].after_seq = after_seq;
    }
    {
        let runtime = harness.state_mut().runtime("multiworld-confirm");
        runtime.shared.push(
            LogKind::Info,
            "[12:00:00] [Server thread/INFO]: [Multiverse-Core] World 'pvp' created!",
        );
    }
    harness.run_steps(2);
    let state = harness
        .state()
        .server_ui
        .get("multiworld-confirm")
        .expect("server ui");
    assert_eq!(state.world_commands[0].state, WorldCommandState::Created);
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| !toast.error && toast.text.contains("created world 'pvp'")),
        "successful world creation must be confirmed: {:?}",
        harness
            .state()
            .toasts
            .iter()
            .map(|toast| &toast.text)
            .collect::<Vec<_>>()
    );

    {
        let state = harness
            .state_mut()
            .server_ui
            .get_mut("multiworld-confirm")
            .expect("server ui");
        state.world_commands[1].state = WorldCommandState::Sent;
        state.world_commands[1].sent_at = Some(0.0);
        state.world_commands[1].after_seq = 0;
    }
    {
        let runtime = harness.state_mut().runtime("multiworld-confirm");
        runtime.shared.push(
            LogKind::Warn,
            "[12:00:01] [Server thread/INFO]: World 'creative' already exists!",
        );
    }
    harness.run_steps(2);
    let state = harness
        .state()
        .server_ui
        .get("multiworld-confirm")
        .expect("server ui");
    assert_eq!(
        state.world_commands[1].state,
        WorldCommandState::AlreadyPresent,
        "an existing world meets the setup goal and must not be a dead-end failure"
    );
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| !toast.error && toast.text.contains("already exists")),
        "an existing world should be reported as an informational outcome"
    );
    assert!(
        harness
            .query_by_label(
                "Multiworld: created: pvp - already present: creative. Commands run after the server reports ready."
            )
            .is_some(),
        "the durable status must name both the created and already-present worlds"
    );
    assert!(
        harness.query_by_label("Retry failed").is_none(),
        "an already-present world must not offer a retry that can only fail again"
    );

    // No reply must become a visible failure instead of a forever-pending row.
    let after_seq = harness
        .state()
        .runtimes
        .get("multiworld-confirm")
        .map(|runtime| runtime.last_log_seq())
        .unwrap_or(0);
    {
        let state = harness
            .state_mut()
            .server_ui
            .get_mut("multiworld-confirm")
            .expect("server ui");
        state.world_commands[1].state = WorldCommandState::Sent;
        state.world_commands[1].sent_at = Some(-1000.0);
        state.world_commands[1].after_seq = after_seq;
    }
    harness.run_steps(2);
    let state = harness
        .state()
        .server_ui
        .get("multiworld-confirm")
        .expect("server ui");
    assert!(
        matches!(state.world_commands[1].state, WorldCommandState::Failed(_)),
        "a command with no reply must time out visibly: {:?}",
        state.world_commands[1].state
    );
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.error && toast.text.contains("within 5 minutes")),
        "the timeout should explain itself"
    );
    assert!(
        harness
            .query_by_label(
                "Multiworld failed: creative (no response from Multiverse after 5 minutes)."
            )
            .is_some(),
        "the timeout reason must remain visible after the toast expires"
    );
    harness.get_by_label("Retry failed").click();
    harness.run_steps(2);
    let state = harness
        .state()
        .server_ui
        .get("multiworld-confirm")
        .expect("server ui");
    assert_eq!(
        state.world_commands[1].state,
        WorldCommandState::Queued,
        "retry should put a timed-out world back in the queue"
    );
    assert!(harness.query_by_label("Retry failed").is_none());

    // A stop while waiting must not leave a Sent row blocking later commands.
    let after_seq = {
        let runtime = harness.state_mut().runtime("multiworld-confirm");
        let seq = runtime.last_log_seq();
        runtime.shared.lock().status = Status::Stopped;
        runtime.shared.bump();
        seq
    };
    {
        let state = harness
            .state_mut()
            .server_ui
            .get_mut("multiworld-confirm")
            .expect("server ui");
        state.world_commands[1].state = WorldCommandState::Sent;
        state.world_commands[1].sent_at = Some(0.0);
        state.world_commands[1].after_seq = after_seq;
    }
    harness.run_steps(2);
    let state = harness
        .state()
        .server_ui
        .get("multiworld-confirm")
        .expect("server ui");
    match &state.world_commands[1].state {
        WorldCommandState::Failed(reason) => assert!(reason.contains("server stopped")),
        other => panic!("a stopped server must not leave a Sent command: {other:?}"),
    }

    // A result that arrived just before the stop must still win over the
    // stopped-server fallback.
    let after_seq = {
        let runtime = harness.state_mut().runtime("multiworld-confirm");
        let seq = runtime.last_log_seq();
        // Make the echo line part of the command window even though this test
        // does not exercise the real send path here.
        runtime
            .shared
            .push(LogKind::Command, "> mv create creative normal");
        seq
    };
    {
        let state = harness
            .state_mut()
            .server_ui
            .get_mut("multiworld-confirm")
            .expect("server ui");
        state.world_commands[1].state = WorldCommandState::Sent;
        state.world_commands[1].sent_at = Some(0.0);
        state.world_commands[1].after_seq = after_seq;
    }
    {
        let runtime = harness.state_mut().runtime("multiworld-confirm");
        runtime.shared.push(
            LogKind::Info,
            "[12:00:02] [Server thread/INFO]: [Multiverse-Core] World 'creative' created!",
        );
        runtime.shared.lock().status = Status::Stopped;
        runtime.shared.bump();
    }
    harness.run_steps(2);
    let state = harness
        .state()
        .server_ui
        .get("multiworld-confirm")
        .expect("server ui");
    assert_eq!(
        state.world_commands[1].state,
        WorldCommandState::Created,
        "a success already in the log must not be reported as a stop failure"
    );
}

#[test]
fn multiworld_send_path_records_the_command_and_result_window() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("multiworld-send");
    fs::create_dir_all(dir.join("plugins")).unwrap();
    write_plugin_jar(&dir.join("plugins/Multiverse-Core-5.8.2.jar"));
    let mut cfg = server_config("multiworld-send", "Multiworld send", &dir);
    cfg.software = "Paper".to_string();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.tab = Tab::Settings;
    app.open_multiworld("multiworld-send");
    let mut harness = harness(app);

    harness.get_by_label("Set up worlds").click();
    harness.run_steps(2);

    let sent = Arc::new(Mutex::new(Vec::new()));
    {
        let runtime = harness.state_mut().runtime("multiworld-send");
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
        drop(inner);
        runtime.shared.bump();
    }
    harness.run_steps(2);

    let state = harness
        .state()
        .server_ui
        .get("multiworld-send")
        .expect("server ui");
    assert_eq!(
        state.world_commands[0].state,
        WorldCommandState::Sent,
        "the first queued world should be delivered by the real flush path"
    );
    assert_eq!(
        String::from_utf8(sent.lock().unwrap_or_else(|e| e.into_inner()).clone()).unwrap(),
        "mv create pvp normal\n"
    );
    let after_seq = state.world_commands[0].after_seq;
    assert!(
        after_seq
            <= harness
                .state_mut()
                .runtime("multiworld-send")
                .last_log_seq(),
        "the result window must start at the send point"
    );
    // Age only the clock window: if the result is missed, the next tick must
    // take the timeout branch, so Created also proves timeout was bypassed.
    {
        let state = harness
            .state_mut()
            .server_ui
            .get_mut("multiworld-send")
            .expect("server ui");
        state.world_commands[0].sent_at = Some(-1000.0);
    }

    {
        let runtime = harness.state_mut().runtime("multiworld-send");
        // The result arrives only after the ordinary 6,000-line buffer has
        // already discarded the echo and every line around it.
        for i in 0..6_001 {
            // Even result-shaped noise must not displace the reply that comes
            // after the ordinary buffer bound.
            runtime
                .shared
                .push(LogKind::Info, format!("World 'churn{i}' created!"));
        }
        runtime.shared.push(
            LogKind::Info,
            "[12:00:00] [Server thread/INFO]: [Multiverse-Core] World 'pvp' created!",
        );
        // Churn after the reply too: the ordinary buffer would now have
        // evicted the created line, so the command capture is what saves it.
        for i in 0..6_001 {
            runtime
                .shared
                .push(LogKind::Info, format!("World 'after{i}' created!"));
        }
    }
    harness.run_steps(2);
    let state = harness
        .state()
        .server_ui
        .get("multiworld-send")
        .expect("server ui");
    assert_eq!(
        state.world_commands[0].state,
        WorldCommandState::Created,
        "a result read through the send path's window must create the world"
    );
    assert!(
        harness
            .query_by_label(
                "Multiworld: 1 queued - created: pvp. Commands run after the server reports ready."
            )
            .is_some(),
        "the durable status must name created worlds, not only count them"
    );
    assert!(
        !harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("within 5 minutes")),
        "a churned-away result must never surface as a timeout"
    );

    harness.get_by_label("Clear results").click();
    harness.run_steps(2);
    let state = harness
        .state()
        .server_ui
        .get("multiworld-send")
        .expect("server ui");
    assert_eq!(
        state.world_commands.len(),
        1,
        "clearing results must keep the still-queued world"
    );
    assert_eq!(state.world_commands[0].state, WorldCommandState::Queued);
    assert!(
        harness.query_by_label("Cancel queued").is_none(),
        "queued worlds must not be discardable by one unconfirmed click"
    );
    let state = harness
        .state()
        .server_ui
        .get("multiworld-send")
        .expect("server ui");
    assert_eq!(
        state.world_commands.len(),
        1,
        "the remaining queued world must stay pending"
    );
}

#[test]
fn multiworld_command_missing_survives_an_intervening_console_command() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("multiworld-missing");
    fs::create_dir_all(dir.join("plugins")).unwrap();
    write_plugin_jar(&dir.join("plugins/Multiverse-Core-5.8.2.jar"));
    let mut cfg = server_config("multiworld-missing", "Multiworld missing", &dir);
    cfg.software = "Paper".to_string();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.tab = Tab::Settings;
    app.open_multiworld("multiworld-missing");
    let mut harness = harness(app);

    harness.get_by_label("Set up worlds").click();
    harness.run_steps(2);
    let sent = Arc::new(Mutex::new(Vec::new()));
    {
        let runtime = harness.state_mut().runtime("multiworld-missing");
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
        drop(inner);
        runtime.shared.bump();
    }
    harness.run_steps(2);

    let sent_at = {
        let state = harness
            .state()
            .server_ui
            .get("multiworld-missing")
            .expect("server ui");
        assert_eq!(state.world_commands[0].state, WorldCommandState::Sent);
        state.world_commands[0].sent_at.expect("send timestamp")
    };

    {
        let runtime = harness.state_mut().runtime("multiworld-missing");
        // The user's command echo lands after our /mv echo and before the
        // server answers the /mv command.
        runtime.shared.push(LogKind::Command, "> time set day");
        runtime.shared.push(
            LogKind::Warn,
            "Unknown or incomplete command, see below for error",
        );
    }
    harness.run_steps(2);

    let state = harness
        .state()
        .server_ui
        .get("multiworld-missing")
        .expect("server ui");
    match &state.world_commands[0].state {
        WorldCommandState::Failed(reason) => assert!(
            reason.contains("/mv command was not recognized"),
            "the missing-command reason should be actionable: {reason}"
        ),
        other => panic!("the intervening command hid the missing /mv: {other:?}"),
    }
    assert!(
        harness.state().now - sent_at < 5.0,
        "the missing command must resolve before the five-minute timeout"
    );
    assert!(
        !harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("within 5 minutes")),
        "the bogus timeout must not be reported"
    );
}

#[test]
fn multiworld_command_missing_wins_after_plugin_banner() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("multiworld-loaded");
    fs::create_dir_all(dir.join("plugins")).unwrap();
    write_plugin_jar(&dir.join("plugins/Multiverse-Core-5.8.2.jar"));
    let mut cfg = server_config("multiworld-loaded", "Multiworld loaded", &dir);
    cfg.software = "Paper".to_string();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.tab = Tab::Settings;
    app.open_multiworld("multiworld-loaded");
    let mut harness = harness(app);

    harness.get_by_label("Set up worlds").click();
    harness.run_steps(2);
    let sent = Arc::new(Mutex::new(Vec::new()));
    {
        let runtime = harness.state_mut().runtime("multiworld-loaded");
        runtime.shared.push(
            LogKind::Info,
            "[Server thread/INFO]: [Multiverse-Core] Enabling Multiverse-Core v5",
        );
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
        drop(inner);
        runtime.shared.bump();
    }
    harness.run_steps(2);
    let sent_at = {
        let state = harness
            .state()
            .server_ui
            .get("multiworld-loaded")
            .expect("server ui");
        assert_eq!(state.world_commands[0].state, WorldCommandState::Sent);
        state.world_commands[0].sent_at.expect("send timestamp")
    };

    {
        let runtime = harness.state_mut().runtime("multiworld-loaded");
        runtime.shared.push(LogKind::Command, "> bad user command");
        runtime.shared.push(
            LogKind::Warn,
            "Unknown or incomplete command, see below for error",
        );
    }
    harness.run_steps(2);
    let state = harness
        .state()
        .server_ui
        .get("multiworld-loaded")
        .expect("server ui");
    match &state.world_commands[0].state {
        WorldCommandState::Failed(reason) => assert!(
            reason.contains("/mv command was not recognized"),
            "the plugin banner must not hide the missing-command reason: {reason}"
        ),
        other => panic!("the plugin banner hid the missing /mv: {other:?}"),
    }
    assert!(
        harness.state().now - sent_at < 5.0,
        "the missing command must resolve before the five-minute timeout"
    );
    assert!(
        !harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("within 5 minutes")),
        "the bogus timeout must not be reported after the plugin banner"
    );
}

#[test]
fn multiworld_requires_paper_instead_of_queueing_vanilla_commands() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("multiworld-vanilla");
    let cfg = server_config("multiworld-vanilla", "Vanilla multiworld", &dir);
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.open_multiworld("multiworld-vanilla");
    let mut harness = harness(app);
    assert!(harness
        .query_by_label("Multiworld requires Paper so plugins can load. Switch the server with Version migration first.")
        .is_some());
    let button = harness.get_by_label("Set up worlds");
    assert!(button.is_disabled(), "Vanilla setup must be disabled");
    harness.get_by_label("Cancel").click();
    harness.run_steps(2);
    assert!(
        harness
            .state()
            .server_ui
            .get("multiworld-vanilla")
            .map(|ui| ui.world_commands.is_empty())
            .unwrap_or(true),
        "no Multiverse command may be queued for Vanilla"
    );
}

#[test]
fn join_server_launches_the_selected_prism_instance_and_remembers_it() {
    let _guard = serial();
    let _scratch = scratch();

    struct EnvGuard(&'static str);
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            std::env::remove_var(self.0);
        }
    }

    let dir = server_dir("join-test");
    let mut props = Properties::load(&dir);
    props.set("server-port", "25666");
    props.set("server-ip", "192.168.1.20");
    props.save(&dir).unwrap();
    fs::write(dir.join("server.jar"), b"test server").unwrap();
    fs::remove_file(dir.join("eula.txt")).unwrap();

    let prism_root = ui_root().join("fake-prism-data");
    let instance = prism_root.join("instances").join("Test 1.21.4");
    fs::create_dir_all(&instance).unwrap();
    fs::write(instance.join("instance.cfg"), "name=Test Instance\n").unwrap();
    fs::write(
        instance.join("mmc-pack.json"),
        r#"{"components":[{"uid":"net.minecraft","version":"1.21.4"}]}"#,
    )
    .unwrap();
    let prism_launcher = ui_root().join("fake-prism-launcher.exe");
    fs::write(&prism_launcher, b"test launcher").unwrap();

    let _prism_launcher = EnvGuard("CRAFTHOST_PRISM_LAUNCHER");
    let _prism_data = EnvGuard("CRAFTHOST_PRISM_DATA");
    let _multimc_launcher = EnvGuard("CRAFTHOST_MULTIMC_LAUNCHER");
    let _multimc_data = EnvGuard("CRAFTHOST_MULTIMC_DATA");
    std::env::set_var("CRAFTHOST_PRISM_LAUNCHER", &prism_launcher);
    std::env::set_var("CRAFTHOST_PRISM_DATA", &prism_root);
    std::env::set_var("CRAFTHOST_MULTIMC_LAUNCHER", &prism_launcher);
    std::env::set_var("CRAFTHOST_MULTIMC_DATA", &prism_root);

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config("join-test", "Join test", &dir)]);
    let runtime = app.runtime("join-test");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    let launched = Arc::new(Mutex::new(Vec::new()));
    let recorded = launched.clone();
    app.join_opener = Arc::new(move |plan| {
        recorded.lock().unwrap().push(plan.clone());
        Ok(())
    });
    let mut harness = harness(app);

    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    assert!(harness.state().join.open, "join dialog should open");
    // This scenario is the explicit Prism/MultiMC path. Crafthost's own client
    // is the default, so the test selects the detected launcher first.
    harness.state_mut().join.source = JoinSource::Launcher;
    harness.run_steps(1);
    assert!(
        harness.query_by_label("192.168.1.20:25666").is_some(),
        "the join dialog should show the address players can use"
    );
    assert!(
        harness
            .query_by_role_and_label(egui::accesskit::Role::ComboBox, "Launcher")
            .is_some(),
        "the launcher picker needs its visible label as its accessible name"
    );
    assert!(
        harness
            .query_by_role_and_label(egui::accesskit::Role::ComboBox, "Instance")
            .is_some(),
        "the instance picker needs its visible label as its accessible name"
    );
    snapshot(&mut harness, "16-join-dialog");

    harness.get_by_label("Test join now").click();
    harness.run_steps(1);
    let plans = launched.lock().unwrap();
    assert_eq!(plans.len(), 1, "one launcher process should be planned");
    assert_eq!(
        plans[0].args,
        vec![
            "--dir".to_string(),
            prism_root.to_string_lossy().to_string(),
            "--launch".to_string(),
            "Test 1.21.4".to_string(),
            "--server".to_string(),
            "192.168.1.20:25666".to_string(),
        ]
    );
    assert_eq!(
        harness.state().cfg.find("join-test").unwrap().join_instance,
        "Test 1.21.4"
    );
    assert_eq!(
        harness.state().cfg.find("join-test").unwrap().join_launcher,
        "prism"
    );
    let persisted = AppConfig::load();
    let persisted = persisted.find("join-test").expect("saved join target");
    assert_eq!(persisted.join_launcher, "prism");
    assert_eq!(persisted.join_instance, "Test 1.21.4");
    drop(plans);
    launched.lock().unwrap().clear();

    // The picker is only shown when several launchers are found, and choosing
    // one must reach both the launch plan and the saved config.
    harness.state_mut().open_join("join-test");
    harness.run_steps(2);
    harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Launcher")
        .click();
    harness.run_steps(2);
    harness
        .get_all_by_label("MultiMC")
        .last()
        .expect("detected MultiMC should be offered")
        .click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().join.selected_client,
        1,
        "the launcher picker should update the selected client"
    );
    harness.get_by_label("Test join now").click();
    harness.run_steps(1);
    assert_eq!(
        harness.state().cfg.find("join-test").unwrap().join_launcher,
        "multimc"
    );
    assert_eq!(launched.lock().unwrap().len(), 1);
    launched.lock().unwrap().clear();

    // Start & join goes through the real dialog button, asks for the EULA, and
    // waits for Running instead of opening a client against a dead port.
    {
        let runtime = harness.state_mut().runtime("join-test");
        runtime.shared.lock().status = Status::Stopped;
        runtime.cache.status = Status::Stopped;
    }
    harness.state_mut().open_join("join-test");
    harness.run_steps(2);
    harness.get_by_label("Start & test join").click();
    harness.run_steps(1);
    assert_eq!(
        harness.state().eula_prompt.as_deref(),
        Some("join-test"),
        "the first start should ask for the EULA"
    );
    assert!(
        harness.state().join.pending,
        "join should wait for readiness"
    );
    assert!(
        launched.lock().unwrap().is_empty(),
        "no client may open before the server is ready"
    );
    harness
        .get_by_label("I have read and accept the Minecraft End User License Agreement")
        .click();
    harness.run_steps(1);
    harness.get_by_label("Accept and start").click();
    harness.run_steps(1);
    assert!(harness.state().eula_prompt.is_none());
    assert!(
        dir.join("eula.txt").is_file(),
        "accepting through the dialog should write eula.txt"
    );
    {
        let runtime = harness.state_mut().runtime("join-test");
        runtime.shared.lock().status = Status::Starting;
        runtime.cache.status = Status::Starting;
    }
    harness.run_steps(1);
    harness.state_mut().refresh_join();
    assert!(
        harness.state().join.pending,
        "refreshing discovery must not cancel the pending join"
    );
    {
        let runtime = harness.state_mut().runtime("join-test");
        runtime.shared.lock().status = Status::Running;
        runtime.cache.status = Status::Running;
    }
    harness.run_steps(1);
    assert_eq!(launched.lock().unwrap().len(), 1);
    assert!(
        harness.state().join.open,
        "the Test join tab stays open after joining"
    );

    // An EULA answer must not throw away the join intent. The client opens
    // after the accepted server actually starts.
    launched.lock().unwrap().clear();
    {
        let runtime = harness.state_mut().runtime("join-test");
        runtime.shared.lock().status = Status::Stopped;
        runtime.cache.status = Status::Stopped;
    }
    harness.state_mut().join.open = true;
    harness.state_mut().eula_prompt = Some("join-test".to_string());
    harness.state_mut().start_server_and_join("join-test");
    assert!(
        harness.state().join.pending,
        "the join intent should survive the EULA prompt"
    );
    assert!(harness
        .state()
        .join
        .error
        .as_deref()
        .is_some_and(|error| error.contains("EULA")));
    harness.state_mut().eula_prompt = None;
    {
        let runtime = harness.state_mut().runtime("join-test");
        runtime.shared.lock().status = Status::Starting;
        runtime.cache.status = Status::Starting;
    }
    harness.run_steps(1);
    assert!(launched.lock().unwrap().is_empty());
    {
        let runtime = harness.state_mut().runtime("join-test");
        runtime.shared.lock().status = Status::Running;
        runtime.cache.status = Status::Running;
    }
    harness.run_steps(1);
    assert_eq!(
        launched.lock().unwrap().len(),
        1,
        "the client should open after the accepted server starts"
    );

    // The same real app path must bracket IPv6 and keep the configured port.
    props.set("server-ip", "::1");
    props.save(&dir).unwrap();
    assert_eq!(
        harness.state().join_address("join-test").as_deref(),
        Some("[::1]:25666")
    );
}

#[test]
fn test_join_offers_the_servers_versions_and_states_offline_mode_up_front() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("join-versions");
    let mut props = Properties::load(&dir);
    props.set("server-port", "25565");
    props.set("online-mode", "false");
    props.save(&dir).unwrap();
    fs::write(dir.join("server.jar"), b"test server").unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config("join-versions", "Versions", &dir)]);
    let runtime = app.runtime("join-versions");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);

    assert_eq!(
        harness.state().join.version,
        "1.21.4",
        "the server's own version should be selected without another launcher"
    );
    assert!(
        harness
            .query_by_role_and_label(egui::accesskit::Role::ComboBox, "Minecraft version")
            .is_some(),
        "the version picker must exist even with no third-party launcher installed"
    );
    harness.get_by_label(
        "This server allows offline players (online-mode=false), so Crafthost joins as CrafthostTest without a Microsoft account.",
    );
    harness.get_by_label("Test join now");
    snapshot(&mut harness, "32-join-test-client");
}

fn assert_join_two_column_layout(harness: &Harness<'_, App>) {
    let address = bounds(harness, "Server address");
    let test_client = bounds(harness, "Test client");
    let invite = bounds(harness, "Invite friends");
    let manual = bounds(harness, "Manual path");
    let action = bounds(harness, "Test join now");
    let client = combo_bounds(harness, "Client");

    assert!(
        address.1 < test_client.1,
        "Test client must sit under Server address: {address:?} vs {test_client:?}"
    );
    assert!(
        invite.1 < manual.1,
        "Manual path must sit under Invite friends: {invite:?} vs {manual:?}"
    );
    assert!(
        address.0 < invite.0,
        "Server address must stay in the left column: {address:?} vs {invite:?}"
    );
    assert!(
        test_client.0 < manual.0,
        "Test client must stay in the left column: {test_client:?} vs {manual:?}"
    );
    assert!(
        action.2 < invite.0,
        "the launch action must not overlap the right column: {action:?} vs {invite:?}"
    );
    assert!(
        client.2 < invite.0,
        "the client picker must not overlap the right column: {client:?} vs {invite:?}"
    );
    assert!(
        action.0 > test_client.0 && action.3 < client.1,
        "the launch action must sit in the Test client card head above its picker: \
         action {action:?}, header {test_client:?}, picker {client:?}"
    );
}

#[test]
fn test_join_two_column_layout_keeps_cards_and_launch_action_in_place() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("join-two-column");
    let mut props = Properties::load(&dir);
    props.set("server-port", "25565");
    props.set("online-mode", "false");
    props.save(&dir).unwrap();
    fs::write(dir.join("server.jar"), b"test server").unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("join-two-column", "Two columns", &dir)],
    );
    let runtime = app.runtime("join-two-column");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    assert_join_two_column_layout(&harness);
    assert_inside(
        "join",
        "launch action",
        bounds(&harness, "Test join now"),
        screen(),
    );
    let image = render(&mut harness);
    let edge = rightmost_card_pixel(&image, 460);
    assert!(
        edge as f32 >= WIDTH - 25.0,
        "the right card must fill the panel at 1280: edge {edge}, window {WIDTH}"
    );

    // The stopped-state action uses the same card head.
    {
        let runtime = harness.state_mut().runtime("join-two-column");
        runtime.shared.lock().status = Status::Stopped;
        runtime.cache.status = Status::Stopped;
    }
    harness.state_mut().open_join("join-two-column");
    harness.run_steps(2);
    let start = bounds(&harness, "Start & test join");
    let client = combo_bounds(&harness, "Client");
    assert!(
        start.3 < client.1,
        "Start & test join must sit above the client picker: {start:?} vs {client:?}"
    );
    snapshot(&mut harness, "36-join-stopped");

    // The same split and in-card action must fit the app's minimum window.
    let mut small_app = make_app(
        &egui::Context::default(),
        vec![server_config("join-two-column", "Two columns", &dir)],
    );
    let runtime = small_app.runtime("join-two-column");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    let mut small = harness_sized(small_app, egui::vec2(1020.0, 640.0));
    small.get_by_label("Test join").click();
    small.run_steps(2);
    assert_join_two_column_layout(&small);
    let version_label = small
        .get_by_role_and_label(egui::accesskit::Role::Label, "Minecraft version")
        .raw_bounds()
        .expect("version label bounds");
    let invite = bounds(&small, "Invite friends");
    assert!(
        (version_label.x1 as f32) < invite.0,
        "the version label must stay in the left card at 1020: {version_label:?} vs {invite:?}"
    );
    let image = snapshot_sized(&mut small, "35-join-min", 1020, 640);
    assert_two_card_columns(&image, 460, 1020);
    let edge = rightmost_card_pixel(&image, 460);
    assert!(
        edge as f32 >= 1020.0 - 30.0,
        "the right card must fill the panel at the minimum window: edge {edge}, window 1020"
    );

    // The widest supported layout must use the panel as well.
    let mut wide_app = make_app(
        &egui::Context::default(),
        vec![server_config("join-two-column", "Two columns", &dir)],
    );
    let runtime = wide_app.runtime("join-two-column");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    let mut wide = harness_sized(wide_app, egui::vec2(1440.0, 900.0));
    wide.get_by_label("Test join").click();
    wide.run_steps(2);
    assert_join_two_column_layout(&wide);
    let image = snapshot_sized(&mut wide, "34-join-wide", 1440, 900);
    let edge = rightmost_card_pixel(&image, 460);
    assert!(
        edge as f32 >= 1440.0 - 25.0,
        "the right card must fill the panel at 1440: edge {edge}, window 1440"
    );
}

fn assert_action_leaves_on_source_change(harness: &mut Harness<'_, App>, label: &str) {
    assert!(
        harness.query_by_label(label).is_some(),
        "{label} must start shown"
    );
    harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Client")
        .click();
    harness.run_steps(2);
    let custom = harness
        .query_by_label("Your client - set it in Crafthost settings")
        .or_else(|| harness.query_by_label("Your configured client"))
        .expect("the Client popup must offer a non-launchable custom client");
    custom.click();
    harness.run_steps(1);
    assert!(
        harness.query_by_label(label).is_none(),
        "{label} must use this frame's source selection, not the previous frame's"
    );
}

fn assert_action_leaves_on_version_change(harness: &mut Harness<'_, App>, label: &str) {
    assert!(
        harness.query_by_label(label).is_some(),
        "{label} must start shown for the launchable version"
    );
    harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Minecraft version")
        .click();
    harness.run_steps(2);
    harness.get_by_label("1.5.2 - download needed").click();
    harness.run_steps(1);
    assert!(
        harness.query_by_label(label).is_none(),
        "{label} must use this frame's version, not the previous frame's"
    );
}

fn assert_action_leaves_on_launcher_change(harness: &mut Harness<'_, App>, label: &str) {
    assert!(
        harness.query_by_label(label).is_some(),
        "{label} must start shown for a launchable instance"
    );
    harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Launcher")
        .click();
    harness.run_steps(2);
    harness
        .get_all_by_label("MultiMC")
        .last()
        .expect("the launcher popup must offer MultiMC")
        .click();
    harness.run_steps(1);
    assert!(
        harness.query_by_label(label).is_none(),
        "{label} must use this frame's launcher, not the previous frame's"
    );
}

#[test]
fn test_join_launch_action_follows_the_client_selection_in_the_same_frame() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("join-same-frame-action");
    let mut props = Properties::load(&dir);
    props.set("server-port", "25565");
    props.set("online-mode", "false");
    props.save(&dir).unwrap();
    fs::write(dir.join("server.jar"), b"test server").unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("join-same-frame-action", "Same frame", &dir)],
    );
    app.cfg.join_client_path.clear();
    let runtime = app.runtime("join-same-frame-action");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    app.open_join("join-same-frame-action");
    let mut running = harness(app);
    running.run_steps(2);
    assert_action_leaves_on_source_change(&mut running, "Test join now");

    // A fresh app avoids carrying the first popup's focus into the stopped
    // case, so both server states prove the same-frame rule independently.
    let mut stopped_app = make_app(
        &ctx,
        vec![server_config("join-same-frame-action", "Same frame", &dir)],
    );
    stopped_app.cfg.join_client_path.clear();
    let runtime = stopped_app.runtime("join-same-frame-action");
    runtime.shared.lock().status = Status::Stopped;
    runtime.cache.status = Status::Stopped;
    stopped_app.open_join("join-same-frame-action");
    let mut stopped = harness(stopped_app);
    stopped.run_steps(2);
    assert_action_leaves_on_source_change(&mut stopped, "Start & test join");

    // The same ownership must hold when the version makes the action invalid.
    let mut version_app = make_app(
        &ctx,
        vec![server_config("join-same-frame-action", "Same frame", &dir)],
    );
    version_app.cfg.join_client_path.clear();
    version_app.join_versions_cache.insert(
        ServerFlavor::Vanilla,
        vec!["1.21.4".to_string(), "1.5.2".to_string()],
    );
    let runtime = version_app.runtime("join-same-frame-action");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    version_app.open_join("join-same-frame-action");
    let mut version = harness(version_app);
    version.run_steps(2);
    assert_action_leaves_on_version_change(&mut version, "Test join now");

    // And when switching to a launcher with no instance for the action.
    let mut launcher_app = make_app(
        &ctx,
        vec![server_config("join-same-frame-action", "Same frame", &dir)],
    );
    launcher_app.open_join("join-same-frame-action");
    launcher_app.join.detection = Detection {
        clients: vec![
            Client {
                kind: ClientKind::Prism,
                program: ui_root().join("fake-prism-launcher.exe"),
                root: ui_root().join("fake-prism-data"),
                instances: vec![Instance {
                    id: "Test 1.21.4".to_string(),
                    name: "Test".to_string(),
                    version: Some("1.21.4".to_string()),
                }],
                flatpak_app: None,
            },
            Client {
                kind: ClientKind::MultiMc,
                program: ui_root().join("fake-multimc.exe"),
                root: ui_root().join("fake-multimc-data"),
                instances: Vec::new(),
                flatpak_app: None,
            },
        ],
        official: None,
    };
    launcher_app.join.source = JoinSource::Launcher;
    launcher_app.join.selected_client = 0;
    launcher_app.join.selected_instance = "Test 1.21.4".to_string();
    let runtime = launcher_app.runtime("join-same-frame-action");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    let mut launcher = harness(launcher_app);
    launcher.run_steps(2);
    assert_action_leaves_on_launcher_change(&mut launcher, "Test join now");
}

#[test]
fn test_join_states_an_account_requirement_before_launching() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("join-online-mode");
    let mut props = Properties::load(&dir);
    props.set("server-port", "25565");
    props.set("online-mode", "true");
    props.save(&dir).unwrap();
    fs::write(dir.join("server.jar"), b"test server").unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("join-online-mode", "Online", &dir)],
    );
    let runtime = app.runtime("join-online-mode");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);

    harness.get_by_label(
        "This server has online-mode=true, so it only accepts a signed-in Microsoft account. Crafthost's offline test client cannot join it: use your own client command in settings, or turn online-mode off for a local test.",
    );
    assert!(
        harness.query_by_label("Test join now").is_none(),
        "Crafthost must not offer a launch that cannot be accepted"
    );
}

#[test]
fn test_join_uses_a_detected_client_for_an_online_mode_server_without_settings() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("join-auto-installed");
    let mut props = Properties::load(&dir);
    props.set("server-port", "25666");
    props.set("online-mode", "true");
    props.save(&dir).unwrap();
    fs::write(dir.join("server.jar"), b"test server").unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("join-auto-installed", "Online", &dir)],
    );
    let runtime = app.runtime("join-auto-installed");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    let program = ui_root().join("detected-client").join("Lunar Client.exe");
    fs::create_dir_all(program.parent().unwrap()).unwrap();
    fs::write(&program, b"placeholder").unwrap();
    app.join.installed = vec![InstalledClient {
        kind: InstalledClientKind::Lunar,
        name: "Lunar Client".to_string(),
        program,
        version: Some("1.0".to_string()),
        profile: None,
        join_mode: JoinMode::Direct,
        icon: None,
        source: "test".to_string(),
    }];
    app.join.selected_installed = None;
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);

    assert_eq!(
        harness.state().join.source,
        JoinSource::Installed,
        "an online-mode server must use a detected client by itself"
    );
    assert_eq!(
        harness.state().join.selected_installed.as_deref(),
        Some("lunar")
    );
    assert!(
        harness.query_by_label("Test join now").is_some(),
        "the detected client must offer Test join without a settings change"
    );
}

#[test]
fn test_join_custom_client_uses_the_configured_command_and_placeholders() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("join-custom");
    let mut props = Properties::load(&dir);
    props.set("server-port", "25667");
    props.set("server-ip", "127.0.0.1");
    props.save(&dir).unwrap();
    fs::write(dir.join("server.jar"), b"test server").unwrap();
    let exe = ui_root().join("fake-test-client.exe");
    fs::write(&exe, b"not a real executable").unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config("join-custom", "Custom", &dir)]);
    app.cfg.join_client_path = exe.to_string_lossy().to_string();
    app.cfg.join_client_args =
        "--server {server} --port {port} --version {version} --name {player}".to_string();
    let runtime = app.runtime("join-custom");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    let launched = Arc::new(Mutex::new(Vec::new()));
    let recorded = launched.clone();
    app.join_child_opener = Arc::new(move |plan, dir| {
        recorded.lock().unwrap().push(plan.clone());
        let mut command = if cfg!(windows) {
            let mut command = std::process::Command::new("cmd");
            command.args(["/C", "exit", "0"]);
            command
        } else {
            std::process::Command::new("true")
        };
        let child = command.spawn().expect("placeholder child");
        Ok((child, dir.join("custom.log")))
    });
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().join.source,
        JoinSource::Custom,
        "a configured client is used when Test join opens"
    );
    harness.get_by_label("Test join now").click();
    harness.run_steps(1);
    let plans = launched.lock().unwrap();
    assert_eq!(
        plans.len(),
        1,
        "the configured client should be started once"
    );
    assert_eq!(
        plans[0].args,
        vec![
            "--server",
            "127.0.0.1",
            "--port",
            "25667",
            "--version",
            "1.21.4",
            "--name",
            "CrafthostTest",
        ]
    );
}

#[test]
fn a_downloaded_test_client_can_be_deleted_from_the_join_dialog() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("join-delete-client");
    let mut props = Properties::load(&dir);
    props.set("server-port", "25565");
    props.set("online-mode", "false");
    props.save(&dir).unwrap();
    fs::write(dir.join("server.jar"), b"test server").unwrap();

    let version_dir = crafthost::model::data_dir()
        .join("test-clients")
        .join("1.21.4");
    let _ = fs::remove_dir_all(&version_dir);
    fs::create_dir_all(&version_dir).unwrap();
    fs::write(version_dir.join("client.jar"), b"test client").unwrap();
    fs::write(
        version_dir.join("ready.json"),
        r#"{"version":"1.21.4","main_class":"Main","classpath":[],"asset_index":"17","java_major":21,"has_natives":false}"#,
    )
    .unwrap();
    fs::create_dir_all(version_dir.join("assets/indexes")).unwrap();
    fs::write(version_dir.join("assets/indexes/17.json"), b"{}").unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("join-delete-client", "Delete", &dir)],
    );
    let runtime = app.runtime("join-delete-client");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    harness.get_by_label(
        "Already downloaded in Crafthost; the test starts without fetching it again.",
    );
    harness.get_by_label("Delete downloaded client").click();
    harness.run_steps(2);
    assert!(
        !version_dir.exists(),
        "the provisioned client must be deleted from Crafthost's own folder"
    );
    assert!(
        harness.query_by_label("Delete downloaded client").is_none(),
        "the delete action disappears with the files"
    );
    assert!(
        harness.state().join.version == "1.21.4",
        "deleting the files must not change the chosen version"
    );
}

#[test]
fn a_partial_client_can_be_deleted_even_when_the_version_catalog_failed() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("join-partial-delete");
    let mut props = Properties::load(&dir);
    props.set("server-port", "25565");
    props.set("online-mode", "false");
    props.save(&dir).unwrap();
    fs::write(dir.join("server.jar"), b"test server").unwrap();

    // A cancelled download leaves files but no ready marker. The delete action
    // must not depend on the version catalog: this test forces it to fail.
    let version_dir = crafthost::model::data_dir()
        .join("test-clients")
        .join("1.21.4");
    let _ = fs::remove_dir_all(&version_dir);
    fs::create_dir_all(version_dir.join("libraries")).unwrap();
    fs::write(version_dir.join("client.jar"), b"half a client").unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("join-partial-delete", "Partial", &dir)],
    );
    let runtime = app.runtime("join-partial-delete");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    app.open_join("join-partial-delete");
    // Replace the in-flight request with a settled failure so the test does not
    // depend on the network or on request timing.
    app.join_versions = crafthost::app::Async::new();
    app.join_versions_request = None;
    app.join_versions_key = Some(crafthost::loader::ServerFlavor::Vanilla);
    app.join_versions_error = Some("the test has no network".to_string());
    app.join_versions_cache.clear();
    app.join.versions.clear();
    app.join.version = "1.21.4".to_string();

    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label(
        "Could not load this server's Minecraft version list: the test has no network",
    );
    harness.get_by_label("Delete downloaded client").click();
    harness.run_steps(2);
    assert!(
        !version_dir.exists(),
        "a partial download must be deletable without the catalog"
    );
    assert!(
        harness.state().join.error.is_none(),
        "a successful delete clears the stale error"
    );
}

#[test]
fn test_join_refuses_a_damaged_client_jar_instead_of_launching() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("join-damaged-client");
    let mut props = Properties::load(&dir);
    props.set("server-port", "25565");
    props.set("online-mode", "false");
    props.save(&dir).unwrap();
    fs::write(dir.join("server.jar"), b"test server").unwrap();

    // A marker plus a file with the recorded name is not proof the client can
    // start. This jar was corrupted after provisioning and must not launch.
    let version_dir = crafthost::model::data_dir()
        .join("test-clients")
        .join("1.21.4");
    let _ = fs::remove_dir_all(&version_dir);
    fs::create_dir_all(&version_dir).unwrap();
    fs::write(version_dir.join("client.jar"), b"not a zip archive").unwrap();
    fs::write(
        version_dir.join("ready.json"),
        r#"{"version":"1.21.4","main_class":"Main","classpath":[],"asset_index":"17","java_major":21,"has_natives":false}"#,
    )
    .unwrap();
    fs::create_dir_all(version_dir.join("assets/indexes")).unwrap();
    fs::write(version_dir.join("assets/indexes/17.json"), b"{}").unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("join-damaged-client", "Damaged", &dir)],
    );
    let runtime = app.runtime("join-damaged-client");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    let launched = Arc::new(Mutex::new(0usize));
    let recorded = launched.clone();
    app.join_child_opener = Arc::new(move |_plan, dir| {
        *recorded.lock().unwrap() += 1;
        let child = std::process::Command::new(if cfg!(windows) { "cmd" } else { "true" })
            .args(if cfg!(windows) {
                &["/C", "exit", "0"][..]
            } else {
                &[][..]
            })
            .spawn()
            .unwrap();
        Ok((child, dir.join("client.log")))
    });
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    harness.get_by_label("Test join now").click();
    harness.run_steps(2);
    assert_eq!(
        *launched.lock().unwrap(),
        0,
        "a damaged client jar must never be launched"
    );
    let error = harness.state().join.error.clone().unwrap_or_default();
    assert!(error.contains("damaged"), "unexpected error: {error}");
    assert!(
        harness.query_by_label("Delete downloaded client").is_some(),
        "the dialog must offer the recovery action it names"
    );
}

#[test]
fn test_join_reports_a_missing_client_jar_before_starting_the_jvm() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("join-missing-client");
    let mut props = Properties::load(&dir);
    props.set("server-port", "25565");
    props.set("online-mode", "false");
    props.save(&dir).unwrap();
    fs::write(dir.join("server.jar"), b"test server").unwrap();

    // A marker from a previously ready install remains, but its client jar
    // was deleted. The app must name the missing file instead of launching.
    let version_dir = crafthost::model::data_dir()
        .join("test-clients")
        .join("1.21.4");
    let _ = fs::remove_dir_all(&version_dir);
    fs::create_dir_all(&version_dir).unwrap();
    fs::write(
        version_dir.join("ready.json"),
        r#"{"version":"1.21.4","main_class":"Main","classpath":[],"asset_index":"17","java_major":21,"has_natives":false}"#,
    )
    .unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("join-missing-client", "Missing", &dir)],
    );
    let runtime = app.runtime("join-missing-client");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    app.join_versions_cache
        .insert(ServerFlavor::Vanilla, vec!["1.21.4".to_string()]);
    let launched = Arc::new(Mutex::new(0usize));
    let recorded = launched.clone();
    app.join_child_opener = Arc::new(move |_plan, dir| {
        *recorded.lock().unwrap() += 1;
        let child = std::process::Command::new(if cfg!(windows) { "cmd" } else { "true" })
            .args(if cfg!(windows) {
                &["/C", "exit", "0"][..]
            } else {
                &[][..]
            })
            .spawn()
            .unwrap();
        Ok((child, dir.join("client.log")))
    });
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    harness.get_by_label("Test join now").click();
    harness.run_steps(2);
    assert_eq!(
        *launched.lock().unwrap(),
        0,
        "a missing client jar must never be launched"
    );
    let error = harness.state().join.error.clone().unwrap_or_default();
    assert!(
        error.contains("client jar missing"),
        "unexpected error: {error}"
    );
    assert!(
        harness.query_by_label("Delete downloaded client").is_some(),
        "the dialog must offer the recovery action it names"
    );
}

#[test]
fn a_finished_download_launches_from_the_folder_in_its_event() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("join-ready-dir");
    let mut props = Properties::load(&dir);
    props.set("server-port", "25565");
    props.set("online-mode", "false");
    props.save(&dir).unwrap();
    fs::write(dir.join("server.jar"), b"test server").unwrap();

    let expected = crafthost::model::data_dir()
        .join("test-clients")
        .join("1.21.4-custom-folder");
    let _ = fs::remove_dir_all(&expected);
    fs::create_dir_all(expected.join("assets/indexes")).unwrap();
    write_pro_server_jar(&expected.join("client.jar"));
    fs::write(expected.join("assets/indexes/17.json"), b"{}").unwrap();

    let ctx = egui::Context::default();
    let mut server = server_config("join-ready-dir", "Ready", &dir);
    server.java_path = std::env::current_exe()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let mut app = make_app(&ctx, vec![server]);
    let runtime = app.runtime("join-ready-dir");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    app.java_auto_download = false;
    app.join_versions_cache
        .insert(ServerFlavor::Vanilla, vec!["1.21.4".to_string()]);
    let seen = Arc::new(Mutex::new(None::<PathBuf>));
    let recorded = seen.clone();
    app.join_child_opener = Arc::new(move |_plan, dir| {
        *recorded.lock().unwrap() = Some(dir.to_path_buf());
        let child = if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/C", "exit", "0"])
                .spawn()
        } else {
            std::process::Command::new("true").spawn()
        }
        .unwrap();
        Ok((child, dir.join("client.log")))
    });

    app.open_join("join-ready-dir");
    let (tx, rx) = std::sync::mpsc::channel();
    app.join.job = ProvisionJob {
        running: true,
        version: "1.21.4".to_string(),
        step: "Test client ready".to_string(),
        fraction: 1.0,
        error: None,
        cancel: Arc::new(AtomicBool::new(false)),
        receiver: Some(rx),
        launch_when_ready: true,
    };
    let mut harness = harness(app);
    harness.run_steps(1);
    tx.send(ProvisionEvent::Ready {
        provisioned: Box::new(Provisioned {
            version: "1.21.4".to_string(),
            main_class: "net.minecraft.client.main.Main".to_string(),
            classpath: Vec::new(),
            client_jar: "client.jar".to_string(),
            asset_index: "17".to_string(),
            java_major: 21,
            has_natives: false,
        }),
        dir: expected.clone(),
    })
    .unwrap();
    harness.run_steps(3);
    assert_eq!(
        seen.lock().unwrap().clone(),
        Some(expected),
        "the opener must receive the folder carried by the Ready event"
    );
}

#[test]
fn closing_the_join_dialog_does_not_launch_a_finished_download() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("join-close-download");
    let mut props = Properties::load(&dir);
    props.set("server-port", "25565");
    props.set("online-mode", "false");
    props.save(&dir).unwrap();
    fs::write(dir.join("server.jar"), b"test server").unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("join-close-download", "Close", &dir)],
    );
    let runtime = app.runtime("join-close-download");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    let launched = Arc::new(Mutex::new(0usize));
    let recorded = launched.clone();
    app.join_child_opener = Arc::new(move |_plan, dir| {
        *recorded.lock().unwrap() += 1;
        let child = std::process::Command::new(if cfg!(windows) { "cmd" } else { "true" })
            .args(if cfg!(windows) {
                &["/C", "exit", "0"][..]
            } else {
                &[][..]
            })
            .spawn()
            .unwrap();
        Ok((child, dir.join("client.log")))
    });
    let (tx, rx) = std::sync::mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    app.open_join("join-close-download");
    app.join.job = ProvisionJob {
        running: true,
        version: "1.21.4".to_string(),
        step: "Downloading assets (12/3000)".to_string(),
        fraction: 0.4,
        error: None,
        cancel: cancel.clone(),
        receiver: Some(rx),
        launch_when_ready: true,
    };
    let mut harness = harness(app);
    harness.run_steps(1);
    // Leaving Test join is the tab equivalent of closing the old window.
    harness.get_by_label("Console").click();
    harness.run_steps(2);
    assert!(
        cancel.load(Ordering::SeqCst),
        "leaving the tab must cancel the job"
    );
    assert!(
        !harness.state().join.job.launch_when_ready,
        "a cancel must clear the pending launch"
    );
    tx.send(ProvisionEvent::Ready {
        provisioned: Box::new(Provisioned {
            version: "1.21.4".to_string(),
            main_class: "net.minecraft.client.main.Main".to_string(),
            classpath: Vec::new(),
            client_jar: "client.jar".to_string(),
            asset_index: "17".to_string(),
            java_major: 21,
            has_natives: false,
        }),
        dir: PathBuf::from("unused"),
    })
    .unwrap();
    harness.run_steps(3);
    assert_eq!(
        *launched.lock().unwrap(),
        0,
        "a closed dialog must not start Minecraft"
    );
}

#[test]
fn a_running_test_client_hides_the_launch_action_until_stopped() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("join-running-client");
    let mut props = Properties::load(&dir);
    props.set("server-port", "25565");
    props.set("online-mode", "false");
    props.save(&dir).unwrap();
    fs::write(dir.join("server.jar"), b"test server").unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("join-running-client", "Busy", &dir)],
    );
    let runtime = app.runtime("join-running-client");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    app.open_join("join-running-client");
    #[cfg(windows)]
    let child = std::process::Command::new("cmd")
        .args(["/C", "ping", "-n", "30", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    #[cfg(not(windows))]
    let child = std::process::Command::new("sh")
        .args(["-c", "sleep 30"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    app.join.client = Some(TestClient {
        child,
        log: dir.join("client.log"),
        label: "Crafthost test client - 1.21.4".to_string(),
        version: "1.21.4".to_string(),
    });
    let mut harness = harness(app);
    harness.run_steps(1);
    assert!(
        harness.query_by_label("Test join now").is_none(),
        "a second client must not be startable while one runs"
    );
    assert!(harness.query_by_label("Stop test client").is_some());
    harness.get_by_label("Stop test client").click();
    harness.run_steps(2);
    assert!(
        harness.query_by_label("Test join now").is_some(),
        "stopping the client makes the action available again"
    );
}

#[test]
fn the_servers_snapshot_version_stays_in_the_join_picker() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("join-pinned");
    let mut props = Properties::load(&dir);
    props.set("server-port", "25565");
    props.save(&dir).unwrap();
    fs::write(dir.join("server.jar"), b"test server").unwrap();
    let mut cfg = server_config("join-pinned", "Pinned", &dir);
    cfg.version = "1.21.4-pre1".to_string();

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    let runtime = app.runtime("join-pinned");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    assert_eq!(harness.state().join.version, "1.21.4-pre1");
    assert!(
        harness
            .state()
            .join
            .versions
            .contains(&"1.21.4-pre1".to_string()),
        "the server's own snapshot must stay selectable"
    );
    assert!(client_provision::launchable_version("1.21.4-pre1"));
}

#[test]
fn join_fallback_states_offer_truthful_actions_and_copy() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("join-fallback");
    let mut props = Properties::load(&dir);
    props.set("server-port", "25666");
    props.save(&dir).unwrap();
    let cfg = server_config("join-fallback", "Fallback test", &dir);
    let official = ui_root().join("fake-official-launcher.exe");
    fs::write(&official, b"test launcher").unwrap();
    let prism = Client {
        kind: ClientKind::Prism,
        program: ui_root().join("fake-prism-launcher.exe"),
        root: ui_root().join("fake-prism-data"),
        instances: Vec::new(),
        flatpak_app: None,
    };

    // Official launcher installed, but no client can be opened directly and
    // the server has no usable port.
    {
        let ctx = egui::Context::default();
        let mut app = make_app(&ctx, vec![cfg.clone()]);
        let runtime = app.runtime(&cfg.id);
        runtime.shared.lock().status = Status::Running;
        runtime.cache.status = Status::Running;
        app.open_join(&cfg.id);
        app.join.detection = Detection {
            clients: Vec::new(),
            official: Some(official.clone()),
        };
        // These scenarios describe the explicit launcher path; Crafthost's own
        // client is the default and has no launcher fallback UI.
        app.join.source = JoinSource::Launcher;
        app.join.selected_instance.clear();
        app.server_ui.get_mut(&cfg.id).unwrap().port = 0;
        let mut harness = harness(app);
        harness.run_steps(2);
        assert!(
            harness
                .query_by_label(
                    "Set server-port in Settings first; there is no join address to copy."
                )
                .is_some(),
            "the missing-address fallback must say why there is no copyable address"
        );
        assert!(harness.query_by_label("Copy address").is_none());
        assert!(harness.query_by_label("Open official launcher").is_none());
        assert!(harness.query_by_label("Get Minecraft").is_none());
        assert!(harness.query_by_label("Test join now").is_none());
        assert!(harness.state().toasts.is_empty());
    }

    // A detected Prism install with no instances must offer the official
    // fallback instead of a dead Test join button.
    {
        let ctx = egui::Context::default();
        let mut app = make_app(&ctx, vec![cfg.clone()]);
        let runtime = app.runtime(&cfg.id);
        runtime.shared.lock().status = Status::Running;
        runtime.cache.status = Status::Running;
        app.open_join(&cfg.id);
        app.join.detection = Detection {
            clients: vec![prism.clone()],
            official: Some(official.clone()),
        };
        app.join.source = JoinSource::Launcher;
        app.join.selected_client = 0;
        app.join.selected_instance.clear();
        app.server_ui.get_mut(&cfg.id).unwrap().port = 25666;
        let mut harness = harness(app);
        harness.run_steps(2);
        assert!(harness
            .query_by_label("Prism Launcher is installed, but it has no instances yet. Create one there, then refresh.")
            .is_some());
        assert!(harness.query_by_label("Open official launcher").is_some());
        assert!(harness.query_by_label("Copy address").is_some());
        assert!(harness.query_by_label("Test join now").is_none());
        assert!(harness.query_by_label("Start & test join").is_none());
        assert!(harness.state().toasts.is_empty());
    }

    // No client and no official launcher, with no address: the fallback must
    // offer only Get Minecraft and must not tell the user to copy nothing.
    {
        let ctx = egui::Context::default();
        let mut app = make_app(&ctx, vec![cfg.clone()]);
        let runtime = app.runtime(&cfg.id);
        runtime.shared.lock().status = Status::Running;
        runtime.cache.status = Status::Running;
        app.open_join(&cfg.id);
        app.join.detection = Detection {
            clients: Vec::new(),
            official: None,
        };
        app.join.source = JoinSource::Launcher;
        app.server_ui.get_mut(&cfg.id).unwrap().port = 0;
        let mut harness = harness(app);
        harness.run_steps(2);
        assert!(harness
            .query_by_label("Set server-port in Settings first; there is no join address to copy.")
            .is_some());
        assert!(harness.query_by_label("Get Minecraft").is_some());
        assert!(harness.query_by_label("Copy address").is_none());
        assert!(harness.query_by_label("Open official launcher").is_none());
        assert!(harness.query_by_label("Test join now").is_none());
        #[cfg(windows)]
        assert!(harness
            .query_by_label(
                "Using the Microsoft Store launcher? Open it from the Start menu; Crafthost cannot detect that package."
            )
            .is_some());
        assert!(harness.state().toasts.is_empty());
    }

    // No Prism or MultiMC at all: the official launcher is the only fallback,
    // and it must not pretend to provide a direct join.
    {
        let ctx = egui::Context::default();
        let mut app = make_app(&ctx, vec![cfg.clone()]);
        let runtime = app.runtime(&cfg.id);
        runtime.shared.lock().status = Status::Running;
        runtime.cache.status = Status::Running;
        app.open_join(&cfg.id);
        app.join.detection = Detection {
            clients: Vec::new(),
            official: Some(official.clone()),
        };
        app.join.source = JoinSource::Launcher;
        let opened = Arc::new(Mutex::new(Vec::new()));
        let recorded = opened.clone();
        app.official_opener = Arc::new(move |path| {
            recorded.lock().unwrap().push(path.to_path_buf());
            Ok(())
        });
        app.server_ui.get_mut(&cfg.id).unwrap().port = 25666;
        let mut harness = harness(app);
        harness.run_steps(2);
        assert!(harness
            .query_by_label("Crafthost can direct-join Prism Launcher and MultiMC. The official launcher has no supported server-launch command, so copy the address and use Multiplayer -> Direct Connection.")
            .is_some());
        assert!(harness.query_by_label("Open official launcher").is_some());
        assert!(harness.query_by_label("Copy address").is_some());
        assert!(harness
            .query_by_label("Opening the launcher also copies the address.")
            .is_some());
        assert!(harness.query_by_label("Test join now").is_none());
        assert!(harness.query_by_label("Start & test join").is_none());
        harness.get_by_label("Open official launcher").click();
        harness.run_steps(1);
        assert_eq!(opened.lock().unwrap().as_slice(), &[official]);
        assert!(harness.state().toasts.iter().any(|toast| {
            !toast.error
                && toast.text
                    == "Minecraft Launcher opened; the server address is copied. Use Multiplayer -> Direct Connection."
        }));
    }
}

#[test]
fn test_join_status_ping_shows_motd_version_and_players_without_launching() {
    let _guard = serial();
    let _scratch = scratch();
    let (port, server) = support::status_server(
        r#"{"version":{"name":"1.21.4","protocol":769},"players":{"max":20,"online":3},"description":{"text":"Crafthost Test Server"}}"#,
        2,
    );
    let dir = server_dir("join-status");
    let mut props = Properties::load(&dir);
    props.set("server-port", port.to_string());
    props.save(&dir).unwrap();

    let mut seeded = AppConfig {
        servers: vec![server_config("join-status", "Status test", &dir)],
        ..Default::default()
    };
    seeded.servers[0].join_launcher = "prism".to_string();
    seeded.servers[0].join_instance = "existing-instance".to_string();
    seeded.save();
    let config_before = fs::read_to_string(config_path()).unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, seeded.servers.clone());
    let before_launcher = app.cfg.servers[0].join_launcher.clone();
    let before_instance = app.cfg.servers[0].join_instance.clone();
    assert_eq!(before_launcher, "prism");
    assert_eq!(before_instance, "existing-instance");
    let launches = Arc::new(Mutex::new(0usize));
    let launches_seen = launches.clone();
    app.join_opener = Arc::new(move |_| {
        *launches_seen.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        Ok(())
    });
    let runtime = app.runtime("join-status");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    app.server_ui.get_mut("join-status").unwrap().port = port;
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    harness.get_by_label("Check status").click();
    wait_until(&mut harness, Duration::from_secs(5), |harness| {
        harness.state().join.check.result().is_some()
    });

    let result = harness.state().join.check.result().cloned().unwrap();
    let online = match result {
        CheckResult::Online(status) => status,
        other => panic!("expected an online status, got {other:?}"),
    };
    assert_eq!(online.motd, "Crafthost Test Server");
    assert_eq!(online.version_name.as_deref(), Some("1.21.4"));
    assert_eq!(online.protocol, Some(769));
    assert_eq!(online.players_online, Some(3));
    assert_eq!(online.players_max, Some(20));
    assert!(online.latency_ms < 5_000);
    assert_eq!(*launches.lock().unwrap_or_else(|e| e.into_inner()), 0);
    assert_eq!(
        harness.state().cfg.servers[0].join_launcher,
        before_launcher
    );
    assert_eq!(
        harness.state().cfg.servers[0].join_instance,
        before_instance
    );
    assert_eq!(
        fs::read_to_string(config_path()).unwrap(),
        config_before,
        "the status check must not write the config file"
    );
    let persisted = AppConfig::load();
    assert_eq!(persisted.servers[0].join_launcher, "prism");
    assert_eq!(persisted.servers[0].join_instance, "existing-instance");
    assert!(harness.query_by_label("Status online").is_some());
    assert!(harness
        .query_by_label("MOTD - Crafthost Test Server")
        .is_some());
    assert!(harness
        .query_by_label("Version - 1.21.4 (protocol 769)")
        .is_some());
    assert!(harness.query_by_label("Players - 3/20").is_some());

    // A live status response remains valid while the JVM is still starting.
    let runtime = harness.state_mut().runtime("join-status");
    runtime.shared.lock().status = Status::Starting;
    runtime.cache.status = Status::Starting;
    harness.run_steps(2);
    assert!(harness.state().join.check.result().is_some());

    // Changing the address invalidates the old response immediately.
    harness
        .state_mut()
        .server_ui
        .get_mut("join-status")
        .unwrap()
        .port = port + 1;
    harness.run_steps(2);
    assert!(harness.state().join.check.result().is_none());

    // A second real status request after restoring the address proves the
    // result is not merely retained by the first response.
    harness
        .state_mut()
        .server_ui
        .get_mut("join-status")
        .unwrap()
        .port = port;
    harness.run_steps(1);
    harness.get_by_label("Check status").click();
    wait_until(&mut harness, Duration::from_secs(5), |harness| {
        harness.state().join.check.result().is_some()
    });
    assert!(matches!(
        harness.state().join.check.result(),
        Some(CheckResult::Online(_))
    ));

    // Stopping clears the successful response.
    let runtime = harness.state_mut().runtime("join-status");
    runtime.shared.lock().status = Status::Stopped;
    runtime.cache.status = Status::Stopped;
    harness.run_steps(2);
    assert!(harness.state().join.check.result().is_none());
    assert!(harness.query_by_label("Check status").is_none());
    assert!(harness
        .query_by_label("Start the server to check its status.")
        .is_some());
    server.join().unwrap();
}

#[test]
fn test_join_status_closed_port_shows_connection_error() {
    let _guard = serial();
    let _scratch = scratch();
    let port = support::closed_port();
    let dir = server_dir("join-status-closed");
    let mut props = Properties::load(&dir);
    props.set("server-port", port.to_string());
    props.save(&dir).unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("join-status-closed", "Status closed", &dir)],
    );
    let runtime = app.runtime("join-status-closed");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    app.server_ui.get_mut("join-status-closed").unwrap().port = port;
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    harness.get_by_label("Check status").click();
    wait_until(&mut harness, Duration::from_secs(5), |harness| {
        harness.state().join.check.result().is_some()
    });
    let result = harness.state().join.check.result().cloned().unwrap();
    match result {
        CheckResult::Offline(error) => assert_eq!(error.kind, StatusErrorKind::Connection),
        other => panic!("expected a connection error, got {other:?}"),
    }
    assert!(harness.query_by_label("Status offline").is_some());
    assert!(harness
        .query_by_label("Status check failed - Connection refused or timed out")
        .is_some());
}

#[test]
fn test_join_status_result_renders_in_the_dialog() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("join-status-snapshot");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config(
            "join-status-snapshot",
            "Status snapshot",
            &dir,
        )],
    );
    let runtime = app.runtime("join-status-snapshot");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    harness.state_mut().join.check.set_checker(Arc::new(|_, _| {
        Ok(ServerStatus {
            motd: "Crafthost Test Server".to_string(),
            version_name: Some("1.21.4".to_string()),
            protocol: Some(769),
            players_online: Some(3),
            players_max: Some(20),
            latency_ms: 7,
        })
    }));
    harness.get_by_label("Check status").click();
    wait_until(&mut harness, Duration::from_secs(2), |harness| {
        harness.state().join.check.result().is_some()
    });
    snapshot(&mut harness, "17-join-status");
}

#[test]
fn test_join_status_bare_listener_shows_handshake_error() {
    let _guard = serial();
    let _scratch = scratch();
    let (port, bare) = support::silent_server();
    let dir = server_dir("join-status-bare");
    let mut props = Properties::load(&dir);
    props.set("server-port", port.to_string());
    props.save(&dir).unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("join-status-bare", "Bare listener", &dir)],
    );
    let runtime = app.runtime("join-status-bare");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    app.server_ui.get_mut("join-status-bare").unwrap().port = port;
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    harness.get_by_label("Check status").click();
    wait_until(&mut harness, Duration::from_secs(5), |harness| {
        harness.state().join.check.result().is_some()
    });
    let result = harness.state().join.check.result().cloned().unwrap();
    match result {
        CheckResult::Offline(error) => assert_eq!(error.kind, StatusErrorKind::Handshake),
        other => panic!("a bare listener must not look online, got {other:?}"),
    }
    assert!(harness.query_by_label("Status offline").is_some());
    assert!(harness
        .query_by_label("Status check failed - Minecraft handshake rejected or timed out")
        .is_some());
    bare.join().unwrap();
}

#[test]
fn test_join_status_malformed_response_shows_malformed_error() {
    let _guard = serial();
    let _scratch = scratch();
    let (port, server) = support::status_server("not json", 1);
    let dir = server_dir("join-status-malformed");
    let mut props = Properties::load(&dir);
    props.set("server-port", port.to_string());
    props.save(&dir).unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config(
            "join-status-malformed",
            "Malformed status",
            &dir,
        )],
    );
    let runtime = app.runtime("join-status-malformed");
    runtime.shared.lock().status = Status::Running;
    runtime.cache.status = Status::Running;
    app.server_ui.get_mut("join-status-malformed").unwrap().port = port;
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    harness.get_by_label("Check status").click();
    wait_until(&mut harness, Duration::from_secs(5), |harness| {
        harness.state().join.check.result().is_some()
    });
    let result = harness.state().join.check.result().cloned().unwrap();
    match result {
        CheckResult::Offline(error) => assert_eq!(error.kind, StatusErrorKind::Malformed),
        other => panic!("a malformed response must not look online, got {other:?}"),
    }
    assert!(harness.query_by_label("Status offline").is_some());
    assert!(harness
        .query_by_label("Status check failed - Not a Minecraft status server (malformed response)")
        .is_some());
    server.join().unwrap();
}

#[test]
fn test_join_status_from_an_old_dialog_is_discarded() {
    let _guard = serial();
    let _scratch = scratch();
    let dir_a = server_dir("status-stale-a");
    let dir_b = server_dir("status-stale-b");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![
            server_config("status-stale-a", "Status A", &dir_a),
            server_config("status-stale-b", "Status B", &dir_b),
        ],
    );
    for id in ["status-stale-a", "status-stale-b"] {
        let runtime = app.runtime(id);
        runtime.shared.lock().status = Status::Running;
        runtime.cache.status = Status::Running;
    }
    let mut harness = harness(app);
    harness.get_by_label("Test join").click();
    harness.run_steps(2);
    harness.state_mut().join.check.set_checker(Arc::new(|_, _| {
        std::thread::sleep(Duration::from_millis(600));
        Ok(ServerStatus {
            motd: "old response".to_string(),
            version_name: Some("1.21.4".to_string()),
            protocol: Some(769),
            players_online: Some(1),
            players_max: Some(20),
            latency_ms: 1,
        })
    }));
    harness.get_by_label("Check status").click();
    harness.run_steps(1);
    assert!(
        harness.state().join.check.is_running(),
        "the old status check must actually be in flight before switching dialogs"
    );
    harness.state_mut().open_join("status-stale-b");
    harness.run_steps(2);
    assert_eq!(harness.state().join.check.server(), Some("status-stale-b"));
    std::thread::sleep(Duration::from_millis(700));
    harness.run_steps(2);
    assert!(
        harness.state().join.check.result().is_none(),
        "an old status response must not land in the new dialog"
    );
}

/// Headless live check of the desktop creation path with automatic Java
/// installation. The UI is driven by the same kittest harness as the other UI
/// tests: no window is shown and no mouse or keyboard input leaves the test.
/// The scratch data folder starts empty, so no system or cached Java is found
/// and the background job must download the matching runtime itself.
#[test]
#[ignore = "downloads Java 21 and Quilt loader from official sources; headless live UI test"]
fn live_desktop_auto_java_creation_through_ui() {
    let _guard = serial();
    let _scratch = scratch();
    let target = ui_root().join("servers/live-auto-java-quilt");
    let _ = fs::remove_dir_all(&target);
    let cache = java_runtime::shared_runtime_root(21);
    let _ = fs::remove_dir_all(&cache);
    assert!(
        !cache.exists(),
        "the scratch data folder must start without a cached Java runtime"
    );

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.java_auto_download = true;
    // Simulate a PC without an installed Java runtime so the auto-install path
    // runs instead of borrowing a system Java.
    app.java_list.clear();
    let mut harness = harness(app);

    open_new_server_for_loader(&mut harness, "Live Auto Java Quilt", &target);
    choose_server_software(&mut harness, "Quilt");
    wait_until(&mut harness, Duration::from_secs(120), |h| {
        h.state().new.server_type == ServerFlavor::Quilt
            && h.state().new.version == "1.21.4"
            && !h.state().loader_catalog.versions.is_empty()
            && h.state()
                .loader_catalog
                .versions
                .iter()
                .any(|version| version.game == "1.21.4")
            && !h.state().new.loader_version.is_empty()
    });
    assert!(
        harness.state().java_list.is_empty(),
        "the test starts without any detected Java runtime"
    );
    assert!(!cache.exists(), "Java must not exist before Create server");
    assert!(
        !target.exists(),
        "the server folder must not exist before Create"
    );
    harness.state_mut().new.start_after_create = false;
    harness.state_mut().new.ram = 1024;
    harness.run_steps(1);

    harness.get_by_label("Create server").click();
    wait_for_jobs(&mut harness, 600_000);

    let state = harness.state();
    let toasts: Vec<&str> = state
        .toasts
        .iter()
        .map(|toast| toast.text.as_str())
        .collect();
    assert!(
        state.new.pending.is_none(),
        "the creation job must settle: {toasts:?}"
    );
    let server = state
        .cfg
        .servers
        .iter()
        .find(|server| server.name == "Live Auto Java Quilt")
        .unwrap_or_else(|| {
            panic!("the server must be saved after automatic Java setup: {toasts:?}")
        });
    assert_eq!(server.software, "Quilt", "{toasts:?}");
    assert_eq!(server.version, "1.21.4", "{toasts:?}");
    assert_eq!(
        server.dir.canonicalize().unwrap(),
        target.canonicalize().unwrap(),
        "the configured folder must be the picked target"
    );
    assert!(
        !state.toasts.iter().any(|toast| toast.error),
        "automatic creation must finish without an error toast: {toasts:?}"
    );
    assert!(
        target.join("quilt-server-launch.jar").is_file(),
        "the real Quilt launcher must be in the created folder; {toasts:?}"
    );
    assert!(
        target.join("eula.txt").is_file(),
        "the accepted EULA must be written on creation"
    );
    let java_exe = cache
        .join("bin")
        .join(if cfg!(windows) { "java.exe" } else { "java" });
    assert!(
        java_exe.is_file(),
        "the background job must download Java 21 into the scratch shared cache at {}",
        cache.display()
    );
    let saved = crafthost::model::AppConfig::load();
    assert!(
        saved.servers.iter().any(|saved| saved.id == server.id),
        "the created server must be in the scratch config.json"
    );
    assert!(
        crafthost::model::data_dir().starts_with(ui_root()),
        "this test must never use the real app data folder"
    );
    let _ = fs::remove_dir_all(&target);
}

/// Headless live check for Forge and NeoForge creation with automatic Java.
/// The scratch data folder starts without a detected Java runtime and without
/// a cached Java runtime, so the real installer must download and unpack the
/// matching runtime before the official loader installer runs.
fn live_desktop_auto_java_loader_creation(
    flavor: ServerFlavor,
    name: &str,
    folder: &str,
    launch_marker: &str,
) {
    let _guard = serial();
    let _scratch = scratch();
    let target = ui_root().join("servers").join(folder);
    let _ = fs::remove_dir_all(&target);
    let major = crafthost::loader::loader_java_major(flavor, "1.21.4");
    let cache = java_runtime::shared_runtime_root(major);
    let _ = fs::remove_dir_all(&cache);
    assert!(
        !cache.exists(),
        "the scratch data folder must start without a cached Java runtime"
    );

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.java_auto_download = true;
    app.java_list.clear();
    let mut harness = harness(app);

    open_new_server_for_loader(&mut harness, name, &target);
    choose_server_software(&mut harness, flavor.label());
    wait_until(&mut harness, Duration::from_secs(180), |h| {
        h.state().new.server_type == flavor
            && h.state().new.version == "1.21.4"
            && !h.state().loader_catalog.versions.is_empty()
            && h.state()
                .loader_catalog
                .versions
                .iter()
                .any(|version| version.game == "1.21.4")
            && !h.state().new.loader_version.is_empty()
    });
    assert!(
        harness.state().java_list.is_empty(),
        "the test starts without any detected Java runtime"
    );
    assert!(!cache.exists(), "Java must not exist before Create server");
    assert!(
        !target.exists(),
        "the server folder must not exist before Create"
    );
    harness.state_mut().new.start_after_create = false;
    harness.state_mut().new.ram = 1024;
    harness.run_steps(1);

    harness.get_by_label("Create server").click();
    wait_for_jobs(&mut harness, 600_000);

    let state = harness.state();
    let toasts: Vec<&str> = state
        .toasts
        .iter()
        .map(|toast| toast.text.as_str())
        .collect();
    assert!(
        state.new.pending.is_none(),
        "the creation job must settle: {toasts:?}"
    );
    let server = state
        .cfg
        .servers
        .iter()
        .find(|server| server.name == name)
        .unwrap_or_else(|| {
            panic!("the server must be saved after automatic Java setup: {toasts:?}")
        });
    assert_eq!(server.software, flavor.software(), "{toasts:?}");
    assert_eq!(server.version, "1.21.4", "{toasts:?}");
    assert_eq!(
        server.dir.canonicalize().unwrap(),
        target.canonicalize().unwrap(),
        "the configured folder must be the picked target"
    );
    assert!(
        !state.toasts.iter().any(|toast| toast.error),
        "automatic creation must finish without an error toast: {toasts:?}"
    );
    assert!(
        server.launch_args.contains(launch_marker),
        "the launch arguments must use the real {} installer output, got {:?}; {toasts:?}",
        flavor.label(),
        server.launch_args
    );
    let launch_file = target.join(&server.launch_args);
    assert!(
        launch_file.is_file(),
        "the {} launch argument file {} must exist; {toasts:?}",
        flavor.label(),
        launch_file.display()
    );
    assert!(
        target.join("eula.txt").is_file(),
        "the accepted EULA must be written on creation"
    );
    let java_exe = cache
        .join("bin")
        .join(if cfg!(windows) { "java.exe" } else { "java" });
    assert!(
        java_exe.is_file(),
        "the background job must download Java {major} into the scratch shared cache at {}",
        cache.display()
    );
    let saved = crafthost::model::AppConfig::load();
    assert!(
        saved.servers.iter().any(|saved| saved.id == server.id),
        "the created server must be in the scratch config.json"
    );
    assert!(
        crafthost::model::data_dir().starts_with(ui_root()),
        "this test must never use the real app data folder"
    );
    let _ = fs::remove_dir_all(&target);
}

#[test]
#[ignore = "downloads Java 21 and the official Forge installer; headless live UI test"]
fn live_desktop_auto_java_creation_forge_through_ui() {
    live_desktop_auto_java_loader_creation(
        ServerFlavor::Forge,
        "Live Auto Java Forge",
        "live-auto-java-forge",
        "minecraftforge/forge",
    );
}

#[test]
#[ignore = "downloads Java 21 and the official NeoForge installer; headless live UI test"]
fn live_desktop_auto_java_creation_neoforge_through_ui() {
    live_desktop_auto_java_loader_creation(
        ServerFlavor::NeoForge,
        "Live Auto Java NeoForge",
        "live-auto-java-neoforge",
        "neoforged/neoforge",
    );
}

#[test]
#[ignore = "downloads a Minecraft server jar, needs Java and ~2 GB RAM"]
fn live_server_flow_through_ui() {
    let _guard = serial();
    let _scratch = scratch();

    // A Java runtime inside the test data folder, so the app detects it itself.
    let java = minecraft::install_java(21, &mut |_, _| {}).expect("install Java 21");
    assert!(java.is_file(), "java executable should exist");

    let versions = minecraft::fetch_versions().expect("version manifest");
    let entry = versions
        .iter()
        .find(|v| v.id == "1.21.4")
        .or_else(|| versions.iter().find(|v| v.kind == "release"))
        .cloned()
        .expect("a release version");

    let dir = ui_root().join("servers").join("live");
    let _ = fs::remove_dir_all(&dir);

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.version_list = versions.clone();
    app.releases = vec![entry.id.clone()];
    app.java_list = minecraft::detect_java();
    // Exercise the production path: Start copies the cached Java 21 into this
    // server folder and launches only the verified server-local runtime.
    app.java_auto_download = true;
    let mut harness = harness(app);

    // 1. Create a real server by typing into the dialog and picking its version.
    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    replace_text(&mut harness, "Server name", "Live UI server");
    let dir_text = dir.to_string_lossy().replace('\\', "/");
    replace_text(&mut harness, "Server folder", &dir_text);
    harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Minecraft version")
        .click();
    harness.run_steps(2);
    harness
        .get_all_by_label(&entry.id)
        .last()
        .expect("version option in the combo")
        .click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().new.version,
        entry.id,
        "the version combo should choose what gets downloaded"
    );
    harness.state_mut().new.ram = 2048;
    harness.state_mut().new.start_after_create = false;
    harness.run_steps(1);
    harness.get_by_label("Create server").click();
    wait_for_jobs(&mut harness, 300_000);

    let id = harness
        .state()
        .cfg
        .servers
        .first()
        .map(|s| s.id.clone())
        .expect("server created through the dialog");
    assert!(
        dir.join("server.jar").is_file(),
        "the server jar should be downloaded"
    );

    // 1b. Downloading from Settings must persist only the version choice, never
    // unsaved runtime edits sitting in the draft.
    let saved_jvm = AppConfig::load()
        .find(&id)
        .map(|s| s.jvm_args.clone())
        .expect("created server in the config");
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    replace_text(&mut harness, "JVM arguments", "-XX:+UseSerialGC");
    harness.run_steps(2);
    harness.get_by_label("Download").click();
    wait_for_jobs(&mut harness, 300_000);
    let persisted = AppConfig::load();
    assert_eq!(
        persisted.find(&id).map(|s| s.jvm_args.as_str()),
        Some(saved_jvm.as_str()),
        "Download must not save unsaved runtime edits"
    );

    // Keep the live server on loopback. Every run installs a fresh JRE under a
    // new temp path, and a listener on all interfaces makes Windows Firewall
    // add (and prompt for) a rule for each throw-away runtime.
    let mut props = Properties::load(&dir);
    props.set("server-ip", "127.0.0.1");
    props.save(&dir).unwrap();

    // 2. Start it and wait for the console to report readiness.
    harness.get_by_label("Console").click();
    harness.run_steps(2);
    harness.get_by_label("Start server").click();
    let deadline = Instant::now() + Duration::from_secs(300);
    while Instant::now() < deadline {
        harness.step();
        if harness.state().status_of(&id) == Status::Running {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(
        harness.state().status_of(&id),
        Status::Running,
        "server did not come online.\n{}",
        console_text(&harness, &id)
    );

    // 3. Send a command from the console input.
    harness.get_by_label("Live console").type_text("list");
    harness.run_steps(2);
    harness.get_by_label("Send").click();
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        harness.step();
        if console_text(&harness, &id).contains("players online") {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        console_text(&harness, &id).contains("players online"),
        "the live console should show the answer to `list`:\n{}",
        console_text(&harness, &id)
    );
    assert_inside(
        "live console",
        "command input",
        bounds(&harness, "Live console"),
        screen(),
    );
    assert_inside(
        "live console",
        "send button",
        bounds(&harness, "Send"),
        screen(),
    );
    snapshot_only(&mut harness, "16-live-console");

    let pid1 = harness
        .state()
        .runtimes
        .get(&id)
        .and_then(|runtime| runtime.pid())
        .expect("the running server should have a child process");

    // 4. Restart through the header: the child is replaced and answers `list` again.
    harness.get_by_label("Restart").click();
    wait_until(&mut harness, Duration::from_secs(420), |h| {
        h.state().status_of(&id) == Status::Running
            && h.state()
                .runtimes
                .get(&id)
                .and_then(|runtime| runtime.pid())
                .map(|pid| pid != pid1)
                .unwrap_or(false)
    });
    let pid2 = harness
        .state()
        .runtimes
        .get(&id)
        .and_then(|runtime| runtime.pid())
        .expect("restarted server pid");
    assert_ne!(pid2, pid1, "Restart must replace the child process");
    assert!(
        !pid_alive(pid1),
        "the old server process should be gone after Restart"
    );
    assert!(
        harness.query_by_label("Kill").is_some()
            && harness.query_by_label("Start server").is_none(),
        "the header should be back in its online state, not stuck transitional"
    );
    snapshot_only(&mut harness, "16b-live-restarted");

    let lists_before = console_text(&harness, &id)
        .matches("players online")
        .count();
    harness.get_by_label("Live console").type_text("list");
    harness.run_steps(2);
    harness.get_by_label("Send").click();
    wait_until(&mut harness, Duration::from_secs(60), |h| {
        console_text(h, &id).matches("players online").count() > lists_before
    });

    // 5. Stop gracefully, start again, then Kill and check the panel resets.
    harness.get_by_label("Stop").click();
    wait_until(&mut harness, Duration::from_secs(180), |h| {
        h.state().status_of(&id) == Status::Stopped
    });
    assert!(!pid_alive(pid2), "Stop should end the restarted process");
    // Redraw the header with the stopped state before reading its controls.
    harness.run_steps(3);

    harness.get_by_label("Start server").click();
    wait_until(&mut harness, Duration::from_secs(300), |h| {
        h.state().status_of(&id) == Status::Running
    });
    let pid3 = harness
        .state()
        .runtimes
        .get(&id)
        .and_then(|runtime| runtime.pid())
        .expect("server pid after the second start");
    assert_ne!(pid3, pid2, "a fresh start should have its own process");
    snapshot_only(&mut harness, "16c-live-restarted-again");

    harness.get_by_label("Kill").click();
    wait_until(&mut harness, Duration::from_secs(30), |h| {
        h.state().status_of(&id) == Status::Stopped
    });
    assert!(
        harness
            .state()
            .runtimes
            .get(&id)
            .and_then(|runtime| runtime.pid())
            .is_none(),
        "Kill must reap the child process"
    );
    // Let the header redraw with the stopped state before reading the widget tree.
    harness.run_steps(3);
    assert_eq!(harness.state().status_of(&id), Status::Stopped);
    assert!(
        harness.query_by_label("Start server").is_some(),
        "the stopped header should offer Start again"
    );
    assert!(
        harness.query_by_label("Kill").is_none() && harness.query_by_label("Restart").is_none(),
        "no stale running controls after Kill"
    );
    assert!(!pid_alive(pid3), "no server process should survive Kill");
    snapshot_only(&mut harness, "16d-live-killed");

    // 6. Back up the world from the Backups tab.
    harness.get_by_label("Backups").click();
    harness.run_steps(2);
    harness.get_by_label("Create backup").click();
    wait_for_jobs(&mut harness, 120_000);
    assert_eq!(
        harness
            .state()
            .server_ui
            .get(&id)
            .map(|u| u.backups.len())
            .unwrap_or(0),
        1,
        "the backup should be listed"
    );
    snapshot_only(&mut harness, "17-live-backups");

    // 7. Corrupt the world, then restore it through the confirmation dialog.
    // The New Server dialog derives level-name from the server name.
    let level_name = Properties::load(&dir)
        .get("level-name")
        .unwrap_or("world")
        .to_string();
    let level = dir.join(level_name).join("level.dat");
    let original = fs::read(&level).expect("world level.dat");
    fs::write(&level, b"corrupted").unwrap();

    harness
        .get_all_by_label("Restore")
        .last()
        .expect("restore button")
        .click();
    harness.run_steps(2);
    snapshot_only(&mut harness, "18-live-restore-dialog");
    harness.get_by_label("Restore now").click();
    wait_for_jobs(&mut harness, 120_000);
    assert_eq!(
        fs::read(&level).unwrap(),
        original,
        "restore through the dialog should bring the world back"
    );
    let restore = harness
        .get_all_by_label("Restore")
        .last()
        .expect("restore button")
        .raw_bounds()
        .expect("restore bounds");
    assert_inside(
        "live backups",
        "restore button",
        (
            restore.x0 as f32,
            restore.y0 as f32,
            restore.x1 as f32,
            restore.y1 as f32,
        ),
        (theme::SIDEBAR_WIDTH, 0.0, WIDTH, HEIGHT),
    );
    snapshot_only(&mut harness, "19-live-restored");
}

#[test]
#[ignore = "installs Java 21+25, downloads Minecraft 26.3 and needs ~2 GB RAM"]
fn live_java_25_switch_through_start_button() {
    let _guard = serial();
    let _scratch = scratch();

    let java21 = minecraft::install_java(21, &mut |_, _| {}).expect("install Java 21");
    let java25 = minecraft::install_java(25, &mut |_, _| {}).expect("install Java 25");
    let versions = minecraft::fetch_versions().expect("version manifest");
    let entry = versions
        .iter()
        .find(|v| v.id == "26.3")
        .or_else(|| versions.iter().find(|v| v.kind == "release"))
        .cloned()
        .expect("a release version");

    let dir = ui_root().join("servers").join("live-java25");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    minecraft::download_server(&dir, &entry, &mut |_, _| {}).expect("server jar");
    minecraft::accept_eula(&dir).expect("eula");
    let port = {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.local_addr().unwrap().port()
    };
    let mut props = Properties::load(&dir);
    props.set("server-ip", "127.0.0.1");
    props.set("server-port", port.to_string());
    props.set_bool("online-mode", false);
    props.set("level-type", "flat");
    props.set("view-distance", "4");
    props.set("simulation-distance", "4");
    props.set_bool("enable-rcon", false);
    props.set_bool("enable-query", false);
    props.save(&dir).unwrap();

    let mut cfg = server_config("live-java25", "Live Java 25", &dir);
    cfg.version = entry.id.clone();
    cfg.java_path = java21.to_string_lossy().to_string();
    cfg.memory_min_mb = 1024;
    cfg.memory_max_mb = 2048;

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.java_list = minecraft::detect_java();
    let mut harness = harness(app);
    assert!(
        harness.query_by_label("Start server").is_some(),
        "the existing server should offer Start"
    );
    harness.get_by_label("Start server").click();

    let mut saw_switch = false;
    let deadline = Instant::now() + Duration::from_secs(300);
    while Instant::now() < deadline {
        harness.step();
        saw_switch |= harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("Using Java 25"));
        if harness.state().status_of("live-java25") == Status::Running {
            break;
        }
        if harness.state().status_of("live-java25") == Status::Stopped
            && harness.state().runtimes.contains_key("live-java25")
        {
            let logs = harness
                .state()
                .runtimes
                .get("live-java25")
                .map(|runtime| {
                    runtime
                        .cache
                        .logs
                        .iter()
                        .map(|line| line.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            panic!("server exited before ready:\n{logs}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        saw_switch,
        "Start should report switching from Java 21 to 25"
    );
    assert_eq!(
        harness.state().status_of("live-java25"),
        Status::Running,
        "Minecraft 26.3 should run under the selected Java 25"
    );
    assert_eq!(
        harness
            .state()
            .cfg
            .find("live-java25")
            .map(|cfg| cfg.java_path.clone()),
        Some(java25.to_string_lossy().to_string()),
        "the switch should be persisted"
    );

    harness.get_by_label("Stop").click();
    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline {
        harness.step();
        if harness.state().status_of("live-java25") == Status::Stopped {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(
        harness.state().status_of("live-java25"),
        Status::Stopped,
        "the server should stop gracefully"
    );
}

/// End-to-end Windows Firewall proof. The first phase makes the real PowerShell
/// helper exit 3 through a debug-only script, so it needs no UAC; the second
/// phase opens the real UAC prompt and must be approved. It uses a copied JRE
/// under the test's temp folder, so the two production Java rules are never
/// touched. The created scratch rule must be removed afterwards with the manual
/// elevated command documented in README.
#[cfg(windows)]
#[test]
#[ignore = "needs real UAC approval, Java, and a downloaded Minecraft server"]
fn live_firewall_failure_and_allow_path() {
    use crafthost::firewall;
    use std::net::{SocketAddr, TcpStream};
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const RULE_QUERY: &str = r#"$ErrorActionPreference = 'Stop'
$java = $env:CRAFTHOST_JAVA
$policy = New-Object -ComObject HNetCfg.FwPolicy2
$active = [int]$policy.CurrentProfileTypes
Write-Output ("ACTIVE=" + $active)
$matching = @()
foreach ($r in $policy.Rules) {
    if ($r.ApplicationName -ieq $java -and
        $r.Direction -eq 1 -and
        $r.Action -eq 1 -and
        $r.Enabled -and
        $r.Protocol -eq 6 -and
        (($r.Profiles -band $active) -ne 0)) {
        $matching += $r
    }
}
Write-Output ("COUNT=" + $matching.Count)
foreach ($r in $matching) {
    Write-Output ("RULE|" + $r.Name + "|" + $r.Enabled + "|" + $r.Direction + "|" + $r.Action + "|" + $r.Protocol + "|" + $r.Profiles + "|" + $r.LocalPorts + "|" + $r.ApplicationName)
}
"#;

    fn copy_tree(src: &Path, dst: &Path) {
        fs::create_dir_all(dst).unwrap();
        for entry in fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            let target = dst.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_tree(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), &target).unwrap();
            }
        }
    }

    fn rule_report(java: &Path) -> (i64, Vec<String>) {
        let output = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                RULE_QUERY,
            ])
            .env("CRAFTHOST_JAVA", java)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .expect("PowerShell rule query");
        assert!(
            output.status.success(),
            "rule query failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8_lossy(&output.stdout);
        let active = text
            .lines()
            .find_map(|line| line.strip_prefix("ACTIVE="))
            .and_then(|value| value.trim().parse::<i64>().ok())
            .expect("active profile bitmask");
        let count = text
            .lines()
            .find_map(|line| line.strip_prefix("COUNT="))
            .and_then(|value| value.trim().parse::<usize>().ok())
            .expect("matching rule count");
        let rules = text
            .lines()
            .filter(|line| line.starts_with("RULE|"))
            .map(str::to_string)
            .collect::<Vec<_>>();
        assert_eq!(rules.len(), count, "every match should be reported: {text}");
        (active, rules)
    }

    fn port_open() -> bool {
        TcpStream::connect_timeout(
            &SocketAddr::from(([127, 0, 0, 1], 25565)),
            Duration::from_millis(500),
        )
        .is_ok()
    }

    struct EnvGuard(&'static str);
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            std::env::remove_var(self.0);
        }
    }

    let _guard = serial();
    let _scratch = scratch();

    // A fresh JRE under the test temp folder has no firewall rule. Copy it once
    // more so the failure phase also starts from a rule-free path.
    let java = minecraft::install_java(21, &mut |_, _| {}).expect("install Java 21");
    assert!(java.is_file(), "scratch Java should exist");
    let jre_root = java
        .parent()
        .expect("java bin folder")
        .parent()
        .expect("jre root");
    let failure_jre = ui_root().join("java-failure");
    copy_tree(jre_root, &failure_jre);
    let failure_java = failure_jre
        .join("bin")
        .join(java.file_name().expect("java.exe"));
    assert!(failure_java.is_file(), "failure Java copy should exist");
    assert!(
        !firewall::rule_installed(&java) && !firewall::rule_installed(&failure_java),
        "scratch JREs must start without a firewall rule"
    );
    eprintln!(
        "SCRATCH_JAVA={}\nFAILURE_JAVA={}\nRULE_NAME={}",
        java.display(),
        failure_java.display(),
        firewall::rule_name(&java)
    );

    let versions = minecraft::fetch_versions().expect("version manifest");
    let entry = versions
        .iter()
        .find(|v| v.id == "1.21.4")
        .or_else(|| versions.iter().find(|v| v.kind == "release"))
        .cloned()
        .expect("a release version");
    let dir = ui_root().join("servers").join("firewall-live");
    let _ = fs::remove_dir_all(&dir);

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.firewall_override = None;
    app.version_list = versions.clone();
    app.releases = vec![entry.id.clone()];
    app.java_list = minecraft::detect_java();
    let mut harness = harness(app);

    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    replace_text(&mut harness, "Server name", "Firewall live server");
    let dir_text = dir.to_string_lossy().replace('\\', "/");
    replace_text(&mut harness, "Server folder", &dir_text);
    harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Minecraft version")
        .click();
    harness.run_steps(2);
    harness
        .get_all_by_label(&entry.id)
        .last()
        .expect("version option in the combo")
        .click();
    harness.run_steps(2);
    harness.state_mut().new.ram = 2048;
    harness.run_steps(1);
    harness.get_by_label("Create server").click();
    wait_for_jobs(&mut harness, 300_000);
    let id = harness
        .state()
        .cfg
        .servers
        .first()
        .map(|s| s.id.clone())
        .expect("server created through the dialog");
    assert!(dir.join("server.jar").is_file(), "server jar downloaded");

    // Listen on every interface: this is the path that would trigger Windows'
    // own firewall prompt if the rule were missing or wrong.
    let mut props = Properties::load(&dir);
    props.set("server-ip", "");
    props.set("server-port", "25565");
    props.save(&dir).unwrap();
    harness.get_by_label("Console").click();
    harness.run_steps(2);

    // Phase 1: the real PowerShell helper exits nonzero, as it does when an
    // elevation is refused. Java must not start and the error must be visible.
    let failure_env = EnvGuard("CRAFTHOST_TEST_FORCE_FIREWALL_FAILURE");
    std::env::set_var("CRAFTHOST_TEST_FORCE_FIREWALL_FAILURE", "1");
    harness.state_mut().cfg.find_mut(&id).unwrap().java_path =
        failure_java.to_string_lossy().to_string();
    harness.get_by_label("Start server").click();
    wait_until(&mut harness, Duration::from_secs(20), |h| {
        h.state().firewall_prompt.is_some()
    });
    assert_eq!(harness.state().status_of(&id), Status::Stopped);
    assert!(
        harness
            .query_by_label("Stop Windows Firewall from asking about Java?")
            .is_some(),
        "the firewall dialog should be visible"
    );
    eprintln!("=== ELEVATION FAILURE INJECTED: no UAC prompt for this phase ===");
    harness.get_by_label("Allow Java").click();
    wait_until(&mut harness, Duration::from_secs(30), |h| {
        !h.state().firewall.running()
    });
    harness.run_steps(2);
    drop(failure_env);
    assert!(
        harness.state().firewall_helper_exit.is_none(),
        "a failed helper must not record a successful exit code"
    );
    let failure_toasts = harness
        .state()
        .toasts
        .iter()
        .map(|toast| (toast.error, toast.text.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        harness.state().status_of(&id),
        Status::Stopped,
        "a failed elevation must leave the server stopped: {failure_toasts:?}"
    );
    assert!(harness.state().firewall_prompt.is_none());
    assert!(
        harness
            .state()
            .runtimes
            .get(&id)
            .and_then(|runtime| runtime.pid())
            .is_none(),
        "a failed elevation must not launch Java"
    );
    assert!(
        failure_toasts
            .iter()
            .any(|(error, text)| *error && text.contains("helper exit 3")),
        "the failed helper should surface its exit code: {failure_toasts:?}"
    );
    assert!(
        !firewall::rule_installed(&failure_java),
        "a failed elevation must not create a rule for the failure JRE"
    );
    eprintln!(
        "ELEVATION_FAILURE_OK status=Stopped java_running=no error_visible=yes helper_exit=3"
    );

    // Phase 2: approve the real UAC prompt. The app should add the TCP rule and
    // start the server; the second Start then sees the rule without a dialog.
    harness.state_mut().toasts.clear();
    harness.state_mut().firewall_skipped.clear();
    harness.state_mut().cfg.find_mut(&id).unwrap().java_path = java.to_string_lossy().to_string();
    harness.get_by_label("Start server").click();
    wait_until(&mut harness, Duration::from_secs(20), |h| {
        h.state().firewall_prompt.is_some()
    });
    assert_eq!(harness.state().status_of(&id), Status::Stopped);
    eprintln!("=== UAC ALLOW: click Yes on the Windows UAC prompt now ===");
    harness.get_by_label("Allow Java").click();
    let deadline = Instant::now() + Duration::from_secs(240);
    loop {
        harness.step();
        let status = harness.state().status_of(&id);
        if status == Status::Running && !harness.state().firewall.running() {
            break;
        }
        if !harness.state().firewall.running() && status == Status::Stopped {
            let toasts = harness
                .state()
                .toasts
                .iter()
                .map(|toast| (toast.error, toast.text.clone()))
                .collect::<Vec<_>>();
            panic!(
                "Allow Java did not start the server: {toasts:?}\n{}",
                console_text(&harness, &id)
            );
        }
        assert!(
            Instant::now() < deadline,
            "the server did not come online after Allow Java; prompt_open={}, running={}\n{}",
            harness.state().firewall_prompt.is_some(),
            harness.state().firewall.running(),
            console_text(&harness, &id)
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(
        harness.state().firewall_helper_exit,
        Some(0),
        "the Allow Java helper should have exited 0"
    );
    eprintln!(
        "ALLOW_JAVA_HELPER_EXIT={} server_status=Running",
        harness.state().firewall_helper_exit.unwrap()
    );
    assert!(harness.state().firewall_prompt.is_none());

    let (active, rules) = rule_report(&java);
    eprintln!("FIREWALL_RULE_REPORT active={active} rules={rules:?}");
    assert_eq!(rules.len(), 1, "exactly one matching TCP rule: {rules:?}");
    let fields = rules[0].split('|').collect::<Vec<_>>();
    assert_eq!(fields.len(), 9, "rule report fields: {fields:?}");
    assert_eq!(fields[0], "RULE");
    assert!(fields[1].starts_with("Crafthost Java ("), "{fields:?}");
    assert_eq!(fields[2], "True", "Enabled: {fields:?}");
    assert_eq!(fields[3], "1", "Inbound: {fields:?}");
    assert_eq!(fields[4], "1", "Allow: {fields:?}");
    assert_eq!(fields[5], "6", "TCP: {fields:?}");
    assert_eq!(fields[7], "*", "any local port: {fields:?}");
    assert_eq!(
        fields[8].to_lowercase(),
        java.to_string_lossy().to_lowercase(),
        "exact java.exe path: {fields:?}"
    );
    assert!(firewall::rule_installed(&java));

    let deadline = Instant::now() + Duration::from_secs(20);
    while !port_open() {
        harness.step();
        assert!(
            Instant::now() < deadline,
            "the running server should accept TCP on 127.0.0.1:25565"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let pid = harness
        .state()
        .runtimes
        .get(&id)
        .and_then(|runtime| runtime.pid())
        .expect("running pid");

    // The next Start must not open the Crafthost dialog again; this is the
    // exact regression the request is about.
    harness.get_by_label("Stop").click();
    wait_until(&mut harness, Duration::from_secs(180), |h| {
        h.state().status_of(&id) == Status::Stopped
    });
    assert!(!pid_alive(pid), "Stop should reap the server process");
    assert!(
        harness.state().firewall_prompt.is_none(),
        "the rule already exists; no dialog on the next Start"
    );
    harness.get_by_label("Start server").click();
    harness.run_steps(3);
    assert!(
        harness.state().firewall_prompt.is_none(),
        "the next Start must see the rule and skip the dialog"
    );
    wait_until(&mut harness, Duration::from_secs(300), |h| {
        h.state().status_of(&id) == Status::Running
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    while !port_open() {
        harness.step();
        assert!(
            Instant::now() < deadline,
            "the second Start should be reachable on 127.0.0.1:25565"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    eprintln!("SECOND_START_OK status=Running firewall_dialog=no port_open=yes");
    harness.get_by_label("Stop").click();
    wait_until(&mut harness, Duration::from_secs(180), |h| {
        h.state().status_of(&id) == Status::Stopped
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    while port_open() {
        harness.step();
        assert!(
            Instant::now() < deadline,
            "the port should close after Stop"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    eprintln!("FIREWALL_LIVE_ALLOW_AND_SILENT_RESTART_OK");
}

// ------------------------------------------------------- loader creation mocks

/// A valid loader JAR with enough uncompressed padding to pass the server-JAR
/// size check. Fabric's launcher also carries the live `install.properties`
/// shape that Crafthost verifies.
fn loader_jar(properties: Option<(&str, &str)>) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        if let Some((game, loader)) = properties {
            writer
                .start_file(
                    "install.properties",
                    zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Stored),
                )
                .unwrap();
            writer
                .write_all(
                    format!("fabric-loader-version={loader}\ngame-version={game}\n").as_bytes(),
                )
                .unwrap();
        }
        writer
            .start_file(
                "META-INF/MANIFEST.MF",
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        writer
            .write_all(b"Manifest-Version: 1.0\nMain-Class: test.Installer\n\n")
            .unwrap();
        writer
            .start_file(
                "padding.bin",
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        writer.write_all(&vec![b'x'; 2048]).unwrap();
        writer.finish().unwrap();
    }
    cursor.into_inner()
}

/// Quilt's real generated launcher is a sub-1 KiB manifest-only JAR.
fn tiny_launcher_jar() -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        writer
            .start_file(
                "META-INF/MANIFEST.MF",
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        writer
            .write_all(
                b"Manifest-Version: 1.0\nMain-Class: org.quiltmc.loader.impl.launch.server.QuiltServerLauncher\n\n",
            )
            .unwrap();
        writer.finish().unwrap();
    }
    cursor.into_inner()
}

fn jar_entry_text(path: &Path, name: &str) -> String {
    let mut archive = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    let mut entry = archive.by_name(name).unwrap();
    let mut text = String::new();
    entry.read_to_string(&mut text).unwrap();
    text
}

/// Serves the four official metadata shapes and their artifacts over loopback,
/// including a Fabric launcher that can be made to fail.
fn loader_http(fail_fabric_download: bool) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let port = address.port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    let fabric_launcher = loader_jar(Some(("1.21.4", "0.16.10")));
    let generic_jar = loader_jar(None);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let read = stream.read(&mut chunk).unwrap_or(0);
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&request);
            let path = text
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_string();
            recorded.lock().unwrap().push(path.clone());
            let path = path.split('?').next().unwrap_or("/");
            let host = format!("127.0.0.1:{port}");
            let (status, content_type, body) = match path {
                "/fabric/v2/versions/loader/1.21.4" => (
                    "200 OK",
                    "application/json",
                    r#"[{"loader":{"version":"0.16.10","stable":true}}]"#.as_bytes().to_vec(),
                ),
                "/fabric/v2/versions/installer" => (
                    "200 OK",
                    "application/json",
                    format!(
                        r#"[{{"version":"1.1.2","url":"http://{host}/fabric-installer.jar","stable":true}}]"#
                    )
                    .into_bytes(),
                ),
                "/fabric/v2/versions/loader/1.21.4/0.16.10/1.1.2/server/jar" => {
                    if fail_fabric_download {
                        ("500 Internal Server Error", "text/plain", b"failed".to_vec())
                    } else {
                        (
                            "200 OK",
                            "application/java-archive",
                            fabric_launcher.clone(),
                        )
                    }
                }
                "/quilt/v3/versions/loader/1.21.4" => (
                    "200 OK",
                    "application/json",
                    r#"[{"loader":{"version":"0.26.0"}}]"#.as_bytes().to_vec(),
                ),
                "/quilt/v3/versions/installer" => (
                    "200 OK",
                    "application/json",
                    format!(
                        r#"[{{"version":"0.15.1","url":"http://{host}/quilt-installer.jar"}}]"#
                    )
                    .into_bytes(),
                ),
                "/quilt-installer.jar" | "/fabric-installer.jar" => {
                    ("200 OK", "application/java-archive", generic_jar.clone())
                }
                "/forge/net/minecraftforge/forge/maven-metadata.xml" => (
                    "200 OK",
                    "application/xml",
                    b"<metadata><versioning><versions><version>1.21.4-54.0.0</version></versions></versioning></metadata>".to_vec(),
                ),
                "/forge/net/minecraftforge/forge/1.21.4-54.0.0/forge-1.21.4-54.0.0-installer.jar" => {
                    ("200 OK", "application/java-archive", generic_jar.clone())
                }
                "/neoforge/net/neoforged/neoforge/maven-metadata.xml" => (
                    "200 OK",
                    "application/xml",
                    b"<metadata><versioning><versions><version>21.4.100</version></versions></versioning></metadata>".to_vec(),
                ),
                "/neoforge/net/neoforged/neoforge/21.4.100/neoforge-21.4.100-installer.jar" => {
                    ("200 OK", "application/java-archive", generic_jar.clone())
                }
                "/project/geyser/version" => (
                    "200 OK",
                    "application/json",
                    format!(
                        r#"[{{"files":[{{"url":"http://{host}/geyser.jar","filename":"Geyser-Fabric.jar","primary":true,"hashes":{{}}}}]}}]"#
                    )
                    .into_bytes(),
                ),
                "/geyser.jar" => ("200 OK", "application/java-archive", generic_jar.clone()),
                _ => ("404 Not Found", "text/plain", b"not found".to_vec()),
            };
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(&body).unwrap();
        }
    });
    (port, requests)
}

/// Replaces the Java installer process boundary in widget tests. The closure
/// still records the selected Java and exact installer arguments, and writes the
/// same artifact layout the real installers produce.
fn loader_installer_double(
    quilt_launcher: Vec<u8>,
    calls: Arc<Mutex<Vec<crafthost::loader::InstallerCall>>>,
) -> crafthost::loader::InstallerRunner {
    Arc::new(move |call| {
        calls.lock().unwrap().push(call.clone());
        assert!(
            call.installer.is_file(),
            "the installer should be downloaded"
        );
        assert!(
            !call.installer.starts_with(&call.dir),
            "the installer must live outside the empty install target"
        );
        assert!(
            fs::read_dir(&call.dir).unwrap().next().is_none(),
            "the official installer receives an empty staging directory"
        );
        match call.flavor {
            crafthost::loader::ServerFlavor::Quilt => {
                let nested = call.dir.join("server");
                fs::create_dir_all(nested.join("libraries/test")).unwrap();
                fs::write(nested.join("quilt-server-launch.jar"), &quilt_launcher).unwrap();
                fs::write(nested.join("libraries/test/quilt.jar"), b"x").unwrap();
            }
            crafthost::loader::ServerFlavor::Forge => {
                let args = call
                    .dir
                    .join("libraries/net/minecraftforge/forge/1.21.4-54.0.0");
                fs::create_dir_all(&args).unwrap();
                fs::write(
                    args.join("win_args.txt"),
                    b"-p libraries\nnet.minecraftforge.Main\n",
                )
                .unwrap();
                fs::write(
                    args.join("unix_args.txt"),
                    b"-p libraries\nnet.minecraftforge.Main\n",
                )
                .unwrap();
                fs::create_dir_all(
                    call.dir
                        .join("libraries/net/minecraftforge/forge/1.21.4-54.0.0"),
                )
                .unwrap();
            }
            crafthost::loader::ServerFlavor::NeoForge => {
                let args = call.dir.join("libraries/net/neoforged/neoforge/21.4.100");
                fs::create_dir_all(&args).unwrap();
                fs::write(args.join("win_args.txt"), b"-p libraries\nneoforge.Main\n").unwrap();
                fs::write(args.join("unix_args.txt"), b"-p libraries\nneoforge.Main\n").unwrap();
                fs::create_dir_all(call.dir.join("libraries/net/neoforged/neoforge/21.4.100"))
                    .unwrap();
            }
            crafthost::loader::ServerFlavor::Fabric => {
                return Err("Fabric must not run a Java installer".to_string());
            }
            crafthost::loader::ServerFlavor::Vanilla | crafthost::loader::ServerFlavor::Paper => {
                return Err("Vanilla and Paper must not run a Java installer".to_string());
            }
            _ => {
                return Err(format!(
                    "{} must not run a Java installer",
                    call.flavor.label()
                ))
            }
        }
        Ok(())
    })
}

fn choose_server_software(harness: &mut Harness<'_, App>, flavor: &str) {
    harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Server software")
        .click();
    harness.run_steps(2);
    harness
        .get_all_by_label(flavor)
        .last()
        .unwrap_or_else(|| panic!("{flavor} should be offered in Server software"))
        .click();
    harness.run_steps(2);
}

fn choose_minecraft_1_21_4(harness: &mut Harness<'_, App>) {
    harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Minecraft version")
        .click();
    harness.run_steps(2);
    harness
        .get_all_by_label("1.21.4")
        .last()
        .expect("1.21.4 release in the version popup")
        .click();
    harness.run_steps(2);
}

fn open_new_server_for_loader(harness: &mut Harness<'_, App>, name: &str, target: &Path) {
    let _ = fs::remove_dir_all(target);
    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    replace_text(harness, "Server name", name);
    replace_text(
        harness,
        "Server folder",
        &target.to_string_lossy().replace('\\', "/"),
    );
    choose_minecraft_1_21_4(harness);
}

fn wait_for_loader_list(harness: &mut Harness<'_, App>, flavor: &str) {
    wait_until(harness, Duration::from_secs(8), |harness| {
        harness
            .query_by_role_and_label(egui::accesskit::Role::ComboBox, "Loader version")
            .is_some()
            && !harness.state().loader_catalog.versions.is_empty()
    });
    assert!(
        harness
            .state()
            .loader_catalog
            .versions
            .iter()
            .any(|version| version.game == "1.21.4"),
        "{flavor} metadata should belong to the selected game version"
    );
    assert_eq!(
        harness.state().new.loader_version,
        harness.state().loader_catalog.versions[0].id,
        "the recommended {flavor} build should be selected without opening the picker"
    );
}

#[test]
fn loader_creation_works_for_all_four_stacks_and_builds_the_right_launch_targets() {
    let _guard = serial();
    let _scratch = scratch();
    let (port, requests) = loader_http(false);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let quilt_launcher = tiny_launcher_jar();
    let mut app = make_app(&egui::Context::default(), Vec::new());
    app.loader_sources = crafthost::loader::Sources {
        fabric: format!("http://127.0.0.1:{port}/fabric/v2"),
        quilt: format!("http://127.0.0.1:{port}/quilt/v3"),
        forge: format!("http://127.0.0.1:{port}/forge"),
        neoforge: format!("http://127.0.0.1:{port}/neoforge"),
    };
    app.software_sources.modrinth = format!("http://127.0.0.1:{port}");
    app.java_list = vec![JavaInstall {
        path: "C:/fake/java.exe".to_string(),
        version: Some("21.0.1".to_string()),
    }];
    app.installer_runner = loader_installer_double(quilt_launcher.clone(), calls.clone());
    let mut harness = harness(app);

    for (flavor, folder, software) in [
        ("Fabric", "loader-fabric", "Fabric"),
        ("Quilt", "loader-quilt", "Quilt"),
        ("Forge", "loader-forge", "Forge"),
        ("NeoForge", "loader-neoforge", "NeoForge"),
    ] {
        let target = ui_root().join("servers").join(folder);
        let name = format!("{flavor} loader");
        open_new_server_for_loader(&mut harness, &name, &target);
        harness.state_mut().new.geyser = flavor == "Fabric";
        choose_server_software(&mut harness, flavor);
        wait_for_loader_list(&mut harness, flavor);
        assert_inside(
            "loader creation",
            "Loader version",
            combo_bounds(&harness, "Loader version"),
            screen(),
        );
        assert_inside(
            "loader creation",
            "Create server",
            bounds(&harness, "Create server"),
            screen(),
        );
        harness.get_by_label("Create server").click();
        wait_for_jobs(&mut harness, 10_000);
        assert!(
            harness.state().jobs.is_empty(),
            "{flavor} creation should settle its job"
        );

        let cfg = harness
            .state()
            .cfg
            .servers
            .iter()
            .find(|server| server.dir == target)
            .unwrap_or_else(|| panic!("{flavor} creation should register a server"));
        assert_eq!(cfg.name, name);
        assert_eq!(cfg.software, software);
        assert_eq!(cfg.version, "1.21.4");
        assert_eq!(cfg.memory_max_mb, 4096);
        assert!(
            cfg.java_path.is_empty(),
            "{flavor} must not persist a temporary installer runtime; the first Start resolves and copies one into the server folder"
        );
        assert!(fs::read_to_string(target.join("eula.txt"))
            .unwrap()
            .contains("eula=true"));
        assert!(cfg.has_launch_target(), "{flavor} should be launchable");
        if flavor == "Fabric" {
            assert!(target.join("mods/Geyser-Fabric.jar").is_file());
            assert!(target.join("config/Geyser-Fabric/config.yml").is_file());
        }
        assert!(
            !target.read_dir().unwrap().flatten().any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with(".crafthost-")),
            "{flavor} should leave no staging or installer files"
        );
        match flavor {
            "Fabric" => {
                assert_eq!(cfg.jar, "fabric-server-launch.jar");
                assert!(cfg.launch_args.is_empty());
                assert_eq!(
                    jar_entry_text(
                        &target.join("fabric-server-launch.jar"),
                        "install.properties"
                    ),
                    "fabric-loader-version=0.16.10\ngame-version=1.21.4\n"
                );
            }
            "Quilt" => {
                assert_eq!(cfg.jar, "quilt-server-launch.jar");
                assert!(cfg.launch_args.is_empty());
                let quilt_launcher_bytes =
                    fs::read(target.join("quilt-server-launch.jar")).unwrap();
                assert_eq!(quilt_launcher_bytes, quilt_launcher);
                assert!(
                    quilt_launcher_bytes.len() < 1024,
                    "the real Quilt launcher is a tiny manifest-only JAR"
                );
                assert!(target.join("libraries/test/quilt.jar").is_file());
                assert!(!target.join("server").exists());
                assert!(!target.join(".crafthost-quilt-installer.jar").exists());
            }
            "Forge" => {
                assert!(cfg.jar.is_empty());
                assert!(cfg
                    .launch_args
                    .contains("minecraftforge/forge/1.21.4-54.0.0"));
                assert!(cfg.launch_args.ends_with(if cfg!(windows) {
                    "win_args.txt"
                } else {
                    "unix_args.txt"
                }));
                assert!(target.join(&cfg.launch_args).is_file());
                assert!(!target.join(".crafthost-installer.jar").exists());
            }
            "NeoForge" => {
                assert!(cfg.jar.is_empty());
                assert!(cfg.launch_args.contains("neoforged/neoforge/21.4.100"));
                assert!(cfg.launch_args.ends_with(if cfg!(windows) {
                    "win_args.txt"
                } else {
                    "unix_args.txt"
                }));
                assert!(target.join(&cfg.launch_args).is_file());
                assert!(!target.join(".crafthost-installer.jar").exists());
            }
            _ => unreachable!(),
        }
        assert!(
            !target
                .parent()
                .unwrap()
                .read_dir()
                .unwrap()
                .flatten()
                .any(|entry| entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".crafthost-create-")),
            "{flavor} should remove its sibling staging folder"
        );
        assert!(
            !target
                .parent()
                .unwrap()
                .read_dir()
                .unwrap()
                .flatten()
                .any(|entry| entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".crafthost-installer-")),
            "{flavor} should remove its downloaded installer and logs"
        );
        harness.run_steps(2);
    }

    let calls = calls.lock().unwrap();
    assert_eq!(
        calls.len(),
        3,
        "Quilt, Forge and NeoForge each invoke Java once"
    );
    assert!(calls.iter().all(|call| call.java == "C:/fake/java.exe"));
    assert!(calls.iter().any(|call| {
        call.flavor == crafthost::loader::ServerFlavor::Quilt
            && call.args.iter().any(|arg| arg == "--download-server")
    }));
    assert!(calls.iter().any(|call| {
        call.flavor == crafthost::loader::ServerFlavor::Forge
            && call.args.iter().any(|arg| arg == "--installServer")
    }));
    assert!(calls.iter().any(|call| {
        call.flavor == crafthost::loader::ServerFlavor::NeoForge
            && call.args.iter().any(|arg| arg == "--installServer")
    }));
    drop(calls);
    let requests = requests.lock().unwrap();
    for path in [
        "/fabric/v2/versions/loader/1.21.4",
        "/fabric/v2/versions/installer",
        "/quilt/v3/versions/loader/1.21.4",
        "/quilt/v3/versions/installer",
        "/forge/net/minecraftforge/forge/maven-metadata.xml",
        "/neoforge/net/neoforged/neoforge/maven-metadata.xml",
    ] {
        assert!(
            requests.iter().any(|request| request == path),
            "the live metadata request {path} should have been used"
        );
    }
}

#[test]
fn java_17_is_reported_for_a_java_21_loader_game_before_downloading() {
    let _guard = serial();
    let _scratch = scratch();
    let (port, requests) = loader_http(false);
    let mut app = make_app(&egui::Context::default(), Vec::new());
    app.loader_sources = crafthost::loader::Sources {
        fabric: format!("http://127.0.0.1:{port}/fabric/v2"),
        quilt: format!("http://127.0.0.1:{port}/quilt/v3"),
        forge: format!("http://127.0.0.1:{port}/forge"),
        neoforge: format!("http://127.0.0.1:{port}/neoforge"),
    };
    app.java_list = vec![JavaInstall {
        path: "C:/fake/java17.exe".to_string(),
        version: Some("17.0.1".to_string()),
    }];
    let mut harness = harness(app);
    let target = ui_root().join("servers").join("java17-forge");
    let _ = fs::remove_dir_all(&target);
    open_new_server_for_loader(&mut harness, "Old Java Forge", &target);
    choose_server_software(&mut harness, "Forge");
    wait_for_loader_list(&mut harness, "Forge");
    harness.get_by_label("Create server").click();
    wait_for_jobs(&mut harness, 10_000);
    assert!(
        !target.exists(),
        "Java 17 must not create a 1.21.4 Forge folder"
    );
    assert!(
        harness.state().toasts.iter().any(|toast| {
            toast.error && toast.text.contains("Java 21") && toast.text.contains("Forge")
        }),
        "the failure should name Java 21: {:?}",
        harness
            .state()
            .toasts
            .iter()
            .map(|toast| &toast.text)
            .collect::<Vec<_>>()
    );
    assert!(
        !harness
            .state()
            .jobs
            .iter()
            .any(|job| !job.finished && matches!(job.kind, JobKind::LoaderCreate { .. })),
        "the failed creation should settle without leaving a running job"
    );
    let requests = requests.lock().unwrap();
    assert!(
        !requests.iter().any(|path| path.ends_with("-installer.jar")),
        "no installer artifact should be downloaded when Java is too old"
    );
}

#[test]
fn the_loader_form_fits_the_minimum_window() {
    let _guard = serial();
    let _scratch = scratch();
    let (port, _requests) = loader_http(false);
    let mut app = make_app(&egui::Context::default(), Vec::new());
    app.loader_sources = crafthost::loader::Sources {
        fabric: format!("http://127.0.0.1:{port}/fabric/v2"),
        quilt: format!("http://127.0.0.1:{port}/quilt/v3"),
        forge: format!("http://127.0.0.1:{port}/forge"),
        neoforge: format!("http://127.0.0.1:{port}/neoforge"),
    };
    app.version_list = vec![VersionEntry {
        id: "1.21.4".to_string(),
        kind: "release".to_string(),
        url: String::new(),
    }];
    app.releases = vec!["1.21.4".to_string()];
    let mut harness = harness_sized(app, egui::vec2(1020.0, 640.0));
    let area = (0.0, 0.0, 1020.0, 640.0);
    let target = ui_root().join("servers").join("loader-min-window");
    open_new_server_for_loader(&mut harness, "Loader min", &target);
    choose_server_software(&mut harness, "Forge");
    wait_for_loader_list(&mut harness, "Forge");
    for label in [
        "Server software",
        "Loader version",
        "Gameplay preset",
        "Create server",
        "Cancel",
    ] {
        assert_inside(
            "loader form at minimum size",
            label,
            if matches!(
                label,
                "Server software" | "Loader version" | "Gameplay preset"
            ) {
                combo_bounds(&harness, label)
            } else {
                bounds(&harness, label)
            },
            area,
        );
    }
}

#[test]
fn a_loader_download_failure_leaves_no_server_or_staging_folder() {
    let _guard = serial();
    let _scratch = scratch();
    let (port, _requests) = loader_http(true);
    let target = ui_root().join("servers").join("loader-failed-download");
    let _ = fs::remove_dir_all(&target);
    let mut app = make_app(&egui::Context::default(), Vec::new());
    app.loader_sources = crafthost::loader::Sources {
        fabric: format!("http://127.0.0.1:{port}/fabric/v2"),
        quilt: format!("http://127.0.0.1:{port}/quilt/v3"),
        forge: format!("http://127.0.0.1:{port}/forge"),
        neoforge: format!("http://127.0.0.1:{port}/neoforge"),
    };
    let mut harness = harness(app);
    open_new_server_for_loader(&mut harness, "Broken Fabric", &target);
    choose_server_software(&mut harness, "Fabric");
    wait_for_loader_list(&mut harness, "Fabric");
    harness.get_by_label("Create server").click();
    wait_for_jobs(&mut harness, 10_000);

    assert!(
        !target.exists(),
        "a failed download must not leave a server folder"
    );
    assert!(
        harness.state().cfg.servers.is_empty(),
        "a failed loader install must not register a server"
    );
    assert!(harness.state().new.pending.is_none());
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("failed") && toast.text.contains("Fabric")),
        "the failed creation should be reported: {:?}",
        harness
            .state()
            .toasts
            .iter()
            .map(|toast| &toast.text)
            .collect::<Vec<_>>()
    );
    assert!(
        !target
            .parent()
            .unwrap()
            .read_dir()
            .unwrap()
            .flatten()
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with(".crafthost-create-")),
        "a failed loader download must remove its staging folder"
    );
}

#[test]
fn cancelling_a_loader_install_removes_staging_and_creates_no_server() {
    let _guard = serial();
    let _scratch = scratch();
    let (port, _requests) = loader_http(false);
    let mut app = make_app(&egui::Context::default(), Vec::new());
    app.loader_sources = crafthost::loader::Sources {
        fabric: format!("http://127.0.0.1:{port}/fabric/v2"),
        quilt: format!("http://127.0.0.1:{port}/quilt/v3"),
        forge: format!("http://127.0.0.1:{port}/forge"),
        neoforge: format!("http://127.0.0.1:{port}/neoforge"),
    };
    app.java_list = vec![JavaInstall {
        path: "C:/fake/java.exe".to_string(),
        version: Some("21.0.1".to_string()),
    }];
    let runner: crafthost::loader::InstallerRunner = Arc::new(|_| {
        std::thread::sleep(Duration::from_secs(2));
        Ok(())
    });
    app.installer_runner = runner;
    let mut harness = harness(app);
    let target = ui_root().join("servers").join("quilt-cancelled");
    let _ = fs::remove_dir_all(&target);
    open_new_server_for_loader(&mut harness, "Cancelled Quilt", &target);
    choose_server_software(&mut harness, "Quilt");
    wait_for_loader_list(&mut harness, "Quilt");
    harness.get_by_label("Create server").click();
    harness.run_steps(2);
    assert!(
        harness.query_by_label("Cancel install").is_some(),
        "the pending loader dialog should offer cancellation"
    );
    harness.get_by_label("Cancel install").click();
    harness.run_steps(2);
    wait_for_jobs(&mut harness, 10_000);

    assert!(
        !target.exists(),
        "a cancelled install must not leave a server folder"
    );
    assert!(harness.state().cfg.servers.is_empty());
    assert!(harness.state().new.pending.is_none());
    let staging_parent = target.parent().unwrap();
    let has_staging = fs::read_dir(staging_parent)
        .map(|entries| {
            entries.flatten().any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".crafthost-create-")
            })
        })
        .unwrap_or(false);
    assert!(
        !has_staging,
        "cancellation must remove the sibling staging folder"
    );
    // A user-initiated cancel is reported as information, not as an error, but
    // it is still never silent: the toast names it and the returned form keeps
    // the full explanation.
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| { toast.text.contains("cancelled") && toast.text.contains("Quilt") }),
        "cancellation should be reported honestly: {:?}",
        harness
            .state()
            .toasts
            .iter()
            .map(|toast| &toast.text)
            .collect::<Vec<_>>()
    );
    assert!(
        harness
            .state()
            .new
            .error
            .as_deref()
            .is_some_and(|error| error.contains("cancelled")),
        "the returned form must explain that nothing was created"
    );
    harness.get_by_label("Cancel").click();
    harness.run_steps(2);
}

#[test]
fn every_java_loader_reports_missing_java_without_creating_anything() {
    let _guard = serial();
    let _scratch = scratch();
    let (port, requests) = loader_http(false);
    let mut app = make_app(&egui::Context::default(), Vec::new());
    app.loader_sources = crafthost::loader::Sources {
        fabric: format!("http://127.0.0.1:{port}/fabric/v2"),
        quilt: format!("http://127.0.0.1:{port}/quilt/v3"),
        forge: format!("http://127.0.0.1:{port}/forge"),
        neoforge: format!("http://127.0.0.1:{port}/neoforge"),
    };
    let calls = Arc::new(Mutex::new(Vec::new()));
    app.installer_runner = loader_installer_double(tiny_launcher_jar(), calls.clone());
    app.java_list.clear();
    let mut harness = harness(app);

    for (flavor, folder) in [
        ("Quilt", "java-missing-quilt"),
        ("Forge", "java-missing-forge"),
        ("NeoForge", "java-missing-neo"),
    ] {
        let target = ui_root().join("servers").join(folder);
        let _ = fs::remove_dir_all(&target);
        open_new_server_for_loader(&mut harness, &format!("{flavor} needs Java"), &target);
        choose_server_software(&mut harness, flavor);
        wait_for_loader_list(&mut harness, flavor);
        harness.get_by_label("Create server").click();
        wait_for_jobs(&mut harness, 10_000);
        assert!(
            !target.exists(),
            "{flavor} must not create a folder when Java is missing and auto install is off"
        );
        assert!(harness.state().cfg.servers.is_empty());
        assert!(harness.state().new.pending.is_none());
        assert!(
            harness.state().toasts.iter().any(|toast| {
                toast.error && toast.text.contains("Java 21") && toast.text.contains(flavor)
            }),
            "the failure should name Java and {flavor}: {:?}",
            harness
                .state()
                .toasts
                .iter()
                .map(|toast| &toast.text)
                .collect::<Vec<_>>()
        );
        assert!(
            !harness
                .state()
                .jobs
                .iter()
                .any(|job| !job.finished && matches!(job.kind, JobKind::LoaderCreate { .. })),
            "the failed creation should settle without leaving a running job"
        );
        harness.get_by_label("Cancel").click();
        harness.run_steps(2);
    }
    assert!(
        calls.lock().unwrap().is_empty(),
        "no installer may run without Java"
    );
    let requests = requests.lock().unwrap();
    assert!(
        !requests.iter().any(|path| path.ends_with("-installer.jar")),
        "no installer artifact should be downloaded after the Java refusal"
    );
}

#[test]
fn new_server_auto_start_hands_java_resolution_to_start_instead_of_checking_shared_cache() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("auto-create-java");
    let cache = java_runtime::shared_runtime_root(21);
    fs::create_dir_all(cache.join("bin")).unwrap();
    fs::write(
        cache
            .join("bin")
            .join(if cfg!(windows) { "java.exe" } else { "java" }),
        b"fake shared java",
    )
    .unwrap();
    fs::write(cache.join("bin/release"), "JAVA_VERSION=\"21.0.5\"\n").unwrap();
    java_runtime::write_manifest(&cache, 21, "21.0.5+11-LTS", "shared cache", None, None).unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("auto-create-java", "Auto Create", &dir)],
    );
    app.java_auto_download = true;
    app.java_list.clear();
    app.firewall_override = Some(true);
    app.pending_auto_start = Some("auto-create-java".to_string());
    let job = running_job(
        Some("auto-create-java"),
        Some(&dir),
        JobKind::ServerDownload {
            server_id: "auto-create-java".to_string(),
            version: "1.21.4".to_string(),
            software: "Vanilla".to_string(),
            initial: true,
            cancel: None,
            created_dir: false,
            geyser_port: None,
        },
    );
    if let Ok(mut progress) = job.progress.lock() {
        progress.done = true;
    }
    app.jobs.push(job);
    app.tick(&ctx);

    assert!(
        app.jobs
            .iter()
            .any(|job| matches!(&job.kind, JobKind::Java { .. }) && !job.finished),
        "the New Server completion must let Start resolve Java, not stop on an empty server-folder path"
    );
    assert!(
        app.pending_auto_start.is_none(),
        "the creation auto-start flag must be consumed exactly once"
    );
    assert!(
        app.pending_java_start.as_deref() == Some("auto-create-java"),
        "Start must queue the launch after the shared cache has been copied"
    );
}

#[test]
fn start_replaces_a_tampered_server_runtime_from_the_shared_cache() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("tampered-own-java");
    let root = java_runtime::runtime_root(&dir);
    fs::create_dir_all(root.join("bin")).unwrap();
    let own_java = root
        .join("bin")
        .join(if cfg!(windows) { "java.exe" } else { "java" });
    fs::write(&own_java, b"original java").unwrap();
    fs::write(root.join("bin/release"), "JAVA_VERSION=\"21.0.5\"\n").unwrap();
    java_runtime::write_manifest(&root, 21, "21.0.5", "server folder", None, None).unwrap();
    fs::write(&own_java, b"tampered java").unwrap();

    let cache = java_runtime::shared_runtime_root(21);
    fs::create_dir_all(cache.join("bin")).unwrap();
    fs::write(
        cache
            .join("bin")
            .join(if cfg!(windows) { "java.exe" } else { "java" }),
        b"shared java",
    )
    .unwrap();
    fs::write(cache.join("bin/release"), "JAVA_VERSION=\"21.0.5\"\n").unwrap();
    java_runtime::write_manifest(&cache, 21, "21.0.5", "shared cache", None, None).unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("tampered-own-java", "Tampered", &dir)],
    );
    app.java_auto_download = true;
    app.java_list.clear();
    app.firewall_override = Some(true);
    app.start_server("tampered-own-java");
    assert!(
        app.jobs
            .iter()
            .any(|job| matches!(&job.kind, JobKind::Java { .. })),
        "a modified java.exe must be replaced, not launched"
    );

    let mut harness = harness(app);
    wait_for_jobs(&mut harness, 30_000);
    let cfg = harness
        .state()
        .cfg
        .find("tampered-own-java")
        .expect("the server config");
    let info = java_runtime::server_runtime(cfg).expect("the replacement runtime");
    assert_eq!(fs::read(&info.java).unwrap(), b"shared java");
    assert_eq!(info.manifest.source_server.as_deref(), Some("shared cache"));
}

#[test]
fn automatic_java_cleanup_runs_once_after_a_new_version_and_shows_its_log() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("auto-java-cleanup");
    let root = java_runtime::runtime_root(&dir);
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::write(
        root.join("bin")
            .join(if cfg!(windows) { "java.exe" } else { "java" }),
        b"server java",
    )
    .unwrap();
    fs::write(root.join("bin/release"), "JAVA_VERSION=\"21.0.5\"\n").unwrap();
    java_runtime::write_manifest(&root, 21, "21.0.5", "server folder", None, None).unwrap();

    let cache17 = java_runtime::shared_runtime_root(17);
    fs::create_dir_all(cache17.join("bin")).unwrap();
    fs::write(
        cache17
            .join("bin")
            .join(if cfg!(windows) { "java.exe" } else { "java" }),
        b"unused cache java",
    )
    .unwrap();
    java_runtime::write_manifest(&cache17, 17, "17.0.13", "shared cache", None, None).unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("auto-java-cleanup", "Auto cleanup", &dir)],
    );
    app.java_cleanup.pending_auto = true;
    app.java_runtimes_open = true;
    let mut harness = harness(app);
    wait_until(&mut harness, Duration::from_secs(5), |harness| {
        !harness.state().java_cleanup.is_running() && harness.state().java_cleanup.report.is_some()
    });
    harness.run_steps(3);

    let report = harness
        .state()
        .java_cleanup
        .report
        .clone()
        .expect("the automatic cleanup report");
    assert!(report.automatic, "startup cleanup must be marked automatic");
    assert!(
        report.removed().any(|entry| entry.copy.path == cache17),
        "the unused Java 17 cache must be in the removed list"
    );
    assert!(
        report.kept().any(|entry| entry.copy.path == root),
        "the server's Java 21 copy must be in the kept list"
    );
    assert!(!cache17.exists(), "the unused cache must be deleted");
    assert!(root.exists(), "the server's Java must stay");
    assert_eq!(
        harness.state().cfg.java_cleanup_version,
        crafthost::version::VERSION,
        "finishing the cleanup must record the app version"
    );
    harness.get_by_label("Cleanup log (2 copies)");
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("Java cleanup freed")),
        "the automatic result must be visible as a toast"
    );
}

#[test]
fn java_cleanup_panel_button_runs_the_same_check() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("manual-java-cleanup");
    let root = java_runtime::runtime_root(&dir);
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::write(
        root.join("bin")
            .join(if cfg!(windows) { "java.exe" } else { "java" }),
        b"server java",
    )
    .unwrap();
    java_runtime::write_manifest(&root, 21, "21.0.5", "server folder", None, None).unwrap();

    let cache17 = java_runtime::shared_runtime_root(17);
    fs::create_dir_all(cache17.join("bin")).unwrap();
    fs::write(
        cache17
            .join("bin")
            .join(if cfg!(windows) { "java.exe" } else { "java" }),
        b"unused cache java",
    )
    .unwrap();
    java_runtime::write_manifest(&cache17, 17, "17.0.13", "shared cache", None, None).unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("manual-java-cleanup", "Manual cleanup", &dir)],
    );
    app.java_runtimes_open = true;
    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label("Clean up now").click();
    wait_until(&mut harness, Duration::from_secs(5), |harness| {
        !harness.state().java_cleanup.is_running() && harness.state().java_cleanup.report.is_some()
    });
    harness.run_steps(3);

    let report = harness
        .state()
        .java_cleanup
        .report
        .clone()
        .expect("the manual cleanup report");
    assert!(!report.automatic, "the button must run a manual cleanup");
    assert!(
        !cache17.exists(),
        "the manual run must remove the unused cache"
    );
    assert!(root.exists(), "the manual run must keep the server Java");
    assert_eq!(
        harness.state().cfg.java_cleanup_version,
        crafthost::version::VERSION
    );
    harness.get_by_label("Cleanup log (2 copies)");
    harness.get_by_label("Kept (1)");
    harness.get_by_label("Removed (1)");
}

#[test]
fn removing_a_java_runtime_is_refused_while_its_job_is_running() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("remove-busy-java");
    let root = java_runtime::runtime_root(&dir);
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::write(
        root.join("bin")
            .join(if cfg!(windows) { "java.exe" } else { "java" }),
        b"fake java",
    )
    .unwrap();
    java_runtime::write_manifest(&root, 21, "21.0.5", "server folder", None, None).unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config("remove-busy-java", "Busy", &dir)]);
    let job = running_job(
        Some("remove-busy-java"),
        Some(&dir),
        JobKind::Java {
            cancel: Arc::new(AtomicBool::new(false)),
            result: Arc::new(Mutex::new(None)),
        },
    );
    app.jobs.push(job);
    app.remove_java_runtime("remove-busy-java");
    assert!(
        root.exists(),
        "the runtime must survive an in-flight Java job"
    );
    assert!(
        app.toasts
            .iter()
            .any(|toast| toast.error && toast.text.contains("background work")),
        "the refusal must explain why removal is blocked: {:?}",
        app.toasts
            .iter()
            .map(|toast| &toast.text)
            .collect::<Vec<_>>()
    );
}

#[test]
fn removing_a_runtime_is_refused_for_a_duplicate_config_in_the_same_folder() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("remove-duplicate-folder");
    let root = java_runtime::runtime_root(&dir);
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::write(
        root.join("bin")
            .join(if cfg!(windows) { "java.exe" } else { "java" }),
        b"fake java",
    )
    .unwrap();
    java_runtime::write_manifest(&root, 21, "21.0.5", "server folder", None, None).unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![
            server_config("duplicate-a", "Duplicate A", &dir),
            server_config("duplicate-b", "Duplicate B", &dir),
        ],
    );
    app.remove_java_runtime("duplicate-a");
    assert!(
        root.exists(),
        "a runtime shared by a second config must not be deleted"
    );
    assert!(
        app.toasts
            .iter()
            .any(|toast| toast.error && toast.text.contains("still referenced")),
        "the refusal must name the other config: {:?}",
        app.toasts
            .iter()
            .map(|toast| &toast.text)
            .collect::<Vec<_>>()
    );
}

#[test]
fn duplicate_config_start_is_refused_while_the_shared_folder_is_running() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("duplicate-start");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![
            server_config("duplicate-start-a", "Duplicate A", &dir),
            server_config("duplicate-start-b", "Duplicate B", &dir),
        ],
    );
    let runtime = Runtime::new(&ctx);
    runtime.shared.lock().status = Status::Running;
    app.runtimes
        .insert("duplicate-start-a".to_string(), runtime);
    app.start_server("duplicate-start-b");
    assert_eq!(
        app.status_of("duplicate-start-b"),
        Status::Stopped,
        "a second config for the same folder must not start another JVM"
    );
    assert!(app.jobs.is_empty(), "nothing should have been launched");
}

#[test]
fn start_is_refused_while_that_servers_java_is_being_replaced() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("java-replacing-start");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("java-replacing-start", "Replacing", &dir)],
    );
    app.java_list = vec![JavaInstall {
        path: dir.join("fake-java.exe").to_string_lossy().into_owned(),
        version: Some("21".to_string()),
    }];
    let job = running_job(
        Some("java-replacing-start"),
        Some(&dir),
        JobKind::Java {
            cancel: Arc::new(AtomicBool::new(false)),
            result: Arc::new(Mutex::new(None)),
        },
    );
    app.jobs.push(job);
    app.start_server("java-replacing-start");
    assert_eq!(
        app.jobs.len(),
        1,
        "Start must not add a launch while the runtime is being replaced"
    );
    assert!(
        app.toasts
            .iter()
            .any(|toast| toast.text.contains("Java is being prepared")),
        "the refusal should be explained: {:?}",
        app.toasts
            .iter()
            .map(|toast| &toast.text)
            .collect::<Vec<_>>()
    );
}

#[test]
fn retry_java_install_keeps_the_server_that_started_the_install() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("retry-target");
    let root = java_runtime::runtime_root(&dir);
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::write(
        root.join("bin")
            .join(if cfg!(windows) { "java.exe" } else { "java" }),
        b"fake java",
    )
    .unwrap();
    java_runtime::write_manifest(&root, 21, "21.0.5", "server folder", None, None).unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config("retry-target", "Retry", &dir)]);
    app.selected = Some("different-selection".to_string());
    app.java_setup.server_id = Some("retry-target".to_string());
    app.java_setup.major = 21;
    app.retry_java_install(21);
    let job = app.jobs.last().expect("the retried Java job");
    assert_eq!(job.server.as_deref(), Some("retry-target"));
    wait_for_jobs(&mut harness(app), 30_000);
}

#[test]
fn start_reuses_a_verified_shared_java_cache_without_network_and_places_a_server_copy() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("auto-java-copy");
    let cache = java_runtime::shared_runtime_root(21);
    fs::create_dir_all(cache.join("bin")).unwrap();
    let cache_java = cache
        .join("bin")
        .join(if cfg!(windows) { "java.exe" } else { "java" });
    fs::write(&cache_java, b"fake shared java").unwrap();
    fs::write(cache.join("bin/release"), "JAVA_VERSION=\"21.0.5\"\n").unwrap();
    java_runtime::write_manifest(&cache, 21, "21.0.5+11-LTS", "shared cache", None, None).unwrap();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("auto-java-copy", "Auto Java", &dir)],
    );
    app.java_auto_download = true;
    app.java_list.clear();
    app.firewall_override = Some(true);
    app.start_server("auto-java-copy");
    assert!(
        app.jobs
            .iter()
            .any(|job| matches!(&job.kind, JobKind::Java { .. })),
        "Start must resolve/download Java instead of stopping at a toast"
    );

    let mut harness = harness(app);
    wait_for_jobs(&mut harness, 30_000);
    let cfg = harness
        .state()
        .cfg
        .find("auto-java-copy")
        .expect("the server config");
    let root = java_runtime::runtime_root(&dir);
    assert!(
        cfg.java_path.starts_with(root.to_string_lossy().as_ref()),
        "the completed job must adopt the copy in the server folder: {}",
        cfg.java_path
    );
    let info = java_runtime::server_runtime(cfg).expect("the server-folder runtime");
    assert_eq!(info.manifest.major, 21);
    assert_eq!(info.manifest.source_server.as_deref(), Some("shared cache"));
    assert!(
        java_runtime::shared_runtime_root(21).exists(),
        "reuse from the cache must not delete the cache"
    );

    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    assert!(
        harness.query_by_label("Remove cache...").is_some(),
        "Settings must show the shared download cache and offer its removal"
    );
    harness.get_by_label("Remove cache...").click();
    harness.run_steps(2);
    harness.get_by_label("Remove cache").click();
    harness.run_steps(2);
    assert!(
        !java_runtime::shared_runtime_root(21).exists(),
        "the confirmed shared-cache removal must delete only that cache"
    );
    assert!(
        java_runtime::server_runtime(
            harness
                .state()
                .cfg
                .find("auto-java-copy")
                .expect("the server config")
        )
        .is_some(),
        "removing the cache must not remove the server's own copy"
    );
}

#[test]
fn java_runtime_settings_show_provenance_disk_usage_and_removal_warning() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("java-runtime-settings");
    let root = java_runtime::runtime_root(&dir);
    fs::create_dir_all(root.join("bin")).unwrap();
    let java = root
        .join("bin")
        .join(if cfg!(windows) { "java.exe" } else { "java" });
    fs::write(&java, b"fake java executable").unwrap();
    java_runtime::write_manifest(
        &root,
        21,
        "21.0.5+11-LTS",
        "reused from",
        Some("Source Server".to_string()),
        None,
    )
    .unwrap();

    let ctx = egui::Context::default();
    let mut cfg = server_config("java-runtime-settings", "Runtime settings", &dir);
    cfg.java_path = java.to_string_lossy().into_owned();
    let mut app = make_app(&ctx, vec![cfg]);
    app.java_list = vec![JavaInstall {
        path: java.to_string_lossy().into_owned(),
        version: Some("21".to_string()),
    }];
    let mut harness = harness(app);
    harness.get_by_label("Settings").click();
    harness.run_steps(2);

    harness.get_by_label("Java stored in this server folder");
    harness.get_by_label("reused from (Source Server)");
    assert!(
        harness.query_by_label("Remove Java runtime...").is_some(),
        "Settings must offer removal for the server-folder runtime"
    );

    harness.get_by_label("Remove Java runtime...").click();
    harness.run_steps(2);
    assert!(
        harness.query_by_label("Remove runtime").is_some(),
        "removal must require a second, explicit click"
    );
    assert!(
        root.exists(),
        "nothing may be removed before the warning is confirmed"
    );

    harness.get_by_label("Remove runtime").click();
    harness.run_steps(2);
    assert!(!root.exists(), "the removed runtime folder must be gone");
    assert!(
        harness
            .state()
            .cfg
            .find("java-runtime-settings")
            .is_some_and(|cfg| cfg.java_path.is_empty()),
        "the stored config must stop pointing at the deleted executable"
    );
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| { !toast.error && toast.text.contains("Removed the Java runtime") }),
        "the removal should be reported: {:?}",
        harness
            .state()
            .toasts
            .iter()
            .map(|toast| toast.text.as_str())
            .collect::<Vec<_>>()
    );
}

fn update_test_manifest(
    version: &str,
    url: &str,
    bytes: &[u8],
) -> crafthost::update::UpdateManifest {
    let asset = crafthost::update::UpdateAsset {
        download_url: url.to_string(),
        sha256: minecraft::sha256_hex(bytes),
        size: bytes.len() as u64,
    };
    crafthost::update::UpdateManifest {
        version: version.to_string(),
        build: 0,
        download_url: url.to_string(),
        sha256: asset.sha256.clone(),
        size: asset.size,
        notes: "Test release notes for the in-app updater.".to_string(),
        mandatory: false,
        linux: crafthost::update::LinuxAssets {
            appimage: Some(asset.clone()),
            deb: Some(asset.clone()),
            rpm: Some(asset),
        },
        android: crafthost::update::AndroidAssets::default(),
    }
}

#[cfg(windows)]
#[test]
fn manual_update_check_finds_the_site_manifest_and_remembers_a_skip() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("update-check");
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config("update-check", "Updater", &dir)]);
    let manifest_bytes = br#"{
        "version": "9.9.9",
        "download_url": "https://crafthost.freebuff.site/downloads/Crafthost-9.9.9.exe",
        "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "size": 1234,
        "notes": "A newer test release."
    }"#;
    let (url, server) = serve_update(manifest_bytes.to_vec(), "application/json");
    app.update_manifest_url = url;
    app.check_for_updates(true);
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.update.found.is_none() {
        app.tick(&ctx);
        assert!(
            Instant::now() < deadline,
            "manual update check did not finish: {:?}",
            app.update.error
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        app.update
            .found
            .as_ref()
            .map(|manifest| manifest.version.as_str()),
        Some("9.9.9")
    );
    assert!(app.update.checked);
    app.set_update_skipped(true);
    assert_eq!(
        update::load_preferences().skipped_version,
        "9.9.9",
        "the skipped version must survive a restart"
    );
    server.join().unwrap();

    let reloaded = App::with_config(&ctx, AppConfig::load());
    assert_eq!(reloaded.update.skipped, "9.9.9");
}

#[cfg(target_os = "linux")]
#[test]
fn linux_manual_update_check_uses_the_same_feed() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("linux-update-feed");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("linux-update-feed", "Linux update", &dir)],
    );
    let hash = "a".repeat(64);
    let body = format!(
        r#"{{
            "version": "9.9.9",
            "download_url": "https://example.com/Crafthost-9.9.9.exe",
            "sha256": "{hash}",
            "size": 1234,
            "linux": {{
                "appimage": {{"download_url": "https://example.com/Crafthost-9.9.9-x86_64.AppImage", "sha256": "{hash}", "size": 1234}},
                "deb": {{"download_url": "https://example.com/crafthost_9.9.9_amd64.deb", "sha256": "{hash}", "size": 1234}},
                "rpm": {{"download_url": "https://example.com/crafthost-9.9.9-1.x86_64.rpm", "sha256": "{hash}", "size": 1234}}
            }}
        }}"#
    );
    let (url, server) = serve_update(body.into_bytes(), "application/json");
    app.update_manifest_url = url;
    app.check_for_updates(true);
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.update.found.is_none() {
        app.tick(&ctx);
        assert!(
            Instant::now() < deadline,
            "Linux update check did not finish: {:?}",
            app.update.error
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        app.update.found.as_ref().map(|item| item.version.as_str()),
        Some("9.9.9")
    );
    server.join().unwrap();
}

/// The desktop startup path, without a click: `App::new` arms the check and the
/// first tick runs it. Linux runs this test too, so the check is proven there.
#[test]
fn the_startup_check_runs_without_a_click_and_logs_its_reason() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("startup-update");
    let ctx = egui::Context::default();
    let mut app = App::new_without_heartbeat(&ctx);
    assert!(
        app.update.auto_check_pending,
        "the desktop constructor must arm the startup check"
    );
    let body = br#"{
        "version": "9.9.9",
        "download_url": "https://example.com/Crafthost-9.9.9.exe",
        "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "size": 1234,
        "linux": {
            "deb": {"download_url": "https://example.com/crafthost_9.9.9_amd64.deb", "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "size": 1234}
        }
    }"#;
    let (url, server) = serve_update(body.to_vec(), "application/json");
    app.update_manifest_url = url;
    app.tick(&ctx);
    assert!(
        !app.update.auto_check_pending,
        "the first tick must spend the startup check"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.update.found.is_none() {
        app.tick(&ctx);
        assert!(
            Instant::now() < deadline,
            "the startup update check did not finish: {:?}",
            app.update.error
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        app.update.found.as_ref().map(|item| item.version.as_str()),
        Some("9.9.9")
    );
    server.join().unwrap();

    let log = fs::read_to_string(ui_root().join("crafthost.log")).unwrap_or_default();
    let expected = format!(
        "update check: running {}, feed 9.9.9, newer=true",
        crafthost::version::VERSION
    );
    assert!(
        log.contains(&expected),
        "the startup check must log its reason at info level: {log:?}"
    );
    assert!(
        log.contains(" INFO "),
        "every line must carry the info level: {log:?}"
    );
    // The test server is local; the real app never got a request.
    let _ = &dir;
}

#[test]
fn mandatory_update_blocks_the_app_and_a_failed_download_can_be_deferred() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("mandatory-update");
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config("mandatory", "Mandatory", &dir)]);
    let mut manifest = update_test_manifest(
        "9.9.9",
        "https://example.com/Crafthost-9.9.9.exe",
        b"update bytes",
    );
    manifest.mandatory = true;
    app.update.found = Some(manifest);
    app.update.checked = true;
    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label("Mandatory update");
    harness.get_by_label("Update now");
    assert!(
        harness.query_by_label("Start server").is_none(),
        "the normal app must not be usable behind the mandatory screen"
    );

    harness.state_mut().update.error = Some("network went away".to_string());
    harness.state_mut().update.error_title = "Update download failed".to_string();
    harness.run_steps(2);
    harness.get_by_label("Retry download");
    harness.get_by_label("Continue for this session").click();
    harness.run_steps(2);
    assert!(
        harness.query_by_label("Mandatory update").is_none(),
        "a failed download can be postponed for this session"
    );
}

#[test]
fn update_download_verifies_hash_and_exposes_a_ready_staged_file() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("update-download");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("update-download", "Download", &dir)],
    );
    let bytes = b"verified app update payload";
    let (url, server) = serve_update(bytes.to_vec(), "application/octet-stream");
    let manifest = update_test_manifest("9.9.9", &url, bytes);
    app.update.found = Some(manifest.clone());
    app.begin_update_download();
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.update.download.is_some() {
        app.tick(&ctx);
        assert!(
            Instant::now() < deadline,
            "update download did not finish: {:?}",
            app.update.error
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let ready = app.update.ready.clone().expect("verified staged update");
    assert_eq!(fs::read(&ready).unwrap(), bytes);
    assert!(app.update.error.is_none());
    assert_eq!(app.update.ready_manifest.as_ref(), Some(&manifest));
    server.join().unwrap();
}

#[test]
fn portable_mandatory_update_downloads_to_a_named_path_and_marks_it_done() {
    let _guard = serial();
    let _scratch = scratch();

    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.update.install_method_override = Some(update::InstallMethod::Portable);
    let bytes = b"portable update bytes";
    let (url, server) = serve_update(bytes.to_vec(), "application/octet-stream");
    let mut manifest = update_test_manifest("9.9.9", &url, bytes);
    manifest.mandatory = true;
    // Place the manifest directly and exercise the normal download completion
    // path: a portable copy downloads the verified file and marks it done.
    app.update.found = Some(manifest);
    app.update.mandatory_auto = true;
    app.begin_update_download();
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.update.portable_done != "9.9.9" {
        app.tick(&ctx);
        assert!(
            Instant::now() < deadline,
            "portable update did not finish: {:?}",
            app.update.error
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    app.tick(&ctx);
    let path = app.update.ready.clone().expect("verified portable file");
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(update::load_preferences().portable_done_version, "9.9.9");
    assert!(
        app.toasts
            .iter()
            .any(|toast| toast.text.contains(&path.display().to_string())),
        "the user must see where the portable update was saved: {:?}",
        app.toasts
            .iter()
            .map(|toast| &toast.text)
            .collect::<Vec<_>>()
    );
    assert!(
        app.update.portable_done == "9.9.9" && app.update.error.is_none(),
        "a portable download is marked done and never treated as an install failure"
    );
    server.join().unwrap();
}

#[cfg(windows)]
#[test]
fn update_on_exit_with_a_running_server_keeps_it_running() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("update-running");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("update-running", "Running Server", &dir)],
    );
    let runtime = Runtime::new(&ctx);
    runtime.shared.lock().status = Status::Running;
    app.runtimes.insert("update-running".to_string(), runtime);
    app.update.install_method_override = Some(update::InstallMethod::Installed);
    app.update.ready = Some(update::staged_path("9.9.9"));

    app.request_update_on_exit();

    assert!(app.update.pending_on_exit);
    assert_eq!(
        app.live_status_of("update-running"),
        Status::Running,
        "the update must not stop a running server"
    );
    assert!(
        !app.runtimes["update-running"].shared.lock().user_stopped,
        "the update path must not send a stop command"
    );
    assert!(
        app.toasts
            .iter()
            .any(|toast| toast.text.contains("Running servers keep running")),
        "the deferred install should explain that servers stay up: {:?}",
        app.toasts
            .iter()
            .map(|toast| &toast.text)
            .collect::<Vec<_>>()
    );
}

#[cfg(windows)]
#[test]
fn update_install_is_refused_while_a_runtime_job_is_mid_flight() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("update-blocked");
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config("update-blocked", "Blocked", &dir)]);
    let bytes = b"staged update";
    let ready = update::staged_path("9.9.9");
    fs::create_dir_all(ready.parent().unwrap()).unwrap();
    fs::write(&ready, bytes).unwrap();
    let manifest = update_test_manifest(
        "9.9.9",
        "https://crafthost.freebuff.site/downloads/Crafthost-9.9.9.exe",
        bytes,
    );
    app.update.found = Some(manifest.clone());
    app.update.ready = Some(ready);
    app.update.ready_manifest = Some(manifest);
    app.update.install_method_override = Some(update::InstallMethod::Installed);
    let job = running_job(
        Some("update-blocked"),
        Some(&dir),
        JobKind::Java {
            cancel: Arc::new(AtomicBool::new(false)),
            result: Arc::new(Mutex::new(None)),
        },
    );
    app.jobs.push(job);
    app.request_update_install();
    assert!(
        app.toasts
            .iter()
            .any(|toast| toast.text.contains("Java runtime install")),
        "the blocker should be named: {:?}",
        app.toasts
            .iter()
            .map(|toast| &toast.text)
            .collect::<Vec<_>>()
    );
}

#[test]
fn feedback_sends_from_settings_to_the_site_route_and_clears_the_message() {
    let _guard = serial();
    let _scratch = scratch();

    let server = FeedbackServer::success(Duration::from_millis(250));
    let ctx = settled_ctx();
    let mut app = make_app(&ctx, Vec::new());
    app.feedback.endpoint = server.endpoint();
    app.update.settings_open = true;
    let mut harness = harness(app);
    harness.run_steps(2);

    // The entry lives in the app settings/about area, not in the sidebar.
    scroll(&mut harness, egui::pos2(640.0, 480.0), -3000.0);
    harness.run_steps(2);
    harness.get_by_label("Write feedback").click();
    harness.run_steps(2);
    assert!(harness.state().feedback.open);
    assert!(
        !harness.state().update.settings_open,
        "opening feedback should close the settings window behind it"
    );
    harness.get_by_label("The website form requires a rating from 1 to 5 stars.");

    harness.get_by_label("Other").click();
    harness.run_steps(2);
    harness.get_by_label(
        "Other is stored as Praise in the website inbox, because the site has no Other category.",
    );
    fill_feedback(&mut harness, "The Help screen is hard to read.", 5);
    assert!(
        !harness.get_by_label("Send feedback").is_disabled(),
        "a valid message and rating must enable Send"
    );

    harness.get_by_label("Send feedback").click();
    harness.run_steps(2);
    assert!(
        harness.get_by_label("Send feedback").is_disabled(),
        "Send must be disabled while the request is in flight"
    );
    wait_for_feedback(&mut harness, 5_000);

    harness.get_by_label("Thanks. Your feedback was sent to the project owner.");
    assert!(
        harness.state().feedback.message.is_empty(),
        "the message must clear after a successful send"
    );
    assert_eq!(harness.state().feedback.email, "alex@example.com");
    assert_eq!(server.count(), 1, "one send produces one request");

    let requests = server.requests();
    let request = &requests[0];
    assert!(request.starts_with("POST /api/feedback HTTP/1.1"));
    let lower = request.to_ascii_lowercase();
    assert!(lower.contains("content-type: application/x-www-form-urlencoded"));
    let origin = server
        .endpoint()
        .trim_end_matches("/api/feedback")
        .to_string();
    assert!(
        lower.contains(&format!("origin: {origin}")),
        "the worker accepts only a same-origin form post: {lower}"
    );

    let body = feedback_body(request);
    assert_eq!(
        form_names(&body),
        ["name", "email", "category", "rating", "message", "website"]
    );
    assert_eq!(form_value(&body, "name").as_deref(), Some(""));
    assert_eq!(
        form_value(&body, "email").as_deref(),
        Some("alex@example.com")
    );
    // The site accepts no "other" category; its third stored value is praise.
    assert_eq!(form_value(&body, "category").as_deref(), Some("praise"));
    assert_eq!(form_value(&body, "rating").as_deref(), Some("5"));
    assert_eq!(
        form_value(&body, "message").as_deref(),
        Some("The Help screen is hard to read.")
    );
    assert_eq!(form_value(&body, "website").as_deref(), Some(""));
}

#[test]
fn feedback_shows_the_server_reason_and_keeps_the_typed_text() {
    let _guard = serial();
    let _scratch = scratch();

    let server = FeedbackServer::server_error("The feedback inbox is closed for today.");
    let ctx = settled_ctx();
    let mut app = make_app(&ctx, Vec::new());
    app.feedback.endpoint = server.endpoint();
    app.feedback.open = true;
    let mut harness = harness(app);
    harness.run_steps(2);

    harness.get_by_label("Idea").click();
    harness.run_steps(2);
    fill_feedback(&mut harness, "Please add a dark console theme.", 3);
    harness.get_by_label("Send feedback").click();
    wait_for_feedback(&mut harness, 5_000);

    harness.get_by_label("The feedback inbox is closed for today.");
    assert_eq!(
        harness.state().feedback.message,
        "Please add a dark console theme."
    );
    assert_eq!(harness.state().feedback.email, "alex@example.com");
    assert!(
        !harness.get_by_label("Send feedback").is_disabled(),
        "a failed send must leave the form ready to retry"
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let body = feedback_body(&requests[0]);
    assert_eq!(form_value(&body, "category").as_deref(), Some("idea"));
    assert_eq!(form_value(&body, "rating").as_deref(), Some("3"));
}

#[test]
fn feedback_network_failure_keeps_the_message_and_shows_a_reason() {
    let _guard = serial();
    let _scratch = scratch();

    let server = FeedbackServer::hang_up();
    let ctx = settled_ctx();
    let mut app = make_app(&ctx, Vec::new());
    app.feedback.endpoint = server.endpoint();
    app.feedback.open = true;
    let mut harness = harness(app);
    harness.run_steps(2);

    fill_feedback(&mut harness, "The console input is hard to see.", 4);
    harness.get_by_label("Send feedback").click();
    wait_for_feedback(&mut harness, 5_000);

    let error = harness
        .state()
        .feedback
        .error
        .clone()
        .expect("the network failure must be shown");
    assert!(
        error.contains("Crafthost site"),
        "the error must name the failed site request: {error}"
    );
    harness.get_by_label(&error);
    assert_eq!(
        harness.state().feedback.message,
        "The console input is hard to see."
    );
    assert_eq!(harness.state().feedback.email, "alex@example.com");
    assert!(!harness.state().feedback.success);
    assert_eq!(server.count(), 1);
}

#[test]
fn feedback_empty_or_short_message_cannot_send() {
    let _guard = serial();
    let _scratch = scratch();

    let server = FeedbackServer::success(Duration::ZERO);
    let ctx = settled_ctx();
    let mut app = make_app(&ctx, Vec::new());
    app.feedback.endpoint = server.endpoint();
    app.feedback.open = true;
    let mut harness = harness(app);
    harness.run_steps(2);

    assert!(
        harness.get_by_label("Send feedback").is_disabled(),
        "an empty message must not be sendable"
    );
    replace_text(&mut harness, "Message", "123456789");
    harness.get_by_label("5 stars").click();
    harness.run_steps(2);
    assert!(
        harness.get_by_label("Send feedback").is_disabled(),
        "a nine-character message must not be sendable"
    );
    harness.get_by_label("Write a message of at least 10 characters.");

    // Even a direct click on the disabled guard must not reach the server.
    harness.state_mut().send_feedback();
    harness.run_steps(2);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(server.count(), 0, "no request may be sent yet");
    assert!(!harness.state().feedback.success);

    replace_text(&mut harness, "Message", "1234567890");
    assert!(
        !harness.get_by_label("Send feedback").is_disabled(),
        "a ten-character message with a rating must enable Send"
    );
    assert_eq!(server.count(), 0);
}

#[test]
fn feedback_double_send_makes_one_request() {
    let _guard = serial();
    let _scratch = scratch();

    let server = FeedbackServer::success(Duration::from_millis(400));
    let ctx = settled_ctx();
    let mut app = make_app(&ctx, Vec::new());
    app.feedback.endpoint = server.endpoint();
    app.feedback.open = true;
    let mut harness = harness(app);
    harness.run_steps(2);

    // Leave the optional contact empty: this success path must not need it.
    harness.get_by_label("5 stars").click();
    harness.run_steps(2);
    replace_text(
        &mut harness,
        "Message",
        "A second send must not make a second entry.",
    );
    // Two real clicks before the next frame settles must still make one entry.
    harness.get_by_label("Send feedback").click();
    harness.get_by_label("Send feedback").click();
    harness.run_steps(2);
    assert!(
        harness.get_by_label("Send feedback").is_disabled(),
        "the button must lock during the first request"
    );
    // A caller that bypasses the disabled button hits the same guard.
    harness.state_mut().send_feedback();
    wait_for_feedback(&mut harness, 5_000);

    harness.get_by_label("Thanks. Your feedback was sent to the project owner.");
    assert_eq!(server.count(), 1, "double send must produce one request");
    assert!(
        harness.state().feedback.message.is_empty(),
        "the single successful send must clear the message"
    );
    let requests = server.requests();
    assert_eq!(
        form_value(&feedback_body(&requests[0]), "email").as_deref(),
        Some(""),
        "the optional contact must be allowed to stay empty"
    );
}

#[test]
fn feedback_panel_snapshot() {
    let _guard = serial();
    let _scratch = scratch();

    let ctx = settled_ctx();
    let mut app = make_app(&ctx, Vec::new());
    app.feedback.open = true;
    app.feedback.category = crafthost::feedback::Category::Idea;
    app.feedback.rating = 4;
    app.feedback.message = "Please add a dark console theme.".to_string();
    app.feedback.email = "alex@example.com".to_string();
    let mut harness = harness(app);
    harness.run_steps(2);
    snapshot(&mut harness, "32-feedback-panel");
}

#[test]
fn crafthost_settings_snapshot_shows_current_and_available_versions() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("update-settings");
    let ctx = settled_ctx();
    let mut app = make_app(
        &ctx,
        vec![server_config("update-settings", "Updater", &dir)],
    );
    app.update.checked = true;
    app.update.found = Some(update_test_manifest(
        "9.9.9",
        "https://crafthost.freebuff.site/downloads/Crafthost-9.9.9.exe",
        b"staged update",
    ));
    app.tab = Tab::Settings;
    app.update.settings_open = true;
    let mut harness = harness(app);
    harness.run_steps(2);
    snapshot(&mut harness, "30-update-available");
}

#[cfg(windows)]
#[test]
fn crafthost_settings_shows_the_version_installed_by_the_update_helper() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("update-success");
    let ctx = settled_ctx();
    let mut app = make_app(&ctx, vec![server_config("update-success", "Updated", &dir)]);
    app.update.checked = true;
    app.update.last_success = "9.9.9".to_string();
    app.update.settings_open = true;
    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label("Updated to 9.9.9");
}

#[test]
fn crafthost_settings_groups_and_offers_links_for_other_systems() {
    let _guard = serial();
    let _scratch = scratch();

    let ctx = settled_ctx();
    let mut app = make_app(&ctx, Vec::new());
    app.update.checked = true;
    let mut manifest = update_test_manifest(
        "9.9.9",
        "https://crafthost.freebuff.site/downloads/Crafthost-9.9.9.exe",
        b"staged update",
    );
    manifest.android.apk = Some(crafthost::update::UpdateAsset {
        download_url: "https://example.com/crafthost-9.9.9-android.apk".to_string(),
        sha256: manifest.sha256.clone(),
        size: manifest.size,
    });
    app.update.latest_manifest = Some(manifest);
    app.update.settings_open = true;
    let opened: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let opened_urls = Arc::clone(&opened);
    app.panel_url_opener = Arc::new(move |url: &str| {
        opened_urls
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(url.to_string());
        Ok(())
    });
    let mut harness = harness(app);
    harness.run_steps(2);

    for heading in [
        "GENERAL",
        "APPEARANCE",
        "UPDATES",
        "DEVICES & DOWNLOADS",
        "NETWORK & NODES",
        "ACCOUNT & ACCESS",
        "FEEDBACK",
        "ABOUT & VERSION",
    ] {
        assert!(
            harness.query_by_label(heading).is_some(),
            "missing settings group {heading}"
        );
    }

    // The update card shows the installed version and the newest version the
    // feed publishes for each platform.
    harness.get_by_label("Latest version by platform");
    harness.get_by_label("Installed as");
    assert_eq!(
        harness.get_all_by_label("v9.9.9").count(),
        3,
        "each platform must show the newest version from the feed"
    );
    // The update card and the downloads card mark this device, so the chip
    // appears at least twice.
    assert!(
        harness.get_all_by_label("This device").count() >= 2,
        "the update card and the downloads card must both mark this device"
    );

    // The downloads card names every system, this device first, and opens the
    // site route.
    let kind = crafthost::update::current_kind().expect("test platform has a package type");
    let groups = crafthost::update::platform_downloads(
        kind,
        harness
            .state()
            .update
            .latest_manifest
            .as_ref()
            .expect("latest manifest"),
    );
    assert!(!groups.is_empty(), "every system must have a download");
    assert_eq!(
        groups[0].platform,
        crafthost::update::platform_name(kind),
        "the running system's downloads must be listed first"
    );
    assert!(
        groups
            .iter()
            .flat_map(|group| group.links.iter())
            .any(|link| link.kind == kind),
        "the running system's own package must have a download link"
    );
    for group in &groups {
        let heading = format!("{} - v9.9.9", group.platform);
        assert!(
            harness.query_by_label(&heading).is_some(),
            "missing download group {heading}"
        );
        for link in &group.links {
            let row = format!("{}: {}", link.label, link.file_name);
            assert!(
                harness.query_by_label(&row).is_some(),
                "missing download file {row}"
            );
        }
    }
    let link = groups[0].links[0].clone();
    scroll_label_to(&mut harness, link.action, 430.0);
    harness.get_by_label(link.action).click();
    harness.run_steps(2);
    assert_eq!(
        opened
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_slice(),
        [link.url.as_str()],
        "the download button must open the newest file on the Crafthost site"
    );
}

/// The notes the build compiles in, as the panel shows them.
fn compiled_notes() -> &'static [&'static str] {
    changelog::notes_for(crafthost::version::VERSION)
        .expect("release notes for the running version")
        .items
}

fn whats_new_label() -> String {
    format!("Crafthost {}", crafthost::version::VERSION)
}

/// A config whose legal texts are current. `last_version` is the version the
/// previous run stored; an empty string means a fresh install.
fn startup_config(last_version: &str) -> AppConfig {
    AppConfig {
        accepted_terms_version: crafthost::version::VERSION.to_string(),
        accepted_terms_hash: crafthost::legal::terms_hash(),
        accepted_privacy_hash: crafthost::legal::privacy_hash(),
        last_version: last_version.to_string(),
        java_cleanup_version: crafthost::version::VERSION.to_string(),
        ..Default::default()
    }
}

/// Builds the real app from a temporary config. The automatic update check is
/// disabled, so no test reaches the network.
fn startup_app(ctx: &egui::Context, cfg: AppConfig) -> App {
    cfg.save();
    let mut app = App::new_without_heartbeat(ctx);
    app.update.auto_check_pending = false;
    app.java_auto_download = false;
    app.versions_attempted = true;
    app.firewall_override = Some(true);
    app.firewall_remover = Arc::new(|_| Ok(()));
    app.defender_checker = Arc::new(|_| Ok(false));
    app.defender_adder = Arc::new(|_| Ok(()));
    app
}

#[test]
fn a_fresh_install_shows_no_changelog_and_an_update_shows_it_once() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();

    // A fresh install stores no version, so it owes no notes.
    let fresh = startup_app(&ctx, startup_config(""));
    assert!(!fresh.startup.terms_open);
    assert!(!fresh.startup.whats_new_open);
    assert_eq!(fresh.cfg.last_version, crafthost::version::VERSION);
    let mut fresh_harness = harness(fresh);
    fresh_harness.run_steps(2);
    assert!(
        fresh_harness.query_by_label(&whats_new_label()).is_none(),
        "a fresh install must not show release notes"
    );
    fresh_harness.get_by_label("Crafthost settings");
    drop(fresh_harness);

    // The next start stores the same version, so the panel stays closed.
    let second = startup_app(&ctx, AppConfig::load());
    assert!(!second.startup.whats_new_open);
    drop(second);

    // An update stores another version. This start owes the compiled notes.
    let updated_cfg = startup_config("0.2.2");
    updated_cfg.save();
    let mut updated = harness(startup_app(&ctx, updated_cfg));
    updated.run_steps(2);
    updated.get_by_label(&whats_new_label());
    let first_note = compiled_notes()[0];
    updated.get_by_label(&format!("- {first_note}"));
    // The panel lives in the app window and leaves the app usable.
    updated.get_by_label("Crafthost settings");
    snapshot(&mut updated, "45-whats-new");
    updated.get_by_label("Close").click();
    wait_until(&mut updated, Duration::from_secs(2), |harness| {
        !harness.state().startup.whats_new_open
    });
    updated.run_steps(1);
    assert!(updated.query_by_label(&whats_new_label()).is_none());
    assert_eq!(AppConfig::load().last_version, crafthost::version::VERSION);
    drop(updated);

    let fourth = startup_app(&ctx, AppConfig::load());
    assert!(
        !fourth.startup.whats_new_open,
        "the notes for one version must show once"
    );
}

#[test]
fn terms_return_when_the_accepted_text_hash_changes() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();
    let mut cfg = startup_config(crafthost::version::VERSION);
    cfg.accepted_terms_hash = "old-terms-text".to_string();
    cfg.accepted_privacy_hash = crafthost::legal::privacy_hash();
    let app = startup_app(&ctx, cfg);
    assert!(
        app.startup.terms_open,
        "a changed Terms text must show the window again"
    );
    assert!(
        !app.startup.whats_new_open,
        "the version did not change, so there are no new notes"
    );
}

#[test]
fn terms_not_now_returns_on_the_next_start() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();

    // The update owes both windows; Terms comes first.
    let mut cfg = startup_config("0.2.2");
    cfg.accepted_terms_version.clear();
    cfg.accepted_terms_hash.clear();
    cfg.accepted_privacy_hash.clear();
    let mut first_harness = harness(startup_app(&ctx, cfg));
    first_harness.run_steps(2);

    first_harness.get_by_label("Terms of Use and Privacy Policy");
    assert!(
        first_harness.query_by_label("updated").is_none(),
        "the notes panel must wait for the Terms window"
    );
    first_harness.get_by_label("Not now").click();
    wait_until(&mut first_harness, Duration::from_secs(2), |harness| {
        !harness.state().startup.terms_open
    });
    first_harness.run_steps(1);
    assert!(first_harness.state().startup.whats_new_open);
    first_harness.get_by_label(&whats_new_label());
    first_harness.get_by_label("Close").click();
    wait_until(&mut first_harness, Duration::from_secs(2), |harness| {
        !harness.state().startup.whats_new_open
    });
    first_harness.run_steps(1);
    assert_eq!(AppConfig::load().accepted_terms_version, "");
    assert_eq!(AppConfig::load().last_version, crafthost::version::VERSION);
    first_harness.get_by_label("Crafthost settings");
    drop(first_harness);

    let second = startup_app(&ctx, AppConfig::load());
    assert!(second.startup.terms_open);
    assert!(!second.startup.whats_new_open);
    let mut second_harness = harness(second);
    second_harness.run_steps(2);
    second_harness.get_by_label("Terms of Use and Privacy Policy");
    assert!(second_harness.query_by_label("updated").is_none());
}

#[test]
fn an_update_shows_both_windows_again() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();

    let mut cfg = startup_config("0.2.2");
    cfg.accepted_terms_version.clear();
    cfg.accepted_terms_hash.clear();
    cfg.accepted_privacy_hash.clear();
    let app = startup_app(&ctx, cfg);
    assert!(app.startup.terms_open);
    assert!(app.startup.whats_new_open);
    let mut harness = harness(app);
    harness.run_steps(2);

    harness.get_by_label("Terms of Use and Privacy Policy");
    harness.get_by_label("Accept").click();
    wait_until(&mut harness, Duration::from_secs(2), |harness| {
        !harness.state().startup.terms_open
    });
    harness.run_steps(1);
    harness.get_by_label(&whats_new_label());
    let first_note = compiled_notes()[0];
    harness.get_by_label(&format!("- {first_note}"));
    assert_eq!(
        AppConfig::load().accepted_terms_version,
        crafthost::version::VERSION
    );
}

#[test]
fn escape_closes_the_terms_and_then_the_notes() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();

    let mut cfg = startup_config("0.2.2");
    cfg.accepted_terms_version.clear();
    cfg.accepted_terms_hash.clear();
    cfg.accepted_privacy_hash.clear();
    let mut first_harness = harness(startup_app(&ctx, cfg));
    first_harness.run_steps(2);

    first_harness.press_key(egui::Key::Escape);
    wait_until(&mut first_harness, Duration::from_secs(2), |harness| {
        !harness.state().startup.terms_open
    });
    first_harness.run_steps(1);
    assert!(first_harness.state().startup.whats_new_open);
    first_harness.get_by_label(&whats_new_label());

    first_harness.press_key(egui::Key::Escape);
    wait_until(&mut first_harness, Duration::from_secs(2), |harness| {
        !harness.state().startup.whats_new_open
    });
    first_harness.run_steps(1);
    assert_eq!(AppConfig::load().accepted_terms_version, "");
    assert_eq!(AppConfig::load().last_version, crafthost::version::VERSION);
    first_harness.get_by_label("Crafthost settings");
    drop(first_harness);

    // Escape on Terms is Not now. The next start shows Terms again and no
    // notes, because the running version is now the stored version.
    let second = startup_app(&ctx, AppConfig::load());
    assert!(second.startup.terms_open);
    assert!(!second.startup.whats_new_open);
    let mut second_harness = harness(second);
    second_harness.run_steps(2);
    second_harness.get_by_label("Terms of Use and Privacy Policy");
    assert!(second_harness.query_by_label("updated").is_none());
}

#[test]
fn the_notes_wait_for_an_update_download_and_a_starting_server() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();

    let mut app = startup_app(&ctx, startup_config("0.2.2"));
    assert!(app.startup.whats_new_open);
    app.update.download = Some(UpdateDownload {
        manifest: update_test_manifest("9.9.9", "https://example.com/Crafthost.exe", b"update"),
        progress: Arc::new(Mutex::new(JobProgress {
            fraction: 0.0,
            message: "downloading".to_string(),
            done: false,
            error: None,
        })),
        cancel: Arc::new(AtomicBool::new(false)),
    });
    let mut notes = harness(app);
    notes.run_steps(2);
    assert!(
        notes.query_by_label(&whats_new_label()).is_none(),
        "the notes must wait for the update download"
    );

    notes.state_mut().update.download = None;
    notes.run_steps(2);
    notes.get_by_label(&whats_new_label());
    notes.press_key(egui::Key::Escape);
    wait_until(&mut notes, Duration::from_secs(2), |harness| {
        !harness.state().startup.whats_new_open
    });
    drop(notes);

    // A server that is still starting holds the panel back too.
    let dir = server_dir("notes-wait");
    let mut app = make_app(&ctx, vec![server_config("notes-wait", "Notes wait", &dir)]);
    app.startup.whats_new_open = true;
    app.runtime("notes-wait").shared.lock().status = Status::Starting;
    let mut second = harness(app);
    second.run_steps(2);
    assert!(
        second.query_by_label(&whats_new_label()).is_none(),
        "the notes must wait for a server start"
    );

    second
        .state_mut()
        .runtime("notes-wait")
        .shared
        .lock()
        .status = Status::Running;
    second.run_steps(2);
    second.get_by_label(&whats_new_label());
}

#[cfg(debug_assertions)]
#[test]
fn startup_window_build_failure_does_not_block_the_app() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();

    // A Terms failure is contained even when the notes were also due.
    {
        let mut cfg = startup_config("0.2.2");
        cfg.accepted_terms_version.clear();
        cfg.accepted_terms_hash.clear();
        cfg.accepted_privacy_hash.clear();
        let mut app = startup_app(&ctx, cfg);
        assert!(app.startup.terms_open);
        assert!(app.startup.whats_new_open);
        app.startup.fail_build = true;
        let mut harness = harness(app);
        harness.run_steps(3);
        assert!(!harness.state().startup.terms_open);
        assert!(!harness.state().startup.whats_new_open);
        harness.get_by_label("A startup window could not be shown. You can continue with the app.");
        let create = harness.get_by_label("Create a server");
        assert!(!create.is_disabled());
        create.click();
        harness.run_steps(2);
        harness.get_by_label("New Minecraft server");
    }

    // A failure in the notes panel must also leave the app usable.
    {
        let mut app = startup_app(&ctx, startup_config("0.2.2"));
        assert!(app.startup.whats_new_open);
        app.startup.fail_build = true;
        let mut harness = harness(app);
        harness.run_steps(3);
        assert!(!harness.state().startup.terms_open);
        assert!(!harness.state().startup.whats_new_open);
        harness.get_by_label(
            "The What's new panel could not be shown. You can continue with the app.",
        );
        let create = harness.get_by_label("Create a server");
        assert!(!create.is_disabled());
        create.click();
        harness.run_steps(2);
        harness.get_by_label("New Minecraft server");
    }
}

#[test]
fn real_startup_records_the_version_once() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();

    // The real constructor reads config.json. No frame runs, so the armed
    // automatic update check never starts a network request.
    let cfg = AppConfig {
        last_version: "0.2.1".to_string(),
        ..Default::default()
    };
    cfg.save();
    let first = App::new_without_heartbeat(&ctx);
    assert_eq!(first.cfg.last_version, crafthost::version::VERSION);
    assert!(
        first.startup.whats_new_open,
        "the stored version differs, so this start owes the notes"
    );
    drop(first);

    let second = App::new_without_heartbeat(&ctx);
    assert_eq!(second.cfg.last_version, crafthost::version::VERSION);
    assert!(
        !second.startup.whats_new_open,
        "the stored version now matches, so the notes stay closed"
    );
    drop(second);

    fs::remove_file(config_path()).expect("remove the scratch config");
    let fresh = App::new_without_heartbeat(&ctx);
    assert_eq!(fresh.cfg.last_version, crafthost::version::VERSION);
    assert!(
        !fresh.startup.whats_new_open,
        "a fresh install has no previous version, so no notes"
    );
}

#[test]
fn crafthost_settings_is_available_without_creating_a_server() {
    let _guard = serial();
    let _scratch = scratch();

    let ctx = settled_ctx();
    let mut app = make_app(&ctx, Vec::new());
    app.update.install_method_override = Some(update::InstallMethod::Installed);
    app.update.checked = true;
    app.update.found = Some(update_test_manifest(
        "9.9.9",
        "https://crafthost.freebuff.site/downloads/Crafthost-9.9.9.exe",
        b"staged update",
    ));
    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label("Crafthost settings").click();
    harness.run_steps(2);
    assert!(
        harness.get_all_by_label("Crafthost settings").count() >= 2,
        "the top-bar entry and the app-settings window title must be present"
    );
    harness.get_by_label("Updates");
    harness.get_by_label("Check for updates");
    #[cfg(not(target_os = "linux"))]
    harness.get_by_label(
        "Install and restart restarts Crafthost and keeps running servers running. Update on exit waits until you close the app. Skip this version hides automatic offers; manual checks still show it.",
    );
    #[cfg(target_os = "linux")]
    harness.get_by_label(
        "The system package manager may ask for your administrator password. Crafthost never starts apt, dnf or zypper with root rights. After the install finishes, close and reopen Crafthost to run the new version; your servers keep running.",
    );
    snapshot(&mut harness, "31-crafthost-settings");

    // The anonymous-usage switch is on by default and saves the off state.
    assert!(harness.state().cfg.share_anonymous_usage.0);
    harness
        .get_by_label("Share anonymous usage (running server count)")
        .click();
    harness.run_steps(2);
    assert!(!harness.state().cfg.share_anonymous_usage.0);
    let stored: AppConfig =
        serde_json::from_str(&fs::read_to_string(config_path()).unwrap()).unwrap();
    assert!(!stored.share_anonymous_usage.0);
}

#[test]
fn about_shows_only_the_version_and_publisher() {
    let _guard = serial();
    let _scratch = scratch();

    let ctx = settled_ctx();
    let mut app = make_app(&ctx, Vec::new());
    app.update.settings_open = true;
    let mut harness = harness(app);
    harness.run_steps(2);
    // The About card is the last card in Crafthost settings.
    scroll(&mut harness, egui::pos2(640.0, 480.0), -3000.0);
    harness.run_steps(2);

    harness.get_by_label("About Crafthost");
    harness.get_by_label(&format!("Version {}", crafthost::version::VERSION));
    harness.get_by_label("Publisher: Valekuriel");
    for absent in [
        "Terms of Use",
        "Privacy Policy",
        crafthost::legal::LICENSE,
        crafthost::legal::FOOTER,
    ] {
        assert!(
            harness.query_by_label(absent).is_none(),
            "the About card must not repeat {absent}"
        );
    }
}

#[test]
fn the_settings_whats_new_link_opens_the_compiled_notes() {
    let _guard = serial();
    let _scratch = scratch();

    let ctx = settled_ctx();
    let mut app = make_app(&ctx, Vec::new());
    app.update.settings_open = true;
    let mut harness = harness(app);
    harness.run_steps(2);

    // The link sits at the top of Settings and stays visible after scrolling.
    harness.get_by_label("What's new").click();
    harness.run_steps(2);
    harness.get_by_label("updated");
    let first_note = compiled_notes()[0];
    harness.get_by_label(&format!("- {first_note}"));
    harness.press_key(egui::Key::Escape);
    wait_until(&mut harness, Duration::from_secs(2), |harness| {
        !harness.state().startup.whats_new_open
    });
    harness.run_steps(1);
    harness.get_by_label("Appearance");
}

#[test]
fn main_window_title_bar_render_for_release_notes() {
    let _guard = serial();
    let _scratch = scratch();

    let ctx = settled_ctx();
    let app = make_app(&ctx, Vec::new());
    let mut harness = harness(app);
    harness.run_steps(2);
    snapshot(&mut harness, "46-main-window-title-bar");
}

#[cfg(windows)]
#[test]
fn update_error_heading_distinguishes_download_from_check_failure() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("update-error-heading");
    let ctx = settled_ctx();
    let mut app = make_app(
        &ctx,
        vec![server_config("update-error-heading", "Error", &dir)],
    );
    app.update.checked = true;
    app.update.error = Some("SHA-256 mismatch: expected aa, found bb".to_string());
    app.update.error_title = "Update download failed".to_string();
    app.update.settings_open = true;
    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label("Update download failed: SHA-256 mismatch: expected aa, found bb");
}

#[test]
fn pro_mode_toggle_persists_and_raw_config_round_trips() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("pro-persist");
    let cfg = server_config("pro-persist", "Pro Persist", &dir);
    let ctx = settled_ctx();
    let mut app = make_app(&ctx, vec![cfg]);
    app.tab = Tab::Settings;
    let mut harness = harness(app);
    harness.run_steps(2);

    // Pro mode is its own full-width server section below the Java and
    // properties columns, with no duplicate control in the Runtime header.
    let pro = bounds(&harness, "Pro mode");
    let runtime = bounds(&harness, "Runtime");
    let props = bounds(&harness, "Server properties");
    let delete = bounds(&harness, "Delete or remove server...");
    assert!(
        pro.1 > runtime.1 && pro.1 > props.1,
        "Pro mode must be its own section below the Java and properties columns"
    );
    assert!(
        pro.1 > delete.3,
        "Pro mode must not sit between the Java settings and the runtime actions"
    );
    assert_eq!(
        harness.get_all_by_label("Pro mode").count(),
        1,
        "Pro mode must not be repeated in the Runtime header"
    );

    // The Pro section follows the two cards; bring its header into view
    // without overshooting the section.
    scroll(
        &mut harness,
        egui::pos2(640.0, 480.0),
        -(pro.1 - 360.0) / 6.0,
    );

    assert!(
        harness
            .query_by_label("Enable Pro manual server setup")
            .is_some(),
        "the Pro toggle is visible in Settings"
    );
    harness
        .get_by_label("Enable Pro manual server setup")
        .click();
    harness.run_steps(2);
    snapshot(&mut harness, "07b-settings-pro-mode");
    harness.get_by_label("Save Pro & runtime").click();
    harness.run_steps(2);

    // The lower half of the Pro card shows the real command preview and the
    // raw-config entry points without pretending to validate them.
    let preview_y = bounds(
        &harness,
        "Command preview (display only; quoting is approximate)",
    )
    .1;
    scroll(
        &mut harness,
        egui::pos2(640.0, 480.0),
        -(preview_y - 360.0) / 6.0,
    );
    assert!(
        harness
            .query_by_label("Command preview (display only; quoting is approximate)")
            .is_some(),
        "Pro mode shows the display-only launch preview"
    );
    assert!(
        harness.query_by_label("Raw config editor").is_some(),
        "Pro mode offers the raw config editor"
    );
    snapshot(&mut harness, "07c-settings-pro-command");

    let saved = AppConfig::load();
    let stored = saved.find("pro-persist").expect("saved server");
    assert!(
        stored.pro_mode,
        "Pro mode must be persisted across restarts"
    );

    // Pro refuses the two operations that would replace its jar. Neither may
    // create a background job or change the stored jar.
    harness
        .state_mut()
        .download_version("pro-persist", "1.21.4".to_string());
    assert!(
        harness.state().jobs.is_empty(),
        "Pro download must not start"
    );
    assert!(harness
        .state()
        .toasts
        .iter()
        .any(|toast| toast.text.contains("Turn Pro mode off")));
    harness.state_mut().migrate_server(
        "pro-persist",
        "1.21.4".to_string(),
        crafthost::migration::Software::Vanilla,
    );
    assert!(
        harness.state().jobs.is_empty(),
        "Pro migration must not start"
    );
    assert_eq!(
        harness.state().cfg.find("pro-persist").unwrap().jar,
        "server.jar"
    );

    // The Pro raw editor is the normal Files editor, opened at a known config.
    harness
        .state_mut()
        .open_pro_config("pro-persist", "server.properties");
    harness.run_steps(2);
    assert_eq!(harness.state().tab, Tab::Files);
    assert!(
        harness.state().server_ui["pro-persist"]
            .files
            .editor
            .as_ref()
            .is_some(),
        "server.properties opens in the raw editor"
    );
    replace_text(
        &mut harness,
        "File contents",
        "server-port=25565\nmotd=Pro edited\n",
    );
    harness.get_by_label("Save file").click();
    harness.run_steps(2);
    assert_eq!(
        fs::read_to_string(dir.join("server.properties")).unwrap(),
        "server-port=25565\nmotd=Pro edited\n",
        "raw config save writes exactly the typed text"
    );
}

#[test]
fn pro_section_fits_the_minimum_window_without_clipping() {
    let _guard = serial();
    let _scratch = scratch();

    const MIN: (f32, f32) = (1020.0, 640.0);
    let screen = (0.0, 0.0, MIN.0, MIN.1);
    let dir = server_dir("pro-min");
    let cfg = server_config("pro-min", "Pro Min", &dir);
    let mut app = make_app(&egui::Context::default(), vec![cfg]);
    app.tab = Tab::Settings;
    let mut small = harness_sized(app, egui::vec2(MIN.0, MIN.1));
    small.run_steps(2);

    // The Java header actions fit at the top of the minimum window.
    for label in ["Save runtime", "Save properties", "Reload"] {
        assert_inside("pro at minimum size", label, bounds(&small, label), screen);
    }

    // The runtime actions and the properties column stay above the Pro section.
    let delete = bounds(&small, "Delete or remove server...");
    let idle = bounds(&small, "Idle kick (minutes, 0 = off)");
    let pro = bounds(&small, "Pro mode");
    assert!(
        pro.1 > delete.3,
        "the Pro section must follow the runtime actions: Pro {pro:?}, delete {delete:?}"
    );
    assert!(
        pro.1 > idle.3,
        "the Pro section must follow the properties column: Pro {pro:?}, idle {idle:?}"
    );

    // Bring the Pro header into the minimum window and render it.
    scroll_label_to(&mut small, "Pro mode", 360.0);
    let pro_description = "Pro mode stops Crafthost from choosing or replacing this server's jar, folder or launch command, and from making config edits on its own. Start, stop, files, logs and the tunnel keep working. One-click mode stays the default for every other server.";
    for label in [
        "Pro mode",
        "Save Pro & runtime",
        "Enable Pro manual server setup",
        pro_description,
    ] {
        assert_inside("pro at minimum size", label, bounds(&small, label), screen);
    }
    let schedule = bounds(&small, "Scheduled restart");
    assert!(
        bounds(&small, pro_description).3 < schedule.1,
        "the Pro description must stay above the schedule card: Pro {pro:?}, schedule {schedule:?}"
    );

    // The expanded Pro section is taller than the window. Every control must
    // scroll fully into view, not just exist in the accessibility tree.
    small.get_by_label("Enable Pro manual server setup").click();
    small.run_steps(2);
    for label in [
        "Choose existing folder...",
        "Choose custom jar...",
        "Command preview (display only; quoting is approximate)",
        "Reset launch to Crafthost defaults",
        "Raw config editor",
        "Browse all files...",
    ] {
        scroll_label_to(&mut small, label, 360.0);
        assert_inside("pro at minimum size", label, bounds(&small, label), screen);
    }
    // Render the raw-config block from its heading, not from a clipped line of
    // the warning text above it.
    scroll_label_to(&mut small, "Raw config editor", 360.0);
    assert_inside(
        "pro at minimum size",
        "Raw config editor",
        bounds(&small, "Raw config editor"),
        screen,
    );
    snapshot_sized(
        &mut small,
        "09c-settings-pro-lower-min",
        MIN.0 as u32,
        MIN.1 as u32,
    );
}

#[test]
fn unsaved_pro_draft_blocks_download_and_migration_and_warns_in_files() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("pro-draft-guard");
    let cfg = server_config("pro-draft-guard", "Pro Draft", &dir);
    let mut app = make_app(&egui::Context::default(), vec![cfg]);
    let mut draft = app.cfg.find("pro-draft-guard").unwrap().clone();
    draft.pro_mode = true;
    app.server_ui
        .entry("pro-draft-guard".to_string())
        .or_default()
        .draft = Some(draft);

    app.download_version("pro-draft-guard", "1.21.4".to_string());
    assert!(
        app.jobs.is_empty(),
        "Download must not start for an unsaved Pro draft"
    );
    assert!(
        !app.cfg.find("pro-draft-guard").unwrap().pro_mode,
        "a refused Download must not silently save the Pro draft"
    );

    app.migrate_server(
        "pro-draft-guard",
        "1.21.4".to_string(),
        crafthost::migration::Software::Vanilla,
    );
    assert!(
        app.jobs.is_empty(),
        "Migrate must not start for an unsaved Pro draft"
    );
    assert!(
        !app.cfg.find("pro-draft-guard").unwrap().pro_mode,
        "a refused Migrate must not persist the Pro draft"
    );
    assert_eq!(app.cfg.find("pro-draft-guard").unwrap().jar, "server.jar");
    assert!(
        app.server_ui["pro-draft-guard"]
            .draft
            .as_ref()
            .unwrap()
            .pro_mode,
        "the Pro draft stays visible after the refusal"
    );

    // The raw-config warning follows the visible Pro draft too, not only the
    // saved flag.
    app.open_pro_config("pro-draft-guard", "server.properties");
    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label(
        "Pro raw config: saved exactly as typed. Crafthost does not validate this file, and it never runs its contents as a command.",
    );
}

#[test]
fn pro_raw_config_buttons_wait_for_a_new_folder_to_be_saved() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("pro-folder-draft");
    let cfg = server_config("pro-folder-draft", "Pro Folder Draft", &dir);
    let mut app = make_app(&egui::Context::default(), vec![cfg]);
    let mut draft = app.cfg.find("pro-folder-draft").unwrap().clone();
    draft.pro_mode = true;
    draft.dir = dir.join("different-folder");
    fs::create_dir_all(&draft.dir).unwrap();
    app.server_ui
        .entry("pro-folder-draft".to_string())
        .or_default()
        .draft = Some(draft);
    app.tab = Tab::Settings;
    let mut harness = harness(app);
    harness.run_steps(2);
    scroll(&mut harness, egui::pos2(640.0, 480.0), -900.0);
    harness.get_by_label("Save Pro & runtime before opening config files for the new folder.");
    assert!(
        harness.query_by_label("Browse all files...").is_none(),
        "raw config buttons must not point at the old saved folder"
    );
}

#[test]
fn pro_toggle_is_disabled_while_a_background_job_is_running() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("pro-busy");
    let cfg = server_config("pro-busy", "Pro Busy", &dir);
    let mut app = make_app(&egui::Context::default(), vec![cfg]);
    app.jobs.push(running_job(
        Some("pro-busy"),
        Some(&dir),
        JobKind::Migration {
            server_id: "pro-busy".to_string(),
            version: "1.21.4".to_string(),
            software: "Paper".to_string(),
            jar: "server.jar".to_string(),
            cancel: Default::default(),
            report: Default::default(),
        },
    ));
    app.tab = Tab::Settings;
    let mut harness = harness(app);
    harness.run_steps(2);
    scroll(&mut harness, egui::pos2(640.0, 480.0), -900.0);
    assert!(
        harness
            .get_by_label("Enable Pro manual server setup")
            .is_disabled(),
        "Pro cannot be selected while a background job may replace files"
    );
    harness.get_by_label("Pro mode can be changed after the current background job finishes.");
}

#[test]
fn completed_migration_does_not_adopt_into_an_unsaved_pro_draft() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("pro-migration-finish");
    let mut cfg = server_config("pro-migration-finish", "Pro Migration", &dir);
    cfg.jar = "my-custom-server.jar".to_string();
    cfg.launch_args = "libraries/net/minecraftforge/forge/1/win_args.txt".to_string();
    let original_version = cfg.version.clone();
    let mut app = make_app(&egui::Context::default(), vec![cfg]);
    let mut draft = app.cfg.find("pro-migration-finish").unwrap().clone();
    draft.pro_mode = true;
    app.server_ui
        .entry("pro-migration-finish".to_string())
        .or_default()
        .draft = Some(draft);

    let job = running_job(
        Some("pro-migration-finish"),
        Some(&dir),
        JobKind::Migration {
            server_id: "pro-migration-finish".to_string(),
            version: "1.21.9".to_string(),
            software: "Paper".to_string(),
            jar: "server.jar".to_string(),
            cancel: Default::default(),
            report: Default::default(),
        },
    );
    job.progress.lock().unwrap().message =
        "1 worlds, 0 players, 0 plugins, 0 resource packs; backup pre-migration.zip".to_string();
    job.progress.lock().unwrap().done = true;
    app.jobs.push(job);
    let mut harness = harness(app);
    wait_until(&mut harness, Duration::from_secs(3), |h| {
        h.state().jobs.is_empty()
    });

    let stored = harness.state().cfg.find("pro-migration-finish").unwrap();
    assert!(
        !stored.pro_mode,
        "the refusal must not persist the Pro draft"
    );
    assert_eq!(stored.version, original_version);
    assert_eq!(stored.jar, "my-custom-server.jar");
    assert_eq!(
        stored.launch_args,
        "libraries/net/minecraftforge/forge/1/win_args.txt"
    );
    let draft = harness.state().server_ui["pro-migration-finish"]
        .draft
        .as_ref()
        .expect("the visible Pro draft stays");
    assert!(draft.pro_mode);
    assert_eq!(draft.version, original_version);
    assert_eq!(draft.jar, "my-custom-server.jar");
    assert!(harness.state().toasts.iter().any(|toast| {
        toast.error
            && toast
                .text
                .contains("Pro mode kept the saved jar and launch")
    }));
}

#[test]
fn pro_start_never_replaces_the_chosen_jar_or_command() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("pro-start");
    let custom = dir.join("my-custom-server.jar");
    write_pro_server_jar(&custom);
    let bytes = fs::read(&custom).unwrap();
    fs::write(
        dir.join("eula.txt"),
        "eula=true
",
    )
    .unwrap();
    let helper_root = ui_root().join("pro-helper");
    fs::create_dir_all(&helper_root).unwrap();
    let java = compile_pro_fake_java(&helper_root);
    let args_file = helper_root.join("args.txt");
    std::env::set_var("CRAFTHOST_PRO_ARGS", &args_file);

    let mut cfg = server_config("pro-start", "Pro Start", &dir);
    cfg.pro_mode = true;
    cfg.jar = "my-custom-server.jar".to_string();
    cfg.pro_launch_override = "-Xmx1G -jar my-custom-server.jar nogui".to_string();
    cfg.java_path = java.to_string_lossy().into_owned();

    let mut app = make_app(&egui::Context::default(), vec![cfg]);
    app.start_server("pro-start");

    let deadline = Instant::now() + Duration::from_secs(5);
    while !args_file.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let recorded = fs::read_to_string(&args_file).expect("the Pro start helper received argv");
    assert_eq!(
        recorded.lines().collect::<Vec<_>>(),
        vec!["-Xmx1G", "-jar", "my-custom-server.jar", "nogui"],
        "the full Start path must pass the parsed Pro command to Java"
    );
    assert_eq!(
        fs::read(&custom).unwrap(),
        bytes,
        "Start must not replace the Pro user's jar"
    );
    let stored = app.cfg.find("pro-start").unwrap();
    assert!(stored.pro_mode);
    assert_eq!(stored.jar, "my-custom-server.jar");
    assert_eq!(
        stored.pro_launch_override,
        "-Xmx1G -jar my-custom-server.jar nogui"
    );
    std::env::remove_var("CRAFTHOST_PRO_ARGS");
}

#[test]
fn pro_loader_folder_save_and_start_keeps_its_args_file() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("pro-loader");
    let args_dir = dir.join("libraries/net/minecraftforge/forge/1.21.4-54.0.0");
    fs::create_dir_all(&args_dir).unwrap();
    let platform = if cfg!(windows) {
        "win_args.txt"
    } else {
        "unix_args.txt"
    };
    let args_file = args_dir.join(platform);
    fs::write(&args_file, "-cp libraries/forge-server.jar\n").unwrap();

    let cfg = {
        let mut cfg = server_config("pro-loader", "Pro Loader", &dir);
        cfg.pro_mode = true;
        cfg
    };
    let mut edited = cfg.clone();
    crafthost::pro::apply_custom_folder(&mut edited, &dir).expect("the loader folder is detected");
    assert!(edited.jar.is_empty());
    assert!(edited.launch_args.ends_with(platform));

    let helper_root = ui_root().join("pro-loader-helper");
    fs::create_dir_all(&helper_root).unwrap();
    let java = compile_pro_fake_java(&helper_root);
    edited.java_path = java.to_string_lossy().into_owned();
    let recorded_args = helper_root.join("args.txt");
    std::env::set_var("CRAFTHOST_PRO_ARGS", &recorded_args);

    let mut app = make_app(&egui::Context::default(), vec![cfg]);
    app.save_runtime_config("pro-loader", &edited);
    let saved_launch = app
        .cfg
        .find("pro-loader")
        .expect("server")
        .launch_args
        .clone();
    assert!(
        saved_launch.ends_with(platform),
        "saving a Pro loader server must keep its detected args file"
    );
    assert!(app.cfg.find("pro-loader").unwrap().jar.is_empty());

    app.start_server("pro-loader");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !recorded_args.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let recorded =
        fs::read_to_string(&recorded_args).expect("the loader start helper received argv");
    assert!(
        recorded
            .lines()
            .any(|arg| arg.starts_with('@') && arg.ends_with(platform)),
        "the loader launch must pass its generated args file, got {recorded:?}"
    );
    assert_eq!(
        app.cfg.find("pro-loader").unwrap().launch_args,
        saved_launch,
        "Start must not erase the Pro loader launch"
    );
    std::env::remove_var("CRAFTHOST_PRO_ARGS");
}

// ------------------------------------------------- create: no silent failures

#[test]
fn create_without_a_name_explains_why_in_the_dialog() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, Vec::new());
    let mut harness = harness(app);

    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    harness.state_mut().new.name = String::new();
    harness.run_steps(1);
    harness.get_by_label("Create server").click();
    harness.run_steps(2);

    let state = harness.state();
    assert!(state.new.open, "the dialog must stay open after a refusal");
    assert!(state.jobs.is_empty(), "nothing should start without a name");
    assert!(state.cfg.servers.is_empty());
    let error = state.new.error.clone().expect("inline explanation");
    assert!(error.contains("Give the server a name"), "{error}");
    assert!(
        harness.get_all_by_label(&error).count() >= 1,
        "the reason must be visible in the dialog, not just in state"
    );
}

#[test]
fn create_reports_an_unwritable_folder_in_the_dialog() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, Vec::new());
    let mut harness = harness(app);

    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    // A regular file used as the parent makes create_dir_all fail on every OS.
    let blocker = ui_root().join("blocking-file");
    fs::write(&blocker, b"not a folder").unwrap();
    let target = blocker.join("server");
    harness.state_mut().new.name = "Unwritable".to_string();
    harness.state_mut().new.dir = target.to_string_lossy().to_string();
    harness.run_steps(1);

    harness.get_by_label("Create server").click();
    harness.run_steps(2);
    wait_for_jobs(&mut harness, 10_000);

    let state = harness.state();
    assert!(
        state.new.open,
        "the dialog must stay open with the explanation"
    );
    assert!(state.new.pending.is_none());
    assert!(state.cfg.servers.is_empty(), "no server may be added");
    let error = state.new.error.clone().expect("inline error");
    assert!(error.contains("could not create"), "{error}");
    assert!(!target.exists(), "no partial folder may be left behind");
    assert!(
        state.action_error.is_some(),
        "the persistent banner must carry the failure too"
    );
    assert!(harness.get_all_by_label(&error).count() >= 1);

    // Dismiss must dismiss both surfaces, not resurrect the same text in the
    // banner behind the dialog.
    harness.get_by_label("Dismiss").click();
    harness.run_steps(2);
    assert!(harness.state().new.error.is_none());
    assert!(harness.state().action_error.is_none());
}

#[test]
fn create_reports_a_config_save_failure_and_rolls_back_the_folder() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, Vec::new());
    let mut harness = harness(app);
    let (metadata_url, server) = tiny_migration_server();
    harness.state_mut().version_list = vec![VersionEntry {
        id: "1.21.4".to_string(),
        kind: "release".to_string(),
        url: metadata_url,
    }];
    harness.state_mut().releases = vec!["1.21.4".to_string()];

    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    let target = ui_root().join("servers").join("save-failure");
    let _ = fs::remove_dir_all(&target);
    harness.state_mut().new.name = "Save Failure".to_string();
    harness.state_mut().new.dir = target.to_string_lossy().to_string();
    harness.state_mut().new.start_after_create = false;
    harness.run_steps(1);

    // The atomic save renames config.json.tmp over config.json. A directory at
    // that path makes the rename fail on every platform.
    let config = crafthost::model::config_path();
    let _ = fs::remove_file(&config);
    fs::create_dir(&config).unwrap();

    harness.get_by_label("Create server").click();
    harness.run_steps(2);
    wait_for_jobs(&mut harness, 10_000);
    server.join().unwrap();

    let state = harness.state();
    assert!(
        state.cfg.servers.is_empty(),
        "a server that was not written to config.json must not stay in memory"
    );
    assert!(
        !target.exists(),
        "the prepared folder must be rolled back when the list cannot be saved"
    );
    let error = state.new.error.clone().expect("save error in the dialog");
    assert!(error.contains("could not save its server"), "{error}");
    assert!(error.contains("config.json"), "{error}");
    let banner = state.action_error.clone().expect("persistent save error");
    assert!(
        banner.contains("Nothing was added and the prepared folder was removed"),
        "the banner must keep the cleanup facts: {banner}"
    );
    assert!(harness.get_all_by_label(&error).count() >= 1);

    // After the dialog closes, the banner still has the full explanation.
    harness.get_by_label("Cancel").click();
    harness.run_steps(2);
    assert!(!harness.state().new.open);
    let banner = harness.state().action_error.clone().expect("banner");
    assert!(banner.contains("could not save its server"), "{banner}");
    assert!(banner.contains("prepared folder was removed"), "{banner}");
}

#[test]
fn create_failure_keeps_the_form_and_names_the_download_error() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, Vec::new());
    let mut harness = harness(app);
    let (metadata_url, server) = failing_jar_server();
    harness.state_mut().version_list = vec![VersionEntry {
        id: "1.21.4".to_string(),
        kind: "release".to_string(),
        url: metadata_url,
    }];
    harness.state_mut().releases = vec!["1.21.4".to_string()];

    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    let target = ui_root().join("servers").join("failed-download");
    let _ = fs::remove_dir_all(&target);
    harness.state_mut().new.name = "Failed Download".to_string();
    harness.state_mut().new.dir = target.to_string_lossy().to_string();
    harness.state_mut().new.start_after_create = false;
    harness.run_steps(1);

    harness.get_by_label("Create server").click();
    harness.run_steps(2);
    wait_for_jobs(&mut harness, 10_000);
    server.join().unwrap();

    let state = harness.state();
    assert!(state.new.open, "the completed form must come back");
    assert!(state.new.pending.is_none());
    assert_eq!(state.new.name, "Failed Download", "typed values are kept");
    assert!(state.cfg.servers.is_empty());
    assert!(!target.exists(), "the incomplete folder must be removed");
    let error = state.new.error.clone().expect("inline download error");
    assert!(error.contains("500"), "the HTTP failure is named: {error}");
    assert!(error.contains("Nothing was added"), "{error}");
    assert!(state.action_error.is_some());
    assert!(harness.get_all_by_label(&error).count() >= 1);
}

#[test]
fn create_shows_a_live_step_while_it_runs() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, Vec::new());
    let mut harness = harness(app);
    let (metadata_url, server) = slow_migration_server();
    harness.state_mut().version_list = vec![VersionEntry {
        id: "1.21.4".to_string(),
        kind: "release".to_string(),
        url: metadata_url,
    }];
    harness.state_mut().releases = vec!["1.21.4".to_string()];

    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    let target = ui_root().join("servers").join("progress-visible");
    let _ = fs::remove_dir_all(&target);
    harness.state_mut().new.name = "Progress Visible".to_string();
    harness.state_mut().new.dir = target.to_string_lossy().to_string();
    harness.state_mut().new.start_after_create = false;
    harness.run_steps(1);

    harness.get_by_label("Create server").click();
    harness.run_steps(1);
    std::thread::sleep(Duration::from_millis(80));
    harness.run_steps(1);

    let (label, message, fraction) = {
        let state = harness.state();
        let pending = state
            .new
            .pending
            .as_ref()
            .expect("the dialog must show a pending creation");
        let progress = pending.progress.lock().unwrap();
        (
            pending.label.clone(),
            progress.message.clone(),
            progress.fraction,
        )
    };
    assert!(label.contains("Creating Minecraft 1.21.4"));
    assert!(fraction > 0.0, "the progress bar must have moved");
    assert!(
        message.contains("Creating the server folder")
            || message.contains("Reading version metadata")
            || message.contains("Downloading the Minecraft server jar")
            || message.contains("Downloading server.jar"),
        "the current step must be named, got {message:?}"
    );
    harness.get_by_label(&label);
    assert!(
        harness.query_by_label("Cancel install").is_some(),
        "a pending creation must remain cancellable"
    );
    assert!(
        harness
            .query_by_label(
                "Cancelling removes the files this attempt added and creates no server."
            )
            .is_some(),
        "a direct create writes into the chosen folder, not a staging folder"
    );
    assert!(
        harness
            .query_by_label("Cancelling removes the staging folder and creates no server.")
            .is_none(),
        "the direct-create copy must not claim a staging folder"
    );

    wait_for_jobs(&mut harness, 10_000);
    server.join().unwrap();
}

#[test]
fn panicking_version_fetch_reports_the_reason_and_offers_retry() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.version_list.clear();
    app.releases.clear();
    let mut harness = harness(app);

    harness
        .state_mut()
        .versions
        .spawn(|| panic!("simulated version fetch crash"));
    // The worker thread needs a scheduler slot; four frames can finish before
    // it even starts on a loaded machine.
    wait_until(&mut harness, Duration::from_secs(5), |harness| {
        !harness.state().versions.running()
    });
    harness.run_steps(1);

    let state = harness.state();
    assert!(
        !state.versions.running(),
        "a panicked fetch must clear the running state"
    );
    let error = state
        .versions_error
        .clone()
        .expect("the failure must be recorded");
    assert!(error.contains("stopped unexpectedly"), "{error}");

    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    assert!(harness
        .query_by_label("Version list unavailable.")
        .is_some());
    assert!(
        harness.get_all_by_label("Retry").count() >= 1,
        "the dialog must offer a retry instead of a dead picker"
    );
    assert!(
        harness
            .query_by_label(
                "Mojang's version list could not be loaded: the request stopped unexpectedly: simulated version fetch crash"
            )
            .is_some(),
        "the exact reason must be on screen"
    );
}

#[test]
fn download_failure_leaves_a_persistent_explanation() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let dir = server_dir("download-fails");
    let _ = fs::remove_file(dir.join("server.jar"));
    let cfg = server_config("download-fails", "Download Fails", &dir);
    let app = make_app(&ctx, vec![cfg]);
    let mut harness = harness(app);
    let (metadata_url, server) = failing_jar_server();

    harness.state_mut().download_server_version(
        "download-fails",
        VersionEntry {
            id: "1.21.4".to_string(),
            kind: "release".to_string(),
            url: metadata_url,
        },
        "Vanilla".to_string(),
        false,
        false,
        None,
        false,
    );
    wait_for_jobs(&mut harness, 10_000);
    server.join().unwrap();

    let state = harness.state();
    assert!(
        state.cfg.find("download-fails").is_some(),
        "a failed download must not delete an existing server"
    );
    let error = state.action_error.clone().expect("persistent error");
    assert!(error.contains("500"), "the cause is named: {error}");
    assert!(state.jobs.is_empty(), "the job must not stay running");
    assert_eq!(
        harness.get_all_by_label(&error).count(),
        1,
        "the full error must be on screen exactly once"
    );
}

#[test]
fn persistent_error_banner_shows_the_full_message_and_dismisses() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, Vec::new());
    let mut harness = harness(app);
    let message = "Could not replace server.jar: the download was blocked by antivirus. Allow Crafthost in your antivirus, then press Download again.".to_string();

    // A closed dialog can still hold an old inline error. Dismissing the banner
    // must clear that too, or reopening the dialog resurrects the message.
    harness.state_mut().new.error = Some("old inline failure".to_string());
    harness.state_mut().toast(message.clone(), true);
    harness.run_steps(2);
    assert_eq!(
        harness.state().action_error.as_deref(),
        Some(message.as_str())
    );
    assert_eq!(
        harness.get_all_by_label(&message).count(),
        1,
        "the banner shows the untruncated message once"
    );

    harness.get_by_label("Dismiss").click();
    harness.run_steps(2);
    assert!(harness.state().action_error.is_none());
    assert!(harness.state().new.error.is_none());
    assert!(harness.query_by_label(&message).is_none());
}

#[test]
fn error_banner_and_toast_mask_secrets_and_home_paths() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, Vec::new());
    let mut harness = harness(app);
    let raw =
        "Could not read C:\\Users\\Joris\\AppData\\config.json: password=hunter2 token=abc123";
    let masked = crafthost::redact::text(raw);
    assert!(masked.contains("[home]") && masked.contains("[redacted]"));

    harness.state_mut().action_error = Some(raw.to_string());
    harness.state_mut().toast(raw, true);
    harness.run_steps(2);

    assert!(
        harness
            .state()
            .toasts
            .iter()
            .all(|toast| toast.text == masked),
        "the stored toast text is masked"
    );
    assert_eq!(
        harness.get_all_by_label(&masked).count(),
        1,
        "the banner shows the masked message"
    );
    assert!(
        harness.query_by_label(raw).is_none(),
        "the raw message with user name and secrets is never shown"
    );
}

#[test]
fn create_error_fits_the_minimum_window() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, Vec::new());
    let mut harness = harness_sized(app, egui::vec2(1020.0, 640.0));
    let screen = (0.0, 0.0, 1020.0, 640.0);

    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    harness.state_mut().new.name = String::new();
    harness.run_steps(1);
    harness.get_by_label("Create server").click();
    harness.run_steps(2);

    assert!(
        harness.state().new.error.is_some(),
        "the refusal must be shown"
    );
    assert_inside(
        "minimum window",
        "error panel",
        bounds(
            &harness,
            "Give the server a name, then press Create server.",
        ),
        screen,
    );
    assert_inside(
        "minimum window",
        "create button",
        bounds(&harness, "Create server"),
        screen,
    );
    assert_inside(
        "minimum window",
        "cancel button",
        bounds(&harness, "Cancel"),
        screen,
    );
}

#[test]
fn cancelling_a_direct_create_removes_its_files_and_explains_why() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, Vec::new());
    let mut harness = harness(app);
    // The handle is detached: the test cancels while the slow response is in
    // flight, so the fixture thread may still be sleeping when the test ends.
    let (metadata_url, _server) = slow_migration_server();
    harness.state_mut().version_list = vec![VersionEntry {
        id: "1.21.4".to_string(),
        kind: "release".to_string(),
        url: metadata_url,
    }];
    harness.state_mut().releases = vec!["1.21.4".to_string()];

    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    let target = ui_root().join("servers").join("cancel-direct");
    let _ = fs::remove_dir_all(&target);
    harness.state_mut().new.name = "Cancel Direct".to_string();
    harness.state_mut().new.dir = target.to_string_lossy().to_string();
    harness.state_mut().new.start_after_create = false;
    harness.run_steps(1);

    harness.get_by_label("Create server").click();
    harness.run_steps(1);
    std::thread::sleep(Duration::from_millis(80));
    harness.run_steps(1);
    assert!(
        harness.state().new.pending.is_some(),
        "creation should still be running"
    );
    harness.get_by_label("Cancel install").click();
    harness.run_steps(2);
    wait_for_jobs(&mut harness, 10_000);

    let state = harness.state();
    assert!(
        !target.exists(),
        "cancelling must remove the files this attempt added"
    );
    assert!(state.cfg.servers.is_empty(), "no server may be registered");
    assert!(state.new.open, "the form comes back");
    assert!(state.new.pending.is_none());
    let error = state.new.error.clone().expect("cancel explanation");
    assert!(error.contains("cancelled"), "{error}");
    assert!(
        state
            .toasts
            .iter()
            .any(|toast| toast.text.contains("cancelled")),
        "the cancel must be reported: {:?}",
        state
            .toasts
            .iter()
            .map(|toast| &toast.text)
            .collect::<Vec<_>>()
    );
}

#[test]
fn retrying_the_version_list_clears_the_old_error_banner() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    // Keep retry_versions from launching a real network request: a fetch is
    // already running, so the retry path only clears the stale failure.
    app.versions.spawn(|| {
        std::thread::sleep(Duration::from_millis(300));
        Ok(Vec::new())
    });
    app.toast(
        "Version list failed: the request timed out".to_string(),
        true,
    );
    assert!(app.action_error.is_some());
    app.retry_versions();
    assert!(
        app.action_error.is_none(),
        "a retry must not leave the old failure banner above a working picker"
    );
    std::thread::sleep(Duration::from_millis(350));
}

#[test]
fn create_succeeds_when_the_data_directory_does_not_exist_yet() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, Vec::new());
    let mut harness = harness(app);
    let (metadata_url, server) = tiny_migration_server();
    harness.state_mut().version_list = vec![VersionEntry {
        id: "1.21.4".to_string(),
        kind: "release".to_string(),
        url: metadata_url,
    }];
    harness.state_mut().releases = vec!["1.21.4".to_string()];

    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    let data = ui_root();
    // First launch: no Crafthost data directory at all, not even config.json.
    fs::remove_dir_all(&data).unwrap();
    let target = data.join("servers").join("clean-first-run");
    harness.state_mut().new.name = "Clean First Run".to_string();
    harness.state_mut().new.dir = target.to_string_lossy().to_string();
    harness.state_mut().new.start_after_create = false;
    harness.run_steps(1);

    harness.get_by_label("Create server").click();
    harness.run_steps(2);
    wait_for_jobs(&mut harness, 10_000);
    server.join().unwrap();

    let state = harness.state();
    assert_eq!(state.cfg.servers.len(), 1, "the server must be created");
    assert!(
        crafthost::model::config_path().is_file(),
        "the missing data directory and config.json must be created"
    );
    assert!(target.join("server.jar").is_file());
    assert!(target.join("eula.txt").is_file());
    assert!(state.new.pending.is_none());
}

#[test]
fn create_failure_keeps_a_user_chosen_empty_folder() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, Vec::new());
    let mut harness = harness(app);
    let (metadata_url, server) = failing_jar_server();
    harness.state_mut().version_list = vec![VersionEntry {
        id: "1.21.4".to_string(),
        kind: "release".to_string(),
        url: metadata_url,
    }];
    harness.state_mut().releases = vec!["1.21.4".to_string()];

    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    let target = ui_root().join("servers").join("existing-empty");
    let _ = fs::remove_dir_all(&target);
    fs::create_dir_all(&target).unwrap();
    harness.state_mut().new.name = "Existing Empty".to_string();
    harness.state_mut().new.dir = target.to_string_lossy().to_string();
    harness.state_mut().new.start_after_create = false;
    harness.run_steps(1);

    harness.get_by_label("Create server").click();
    harness.run_steps(2);
    wait_for_jobs(&mut harness, 10_000);
    server.join().unwrap();

    let state = harness.state();
    assert!(state.cfg.servers.is_empty());
    assert!(
        target.is_dir(),
        "a folder the user chose must survive a failed create"
    );
    assert!(
        fs::read_dir(&target).unwrap().next().is_none(),
        "only the failed attempt's files are removed"
    );
    let error = state.new.error.clone().expect("inline error");
    assert!(error.contains("500"), "{error}");
}

#[test]
fn create_refuses_an_occupied_folder_without_touching_it() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, Vec::new());
    let mut harness = harness(app);

    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    let target = ui_root().join("servers").join("occupied");
    let _ = fs::remove_dir_all(&target);
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("keep-me.txt"), b"user data").unwrap();
    harness.state_mut().new.name = "Occupied".to_string();
    harness.state_mut().new.dir = target.to_string_lossy().to_string();
    harness.run_steps(1);

    harness.get_by_label("Create server").click();
    harness.run_steps(2);
    wait_for_jobs(&mut harness, 10_000);

    let state = harness.state();
    assert!(state.cfg.servers.is_empty());
    assert_eq!(
        fs::read_to_string(target.join("keep-me.txt")).unwrap(),
        "user data",
        "an occupied folder must not be modified"
    );
    let error = state.new.error.clone().expect("inline error");
    assert!(error.contains("already has files"), "{error}");
}

#[test]
fn migration_failure_names_the_cause_and_the_next_step() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let dir = server_dir("migration-fails");
    let cfg = server_config("migration-fails", "Migration Fails", &dir);
    let app = make_app(&ctx, vec![cfg]);
    let mut harness = harness(app);
    // Detached: if migration refuses before the network, the fixture thread is
    // still waiting for a request and must not hang the test.
    let (metadata_url, _server) = failing_jar_server();
    harness.state_mut().version_list = vec![VersionEntry {
        id: "1.21.4".to_string(),
        kind: "release".to_string(),
        url: metadata_url,
    }];

    harness.state_mut().migrate_server(
        "migration-fails",
        "1.21.4".to_string(),
        crafthost::migration::Software::Vanilla,
    );
    wait_for_jobs(&mut harness, 10_000);

    let state = harness.state();
    assert!(
        state.cfg.find("migration-fails").is_some(),
        "a failed migration must not delete the server"
    );
    let error = state
        .action_error
        .clone()
        .expect("persistent migration error");
    assert!(error.contains("Migration"), "{error}");
    assert!(
        error.contains("try the migration again"),
        "the failure must say what to do next: {error}"
    );
}

#[test]
fn save_failure_keeps_a_user_chosen_folder_and_says_so() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, Vec::new());
    let mut harness = harness(app);
    let (metadata_url, server) = tiny_migration_server();
    harness.state_mut().version_list = vec![VersionEntry {
        id: "1.21.4".to_string(),
        kind: "release".to_string(),
        url: metadata_url,
    }];
    harness.state_mut().releases = vec!["1.21.4".to_string()];

    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    let target = ui_root().join("servers").join("save-failure-existing");
    let _ = fs::remove_dir_all(&target);
    fs::create_dir_all(&target).unwrap();
    harness.state_mut().new.name = "Save Existing".to_string();
    harness.state_mut().new.dir = target.to_string_lossy().to_string();
    harness.state_mut().new.start_after_create = false;
    harness.run_steps(1);

    let config = crafthost::model::config_path();
    let _ = fs::remove_file(&config);
    fs::create_dir(&config).unwrap();

    harness.get_by_label("Create server").click();
    harness.run_steps(2);
    wait_for_jobs(&mut harness, 10_000);
    server.join().unwrap();

    let state = harness.state();
    assert!(state.cfg.servers.is_empty());
    assert!(
        target.is_dir(),
        "a folder the user chose must survive a save failure"
    );
    assert!(
        fs::read_dir(&target).unwrap().next().is_none(),
        "only the attempt's files are removed from the user's folder"
    );
    let error = state.new.error.clone().expect("inline save error");
    assert!(error.contains("itself was kept"), "{error}");
    assert!(
        !error.contains("prepared folder was removed"),
        "must not claim the user's folder was removed: {error}"
    );
}

#[test]
fn paper_direct_create_downloads_and_registers_the_server() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, Vec::new());
    let mut harness = harness(app);
    let (api_base, server) = tiny_paper_server();
    harness.state_mut().software_sources.fill = api_base;

    harness.get_by_label("+ New server").click();
    harness.run_steps(2);
    harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Server software")
        .click();
    harness.run_steps(2);
    harness.get_all_by_label("Paper").last().unwrap().click();
    harness.run_steps(2);
    assert_eq!(harness.state().new.server_type, ServerFlavor::Paper);

    let target = ui_root().join("servers").join("paper-direct");
    let _ = fs::remove_dir_all(&target);
    harness.state_mut().new.name = "Paper Direct".to_string();
    harness.state_mut().new.dir = target.to_string_lossy().to_string();
    harness.state_mut().new.version = "1.21.4".to_string();
    harness.state_mut().new.start_after_create = false;
    harness.run_steps(1);

    harness.get_by_label("Create server").click();
    harness.run_steps(2);
    wait_for_jobs(&mut harness, 10_000);
    server.join().unwrap();

    let state = harness.state();
    assert_eq!(
        state.cfg.servers.len(),
        1,
        "the Paper server must be created"
    );
    assert_eq!(state.cfg.servers[0].software, "Paper");
    assert!(
        target.join("server.jar").is_file(),
        "the Paper jar must be published only after verification"
    );
    assert!(target.join("eula.txt").is_file());
    assert!(state.new.pending.is_none());
}

#[test]
fn server_settings_do_not_show_app_update_controls() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("update-app-level");
    let ctx = settled_ctx();
    let mut app = make_app(
        &ctx,
        vec![server_config("update-app-level", "App Level", &dir)],
    );
    app.update.checked = true;
    app.update.found = Some(update_test_manifest(
        "9.9.9",
        "https://crafthost.freebuff.site/downloads/Crafthost-9.9.9.exe",
        b"staged update",
    ));
    app.tab = Tab::Settings;
    let mut harness = harness(app);
    harness.run_steps(2);

    for label in [
        "Updates",
        "Check for updates",
        "Download update",
        "Install and restart",
        "Skip this version",
        "Update on exit",
    ] {
        assert!(
            harness.query_by_label(label).is_none(),
            "server Settings must not show the app update control {label:?}"
        );
    }

    // The app-level entry is in the top bar and works while a server is selected.
    harness.get_by_label("Crafthost settings").click();
    harness.run_steps(2);
    harness.get_by_label("Updates");
    harness.get_by_label("Check for updates");
    harness.get_by_label("Skip this version");
}

const REFUSED_JOIN_LINE: &str = "[12:00:04] [Server thread/INFO]: Disconnecting com.mojang.authlib.GameProfile@57dff0eb[id=6e2001c6-ae2c-4cb9-8508-bd7813fd3b72,name=Alex,properties={},legacy=false] (/192.168.1.13:50343): You are not white-listed on this server!";

#[test]
fn refused_whitelist_joins_can_be_opped_and_whitelisted_from_the_players_tab() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "refused-whitelist";
    let dir = server_dir(id);
    let properties_before = fs::read(dir.join("server.properties")).unwrap();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Whitelist Server", &dir)]);
    let shared = app.runtime(id).shared.clone();
    {
        let runtime = app.runtime(id);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
    }
    // The server writes the attempt and then its own lost-connection echo.
    shared.ingest(REFUSED_JOIN_LINE);
    shared.ingest(
        "[12:00:04] [Server thread/INFO]: com.mojang.authlib.GameProfile@57dff0eb[id=6e2001c6-ae2c-4cb9-8508-bd7813fd3b72,name=Alex,properties={},legacy=false] (/192.168.1.13:50343) lost connection: You are not white-listed on this server!",
    );
    app.tab = Tab::Players;

    let mut harness = harness(app);
    harness.run_steps(2);

    assert!(
        harness.query_by_label("Refused joins").is_some(),
        "the refused join must have its own section"
    );
    assert!(harness.query_by_label("1 attempt").is_some());
    assert!(
        sent.lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty(),
        "showing a refused join must not whitelist or op anyone"
    );

    // A tab switch must not lose the session row.
    harness.get_by_label("Console").click();
    harness.run_steps(2);
    harness.get_by_label("Players").click();
    harness.run_steps(2);
    assert!(harness.query_by_label("1 attempt").is_some());

    harness.get_by_label("OP").click();
    harness.run_steps(2);
    assert_eq!(
        String::from_utf8(
            sent.lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone()
        )
        .unwrap(),
        "op Alex\n"
    );

    harness.get_by_label("Add to whitelist").click();
    harness.run_steps(2);
    assert_eq!(
        String::from_utf8(
            sent.lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone()
        )
        .unwrap(),
        "op Alex\nwhitelist add Alex\n",
        "the one-click action must use the console command path"
    );

    let shared = harness.state_mut().runtime(id).shared.clone();
    shared.ingest("[12:00:10] [Server thread/INFO]: Added Alex to the whitelist");
    harness.run_steps(2);

    let cache = &harness.state().runtimes.get(id).unwrap().cache;
    assert!(cache.refused.is_empty(), "the refused row must move away");
    assert_eq!(cache.whitelisted, vec!["Alex".to_string()]);
    assert!(cache.players.is_empty(), "a refused player is not online");
    assert!(harness.query_by_label("Refused joins").is_none());
    assert!(harness.query_by_label("Whitelisted").is_some());
    assert_eq!(
        fs::read(dir.join("server.properties")).unwrap(),
        properties_before,
        "one-click whitelisting must not edit server.properties"
    );
}

#[test]
fn short_info_refusal_offers_add_to_whitelist_and_sends_the_command() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "short-refusal";
    let dir = server_dir(id);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Whitelist Server", &dir)]);
    let shared = app.runtime(id).shared.clone();
    {
        let runtime = app.runtime(id);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
    }
    shared.ingest(
        "[22:19:22 INFO]: Disconnecting CrafthostTest (/127.0.0.1:59071): You are not whitelisted on this server!",
    );
    app.tab = Tab::Players;

    let mut harness = harness(app);
    harness.run_steps(2);

    assert!(
        harness.state().toasts.iter().any(|toast| toast
            .text
            .contains("CrafthostTest tried to join but is not whitelisted")),
        "the refusal must also show a toast outside the Players tab"
    );
    harness.get_by_label("Add to whitelist").click();
    harness.run_steps(2);
    assert_eq!(
        String::from_utf8(
            sent.lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone()
        )
        .unwrap(),
        "whitelist add CrafthostTest\n"
    );
}

#[test]
fn offline_whitelist_add_writes_the_offline_uuid_and_reloads() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "offline-whitelist";
    let dir = server_dir(id);
    let mut props = Properties::load(&dir);
    props.set_bool("online-mode", false);
    props.save(&dir).unwrap();
    let _ = fs::remove_file(dir.join("whitelist.json"));

    let sent = Arc::new(Mutex::new(Vec::new()));
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Offline Whitelist", &dir)]);
    {
        let runtime = app.runtime(id);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
    }
    app.tab = Tab::Players;

    let mut harness = harness(app);
    harness.run_steps(2);
    replace_text(&mut harness, "Player name", "crafthosttest");
    harness.get_by_label("Whitelist add").click();
    harness.run_steps(2);

    assert_eq!(
        String::from_utf8(
            sent.lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone()
        )
        .unwrap(),
        "whitelist reload\n",
        "offline mode must write the file and reload it, not ask Mojang"
    );
    let entries: Vec<serde_json::Value> = serde_json::from_str(
        &fs::read_to_string(dir.join("whitelist.json")).expect("whitelist.json"),
    )
    .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["name"], "crafthosttest");
    assert_eq!(entries[0]["uuid"], "ce1f29e8-c50a-3e24-84a8-d8ba183930c3");
    assert_eq!(entries[0].as_object().unwrap().len(), 2);
    let cache = &harness.state().runtimes.get(id).unwrap().cache;
    assert_eq!(cache.whitelisted, vec!["crafthosttest".to_string()]);
    assert!(harness.query_by_label("crafthosttest").is_some());
}

#[test]
fn offline_one_click_add_replaces_a_lowercase_stale_entry_and_reloads() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "offline-stale-case";
    let dir = server_dir(id);
    let mut props = Properties::load(&dir);
    props.set_bool("online-mode", false);
    props.save(&dir).unwrap();
    fs::write(
        dir.join("whitelist.json"),
        r#"[{"uuid":"ce1f29e8-c50a-3e24-84a8-d8ba183930c3","name":"crafthosttest"}]"#,
    )
    .unwrap();

    let sent = Arc::new(Mutex::new(Vec::new()));
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Offline Stale", &dir)]);
    let shared = app.runtime(id).shared.clone();
    {
        let runtime = app.runtime(id);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
    }
    shared.ingest(
        "[22:19:22 INFO]: Disconnecting CrafthostTest (/127.0.0.1:59071): You are not whitelisted on this server!",
    );
    app.tab = Tab::Players;

    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(harness.query_by_label("Refused joins").is_some());
    assert!(harness.query_by_label("CrafthostTest").is_some());
    assert!(
        harness
            .state()
            .runtimes
            .get(id)
            .unwrap()
            .cache
            .whitelisted
            .is_empty(),
        "a live refusal must hide the stale lowercase entry"
    );

    harness.get_by_label("Add to whitelist").click();
    harness.run_steps(2);

    assert_eq!(
        String::from_utf8(
            sent.lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone()
        )
        .unwrap(),
        "whitelist reload\n"
    );
    let entries: Vec<serde_json::Value> = serde_json::from_str(
        &fs::read_to_string(dir.join("whitelist.json")).expect("whitelist.json"),
    )
    .unwrap();
    assert_eq!(entries.len(), 1, "the stale case variant must be replaced");
    assert_eq!(entries[0]["name"], "CrafthostTest");
    assert_eq!(entries[0]["uuid"], minecraft::offline_uuid("CrafthostTest"));
    let cache = &harness.state().runtimes.get(id).unwrap().cache;
    assert!(cache.refused.is_empty());
    assert_eq!(cache.whitelisted, vec!["CrafthostTest".to_string()]);
    assert!(harness.query_by_label("Refused joins").is_none());
}

#[test]
fn offline_manual_remove_matches_a_lowercase_entry_by_case() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "offline-manual-remove-case";
    let dir = server_dir(id);
    let mut props = Properties::load(&dir);
    props.set_bool("online-mode", false);
    props.save(&dir).unwrap();
    fs::write(
        dir.join("whitelist.json"),
        r#"[{"uuid":"ce1f29e8-c50a-3e24-84a8-d8ba183930c3","name":"crafthosttest"}]"#,
    )
    .unwrap();

    let sent = Arc::new(Mutex::new(Vec::new()));
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Offline Remove", &dir)]);
    {
        let runtime = app.runtime(id);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
    }
    app.tab = Tab::Players;

    let mut harness = harness(app);
    harness.run_steps(2);
    replace_text(&mut harness, "Player name", "CrafthostTest");
    harness.get_by_label("Whitelist remove").click();
    harness.run_steps(2);

    assert_eq!(
        String::from_utf8(
            sent.lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone()
        )
        .unwrap(),
        "whitelist reload\n"
    );
    let entries: Vec<serde_json::Value> = serde_json::from_str(
        &fs::read_to_string(dir.join("whitelist.json")).expect("whitelist.json"),
    )
    .unwrap();
    assert!(entries.is_empty(), "the lowercase entry must be removed");
    let cache = &harness.state().runtimes.get(id).unwrap().cache;
    assert!(cache.whitelisted.is_empty());
    assert!(harness.state().toasts.iter().any(|toast| toast
        .text
        .contains("Removed CrafthostTest from the whitelist")));
}

#[test]
fn online_whitelist_add_without_a_profile_gets_a_plain_error() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "online-missing-profile";
    let dir = server_dir(id);
    let mut props = Properties::load(&dir);
    props.set_bool("online-mode", true);
    props.save(&dir).unwrap();
    let _ = fs::remove_file(dir.join("whitelist.json"));

    let sent = Arc::new(Mutex::new(Vec::new()));
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Online Whitelist", &dir)]);
    let shared = app.runtime(id).shared.clone();
    {
        let runtime = app.runtime(id);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
    }
    app.tab = Tab::Players;

    let mut harness = harness(app);
    harness.run_steps(2);
    replace_text(&mut harness, "Player name", "crafthosttest");
    harness.get_by_label("Whitelist add").click();
    harness.run_steps(2);
    assert_eq!(
        String::from_utf8(
            sent.lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone()
        )
        .unwrap(),
        "whitelist add crafthosttest\n"
    );
    shared.ingest(
        "[12:00:05] [Server thread/WARN]: Couldn't find any profile with name crafthosttest",
    );
    harness.run_steps(2);

    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("real Minecraft account")),
        "the plain account message must reach the owner"
    );
    assert!(
        !dir.join("whitelist.json").exists(),
        "online mode must write nothing when the profile is missing"
    );
}

#[test]
fn the_dashboard_shows_current_values_peaks_and_a_stopped_server() {
    let _guard = serial();
    let _scratch = scratch();

    let alpha = server_dir("dashboard-alpha");
    let beta = server_dir("dashboard-beta");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![
            server_config("alpha", "Alpha", &alpha),
            server_config("beta", "Beta", &beta),
        ],
    );
    {
        let runtime = app.runtime("alpha");
        runtime.shared.lock().status = Status::Running;
        runtime.cache.status = Status::Running;
    }
    let at = Instant::now();
    app.dashboard = crafthost::dashboard::DashboardMonitor::fixed_for_test(vec![
        crafthost::dashboard::DashboardReading {
            id: "alpha".to_string(),
            cpu_percent: Some(12.3),
            ram_bytes: Some(1536 * 1024 * 1024),
            disk_bytes: Some(4 * 1024 * 1024 * 1024),
            at: Some(at),
        },
        crafthost::dashboard::DashboardReading {
            id: "beta".to_string(),
            cpu_percent: None,
            ram_bytes: None,
            disk_bytes: Some(1024 * 1024 * 1024),
            at: Some(at),
        },
    ]);
    app.dashboard_peaks.insert(
        "alpha".to_string(),
        crafthost::dashboard::ServerPeaks {
            cpu: Some(crafthost::dashboard::Peak {
                value: 42.5,
                at: "12:00:05".to_string(),
            }),
            ram: Some(crafthost::dashboard::Peak {
                value: 2.0 * 1024.0 * 1024.0 * 1024.0,
                at: "12:00:06".to_string(),
            }),
        },
    );
    app.tab = Tab::Dashboard;

    let mut harness = harness(app);
    harness.run_steps(3);
    assert!(harness
        .query_by_label(
            "CPU and RAM update every second. Folder size updates every 30 seconds. \
             Peaks last until the app closes."
        )
        .is_some());
    assert!(
        harness.query_by_label("12.3%").is_some(),
        "the running server's current CPU must be visible"
    );
    assert!(
        harness.query_by_label("peak 42.5% at 12:00:05").is_some(),
        "the CPU peak and its time must sit next to the current value"
    );
    assert!(
        harness.query_by_label("1536 MB (75%)").is_some(),
        "RAM is shown in MB and as a percent of the server's own limit"
    );
    assert!(harness
        .query_by_label("peak 2048 MB (100%) at 12:00:06")
        .is_some());
    assert!(
        harness.query_by_label("4096 MB (4.00 GB)").is_some(),
        "disk is shown in MB and GB"
    );
    assert!(
        harness.query_by_label("1024 MB (1.00 GB)").is_some(),
        "a stopped server keeps a real folder size"
    );
    if let Some(promo) = crafthost::partners::active_promo() {
        assert_eq!(promo.ad_label, "Partner");
        assert!(
            harness.query_by_label("Sponsored partner").is_none(),
            "the old sponsored label must not appear"
        );
        for label in [
            promo.ad_label,
            promo.sponsor,
            promo.price,
            promo.cta,
            promo.disclosure,
        ] {
            assert!(
                harness.query_by_label(label).is_some(),
                "the Dashboard partner ad must show {label:?}"
            );
        }
    }
    let image = snapshot_only(&mut harness, "42-dashboard");
    assert_eq!(image.width(), WIDTH as u32);
}

#[test]
fn one_server_never_shows_three_runtimes_for_copies_of_one_build() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("runtime-one-build");
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config("one-build", "One build", &dir)]);
    app.java_runtimes = [
        runtime_entry("server-folder", 25),
        runtime_entry("shared-cache", 25),
        runtime_entry("older-copy", 25),
    ]
    .into_iter()
    .map(|mut entry| {
        entry.info.manifest.release = "jdk-25.0.5.1+2".to_string();
        entry.users = vec!["One build".to_string()];
        entry
    })
    .collect();

    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(
        harness.query_by_label("1 runtime").is_some(),
        "three folders for one build must show as one runtime"
    );
    assert!(
        harness.query_by_label("3 runtimes").is_none(),
        "the old count showed every folder, not the server's runtime"
    );
}

#[test]
fn the_runtime_count_opens_a_panel_that_deletes_only_an_unused_runtime() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("runtime-panel");
    let root = java_runtime::runtime_root(&dir);
    fs::create_dir_all(root.join("bin")).unwrap();
    let java = root
        .join("bin")
        .join(if cfg!(windows) { "java.exe" } else { "java" });
    fs::write(&java, b"server java").unwrap();
    fs::write(root.join("bin/release"), "JAVA_VERSION=\"21.0.5\"\n").unwrap();
    java_runtime::write_manifest(&root, 21, "21.0.5", "server folder", None, None).unwrap();

    let cache = java_runtime::shared_runtime_root(25);
    fs::create_dir_all(cache.join("bin")).unwrap();
    fs::write(
        cache
            .join("bin")
            .join(if cfg!(windows) { "java.exe" } else { "java" }),
        b"shared java",
    )
    .unwrap();
    fs::write(cache.join("bin/release"), "JAVA_VERSION=\"25.0.1\"\n").unwrap();
    java_runtime::write_manifest(&cache, 25, "25.0.1", "shared cache", None, None).unwrap();

    let ctx = egui::Context::default();
    let mut cfg = server_config("runtime-panel", "Runtime panel server", &dir);
    cfg.java_path = java.to_string_lossy().into_owned();
    let mut app = make_app(&ctx, vec![cfg]);
    app.java_list = java_runtime::scan_available(&app.cfg.servers);
    app.java_list.push(JavaInstall {
        path: java_runtime::shared_cache_dir()
            .join("temurin-99/bin/java")
            .to_string_lossy()
            .into_owned(),
        version: Some("99".to_string()),
    });
    app.java_runtimes = java_runtime::runtime_inventory(&app.cfg.servers);
    assert_eq!(app.java_runtimes.len(), 2);
    assert_eq!(
        java_runtime::used_runtime_count(&app.java_runtimes),
        1,
        "the server's own build is counted once; the unused cache is not a server runtime"
    );

    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(
        harness.query_by_label("2 runtimes").is_none(),
        "a stale java_list entry must not be counted"
    );
    assert!(
        harness.query_by_label("3 runtimes").is_none(),
        "a shared cache must not make one server look like three runtimes"
    );
    harness.get_by_label("1 runtime").click();
    harness.run_steps(2);

    assert!(
        harness
            .query_by_label("Used by Runtime panel server")
            .is_some(),
        "the panel must name the server that owns the runtime"
    );
    assert!(
        harness.query_by_label("Not used by a server").is_some(),
        "the unused shared cache must be named as unused"
    );
    harness.get_by_label("Delete...").click();
    harness.run_steps(2);
    harness.get_by_label("Delete cache").click();
    harness.run_steps(2);

    assert!(!cache.exists(), "the unused shared cache must be deleted");
    assert!(root.exists(), "the server's own runtime must survive");
    assert!(
        harness
            .state()
            .toasts
            .iter()
            .any(|toast| toast.text.contains("Removed the shared Java 25 cache")),
        "the delete must be reported"
    );
    assert!(harness.query_by_label("1 runtime").is_some());
    assert!(harness.query_by_label("2 runtimes").is_none());
}

#[test]
fn refused_joins_follow_the_runtime_that_owns_the_folder() {
    let _guard = serial();
    let _scratch = scratch();

    // Two configs point at one folder; only the first config has the process.
    let dir = server_dir("refused-duplicate");
    let sent = Arc::new(Mutex::new(Vec::new()));
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![
            server_config("refused-duplicate-a", "Whitelist A", &dir),
            server_config("refused-duplicate-b", "Whitelist B", &dir),
        ],
    );
    let shared = app.runtime("refused-duplicate-a").shared.clone();
    {
        let runtime = app.runtime("refused-duplicate-a");
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
    }
    shared.ingest(REFUSED_JOIN_LINE);
    app.selected = Some("refused-duplicate-b".to_string());
    app.tab = Tab::Players;

    let mut harness = harness(app);
    harness.run_steps(2);

    assert!(
        harness.query_by_label("Refused joins").is_some(),
        "the duplicate config must show the live runtime's refused joins"
    );
    harness.get_by_label("OP").click();
    harness.run_steps(2);
    assert_eq!(
        String::from_utf8(
            sent.lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone()
        )
        .unwrap(),
        "op Alex\n",
        "the OP action must reach the runtime that owns the folder"
    );
}

#[test]
fn a_refused_player_who_joins_is_not_shown_as_still_refused() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "refused-online";
    let dir = server_dir(id);
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Refused Online", &dir)]);
    let shared = app.runtime(id).shared.clone();
    {
        let runtime = app.runtime(id);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(Arc::new(Mutex::new(Vec::new())))));
    }
    shared.ingest(REFUSED_JOIN_LINE);
    app.tab = Tab::Players;

    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(harness.query_by_label("Refused joins").is_some());

    // The player is let in another way (for example an OP), so the refused
    // row must not keep claiming they are not on the server.
    let shared = harness.state_mut().runtime(id).shared.clone();
    shared.ingest("[12:00:05] [Server thread/INFO]: Alex joined the game");
    harness.run_steps(2);
    assert!(harness.query_by_label("Refused joins").is_none());
    assert!(harness.query_by_label("Alex").is_some());
    assert_eq!(
        harness
            .state()
            .runtimes
            .get(id)
            .unwrap()
            .cache
            .refused
            .len(),
        1,
        "the attempt is kept for when the player leaves"
    );

    shared.ingest("[12:00:10] [Server thread/INFO]: Alex left the game");
    harness.run_steps(2);
    assert!(
        harness.query_by_label("Refused joins").is_some(),
        "once offline again the refused attempt is visible"
    );
}

#[test]
fn a_refused_target_selector_cannot_be_opped_from_the_players_tab() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "refused-selector";
    let dir = server_dir(id);
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Refused Selector", &dir)]);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let shared = app.runtime(id).shared.clone();
    {
        let runtime = app.runtime(id);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(sent.clone())));
    }
    shared.ingest(&REFUSED_JOIN_LINE.replace("Alex", "@a"));
    app.tab = Tab::Players;

    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(harness.query_by_label("Refused joins").is_some());
    assert!(harness.query_by_label("@a").is_some());
    harness.get_by_label("OP").click();
    harness.run_steps(2);
    assert!(
        sent.lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty(),
        "a selector must never reach the console as one clicked player"
    );
}

#[test]
fn a_rejected_whitelist_add_keeps_the_row_with_the_server_error() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "refused-error";
    let dir = server_dir(id);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Refused Error", &dir)]);
    let shared = app.runtime(id).shared.clone();
    {
        let runtime = app.runtime(id);
        let mut inner = runtime.shared.lock();
        inner.status = Status::Running;
        inner.stdin = Some(Box::new(RecordingStdin(sent)));
    }
    shared.ingest(REFUSED_JOIN_LINE);
    app.tab = Tab::Players;

    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label("Add to whitelist").click();
    harness.run_steps(2);

    let shared = harness.state_mut().runtime(id).shared.clone();
    shared.ingest("[12:00:10] [Server thread/INFO]: That player does not exist");
    harness.run_steps(2);

    let cache = &harness.state().runtimes.get(id).unwrap().cache;
    assert_eq!(cache.refused.len(), 1, "a failed add must keep the row");
    assert_eq!(
        cache.refused[0].error.as_deref(),
        Some("That player does not exist")
    );
    assert!(cache.whitelisted.is_empty());
    assert!(harness.query_by_label("Refused joins").is_some());
    assert!(
        harness
            .query_by_label("That player does not exist")
            .is_some(),
        "the server's own error must be visible on the row"
    );
}

#[test]
fn scrollbars_match_the_shared_square_style() {
    let _guard = serial();
    let _scratch = scratch();

    const MIN: (f32, f32) = (1020.0, 640.0);
    let dir = PathBuf::from(r"C:\Crafthost-tests\crafthost-ui-scrollbars");
    let _stable = Scratch(dir.clone());
    prepare_server_dir(&dir);

    let releases: Vec<String> = (0..36).map(|i| format!("1.21.{}", 36 - i)).collect();
    let version_list: Vec<VersionEntry> = releases
        .iter()
        .map(|id| VersionEntry {
            id: id.clone(),
            kind: "release".to_string(),
            url: String::new(),
        })
        .collect();

    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("scrollbars", "Scrollbar Server", &dir)],
    );
    app.releases = releases.clone();
    app.version_list = version_list;
    let mut version_harness = harness_sized(app, egui::vec2(MIN.0, MIN.1));
    version_harness.get_by_label("+ New server").click();
    version_harness.run_steps(2);
    let combo = combo_bounds(&version_harness, "Minecraft version");
    version_harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Minecraft version")
        .click();
    version_harness.run_steps(2);

    let image = snapshot_sized(
        &mut version_harness,
        "38-version-list-scrollbar",
        MIN.0 as u32,
        MIN.1 as u32,
    );
    let bar = assert_scroll_handle_style(&image, "version list", Some((combo.0, combo.2)));
    assert_scroll_handle_style(&image, "new-server form", Some((820.0, 900.0)));

    // Hover and drag the handle: both states are amber inside this bar, not a
    // light grey bar elsewhere in the frame.
    let at = egui::pos2((bar.0 + bar.2) / 2.0, (bar.1 + bar.3) / 2.0);
    version_harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(at));
    version_harness.run_steps(2);
    let hovered = snapshot_sized(
        &mut version_harness,
        "38b-version-list-scrollbar-hover",
        MIN.0 as u32,
        MIN.1 as u32,
    );
    assert!(
        colour_count_in_rect(&hovered, theme::scroll_handle_hover(), bar) >= 20,
        "the version-list handle must turn amber on hover"
    );
    version_harness
        .input_mut()
        .events
        .push(egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        });
    version_harness.run_steps(1);
    let moved = at + egui::vec2(0.0, 8.0);
    version_harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(moved));
    version_harness.run_steps(1);
    let dragged = render(&mut version_harness);
    assert!(
        colour_count_in_rect(
            &dragged,
            theme::scroll_handle_hover(),
            (bar.0, bar.1 - 8.0, bar.2, bar.3 + 16.0)
        ) >= 20,
        "the version-list handle must stay amber while dragged"
    );
    version_harness
        .input_mut()
        .events
        .push(egui::Event::PointerButton {
            pos: moved,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        });
    version_harness.run_steps(1);

    // The long settings page uses the same track and square six-pixel handle.
    let mut settings = harness_sized(
        make_app(
            &egui::Context::default(),
            vec![server_config("scrollbars", "Scrollbar Server", &dir)],
        ),
        egui::vec2(MIN.0, MIN.1),
    );
    settings.get_by_label("Settings").click();
    settings.run_steps(2);
    let image = snapshot_sized(
        &mut settings,
        "38a-settings-scrollbar",
        MIN.0 as u32,
        MIN.1 as u32,
    );
    let bar = assert_scroll_handle_style(&image, "settings", None);
    let at = egui::pos2((bar.0 + bar.2) / 2.0, (bar.1 + bar.3) / 2.0);
    settings
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(at));
    settings.run_steps(2);
    let hovered = snapshot_sized(
        &mut settings,
        "38c-settings-scrollbar-hover",
        MIN.0 as u32,
        MIN.1 as u32,
    );
    assert!(
        colour_count_in_rect(&hovered, theme::scroll_handle_hover(), bar) >= 20,
        "the settings handle must turn amber on hover"
    );
    settings
        .input_mut()
        .events
        .push(egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        });
    settings.run_steps(1);
    let moved = at + egui::vec2(0.0, 8.0);
    settings
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(moved));
    settings.run_steps(1);
    let dragged = render(&mut settings);
    assert!(
        colour_count_in_rect(
            &dragged,
            theme::scroll_handle_hover(),
            (bar.0, bar.1 - 8.0, bar.2, bar.3 + 16.0)
        ) >= 20,
        "the settings handle must stay amber while dragged"
    );
    settings
        .input_mut()
        .events
        .push(egui::Event::PointerButton {
            pos: moved,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        });
    settings.run_steps(1);
}

fn colour_count_in_rect(image: &image::RgbaImage, colour: egui::Color32, rect: Bounds) -> usize {
    let wanted = colour.to_array();
    let x0 = rect.0.floor().max(0.0) as u32;
    let y0 = rect.1.floor().max(0.0) as u32;
    let x1 = rect.2.ceil().min(image.width() as f32) as u32;
    let y1 = rect.3.ceil().min(image.height() as f32) as u32;
    let mut count = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            if image.get_pixel(x, y).0[..3] == wanted[..3] {
                count += 1;
            }
        }
    }
    count
}

/// Finds the square handle and checks its six-pixel width, square ends, dark
/// track and the absence of a white fallback. `x_range` narrows the search to
/// the popup that was just opened.
fn assert_scroll_handle_style(
    image: &image::RgbaImage,
    what: &str,
    x_range: Option<(f32, f32)>,
) -> Bounds {
    let handle = theme::scroll_handle().to_array();
    let track = theme::scroll_track().to_array();
    let mut runs = Vec::new();
    for x in 0..image.width() {
        let mut start = None;
        for y in 0..=image.height() {
            let is_handle = y < image.height() && image.get_pixel(x, y).0[..3] == handle[..3];
            match (start, is_handle) {
                (None, true) => start = Some(y),
                (Some(from), false) => {
                    if y - from >= 20 {
                        runs.push((x, from, y - 1));
                    }
                    start = None;
                }
                _ => {}
            }
        }
    }
    assert!(!runs.is_empty(), "{what}: no visible scroll handle");
    let (x, y0, y1) = runs
        .into_iter()
        .filter(|(x, _, _)| {
            x_range
                .map(|(left, right)| *x as f32 >= left && *x as f32 <= right + 24.0)
                .unwrap_or(true)
        })
        .max_by_key(|(_, from, to)| to - from)
        .unwrap_or_else(|| panic!("{what}: no scroll handle in the expected popup"));

    let mid = (y0 + y1) / 2;
    let mut left = x;
    while left > 0 && image.get_pixel(left - 1, mid).0[..3] == handle[..3] {
        left -= 1;
    }
    let mut right = x;
    while right + 1 < image.width() && image.get_pixel(right + 1, mid).0[..3] == handle[..3] {
        right += 1;
    }
    assert_eq!(
        right - left + 1,
        theme::SCROLL_WIDTH as u32,
        "{what}: handle width must be {} px",
        theme::SCROLL_WIDTH
    );
    for y in y0..=y1 {
        for x in left..=right {
            assert_eq!(
                image.get_pixel(x, y).0[..3],
                handle[..3],
                "{what}: rounded handle corner at ({x}, {y})"
            );
        }
    }

    // Track above or below the handle, in the same six-pixel column range.
    let track_y = if y1 + 1 < image.height() && image.get_pixel(x, y1 + 1).0[..3] == track[..3] {
        y1 + 1
    } else if y0 > 0 && image.get_pixel(x, y0 - 1).0[..3] == track[..3] {
        y0 - 1
    } else {
        panic!("{what}: no track around the handle");
    };
    assert!(
        (left..=right).all(|x| image.get_pixel(x, track_y).0[..3] == track[..3]),
        "{what}: track must be the panel colour, not a light background"
    );

    // The full bar column must contain only the dark track and the square
    // handle. This catches a white track, a white end cap, or any rounded
    // fallback above or below the handle.
    let is_bar_pixel = |x: u32, y: u32| {
        let p = image.get_pixel(x, y).0;
        p[..3] == track[..3] || p[..3] == handle[..3]
    };
    let mut bar_top = y0;
    while bar_top > 0 && is_bar_pixel(x, bar_top - 1) {
        bar_top -= 1;
    }
    let mut bar_bottom = y1;
    while bar_bottom + 1 < image.height() && is_bar_pixel(x, bar_bottom + 1) {
        bar_bottom += 1;
    }
    for y in bar_top..=bar_bottom {
        for x in left..=right {
            assert!(
                is_bar_pixel(x, y),
                "{what}: non-theme scrollbar pixel at ({x}, {y})"
            );
        }
    }

    (left as f32, y0 as f32, (right + 1) as f32, (y1 + 1) as f32)
}

#[test]
fn deleting_a_server_forgets_its_refused_joins() {
    let _guard = serial();
    let _scratch = scratch();

    let id = "refused-delete";
    let dir = server_dir(id);
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![server_config(id, "Refused Delete", &dir)]);
    let shared = app.runtime(id).shared.clone();
    shared.ingest(REFUSED_JOIN_LINE);
    assert_eq!(
        shared.lock().refused.len(),
        1,
        "the fixture must start with a refused join"
    );

    app.delete_server(id, true).expect("soft delete");
    assert!(
        !app.runtimes.contains_key(id),
        "deleting the server must drop its session-only refused joins"
    );
}

// ------------------------------------------------------- detached processes

fn saved_process(id: &str, dir: &Path, pid: u32, start_time: u64) -> ServerProcessState {
    let mut state = ServerProcessState::new(
        id,
        "Saved Server",
        dir,
        &dir.join("server.jar"),
        pid,
        start_time,
        25566,
        1024,
        3072,
    );
    state.log_path = dir.join("logs").join("latest.log");
    state.tunnel = Some("quiet-forest.joinmc.link".to_string());
    state
}

#[test]
fn startup_reattaches_to_a_live_saved_process_with_its_log_tail() {
    let _guard = serial();
    let _scratch = scratch();
    let id = "reattach-live";
    let dir = server_dir(id);
    fs::create_dir_all(dir.join("logs")).unwrap();
    {
        let mut file = fs::File::create(dir.join("logs/latest.log")).unwrap();
        writeln!(
            file,
            "[12:00:00] [Server thread/INFO]: Done (1.234s)! For help, type help"
        )
        .unwrap();
    }
    let pid = std::process::id();
    let start = process_state::process_start_time(pid).expect("test process creation time");
    let mut state = saved_process(id, &dir, pid, start);
    state.started_unix_ms = process_state::unix_ms().saturating_sub(120_000);
    process_state::write(&state).unwrap();

    let ctx = egui::Context::default();
    let app = make_app(&ctx, vec![server_config(id, "Saved Server", &dir)]);

    assert_eq!(app.status_of(id), Status::Running);
    let runtime = app
        .runtimes
        .get(id)
        .expect("the saved server was reattached");
    assert!(runtime.is_reattached());
    assert_eq!(runtime.pid(), Some(pid));
    assert!(!runtime.can_accept_commands());
    assert_eq!(app.server_ui[id].started_port, Some(25566));
    assert!(runtime.uptime_secs().unwrap_or(0) >= 119);
    let logs: Vec<&str> = runtime
        .cache
        .logs
        .iter()
        .map(|line| line.text.as_str())
        .collect();
    assert!(logs.iter().any(|line| line.contains("Reattached to")));
    assert!(logs.iter().any(|line| line.contains("Done (1.234s)")));
    assert!(logs
        .iter()
        .any(|line| line.contains("Last known public address: quiet-forest.joinmc.link")));
    assert!(
        process_state::load(id).unwrap().is_some(),
        "a live server keeps its state file"
    );

    process_state::discard(id);
}

#[test]
fn startup_reports_a_start_time_mismatch_as_stopped_unexpectedly() {
    let _guard = serial();
    let _scratch = scratch();
    let id = "reattach-pid-reuse";
    let dir = server_dir(id);
    fs::create_dir_all(dir.join("logs")).unwrap();
    {
        let mut file = fs::File::create(dir.join("logs/latest.log")).unwrap();
        writeln!(file, "[12:00:00] [Server thread/INFO]: the last crash line").unwrap();
    }
    let pid = std::process::id();
    let start = process_state::process_start_time(pid).expect("test process creation time");
    let state = saved_process(id, &dir, pid, start.wrapping_add(1));
    process_state::write(&state).unwrap();

    let ctx = egui::Context::default();
    let app = make_app(&ctx, vec![server_config(id, "Saved Server", &dir)]);

    assert_eq!(app.status_of(id), Status::StoppedUnexpectedly);
    let runtime = app.runtimes.get(id).expect("the dead server has a runtime");
    assert!(runtime.cache.crashed);
    assert!(
        runtime
            .cache
            .exit_note
            .as_deref()
            .is_some_and(|note| note.contains("different process")),
        "the reason must name the PID mismatch: {:?}",
        runtime.cache.exit_note
    );
    let logs: Vec<&str> = runtime
        .cache
        .logs
        .iter()
        .map(|line| line.text.as_str())
        .collect();
    assert!(logs.iter().any(|line| line.contains("the last crash line")));
    assert!(logs
        .iter()
        .any(|line| line.contains("stopped unexpectedly while Crafthost was closed")));
    assert!(
        process_state::load(id).unwrap().is_none(),
        "the report is shown once, then the stale state is removed"
    );
}

#[test]
fn a_crashed_console_explains_the_crash_and_what_to_do() {
    let _guard = serial();
    let _scratch = scratch();
    let id = "crash-card";
    let dir = server_dir(id);
    fs::create_dir_all(dir.join("logs")).unwrap();
    fs::write(
        dir.join("logs/latest.log"),
        "[12:00:00] [Server thread/ERROR]: java.lang.OutOfMemoryError: Java heap space\n",
    )
    .unwrap();
    let pid = std::process::id();
    let start = process_state::process_start_time(pid).expect("test process creation time");
    let state = saved_process(id, &dir, pid, start.wrapping_add(1));
    process_state::write(&state).unwrap();

    let mut harness = harness(make_app(
        &egui::Context::default(),
        vec![server_config(id, "Saved Server", &dir)],
    ));
    harness.run_steps(2);
    assert!(harness
        .query_by_label("The server ran out of memory.")
        .is_some());
    assert!(harness
        .query_by_label("What to do: Open Settings and raise Memory, close other apps, or remove some mods or plugins, then start the server again.")
        .is_some());
}

#[test]
fn the_motd_editor_warns_about_the_line_limit_and_saves_two_lines() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("motd-editor");
    let mut harness = harness(make_app(
        &egui::Context::default(),
        vec![server_config("motd-editor", "MOTD Editor", &dir)],
    ));
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    scroll_label_to(&mut harness, "MOTD", 300.0);

    // 60 visible characters plus a colour code: the code is free, the text is
    // one over the game's 59-character line.
    let long = format!("§6{}", "a".repeat(60));
    replace_text(&mut harness, "MOTD", &long);
    harness.run_steps(3);
    assert!(harness
        .query_by_label("Line 1 is 60 characters. Minecraft shows 59 characters per line.")
        .is_some());

    // A code button starts at the caret and leaves the warning alone.
    harness.get_by_label("§e").click();
    harness.run_steps(2);
    let draft = harness
        .state()
        .server_ui
        .get("motd-editor")
        .unwrap()
        .props
        .get_or("motd", "");
    assert!(
        draft.ends_with("§e"),
        "the code must land in the draft: {draft}"
    );

    scroll_label_to(&mut harness, "Save MOTD", 120.0);
    harness.get_by_label("Save MOTD").click();
    harness.run_steps(3);
    let saved = fs::read_to_string(dir.join("server.properties")).unwrap();
    assert_eq!(
        saved
            .lines()
            .filter(|line| line.starts_with("motd="))
            .count(),
        1,
        "the MOTD must stay one property line: {saved}"
    );
    assert!(saved.contains("motd=§6"), "{saved}");

    // The ready-made two-line example is saved with the file's \n escape.
    scroll_label_to(&mut harness, "Two lines", 500.0);
    harness.get_by_label("Two lines").click();
    harness.run_steps(2);
    scroll_label_to(&mut harness, "Save MOTD", 120.0);
    harness.get_by_label("Save MOTD").click();
    harness.run_steps(3);
    assert_eq!(
        Properties::load(&dir).get_or("motd", ""),
        "§eLine one\\n§bLine two"
    );
    let saved = fs::read_to_string(dir.join("server.properties")).unwrap();
    assert!(
        saved.contains("motd=§eLine one\\n§bLine two"),
        "the second line must be escaped, not a raw newline: {saved}"
    );
    scroll_label_to(&mut harness, "Server list", 270.0);
    snapshot(&mut harness, "43-settings-motd-editor");
}

#[test]
fn server_header_never_draws_the_raw_server_icon_as_banner() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("header-icon");
    let mut icon = image::RgbaImage::new(64, 64);
    for (_, _, pixel) in icon.enumerate_pixels_mut() {
        *pixel = image::Rgba([255, 0, 255, 255]);
    }
    image::DynamicImage::ImageRgba8(icon)
        .save_with_format(dir.join("server-icon.png"), image::ImageFormat::Png)
        .unwrap();
    let mut harness = harness(make_app(
        &egui::Context::default(),
        vec![server_config("header-icon", "Header Icon", &dir)],
    ));
    harness.run_steps(2);
    let image = render(&mut harness);
    let magenta = image
        .pixels()
        .filter(|pixel| pixel.0[0] > 200 && pixel.0[1] < 60 && pixel.0[2] > 200)
        .count();
    assert_eq!(
        magenta, 0,
        "a server-icon.png must not be enlarged into the header banner"
    );
}

#[test]
fn the_server_icon_card_previews_saves_and_removes_it() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("server-icon");
    let mut icon = image::RgbaImage::new(64, 64);
    for (_, _, pixel) in icon.enumerate_pixels_mut() {
        *pixel = image::Rgba([217, 164, 65, 255]);
    }
    image::DynamicImage::ImageRgba8(icon)
        .save_with_format(dir.join("server-icon.png"), image::ImageFormat::Png)
        .unwrap();

    let mut harness = harness(make_app(
        &egui::Context::default(),
        vec![server_config("server-icon", "Icon Server", &dir)],
    ));
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    scroll_label_to(&mut harness, "Server list", 270.0);
    assert!(
        harness.query_by_label("Current icon").is_some(),
        "an existing server-icon.png must be shown"
    );
    snapshot(&mut harness, "44-settings-server-icon");

    harness.get_by_label("Remove icon").click();
    harness.run_steps(3);
    assert!(!dir.join("server-icon.png").exists());
    assert!(
        harness.query_by_label("No server icon yet").is_some(),
        "removal must update the card, not leave a stale preview"
    );

    // Seed the pending crop the file picker would create, then drive the real
    // Save icon button: the source is a wide red/green/blue image, the written
    // icon must be the green centre square.
    let source = dir.join("wide-source.png");
    let mut wide = image::RgbaImage::new(128, 64);
    for (x, _, pixel) in wide.enumerate_pixels_mut() {
        *pixel = if x < 32 {
            image::Rgba([255, 0, 0, 255])
        } else if x < 96 {
            image::Rgba([0, 255, 0, 255])
        } else {
            image::Rgba([0, 0, 255, 255])
        };
    }
    image::DynamicImage::ImageRgba8(wide)
        .save_with_format(&source, image::ImageFormat::Png)
        .unwrap();
    let prepared = server_icon::prepare(&source).unwrap();
    let texture = harness.ctx.load_texture(
        "test-server-icon-draft",
        egui::ColorImage::from_rgba_unmultiplied([64, 64], &prepared.rgba),
        egui::TextureOptions::NEAREST,
    );
    harness.state_mut().icon_draft = Some(ServerIconDraft {
        server_id: "server-icon".to_string(),
        png: prepared.png,
        texture,
    });
    harness.run_steps(2);
    assert!(
        harness.query_by_label("New icon - not saved yet").is_some(),
        "a pending crop must be called out before it is written"
    );
    harness.get_by_label("Save icon").click();
    harness.run_steps(3);
    let written = image::load_from_memory(&fs::read(dir.join("server-icon.png")).unwrap())
        .unwrap()
        .to_rgba8();
    assert_eq!(written.dimensions(), (64, 64));
    assert_eq!(written.get_pixel(0, 0).0, [0, 255, 0, 255]);
    assert!(harness.query_by_label("Current icon").is_some());
    assert!(harness.state().icon_draft.is_none());
}

#[test]
fn startup_reports_a_gone_pid_as_stopped_unexpectedly() {
    let _guard = serial();
    let _scratch = scratch();
    let id = "reattach-gone";
    let dir = server_dir(id);
    let state = saved_process(id, &dir, u32::MAX, 1);
    process_state::write(&state).unwrap();

    let ctx = egui::Context::default();
    let app = make_app(&ctx, vec![server_config(id, "Saved Server", &dir)]);

    assert_eq!(app.status_of(id), Status::StoppedUnexpectedly);
    let runtime = app.runtimes.get(id).expect("the dead server has a runtime");
    assert!(runtime
        .cache
        .exit_note
        .as_deref()
        .is_some_and(|note| note.contains("gone")));
    assert!(process_state::load(id).unwrap().is_none());
}

// ------------------------------------------------------- local accounts

fn app_with_identity(ctx: &egui::Context, servers: Vec<ServerConfig>) -> App {
    let mut app = make_app(ctx, servers);
    app.load_identity();
    app
}

#[test]
fn first_start_creates_local_owner_assigns_servers_and_persists_the_session() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("first-owner");
    let ctx = egui::Context::default();
    let mut app = app_with_identity(
        &ctx,
        vec![server_config("first-owner", "First Owner Server", &dir)],
    );
    let owner = app
        .current_user()
        .cloned()
        .expect("the first local owner is signed in");
    assert_eq!(owner.role, Role::Owner);
    assert!(!owner.has_password());
    assert_eq!(app.cfg.find("first-owner").unwrap().owner, owner.id);

    let data = crafthost::model::data_dir();
    let store = UserStore::load_from(&data)
        .unwrap()
        .expect("users.json was written");
    assert_eq!(store.users.len(), 1);
    assert_eq!(store.users[0].role, Role::Owner);
    assert!(store.users[0].password_hash.is_empty());
    assert_eq!(
        users::load_session(&data).as_deref(),
        Some(owner.id.as_str())
    );
    let entries = audit::read_all_in(&data);
    assert!(entries.iter().any(|entry| {
        entry.action == audit::action::OWNER_BOOTSTRAP && entry.target == owner.username
    }));

    assert!(
        app.sign_out().is_err(),
        "a passwordless owner must set a password before signing out"
    );
    app.change_own_password("first-owner-pass").unwrap();
    app.cfg.save();
    drop(app);

    let mut reloaded = App::with_config(&ctx, AppConfig::load());
    reloaded.load_identity();
    assert_eq!(
        reloaded.current_user().map(|user| user.id.as_str()),
        Some(owner.id.as_str()),
        "the local session survives a restart"
    );
    assert_eq!(reloaded.cfg.find("first-owner").unwrap().owner, owner.id);
    let store = UserStore::load_from(&data).unwrap().unwrap();
    let saved = store.find(&owner.id).unwrap();
    assert!(saved.password_hash.starts_with("$argon2id$"));
    assert!(!saved.password_hash.contains("first-owner-pass"));
}

#[test]
fn legacy_install_loads_once_into_the_central_panel_store() {
    let _guard = serial();
    let _scratch = scratch();
    let data = crafthost::model::data_dir();
    let mut store = UserStore::bootstrap_local();
    let owner = store.users[0].clone();
    let alice = store
        .add_user("alice", Role::User, "alice-pass-123")
        .unwrap();
    let local_dir = server_dir("legacy-local");
    let remote_dir = server_dir("legacy-remote");
    let mut local = server_config("legacy-local", "Legacy local", &local_dir);
    local.owner = owner.id.clone();
    let mut remote = server_config("legacy-remote", "Legacy remote", &remote_dir);
    remote.owner = owner.id.clone();
    remote.node_id = "node-1".to_string();
    let config = AppConfig {
        servers: vec![local, remote],
        shares: vec![
            users::ServerShare {
                server_id: "legacy-local".to_string(),
                user_id: alice.id.clone(),
                access: ShareLevel::View,
            },
            users::ServerShare {
                server_id: "legacy-remote".to_string(),
                user_id: alice.id.clone(),
                access: ShareLevel::Control,
            },
        ],
        idle_lock_minutes: 37,
        ..Default::default()
    };
    fs::write(
        data.join("config.json"),
        serde_json::to_string_pretty(&config).unwrap(),
    )
    .unwrap();
    fs::write(
        data.join("users.json"),
        serde_json::to_string_pretty(&store).unwrap(),
    )
    .unwrap();
    fs::write(
        data.join("session.json"),
        serde_json::json!({ "user_id": owner.id }).to_string(),
    )
    .unwrap();
    fs::write(
        data.join("cli_session.json"),
        serde_json::json!({ "user_id": alice.id }).to_string(),
    )
    .unwrap();
    let registry = crafthost::node::NodeRegistry {
        nodes: vec![crafthost::node::NodeRecord {
            id: "node-1".to_string(),
            name: "Remote node".to_string(),
            address: "https://node.example.test:38412".to_string(),
            certificate_fingerprint: "ab".repeat(32),
            agent_version: crafthost::version::VERSION.to_string(),
            protocol_version: 1,
            last_seen: 1,
            status: crafthost::node::NodeStatus::Online,
            token_hash: "cd".repeat(32),
            ..Default::default()
        }],
    };
    fs::write(
        data.join("nodes.json"),
        serde_json::to_string_pretty(&registry).unwrap(),
    )
    .unwrap();
    let entry = audit::AuditEntry::new(
        "Local",
        "system",
        audit::action::SERVER_CREATE,
        "Legacy",
        "imported",
    );
    fs::write(
        data.join("audit.jsonl"),
        format!("{}\n", serde_json::to_string(&entry).unwrap()),
    )
    .unwrap();

    // First start imports everything into the versioned central document and
    // removes the legacy side files only after the atomic swap.
    let loaded = AppConfig::load();
    assert_eq!(loaded.idle_lock_minutes, 37);
    assert_eq!(loaded.servers, config.servers);
    assert_eq!(loaded.shares, config.shares);
    let central: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(config_path()).unwrap()).unwrap();
    assert_eq!(
        central["schema_version"].as_u64(),
        Some(crafthost::panel::SCHEMA_VERSION as u64)
    );
    assert_eq!(central["users"].as_array().unwrap().len(), 2);
    assert_eq!(central["nodes"].as_array().unwrap().len(), 1);
    assert_eq!(central["shares"].as_array().unwrap().len(), 2);
    assert_eq!(central["audit"].as_array().unwrap().len(), 1);
    for name in [
        "users.json",
        "session.json",
        "cli_session.json",
        "nodes.json",
    ] {
        assert!(!data.join(name).exists(), "{name} must be migrated");
    }
    let audit_file = fs::read_to_string(data.join("audit.jsonl")).unwrap();
    assert!(
        audit_file.contains("Legacy"),
        "audit.jsonl keeps the full history after migration"
    );

    // A legacy file that appears later is not imported a second time.
    fs::write(
        data.join("users.json"),
        serde_json::to_string_pretty(&UserStore {
            users: vec![owner.clone()],
        })
        .unwrap(),
    )
    .unwrap();
    let stored = UserStore::load_from(&data).unwrap().unwrap();
    assert_eq!(stored.users.len(), 2);

    let ctx = egui::Context::default();
    let mut app = App::with_config(&ctx, loaded);
    app.load_identity();
    assert_eq!(
        app.current_user().map(|user| user.id.as_str()),
        Some(owner.id.as_str())
    );
    assert_eq!(
        users::load_session(&data).as_deref(),
        Some(owner.id.as_str())
    );
    assert_eq!(
        users::load_cli_session(&data).as_deref(),
        Some(alice.id.as_str())
    );
    assert_eq!(app.cfg.shares, config.shares);
    assert_eq!(
        app.nodes.find("node-1").map(|node| node.name.as_str()),
        Some("Remote node")
    );
    assert!(app
        .cfg
        .servers
        .iter()
        .all(|server| server.owner == owner.id));
}

#[test]
fn owner_and_admin_role_rules_are_enforced_and_audited() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = app_with_identity(&ctx, Vec::new());
    let owner_name = app.current_user().unwrap().username.clone();
    let owner_id = app.current_user_id();
    app.change_own_password("owner-pass-123").unwrap();
    app.create_user_account("admin", Role::Admin, "admin-pass-123")
        .unwrap();
    app.create_user_account("alice", Role::User, "alice-pass-123")
        .unwrap();
    app.create_user_account("other-admin", Role::Admin, "other-pass-123")
        .unwrap();
    assert!(app
        .create_user_account("shortpass", Role::User, "short")
        .is_err());
    let admin_id = app.users.find_by_name("admin").unwrap().id.clone();
    let alice_id = app.users.find_by_name("alice").unwrap().id.clone();
    let other_admin_id = app.users.find_by_name("other-admin").unwrap().id.clone();

    app.sign_out().unwrap();
    assert!(app.sign_in("admin", "wrong-pass-123").is_err());
    assert!(app.current_user().is_none());
    app.sign_in("admin", "admin-pass-123").unwrap();
    assert_eq!(app.current_user().unwrap().role, Role::Admin);

    // Admin can add normal users only, reset normal users and delete them.
    app.create_user_account("dave", Role::User, "dave-pass-123")
        .unwrap();
    let dave_id = app.users.find_by_name("dave").unwrap().id.clone();
    assert!(app
        .create_user_account("eve", Role::Admin, "eve-pass-123")
        .is_err());
    assert!(app
        .create_user_account("eve2", Role::Owner, "eve-pass-123")
        .is_err());
    assert!(app.reset_user_password(&alice_id, "alice-new-pass").is_ok());
    assert!(app
        .reset_user_password(&other_admin_id, "hacked-pass-1")
        .is_err());
    assert!(app.reset_user_password(&owner_id, "hacked-pass-1").is_err());
    assert!(app.change_user_role(&alice_id, Role::Admin).is_err());
    assert!(app.change_user_role(&admin_id, Role::User).is_err());
    assert!(app.delete_user_account(&other_admin_id).is_err());
    assert!(app.delete_user_account(&owner_id).is_err());
    app.delete_user_account(&dave_id).unwrap();

    // Only an owner changes roles or removes admins, and never their own role.
    app.sign_out().unwrap();
    app.sign_in(&owner_name, "owner-pass-123").unwrap();
    app.change_user_role(&alice_id, Role::Admin).unwrap();
    assert!(app.change_user_role(&owner_id, Role::User).is_err());
    app.delete_user_account(&other_admin_id).unwrap();

    let entries = audit::read_all_in(&crafthost::model::data_dir());
    assert!(entries.iter().any(|entry| {
        entry.action == audit::action::USER_CREATE
            && entry.actor == owner_name
            && entry.target == "admin"
    }));
    assert!(entries.iter().any(|entry| {
        entry.action == audit::action::USER_CREATE
            && entry.actor == "admin"
            && entry.target == "dave"
    }));
    assert!(entries.iter().any(|entry| {
        entry.action == audit::action::USER_DELETE
            && entry.actor == "admin"
            && entry.target == "dave"
    }));
    assert!(entries.iter().any(|entry| {
        entry.action == audit::action::USER_DELETE
            && entry.actor == owner_name
            && entry.target == "other-admin"
    }));
    assert!(entries.iter().any(|entry| {
        entry.action == audit::action::ROLE_CHANGE
            && entry.actor == owner_name
            && entry.target == "alice"
            && entry.detail.contains("Admin")
    }));
    assert!(entries.iter().any(|entry| {
        entry.action == audit::action::PASSWORD_SET
            && entry.actor == "admin"
            && entry.target == "alice"
    }));

    app.sign_out().unwrap();
    app.sign_in("alice", "alice-new-pass").unwrap();
    assert_eq!(app.current_user().unwrap().role, Role::Admin);
}

#[test]
fn sharing_grants_view_or_control_and_managers_alone_share_or_delete() {
    let _guard = serial();
    let _scratch = scratch();
    let main_dir = server_dir("share-main");
    let bob_dir = server_dir("share-bob");
    let alice_dir = server_dir("share-alice");
    let ctx = egui::Context::default();
    let mut app = app_with_identity(
        &ctx,
        vec![
            server_config("share-main", "Share Main", &main_dir),
            server_config("share-bob", "Share Bob", &bob_dir),
            server_config("share-alice", "Share Alice", &alice_dir),
        ],
    );
    app.change_own_password("owner-pass-123").unwrap();
    app.create_user_account("bob", Role::User, "bob-pass-123")
        .unwrap();
    app.create_user_account("alice", Role::User, "alice-pass-123")
        .unwrap();
    let bob_id = app.users.find_by_name("bob").unwrap().id.clone();
    let alice_id = app.users.find_by_name("alice").unwrap().id.clone();
    app.cfg.find_mut("share-bob").unwrap().owner = bob_id.clone();
    app.cfg.find_mut("share-alice").unwrap().owner = alice_id.clone();

    // The owner role controls every server, even servers owned by others.
    assert!(app.can_manage_server("share-bob"));
    assert!(app.can_manage_server("share-alice"));
    app.set_server_share("share-main", &bob_id, ShareLevel::View)
        .unwrap();
    app.set_server_share("share-main", &alice_id, ShareLevel::Control)
        .unwrap();
    let saved = AppConfig::load();
    assert_eq!(
        users::share_for(&saved.shares, "share-main", &bob_id)
            .unwrap()
            .access,
        ShareLevel::View
    );

    // View-only: can see the server, cannot change it, and blocked actions do
    // not create audit noise.
    app.sign_out().unwrap();
    app.sign_in("bob", "bob-pass-123").unwrap();
    assert!(app.can_view_server("share-main"));
    assert!(!app.can_control_server("share-main"));
    assert!(!app.can_manage_server("share-main"));
    assert!(!app.can_view_server("share-alice"));
    assert!(app.can_control_server("share-bob"));
    assert!(app.can_manage_server("share-bob"));
    app.open_server("share-alice");
    assert_ne!(app.selected.as_deref(), Some("share-alice"));
    assert!(app
        .set_server_share("share-main", &alice_id, ShareLevel::View)
        .is_err());
    assert!(app.delete_server("share-main", true).is_err());
    fs::write(main_dir.join("notes.txt"), "old").unwrap();
    let before_audit = audit::read_all_in(&crafthost::model::data_dir()).len();
    assert!(app
        .write_server_file("share-main", Path::new("notes.txt"), "old", "new")
        .is_err());
    assert_eq!(
        fs::read_to_string(main_dir.join("notes.txt")).unwrap(),
        "old"
    );
    let original_memory = app.cfg.find("share-main").unwrap().memory_max_mb;
    let mut unsaved = app.cfg.find("share-main").unwrap().clone();
    unsaved.memory_max_mb += 512;
    app.save_runtime_config("share-main", &unsaved);
    assert_eq!(
        app.cfg.find("share-main").unwrap().memory_max_mb,
        original_memory
    );
    app.stop_server("share-main");
    assert_eq!(
        audit::read_all_in(&crafthost::model::data_dir()).len(),
        before_audit,
        "a view-only attempt must not enter the audit log as a change"
    );

    // The server owner (Bob) shares his own server; Control still cannot share.
    app.set_server_share("share-bob", &alice_id, ShareLevel::View)
        .unwrap();
    app.sign_out().unwrap();
    app.sign_in("alice", "alice-pass-123").unwrap();
    assert!(app.can_view_server("share-main"));
    assert!(app.can_control_server("share-main"));
    assert!(!app.can_manage_server("share-main"));
    assert!(app.can_view_server("share-bob"));
    assert!(!app.can_control_server("share-bob"));
    assert!(app
        .set_server_share("share-main", &bob_id, ShareLevel::View)
        .is_err());
    assert!(app.delete_server("share-main", true).is_err());

    // Owner raises Bob to Control. Control can change files, config and
    // lifecycle, and every change is audited under Bob's name.
    let owner_name = app.users.first_owner().unwrap().username.clone();
    app.sign_out().unwrap();
    app.sign_in(&owner_name, "owner-pass-123").unwrap();
    app.set_server_share("share-main", &bob_id, ShareLevel::Control)
        .unwrap();
    app.sign_out().unwrap();
    app.sign_in("bob", "bob-pass-123").unwrap();
    assert!(app.can_control_server("share-main"));
    assert!(!app.can_manage_server("share-main"));
    app.write_server_file("share-main", Path::new("notes.txt"), "old", "new")
        .unwrap();
    assert_eq!(
        fs::read_to_string(main_dir.join("notes.txt")).unwrap(),
        "new"
    );
    let mut edited = app.cfg.find("share-main").unwrap().clone();
    edited.memory_max_mb = original_memory + 512;
    app.save_runtime_config("share-main", &edited);
    assert_eq!(
        app.cfg.find("share-main").unwrap().memory_max_mb,
        original_memory + 512
    );
    fs::write(main_dir.join("eula.txt"), "eula=false\n").unwrap();
    app.start_server("share-main");
    app.stop_server("share-main");
    app.kill_server("share-main");
    let entries = audit::read_all_in(&crafthost::model::data_dir());
    let by_bob = |action: &str| {
        entries.iter().any(|entry| {
            entry.action == action && entry.actor == "bob" && entry.target == "Share Main"
        })
    };
    assert!(by_bob(audit::action::FILE_EDIT));
    assert!(by_bob(audit::action::CONFIG_CHANGE));
    assert!(by_bob(audit::action::SERVER_START));
    assert!(by_bob(audit::action::SERVER_STOP));
    assert!(by_bob(audit::action::SERVER_KILL));
    assert!(entries.iter().any(|entry| {
        entry.action == audit::action::SHARE_CHANGE
            && entry.actor == owner_name
            && entry.target == "Share Main"
            && entry.detail.contains("Control")
    }));

    // The owner role can delete a server owned by someone else.
    app.sign_out().unwrap();
    app.sign_in(&owner_name, "owner-pass-123").unwrap();
    app.delete_server("share-bob", true).unwrap();
    assert!(app.cfg.find("share-bob").is_none());
    assert!(users::share_for(&app.cfg.shares, "share-bob", &alice_id).is_none());
    let entries = audit::read_all_in(&crafthost::model::data_dir());
    assert!(entries.iter().any(|entry| {
        entry.action == audit::action::SERVER_DELETE
            && entry.actor == owner_name
            && entry.target == "Share Bob"
    }));
}

#[test]
fn account_rename_follows_role_rules_and_is_audited() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = app_with_identity(&ctx, Vec::new());
    let owner_name = app.current_user().unwrap().username.clone();
    let owner_id = app.current_user_id();
    app.change_own_password("owner-pass-123").unwrap();
    app.create_user_account("admin", Role::Admin, "admin-pass-123")
        .unwrap();
    app.create_user_account("alice", Role::User, "alice-pass-123")
        .unwrap();
    app.create_user_account("other-admin", Role::Admin, "other-pass-123")
        .unwrap();
    let admin_id = app.users.find_by_name("admin").unwrap().id.clone();
    let alice_id = app.users.find_by_name("alice").unwrap().id.clone();
    let other_admin_id = app.users.find_by_name("other-admin").unwrap().id.clone();

    // The owner can rename itself and any other account.
    app.rename_user_account(&owner_id, "OwnerNew").unwrap();
    assert_eq!(app.current_user().unwrap().username, "OwnerNew");
    app.rename_user_account(&alice_id, "AliceNew").unwrap();
    assert_eq!(app.users.find(&alice_id).unwrap().username, "AliceNew");
    let before_noop = audit::read_all_in(&crafthost::model::data_dir()).len();
    app.rename_user_account(&alice_id, "AliceNew").unwrap();
    assert_eq!(
        audit::read_all_in(&crafthost::model::data_dir()).len(),
        before_noop,
        "renaming to the same name is a no-op"
    );
    assert!(app.rename_user_account(&alice_id, "ownErnew").is_err());
    assert!(app.rename_user_account(&alice_id, "Bad Name").is_err());

    // An admin renames normal users and itself, but not owners or other admins.
    app.sign_out().unwrap();
    app.sign_in("admin", "admin-pass-123").unwrap();
    app.rename_user_account(&alice_id, "AliceTwo").unwrap();
    assert!(app.rename_user_account(&owner_id, "Boss").is_err());
    assert!(app
        .rename_user_account(&other_admin_id, "OtherTwo")
        .is_err());
    app.rename_user_account(&admin_id, "AdminNew").unwrap();
    assert_eq!(app.current_user().unwrap().username, "AdminNew");

    // A normal user renames only itself; the new name signs in, the old does not.
    app.sign_out().unwrap();
    assert!(app.sign_in("AliceNew", "alice-pass-123").is_err());
    app.sign_in("AliceTwo", "alice-pass-123").unwrap();
    app.rename_user_account(&alice_id, "AliceThree").unwrap();
    assert!(app.rename_user_account(&owner_id, "Boss").is_err());
    assert!(app.rename_user_account(&admin_id, "AdminTwo").is_err());
    app.sign_out().unwrap();
    app.sign_in("AliceThree", "alice-pass-123").unwrap();

    let entries = audit::read_all_in(&crafthost::model::data_dir());
    assert!(entries.iter().any(|entry| {
        entry.action == audit::action::USER_RENAME
            && entry.actor == "OwnerNew"
            && entry.target == "OwnerNew"
            && entry.detail == format!("{owner_name} -> OwnerNew")
    }));
    assert!(entries.iter().any(|entry| {
        entry.action == audit::action::USER_RENAME
            && entry.actor == "OwnerNew"
            && entry.target == "AliceNew"
            && entry.detail == "alice -> AliceNew"
    }));
    assert!(entries.iter().any(|entry| {
        entry.action == audit::action::USER_RENAME
            && entry.actor == "admin"
            && entry.target == "AliceTwo"
            && entry.detail == "AliceNew -> AliceTwo"
    }));
    assert!(entries.iter().any(|entry| {
        entry.action == audit::action::USER_RENAME
            && entry.actor == "AdminNew"
            && entry.target == "AdminNew"
            && entry.detail == "admin -> AdminNew"
    }));
    assert!(entries.iter().any(|entry| {
        entry.action == audit::action::USER_RENAME
            && entry.actor == "AliceThree"
            && entry.target == "AliceThree"
            && entry.detail == "AliceTwo -> AliceThree"
    }));
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry.action == audit::action::USER_RENAME)
            .count(),
        5,
        "failed and no-op renames must not enter the audit log"
    );
}

#[test]
fn users_can_rename_themselves_and_owner_renames_other_accounts_in_the_window() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = app_with_identity(&ctx, Vec::new());
    let owner_name = app.current_user().unwrap().username.clone();
    app.change_own_password("owner-pass-123").unwrap();
    app.create_user_account("bob", Role::User, "bob-pass-123")
        .unwrap();
    let bob_id = app.users.find_by_name("bob").unwrap().id.clone();
    app.open_users();
    let mut harness = harness(app);
    harness.run_steps(2);

    harness
        .get_by_label(&format!("Rename {owner_name}"))
        .click();
    harness.run_steps(2);
    replace_text(
        &mut harness,
        &format!("New name for {owner_name}"),
        "OwnerNew",
    );
    harness.get_by_label("Save name").click();
    harness.run_steps(2);
    assert_eq!(harness.state().current_user().unwrap().username, "OwnerNew");
    harness.get_by_label("Signed in as OwnerNew (Owner)");
    harness.get_by_label(&format!("Renamed {owner_name} to OwnerNew."));
    assert!(harness
        .query_by_label(&format!("New name for {owner_name}"))
        .is_none());

    harness.get_by_label("Rename bob").click();
    harness.run_steps(2);
    replace_text(&mut harness, "New name for bob", "Robert");
    harness.get_by_label("Save name").click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().users.find(&bob_id).unwrap().username,
        "Robert"
    );
    harness.get_by_label("Renamed bob to Robert.");

    harness.get_by_label("Rename Robert").click();
    harness.run_steps(2);
    replace_text(&mut harness, "New name for Robert", "Bad Name");
    harness.get_by_label("Save name").click();
    harness.run_steps(2);
    harness.get_by_label("Use letters, numbers, dots, dashes or underscores in the user name.");
    harness.get_by_label("New name for Robert");
    replace_text(&mut harness, "New name for Robert", "ownernew");
    harness.get_by_label("Save name").click();
    harness.run_steps(2);
    harness.get_by_label("The user name ownernew is already in use.");
    harness.get_by_label("Cancel rename").click();
    harness.run_steps(2);
    assert!(harness.query_by_label("New name for Robert").is_none());
    assert_eq!(
        harness.state().users.find(&bob_id).unwrap().username,
        "Robert"
    );
}

#[test]
fn users_and_audit_windows_show_accounts_sharing_and_changes() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("users-window");
    let ctx = egui::Context::default();
    let mut app = app_with_identity(
        &ctx,
        vec![server_config("users-window", "Users Window Server", &dir)],
    );
    app.change_own_password("owner-pass-123").unwrap();
    app.create_user_account("bob", Role::User, "bob-pass-123")
        .unwrap();
    app.create_user_account("alice", Role::User, "alice-pass-123")
        .unwrap();
    let bob_id = app.users.find_by_name("bob").unwrap().id.clone();
    app.set_server_share("users-window", &bob_id, ShareLevel::View)
        .unwrap();
    app.open_users();
    let mut harness = harness(app);
    harness.run_steps(2);

    harness.get_by_label("Users & access");
    harness.get_by_label("Accounts");
    harness.get_by_label("Server sharing");
    harness.get_by_label("New user name");
    harness.get_by_label("New account password");
    harness.get_by_label("Your new password");
    assert!(harness.get_all_by_label("bob").count() >= 2);
    harness.get_by_label("Remove bob");
    snapshot(&mut harness, "47-users-access");
    harness.get_by_label("Change to Control").click();
    harness.run_steps(2);
    assert_eq!(harness.state().cfg.shares[0].access, ShareLevel::Control);
    harness.get_by_label("Sharing saved: Control.");

    harness.state_mut().users_ui.open = false;
    harness.state_mut().open_audit();
    harness.run_steps(2);
    harness.get_by_label("Audit log");
    harness.get_by_label("Who did what");
    snapshot(&mut harness, "48-audit-log");
    assert!(!harness.state().users_ui.audit_entries.is_empty());
    assert_eq!(
        harness.get_all_by_label("Share change").count(),
        2,
        "the first share and the change to Control both show"
    );
    assert!(harness.get_all_by_label("First owner").count() >= 1);
    assert!(harness.get_all_by_label("User create").count() >= 2);
    assert!(harness.get_all_by_label("Password set").count() >= 1);
}

#[test]
fn shared_view_account_gets_read_only_controls_and_control_account_can_start() {
    let _guard = serial();
    let _scratch = scratch();
    let shared_dir = server_dir("view-control");
    let hidden_dir = server_dir("view-hidden");
    let ctx = egui::Context::default();
    let mut app = app_with_identity(
        &ctx,
        vec![
            server_config("view-control", "Shared Server", &shared_dir),
            server_config("view-hidden", "Hidden Server", &hidden_dir),
        ],
    );
    app.change_own_password("owner-pass-123").unwrap();
    app.create_user_account("bob", Role::User, "bob-pass-123")
        .unwrap();
    app.create_user_account("alice", Role::User, "alice-pass-123")
        .unwrap();
    let bob_id = app.users.find_by_name("bob").unwrap().id.clone();
    let alice_id = app.users.find_by_name("alice").unwrap().id.clone();
    app.set_server_share("view-control", &bob_id, ShareLevel::View)
        .unwrap();
    app.set_server_share("view-control", &alice_id, ShareLevel::Control)
        .unwrap();
    app.sign_out().unwrap();
    app.sign_in("bob", "bob-pass-123").unwrap();

    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(harness.get_all_by_label("Shared Server").count() >= 1);
    assert!(
        harness.query_by_label("Hidden Server").is_none(),
        "a server with no share must not appear in the list"
    );
    assert_eq!(harness.get_all_by_label("Open console").count(), 1);
    harness.get_by_label("Open console").click();
    harness.run_steps(2);
    assert_eq!(harness.state().selected.as_deref(), Some("view-control"));
    assert!(harness.query_by_label("Start server").is_none());
    assert!(harness.get_all_by_label("View only").count() >= 1);
    harness.get_by_label("View only - commands are disabled");
    assert!(harness.get_by_label("Live console").is_disabled());
    assert!(harness.get_by_label("Send").is_disabled());

    harness.get_by_label("Files").click();
    harness.run_steps(2);
    assert!(harness.get_by_label("New folder").is_disabled());
    assert!(harness.get_by_label("Install file...").is_disabled());
    assert!(harness.get_by_label("Rename...").is_disabled());
    assert!(harness.get_by_label("Delete...").is_disabled());

    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    assert!(harness.get_by_label("Save runtime").is_disabled());
    assert!(harness.get_by_label("Save properties").is_disabled());
    assert!(harness
        .get_by_label("Delete or remove server...")
        .is_disabled());

    harness.get_by_label("Backups").click();
    harness.run_steps(2);
    assert!(harness.query_by_label("Create backup").is_none());
    assert!(harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Automatic backups")
        .is_disabled());

    // The same server changed to Control shows the normal live controls.
    harness.state_mut().sign_out().unwrap();
    harness
        .state_mut()
        .sign_in("alice", "alice-pass-123")
        .unwrap();
    harness.run_steps(2);
    harness.get_by_label("Open console").click();
    harness.run_steps(2);
    assert!(harness.query_by_label("Start server").is_some());
    assert!(harness.query_by_label("View only").is_none());
}

#[test]
fn server_ownership_transfer_is_owner_role_only_and_audited() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("transfer-owner");
    let ctx = egui::Context::default();
    let mut app = app_with_identity(
        &ctx,
        vec![server_config("transfer-owner", "Transfer Server", &dir)],
    );
    let owner_name = app.current_user().unwrap().username.clone();
    app.change_own_password("owner-pass-123").unwrap();
    app.create_user_account("alice", Role::User, "alice-pass-123")
        .unwrap();
    app.create_user_account("bob", Role::User, "bob-pass-123")
        .unwrap();
    let alice_id = app.users.find_by_name("alice").unwrap().id.clone();
    let bob_id = app.users.find_by_name("bob").unwrap().id.clone();
    app.set_server_share("transfer-owner", &alice_id, ShareLevel::View)
        .unwrap();
    app.set_server_share("transfer-owner", &bob_id, ShareLevel::Control)
        .unwrap();

    app.sign_out().unwrap();
    app.sign_in("bob", "bob-pass-123").unwrap();
    let error = app
        .transfer_server_ownership("transfer-owner", &alice_id)
        .unwrap_err();
    assert!(error.contains("owner-role"), "{error}");
    assert_ne!(app.cfg.find("transfer-owner").unwrap().owner, alice_id);
    assert!(
        !app.users_ui
            .audit_entries
            .iter()
            .any(|entry| entry.action == audit::action::OWNER_TRANSFER),
        "a refused transfer is not logged as a change"
    );

    app.sign_out().unwrap();
    app.sign_in(&owner_name, "owner-pass-123").unwrap();
    app.transfer_server_ownership("transfer-owner", &alice_id)
        .unwrap();
    assert_eq!(
        app.cfg.find("transfer-owner").unwrap().owner,
        alice_id,
        "the new owner is saved on the server"
    );
    assert!(
        users::share_for(&app.cfg.shares, "transfer-owner", &alice_id).is_none(),
        "the new owner's old share is dropped"
    );
    assert!(
        users::share_for(&app.cfg.shares, "transfer-owner", &bob_id).is_some(),
        "other shares stay in place"
    );
    let entry = app
        .users_ui
        .audit_entries
        .iter()
        .find(|entry| entry.action == audit::action::OWNER_TRANSFER)
        .expect("ownership transfer is audited");
    assert_eq!(entry.target, "Transfer Server");
    assert!(entry.detail.contains(&owner_name), "{}", entry.detail);
    assert!(entry.detail.contains("alice"), "{}", entry.detail);
    let persisted = audit::read_all_in(&crafthost::model::data_dir());
    assert!(persisted
        .iter()
        .any(|entry| entry.action == audit::action::OWNER_TRANSFER));

    let error = app
        .transfer_server_ownership("transfer-owner", &alice_id)
        .unwrap_err();
    assert!(error.contains("already owns"), "{error}");

    app.users_ui.open = true;
    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label("Transfer ownership");
    harness.get_by_label("Transfer ownership...");
}

#[test]
fn idle_session_lock_waits_for_timeout_activity_and_password() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = app_with_identity(&ctx, Vec::new());
    app.change_own_password("owner-pass-123").unwrap();
    assert_eq!(app.cfg.idle_lock_minutes, 0, "off by default");
    app.now = 100.0;
    app.note_activity();
    app.now = 10_000.0;
    app.check_idle_lock();
    assert!(!app.session_locked, "off means no lock");

    app.cfg.idle_lock_minutes = 1;
    app.now = 100.0;
    app.note_activity();
    app.now = 159.0;
    app.check_idle_lock();
    assert!(!app.session_locked, "one second short of one minute");
    app.note_activity();
    app.now = 218.0;
    app.check_idle_lock();
    assert!(!app.session_locked, "activity resets the idle timer");
    app.now = 219.0;
    app.check_idle_lock();
    assert!(app.session_locked, "the timeout locks the session");
    assert!(app
        .users_ui
        .audit_entries
        .iter()
        .any(|entry| entry.action == audit::action::SESSION_LOCK));

    assert!(app.unlock_session("wrong-password").is_err());
    assert!(app.session_locked, "a wrong password keeps it locked");
    assert!(app.users_ui.lock_error.is_some());
    app.unlock_session("owner-pass-123").unwrap();
    assert!(!app.session_locked);
    assert!(app.users_ui.lock_error.is_none());
    assert!(app
        .users_ui
        .audit_entries
        .iter()
        .any(|entry| entry.action == audit::action::SESSION_UNLOCK));

    let owner_id = app.current_user_id();
    app.users
        .users
        .iter_mut()
        .find(|user| user.id == owner_id)
        .unwrap()
        .password_hash
        .clear();
    app.cfg.idle_lock_minutes = 1;
    app.now = 100.0;
    app.note_activity();
    app.now = 10_000.0;
    app.check_idle_lock();
    assert!(
        !app.session_locked,
        "an account without a password cannot be asked for one"
    );
}

#[test]
fn locked_session_hides_server_ui_and_unlocks_with_password() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("locked-session");
    let ctx = egui::Context::default();
    let mut app = app_with_identity(
        &ctx,
        vec![server_config("locked-session", "Locked Server", &dir)],
    );
    app.change_own_password("owner-pass-123").unwrap();
    app.lock_session();
    assert!(app.session_locked);

    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label("Crafthost is locked");
    harness.get_by_label("Unlock");
    harness.get_by_label("Sign out");
    assert!(
        harness.query_by_label("Dashboard").is_none(),
        "server tabs are hidden behind the lock window"
    );
    assert!(harness.query_by_label("Locked Server").is_none());

    harness.get_by_label("Password").click();
    harness.get_by_label("Password").type_text("owner-pass-123");
    harness.get_by_label("Unlock").click();
    harness.run_steps(2);
    assert!(!harness.state().session_locked);
    assert!(harness.query_by_label("Crafthost is locked").is_none());
    harness.get_by_label("Dashboard");
}

#[test]
fn audit_log_filters_by_user_action_and_time_range() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = app_with_identity(&ctx, Vec::new());
    app.log_audit_as(
        "alice",
        "alice-id",
        audit::action::FILE_EDIT,
        "Alpha",
        "Alice file edit",
    );
    app.log_audit_as(
        "bob",
        "bob-id",
        audit::action::SERVER_START,
        "Alpha",
        "Bob server start",
    );
    app.log_audit_as(
        "alice",
        "alice-id",
        audit::action::SERVER_STOP,
        "Alpha",
        "Alice old stop",
    );
    app.open_audit();
    let old_at = audit::unix_now() - 2 * 60 * 60;
    if let Some(entry) = app
        .users_ui
        .audit_entries
        .iter_mut()
        .find(|entry| entry.detail == "Alice old stop")
    {
        entry.at = old_at;
    }
    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_role_and_label(egui::accesskit::Role::ComboBox, "User");
    harness.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Action");
    harness.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Time");
    assert!(harness.query_by_label("Alice file edit").is_some());
    assert!(harness.query_by_label("Bob server start").is_some());

    harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "User")
        .click();
    harness.run_steps(2);
    harness.get_all_by_label("alice").next().unwrap().click();
    harness.run_steps(2);
    assert_eq!(harness.state().users_ui.audit_user, "alice");
    assert!(harness.query_by_label("Alice file edit").is_some());
    assert!(harness.query_by_label("Alice old stop").is_some());
    assert!(harness.query_by_label("Bob server start").is_none());

    harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Action")
        .click();
    harness.run_steps(2);
    harness
        .get_all_by_label(audit::action_label(audit::action::FILE_EDIT))
        .next()
        .unwrap()
        .click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().users_ui.audit_action,
        audit::action::FILE_EDIT
    );
    assert!(harness.query_by_label("Alice file edit").is_some());
    assert!(harness.query_by_label("Alice old stop").is_none());

    harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "Time")
        .click();
    harness.run_steps(2);
    harness.get_by_label("Last hour").click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().users_ui.audit_range,
        audit::TimeRange::LastHour
    );
    assert!(harness.query_by_label("Alice file edit").is_some());

    // With action File edit and time Last hour, bob has no matching entry.
    harness
        .get_by_role_and_label(egui::accesskit::Role::ComboBox, "User")
        .click();
    harness.run_steps(2);
    harness.get_all_by_label("bob").next().unwrap().click();
    harness.run_steps(2);
    harness.get_by_label("No entries match these filters.");
    harness.get_by_label("Clear filters").click();
    harness.run_steps(2);
    assert!(harness.state().users_ui.audit_user.is_empty());
    assert!(harness.state().users_ui.audit_action.is_empty());
    assert_eq!(harness.state().users_ui.audit_range, audit::TimeRange::All);
    assert!(harness.query_by_label("Bob server start").is_some());
    assert!(harness.query_by_label("Alice old stop").is_some());

    // The time filter hides entries older than one hour.
    harness.state_mut().users_ui.audit_range = audit::TimeRange::LastHour;
    harness.run_steps(2);
    assert!(harness.query_by_label("Alice file edit").is_some());
    assert!(
        harness.query_by_label("Alice old stop").is_none(),
        "the time filter hides entries older than one hour"
    );

    // Export uses the currently filtered entries, not the whole loaded log.
    harness.state_mut().users_ui.audit_user = "alice".to_string();
    harness.state_mut().users_ui.audit_action = audit::action::FILE_EDIT.to_string();
    harness.state_mut().users_ui.audit_range = audit::TimeRange::LastHour;
    harness.state_mut().export_audit(false);
    let dir = crafthost::model::data_dir();
    let exported = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("audit-export-") && name.ends_with(".csv"))
        })
        .expect("desktop audit export file");
    let text = fs::read_to_string(&exported).unwrap();
    assert!(text.contains("Alice file edit"), "{text}");
    assert!(!text.contains("Bob server start"), "{text}");
    assert!(!text.contains("Alice old stop"), "{text}");
}

#[test]
fn desktop_node_identity_and_loopback_connection_are_stable() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();
    startup_config(crafthost::version::VERSION).save();

    let app = App::new_without_heartbeat(&ctx);
    let data = crafthost::model::data_dir();
    let identity = crafthost::node::ensure_identity(&data).expect("node identity");
    assert_eq!(identity.name, "Local node");
    assert_eq!(app.node_identity, identity);
    assert_eq!(app.node.identity(), identity);
    assert!(app.firewall_prompt.is_none());
    let token_path = data.join("node_token");
    assert!(token_path.is_file(), "desktop start creates the node token");
    let token = fs::read_to_string(&token_path).expect("read node token");
    assert!(!token.trim().is_empty());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&token_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert_eq!(
        app.node.stop("not-a-server"),
        crafthost::runtime::StopOutcome::NotRunning
    );

    let second = App::new_without_heartbeat(&ctx);
    assert_eq!(second.node_identity, identity);
    assert_eq!(second.node.identity(), identity);
    assert_eq!(
        fs::read_to_string(&token_path).unwrap(),
        token,
        "the node token must stay stable across restarts"
    );

    let mut app = app;
    app.update.auto_check_pending = false;
    app.java_auto_download = false;
    app.versions_attempted = true;
    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label("Local node");
}

/// In-memory node transport for role and Nodes-screen tests. It never opens a
/// socket or touches TLS; it answers enrollment and status like a node would.
#[derive(Default)]
struct FakeNodeTransport {
    enroll_calls: Mutex<Vec<String>>,
    rpc_calls: Mutex<Vec<String>>,
    fail_rpc: AtomicBool,
}

impl crafthost::node::NodeTransport for FakeNodeTransport {
    fn enroll(
        &self,
        target: &crafthost::node::NodeTarget,
        request: &crafthost::node::EnrollmentRequest,
    ) -> Result<crafthost::node::EnrollmentResponse, String> {
        self.enroll_calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(target.address.clone());
        Ok(crafthost::node::EnrollmentResponse {
            protocol_version: crafthost::node::PROTOCOL_VERSION,
            ok: true,
            node: Some(crafthost::node::EnrolledNode {
                id: "remote-node-1".to_string(),
                name: request.node_name.clone(),
                agent_version: crafthost::version::VERSION.to_string(),
                certificate_fingerprint: target.certificate_fingerprint.clone(),
            }),
            error: None,
        })
    }

    fn call(
        &self,
        _target: &crafthost::node::NodeTarget,
        _node_token_hash: &str,
        _panel_token: &str,
        request: &crafthost::node::WireRequest,
    ) -> Result<crafthost::node::WireResponse, String> {
        self.rpc_calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(format!("{:?}", request.operation));
        if self.fail_rpc.load(Ordering::SeqCst) {
            return Err("remote node did not answer".to_string());
        }
        let reply = match request.operation {
            crafthost::node::WireOperation::Health => {
                crafthost::node::NodeReply::Health(crafthost::node::NodeHealthInfo {
                    agent_version: crafthost::version::VERSION.to_string(),
                    protocol_version: crafthost::node::PROTOCOL_VERSION,
                })
            }
            _ => crafthost::node::NodeReply::Status(Status::Stopped),
        };
        Ok(crafthost::node::WireResponse::ok(reply))
    }
}

#[test]
fn nodes_roles_protect_management_and_local_node_and_gate_remote_actions() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![]);
    app.identity_persisted = false;
    let transport = Arc::new(FakeNodeTransport::default());
    app.node_transport = transport.clone();

    let owner = app
        .users
        .first_owner()
        .cloned()
        .expect("a local owner exists");
    let admin = crafthost::users::UserAccount {
        id: "u-admin".to_string(),
        username: "Admin".to_string(),
        role: Role::Admin,
        password_hash: String::new(),
        created_at: 1,
        disabled: false,
        totp_secret: String::new(),
        must_change_password: false,
        recovery_code_hashes: Vec::new(),
    };
    let user = crafthost::users::UserAccount {
        id: "u-user".to_string(),
        username: "Player".to_string(),
        role: Role::User,
        password_hash: String::new(),
        created_at: 2,
        disabled: false,
        totp_secret: String::new(),
        must_change_password: false,
        recovery_code_hashes: Vec::new(),
    };
    app.users.users = vec![owner.clone(), admin.clone(), user.clone()];
    app.session = Some(user.id.clone());
    let remote_id = "seeded-node";
    app.nodes.nodes.push(crafthost::node::NodeRecord {
        id: remote_id.to_string(),
        name: "Build box".to_string(),
        address: "https://node.example.test:38412".to_string(),
        certificate_fingerprint: "ab".repeat(32),
        agent_version: "0.3.7".to_string(),
        protocol_version: crafthost::node::PROTOCOL_VERSION,
        last_seen: 0,
        status: crafthost::node::NodeStatus::Offline,
        token_hash: crafthost::node::token::hash_token(&"11".repeat(32)),
        ..Default::default()
    });

    let fingerprint = "ab".repeat(32);
    let join = "cd".repeat(32);
    let denied = "Only an owner or admin can manage nodes.";
    for error in [
        app.create_join_token().unwrap_err(),
        app.add_node(
            "Build box",
            "https://node.example.test:38412",
            &fingerprint,
            &join,
        )
        .unwrap_err(),
        app.test_node(remote_id).unwrap_err(),
        app.disable_node(remote_id).unwrap_err(),
        app.remove_node(remote_id).unwrap_err(),
    ] {
        assert!(error.contains(denied), "{error}");
    }
    assert_eq!(app.nodes.nodes.len(), 1);
    assert!(transport.rpc_calls.lock().unwrap().is_empty());
    assert!(transport.enroll_calls.lock().unwrap().is_empty());

    // Admins can create tokens, add, test and disable remote nodes.
    app.session = Some(admin.id.clone());
    let issued = app.create_join_token().expect("admin creates a join token");
    assert_eq!(issued.token.len(), 64);
    assert!(
        app.join_tokens
            .tokens
            .iter()
            .all(|record| record.token_hash != issued.token),
        "panel storage must keep only the join token hash"
    );
    let added = app
        .add_node(
            "New node",
            "https://node.example.test:38412",
            &fingerprint,
            &issued.token,
        )
        .expect("admin adds a node");
    assert_eq!(
        added.token_hash,
        crafthost::node::token::hash_token(&issued.token)
    );
    assert_eq!(
        app.join_tokens
            .check(&issued.token, crafthost::schedule::unix_now())
            .unwrap_err(),
        "the join token was already used"
    );
    assert_eq!(transport.enroll_calls.lock().unwrap().len(), 1);
    app.test_node(&added.id).expect("admin tests a node");
    assert_eq!(
        app.nodes.find(&added.id).unwrap().status,
        crafthost::node::NodeStatus::Online
    );
    assert_eq!(transport.rpc_calls.lock().unwrap().len(), 1);
    app.disable_node(&added.id).expect("admin disables a node");
    assert!(app.nodes.find(&added.id).unwrap().is_disabled());
    assert!(app.test_node(&added.id).is_err());
    assert_eq!(transport.rpc_calls.lock().unwrap().len(), 1);

    // Local node cannot be disabled or removed, even by owner or admin.
    let identity_id = app.node_identity.id.clone();
    for id in ["local".to_string(), identity_id] {
        assert!(app.disable_node(&id).unwrap_err().contains("local node"));
        assert!(app.remove_node(&id).unwrap_err().contains("local node"));
    }

    // Owners can remove remote nodes. The local record stays.
    app.session = Some(owner.id.clone());
    app.remove_node(&added.id).expect("owner removes a node");
    assert!(app.nodes.find(&added.id).is_none());
    assert!(app.remove_node("local").is_err());
    assert_eq!(app.node_identity.id, "local");
}

#[test]
fn nodes_screen_shows_local_node_and_remote_actions() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![]);
    app.identity_persisted = false;
    app.nodes.nodes.push(crafthost::node::NodeRecord {
        id: "remote-node-1".to_string(),
        name: "Build box".to_string(),
        address: "https://node.example.test:38412".to_string(),
        certificate_fingerprint: "ab".repeat(32),
        agent_version: "0.3.7".to_string(),
        protocol_version: crafthost::node::PROTOCOL_VERSION,
        last_seen: 0,
        status: crafthost::node::NodeStatus::Online,
        token_hash: crafthost::node::token::hash_token(&"11".repeat(32)),
        ..Default::default()
    });
    app.open_nodes();
    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(harness.query_by_label("Nodes").is_some());
    assert!(harness.query_by_label("Build box").is_some());
    assert!(harness.query_by_label("Cannot be removed").is_some());
    assert!(harness.query_by_label("Test").is_some());
    assert!(harness.query_by_label("Disable").is_some());
    assert!(harness.query_by_label("Remove").is_some());
    // The simple pairing path is visible; the manual fields start collapsed
    // under Advanced.
    assert!(harness
        .query_by_label("A node is another machine that hosts Crafthost servers and that this app manages with it.")
        .is_some());
    assert!(harness.query_by_label("Pair a node").is_some());
    assert!(harness.query_by_label("Create pairing code").is_some());
    assert!(harness.query_by_label("Advanced").is_some());
    assert!(harness.query_by_label("Pairing code").is_none());
    assert!(harness.query_by_label("Add node").is_none());
    assert!(harness.query_by_label("Add remote node").is_none());
    assert!(harness.query_by_label("Create join token").is_none());
    assert!(harness.query_by_label("Certificate fingerprint").is_none());
    harness.get_by_label("Advanced").click();
    harness.run_steps(2);
    assert!(harness.query_by_label("Manual setup").is_some());
    assert!(harness.query_by_label("Add remote node").is_some());
    assert!(harness.query_by_label("Pairing code").is_some());
    assert!(harness.query_by_label("Add manual node").is_some());
    assert!(harness.query_by_label("Create join token").is_some());
    assert!(harness.query_by_label("Node name").is_some());
    assert!(harness.query_by_label("HTTPS address").is_some());
    assert!(harness.query_by_label("Certificate fingerprint").is_some());
    assert!(harness.query_by_label("Join token").is_some());
    // Only the remote node has action buttons: one each, never the local row.
    assert_eq!(harness.query_all_by_label("Remove").count(), 1);
    assert_eq!(harness.query_all_by_label("Test").count(), 1);
    assert_eq!(harness.query_all_by_label("Disable").count(), 1);
}

#[test]
fn nodes_dialog_adds_a_token_node_and_shows_the_token_once() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![]);
    app.identity_persisted = false;
    app.open_nodes();
    assert!(app.add_token_node("Android phone", "192.168.1.20").is_err());
    assert!(app.nodes.nodes.is_empty());
    let (record, token) = app
        .add_token_node("Android phone", "192.168.1.20:38412")
        .unwrap();
    assert_eq!(record.name, "Android phone");
    assert_eq!(record.address, "192.168.1.20:38412");
    assert_eq!(record.status, crafthost::node::NodeStatus::Unknown);
    assert_eq!(token.len(), 64);
    assert!(record.verify_token(&token));
    assert!(app
        .nodes
        .nodes
        .iter()
        .all(|node| !node.token_hash.contains(&token)));
    assert!(app.nodes_ui.token_name.is_empty());
    assert!(app.nodes_ui.token_address.is_empty());
    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(harness.query_by_label("Android phone").is_some());
    assert!(harness.query_by_label("Servers: 0").is_some());
    // The token form and its one-time token live under Advanced.
    harness.get_by_label("Advanced").click();
    harness.run_steps(2);
    assert!(harness.query_by_label("Copy token").is_some());
    assert!(harness.query_by_label(&token).is_some());
    harness.get_by_label("Copy token").click();
    harness.run_steps(2);
    assert!(harness.query_by_label("Node token copied.").is_some());
}

#[test]
fn nodes_dialog_shows_offline_fallback_and_rotates_the_token() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![]);
    app.identity_persisted = false;
    app.open_nodes();
    let (record, old_token) = app
        .add_token_node("Android phone", "192.168.1.20:38412")
        .unwrap();
    let now = crafthost::schedule::unix_now();
    {
        let stored = app.nodes.find_mut(&record.id).unwrap();
        stored.apply_heartbeat(
            now - 91,
            2,
            vec!["Survival".to_string(), "Creative".to_string()],
            Some(12.5),
            Some(512 * 1024 * 1024),
            Some(8 * 1024 * 1024 * 1024),
        );
    }
    app.refresh_node_stats();
    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(harness.query_by_label("Offline").is_some());
    assert!(harness
        .query_by_label("Servers: 2 (Survival, Creative)")
        .is_some());
    assert!(harness.query_by_label("Rotate token").is_some());
    let state = harness.state_mut();
    let (rotated, new_token) = state.rotate_node_token(&record.id).unwrap();
    assert_eq!(rotated.status, crafthost::node::NodeStatus::Offline);
    assert_eq!(rotated.server_count, 0);
    assert!(rotated.verify_token(&new_token));
    assert!(!rotated.verify_token(&old_token));
    assert_ne!(new_token, old_token);
    assert!(state
        .nodes
        .nodes
        .iter()
        .all(|node| !node.token_hash.contains(&new_token)));
    assert!(state
        .nodes_ui
        .notice
        .as_deref()
        .is_some_and(|notice| notice.contains("Token rotated for Android phone")));
    harness.run_steps(2);
    assert!(harness.query_by_label("Servers: 0").is_some());
    harness.get_by_label("Advanced").click();
    harness.run_steps(2);
    assert!(harness.query_by_label(&new_token).is_some());
    assert!(harness.query_by_label("Copy token").is_some());
}

struct PairingTransport {
    calls: Mutex<usize>,
    fingerprint: String,
}

impl crafthost::node::NodeTransport for PairingTransport {
    fn enroll(
        &self,
        _target: &crafthost::node::NodeTarget,
        request: &crafthost::node::EnrollmentRequest,
    ) -> Result<crafthost::node::EnrollmentResponse, String> {
        *self.calls.lock().unwrap() += 1;
        assert_eq!(request.join_token.len(), 64);
        Ok(crafthost::node::EnrollmentResponse {
            protocol_version: crafthost::node::PROTOCOL_VERSION,
            ok: true,
            node: Some(crafthost::node::EnrolledNode {
                id: "paired-node-1".to_string(),
                name: "Paired machine".to_string(),
                agent_version: "0.4.1".to_string(),
                certificate_fingerprint: self.fingerprint.clone(),
            }),
            error: None,
        })
    }

    fn call(
        &self,
        _target: &crafthost::node::NodeTarget,
        _node_token_hash: &str,
        _panel_token: &str,
        _request: &crafthost::node::WireRequest,
    ) -> Result<crafthost::node::WireResponse, String> {
        Err("no rpc in pairing test".to_string())
    }
}

#[test]
fn pairing_code_adds_a_node_without_a_listener_and_locks_after_wrong_codes() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    app.identity_persisted = false;
    let fingerprint = "ab".repeat(32);
    let now = crafthost::schedule::unix_now();
    let dir = crafthost::model::data_dir();
    let mut offers = crafthost::node::PairingOffers::default();
    let issued = offers
        .issue(
            &app.node_identity,
            "https://node.example.test:38412",
            38412,
            &fingerprint,
            now,
            crafthost::node::PAIRING_TTL_SECS,
        )
        .unwrap();
    offers.save(&dir).unwrap();
    let transport = Arc::new(PairingTransport {
        calls: Mutex::new(0),
        fingerprint,
    });
    app.node_transport = transport.clone();
    app.nodes_ui.pairing_code = issued.display_code();
    let record = app
        .add_node_with_pairing_code(&app.nodes_ui.pairing_code.clone())
        .expect("pairing code adds the node");
    assert_eq!(record.name, app.node_identity.name);
    assert_eq!(record.address, "https://node.example.test:38412");
    assert!(record.certificate_fingerprint.is_empty());
    assert_eq!(record.status, crafthost::node::NodeStatus::Unknown);
    let join_token = crafthost::node::pairing_join_token(&issued.code).unwrap();
    assert!(record.verify_token(&join_token));
    assert!(!record.token_hash.contains(&join_token));
    assert!(app.nodes_ui.pairing_code.is_empty());
    assert_eq!(
        *transport.calls.lock().unwrap(),
        0,
        "pairing must not contact a node listener"
    );
    let notice = app.nodes_ui.notice.clone().unwrap_or_default();
    assert!(notice.contains("crafthost node --panel"), "{notice}");
    assert!(notice.contains("no node port"), "{notice}");
    let reuse = app
        .add_node_with_pairing_code(&issued.display_code())
        .unwrap_err();
    assert!(reuse.contains("already used"), "{reuse}");
    assert_eq!(*transport.calls.lock().unwrap(), 0);

    // Five wrong codes lock the field for five minutes, even for a new code.
    for _ in 0..crafthost::node::PAIRING_MAX_FAILURES {
        assert!(app.add_node_with_pairing_code("ZZZZ-ZZZZ").is_err());
    }
    let mut fresh = crafthost::node::PairingOffers::default();
    let valid = fresh
        .issue(
            &app.node_identity,
            "https://node.example.test:38412",
            38412,
            &"ab".repeat(32),
            now,
            crafthost::node::PAIRING_TTL_SECS,
        )
        .unwrap();
    let locked = app
        .add_node_with_pairing_code(&valid.display_code())
        .unwrap_err();
    assert!(locked.contains("Too many pairing attempts"), "{locked}");
    assert_eq!(*transport.calls.lock().unwrap(), 0);
}

/// Stateful in-memory node transport for the Step 5 remote-server tests.
/// No socket is opened; every call is answered from memory.
struct Step5Transport {
    calls: Mutex<Vec<crafthost::node::WireOperation>>,
    fail: AtomicBool,
    status: Mutex<Status>,
    console: Mutex<Vec<crafthost::node::ConsoleLine>>,
    players: Mutex<Vec<Player>>,
    online_count: Mutex<Option<u32>>,
    props: Mutex<String>,
}

impl Default for Step5Transport {
    fn default() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            fail: AtomicBool::new(false),
            status: Mutex::new(Status::Stopped),
            console: Mutex::new(Vec::new()),
            players: Mutex::new(Vec::new()),
            online_count: Mutex::new(None),
            props: Mutex::new("server-port=25570\nlevel-name=world\n".to_string()),
        }
    }
}

impl Step5Transport {
    fn calls(&self) -> Vec<crafthost::node::WireOperation> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn count_start(&self) -> usize {
        self.calls()
            .iter()
            .filter(|op| matches!(op, crafthost::node::WireOperation::Start(_)))
            .count()
    }
    fn count_command(&self) -> usize {
        self.calls()
            .iter()
            .filter(|op| matches!(op, crafthost::node::WireOperation::Command { .. }))
            .count()
    }
    fn count_stop(&self) -> usize {
        self.calls()
            .iter()
            .filter(|op| matches!(op, crafthost::node::WireOperation::Stop { .. }))
            .count()
    }
    fn count(&self, needle: &str) -> usize {
        self.calls()
            .iter()
            .filter(|op| format!("{op:?}").contains(needle))
            .count()
    }
}

impl crafthost::node::NodeTransport for Step5Transport {
    fn enroll(
        &self,
        _target: &crafthost::node::NodeTarget,
        _request: &crafthost::node::EnrollmentRequest,
    ) -> Result<crafthost::node::EnrollmentResponse, String> {
        Err("not used".to_string())
    }

    fn call(
        &self,
        _target: &crafthost::node::NodeTarget,
        _node_token_hash: &str,
        _panel_token: &str,
        request: &crafthost::node::WireRequest,
    ) -> Result<crafthost::node::WireResponse, String> {
        use crafthost::node::{ConsoleLine, NodeReply, WireOperation, WireResponse};
        let op = &request.operation;
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(op.clone());
        if self.fail.load(Ordering::SeqCst) {
            return Err("remote node did not answer".to_string());
        }
        let reply = match op {
            WireOperation::Health => NodeReply::Health(crafthost::node::NodeHealthInfo {
                agent_version: crafthost::version::VERSION.to_string(),
                protocol_version: crafthost::node::PROTOCOL_VERSION,
            }),
            WireOperation::Status { .. } => {
                NodeReply::Status(*self.status.lock().unwrap_or_else(|e| e.into_inner()))
            }
            WireOperation::Start(_) => {
                *self.status.lock().unwrap_or_else(|e| e.into_inner()) = Status::Running;
                NodeReply::Unit
            }
            WireOperation::Stop { .. } => {
                *self.status.lock().unwrap_or_else(|e| e.into_inner()) = Status::Stopped;
                NodeReply::Stopped(crafthost::runtime::StopOutcome::Sent)
            }
            WireOperation::Kill { .. } => {
                *self.status.lock().unwrap_or_else(|e| e.into_inner()) = Status::Stopped;
                NodeReply::Unit
            }
            WireOperation::Command { .. } => NodeReply::Delivered(true),
            WireOperation::CommandAndWait { .. } => NodeReply::Confirmed(Some(true)),
            WireOperation::Console { after_seq, .. } => {
                let lines = self.console.lock().unwrap_or_else(|e| e.into_inner());
                let last_seq = lines.last().map(|line| line.seq).unwrap_or(0);
                let reset = *after_seq > 0 && *after_seq > last_seq;
                let selected: Vec<ConsoleLine> = if *after_seq == 0 || reset {
                    let skip = lines
                        .len()
                        .saturating_sub(crafthost::node::CONSOLE_REPLAY_LINES);
                    lines[skip..].to_vec()
                } else {
                    lines
                        .iter()
                        .filter(|line| line.seq > *after_seq)
                        .cloned()
                        .collect()
                };
                let cursor = selected.last().map(|line| line.seq).unwrap_or(if reset {
                    0
                } else {
                    (*after_seq).min(last_seq)
                });
                NodeReply::Console {
                    lines: selected,
                    cursor,
                    reset,
                }
            }
            WireOperation::Players { .. } => NodeReply::Players {
                players: self
                    .players
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone(),
                online_count: *self.online_count.lock().unwrap_or_else(|e| e.into_inner()),
                refused: Vec::new(),
            },
            WireOperation::FileList { .. } => NodeReply::Files(Vec::new()),
            WireOperation::FileRead { relative, .. } => {
                if relative == Path::new("server.properties") {
                    NodeReply::Text(self.props.lock().unwrap_or_else(|e| e.into_inner()).clone())
                } else {
                    return Ok(WireResponse::error("no such file"));
                }
            }
            WireOperation::FileWrite { .. }
            | WireOperation::WriteProperties { .. }
            | WireOperation::CreateFolder { .. }
            | WireOperation::RenameEntry { .. }
            | WireOperation::DeleteFile { .. }
            | WireOperation::DeleteBackup { .. } => NodeReply::Unit,
            WireOperation::BackupList { .. } => NodeReply::Backups(Vec::new()),
            _ => return Ok(WireResponse::error("unsupported in test transport")),
        };
        Ok(WireResponse::ok(reply))
    }
}

#[test]
fn remote_server_routes_all_controls_and_enforces_offline_and_shares() {
    use crafthost::node::{NodeRecord, NodeStatus, WireOperation};
    use crafthost::runtime::Player;
    use crafthost::users::{ServerShare, UserAccount};

    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let remote_dir = std::env::temp_dir().join(format!(
        "crafthost-step5-remote-only-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&remote_dir);
    let mut cfg = server_config("remote-1", "Remote One", &remote_dir);
    cfg.node_id = "remote-node-1".to_string();
    let mut app = make_app(&ctx, vec![cfg]);
    app.show_server_list = true;
    app.identity_persisted = false;
    let transport = Arc::new(Step5Transport::default());
    app.node_transport = transport.clone();
    app.nodes.nodes.push(NodeRecord {
        id: "remote-node-1".to_string(),
        name: "Build box".to_string(),
        address: "https://node.example.test:38412".to_string(),
        certificate_fingerprint: "ab".repeat(32),
        agent_version: "0.3.7".to_string(),
        protocol_version: crafthost::node::PROTOCOL_VERSION,
        last_seen: 1_700_000_000,
        status: NodeStatus::Online,
        token_hash: crafthost::node::token::hash_token(&"11".repeat(32)),
        ..Default::default()
    });
    assert!(app.server_is_remote("remote-1"));
    assert_eq!(app.server_node_id("remote-1"), "remote-node-1");
    assert!(!app.server_node_offline("remote-1"));
    assert!(app.node_for_server("remote-1").is_ok());

    // Start reads properties and issues Start through the node client.
    app.start_server("remote-1");
    assert_eq!(transport.count_start(), 1);
    assert!(transport.count("FileRead") >= 1);
    assert_eq!(app.status_of("remote-1"), Status::Running);
    assert!(!remote_dir.exists(), "no local folder may be touched");

    // Console replay: tail 200, then only newer lines, with cursor tracking.
    {
        let mut console = transport.console.lock().unwrap();
        for index in 0..250u64 {
            console.push(crafthost::node::ConsoleLine {
                seq: index + 1,
                kind: LogKind::Info,
                text: format!("line {index}"),
            });
        }
    }
    app.refresh_remote_server("remote-1");
    let logs = app.runtime("remote-1").cache.logs.clone();
    assert_eq!(logs.len(), crafthost::node::CONSOLE_REPLAY_LINES);
    assert_eq!(logs.first().unwrap().text, "line 50");
    assert_eq!(logs.last().unwrap().text, "line 249");
    assert_eq!(
        app.server_ui.get("remote-1").unwrap().remote_console_cursor,
        250
    );
    {
        let mut console = transport.console.lock().unwrap();
        for seq in 251..=252u64 {
            console.push(crafthost::node::ConsoleLine {
                seq,
                kind: LogKind::Info,
                text: format!("line {}", seq - 1),
            });
        }
    }
    app.refresh_remote_server("remote-1");
    let logs = app.runtime("remote-1").cache.logs.clone();
    assert_eq!(logs.len(), 202);
    assert_eq!(logs.last().unwrap().text, "line 251");
    assert!(transport
        .calls()
        .iter()
        .any(|op| matches!(op, WireOperation::Console { after_seq: 250, .. })));

    // A restarted node runtime answers a stale cursor with a reset frame.
    {
        *transport.console.lock().unwrap() = (0..3u64)
            .map(|index| crafthost::node::ConsoleLine {
                seq: index + 1,
                kind: LogKind::Info,
                text: format!("fresh {index}"),
            })
            .collect();
    }
    app.refresh_remote_server("remote-1");
    let logs = app.runtime("remote-1").cache.logs.clone();
    assert_eq!(logs.len(), 3);
    assert_eq!(logs[0].text, "fresh 0");
    assert_eq!(
        app.server_ui.get("remote-1").unwrap().remote_console_cursor,
        3
    );

    // Players come from the node mirror, not a local socket probe.
    {
        *transport.players.lock().unwrap() = vec![Player {
            name: "Steve".to_string(),
            joined: "12:00:00".to_string(),
        }];
        *transport.online_count.lock().unwrap() = Some(2);
    }
    app.refresh_remote_server("remote-1");
    let runtime = app.runtime("remote-1");
    assert_eq!(runtime.cache.players.len(), 1);
    assert_eq!(runtime.cache.players[0].name, "Steve");
    assert_eq!(runtime.cache.online_count, Some(2));

    // Commands, files, settings load and backups all use the node client.
    app.send_command("remote-1", "say hello");
    assert!(transport.calls().iter().any(|op| matches!(
        op,
        WireOperation::Command { command, .. } if command == "say hello"
    )));
    app.write_server_file(
        "remote-1",
        Path::new("server.properties"),
        "server-port=25570\n",
        "server-port=25570\nmotd=hello\n",
    )
    .unwrap();
    assert!(transport.calls().iter().any(|op| matches!(
        op,
        WireOperation::FileWrite { relative, text, .. }
            if relative == Path::new("server.properties") && text.contains("motd=hello")
    )));
    app.load_server("remote-1");
    assert_eq!(app.server_ui.get("remote-1").unwrap().port, 25570);
    app.refresh_backups("remote-1");
    assert!(transport.count("BackupList") >= 1);
    assert!(app.server_ui.get("remote-1").unwrap().backups_at.is_some());
    assert!(!remote_dir.exists());

    // Offline: last known state and contact stay visible, start/edit refuse.
    let last_contact = app.server_last_contact("remote-1").unwrap();
    assert!(last_contact > 0);
    transport.fail.store(true, Ordering::SeqCst);
    app.refresh_remote_server("remote-1");
    assert!(app.server_node_offline("remote-1"));
    assert_eq!(app.status_of("remote-1"), Status::Running);
    assert_eq!(app.server_last_contact("remote-1"), Some(last_contact));
    assert!(app
        .server_offline_reason("remote-1")
        .unwrap()
        .contains("last contact"));
    let starts = transport.count_start();
    app.start_server("remote-1");
    assert_eq!(transport.count_start(), starts);
    assert!(app
        .write_server_file("remote-1", Path::new("server.properties"), "a", "b")
        .unwrap_err()
        .contains("offline"));
    assert!(app.node_for_server("remote-1").is_err());
    assert!(!remote_dir.exists());

    // Reconnect through the Nodes action brings the server back without restart.
    transport.fail.store(false, Ordering::SeqCst);
    app.test_node("remote-node-1").unwrap();
    assert!(!app.server_node_offline("remote-1"));
    app.refresh_remote_server("remote-1");
    assert_eq!(app.status_of("remote-1"), Status::Running);

    // Share rules: view-only cannot start/stop/command/edit; control can.
    let view = UserAccount {
        id: "u-view".to_string(),
        username: "Viewer".to_string(),
        role: Role::User,
        password_hash: String::new(),
        created_at: 2,
        disabled: false,
        totp_secret: String::new(),
        must_change_password: false,
        recovery_code_hashes: Vec::new(),
    };
    let control = UserAccount {
        id: "u-control".to_string(),
        username: "Controller".to_string(),
        role: Role::User,
        password_hash: String::new(),
        created_at: 3,
        disabled: false,
        totp_secret: String::new(),
        must_change_password: false,
        recovery_code_hashes: Vec::new(),
    };
    app.users.users.push(view.clone());
    app.users.users.push(control.clone());
    app.cfg.shares.push(ServerShare {
        server_id: "remote-1".to_string(),
        user_id: view.id.clone(),
        access: ShareLevel::View,
    });
    app.cfg.shares.push(ServerShare {
        server_id: "remote-1".to_string(),
        user_id: control.id.clone(),
        access: ShareLevel::Control,
    });

    app.session = Some(view.id.clone());
    let starts = transport.count_start();
    let stops = transport.count_stop();
    let commands = transport.count_command();
    let writes = transport.count("FileWrite");
    app.start_server("remote-1");
    app.stop_server("remote-1");
    app.send_command("remote-1", "say view");
    assert!(app
        .write_server_file("remote-1", Path::new("server.properties"), "a", "b")
        .unwrap_err()
        .contains("view-only"));
    app.create_backup("remote-1");
    assert_eq!(transport.count_start(), starts);
    assert_eq!(transport.count_stop(), stops);
    assert_eq!(transport.count_command(), commands);
    assert_eq!(transport.count("FileWrite"), writes);

    app.session = Some(control.id.clone());
    app.write_server_file("remote-1", Path::new("server.properties"), "a", "b")
        .unwrap();
    assert!(transport.count("FileWrite") > writes);
    app.send_command("remote-1", "say control");
    assert!(transport.count_command() > commands);
    app.stop_server("remote-1");
    assert!(transport.count_stop() > stops);
    assert_eq!(app.status_of("remote-1"), Status::Stopped);
    assert!(!remote_dir.exists());
}

#[test]
fn remote_server_offline_ui_shows_last_contact_and_hides_start() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let remote_dir =
        std::env::temp_dir().join(format!("crafthost-step5-ui-offline-{}", std::process::id()));
    let _ = fs::remove_dir_all(&remote_dir);
    let mut cfg = server_config("ui-remote", "UI Remote", &remote_dir);
    cfg.node_id = "offline-node".to_string();
    let mut app = make_app(&ctx, vec![cfg]);
    app.identity_persisted = false;
    app.show_server_list = true;
    app.nodes.nodes.push(crafthost::node::NodeRecord {
        id: "offline-node".to_string(),
        name: "Offline box".to_string(),
        address: "https://node.example.test:38412".to_string(),
        certificate_fingerprint: "ab".repeat(32),
        agent_version: "0.3.7".to_string(),
        protocol_version: crafthost::node::PROTOCOL_VERSION,
        last_seen: 1_700_000_000,
        status: crafthost::node::NodeStatus::Offline,
        token_hash: crafthost::node::token::hash_token(&"11".repeat(32)),
        ..Default::default()
    });
    let known = app.runtime("ui-remote");
    known.apply_remote_status(Status::Running);
    assert!(app.server_node_offline("ui-remote"));
    assert!(app.server_last_contact_label("ui-remote").contains("2023"));
    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(harness.query_by_label("Node offline").is_some());
    assert_eq!(harness.query_all_by_label("Start").count(), 0);
    assert!(!remote_dir.exists());
}

#[test]
fn remote_tabs_use_node_client_without_touching_a_local_folder() {
    use crafthost::node::{NodeRecord, NodeStatus, WireOperation};

    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let remote_dir =
        std::env::temp_dir().join(format!("crafthost-step5-tabs-{}", std::process::id()));
    let _ = fs::remove_dir_all(&remote_dir);
    let mut cfg = server_config("remote-tabs", "Remote Tabs", &remote_dir);
    cfg.node_id = "remote-node-1".to_string();
    let mut app = make_app(&ctx, vec![cfg]);
    app.show_server_list = false;
    app.identity_persisted = false;
    let transport = Arc::new(Step5Transport::default());
    app.node_transport = transport.clone();
    app.nodes.nodes.push(NodeRecord {
        id: "remote-node-1".to_string(),
        name: "Build box".to_string(),
        address: "https://node.example.test:38412".to_string(),
        certificate_fingerprint: "ab".repeat(32),
        agent_version: "0.3.7".to_string(),
        protocol_version: crafthost::node::PROTOCOL_VERSION,
        last_seen: 1_700_000_000,
        status: NodeStatus::Online,
        token_hash: crafthost::node::token::hash_token(&"11".repeat(32)),
        ..Default::default()
    });
    app.load_server("remote-tabs");
    app.tab = Tab::Settings;
    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label("Save properties").click();
    harness.run_steps(2);
    assert!(transport
        .calls()
        .iter()
        .any(|op| matches!(op, WireOperation::WriteProperties { .. })));

    harness.state_mut().tab = Tab::Files;
    harness.run_steps(2);
    assert!(transport.count("FileList") >= 1);
    harness.state_mut().tab = Tab::Backups;
    harness.run_steps(2);
    assert!(transport.count("BackupList") >= 1);
    harness.state_mut().tab = Tab::Console;
    harness.run_steps(2);
    assert!(!remote_dir.exists());
}

// ------------------------------------------------- start chooser, hub, panel

struct FakeRunningPanel {
    url: String,
}

impl crafthost::panel_web::RunningPanel for FakeRunningPanel {
    fn url(&self) -> String {
        self.url.clone()
    }
}

#[test]
fn start_chooser_shows_three_modes_and_remembers_the_choice() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();
    let mut app = make_app(&ctx, Vec::new());
    app.start_chooser_open = true;
    app.cfg.start_mode = "panel".to_string();
    let mut harness = harness(app);
    harness.run_steps(2);

    assert!(harness
        .query_by_label("Choose how you want to use Crafthost.")
        .is_some());
    for label in ["Desktop servers", "Web panel", "CLI"] {
        harness.get_by_label(label);
    }
    assert!(harness.query_by_label("Last used").is_some());
    harness
        .get_by_label("Don't ask again — use this choice next time")
        .click();
    harness.get_by_label("Desktop servers").click();
    harness.run_steps(2);

    assert!(!harness.state().start_chooser_open);
    assert_eq!(harness.state().cfg.start_mode, "desktop");
    assert!(!harness.state().cfg.ask_on_start.0);
    assert!(harness.query_by_label("Create a server").is_some());
}

#[test]
fn start_chooser_web_panel_starts_once_and_reuses_the_running_panel() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();
    let mut app = make_app(&ctx, Vec::new());
    app.start_chooser_open = true;
    let launches = Arc::new(AtomicUsize::new(0));
    let opened = Arc::new(Mutex::new(Vec::<String>::new()));
    let launch_count = Arc::clone(&launches);
    app.panel_launcher = Arc::new(move || {
        launch_count.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(FakeRunningPanel {
            url: "https://127.0.0.1:45678".to_string(),
        }))
    });
    app.panel_token_issuer = Arc::new(|_user_id| Ok("test-token".to_string()));
    let opened_urls = Arc::clone(&opened);
    app.panel_url_opener = Arc::new(move |url: &str| {
        opened_urls
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(url.to_string());
        Ok(())
    });

    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label("Web panel").click();
    harness.run_steps(2);

    assert_eq!(launches.load(Ordering::SeqCst), 1);
    let urls = opened.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(urls.len(), 1);
    assert_eq!(
        urls[0],
        "https://127.0.0.1:45678/auto-login?token=test-token&next=%2F"
    );
    assert!(harness.state().panel_running());

    harness.get_by_label("Hub").click();
    harness.run_steps(2);
    assert!(harness
        .query_by_label("Panel running at https://127.0.0.1:45678")
        .is_some());
    harness.get_by_label("Open again").click();
    harness.run_steps(2);
    assert_eq!(launches.load(Ordering::SeqCst), 1);
    assert_eq!(
        opened.lock().unwrap_or_else(|e| e.into_inner()).len(),
        2,
        "opening an already running panel must not start a second one"
    );
    harness.get_by_label("Stop panel").click();
    harness.run_steps(2);
    assert!(!harness.state().panel_running());
    assert!(harness.query_by_label("Panel is not running.").is_some());
}

#[test]
fn hub_switches_between_desktop_cli_settings_and_accounts_without_a_server() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();
    let mut app = make_app(&ctx, Vec::new());
    let launches = Arc::new(AtomicUsize::new(0));
    let opened = Arc::new(Mutex::new(Vec::<String>::new()));
    let launch_count = Arc::clone(&launches);
    app.panel_launcher = Arc::new(move || {
        launch_count.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(FakeRunningPanel {
            url: "https://127.0.0.1:45678".to_string(),
        }))
    });
    app.panel_token_issuer = Arc::new(|_user_id| Ok("test-token".to_string()));
    let opened_urls = Arc::clone(&opened);
    app.panel_url_opener = Arc::new(move |url: &str| {
        opened_urls
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(url.to_string());
        Ok(())
    });
    let cli_calls = Arc::new(AtomicUsize::new(0));
    let cli_count = Arc::clone(&cli_calls);
    app.cli_opener = Arc::new(move || {
        cli_count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });

    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(harness.state().show_server_list);

    harness.get_by_label("Hub").click();
    harness.run_steps(2);
    harness.get_by_label("Desktop servers").click();
    harness.run_steps(2);
    assert!(!harness.state().hub_open);
    assert!(harness.state().show_server_list);

    harness.get_by_label("Hub").click();
    harness.run_steps(2);
    harness.get_by_label("Settings").click();
    harness.run_steps(2);
    assert!(harness.state().update.settings_open);
    assert!(harness.query_by_label("Startup").is_some());
    assert!(harness
        .query_by_label("Ask what to use at startup")
        .is_some());
    harness.state_mut().update.settings_open = false;
    harness.run_steps(2);

    harness.get_by_label("Hub").click();
    harness.run_steps(2);
    harness.get_by_label("CLI").click();
    harness.run_steps(2);
    assert_eq!(cli_calls.load(Ordering::SeqCst), 1);

    harness.get_by_label("Hub").click();
    harness.run_steps(2);
    harness.get_by_label("Accounts").click();
    harness.run_steps(2);
    assert_eq!(launches.load(Ordering::SeqCst), 1);
    assert!(harness.state().panel_running());
    let urls = opened.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(urls.len(), 1);
    assert_eq!(
        urls[0],
        "https://127.0.0.1:45678/auto-login?token=test-token&next=%2Faccounts"
    );
}

#[test]
fn hub_accounts_falls_back_to_the_built_in_window_when_the_panel_cannot_start() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();
    let mut app = make_app(&ctx, Vec::new());
    app.panel_launcher = Arc::new(|| Err("panel unavailable".to_string()));
    let opened = Arc::new(Mutex::new(Vec::<String>::new()));
    let opened_urls = Arc::clone(&opened);
    app.panel_url_opener = Arc::new(move |url: &str| {
        opened_urls
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(url.to_string());
        Ok(())
    });

    let mut harness = harness(app);
    harness.run_steps(2);
    harness.get_by_label("Hub").click();
    harness.run_steps(2);
    harness.get_by_label("Accounts").click();
    harness.run_steps(2);

    assert!(!harness.state().panel_running());
    assert!(harness.state().users_ui.open);
    assert!(opened.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
    assert!(harness.query_by_label("Users & access").is_some());
}

#[test]
fn partner_card_shows_on_the_server_list_and_empty_landing_screen() {
    let _guard = serial();
    let _scratch = scratch();
    let Some(promo) = crafthost::partners::active_promo() else {
        return;
    };
    assert_eq!(promo.ad_label, "Partner");
    let ctx = settled_ctx();

    let dir = server_dir("partner-list");
    let mut app = make_app(
        &ctx,
        vec![server_config("partner-list", "Partner List", &dir)],
    );
    app.show_server_list = true;
    let mut list_harness = harness(app);
    list_harness.run_steps(2);
    for label in [
        promo.ad_label,
        promo.sponsor,
        promo.price,
        promo.cta,
        promo.disclosure,
    ] {
        assert!(
            list_harness.query_by_label(label).is_some(),
            "the server list must show the partner ad label {label:?}"
        );
    }
    drop(list_harness);

    let mut empty = make_app(&ctx, Vec::new());
    empty.show_server_list = true;
    let mut empty_harness = harness(empty);
    empty_harness.run_steps(2);
    assert!(
        empty_harness.query_by_label("Sponsored partner").is_none(),
        "the old sponsored label must not appear on the landing screen"
    );
    for label in [
        promo.ad_label,
        promo.sponsor,
        promo.price,
        promo.cta,
        promo.disclosure,
    ] {
        assert!(
            empty_harness.query_by_label(label).is_some(),
            "the empty landing screen must show the partner ad label {label:?}"
        );
    }
}

#[test]
fn settings_screens_explain_options_with_short_help_lines() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();

    // App-level settings: theme, startup, updates, accounts, CLI, CurseForge,
    // test client, nodes, sharing and Java cleanup.
    {
        let app = make_app(&ctx, Vec::new());
        let mut harness = harness(app);
        harness.run_steps(2);
        harness.get_by_label("Crafthost settings").click();
        harness.run_steps(2);
        for help in [
        "Amber: warm dark grey surfaces with amber highlights. Classic: neutral grey surfaces with green highlights. Both keep the same layout.",
        "When on, Crafthost asks which mode to use at each launch. When off, it opens the remembered choice directly.",
        "Used when the start question is off. The start screen's \"Don't ask again\" checkbox turns the question off and saves that mode too.",
        "Not checked yet. Crafthost checks once on startup when online.",
        "Open Users & access creates local accounts, sets roles and shares servers. Open audit log lists sign-ins, settings changes and server actions.",
        "Sign out closes this local session and asks for a password to open the app again.",
        "On: Crafthost shares only a random install ID, its version, its operating system and how many Minecraft servers are running. No server names, folders, ports, player names or other machine details are sent. Off: no request is sent.",
        "Fix PATH adds the Crafthost folder to your user PATH on Windows. Check again tests the command in a fresh shell.",
        "Get a free key opens the CurseForge console in your browser. Remove saved key deletes the stored key from this computer.",
        "Path to the launcher's .exe. Leave empty to use Crafthost's own downloaded test client.",
        "Extra flags passed to that launcher. Leave empty when it needs no extra flags.",
        "Open Nodes adds, tests, disables or removes remote machines. The local node always stays available.",
        "Clean up now removes only unused Crafthost Java copies and cache entries. Worlds, configs, jars, mods, logs and backups are never touched.",
        "Automatic runs once after a Crafthost update. Clean up now checks again; the report lists every removed, kept and skipped copy.",
    ] {
        assert!(
            harness.query_by_label(help).is_some(),
            "app settings must show the help line: {help}"
        );
    }
        drop(harness);
    }

    // Server Settings tab and Backups schedule.
    {
        let dir = server_dir("settings-help");
        let app = make_app(
            &ctx,
            vec![server_config("settings-help", "Help Server", &dir)],
        );
        let mut harness = harness(app);
        harness.run_steps(2);
        harness.get_by_label("Settings").click();
        harness.run_steps(2);
        for help in [
        "Switch software changes the loader after a safety backup and keeps worlds and player data. Server presets apply a saved setup. Multiworld adds worlds through Multiverse. Last switch report shows the latest change.",
        "Download fetches the selected Minecraft version's server jar into this folder.",
        "Minecraft version Crafthost downloads and launches for this server.",
        "Maximum memory: most RAM the server may use. Initial memory: RAM reserved when it starts; keep it at or below the maximum.",
        "Automatic picks a compatible Java for this server. A manual choice always launches this server with that runtime.",
        "Install Java adds a verified runtime here without a separate system setup.",
        "Extra flags passed to Java before the server starts. Leave empty for Crafthost's standard flags.",
        "Extra arguments passed to the server jar. Leave empty for Crafthost's normal launch arguments.",
        "When on, Crafthost tries one automatic restart after a crash. Manual stops are not restarted.",
        "The Minecraft EULA must be accepted in eula.txt before the server can start.",
        "Open folder shows the server files. Delete or remove asks whether to delete the files or only forget the server here.",
        "MOTD is the text under the server name in Minecraft's server list. The preview below shows both lines.",
        "Choose image picks a file. Save icon writes server-icon.png; Remove icon deletes it.",
        "Network port players use to connect. The default is 25565.",
        "Default game mode for players who join.",
        "How hard the world is: mob damage and hunger.",
        "Most players allowed online at the same time.",
        "How far the server sends chunks to players. Higher values use more network and memory.",
        "How far from players the world keeps ticking. Higher values use more CPU.",
        "Radius around spawn where non-operators cannot build. 0 turns it off.",
        "When on, players must sign in with a real Minecraft account. When off, anyone can join with a matching name.",
        "When on, players can damage each other.",
        "When on, only players on the whitelist can join.",
        "Allow flight: lets players fly in survival. Hardcore: after death, the player becomes a spectator.",
        "Command blocks: lets command blocks run redstone commands. Force game mode: sets players to the default game mode each time they join.",
        "Spawn monsters: lets hostile mobs spawn. Generate structures: creates villages, temples and other structures in new chunks.",
        "Kicks players who stand idle for this many minutes. 0 turns the idle kick off.",
        "Restart schedule: Off turns timed restarts off. Every N hours restarts on a timer. Daily restarts at a local time each day.",
        "Warn players at sends in-game warning messages before the restart. No warning restarts without messages.",
        "Each command runs in the server console on its timer while the server is Running. Type commands without a leading slash.",
    ] {
        assert!(
            harness.query_by_label(help).is_some(),
            "server settings must show the help line: {help}"
        );
    }
        harness.get_by_label("Backups").click();
        harness.run_steps(2);
        for help in [
        "Automatic backups: Off skips the timer. Every N hours saves at a fixed interval. Daily saves at the chosen local time while the server is Running.",
        "Keep automatic backups: how many scheduled archives stay. Older scheduled archives are removed after a new one runs. Manual and before-restore backups are never removed.",
        "Keep for at least: keeps scheduled archives newer than this many days, even above the count. Off uses only the count.",
    ] {
        assert!(
            harness.query_by_label(help).is_some(),
            "backups must show the help line: {help}"
        );
    }
        drop(harness);
    }

    // Accounts, sharing and audit log.
    {
        let mut app = app_with_identity(&ctx, Vec::new());
        app.change_own_password("owner-pass-123").unwrap();
        app.open_users();
        let mut harness = harness(app);
        harness.run_steps(2);
        for help in [
        "Owner manages every user and server. Admin manages normal user accounts. User sees only servers it owns or that are shared with it.",
        "Role changes take effect at once. Set password replaces that account's password. Rename changes the sign-in name. Delete removes the account and its shares after confirmation.",
        "New user name is the sign-in name. Role sets what the account can manage. The password must meet the rule below.",
        "Used to sign in on the desktop, in the web panel and after the idle lock. Type the new password twice.",
        "Pick a server and a user, then choose View or Control. View can look but not change; Control can manage the server. Only the server owner or an Owner account can share.",
    ] {
        assert!(
            harness.query_by_label(help).is_some(),
            "users window must show the help line: {help}"
        );
    }
        harness.state_mut().users_ui.open = false;
        harness.state_mut().open_audit();
        harness.run_steps(2);
        harness.get_by_label(
        "User, Action and Time narrow the list. Clear filters shows all entries again. Refresh loads new entries from the local log.",
    );
        drop(harness);
    }

    // Nodes settings dialog.
    {
        let mut app = make_app(&ctx, Vec::new());
        app.identity_persisted = false;
        app.open_nodes();
        let mut harness = harness(app);
        harness.run_steps(2);
        for help in [
        "Refresh capacity reads CPU, memory and disk from reachable nodes. Offline or disabled nodes show no numbers.",
        "Test checks the connection. Disable keeps the record but stops using the node. Reconnect retries an offline node. Remove forgets it on this computer.",
    ] {
        assert!(
            harness.query_by_label(help).is_some(),
            "Nodes window must show the help line: {help}"
        );
    }
        harness.get_by_label("Advanced").click();
        harness.run_steps(2);
        for help in [
        "Pairing code: 8 characters, valid for 10 minutes and single use. The node connects outbound to the panel; no port needs to be open. On another computer, paste the pairing link from the node here instead.",
        "Node name: a label to recognize this machine. HTTPS address: the remote node address; port 443 is used without one.",
        "Certificate fingerprint: SHA-256 hash of the node's TLS certificate. Join token: the one-time token from that node.",
        "Create join token makes a one-time token for another machine; it expires and is shown once.",
    ] {
        assert!(
            harness.query_by_label(help).is_some(),
            "Advanced must show the help line: {help}"
        );
    }
    }
}

#[cfg(windows)]
fn open_defender_from_settings(harness: &mut Harness<'_, App>) {
    scroll(harness, egui::pos2(640.0, 480.0), -3000.0);
    harness.run_steps(2);
    harness.get_by_label("Fix Defender warning").click();
    harness.run_steps(2);
}

#[cfg(windows)]
fn open_defender_from_hub(harness: &mut Harness<'_, App>) {
    harness.get_by_label("Hub").click();
    harness.run_steps(2);
    harness.get_by_label("Fix Defender warning").click();
    harness.run_steps(2);
}

#[cfg(windows)]
#[test]
fn defender_warning_explains_and_cancel_changes_nothing() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();
    let mut app = make_app(&ctx, Vec::new());
    app.update.settings_open = true;
    app.defender_checked = true;
    app.defender_exclusion = Some(false);
    let calls = Arc::new(AtomicUsize::new(0));
    let add_calls = Arc::clone(&calls);
    app.defender_adder = Arc::new(move |_| {
        add_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });

    let mut harness = harness(app);
    harness.run_steps(2);
    open_defender_from_settings(&mut harness);

    assert!(harness.state().defender_confirm_open);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "opening the explanation must not change Windows"
    );
    let folder = crafthost::firewall::app_folder().expect("the test exe has a folder");
    let explanation = crafthost::firewall::defender_explanation(&folder);
    assert!(
        harness.get_all_by_label(&explanation).count() >= 1,
        "the confirmation must explain the false positive and the exact change"
    );
    harness.get_by_label("Stop the false Trojan warning");
    harness.get_by_label("What happens when you click Add exclusion");
    harness.get_by_label(
        "Crafthost starts PowerShell with administrator rights and runs Add-MpPreference -ExclusionPath for this folder only. Windows will now show a User Account Control (UAC) confirmation window. Click Yes in that window to allow the change. If you click Cancel here, close the UAC window, or your account cannot approve it, nothing changes.",
    );
    harness.get_by_label("Add exclusion");
    harness.get_by_label("Cancel");
    harness.get_by_label("Manual fallback");
    let command = crafthost::firewall::defender_fallback_command(&folder);
    assert!(
        harness.get_all_by_label(&command).count() >= 1,
        "the fallback command must be visible before the automatic attempt too"
    );

    harness.get_by_label("Cancel").click();
    harness.run_steps(2);
    assert!(!harness.state().defender_confirm_open);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(harness.state().defender_exclusion, Some(false));
    assert!(harness.query_by_label("Add exclusion").is_none());
}

#[cfg(windows)]
#[test]
fn defender_add_exclusion_runs_only_after_confirmation_and_confirms_success() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();
    let mut app = make_app(&ctx, Vec::new());
    app.update.settings_open = true;
    app.defender_checked = true;
    app.defender_exclusion = Some(false);
    let folder = crafthost::firewall::app_folder().expect("the test exe has a folder");
    let calls = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
    let added_paths = Arc::clone(&calls);
    let expected_folder = folder.clone();
    app.defender_adder = Arc::new(move |path| {
        assert_eq!(path, expected_folder.as_path());
        added_paths
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(path.to_path_buf());
        Ok(())
    });

    let mut harness = harness(app);
    harness.run_steps(2);
    open_defender_from_settings(&mut harness);
    assert_eq!(
        calls.lock().unwrap_or_else(|e| e.into_inner()).len(),
        0,
        "no helper may run before Add exclusion is clicked"
    );
    harness.get_by_label("Add exclusion").click();
    wait_until(&mut harness, Duration::from_secs(3), |harness| {
        harness.state().defender_exclusion == Some(true) && !harness.state().defender_confirm_open
    });

    let paths = calls.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(paths, vec![folder]);
    harness.get_by_label("Exclusion active");
    assert!(harness
        .state()
        .toasts
        .iter()
        .any(|toast| toast.text.contains("Get-MpPreference confirmed it")));
}

#[cfg(windows)]
#[test]
fn defender_failure_shows_real_error_and_copyable_fallback_command() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();
    let message = "Administrator approval was cancelled or not granted. Nothing was changed. Windows said: The operation was canceled by the user.";
    let mut app = make_app(&ctx, Vec::new());
    app.update.settings_open = true;
    app.defender_checked = true;
    app.defender_exclusion = Some(false);
    app.defender_adder = Arc::new(move |_| Err(message.to_string()));

    let mut harness = harness(app);
    harness.run_steps(2);
    open_defender_from_settings(&mut harness);
    harness.get_by_label("Add exclusion").click();
    wait_until(&mut harness, Duration::from_secs(3), |harness| {
        harness.state().defender_error.is_some()
    });

    assert!(harness.state().defender_confirm_open);
    assert_ne!(harness.state().defender_exclusion, Some(true));
    harness.get_by_label(&format!("The Defender exclusion was not added: {message}"));
    harness.get_by_label("Add exclusion");
    let folder = crafthost::firewall::app_folder().expect("the test exe has a folder");
    let command = crafthost::firewall::defender_fallback_command(&folder);
    assert!(harness.get_all_by_label(&command).count() >= 1);
    harness.get_by_label("Copy command").click();
    harness.run_steps(1);
    let copied =
        harness
            .output()
            .platform_output
            .commands
            .iter()
            .find_map(|command| match command {
                egui::OutputCommand::CopyText(text) => Some(text.clone()),
                _ => None,
            });
    assert_eq!(copied.as_deref(), Some(command.as_str()));
    assert!(!copied
        .as_deref()
        .unwrap_or_default()
        .contains("DisableRealtimeProtection"));
    harness.run_steps(1);
    assert!(harness
        .state()
        .toasts
        .iter()
        .any(|toast| toast.text.contains("Copied the Defender fallback command")));

    harness.get_by_label("Cancel").click();
    harness.run_steps(2);
    assert!(!harness.state().defender_confirm_open);
}

#[cfg(windows)]
#[test]
fn defender_hub_entry_opens_confirmation_without_changing_anything() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();
    let mut app = make_app(&ctx, Vec::new());
    app.update.settings_open = false;
    app.defender_checked = true;
    app.defender_exclusion = Some(false);
    let calls = Arc::new(AtomicUsize::new(0));
    let add_calls = Arc::clone(&calls);
    app.defender_adder = Arc::new(move |_| {
        add_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });

    let mut harness = harness(app);
    harness.run_steps(2);
    open_defender_from_hub(&mut harness);
    assert!(harness.state().defender_confirm_open);
    assert!(!harness.state().hub_open);
    harness.get_by_label("Add exclusion");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    harness.get_by_label("Cancel").click();
    harness.run_steps(2);
    assert!(!harness.state().defender_confirm_open);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn themed_buttons_show_hover_and_focus_feedback_inside_their_whole_rect() {
    let _guard = serial();
    let _scratch = scratch();
    let id = "button-states";
    let dir = server_dir(id);
    let mut app = make_app(
        &egui::Context::default(),
        vec![server_config(id, "Button States", &dir)],
    );
    app.show_server_list = true;
    let mut view = harness(app);
    view.run_steps(2);
    let rect = bounds(&view, "Server Assistant");
    let (x0, y0, x1, y1) = rect;
    let center = egui::pos2((x0 + x1) / 2.0, (y0 + y1) / 2.0);

    // Rest: pointer away from the button.
    view.input_mut()
        .events
        .push(egui::Event::PointerMoved(egui::pos2(2.0, 2.0)));
    view.run_steps(2);
    let rest = render(&mut view);

    // Hover: the state layer covers the entire button rectangle, including
    // points a few pixels inside every edge.
    view.input_mut()
        .events
        .push(egui::Event::PointerMoved(center));
    view.run_steps(2);
    let hovered = render(&mut view);
    let changed = differing_pixels_in_rect(&rest, &hovered, rect);
    assert!(
        changed > 200,
        "hover must visibly change the button: only {changed} pixels changed"
    );
    for (name, x, y) in [
        ("left", x0 + 3.0, center.y),
        ("right", x1 - 3.0, center.y),
        ("top", center.x, y0 + 3.0),
        ("bottom", center.x, y1 - 3.0),
    ] {
        let px = x.round() as u32;
        let py = y.round() as u32;
        assert_ne!(
            rest.get_pixel(px, py),
            hovered.get_pixel(px, py),
            "hover feedback must reach the {name} edge of the button, not stop at a dead margin"
        );
    }

    // Focus: keyboard focus draws an accent ring over the same rectangle.
    view.input_mut()
        .events
        .push(egui::Event::PointerMoved(egui::pos2(2.0, 2.0)));
    view.get_by_label("Server Assistant").focus();
    view.run_steps(2);
    let focused = render(&mut view);
    assert!(
        differing_pixels_in_rect(&rest, &focused, rect) > 100,
        "focus must visibly change the button"
    );
    assert!(
        colour_count_in_rect(&focused, theme::accent(), rect) >= 50,
        "a focused button must show its accent focus ring"
    );
    view.press_key(egui::Key::Enter);
    view.run_steps(2);
    assert!(
        view.state().wizard.open,
        "a focused button must activate from the keyboard"
    );

    // A click two pixels inside the bottom-right corner must still activate the
    // button: the whole visible rectangle is one target.
    let mut app = make_app(
        &egui::Context::default(),
        vec![server_config(id, "Button States", &dir)],
    );
    app.show_server_list = true;
    let mut edge = harness(app);
    edge.run_steps(2);
    let rect = bounds(&edge, "Server Assistant");
    let corner = egui::pos2(rect.2 - 2.0, rect.3 - 2.0);
    pointer_click(&mut edge, corner, egui::PointerButton::Primary);
    edge.run_steps(2);
    assert!(
        edge.state().wizard.open,
        "the bottom-right edge of the button must be clickable"
    );
}

fn differing_pixels_in_rect(
    before: &image::RgbaImage,
    after: &image::RgbaImage,
    rect: Bounds,
) -> usize {
    let x0 = rect.0.floor().max(0.0) as u32;
    let y0 = rect.1.floor().max(0.0) as u32;
    let x1 = rect.2.ceil().min(before.width() as f32) as u32;
    let y1 = rect.3.ceil().min(before.height() as f32) as u32;
    let mut count = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            if before.get_pixel(x, y) != after.get_pixel(x, y) {
                count += 1;
            }
        }
    }
    count
}

#[test]
fn heartbeat_reports_only_servers_in_the_running_state() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();
    let alpha = server_dir("heartbeat-alpha");
    let beta = server_dir("heartbeat-beta");
    let gamma = server_dir("heartbeat-gamma");
    let mut app = make_app(
        &ctx,
        vec![
            server_config("alpha", "Alpha", &alpha),
            server_config("beta", "Beta", &beta),
            server_config("gamma", "Gamma", &gamma),
        ],
    );
    let set_status = |app: &mut App, id: &str, status: Status| {
        let runtime = app.runtime(id);
        runtime.shared.lock().status = status;
        runtime.cache.status = status;
    };

    set_status(&mut app, "alpha", Status::Running);
    set_status(&mut app, "beta", Status::Starting);
    set_status(&mut app, "gamma", Status::Stopped);
    app.tick(&ctx);
    assert_eq!(
        app.heartbeat.running_servers(),
        1,
        "only the Running server counts; Starting and Stopped do not"
    );

    set_status(&mut app, "beta", Status::Running);
    app.tick(&ctx);
    assert_eq!(app.heartbeat.running_servers(), 2);

    set_status(&mut app, "alpha", Status::Stopping);
    app.tick(&ctx);
    assert_eq!(
        app.heartbeat.running_servers(),
        1,
        "a stopping server is no longer Running"
    );

    set_status(&mut app, "beta", Status::Stopped);
    app.tick(&ctx);
    assert_eq!(
        app.heartbeat.running_servers(),
        0,
        "an open app with no running server reports zero"
    );
}

fn dialog_focus(harness: &Harness<'_, App>) -> Option<egui::Id> {
    harness.ctx.memory(|memory| memory.focused())
}

fn focus_main_opener(harness: &mut Harness<'_, App>) -> egui::Id {
    harness.run_steps(2);
    harness.get_by_label("Crafthost settings").focus();
    harness.run_steps(2);
    dialog_focus(harness).expect("the main opener must be focused")
}

fn expect_dialog_keyboard(
    harness: &mut Harness<'_, App>,
    opener: egui::Id,
    label: &str,
    is_open: impl Fn(&App) -> bool,
    close_with_enter: bool,
) {
    harness.run_steps(2);
    assert!(is_open(harness.state()), "{label} should be open");
    let inside = dialog_focus(harness)
        .unwrap_or_else(|| panic!("{label} opened without a focusable element"));
    assert_ne!(
        inside, opener,
        "{label} must move focus from the opener into the dialog"
    );
    if close_with_enter {
        harness.press_key(egui::Key::Enter);
    } else {
        harness.press_key(egui::Key::Tab);
        harness.run_steps(2);
        assert_ne!(
            dialog_focus(harness),
            Some(inside),
            "{label} must let Tab move focus instead of trapping it"
        );
        harness.press_key(egui::Key::Escape);
    }
    harness.run_steps(3);
    assert!(
        !is_open(harness.state()),
        "{label} should close on {}",
        if close_with_enter { "Enter" } else { "Escape" }
    );
    assert_eq!(
        dialog_focus(harness),
        Some(opener),
        "{label} should return focus to the control that opened it"
    );
}

#[test]
fn every_dialog_kind_closes_by_keyboard_and_returns_focus() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();
    let id = "dialog-keyboard";
    let dir = server_dir(id);
    let mut app = make_app(&ctx, vec![server_config(id, "Dialog Keyboard", &dir)]);
    app.selected = Some(id.to_string());
    app.show_server_list = false;
    let mut harness = harness(app);
    let opener = focus_main_opener(&mut harness);

    // Overlays opened from Settings and the title bar.
    harness.state_mut().update.settings_open = true;
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "Crafthost settings",
        |app| app.update.settings_open,
        true,
    );

    harness.state_mut().feedback.open = true;
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "Feedback",
        |app| app.feedback.open,
        true,
    );

    harness.state_mut().startup.whats_new_open = true;
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "What's new",
        |app| app.startup.whats_new_open,
        true,
    );

    harness.state_mut().hub_open = true;
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "Crafthost Hub",
        |app| app.hub_open,
        true,
    );

    harness.state_mut().java_runtimes_open = true;
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "Java runtimes",
        |app| app.java_runtimes_open,
        true,
    );

    harness.state_mut().nodes_ui.open = true;
    expect_dialog_keyboard(&mut harness, opener, "Nodes", |app| app.nodes_ui.open, true);

    harness.state_mut().users_ui.open = true;
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "Users & access",
        |app| app.users_ui.open,
        false,
    );

    harness.state_mut().users_ui.audit_open = true;
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "Audit log",
        |app| app.users_ui.open || app.users_ui.audit_open,
        false,
    );

    // Server creation and setup dialogs.
    harness.state_mut().wizard.open = true;
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "Server Assistant",
        |app| app.wizard.open,
        false,
    );

    harness.state_mut().new.open = true;
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "New Minecraft server",
        |app| app.new.open,
        false,
    );

    harness.state_mut().java_setup.open = true;
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "Install Java runtime",
        |app| app.java_setup.open,
        false,
    );

    harness.state_mut().playit.setup.open = true;
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "playit.gg setup",
        |app| app.playit.setup.open,
        true,
    );

    harness.state_mut().import_menu = true;
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "Import Minecraft world",
        |app| app.import_menu,
        true,
    );

    harness.state_mut().import_pick = Some(crafthost::app::ImportPickUi {
        path: dir.clone(),
        worlds: vec![crafthost::world_import::WorldSource {
            picked: dir.clone(),
            kind: crafthost::world_import::WorldKind::Folder(dir.clone()),
            folder_name: "world".to_string(),
            level_name: "World".to_string(),
            version: Some("1.21.4".to_string()),
            size_bytes: 42,
            modified: None,
            origin: "test".to_string(),
        }],
        selected: 0,
    });
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "Choose a world",
        |app| app.import_pick.is_some(),
        false,
    );

    harness.state_mut().show_migration = true;
    harness.state_mut().migration_server = Some(id.to_string());
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "Switch server software",
        |app| app.show_migration,
        true,
    );

    harness.state_mut().show_switch_report = true;
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "Switch report",
        |app| app.show_switch_report,
        true,
    );

    harness.state_mut().show_presets = true;
    harness.state_mut().preset_server = Some(id.to_string());
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "Server presets",
        |app| app.show_presets,
        true,
    );

    harness.state_mut().show_multiworld = true;
    harness.state_mut().multiworld_server = Some(id.to_string());
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "Multiworld setup",
        |app| app.show_multiworld,
        true,
    );

    // Confirmations and delete/restore dialogs.
    harness.state_mut().eula_prompt = Some(id.to_string());
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "Minecraft EULA",
        |app| app.eula_prompt.is_some(),
        false,
    );

    harness.state_mut().show_remove = Some(id.to_string());
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "Delete server",
        |app| app.show_remove.is_some(),
        false,
    );

    harness
        .state_mut()
        .server_ui
        .entry(id.to_string())
        .or_default()
        .confirm_restore = Some(dir.join("backups/backup.zip"));
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "Restore backup",
        |app| {
            app.server_ui
                .get("dialog-keyboard")
                .is_some_and(|state| state.confirm_restore.is_some())
        },
        false,
    );

    harness
        .state_mut()
        .server_ui
        .entry(id.to_string())
        .or_default()
        .confirm_backup_delete = Some(dir.join("backups/old.zip"));
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "Delete backup",
        |app| {
            app.server_ui
                .get("dialog-keyboard")
                .is_some_and(|state| state.confirm_backup_delete.is_some())
        },
        false,
    );

    harness
        .state_mut()
        .restore_failures
        .push(crafthost::app::RestoreFailure {
            archive: "broken.zip".to_string(),
            detail: "The archive could not be read.".to_string(),
        });
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "Restore failed",
        |app| !app.restore_failures.is_empty(),
        true,
    );

    harness.state_mut().firewall_prompt = Some(crafthost::app::FirewallPrompt {
        server_id: id.to_string(),
        java: "java".to_string(),
    });
    expect_dialog_keyboard(
        &mut harness,
        opener,
        "Windows Firewall",
        |app| app.firewall_prompt.is_some(),
        false,
    );

    #[cfg(windows)]
    {
        harness.state_mut().defender_confirm_open = true;
        expect_dialog_keyboard(
            &mut harness,
            opener,
            "Fix Windows Defender warning",
            |app| app.defender_confirm_open,
            false,
        );
    }

    // The server still exists after only closing its confirmation dialogs.
    assert!(harness.state().cfg.find(id).is_some());
}

#[test]
fn enter_accepts_terms_and_nested_notes_return_focus_to_settings() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = settled_ctx();

    let mut cfg = startup_config(crafthost::version::VERSION);
    cfg.accepted_terms_version.clear();
    cfg.accepted_terms_hash.clear();
    cfg.accepted_privacy_hash.clear();
    let mut terms = harness(startup_app(&ctx, cfg));
    terms.run_steps(2);
    assert!(terms.state().startup.terms_open);
    let focused = dialog_focus(&terms).expect("Terms must open with Accept focused");
    assert_ne!(focused, egui::Id::NULL);
    terms.press_key(egui::Key::Enter);
    terms.run_steps(3);
    assert!(!terms.state().startup.terms_open);
    assert_eq!(
        AppConfig::load().accepted_terms_version,
        crafthost::version::VERSION
    );
    drop(terms);

    let id = "nested-notes-focus";
    let dir = server_dir(id);
    let mut app = make_app(&ctx, vec![server_config(id, "Nested Notes", &dir)]);
    app.update.settings_open = true;
    let mut view = harness(app);
    view.run_steps(2);
    view.get_by_label("What's new").focus();
    view.run_steps(2);
    let chip = dialog_focus(&view).expect("settings chip focused");
    view.state_mut().open_whats_new();
    view.run_steps(2);
    assert!(view.state().startup.whats_new_open);
    assert_ne!(dialog_focus(&view), Some(chip));
    view.press_key(egui::Key::Escape);
    view.run_steps(3);
    assert!(!view.state().startup.whats_new_open);
    assert!(view.state().update.settings_open, "settings stay open");
    assert_eq!(
        dialog_focus(&view),
        Some(chip),
        "closing the notes returns focus to the settings chip"
    );
}

#[test]
fn main_computer_shows_pairing_code_countdown_copy_and_new_code() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![]);
    app.identity_persisted = false;
    app.open_nodes();
    assert!(app.create_node_pairing_code().is_ok());
    let offer = app.nodes_ui.pairing_offer.clone().expect("offer stored");
    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(harness.query_by_label("Pair a node").is_some());
    assert!(harness.query_by_label(&offer.display_code()).is_some());

    // Headless xvfb renders slower than a desktop, so accept any remaining
    // time inside the 10-minute lifetime instead of one exact second.
    let countdown = (0..=crafthost::node::PAIRING_TTL_SECS).any(|remaining| {
        harness
            .query_by_label(&format!(
                "Expires in {}:{:02}",
                remaining / 60,
                remaining % 60
            ))
            .is_some()
    });
    assert!(countdown, "countdown is shown");
    assert!(harness
        .query_by_label("Active. Enter this code on the node device now.")
        .is_some());
    harness.get_by_label("Copy code").click();
    harness.run_steps(2);
    assert!(harness.query_by_label("Pairing code copied.").is_some());
    harness.get_by_label("New code").click();
    harness.run_steps(2);
    let newest = harness
        .state()
        .nodes_ui
        .pairing_offer
        .clone()
        .expect("new code");
    assert_ne!(newest.code, offer.code);
    assert!(harness.query_by_label(&newest.display_code()).is_some());
}

#[test]
fn connect_as_node_screen_has_code_field_and_clear_wrong_code_message() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![]);
    app.identity_persisted = false;
    app.open_node_connect();
    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(harness.query_by_label("Connect as node").is_some());
    assert!(harness.query_by_label("Pairing code").is_some());
    assert!(harness.query_by_label("Device name").is_some());
    assert!(harness.query_by_label("Connect").is_some());
    harness.state_mut().node_connect.code = "nope".to_string();
    harness.run_steps(2);
    harness.get_by_label("Connect").click();
    harness.run_steps(2);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        harness.state_mut().poll_node_connect();
        if harness.state().node_connect.error.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let error = harness
        .state()
        .node_connect
        .error
        .clone()
        .expect("wrong code message");
    assert!(error.contains("8 characters"), "{error}");
    harness.run_steps(2);
    assert!(harness.state().node_connect.open);
    assert!(harness.state().node_agent.is_none());
}

#[test]
fn connect_as_node_offers_manual_setup_with_token() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![]);
    app.identity_persisted = false;
    app.open_node_connect();
    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(
        harness.query_by_label("Set up by hand").is_some(),
        "the connect dialog must offer manual setup"
    );
    harness.get_by_label("Set up by hand").click();
    harness.run_steps(2);
    assert!(harness.query_by_label("Main computer address").is_some());
    assert!(harness.query_by_label("Node token").is_some());
    assert!(harness.query_by_label("Connect with token").is_some());
}

#[test]
fn winter_theme_is_forced_and_has_no_appearance_choice() {
    let _guard = serial();
    let _scratch = scratch();
    let show = std::env::var_os("CRAFTHOST_WINTER_SHOTS").is_some();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, Vec::new());
    theme::set_theme_date_override(Some(chrono::NaiveDate::from_ymd_opt(2026, 12, 24).unwrap()));
    let mut start = harness(app);
    start.run_steps(2);
    assert_eq!(theme::scheme(), theme::ColorScheme::Winter);
    assert_eq!(theme::accent(), theme::WINTER.accent);
    if show {
        snapshot_only(&mut start, "winter-01-empty-state");
    }
    start.get_by_label("+ New server").click();
    start.run_steps(2);
    if show {
        snapshot_only(&mut start, "winter-02-new-server-dialog");
    }
    start.press_key(egui::Key::Escape);
    start.run_steps(2);
    drop(start);

    let dir = server_dir("winter-theme");
    let mut app = make_app(
        &ctx,
        vec![server_config("winter-theme", "Winter SMP", &dir)],
    );
    theme::set_theme_date_override(Some(chrono::NaiveDate::from_ymd_opt(2026, 12, 24).unwrap()));
    app.update.settings_open = true;
    let mut settings = harness(app);
    settings.run_steps(2);
    settings.get_by_label("Winter is active from 24 December to 5 January.");
    assert!(settings.query_by_label("Amber").is_none());
    assert!(settings.query_by_label("Classic").is_none());
    if show {
        snapshot_only(&mut settings, "winter-03-settings");
    }
    theme::set_theme_date_override(None);
}

#[test]
fn pride_theme_is_automatic_can_be_turned_off_and_returns_to_classic() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    theme::set_theme_date_override(Some(chrono::NaiveDate::from_ymd_opt(2026, 6, 15).unwrap()));
    app.update.settings_open = true;
    let mut harness = harness(app);
    harness.run_steps(2);
    assert_eq!(theme::scheme(), theme::ColorScheme::Pride);
    assert_eq!(theme::accent(), theme::PRIDE.accent);
    harness.get_by_label("Pride Month is active in June.");

    harness.get_by_label("Classic").click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().cfg.color_scheme,
        theme::ColorScheme::Classic
    );
    assert!(harness
        .state()
        .cfg
        .disabled_auto_themes
        .contains(&theme::ColorScheme::Pride));
    assert_eq!(theme::scheme(), theme::ColorScheme::Classic);
    assert_eq!(theme::accent(), theme::CLASSIC.accent);
    harness.get_by_label("Pride Month is turned off for its period.");

    harness.get_by_label("Use Pride Month").click();
    harness.run_steps(2);
    assert!(harness.state().cfg.disabled_auto_themes.is_empty());
    assert_eq!(theme::scheme(), theme::ColorScheme::Pride);

    theme::set_theme_date_override(Some(chrono::NaiveDate::from_ymd_opt(2026, 7, 1).unwrap()));
    harness.run_steps(2);
    assert_eq!(theme::scheme(), theme::ColorScheme::Classic);
    assert_eq!(theme::accent(), theme::CLASSIC.accent);
    theme::set_theme_date_override(None);
}

#[test]
fn halloween_theme_is_active_only_on_31_october() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let app = make_app(&ctx, Vec::new());
    theme::set_theme_date_override(Some(chrono::NaiveDate::from_ymd_opt(2026, 10, 30).unwrap()));
    let mut harness = harness(app);
    harness.run_steps(2);
    assert_eq!(theme::scheme(), theme::ColorScheme::Amber);
    theme::set_theme_date_override(Some(chrono::NaiveDate::from_ymd_opt(2026, 10, 31).unwrap()));
    harness.run_steps(2);
    assert_eq!(theme::scheme(), theme::ColorScheme::Halloween);
    theme::set_theme_date_override(Some(chrono::NaiveDate::from_ymd_opt(2026, 11, 1).unwrap()));
    harness.run_steps(2);
    assert_eq!(theme::scheme(), theme::ColorScheme::Amber);
    theme::set_theme_date_override(None);
}

#[test]
fn automatic_theme_master_switch_and_individual_switches_work_in_settings() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    theme::set_theme_date_override(Some(chrono::NaiveDate::from_ymd_opt(2026, 6, 15).unwrap()));
    app.update.settings_open = true;
    let mut harness = harness(app);
    harness.run_steps(2);
    assert_eq!(theme::scheme(), theme::ColorScheme::Pride);
    assert!(harness.state().cfg.auto_themes.0);

    // Individual switch: turn Pride Month off and on again.
    harness.get_by_label("Pride Month").click();
    harness.run_steps(2);
    assert!(harness
        .state()
        .cfg
        .disabled_auto_themes
        .contains(&theme::ColorScheme::Pride));
    assert_eq!(theme::scheme(), theme::ColorScheme::Amber);
    harness.get_by_label("Pride Month").click();
    harness.run_steps(2);
    assert!(!harness
        .state()
        .cfg
        .disabled_auto_themes
        .contains(&theme::ColorScheme::Pride));
    assert_eq!(theme::scheme(), theme::ColorScheme::Pride);

    // An inactive season can be switched off in advance.
    harness.get_by_label("Easter").click();
    harness.run_steps(2);
    assert!(harness
        .state()
        .cfg
        .disabled_auto_themes
        .contains(&theme::ColorScheme::Easter));
    assert_eq!(theme::scheme(), theme::ColorScheme::Pride);

    // Master switch off: only the saved scheme shows.
    harness.get_by_label("Automatic themes").click();
    harness.run_steps(2);
    assert!(!harness.state().cfg.auto_themes.0);
    assert_eq!(theme::scheme(), theme::ColorScheme::Amber);

    // Forced winter still applies while the master switch is off.
    theme::set_theme_date_override(Some(chrono::NaiveDate::from_ymd_opt(2026, 12, 24).unwrap()));
    harness.run_steps(2);
    assert_eq!(theme::scheme(), theme::ColorScheme::Winter);
    theme::set_theme_date_override(Some(chrono::NaiveDate::from_ymd_opt(2026, 6, 15).unwrap()));
    harness.run_steps(2);
    assert_eq!(theme::scheme(), theme::ColorScheme::Amber);

    // Master switch on again: the active theme returns, disabled ones stay off.
    harness.get_by_label("Automatic themes").click();
    harness.run_steps(2);
    assert!(harness.state().cfg.auto_themes.0);
    assert_eq!(theme::scheme(), theme::ColorScheme::Pride);
    theme::set_theme_date_override(None);
}

#[test]
fn update_channel_switches_to_beta_and_shows_beta_controls() {
    let _guard = serial();
    let _scratch = scratch();
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, Vec::new());
    assert_eq!(app.update.channel, update::Channel::Stable);

    let dir = server_dir("beta-channel");
    let mut settings_app = make_app(&ctx, vec![server_config("beta", "Beta SMP", &dir)]);
    settings_app.update.settings_open = true;
    let mut harness = harness(settings_app);
    harness.run_steps(2);
    assert!(harness.query_by_label("Update channel").is_some());
    assert_eq!(
        harness.query_all_by_label("Stable").count(),
        1,
        "the settings must offer the Stable channel"
    );
    let beta_labels = harness.query_all_by_label("Beta").count();
    if crafthost::version::is_prerelease() {
        assert!(
            beta_labels >= 2,
            "a beta build must show its Beta badge and the Beta channel button, found {beta_labels}"
        );
    } else {
        assert!(beta_labels >= 1, "the settings must offer the Beta channel");
    }
    let show = std::env::var_os("CRAFTHOST_WINTER_SHOTS").is_some();
    if show {
        snapshot_only(&mut harness, "beta-01-settings-stable");
    }
    harness
        .get_by_role_and_label(egui::accesskit::Role::Button, "Beta")
        .click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().update.channel,
        update::Channel::Beta,
        "the Beta channel button must switch the update channel"
    );
    if show {
        snapshot_only(&mut harness, "beta-02-settings-beta");
    }
    drop(harness);

    let hash = "b".repeat(64);
    let body = format!(
        r#"{{
            "version": "9.9.9-beta.2",
            "download_url": "https://example.com/Crafthost.exe",
            "sha256": "{hash}",
            "size": 1234,
            "notes": "Beta build."
        }}"#
    );
    let (url, server) = serve_update(body.into_bytes(), "application/json");
    app.update_manifest_url = url;
    app.set_update_channel(update::Channel::Beta);
    assert_eq!(app.update.channel, update::Channel::Beta);
    assert_eq!(
        update::load_preferences().channel,
        update::Channel::Beta,
        "the channel choice must survive a restart"
    );
    assert_eq!(
        AppConfig::load().update_channel,
        Some(update::Channel::Beta),
        "the channel is stored in the shared panel settings, so the web panel sees the same choice"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.update.found.is_none() {
        app.tick(&ctx);
        assert!(
            Instant::now() < deadline,
            "beta channel check did not finish: {:?}",
            app.update.error
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        app.update.found.as_ref().map(|item| item.version.as_str()),
        Some("9.9.9-beta.2")
    );
    server.join().unwrap();
    update::save_preferences(&update::Preferences::default()).unwrap();
}

#[test]
fn long_server_names_stay_in_the_sidebar_and_server_list() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("long-server-name");
    let long_name = format!("Survival {}", "VeryLongWorldName".repeat(18));
    let mut props = Properties::load(&dir);
    props.set("level-name", &long_name);
    props.save(&dir).unwrap();
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("long-server-name", &long_name, &dir)],
    );
    app.show_server_list = true;
    let mut harness = harness(app);
    harness.run_steps(2);
    assert!(
        harness
            .query_by_label(&format!("Open {long_name}"))
            .is_some(),
        "a long server name must still be reachable in the server list"
    );
    harness.run_steps(1);
}

#[test]
fn same_version_with_a_higher_build_is_offered_to_the_app() {
    let _guard = serial();
    let _scratch = scratch();
    let dir = server_dir("same-version-build");
    let ctx = egui::Context::default();
    let mut app = make_app(
        &ctx,
        vec![server_config("same-version-build", "Updater", &dir)],
    );
    let hash = "a".repeat(64);
    let body = format!(
        r#"{{
            "version": "{}",
            "build": 3,
            "download_url": "https://example.com/Crafthost.exe",
            "sha256": "{hash}",
            "size": 1234,
            "notes": "Same version, higher build."
        }}"#,
        crafthost::update::CURRENT_VERSION
    );
    let (url, server) = serve_update(body.into_bytes(), "application/json");
    app.update_manifest_url = url;
    app.check_for_updates(true);
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.update.found.is_none() {
        app.tick(&ctx);
        assert!(
            Instant::now() < deadline,
            "same-version build check did not finish: {:?}",
            app.update.error
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let found = app.update.found.as_ref().expect("same-version update");
    assert_eq!(found.version, crafthost::update::CURRENT_VERSION);
    assert!(found.build > crafthost::version::current_build());
    server.join().unwrap();
}

#[test]
fn crash_records_one_in_app_notification_and_auto_restart_adds_a_second() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("notify-crash");
    let mut cfg = server_config("notify-crash", "Notify Crash Server", &dir);
    cfg.auto_restart = true;
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    {
        let runtime = app.runtime("notify-crash");
        let mut inner = runtime.shared.lock();
        inner.status = Status::Stopped;
        inner.crashed = true;
        inner.user_stopped = false;
        inner.exit_note = Some("boom".to_string());
    }
    {
        let runtime = app.runtimes.get_mut("notify-crash").unwrap();
        runtime.cache.crashed = true;
    }

    let mut harness = harness(app);
    harness.run_steps(3);
    let state = harness.state();
    let crash_entries: Vec<_> = state
        .cfg
        .notification_log
        .iter()
        .filter(|entry| entry.kind == crafthost::notify::NotificationKind::Crash)
        .collect();
    assert_eq!(
        crash_entries.len(),
        1,
        "one crash notification per crash episode"
    );
    assert!(crash_entries[0].title.contains("Notify Crash Server"));
    assert!(crash_entries[0].detail.contains("automatically"));
    assert!(!crash_entries[0].read);
    assert!(state.server_ui.get("notify-crash").unwrap().crash_notified);

    // Further frames while the crash stays pending must not repeat the entry.
    harness.run_steps(3);
    assert_eq!(
        harness
            .state()
            .cfg
            .notification_log
            .iter()
            .filter(|entry| entry.kind == crafthost::notify::NotificationKind::Crash)
            .count(),
        1
    );

    // The due automatic restart records its own entry.
    harness
        .state_mut()
        .server_ui
        .get_mut("notify-crash")
        .unwrap()
        .restart_at = Some(0.0);
    harness.run_steps(3);
    assert!(harness
        .state()
        .cfg
        .notification_log
        .iter()
        .any(|entry| entry.kind == crafthost::notify::NotificationKind::Restart));

    // The dialog renders the entries when opened.
    harness.state_mut().notifications_open = true;
    harness.run_steps(2);
    assert!(harness.state().notifications_open);
}

#[test]
fn dashboard_shows_server_update_notice() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("update-notice");
    let cfg = server_config("update", "Update Notice Server", &dir);
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    app.server_updates.insert(
        "update".to_string(),
        crafthost::server_update::ServerUpdateInfo {
            available: true,
            kind: "build".to_string(),
            software: "Paper".to_string(),
            current_version: "1.21.4".to_string(),
            latest_version: "1.21.4".to_string(),
            current_build: Some(100),
            latest_build: Some(200),
            summary: "A newer Paper build is available: build 200.".to_string(),
            message: String::new(),
        },
    );
    app.tab = Tab::Dashboard;
    let mut harness = harness(app);
    harness.run_steps(3);
    assert!(harness.state().server_updates.contains_key("update"));
}

#[test]
fn desktop_move_server_checks_and_dialog_render() {
    let _guard = serial();
    let _scratch = scratch();

    let dir = server_dir("move-check");
    let cfg = server_config("move", "Move Check", &dir);
    let ctx = egui::Context::default();
    let mut app = make_app(&ctx, vec![cfg]);
    let same = app.move_server_to_node("move", "", "/srv/x").unwrap_err();
    assert!(same.contains("already runs on this node"), "{same}");
    let bad_folder = app
        .move_server_to_node("move", "node-1", "relative/path")
        .unwrap_err();
    assert!(bad_folder.contains("full folder path"), "{bad_folder}");
    app.move_server_ui.open("move");
    let mut harness = harness(app);
    harness.run_steps(3);
    assert!(harness.state().move_server_ui.server_id.is_some());
}
