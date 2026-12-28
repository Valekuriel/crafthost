//! CLI parsing, output and exit-code tests against scratch server folders.

use std::ffi::OsString;
use std::fs;
use std::io::{Cursor, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crafthost::audit;
use crafthost::cli::{parse_args, run_with, run_with_identity_input, Command};
use crafthost::model::{AppConfig, ServerConfig};
use crafthost::users::{self, Role, ServerShare, ShareLevel, UserStore};

static NEXT: AtomicU64 = AtomicU64::new(0);

/// Every command in this test binary works on scratch data, never on the real
/// app data folder. Some commands save settings or switch reports through the
/// normal app paths, so point `CRAFTHOST_DATA_DIR` at one scratch root before
/// the first command runs. The root lives for the whole test process because
/// the variable is shared by all tests in it.
fn data_root() -> &'static Path {
    static ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("crafthost-cli-data-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        std::env::set_var("CRAFTHOST_DATA_DIR", &dir);
        dir
    })
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let _ = data_root();
        let serial = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("crafthost-cli-{}-{serial}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn server(name: &str, dir: &Path, port: u16) -> ServerConfig {
    let mut config = ServerConfig::new(name, dir.to_path_buf());
    config.version = "1.21.4".to_string();
    config.software = "Paper".to_string();
    config.memory_max_mb = 4096;
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("server.properties"),
        format!("server-port={port}\nmotd=Test\n"),
    )
    .unwrap();
    config
}

