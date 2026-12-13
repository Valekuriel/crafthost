//! CLI parsing, output and exit-code tests against scratch server folders.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crafthost::cli::{parse_args, run_with, Command};
use crafthost::model::{AppConfig, ServerConfig};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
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

    let (code, _, err) = run(&["status"], config);
    assert_eq!(code, 2);
    assert!(err.contains("status needs a server name."), "{err}");
}

#[test]
fn empty_configs_list_an_actionable_hint_instead_of_failing() {
    let (code, out, err) = run(&["list"], AppConfig::default());
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("No servers are configured."), "{out}");
    assert!(out.contains("crafthost create"), "{out}");
}
