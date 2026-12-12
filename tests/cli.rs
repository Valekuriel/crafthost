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