fn run(args: &[&str], config: AppConfig) -> (i32, String, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_with(&args, config, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

fn normalized(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn run_probes(
    args: &[&str],
    config: AppConfig,
    probes: crafthost::cli::CreateProbes,
) -> (i32, String, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = crafthost::cli::run_with_probes(&args, config, probes, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

fn run_identity(
    args: &[&str],
    config: AppConfig,
    data_dir: &Path,
    input: &str,
) -> (i32, String, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let mut reader = Cursor::new(input.as_bytes().to_vec());
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_with_identity_input(&args, config, data_dir, &mut reader, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn cli_single_passwordless_owner_runs_without_login() {
    let data = Scratch::new();
    let servers = Scratch::new();
    let store = UserStore::bootstrap_local();
    let owner_id = store.users[0].id.clone();
    store.save_to(&data.0).unwrap();
    let mut config = AppConfig::default();
    let mut only = server("Solo", &servers.0.join("solo"), 25570);
    only.owner = owner_id;
    config.servers.push(only);

    let (code, out, err) = run_identity(&["list"], config.clone(), &data.0, "");
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Solo"), "{out}");
    assert!(
        users::load_cli_session(&data.0).is_none(),
        "automatic owner access must not need a saved CLI session"
    );
    let (code, out, err) = run_identity(&["status", "solo"], config, &data.0, "");
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Name: Solo"), "{out}");
}

#[test]
fn cli_login_policy_keeps_sessions_separate_and_enforces_shares() {
    let data = Scratch::new();
    let servers = Scratch::new();
    let mut store = UserStore::bootstrap_local();
    let owner_id = store.users[0].id.clone();
    let owner_name = store.users[0].username.clone();
    let alice = store
        .add_user("alice", Role::User, "alice-pass-123")
        .unwrap();
    let alice_id = alice.id.clone();
    store.save_to(&data.0).unwrap();
    users::save_session(&data.0, &alice_id).unwrap();

    let mut config = AppConfig::default();
    let mut shared = server("Shared", &servers.0.join("shared"), 25570);
    shared.id = "cli-test-shared".to_string();
    shared.owner = owner_id.clone();
    let shared_id = shared.id.clone();
    let mut private = server("Private", &servers.0.join("private"), 25571);
    private.id = "cli-test-private".to_string();
    private.owner = owner_id;
    config.servers.push(shared);
    config.servers.push(private);
    config.shares.push(ServerShare {
        server_id: shared_id,
        user_id: alice_id.clone(),
        access: ShareLevel::View,
    });
    fs::create_dir_all(servers.0.join("shared").join("logs")).unwrap();
    fs::write(
        servers.0.join("shared").join("logs").join("latest.log"),
        "hello from shared\n",
    )
    .unwrap();

    let (code, _, err) = run_identity(&["list"], config.clone(), &data.0, "");
    assert_eq!(code, 1);
    assert!(err.contains("not signed in"), "{err}");
    assert!(err.contains("crafthost login"), "{err}");

    let (code, _, err) = run_identity(
        &["login", "alice"],
        config.clone(),
        &data.0,
        "wrong-password\n",
    );
    assert_eq!(code, 1);
    assert!(err.contains("wrong user name or password"), "{err}");
    assert!(users::load_cli_session(&data.0).is_none());

    let (code, out, err) = run_identity(
        &["login", "alice"],
        config.clone(),
        &data.0,
        "alice-pass-123\n",
    );
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Signed in as alice (User)."), "{out}");
    assert_eq!(
        users::load_cli_session(&data.0).as_deref(),
        Some(alice_id.as_str())
    );
    assert_eq!(
        users::load_session(&data.0).as_deref(),
        Some(alice_id.as_str()),
        "CLI login must not change the desktop session file"
    );

    let (code, out, err) = run_identity(&["list"], config.clone(), &data.0, "");
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Shared"), "{out}");
    assert!(
        !out.contains("Private"),
        "view-only list must hide unshared servers: {out}"
    );

    let (code, out, err) = run_identity(&["status", "Shared"], config.clone(), &data.0, "");
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Name: Shared"), "{out}");
    let (code, _, err) = run_identity(&["status", "Private"], config.clone(), &data.0, "");
    assert_eq!(code, 1);
    assert!(err.contains("not shared with this account"), "{err}");

    let (code, out, err) = run_identity(&["logs", "Shared"], config.clone(), &data.0, "");
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("hello from shared"), "{out}");
    let (code, _, err) = run_identity(&["logs", "Private"], config.clone(), &data.0, "");
    assert_eq!(code, 1);
    assert!(err.contains("not shared with this account"), "{err}");

    for command in ["start", "stop", "restart", "backup"] {
        let (code, _, err) = run_identity(&[command, "Shared"], config.clone(), &data.0, "");
        assert_eq!(code, 1, "{command} must fail for a view-only share");
        assert!(err.contains("only have view access"), "{command}: {err}");
    }

    let (code, out, err) = run_identity(&["logout"], config.clone(), &data.0, "");
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Signed out of the CLI."), "{out}");
    assert!(users::load_cli_session(&data.0).is_none());
    assert_eq!(
        users::load_session(&data.0).as_deref(),
        Some(alice_id.as_str()),
        "CLI logout must not sign the desktop app out"
    );
    let (code, _, err) = run_identity(&["list"], config.clone(), &data.0, "");
    assert_eq!(code, 1);
    assert!(err.contains("not signed in"), "{err}");

    let (code, out, err) = run_identity(&["login", &owner_name], config.clone(), &data.0, "\n");
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains(&format!("Signed in as {owner_name} (Owner).")),
        "{out}"
    );
    let (code, out, err) = run_identity(&["list"], config, &data.0, "");
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Shared"), "{out}");
    assert!(out.contains("Private"), "{out}");

    let audit = audit::recent_in(&data.0, 20);
    assert!(
        audit
            .iter()
            .any(|entry| entry.action == audit::action::SIGN_IN && entry.actor == "alice"),
        "CLI login must be written to the audit log"
    );
    assert!(
        audit
            .iter()
            .any(|entry| entry.action == audit::action::SIGN_OUT && entry.actor == "alice"),
        "CLI logout must be written to the audit log"
    );
}

#[test]
fn arguments_parse_to_the_documented_commands() {
    let parse = |args: &[&str]| {
        parse_args(
            &args
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>(),
        )
    };
    assert_eq!(parse(&["list"]).unwrap(), Command::List);
    assert_eq!(
        parse(&["status", "Alpha"]).unwrap(),
        Command::Status("Alpha".to_string())
    );
    assert_eq!(
        parse(&["restart", "Alpha"]).unwrap(),
        Command::Restart("Alpha".to_string())
    );
    assert_eq!(
        parse(&["backup", "Alpha"]).unwrap(),
        Command::Backup("Alpha".to_string())
    );
    assert!(matches!(
        parse(&["logs", "Alpha", "--follow"]).unwrap(),
        Command::Logs { follow: true, .. }
    ));
    assert!(matches!(
        parse(&[
            "create",
            "Alpha",
            "--software",
            "paper",
            "--version",
            "1.21.4",
            "--port",
            "25565",
            "--ram",
            "4G",
        ])
        .unwrap(),
        Command::Create(_)
    ));
    assert!(matches!(
        parse(&["completions", "powershell"]).unwrap(),
        Command::Completions(_)
    ));
    assert!(parse(&["--help"]).is_ok());
    assert!(parse(&["--version"]).is_ok());
    assert_eq!(parse(&["cli"]).unwrap(), Command::Tui);
    assert_eq!(parse(&["tui"]).unwrap(), Command::Tui);
    assert_eq!(parse(&["gui"]).unwrap(), Command::Open);
    assert_eq!(parse(&["open"]).unwrap(), Command::Open);
    assert_eq!(parse(&["login"]).unwrap(), Command::Login(None));
    assert_eq!(
        parse(&["login", "alice"]).unwrap(),
        Command::Login(Some("alice".to_string()))
    );
    assert_eq!(parse(&["logout"]).unwrap(), Command::Logout);
    assert!(parse(&["login", "alice", "extra"]).is_err());
    assert!(parse(&["logout", "extra"]).is_err());
}

#[test]
fn no_arguments_shows_help_and_each_command_and_alias_is_listed() {
    let (code, out, err) = run(&[], AppConfig::default());
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("Crafthost - Minecraft server manager"),
        "{out}"
    );
    for name in [
        "create",
        "cli",
        "tui",
        "gui",
        "open",
        "--world",
        "--pro-mode",
        "--accept-eula",
    ] {
        assert!(out.contains(name), "help must list {name}: {out}");
    }
}

#[test]
fn create_defaults_are_left_for_the_assistant_to_fill() {
    let parse = |args: &[&str]| {
        parse_args(
            &args
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>(),
        )
        .unwrap()
    };
    assert_eq!(
        parse(&["create"]),
        Command::Create(crafthost::cli::CreateOptions {
            guided: true,
            ..Default::default()
        })
    );
    assert_eq!(
        parse(&["create", "--name", "Alpha"]),
        Command::Create(crafthost::cli::CreateOptions {
            name: Some("Alpha".to_string()),
            ..Default::default()
        })
    );
    assert_eq!(
        parse(&[
            "create",
            "--name",
            "Alpha",
            "--pro-mode",
            "--accept-eula",
            "--world",
            "new",
        ]),
        Command::Create(crafthost::cli::CreateOptions {
            name: Some("Alpha".to_string()),
            world: Some("new".to_string()),
            pro_mode: true,
            accept_eula: true,
            ..Default::default()
        })
    );
}

#[test]
fn create_errors_before_any_network_or_folder_change() {
    let scratch = Scratch::new();
    let folder = scratch.0.join("empty");
    fs::create_dir_all(&folder).unwrap();

    let (code, _, err) = run(
        &[
            "create",
            "--name",
            "bad/name",
            "--dir",
            folder.to_str().unwrap(),
        ],
        AppConfig::default(),
    );
    assert_eq!(code, 1);
    assert!(err.contains("error: Use letters, digits, spaces"), "{err}");

    let (code, _, err) = run(
        &["create", "--name", "Alpha", "--port", "80"],
        AppConfig::default(),
    );
    assert_eq!(code, 2);
    assert!(err.contains("between 1024 and 65535"), "{err}");

    let (code, _, err) = run(
        &["create", "--name", "Alpha", "--software", "spigot"],
        AppConfig::default(),
    );
    assert_eq!(code, 2);
    assert!(err.contains("unsupported software: spigot"), "{err}");

    let (code, _, err) = run(&["create", "--software", "paper"], AppConfig::default());
    assert_eq!(code, 2);
    assert!(err.contains("create needs a server name"), "{err}");

    let (code, _, err) = run(
        &[
            "create",
            "--name",
            "Alpha",
            "--world",
            folder.to_str().unwrap(),
        ],
        AppConfig::default(),
    );
    assert_eq!(code, 1);
    assert!(err.contains("No level.dat was found"), "{err}");

    let (code, _, err) = run(
        &["create", "--name", "Alpha", "--ram", "200G"],
        AppConfig::default(),
    );
    assert_eq!(code, 1);
    assert!(err.contains("more memory than the computer"), "{err}");

    let occupied = scratch.0.join("occupied");
    fs::create_dir_all(&occupied).unwrap();
    fs::write(occupied.join("server.properties"), "motd=hi\n").unwrap();
    let (code, _, err) = run(
        &[
            "create",
            "--name",
            "Alpha",
            "--dir",
            occupied.to_str().unwrap(),
        ],
        AppConfig::default(),
    );
    assert_eq!(code, 1);
    assert!(err.contains("not empty"), "{err}");

    let alpha = server("Alpha", &scratch.0.join("servers").join("alpha"), 25566);
    let (code, _, err) = run(
        &[
            "create",
            "--name",
            "Alpha",
            "--dir",
            scratch.0.join("fresh").to_str().unwrap(),
        ],
        AppConfig {
            servers: vec![alpha],
            ..Default::default()
        },
    );
    assert_eq!(code, 1);
    assert!(err.contains("already named Alpha"), "{err}");
}

#[test]
fn a_busy_port_is_reported_before_the_version_download() {
    use std::net::TcpListener;

    let scratch = Scratch::new();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    if port < 1024 {
        return;
    }
    let (code, _, err) = run(
        &[
            "create",
            "--name",
            "Alpha",
            "--port",
            &port.to_string(),
            "--dir",
            scratch.0.join("server").to_str().unwrap(),
        ],
        AppConfig::default(),
    );
    assert_eq!(code, 1);
    assert!(err.contains("already in use"), "{err}");
    drop(listener);
}

#[test]
fn create_preflight_reports_a_busy_port_without_network_or_folder_changes() {
    let scratch = Scratch::new();
    let folder = scratch.0.join("busy-port-server");
    let probes = crafthost::cli::CreateProbes {
        port_free: Some(false),
        java_ready: Some(true),
        ..Default::default()
    };
    let (code, out, err) = run_probes(
        &[
            "create",
            "--name",
            "Alpha",
            "--version",
            "1.21.4",
            "--port",
            "25565",
            "--dir",
            folder.to_str().unwrap(),
            "--accept-eula",
        ],
        AppConfig::default(),
        probes,
    );
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("already in use"), "{err}");
    assert!(err.contains("hint: Use --port with a free port"), "{err}");
    assert!(
        !out.contains("Loading the Minecraft version list"),
        "preflight must stop before the network fetch: {out}"
    );
    assert!(!folder.exists(), "no server folder may be created");
}

#[test]
fn create_preflight_reports_missing_java_that_cannot_be_downloaded() {
    let scratch = Scratch::new();
    let folder = scratch.0.join("no-java-server");
    let probes = crafthost::cli::CreateProbes {
        port_free: Some(true),
        java_ready: Some(false),
        java_download_error: Some("test network offline".to_string()),
        ..Default::default()
    };
    let (code, out, err) = run_probes(
        &[
            "create",
            "--name",
            "Alpha",
            "--version",
            "1.21.4",
            "--port",
            "25565",
            "--dir",
            folder.to_str().unwrap(),
            "--accept-eula",
        ],
        AppConfig::default(),
        probes,
    );
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("Java 21"), "{err}");
    assert!(err.contains("could not be downloaded"), "{err}");
    assert!(err.contains("test network offline"), "{err}");
    assert!(err.contains("hint: Install Java 21"), "{err}");
    assert!(
        !out.contains("Loading the Minecraft version list"),
        "preflight must stop before the network fetch: {out}"
    );
    assert!(!folder.exists(), "no server folder may be created");
}

#[test]
fn create_preflight_reports_too_little_disk_space() {
    let scratch = Scratch::new();
    let folder = scratch.0.join("low-disk-server");
    let probes = crafthost::cli::CreateProbes {
        port_free: Some(true),
        java_ready: Some(true),
        disk_free_bytes: Some(200 * 1024 * 1024),
        ..Default::default()
    };
    let (code, out, err) = run_probes(
        &[
            "create",
            "--name",
            "Alpha",
            "--version",
            "1.21.4",
            "--port",
            "25565",
            "--dir",
            folder.to_str().unwrap(),
            "--accept-eula",
        ],
        AppConfig::default(),
        probes,
    );
    assert_eq!(code, 1, "{err}");
    assert!(
        err.contains("Only 200.0 MB are free on this drive"),
        "{err}"
    );
    assert!(err.contains("at least 2.0 GB"), "{err}");
    assert!(err.contains("hint: Use --dir"), "{err}");
    assert!(
        !out.contains("Loading the Minecraft version list"),
        "preflight must stop before the network fetch: {out}"
    );
    assert!(!folder.exists(), "no server folder may be created");
}

#[test]
fn list_and_status_read_a_scratch_data_folder_and_match_names_without_case() {
    let scratch = Scratch::new();
    let alpha = server("Alpha", &scratch.0.join("servers").join("alpha"), 25566);
    let config = AppConfig {
        servers: vec![alpha],
        ..Default::default()
    };

    let (code, out, err) = run(&["list"], config.clone());
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("NAME"), "{out}");
    assert!(out.contains("Alpha"), "{out}");
    assert!(out.contains("Offline"), "{out}");
    assert!(out.contains("Paper"), "{out}");
    assert!(out.contains("25566"), "{out}");

    let (code, out, err) = run(&["status", "aLpHa"], config);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Name: Alpha"), "{out}");
    assert!(out.contains("State: Offline"), "{out}");
    assert!(out.contains("Port: 25566"), "{out}");
    assert!(out.contains("Software: Paper 1.21.4"), "{out}");
}

#[test]
fn server_names_match_unicode_case_too() {
    let scratch = Scratch::new();
    let server = server("Älpha", &scratch.0.join("servers").join("alpha"), 25567);
    let config = AppConfig {
        servers: vec![server],
        ..Default::default()
    };

    let (code, out, err) = run(&["status", "äLPHA"], config);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Name: Älpha"), "{out}");
}

#[test]
fn logs_print_the_latest_log_from_the_temp_folder() {
    let scratch = Scratch::new();
    let alpha = server("Alpha", &scratch.0.join("servers").join("alpha"), 25566);
    let log_dir = alpha.dir.join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    fs::write(
        log_dir.join("latest.log"),
        "[12:00:00] [Server thread/INFO]: Starting minecraft server\n\
         [12:00:01] [Server thread/INFO]: Done (1.2s)!\n",
    )
    .unwrap();
    let config = AppConfig {
        servers: vec![alpha],
        ..Default::default()
    };

    let (code, out, err) = run(&["logs", "alpha"], config);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Done (1.2s)!"), "{out}");
    assert!(!out.contains("Crash found:"), "{out}");
}

#[test]
fn logs_explain_a_crash_in_plain_language() {
    let scratch = Scratch::new();
    let alpha = server("Alpha", &scratch.0.join("servers").join("alpha"), 25566);
    let log_dir = alpha.dir.join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    fs::write(
        log_dir.join("latest.log"),
        "[12:00:00] [Server thread/ERROR]: java.lang.OutOfMemoryError: Java heap space\n",
    )
    .unwrap();
    let config = AppConfig {
        servers: vec![alpha],
        ..Default::default()
    };

    let (code, out, err) = run(&["logs", "alpha"], config);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("Crash found: The server ran out of memory."),
        "{out}"
    );
    assert!(
        out.contains("What happened: Minecraft did not have enough memory"),
        "{out}"
    );
    assert!(
        out.contains("What to do: Open Settings and raise Memory"),
        "{out}"
    );
}

#[test]
fn exit_codes_are_zero_for_success_one_for_operation_errors_and_two_for_usage() {
    let scratch = Scratch::new();
    let alpha = server("Alpha", &scratch.0.join("servers").join("alpha"), 25566);
    let config = AppConfig {
        servers: vec![alpha],
        ..Default::default()
    };

    assert_eq!(run(&["--help"], config.clone()).0, 0);
    assert_eq!(run(&["--version"], config.clone()).0, 0);
    assert_eq!(run(&["list"], config.clone()).0, 0);

    let (code, _, err) = run(&["status", "Missing"], config.clone());
    assert_eq!(code, 1);
    assert!(err.contains("error: no server is named Missing."), "{err}");
    assert!(err.contains("hint: Run crafthost list"), "{err}");

    let (code, _, err) = run(&["unknown"], config.clone());
    assert_eq!(code, 2);
    assert!(err.contains("error: unknown command: unknown"), "{err}");
    assert!(err.contains("hint: Run crafthost --help"), "{err}");

    let (code, _, err) = run(&["status"], config.clone());
    assert_eq!(code, 2);
    assert!(err.contains("status needs a server name."), "{err}");
    assert!(
        err.contains("hint: Use: crafthost status <server>"),
        "{err}"
    );

    let (code, _, err) = run(&["start"], config.clone());
    assert_eq!(code, 2);
    assert!(err.contains("start needs a server name."), "{err}");

    let (code, _, err) = run(&["create", "--name"], config);
    assert_eq!(code, 2);
    assert!(err.contains("--name needs a value."), "{err}");
}

#[test]
fn empty_configs_list_an_actionable_hint_instead_of_failing() {
    let (code, out, err) = run(&["list"], AppConfig::default());
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("No servers are configured."), "{out}");
    assert!(out.contains("crafthost create"), "{out}");
}

#[test]
fn cli_list_and_status_mark_servers_on_an_offline_node() {
    let servers = Scratch::new();
    let mut config = AppConfig::default();
    let mut remote = server("Remote", &servers.0.join("remote"), 25573);
    remote.node_id = "missing-node".to_string();
    config.servers.push(remote);

    let (code, out, err) = run(&["list"], config.clone());
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("Remote") && out.contains("Node offline"),
        "{out}"
    );
    let (code, out, err) = run(&["status", "Remote"], config);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("State: Node offline"), "{out}");
    assert!(out.contains("Last contact: never"), "{out}");
    assert!(out.contains("Port: -"), "{out}");
    assert!(!out.contains("Port: 25565"), "{out}");
}

#[test]
fn cli_server_actions_on_an_offline_node_fail_with_a_clear_hint() {
    let servers = Scratch::new();
    let mut config = AppConfig::default();
    let mut remote = server("Remote", &servers.0.join("remote"), 25573);
    remote.node_id = "missing-node".to_string();
    config.servers.push(remote);

    for action in ["start", "stop", "restart", "backup"] {
        let (code, out, err) = run(&[action, "Remote"], config.clone());
        let text = format!("{out}{err}");
        assert_ne!(code, 0, "{action} must fail on an offline node: {text}");
        assert!(
            text.contains("Remote") && text.contains("not enrolled"),
            "{text}"
        );
        assert!(text.contains("Nodes tab"), "{text}");
        assert!(!text.contains("within 60 seconds"), "{text}");
        assert!(!text.contains("did not start:"), "{text}");
    }
}

#[test]
fn cli_logs_explain_an_offline_node_and_fetch_remote_console_lines() {
    let servers = Scratch::new();
    let mut config = AppConfig::default();
    let mut remote = server("Remote", &servers.0.join("remote"), 25573);
    remote.node_id = "missing-node".to_string();
    config.servers.push(remote);
    let (code, out, err) = run(&["logs", "Remote"], config);
    let text = format!("{out}{err}");
    assert_ne!(code, 0, "{text}");
    assert!(
        text.contains("not enrolled") && text.contains("Nodes tab"),
        "{text}"
    );
    assert!(!text.contains("logs/latest.log"), "{text}");
}

#[test]
fn node_command_is_documented_and_rejects_bad_options_without_listening() {
    let (code, out, err) = run(&["--help"], AppConfig::default());
    assert_eq!(code, 0, "{err}");
    // Compare against whitespace-normalized help so line wrapping changes do
    // not break the test while the documented options stay the same.
    let help = normalized(&out);
    assert!(
        help.contains(
            "node [--panel <url>] [--token <token>] [--token-file <path>] [--name <name>]"
        ),
        "{out}"
    );
    assert!(
        help.contains("node serve [--port <port>] [--bind <ip>]"),
        "{out}"
    );
    assert!(
        help.contains("node pair [--address <url>] [--port <port>]"),
        "{out}"
    );
    assert!(help.contains("https://127.0.0.1:8443"), "{out}");
    assert!(help.contains("127.0.0.1:38412 by default"), "{out}");
    assert!(help.contains("Opens no local port"), "{out}");

    let (code, _, err) = run(&["node", "serve", "--port", "70000"], AppConfig::default());
    assert_eq!(code, 2);
    assert!(err.contains("invalid node port: 70000"), "{err}");

    let (code, _, err) = run(&["node", "serve", "--port"], AppConfig::default());
    assert_eq!(code, 2);
    assert!(err.contains("--port needs a port number"), "{err}");

    let (code, _, err) = run(&["node", "--port", "38412"], AppConfig::default());
    assert_eq!(code, 2);
    assert!(err.contains("unknown option for node: --port"), "{err}");

    let (code, _, err) = run(&["node", "--wat"], AppConfig::default());
    assert_eq!(code, 2);
    assert!(err.contains("unknown option for node: --wat"), "{err}");
}

#[test]
fn a_busy_node_port_is_reported_with_an_actionable_hint() {
    use std::net::TcpListener;

    let data = Scratch::new();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (code, _, err) = run_identity(
        &[
            "node",
            "serve",
            "--port",
            &port.to_string(),
            "--bind",
            "127.0.0.1",
        ],
        AppConfig::default(),
        &data.0,
        "",
    );
    assert_eq!(code, 1, "{err}");
    assert!(
        err.contains(&format!("port {port} on 127.0.0.1 is already in use")),
        "{err}"
    );
    assert!(
        err.contains("hint: Choose another port with --port"),
        "{err}"
    );
    drop(listener);
}

#[test]
fn node_pair_prints_a_one_time_code_with_address_port_and_fingerprint() {
    let data = Scratch::new();
    let (code, out, err) = run_identity(
        &["node", "pair", "--port", "38412"],
        AppConfig::default(),
        &data.0,
        "",
    );
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Pair this device"), "{out}");
    assert!(out.contains("Pairing code: "), "{out}");
    assert!(out.contains("Address: https://127.0.0.1:38412"), "{out}");
    assert!(out.contains("Port: 38412"), "{out}");
    assert!(out.contains("Certificate fingerprint: "), "{out}");
    assert!(out.contains("Pairing link: crafthost-pair:"), "{out}");
    assert!(out.contains("Valid for 10 minutes, single use."), "{out}");
    assert!(out.contains("No port is opened."), "{out}");
    assert!(
        out.contains("crafthost node --panel https://127.0.0.1:8443"),
        "{out}"
    );
    let display = out
        .lines()
        .find_map(|line| line.strip_prefix("Pairing code: "))
        .expect("pairing code line")
        .trim()
        .to_string();
    assert_eq!(display.len(), 9, "code is printed as XXXX-XXXX: {display}");
    assert!(!display.contains(['0', 'O', '1', 'I']), "{display}");
    let offers = crafthost::node::PairingOffers::load(&data.0).unwrap();
    assert_eq!(offers.offers.len(), 1);
    let parsed = crafthost::node::normalize_pairing_code(&display).unwrap();
    assert!(offers
        .check_code(&parsed, crafthost::schedule::unix_now())
        .is_ok());
    let stored = fs::read_to_string(data.0.join(crafthost::node::PAIRING_FILE)).unwrap();
    assert!(!stored.contains(&parsed), "raw code must not be stored");
    let stored_token = fs::read_to_string(data.0.join("node_token")).unwrap();
    let stored_token = stored_token.trim();
    let derived = crafthost::node::pairing_join_token(&parsed).unwrap();
    assert_eq!(
        stored_token, derived,
        "node pair must store the derived token"
    );
    assert!(!out.contains(stored_token), "the token must not be printed");
    assert!(offers.offers[0].address.starts_with("https://"));
    assert_eq!(offers.offers[0].port, 38412);
    assert_eq!(offers.offers[0].certificate_fingerprint.len(), 64);

    // A pairing code is refused for plain HTTP addresses on the node side.
    let (code, _, err) = run_identity(
        &["node", "pair", "--address", "http://127.0.0.1:38412"],
        AppConfig::default(),
        &data.0,
        "",
    );
    assert_eq!(code, 2);
    assert!(err.contains("https://"), "{err}");

    let data2 = Scratch::new();
    let (code, out, err) = run_identity(
        &[
            "node",
            "pair",
            "--address",
            "https://node.example.test:38412",
        ],
        AppConfig::default(),
        &data2.0,
        "",
    );
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("Address: https://node.example.test:38412"),
        "{out}"
    );
    assert!(out.contains("Port: 38412"), "{out}");
}

#[test]
fn same_device_pairing_connects_through_the_outbound_agent_without_a_listener() {
    let data = Scratch::new();
    let (code, out, err) = run_identity(
        &["node", "pair", "--port", "38412"],
        AppConfig::default(),
        &data.0,
        "",
    );
    assert_eq!(code, 0, "{err}");
    let display = out
        .lines()
        .find_map(|line| line.strip_prefix("Pairing code: "))
        .expect("pairing code line")
        .trim()
        .to_string();
    let parsed = crafthost::node::normalize_pairing_code(&display).unwrap();
    let node_token = fs::read_to_string(data.0.join("node_token")).unwrap();
    let node_token = node_token.trim().to_string();
    assert_eq!(
        node_token,
        crafthost::node::pairing_join_token(&parsed).unwrap()
    );
    let mut offers = crafthost::node::PairingOffers::load(&data.0).unwrap();
    let mut registry = crafthost::node::NodeRegistry::default();
    let record = crafthost::node::register_pairing_token_node(
        &mut registry,
        &mut offers,
        &display,
        crafthost::schedule::unix_now(),
    )
    .unwrap();
    assert!(record.verify_token(&node_token));
    offers.save(&data.0).unwrap();
    registry.save(&data.0).unwrap();

    let panel = crafthost::panel_web::start_panel_auto(data.0.clone()).expect("panel starts");
    let panel_url = panel.url();
    let pin = crafthost::node::loopback_panel_fingerprint(&panel_url, &data.0).unwrap();
    let transport = crafthost::node::HttpAgentTransport::with_panel_fingerprint(pin);
    let request = crafthost::node::NodeRegisterRequest::new(
        &node_token,
        "Build machine",
        crafthost::version::VERSION,
    );
    let registered = crafthost::node::AgentTransport::register(&transport, &panel_url, &request)
        .expect("outbound node registers without any node listener");
    assert_eq!(registered.node_id, record.id);
    let heartbeat = crafthost::node::AgentTransport::heartbeat(
        &transport,
        &panel_url,
        &crafthost::node::NodeHeartbeatRequest::new(&node_token),
    )
    .expect("outbound heartbeat succeeds");
    assert!(heartbeat.ok);
    let loaded = crafthost::panel::load_nodes_from(&data.0).unwrap();
    let online = loaded.find(&record.id).expect("paired node is stored");
    assert_eq!(online.status, crafthost::node::NodeStatus::Online);
    assert!(online.certificate_fingerprint.is_empty());
    drop(panel);
}

/// Serves one Mojang-style version document and one small valid server jar
/// over loopback, so the CLI switch runs the complete download/swap path
/// without touching the real network.
fn tiny_switch_server() -> (String, std::thread::JoinHandle<()>) {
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
                ("application/json", metadata.as_bytes().to_vec())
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
    (format!("http://{address}/meta"), handle)
}

#[test]
fn switch_cli_replaces_software_keeps_assets_and_prints_the_backup() {
    let scratch = Scratch::new();
    let dir = scratch.0.join("switchable");
    fs::create_dir_all(dir.join("world/region")).unwrap();
    fs::write(dir.join("world/level.dat"), b"world level").unwrap();
    fs::write(dir.join("world/region/r.0.0.mca"), b"region").unwrap();
    fs::create_dir_all(dir.join("plugins")).unwrap();
    fs::write(dir.join("plugins/OldPlugin.jar"), b"plugin").unwrap();
    fs::create_dir_all(dir.join("resourcepacks")).unwrap();
    fs::write(dir.join("resourcepacks/pack.zip"), b"pack").unwrap();
    fs::write(
        dir.join("server.properties"),
        "level-name=world\nmotd=Keep me\n",
    )
    .unwrap();
    fs::write(dir.join("eula.txt"), "eula=true\n").unwrap();
    fs::write(dir.join("whitelist.json"), "[{\"name\":\"Alice\"}]").unwrap();
    fs::write(dir.join("ops.json"), "[{\"name\":\"Alice\"}]").unwrap();
    fs::write(dir.join("permissions.yml"), "keep: true\n").unwrap();
    fs::write(dir.join("server.jar"), b"old paper jar").unwrap();

    let mut switchable = server("Switchable", &dir, 25580);
    switchable.id = "cli-switch".to_string();
    switchable.software = "Paper".to_string();
    switchable.version = "1.21.4".to_string();
    switchable.jar = "server.jar".to_string();
    // `server()` writes a default file; put the custom settings back so the
    // test proves the switch keeps them.
    fs::write(
        dir.join("server.properties"),
        "level-name=world\nmotd=Keep me\n",
    )
    .unwrap();
    let config = AppConfig {
        servers: vec![switchable],
        ..Default::default()
    };
    let (metadata_url, http) = tiny_switch_server();
    let probes = crafthost::cli::CreateProbes {
        switch_versions: Some(vec![crafthost::minecraft::VersionEntry {
            id: "1.21.5".to_string(),
            kind: "release".to_string(),
            url: metadata_url,
        }]),
        ..Default::default()
    };
    let (code, out, err) = run_probes(
        &[
            "switch",
            "Switchable",
            "--software",
            "vanilla",
            "--version",
            "1.21.5",
        ],
        config,
        probes,
    );
    http.join().unwrap();
    assert_eq!(code, 0, "out: {out}\nerr: {err}");
    assert!(
        out.contains("Switched Switchable to Vanilla (Minecraft 1.21.5)."),
        "{out}"
    );
    assert!(out.contains("Safety backup:"), "{out}");
    assert!(out.contains("pre-migration-"), "{out}");
    assert!(
        out.contains("Content: 0 changed - 0 kept - 1 disabled - 0 skipped"),
        "{out}"
    );
    assert!(
        out.contains("OldPlugin.jar") && out.contains("No Modrinth project record was found"),
        "{out}"
    );
    assert!(out.contains("Vanilla does not load plugins"), "{out}");
    assert_eq!(
        fs::read(dir.join("world/level.dat")).unwrap(),
        b"world level"
    );
    assert_eq!(
        fs::read(dir.join("world/region/r.0.0.mca")).unwrap(),
        b"region"
    );
    assert_eq!(
        fs::read_to_string(dir.join("server.properties")).unwrap(),
        "level-name=world\nmotd=Keep me\n"
    );
    assert!(dir.join("whitelist.json").is_file());
    assert!(dir.join("ops.json").is_file());
    assert!(dir.join("permissions.yml").is_file());
    assert!(dir.join("resourcepacks/pack.zip").is_file());
    assert!(dir.join("plugins-disabled/OldPlugin.jar").is_file());
    assert!(!dir.join("plugins/OldPlugin.jar").exists());
    assert_eq!(
        fs::read(dir.join("server.jar.previous-1.21.4")).unwrap(),
        b"old paper jar"
    );
    assert!(fs::metadata(dir.join("server.jar")).unwrap().len() > 4096);
    let backups: Vec<_> = fs::read_dir(dir.join("backups"))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(backups.len(), 1, "{backups:?}");
    assert!(backups[0].starts_with("pre-migration-"));
    assert!(!dir.read_dir().unwrap().flatten().any(|entry| entry
        .file_name()
        .to_string_lossy()
        .starts_with(".crafthost-switch")));
}

#[test]
fn switch_cli_refuses_unknown_or_same_target_before_any_network_call() {
    let scratch = Scratch::new();
    let dir = scratch.0.join("same");
    let mut same = server("Same", &dir, 25581);
    same.software = "Paper".to_string();
    same.version = "1.21.4".to_string();
    let (code, _, err) = run(
        &[
            "switch",
            "Same",
            "--software",
            "paper",
            "--version",
            "1.21.4",
        ],
        AppConfig {
            servers: vec![same],
            ..Default::default()
        },
    );
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("already uses Paper"), "{err}");

    let dir = scratch.0.join("imported");
    let mut imported = server("Imported", &dir, 25582);
    imported.software = "Imported".to_string();
    imported.version = "1.21.4".to_string();
    let (code, _, err) = run(
        &["switch", "Imported", "--version", "1.21.5"],
        AppConfig {
            servers: vec![imported],
            ..Default::default()
        },
    );
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("--accept-loader-replacement"), "{err}");
}
