//! Headless command line front end.
//!
//! Every server action goes through the same `App` methods the desktop UI
//! calls. This module only parses arguments, formats output and pumps the app
//! while a background job runs.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, Read, Seek, SeekFrom, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::app::App;
use crate::audit::{self, AuditEntry};
use crate::loader::ServerFlavor;
use crate::migration::{self, Software};
use crate::model::{AppConfig, ServerConfig};
use crate::preflight;
use crate::runtime::{read_log_tail, Status};
use crate::users::{self, Role, UserStore};
use crate::wizard;
use crate::world_import;

/// True only when the real CLI entry point is running, not a test calling
/// `run_with`. Test sessions keep the direct stdin writer.
static REAL_CLI: AtomicBool = AtomicBool::new(false);

pub const HELP: &str = "\
Crafthost - Minecraft server manager

Usage:
  crafthost                         Show this help
  crafthost <command> [options]     Run a command
  crafthost cli                     Open the terminal interface

Commands:
  list                              List servers and their state
  status <server>                   Show one server
  start <server>                    Start a server
  stop <server>                     Stop a server
  restart <server>                  Restart a running server
  logs <server> [--follow]          Show the latest log, optionally follow it
  create [options]                  Create a server; without options it asks
                                    the same questions as the Assistant
  backup <server>                   Back up a server's world (stops it first)
  switch <server> [options]         Switch server software and/or Minecraft
                                    version after a safety backup
  login [user]                      Sign in for command-line commands
  logout                            Forget the command-line sign-in
  mode install                      Add the program folder to the Windows PATH
  mode portable [--path <dir>]      Remove the program folder from the PATH
  node [--panel <url>] [--token <token>] [--token-file <path>] [--name <name>]
                                    Run the node agent: register with the panel
                                    and send a heartbeat every 30 s with load
                                    and the local server list. Opens no local
                                    port and listens on nothing. The token comes
                                    from --token, CRAFTHOST_NODE_TOKEN, or the
                                    token file (default: node_token in the data
                                    folder). --panel defaults to
                                    https://127.0.0.1:8443 and must be https://
                                    (loopback http:// is allowed for local tests)
  node serve [--port <port>] [--bind <ip>]
                                    Legacy HTTPS enrollment/RPC listener
                                    (127.0.0.1:38412 by default). Only needed
                                    for the old pairing/TLS flow; it opens a
                                    port and may trigger a firewall prompt
  node pair [--address <url>] [--port <port>]
                                    Pair this device: create a 10-minute,
                                    one-time pairing code and store the
                                    derived node token in node_token. No
                                    port is opened; the agent connects
                                    outbound to the panel (default address
                                    https://127.0.0.1:38412)
  gui, open                         Open the desktop app
  completions <shell>               Install tab completion (bash, zsh, fish,
                                    powershell)
  tui, cli                          Open the terminal interface

Local accounts:
  The CLI follows the same roles, ownership and server shares as the desktop
  app, and keeps its own session in the central panel store. When the only
  account is the passwordless local owner, commands run as that owner without
  login.
  After you add a password or more accounts, run `crafthost login <user>` once
  (the password is read from standard input). Use `crafthost logout` on a
  shared machine. A view-only share can read list, status and logs, but cannot
  start, stop, restart or back up.

Create options:
  --name <name>                     Server name (or first plain argument)
  --software <s>                    paper, vanilla, fabric, quilt, forge or
                                    neoforge (default: paper)
  --version <v>                     Minecraft version (default: latest stable)
  --port <port>                     Port 1024 to 65535 (default: first free
                                    port from 25565)
  --ram <size>                      Maximum memory, for example 4G (default:
                                    the Server Assistant recommendation)
  --dir <folder>                    New or empty server folder
  --world <new|path>                New world, or a world folder/.zip to
                                    import (default: new)
  --pro-mode                        Leave the jar and launch command to you
  --accept-eula                     Accept the Minecraft EULA now

Switch options:
  --software <s>                    paper, vanilla, fabric, quilt, forge or
                                    neoforge (default: keep the current one)
  --version <v>                     Minecraft version (default: keep the
                                    current one)
  --accept-loader-replacement       Allow replacing an imported or unknown
                                    server jar
  --accept-downgrade                Allow switching to an older Minecraft
                                    version despite the world warning

Options:
  --help                            Show this help (also after a command)
  --version                         Show the Crafthost version

Server names are not case-sensitive.
Exit codes: 0 success, 1 operation failed, 2 invalid command.
";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    List,
    Status(String),
    Start(String),
    Stop(String),
    Restart(String),
    Logs {
        server: String,
        follow: bool,
    },
    Create(CreateOptions),
    Backup(String),
    Switch(SwitchOptions),
    Login(Option<String>),
    Logout,
    ModeInstall,
    ModePortable {
        path: Option<PathBuf>,
    },
    Node {
        panel: String,
        token: Option<String>,
        token_file: Option<PathBuf>,
        name: Option<String>,
    },
    NodeServe {
        port: u16,
        bind: IpAddr,
    },
    NodePair {
        address: String,
        port: u16,
    },
    Open,
    Completions(String),
    Tui,
    Help,
    Version,
}

/// Answers for one `create` run. `None` means the flag was not given and the
/// create path supplies the same default the Server Assistant would.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CreateOptions {
    pub name: Option<String>,
    pub software: Option<String>,
    pub version: Option<String>,
    pub port: Option<u16>,
    pub ram_mb: Option<u32>,
    pub dir: Option<PathBuf>,
    pub world: Option<String>,
    pub pro_mode: bool,
    pub accept_eula: bool,
    /// No arguments after `create`: ask the guided questions.
    pub guided: bool,
}

/// One `switch` run. `software` and `version` are both optional; a missing
/// value keeps the server's current value.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SwitchOptions {
    pub server: String,
    pub software: Option<String>,
    pub version: Option<String>,
    pub accept_loader_replacement: bool,
    pub accept_downgrade: bool,
}

/// Optional live-probe overrides for `create`. Tests use them to run the same
/// preflight checks without touching a real port, disk or Java download. All
/// fields `None` means "probe this computer".
#[derive(Clone, Debug, Default)]
pub struct CreateProbes {
    pub total_ram_mb: Option<u64>,
    pub disk_free_bytes: Option<u64>,
    pub java_ready: Option<bool>,
    pub java_download_error: Option<String>,
    pub port_free: Option<bool>,
    pub playit_ready: Option<bool>,
    /// Tests use a local version list so `switch` can run without Mojang.
    pub switch_versions: Option<Vec<crate::minecraft::VersionEntry>>,
}

#[derive(Debug)]
pub struct Failure {
    pub message: String,
    pub hint: Option<String>,
}

impl Failure {
    pub fn new(message: impl Into<String>) -> Self {
        let message: String = message.into();
        Self {
            message: crate::redact::text(&message),
            hint: None,
        }
    }

    pub fn hint(message: impl Into<String>, hint: impl Into<String>) -> Self {
        let message: String = message.into();
        let hint: String = hint.into();
        Self {
            message: crate::redact::text(&message),
            hint: Some(crate::redact::text(&hint)),
        }
    }
}

fn usage(message: impl Into<String>, hint: impl Into<String>) -> Failure {
    Failure::hint(message, hint)
}

/// CLI entry point. Returns the process exit code.
pub fn run(args: &[OsString]) -> i32 {
    REAL_CLI.store(true, std::sync::atomic::Ordering::SeqCst);
    if args.first().and_then(|arg| arg.to_str()) == Some("__server-host") && args.len() >= 2 {
        let control = PathBuf::from(&args[1]);
        return run_server_host(&control);
    }
    let stdout = io::stdout();
    let stderr = io::stderr();
    let mut out = stdout.lock();
    let mut err = stderr.lock();
    let data_dir = crate::model::data_dir();
    let parsed: Vec<String> = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    if matches!(parse_args(&parsed), Ok(Command::Tui)) {
        // The TUI reads the console from its own reader thread. Holding the
        // process stdin lock here would block that thread, so the dispatcher
        // gets an empty reader and the TUI owns stdin.
        let mut input = io::empty();
        run_inner(
            args,
            AppConfig::load(),
            Some(&data_dir),
            &mut input,
            &mut out,
            &mut err,
        )
    } else {
        let mut input = io::stdin().lock();
        run_inner(
            args,
            AppConfig::load(),
            Some(&data_dir),
            &mut input,
            &mut out,
            &mut err,
        )
    }
}

/// Runs one command against an explicit configuration. Tests use this to
/// address a scratch folder without changing the process environment. This
/// legacy entry point stays in-memory; use [`run_with_identity_input`] to
/// check local accounts, CLI sessions and permissions.
pub fn run_with(
    args: &[OsString],
    config: AppConfig,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let mut input = io::empty();
    run_with_input(args, config, &mut input, out, err)
}

/// Runs one command with an explicit input reader, so guided create can be
/// checked without a terminal.
pub fn run_with_input(
    args: &[OsString],
    config: AppConfig,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    run_inner(args, config, None, input, out, err)
}

/// Runs one command with explicit local accounts in `data_dir`: the same
/// identity policy as the installed CLI, without touching real app data.
pub fn run_with_identity_input(
    args: &[OsString],
    config: AppConfig,
    data_dir: &Path,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    run_inner(args, config, Some(data_dir), input, out, err)
}

/// Runs one command with explicit preflight probe values. Tests use this to
/// check `create` error cases without a real busy port, low disk or download.
pub fn run_with_probes(
    args: &[OsString],
    config: AppConfig,
    probes: CreateProbes,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let mut input = io::empty();
    run_inner_with_probes(args, config, None, &mut input, out, err, &probes)
}

fn run_inner(
    args: &[OsString],
    config: AppConfig,
    identity_dir: Option<&Path>,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    run_inner_with_probes(
        args,
        config,
        identity_dir,
        input,
        out,
        err,
        &CreateProbes::default(),
    )
}

fn run_inner_with_probes(
    args: &[OsString],
    config: AppConfig,
    identity_dir: Option<&Path>,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
    probes: &CreateProbes,
) -> i32 {
    let args: Vec<String> = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    if args.first().map(String::as_str) == Some("__server-host") && args.len() >= 2 {
        return run_server_host(Path::new(&args[1]));
    }
    let command = match parse_args(&args) {
        Ok(command) => command,
        Err(error) => {
            let _ = writeln!(err, "error: {}", one_line(&error.message));
            if let Some(hint) = error.hint {
                let _ = writeln!(err, "hint: {}", one_line(&hint));
            }
            return 2;
        }
    };
    match execute(command, config, identity_dir, input, out, err, probes) {
        Ok(()) => 0,
        Err(error) => {
            let _ = writeln!(err, "error: {}", one_line(&error.message));
            if let Some(hint) = error.hint {
                let _ = writeln!(err, "hint: {}", one_line(&hint));
            }
            1
        }
    }
}

fn one_line(message: &str) -> String {
    message.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn parse_args(args: &[String]) -> Result<Command, Failure> {
    let Some(first) = args.first() else {
        return Ok(Command::Help);
    };
    if args
        .get(1..)
        .is_some_and(|rest| rest.iter().any(|arg| arg == "--help" || arg == "-h"))
    {
        return Ok(Command::Help);
    }
    match first.as_str() {
        "--help" | "-h" | "help" => Ok(Command::Help),
        "--version" | "-V" | "version" => Ok(Command::Version),
        "list" => {
            expect_no_extra(args, 1, "list")?;
            Ok(Command::List)
        }
        "status" => Ok(Command::Status(one_server(args, "status")?)),
        "start" => Ok(Command::Start(one_server(args, "start")?)),
        "stop" => Ok(Command::Stop(one_server(args, "stop")?)),
        "restart" => Ok(Command::Restart(one_server(args, "restart")?)),
        "backup" => Ok(Command::Backup(one_server(args, "backup")?)),
        "switch" => parse_switch(&args[1..]).map(Command::Switch),
        "logs" => {
            let Some(server) = args.get(1) else {
                return Err(usage(
                    "logs needs a server name.",
                    "Use: crafthost logs <server> [--follow]",
                ));
            };
            let mut follow = false;
            for arg in &args[2..] {
                match arg.as_str() {
                    "--follow" => follow = true,
                    other => {
                        return Err(usage(
                            format!("unknown option for logs: {other}"),
                            "Use: crafthost logs <server> [--follow]",
                        ))
                    }
                }
            }
            if server.trim().is_empty() {
                return Err(usage(
                    "logs needs a server name.",
                    "Use: crafthost logs <server> [--follow]",
                ));
            }
            Ok(Command::Logs {
                server: server.clone(),
                follow,
            })
        }
        "create" => parse_create(&args[1..]).map(Command::Create),
        "login" => {
            if args.len() > 2 {
                return Err(usage(
                    "login takes at most one user name.",
                    "Use: crafthost login [user]",
                ));
            }
            match args.get(1) {
                Some(name) if name.trim().is_empty() => Err(usage(
                    "login needs a user name.",
                    "Use: crafthost login [user]",
                )),
                Some(name) => Ok(Command::Login(Some(name.trim().to_string()))),
                None => Ok(Command::Login(None)),
            }
        }
        "logout" => {
            expect_no_extra(args, 1, "logout")?;
            Ok(Command::Logout)
        }
        "mode" => parse_mode(&args[1..]),
        "node" => parse_node(&args[1..]),
        "open" | "gui" => {
            expect_no_extra(args, 1, first)?;
            Ok(Command::Open)
        }
        "completions" => {
            let Some(shell) = args.get(1) else {
                return Err(usage(
                    "completions needs a shell.",
                    "Use: crafthost completions <bash|zsh|fish|powershell>",
                ));
            };
            let shell = shell.to_ascii_lowercase();
            if !matches!(shell.as_str(), "bash" | "zsh" | "fish" | "powershell") {
                return Err(usage(
                    format!("unsupported shell: {shell}"),
                    "Use: crafthost completions <bash|zsh|fish|powershell>",
                ));
            }
            expect_no_extra(args, 2, "completions")?;
            Ok(Command::Completions(shell))
        }
        "tui" | "cli" => {
            expect_no_extra(args, 1, first)?;
            Ok(Command::Tui)
        }
        other => Err(usage(
            format!("unknown command: {other}"),
            "Run crafthost --help to see the available commands.",
        )),
    }
}

fn expect_no_extra(args: &[String], count: usize, name: &str) -> Result<(), Failure> {
    if args.len() > count {
        Err(usage(
            format!("{name} does not take more arguments."),
            format!("Run crafthost {name} without extra arguments."),
        ))
    } else {
        Ok(())
    }
}

fn one_server(args: &[String], name: &str) -> Result<String, Failure> {
    let Some(server) = args.get(1) else {
        return Err(usage(
            format!("{name} needs a server name."),
            format!("Use: crafthost {name} <server>"),
        ));
    };
    if server.trim().is_empty() {
        return Err(usage(
            format!("{name} needs a server name."),
            format!("Use: crafthost {name} <server>"),
        ));
    }
    expect_no_extra(args, 2, name)?;
    Ok(server.clone())
}

fn parse_switch(args: &[String]) -> Result<SwitchOptions, Failure> {
    let mut options = SwitchOptions::default();
    let mut server: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "--accept-loader-replacement" => {
                options.accept_loader_replacement = true;
                index += 1;
                continue;
            }
            "--accept-downgrade" => {
                options.accept_downgrade = true;
                index += 1;
                continue;
            }
            "--software" | "--version" => {
                let Some(value) = args.get(index + 1) else {
                    return Err(usage(
                        format!("{arg} needs a value."),
                        "Use: crafthost switch <server> [--software <s>] [--version <v>]",
                    ));
                };
                if value.starts_with("--") {
                    return Err(usage(
                        format!("{arg} needs a value."),
                        "Use: crafthost switch <server> [--software <s>] [--version <v>]",
                    ));
                }
                let value = value.trim();
                if value.is_empty() {
                    return Err(usage(
                        format!("{arg} needs a value."),
                        "Use: crafthost switch <server> [--software <s>] [--version <v>]",
                    ));
                }
                if arg == "--software" {
                    if !Software::is_supported_software(value) {
                        return Err(usage(
                            format!("unsupported software: {value}"),
                            "Use vanilla, paper, fabric, quilt, forge or neoforge.",
                        ));
                    }
                    options.software = Some(value.to_string());
                } else {
                    options.version = Some(value.to_string());
                }
                index += 2;
            }
            flag if flag.starts_with('-') => {
                return Err(usage(
                    format!("unknown option for switch: {flag}"),
                    "Use: crafthost switch <server> [--software <s>] [--version <v>] [--accept-loader-replacement] [--accept-downgrade]",
                ));
            }
            name => {
                if server.is_some() {
                    return Err(usage(
                        format!("unexpected argument for switch: {name}"),
                        "Use: crafthost switch <server> [--software <s>] [--version <v>]",
                    ));
                }
                server = Some(name.trim().to_string());
                index += 1;
            }
        }
    }
    let server = server.filter(|name| !name.is_empty()).ok_or_else(|| {
        usage(
            "switch needs a server name.",
            "Use: crafthost switch <server> [--software <s>] [--version <v>]",
        )
    })?;
    if options.software.is_none() && options.version.is_none() {
        return Err(usage(
            "switch needs --software or --version.",
            "Use: crafthost switch <server> --software <s> --version <v>",
        ));
    }
    options.server = server;
    Ok(options)
}

fn parse_create(args: &[String]) -> Result<CreateOptions, Failure> {
    if args.is_empty() {
        return Ok(CreateOptions {
            guided: true,
            ..CreateOptions::default()
        });
    }
    let mut options = CreateOptions::default();
    let mut index = 0;
    while index < args.len() {
        let flag = args[index].as_str();
        match flag {
            "--pro-mode" => {
                options.pro_mode = true;
                index += 1;
                continue;
            }
            "--accept-eula" => {
                options.accept_eula = true;
                index += 1;
                continue;
            }
            _ => {}
        }
        if !flag.starts_with('-') {
            if options.name.is_some() {
                return Err(usage(
                    format!("unexpected argument for create: {flag}"),
                    "Put the name once, or use --name <name>. Run crafthost --help for the options.",
                ));
            }
            options.name = Some(flag.trim().to_string());
            index += 1;
            continue;
        }
        let Some(value) = args.get(index + 1) else {
            return Err(usage(
                format!("{flag} needs a value."),
                "Run crafthost --help to see the create options.",
            ));
        };
        if value.starts_with("--") {
            return Err(usage(
                format!("{flag} needs a value."),
                "Run crafthost --help to see the create options.",
            ));
        }
        match flag {
            "--name" => options.name = Some(value.trim().to_string()),
            "--software" => options.software = Some(value.clone()),
            "--version" => options.version = Some(value.clone()),
            "--port" => {
                options.port = Some(value.parse::<u16>().map_err(|_| {
                    usage(
                        format!("invalid port: {value}"),
                        "Use a whole number between 1024 and 65535.",
                    )
                })?)
            }
            "--ram" => options.ram_mb = Some(parse_ram(value)?),
            "--dir" => options.dir = Some(PathBuf::from(value)),
            "--world" => options.world = Some(value.clone()),
            other => {
                return Err(usage(
                    format!("unknown option for create: {other}"),
                    "Use --name, --software, --version, --port, --ram, --dir, --world, --pro-mode or --accept-eula.",
                ))
            }
        }
        index += 2;
    }
    let name = options.name.as_ref().ok_or_else(|| {
        usage(
            "create needs a server name.",
            "Use --name <name>, or run crafthost create with no options for the guided prompt.",
        )
    })?;
    if name.trim().is_empty() {
        return Err(usage(
            "the server name is empty.",
            "Use --name <name>, for example --name \"My server\".",
        ));
    }
    if let Some(software) = options.software.as_mut() {
        *software = software.to_ascii_lowercase();
        if !matches!(
            software.as_str(),
            "paper"
                | "vanilla"
                | "fabric"
                | "quilt"
                | "forge"
                | "neoforge"
                | "spongevanilla"
                | "pumpkin"
        ) {
            return Err(usage(
                format!("unsupported software: {software}"),
                "Use paper, vanilla, fabric, quilt, forge or neoforge, plus spongevanilla or pumpkin.",
            ));
        }
    }
    if let Some(version) = options.version.as_mut() {
        *version = version.trim().to_string();
        if version.is_empty() {
            return Err(usage(
                "the Minecraft version is empty.",
                "Use --version 1.21.4, or --version latest.",
            ));
        }
    }
    if let Some(port) = options.port {
        if !(1024..=65535).contains(&port) {
            return Err(usage(
                "the port must be between 1024 and 65535.",
                "Choose a port such as 25565.",
            ));
        }
    }
    if let Some(world) = options.world.as_mut() {
        *world = world.trim().to_string();
        if world.is_empty() {
            return Err(usage(
                "--world needs a value.",
                "Use --world new, or a world folder or .zip path.",
            ));
        }
    }
    Ok(options)
}

fn parse_node(args: &[String]) -> Result<Command, Failure> {
    match args.first().map(String::as_str) {
        Some("pair") => return parse_node_pair(&args[1..]),
        Some("serve") => return parse_node_serve(&args[1..]),
        _ => {}
    }
    let mut panel = crate::node::DEFAULT_PANEL_URL.to_string();
    let mut token: Option<String> = None;
    let mut token_file: Option<PathBuf> = None;
    let mut name: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        let flag = args[index].as_str();
        if !matches!(flag, "--panel" | "--token" | "--token-file" | "--name") {
            return Err(usage(
                format!("unknown option for node: {flag}"),
                "Use: crafthost node [--panel <https://host:port>] [--token <token>] [--token-file <path>] [--name <name>]",
            ));
        }
        let Some(value) = args.get(index + 1) else {
            return Err(usage(
                format!("{flag} needs a value."),
                "Use: crafthost node [--panel <https://host:port>] [--token <token>] [--token-file <path>] [--name <name>]",
            ));
        };
        if value.starts_with("--") {
            return Err(usage(
                format!("{flag} needs a value."),
                "Use: crafthost node [--panel <https://host:port>] [--token <token>] [--token-file <path>] [--name <name>]",
            ));
        }
        match flag {
            "--panel" => {
                panel = value.trim().to_string();
                if panel.is_empty() {
                    return Err(usage(
                        "--panel needs a URL.",
                        "Use: crafthost node --panel https://panel.example:8443",
                    ));
                }
            }
            "--token" => {
                token = Some(value.trim().to_string());
                if token.as_deref() == Some("") {
                    return Err(usage(
                        "--token needs a value.",
                        "Use: crafthost node --token <64 hex characters>",
                    ));
                }
            }
            "--token-file" => {
                if value.trim().is_empty() {
                    return Err(usage(
                        "--token-file needs a path.",
                        "Use: crafthost node --token-file <path>",
                    ));
                }
                token_file = Some(PathBuf::from(value));
            }
            "--name" => {
                name = Some(value.trim().to_string());
            }
            other => {
                return Err(usage(
                    format!("unknown option for node: {other}"),
                    "Use: crafthost node [--panel <https://host:port>] [--token <token>] [--token-file <path>] [--name <name>]",
                ))
            }
        }
        index += 2;
    }
    Ok(Command::Node {
        panel,
        token,
        token_file,
        name,
    })
}

fn parse_node_serve(args: &[String]) -> Result<Command, Failure> {
    let mut port = crate::node::DEFAULT_NODE_PORT;
    let mut bind: IpAddr = IpAddr::from([127, 0, 0, 1]);
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--port" => {
                let Some(value) = args.get(index + 1) else {
                    return Err(usage(
                        "--port needs a port number.",
                        "Use: crafthost node serve [--port <port>] [--bind <ip>]",
                    ));
                };
                port = value.parse::<u16>().map_err(|_| {
                    usage(
                        format!("invalid node port: {value}"),
                        "Use a port from 0 to 65535 (0 picks a free port).",
                    )
                })?;
                index += 2;
            }
            "--bind" => {
                let Some(value) = args.get(index + 1) else {
                    return Err(usage(
                        "--bind needs an IP address.",
                        "Use: crafthost node serve [--port <port>] [--bind <ip>]",
                    ));
                };
                bind = value.parse::<IpAddr>().map_err(|_| {
                    usage(
                        format!("invalid node bind address: {value}"),
                        "Use a local or LAN address such as 127.0.0.1, ::1 or 0.0.0.0.",
                    )
                })?;
                index += 2;
            }
            other => {
                return Err(usage(
                    format!("unknown option for node serve: {other}"),
                    "Use: crafthost node serve [--port <port>] [--bind <ip>]",
                ))
            }
        }
    }
    Ok(Command::NodeServe { port, bind })
}

fn parse_node_pair(args: &[String]) -> Result<Command, Failure> {
    let mut port: Option<u16> = None;
    let mut address: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--port" => {
                let Some(value) = args.get(index + 1) else {
                    return Err(usage(
                        "--port needs a port number.",
                        "Use: crafthost node pair [--address <https://host:port>] [--port <port>]",
                    ));
                };
                let parsed = value.parse::<u16>().map_err(|_| {
                    usage(
                        format!("invalid node port: {value}"),
                        "Use a port from 1 to 65535.",
                    )
                })?;
                if parsed == 0 {
                    return Err(usage(
                        "the node pairing port must not be 0.",
                        "Use the HTTPS port other machines should connect to, for example 38412.",
                    ));
                }
                port = Some(parsed);
                index += 2;
            }
            "--address" => {
                let Some(value) = args.get(index + 1) else {
                    return Err(usage(
                        "--address needs an HTTPS address.",
                        "Use: crafthost node pair --address https://host:38412",
                    ));
                };
                if value.starts_with("--") {
                    return Err(usage(
                        "--address needs an HTTPS address.",
                        "Use: crafthost node pair --address https://host:38412",
                    ));
                }
                address = Some(value.clone());
                index += 2;
            }
            other => {
                return Err(usage(
                    format!("unknown option for node pair: {other}"),
                    "Use: crafthost node pair [--address <https://host:port>] [--port <port>]",
                ))
            }
        }
    }
    let (address, port) = match (address, port) {
        (Some(address), Some(port)) => (address, port),
        (Some(address), None) => {
            let endpoint =
                crate::node::validate_endpoint(&address, &"00".repeat(32)).map_err(|error| {
                    usage(
                        error,
                        "Use: crafthost node pair --address https://host:38412",
                    )
                })?;
            if endpoint.scheme != "https" {
                return Err(usage(
                    "the pairing address must start with https://",
                    "Use: crafthost node pair --address https://host:38412",
                ));
            }
            (address, endpoint.port)
        }
        (None, Some(port)) => (format!("https://127.0.0.1:{port}"), port),
        (None, None) => {
            let port = crate::node::DEFAULT_NODE_PORT;
            (format!("https://127.0.0.1:{port}"), port)
        }
    };
    Ok(Command::NodePair { address, port })
}

fn parse_mode(args: &[String]) -> Result<Command, Failure> {
    let Some(mode) = args.first() else {
        return Err(usage(
            "mode needs install or portable.",
            "Use: crafthost mode install, or crafthost mode portable --path <dir>",
        ));
    };
    match mode.as_str() {
        "install" => {
            if args.len() > 1 {
                return Err(usage(
                    "mode install does not take more arguments.",
                    "Use: crafthost mode install",
                ));
            }
            Ok(Command::ModeInstall)
        }
        "portable" => {
            let mut path = None;
            let mut index = 1;
            while index < args.len() {
                match args[index].as_str() {
                    "--path" => {
                        let Some(value) = args.get(index + 1) else {
                            return Err(usage(
                                "--path needs a folder.",
                                "Use: crafthost mode portable --path <dir>",
                            ));
                        };
                        path = Some(PathBuf::from(value));
                        index += 2;
                    }
                    other => {
                        return Err(usage(
                            format!("unknown option for mode portable: {other}"),
                            "Use: crafthost mode portable --path <dir>",
                        ))
                    }
                }
            }
            Ok(Command::ModePortable { path })
        }
        other => Err(usage(
            format!("unknown mode: {other}"),
            "Use: crafthost mode install, or crafthost mode portable --path <dir>",
        )),
    }
}

fn parse_ram(value: &str) -> Result<u32, Failure> {
    let text = value.trim().to_ascii_lowercase();
    let (number, factor) = if let Some(number) = text.strip_suffix('g') {
        (number, 1024)
    } else if let Some(number) = text.strip_suffix("gb") {
        (number, 1024)
    } else if let Some(number) = text.strip_suffix('m') {
        (number, 1)
    } else if let Some(number) = text.strip_suffix("mb") {
        (number, 1)
    } else {
        (text.as_str(), 1)
    };
    let amount = number.trim().parse::<u32>().map_err(|_| {
        usage(
            format!("invalid memory size: {value}"),
            "Use a size such as 4G, 4096M or 4096.",
        )
    })?;
    let mb = amount.saturating_mul(factor);
    if !(512..=262_144).contains(&mb) {
        return Err(usage(
            "the memory size must be between 512M and 256G.",
            "Use a size such as 4G.",
        ));
    }
    Ok(mb)
}

fn execute(
    command: Command,
    config: AppConfig,
    identity_dir: Option<&Path>,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
    probes: &CreateProbes,
) -> Result<(), Failure> {
    match command {
        Command::Help => {
            let _ = write!(out, "{HELP}");
            Ok(())
        }
        Command::Version => {
            let _ = writeln!(out, "{}", crate::version::version_line());
            Ok(())
        }
        Command::List => {
            let mut app = cli_app(config, identity_dir)?;
            app.cli_poll();
            print_list(&mut app, out)
        }
        Command::Status(name) => {
            let mut app = cli_app(config, identity_dir)?;
            app.cli_poll();
            let id = resolve_visible_server(&app, &name)?;
            print_status(&mut app, &id, out)
        }
        Command::Start(name) => {
            let mut app = cli_app(config, identity_dir)?;
            app.cli_poll();
            let id = resolve_visible_server(&app, &name)?;
            require_control(&app, &id)?;
            start_and_wait(&mut app, &id, out)
        }
        Command::Stop(name) => {
            let mut app = cli_app(config, identity_dir)?;
            app.cli_poll();
            let id = resolve_visible_server(&app, &name)?;
            require_control(&app, &id)?;
            stop_and_wait(&mut app, &id, out)
        }
        Command::Restart(name) => {
            let mut app = cli_app(config, identity_dir)?;
            app.cli_poll();
            let id = resolve_visible_server(&app, &name)?;
            require_control(&app, &id)?;
            restart_and_wait(&mut app, &id, out)
        }
        Command::Logs { server, follow } => {
            let mut app = cli_app(config, identity_dir)?;
            app.cli_poll();
            let id = resolve_visible_server(&app, &server)?;
            print_logs(&mut app, &id, follow, out)
        }
        Command::Create(options) => {
            let mut app = cli_app(config, identity_dir)?;
            create_server(&mut app, options, input, out, probes)
        }
        Command::Backup(name) => {
            let mut app = cli_app(config, identity_dir)?;
            app.cli_poll();
            let id = resolve_visible_server(&app, &name)?;
            require_control(&app, &id)?;
            backup_and_wait(&mut app, &id, out)
        }
        Command::Switch(options) => {
            let mut app = cli_app(config, identity_dir)?;
            app.cli_poll();
            switch_server(&mut app, options, probes, out)
        }
        Command::Login(username) => {
            let dir = identity_dir
                .map(Path::to_path_buf)
                .unwrap_or_else(crate::model::data_dir);
            cli_login(&dir, username, input, out)
        }
        Command::Logout => {
            let dir = identity_dir
                .map(Path::to_path_buf)
                .unwrap_or_else(crate::model::data_dir);
            cli_logout(&dir, out)
        }
        Command::ModeInstall => mode_install(out),
        Command::ModePortable { path } => mode_portable(path.as_deref(), out),
        Command::Node {
            panel,
            token,
            token_file,
            name,
        } => run_node_agent(
            &panel,
            token.as_deref(),
            token_file.as_deref(),
            name.as_deref(),
            identity_dir,
            out,
        ),
        Command::NodeServe { port, bind } => run_node_serve(bind, port, identity_dir, out),
        Command::NodePair { address, port } => run_node_pair(&address, port, identity_dir, out),
        Command::Open => open_desktop(out),
        Command::Completions(shell) => install_completions(&shell, out),
        Command::Tui => crate::tui::run(out, err),
    }
}

fn headless_app(config: AppConfig) -> App {
    App::with_config(&egui::Context::default(), config)
}

/// Runs the outbound node agent: registers with the panel and sends heartbeats.
/// It opens no port. The token comes from --token, CRAFTHOST_NODE_TOKEN or the
/// token file and is never written to output or logs.
fn run_node_agent(
    panel: &str,
    token: Option<&str>,
    token_file: Option<&Path>,
    name: Option<&str>,
    identity_dir: Option<&Path>,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let dir = identity_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(crate::model::data_dir);
    let env_token = std::env::var(crate::node::ENV_NODE_TOKEN).ok();
    let resolved = crate::node::resolve_token(token, env_token.as_deref(), token_file, &dir)
        .map_err(|error| {
            Failure::hint(
                error,
                "Copy the node token from the Nodes dialog in Crafthost and pass it once with --token (it is saved for the next start), set CRAFTHOST_NODE_TOKEN, or put it into the token file.",
            )
        })?;
    if (token.is_some() || env_token.is_some()) && token_file.is_none() {
        if let Err(error) = crate::node::NodeToken::store(&dir, &resolved.token) {
            crate::applog::info(&format!(
                "Could not save the node token for the next start: {}",
                crate::redact::text(&error)
            ));
        } else {
            let _ = writeln!(
                out,
                "Saved the node token to {} for the next start.",
                dir.join(crate::node::NODE_TOKEN_FILE).display()
            );
        }
    }
    let node_name = match name.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => name.to_string(),
        None => {
            crate::node::ensure_identity(&dir)
                .map_err(|error| {
                    Failure::new(format!("could not load the node identity: {error}"))
                })?
                .name
        }
    };
    let pin = crate::node::loopback_panel_fingerprint(panel, &dir)
        .map_err(|error| Failure::hint(error, "Use the panel's https:// proxy address, or start the local panel once so it creates its certificate."))?;
    let _ = writeln!(out, "Using node token from {}.", resolved.source);
    let _ = out.flush();
    let config = crate::node::AgentConfig::new(panel, &resolved.token, &node_name);
    crate::platform::install_shutdown_handler();
    let stop = Arc::new(AtomicBool::new(false));
    let transport = crate::node::HttpAgentTransport::with_panel_fingerprint(pin);
    let backend = crate::node::SystemBackend::new(&dir);
    crate::node::run_agent(&config, &transport, &backend, &stop, out).map_err(Failure::new)
}

/// Runs the legacy HTTPS node listener with the enrollment and RPC endpoints.
/// It binds loopback only unless the operator passes an explicit `--bind`
/// address. The token is loaded or generated on first start and never written
/// to output or logs.
fn run_node_serve(
    bind: IpAddr,
    port: u16,
    identity_dir: Option<&Path>,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let dir = identity_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(crate::model::data_dir);
    let identity = crate::node::ensure_identity(&dir)
        .map_err(|error| Failure::new(format!("could not load the node identity: {error}")))?;
    let tls_identity = crate::node::TlsIdentity::load_or_create(&dir, "node", "crafthost-node")
        .map_err(|error| Failure::new(format!("could not load the node certificate: {error}")))?;
    let local = Arc::new(crate::node::LocalNode::with_data_root(
        &egui::Context::default(),
        identity.clone(),
        crate::process_state::state_dir(),
        dir.clone(),
    ));
    let server =
        crate::node::NodeAgentServer::start(local, dir, identity.clone(), tls_identity, bind, port)
            .map_err(|error| {
                if error.contains("already in use") {
                    Failure::hint(
                        error,
                        "Choose another port with --port, or stop the process that uses it.",
                    )
                } else {
                    Failure::new(error)
                }
            })?;
    let display_host = if bind.is_ipv6() {
        format!("[{bind}]")
    } else {
        bind.to_string()
    };
    let _ = writeln!(out, "Crafthost node {} ({})", identity.name, identity.id);
    let _ = writeln!(
        out,
        "Listening on https://{display_host}:{}",
        server.local_addr().port()
    );
    let _ = writeln!(out, "Press Ctrl+C to stop.");
    let _ = out.flush();
    server.wait_forever();
}

/// Prints a short-lived pairing code for this node. No socket is opened and
/// the raw code is shown only in this output; the stored offer keeps hashes,
/// the HTTPS address, the port and the TLS certificate fingerprint.
fn run_node_pair(
    address: &str,
    port: u16,
    identity_dir: Option<&Path>,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let dir = identity_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(crate::model::data_dir);
    let identity = crate::node::ensure_identity(&dir)
        .map_err(|error| Failure::new(format!("could not load the node identity: {error}")))?;
    let tls_identity = crate::node::TlsIdentity::load_or_create(&dir, "node", "crafthost-node")
        .map_err(|error| Failure::new(format!("could not load the node certificate: {error}")))?;
    let mut offers = crate::node::PairingOffers::load(&dir)
        .map_err(|error| Failure::new(format!("could not load pairing codes: {error}")))?;
    let now = crate::schedule::unix_now();
    let issued = offers
        .issue(
            &identity,
            address,
            port,
            &tls_identity.fingerprint,
            now,
            crate::node::PAIRING_TTL_SECS,
        )
        .map_err(Failure::new)?;
    offers
        .save(&dir)
        .map_err(|error| Failure::new(format!("could not save the pairing code: {error}")))?;
    let join_token = crate::node::pairing_join_token(&issued.code).map_err(Failure::new)?;
    crate::node::NodeToken::store(&dir, &join_token)
        .map_err(|error| Failure::new(format!("could not store the node token: {error}")))?;
    let link = issued.pairing_link().map_err(Failure::new)?;
    let _ = writeln!(out, "Pair this device");
    let _ = writeln!(out, "Pairing code: {}", issued.display_code());
    let _ = writeln!(out, "Valid for 10 minutes, single use.");
    let _ = writeln!(out, "Address: {}", issued.offer.address);
    let _ = writeln!(out, "Port: {}", issued.offer.port);
    let _ = writeln!(
        out,
        "Certificate fingerprint: {}",
        issued.offer.certificate_fingerprint
    );
    let _ = writeln!(out, "Pairing link: {link}");
    let _ = writeln!(
        out,
        "No port is opened. Enter the code under Nodes > Pairing code in Crafthost; on another computer, paste the pairing link there instead."
    );
    let _ = writeln!(
        out,
        "Then start the outbound agent on this device: crafthost node --panel https://127.0.0.1:8443"
    );
    let _ = out.flush();
    Ok(())
}

/// Builds a CLI app and applies the local login policy:
///
/// * No local accounts yet: the single local owner install stays frictionless
///   and runs in memory as before.
/// * Exactly one account and it is a passwordless Owner: sign in as that
///   owner automatically on every command.
/// * Otherwise use the saved CLI session (separate from the desktop session in
///   the central panel store) and require `crafthost login` when it is missing
///   or points at a removed account.
// Hidden process host for CLI-started servers. It is the parent of the JVM,
// so it owns the server's stdin pipe for the whole server lifetime. Commands
// from the spool folder (including `stop` from a later CLI invocation) are
// written straight to that pipe, and the server's output flows through this
// process to the CLI while it is attached.
fn run_server_host(control: &Path) -> i32 {
    let Some(launch) = crate::process_state::read_console_launch(control) else {
        crate::process_state::write_console_launch_error(
            control,
            "Could not read the server launch command.",
        );
        return 1;
    };
    let mut cmd = crate::minecraft::command(&launch.program);
    cmd.args(&launch.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    if let Some(cwd) = &launch.cwd {
        cmd.current_dir(cwd);
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(error) => {
            crate::process_state::write_console_launch_error(
                control,
                &format!("Could not launch Java: {error}"),
            );
            return 1;
        }
    };
    let pid = child.id();
    let _ = crate::process_state::write_console_pid_to_dir(control, pid);
    let mut stdin = child.stdin.take();
    let mut stopping = false;
    loop {
        if !stopping {
            for command in crate::process_state::take_control_commands(control) {
                if let Some(pipe) = stdin.as_mut() {
                    if writeln!(pipe, "{command}")
                        .and_then(|_| pipe.flush())
                        .is_err()
                    {
                        stdin = None;
                    }
                }
                if matches!(command.as_str(), "stop" | "end") {
                    stopping = true;
                    break;
                }
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => return status.code().unwrap_or(1),
            Ok(None) => {}
            Err(_) => return 1,
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

fn cli_app(config: AppConfig, identity_dir: Option<&Path>) -> Result<App, Failure> {
    let mut app = headless_app(config);
    if REAL_CLI.load(std::sync::atomic::Ordering::SeqCst) {
        app.set_console_helper(std::env::current_exe().ok());
    }
    if let Some(dir) = identity_dir {
        load_cli_identity(&mut app, dir)?;
    }
    Ok(app)
}

/// Applies the same local identity policy to an existing app, used by the
/// terminal interface and by `cli_app` for plain commands.
pub(crate) fn load_cli_identity(app: &mut App, dir: &Path) -> Result<(), Failure> {
    let Some(store) = UserStore::load_from(dir).map_err(|error| {
        Failure::hint(
            format!("could not read local accounts: {error}"),
            "Check the panel data file in the Crafthost data folder, then try again.",
        )
    })?
    else {
        return Ok(());
    };
    let single_passwordless_owner = store.users.len() == 1
        && store.users[0].role == Role::Owner
        && !store.users[0].has_password();
    let auto = single_passwordless_owner.then(|| store.users[0].id.clone());
    let saved = users::load_cli_session(dir)
        .filter(|id| store.find(id).is_some_and(|user| user.is_enabled()));
    let session = auto.or(saved);
    app.users = store;
    app.identity_persisted = true;
    if session.is_none() {
        return Err(Failure::hint(
            "you are not signed in for command-line commands.",
            "Run crafthost login <user> once. The CLI keeps its own session, separate from the desktop app.",
        ));
    }
    app.session = session;
    Ok(())
}

fn read_prompt(
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    label: &str,
) -> Result<String, Failure> {
    let _ = write!(out, "{label}: ");
    let _ = out.flush();
    let mut line = String::new();
    let read = input.read_line(&mut line).map_err(|error| {
        Failure::hint(
            format!("could not read {label}: {error}"),
            "Provide the user name and password on standard input.",
        )
    })?;
    if read == 0 {
        return Err(Failure::hint(
            format!("{label} was not provided."),
            "Run crafthost login <user> and enter the password on standard input.",
        ));
    }
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

fn cli_login(
    dir: &Path,
    username: Option<String>,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let Some(store) = UserStore::load_from(dir).map_err(|error| {
        Failure::hint(
            format!("could not read local accounts: {error}"),
            "Check the panel data file in the Crafthost data folder, then try again.",
        )
    })?
    else {
        return Err(Failure::hint(
            "no local accounts exist yet.",
            "Open the desktop app once so the local owner account is created, then try again.",
        ));
    };
    let username = match username {
        Some(name) => name,
        None => read_prompt(input, out, "User name")?,
    };
    let password = read_prompt(input, out, "Password")?;
    let user = store.authenticate(&username, &password).ok_or_else(|| {
        Failure::hint(
            "wrong user name or password.",
            "Check the account name and password, then try crafthost login again.",
        )
    })?;
    users::save_cli_session(dir, &user.id).map_err(|error| {
        Failure::hint(
            format!("could not save the CLI session: {error}"),
            "Check that the Crafthost data folder is writable, then try again.",
        )
    })?;
    let entry = AuditEntry::new(
        &user.username,
        &user.id,
        audit::action::SIGN_IN,
        "CLI session",
        "Command line login",
    );
    if let Err(error) = audit::append_in(dir, &entry) {
        crate::applog::info(&format!("Audit log write failed: {error}"));
    }
    let _ = writeln!(
        out,
        "Signed in as {} ({}).",
        user.username,
        user.role.label()
    );
    Ok(())
}

fn cli_logout(dir: &Path, out: &mut dyn Write) -> Result<(), Failure> {
    let user = users::load_cli_session(dir).and_then(|id| {
        UserStore::load_from(dir)
            .ok()
            .flatten()
            .and_then(|store| store.find(&id).cloned())
    });
    users::clear_cli_session(dir);
    if let Some(user) = user {
        let entry = AuditEntry::new(
            &user.username,
            &user.id,
            audit::action::SIGN_OUT,
            "CLI session",
            "Command line logout",
        );
        if let Err(error) = audit::append_in(dir, &entry) {
            crate::applog::info(&format!("Audit log write failed: {error}"));
        }
    }
    let _ = writeln!(out, "Signed out of the CLI.");
    Ok(())
}

fn resolve_visible_server(app: &App, name: &str) -> Result<String, Failure> {
    let id = resolve_server(&app.cfg, name)?;
    if !app.can_view_server(&id) {
        let server = app
            .cfg
            .find(&id)
            .map(|server| server.name.clone())
            .unwrap_or_else(|| name.to_string());
        let hint = match app.current_user() {
            Some(user) => format!(
                "Signed in as {}. Ask the server owner for a share, or sign in as another user with crafthost login <user>.",
                user.username
            ),
            None => "Ask the server owner for a share.".to_string(),
        };
        return Err(Failure::hint(
            format!("{server} is not shared with this account."),
            hint,
        ));
    }
    Ok(id)
}

pub(crate) fn require_control(app: &App, id: &str) -> Result<(), Failure> {
    if app.can_control_server(id) {
        return Ok(());
    }
    let name = cfg_name(app, id)?;
    if app.can_view_server(id) {
        Err(Failure::hint(
            format!("you only have view access to {name}."),
            "Starting, stopping, restarting and backups need control access. Ask the server owner for control.",
        ))
    } else {
        Err(Failure::hint(
            format!("{name} is not shared with this account."),
            "Ask the server owner for access.",
        ))
    }
}

fn same_server_name(left: &str, right: &str) -> bool {
    left.trim().to_lowercase() == right.trim().to_lowercase()
}

fn resolve_server(config: &AppConfig, name: &str) -> Result<String, Failure> {
    let matches: Vec<&ServerConfig> = config
        .servers
        .iter()
        .filter(|server| same_server_name(&server.name, name))
        .collect();
    match matches.as_slice() {
        [] => Err(Failure::hint(
            format!("no server is named {name}."),
            "Run crafthost list to see the configured server names.",
        )),
        [server] => Ok(server.id.clone()),
        _ => Err(Failure::hint(
            format!("more than one server is named {name}."),
            "Rename one of the duplicate entries in the desktop app and try again.",
        )),
    }
}

fn print_list(app: &mut App, out: &mut dyn Write) -> Result<(), Failure> {
    if app.cfg.servers.is_empty() {
        let _ = writeln!(out, "No servers are configured.");
        let _ = writeln!(
            out,
            "Create one with: crafthost create <name> --software paper --version <v> --port <p> --ram <size>"
        );
        return Ok(());
    }
    let visible: Vec<String> = app
        .cfg
        .servers
        .iter()
        .filter(|server| app.can_view_server(&server.id))
        .map(|server| server.id.clone())
        .collect();
    if visible.is_empty() {
        let _ = writeln!(out, "No servers are shared with this account.");
        return Ok(());
    }
    let _ = writeln!(
        out,
        "{:<24} {:<20} {:<10} {:<10} {:>5}",
        "NAME", "STATE", "VERSION", "SOFTWARE", "PORT"
    );
    for id in visible {
        let Some(server) = app.cfg.find(&id).cloned() else {
            continue;
        };
        let node_offline = app.server_node_offline(&id);
        let state_label = if node_offline {
            "Node offline".to_string()
        } else {
            app.status_of(&id).label().to_string()
        };
        let remote = app.server_is_remote(&id);
        if remote && !node_offline {
            app.load_server(&id);
        }
        let port = if remote {
            if node_offline {
                "-".to_string()
            } else {
                app.server_ui
                    .get(&id)
                    .map(|ui| ui.port.to_string())
                    .unwrap_or_else(|| "-".to_string())
            }
        } else {
            crate::software::configured_port(&server.dir, &server.software).to_string()
        };
        let _ = writeln!(
            out,
            "{:<24} {:<20} {:<10} {:<10} {:>5}",
            server.name,
            state_label,
            if server.version.is_empty() {
                "-"
            } else {
                server.version.as_str()
            },
            if server.software.is_empty() {
                "-"
            } else {
                server.software.as_str()
            },
            port
        );
    }
    Ok(())
}

fn print_status(app: &mut App, id: &str, out: &mut dyn Write) -> Result<(), Failure> {
    let server = app
        .cfg
        .find(id)
        .cloned()
        .ok_or_else(|| Failure::new("that server is no longer configured."))?;
    let node_offline = app.server_node_offline(id);
    let state_label = if node_offline {
        "Node offline".to_string()
    } else {
        app.status_of(id).label().to_string()
    };
    let port = if app.server_is_remote(id) {
        if !node_offline {
            app.load_server(id);
        }
        if node_offline {
            "-".to_string()
        } else {
            app.server_ui
                .get(id)
                .map(|ui| ui.port.to_string())
                .unwrap_or_else(|| "-".to_string())
        }
    } else {
        crate::software::configured_port(&server.dir, &server.software).to_string()
    };
    let (pid, uptime, players) = app
        .runtimes
        .get(id)
        .map(|runtime| {
            (
                runtime.pid(),
                runtime.uptime_secs(),
                runtime.cache.online_count,
            )
        })
        .unwrap_or((None, None, None));
    let _ = writeln!(out, "Name: {}", server.name);
    let _ = writeln!(out, "State: {state_label}");
    if node_offline {
        let _ = writeln!(out, "Last contact: {}", app.server_last_contact_label(id));
    }
    let _ = writeln!(
        out,
        "Software: {} {}",
        if server.software.is_empty() {
            "-"
        } else {
            server.software.as_str()
        },
        if server.version.is_empty() {
            "-"
        } else {
            server.version.as_str()
        }
    );
    let _ = writeln!(out, "Folder: {}", server.dir.display());
    let _ = writeln!(out, "Port: {port}");
    let _ = writeln!(out, "Memory: {} MB", server.memory_max_mb);
    if let Some(pid) = pid {
        let _ = writeln!(out, "PID: {pid}");
    }
    if let Some(uptime) = uptime {
        let _ = writeln!(out, "Uptime: {}", format_duration(uptime));
    }
    if let Some(players) = players {
        let _ = writeln!(out, "Players online: {players}");
    }
    if let Some(note) = app
        .runtimes
        .get(id)
        .and_then(|runtime| runtime.cache.exit_note.clone())
    {
        let _ = writeln!(out, "Last exit: {note}");
    }
    Ok(())
}

fn format_duration(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let seconds = seconds % 60;
    if hours > 0 {
        format!("{hours}h {minutes}m {seconds}s")
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
    }
}

fn print_jobs(app: &App, seen: &mut HashMap<String, String>, out: &mut dyn Write) {
    for job in &app.jobs {
        if job.finished {
            continue;
        }
        let Ok(progress) = job.progress.lock() else {
            continue;
        };
        let key = format!("{}:{}", job.label, progress.message);
        if seen.insert(job.label.clone(), key.clone()).as_deref() == Some(key.as_str()) {
            continue;
        }
        let percent = (progress.fraction.clamp(0.0, 1.0) * 100.0).round() as u32;
        let _ = writeln!(out, "  [{percent:>3}%] {}: {}", job.label, progress.message);
        let _ = out.flush();
    }
}

fn offline_node_failure(app: &App, id: &str, name: &str) -> Option<Failure> {
    app.server_offline_reason(id).map(|reason| {
        Failure::hint(
            format!("{name} is not available: {reason}"),
            "Open the Nodes tab in the desktop app to check the node, then try again.",
        )
    })
}

fn start_and_wait(app: &mut App, id: &str, out: &mut dyn Write) -> Result<(), Failure> {
    let name = cfg_name(app, id)?;
    if let Some(failure) = offline_node_failure(app, id, &name) {
        return Err(failure);
    }
    if app.live_status_of(id).is_active() {
        return Err(Failure::hint(
            format!("{name} is already running."),
            format!("Use crafthost stop \"{name}\" before starting it again."),
        ));
    }
    let _ = writeln!(out, "Starting {name}...");
    let _ = out.flush();
    app.action_error = None;
    app.log_audit(audit::action::SERVER_START, name.clone(), "Start requested");
    app.start_server_with_firewall(id, false);
    let deadline = Instant::now() + Duration::from_secs(600);
    let mut seen = HashMap::new();
    let mut quiet_since = Instant::now();
    loop {
        app.cli_poll();
        print_jobs(app, &mut seen, out);
        if let Some(error) = app.action_error.take() {
            return Err(Failure::hint(
                format!("{name} did not start: {error}"),
                format!("Run crafthost logs \"{name}\" to see the server output."),
            ));
        }
        if app.eula_prompt.as_deref() == Some(id) {
            let eula = app
                .cfg
                .find(id)
                .map(|server| server.dir.join("eula.txt"))
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "eula.txt in the server folder".to_string());
            return Err(Failure::hint(
                format!("{name} needs the Minecraft EULA to be accepted."),
                format!("Set eula=true in {eula} once, then run start again."),
            ));
        }
        if app
            .firewall_prompt
            .as_ref()
            .is_some_and(|prompt| prompt.server_id == id)
        {
            return Err(Failure::hint(
                format!("{name} is waiting for a Windows Firewall decision."),
                "Open the desktop app once and answer the firewall question. Then start it from the CLI again.",
            ));
        }
        let state = app.live_status_of(id);
        if state == Status::Running {
            let _ = writeln!(out, "{name} is online.");
            return Ok(());
        }
        if !state.is_active() {
            let busy = app.jobs.iter().any(|job| !job.finished);
            if !busy {
                if quiet_since.elapsed() > Duration::from_secs(4) {
                    return Err(Failure::hint(
                        format!("{name} stopped before it became online."),
                        format!("Run crafthost logs \"{name}\" to see the reason."),
                    ));
                }
            } else {
                quiet_since = Instant::now();
            }
        } else {
            quiet_since = Instant::now();
        }
        if Instant::now() >= deadline {
            return Err(Failure::hint(
                format!("{name} did not become online within 10 minutes."),
                format!("Check crafthost status \"{name}\" and its logs, then try again."),
            ));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn stop_and_wait(app: &mut App, id: &str, out: &mut dyn Write) -> Result<(), Failure> {
    let name = cfg_name(app, id)?;
    if let Some(failure) = offline_node_failure(app, id, &name) {
        return Err(failure);
    }
    if !app.live_status_of(id).is_active() {
        let _ = writeln!(out, "{name} is already offline.");
        return Ok(());
    }
    let _ = writeln!(out, "Stopping {name}...");
    let _ = out.flush();
    app.stop_server(id);
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        app.cli_poll();
        if !app.live_status_of(id).is_active() {
            let _ = writeln!(out, "{name} is offline.");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(Failure::hint(
        format!("{name} did not stop within 60 seconds."),
        format!("Run crafthost status \"{name}\" to check it, or stop it from the desktop app."),
    ))
}

fn restart_and_wait(app: &mut App, id: &str, out: &mut dyn Write) -> Result<(), Failure> {
    let name = cfg_name(app, id)?;
    if let Some(failure) = offline_node_failure(app, id, &name) {
        return Err(failure);
    }
    if !app.live_status_of(id).is_active() {
        return Err(Failure::hint(
            format!("{name} is not running, so there is nothing to restart."),
            format!("Start it with: crafthost start \"{name}\""),
        ));
    }
    let _ = writeln!(out, "Restarting {name}...");
    let _ = out.flush();
    app.action_error = None;
    if let crate::schedule::RestartResult::Failed(error) = app.restart_server(id) {
        return Err(Failure::hint(
            format!("{name} could not be restarted: {error}"),
            format!("Run crafthost logs \"{name}\" to see the server output."),
        ));
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        app.cli_poll();
        if !app.live_status_of(id).is_active() {
            return start_and_wait(app, id, out);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(Failure::hint(
        format!("{name} did not stop for the restart within 60 seconds."),
        format!("Run crafthost status \"{name}\" for its current state."),
    ))
}

fn switch_server(
    app: &mut App,
    options: SwitchOptions,
    probes: &CreateProbes,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let id = resolve_visible_server(app, &options.server)?;
    require_control(app, &id)?;
    let name = cfg_name(app, &id)?;
    if let Some(failure) = offline_node_failure(app, &id, &name) {
        return Err(failure);
    }
    if app.server_is_remote(&id) {
        return Err(Failure::hint(
            format!("{name} is on a remote node; switching its software needs local files."),
            "Run the switch on the node computer, or switch it in the desktop app there.",
        ));
    }
    let cfg = app
        .cfg
        .find(&id)
        .cloned()
        .ok_or_else(|| Failure::new("that server is no longer configured."))?;
    if app.live_status_of(&id).is_active() {
        return Err(Failure::hint(
            format!("{name} is running. Stop it before switching its software."),
            format!("Run: crafthost stop \"{name}\""),
        ));
    }
    if app.pro_mode_in_effect(&id) {
        return Err(Failure::hint(
            format!("{name} uses Pro mode, which keeps its jar and launch under your control."),
            "Turn Pro mode off in the desktop app before switching it.",
        ));
    }
    let supported_source = Software::is_supported_software(&cfg.software);
    if !supported_source && !options.accept_loader_replacement {
        return Err(Failure::hint(
            format!(
                "{name} uses an imported or unknown server jar ({}).",
                if cfg.software.is_empty() {
                    "unknown software"
                } else {
                    &cfg.software
                }
            ),
            "Pass --accept-loader-replacement to confirm replacing the server jar.",
        ));
    }
    let target_software = match &options.software {
        Some(label) => Software::from_label(label),
        None if supported_source => Software::from_label(&cfg.software),
        None => {
            return Err(Failure::hint(
                format!("{name} does not use one of the six switch targets."),
                "Pass --software with vanilla, paper, fabric, quilt, forge or neoforge.",
            ))
        }
    };
    let target_version = options
        .version
        .clone()
        .unwrap_or_else(|| cfg.version.clone());
    if target_version.trim().is_empty() {
        return Err(Failure::hint(
            format!("{name} has no Minecraft version recorded."),
            "Pass --version with a Minecraft version, for example --version 1.21.4.",
        ));
    }
    if target_version.trim() == cfg.version.trim()
        && target_software
            .label()
            .eq_ignore_ascii_case(cfg.software.trim())
    {
        return Err(Failure::hint(
            format!(
                "{name} already uses {} for Minecraft {}.",
                target_software.label(),
                target_version
            ),
            "Pass a different --software or --version.",
        ));
    }

    let versions = match &probes.switch_versions {
        Some(versions) => versions.clone(),
        None => {
            let _ = writeln!(out, "Loading the Minecraft version list...");
            let _ = out.flush();
            crate::minecraft::fetch_versions().map_err(|error| {
                Failure::hint(
                    format!("could not load the Minecraft version list: {error:#}"),
                    "Check the internet connection, then try the switch again.",
                )
            })?
        }
    };
    let Some(entry) = versions
        .iter()
        .find(|entry| entry.id == target_version)
        .cloned()
    else {
        let newest = versions
            .first()
            .map(|entry| entry.id.clone())
            .unwrap_or_else(|| "1.21.4".to_string());
        return Err(Failure::hint(
            format!("Minecraft {target_version} is not in the live version list."),
            format!("Use --version with a version from the list, for example {newest}."),
        ));
    };
    app.version_list = versions;
    if let Some(warning) =
        migration::downgrade_warning(world_import::world_version(&cfg.dir).as_deref(), &entry.id)
    {
        if !options.accept_downgrade {
            return Err(Failure::hint(
                warning,
                "Pass --accept-downgrade if you understand the risk and want to switch anyway.",
            ));
        }
    }

    if target_software.needs_java_installer() {
        let required = crate::loader::required_java_for_game(&entry.id);
        if app.java_for(&cfg, Some(required)).is_none() {
            if let Some(error) = &probes.java_download_error {
                return Err(Failure::hint(
                    format!(
                        "{} needs Java {required} for its installer, but it could not be prepared: {error}",
                        target_software.label()
                    ),
                    "Install that Java runtime in the desktop app, then try the switch again.",
                ));
            }
            let _ = writeln!(
                out,
                "Java {required} is needed for {}. Preparing Java {required}...",
                target_software.label()
            );
            let _ = out.flush();
            app.selected = Some(id.clone());
            app.install_java(required);
            let deadline = Instant::now() + Duration::from_secs(15 * 60);
            let mut seen = HashMap::new();
            loop {
                app.cli_poll();
                print_jobs(app, &mut seen, out);
                if let Some(error) = app.java_setup.error.clone() {
                    return Err(Failure::hint(
                        format!("could not prepare Java {required}: {error}"),
                        "Install Java in the desktop app, then try the switch again.",
                    ));
                }
                if app.java_setup.done || app.java_setup.installed.is_some() {
                    break;
                }
                if Instant::now() >= deadline {
                    return Err(Failure::hint(
                        format!("preparing Java {required} did not finish within 15 minutes."),
                        "Check the internet connection, then try the switch again.",
                    ));
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    }

    app.selected = Some(id.clone());
    app.migration.acknowledge_loader = options.accept_loader_replacement;
    app.migration.acknowledge_downgrade = options.accept_downgrade;
    let _ = writeln!(
        out,
        "Switching {} from {} {} to {} {}...",
        name,
        if cfg.software.is_empty() {
            "unknown"
        } else {
            &cfg.software
        },
        if cfg.version.is_empty() {
            "unknown"
        } else {
            &cfg.version
        },
        target_software.label(),
        target_version
    );
    let _ = out.flush();
    app.migrate_server(&id, target_version.clone(), target_software);
    let Some((progress, _label)) = app.jobs.iter().rev().find_map(|job| {
        if !job.finished && matches!(&job.kind, crate::app::JobKind::Migration { .. }) {
            Some((job.progress.clone(), job.label.clone()))
        } else {
            None
        }
    }) else {
        let detail = app
            .toasts
            .iter()
            .rev()
            .find(|toast| toast.error)
            .map(|toast| toast.text.clone())
            .or_else(|| app.action_error.clone())
            .unwrap_or_else(|| "the switch could not start.".to_string());
        return Err(Failure::hint(
            detail,
            "Check that the server is stopped, not in Pro mode, and no other job is running for it.",
        ));
    };
    let deadline = Instant::now() + Duration::from_secs(20 * 60);
    let mut seen = HashMap::new();
    loop {
        app.cli_poll();
        print_jobs(app, &mut seen, out);
        let (done, error) = {
            let Ok(guard) = progress.lock() else {
                return Err(Failure::new("the switch progress was lost."));
            };
            (guard.done, guard.error.clone())
        };
        if done {
            if let Some(error) = error {
                if error.starts_with("Switch cancelled") {
                    return Err(Failure::new(error));
                }
                return Err(Failure::hint(
                    format!("the switch of {name} failed: {error}"),
                    format!(
                        "The safety backup is in {}. Check that the server is stopped and the internet connection works, then try again.",
                        cfg.dir.join("backups").display()
                    ),
                ));
            }
            let report = app.switch_report.clone().or_else(|| {
                migration::load_report(&migration::report_path(&crate::model::data_dir(), &id))
            });
            let Some(report) = report else {
                return Err(Failure::new(
                    "the switch finished, but its report could not be read.",
                ));
            };
            print_switch_report(out, &name, &report)?;
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(Failure::hint(
                format!("the switch of {name} did not finish within 20 minutes."),
                "Check the internet connection, then try again from the desktop app.",
            ));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn print_switch_report(
    out: &mut dyn Write,
    name: &str,
    report: &migration::Report,
) -> Result<(), Failure> {
    let _ = writeln!(
        out,
        "Switched {name} to {} (Minecraft {}).",
        report.software.label(),
        report.target_version
    );
    let _ = writeln!(out, "Safety backup: {}", report.backup.display());
    if let Some(previous) = &report.previous_jar {
        let _ = writeln!(out, "Previous jar: {}", previous.display());
    }
    if let Some(build) = &report.loader_build {
        let _ = writeln!(out, "Loader build: {build}");
    }
    if let Some(warning) = &report.downgrade_warning {
        let _ = writeln!(out, "Warning: {warning}");
    }
    let count = |action: migration::ContentAction| {
        report
            .content
            .iter()
            .filter(|outcome| outcome.action == action)
            .count()
    };
    let _ = writeln!(
        out,
        "Content: {} changed - {} kept - {} disabled - {} skipped",
        count(migration::ContentAction::Moved),
        count(migration::ContentAction::Kept),
        count(migration::ContentAction::Disabled),
        count(migration::ContentAction::Skipped)
    );
    for outcome in &report.content {
        let extra = outcome
            .new_file
            .as_ref()
            .map(|new_file| format!(" New file: {new_file}."))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "  [{}] {} ({}) - {}{}",
            outcome.action.label().to_uppercase(),
            outcome.file,
            outcome.project,
            outcome.reason,
            extra
        );
    }
    for note in &report.notes {
        let _ = writeln!(out, "Note: {note}");
    }
    Ok(())
}

fn backup_and_wait(app: &mut App, id: &str, out: &mut dyn Write) -> Result<(), Failure> {
    let name = cfg_name(app, id)?;
    if let Some(failure) = offline_node_failure(app, id, &name) {
        return Err(failure);
    }
    let was_running = app.live_status_of(id).is_active();
    if was_running {
        // A live world must not be copied. Stopping uses the normal save
        // path, and the server starts again after the archive is written.
        let _ = writeln!(
            out,
            "Stopping {name} first so the world is saved before the copy..."
        );
        let _ = out.flush();
        stop_and_wait(app, id, out)?;
    }
    let result = backup_job(app, id, &name, out);
    if was_running {
        let _ = writeln!(out, "Starting {name} again...");
        let _ = out.flush();
        if let Err(start_error) = start_and_wait(app, id, out) {
            return match result {
                Ok(()) => Err(start_error),
                Err(backup_error) => Err(Failure::new(format!(
                    "{}; {name} also did not start again: {}",
                    backup_error.message, start_error.message
                ))),
            };
        }
    }
    result
}

fn backup_job(app: &mut App, id: &str, name: &str, out: &mut dyn Write) -> Result<(), Failure> {
    let _ = writeln!(out, "Backing up {name}...");
    let _ = out.flush();
    app.create_backup(id);
    let progress = app
        .jobs
        .iter()
        .find(|job| {
            !job.finished
                && matches!(&job.kind, crate::app::JobKind::Backup { server_id, .. } if server_id == id)
        })
        .map(|job| job.progress.clone())
        .ok_or_else(|| {
            Failure::hint(
                format!("{name} cannot start a backup right now."),
                "Wait for any running job on this server to finish, then try again.",
            )
        })?;
    let deadline = Instant::now() + Duration::from_secs(900);
    let mut seen = HashMap::new();
    loop {
        app.cli_poll();
        print_jobs(app, &mut seen, out);
        let (done, message, error) = {
            let Ok(guard) = progress.lock() else {
                return Err(Failure::new("the backup progress was lost."));
            };
            (guard.done, guard.message.clone(), guard.error.clone())
        };
        if done {
            if let Some(error) = error {
                return Err(Failure::hint(
                    format!("the backup of {name} failed: {error}"),
                    "Check free disk space and that the server folder is writable, then try again.",
                ));
            }
            let _ = writeln!(out, "Backup of {name} finished: {message}");
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(Failure::hint(
                format!("the backup of {name} did not finish within 15 minutes."),
                "Check free disk space, then try again from the desktop app.",
            ));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn print_logs(app: &mut App, id: &str, follow: bool, out: &mut dyn Write) -> Result<(), Failure> {
    let cfg = app
        .cfg
        .find(id)
        .cloned()
        .ok_or_else(|| Failure::new("that server is no longer configured."))?;
    if app.server_is_remote(id) {
        if let Some(failure) = offline_node_failure(app, id, &cfg.name) {
            return Err(failure);
        }
        app.refresh_remote_server(id);
        let lines = app.runtime(id).cache.logs.clone();
        if lines.is_empty() {
            return Err(Failure::hint(
                format!("{} has no console output yet.", cfg.name),
                format!("Start it once with: crafthost start \"{}\"", cfg.name),
            ));
        }
        let mut last_seq = 0u64;
        for line in &lines {
            last_seq = last_seq.max(line.seq);
            let _ = writeln!(out, "{}", line.text);
        }
        let _ = out.flush();
        if !follow {
            return Ok(());
        }
        loop {
            std::thread::sleep(Duration::from_millis(500));
            app.refresh_remote_server(id);
            for line in app.runtime(id).cache.logs.clone() {
                if line.seq > last_seq {
                    last_seq = line.seq;
                    let _ = writeln!(out, "{}", line.text);
                }
            }
            let _ = out.flush();
        }
    }
    let path = cfg.dir.join("logs").join("latest.log");
    let active = app.live_status_of(id).is_active();
    let lines = match read_log_tail(&path, 200, active) {
        Ok(lines) => lines,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(Failure::hint(
                format!("{} has no logs/latest.log yet.", cfg.name),
                format!("Start it once with: crafthost start \"{}\"", cfg.name),
            ))
        }
        Err(error) => {
            return Err(Failure::hint(
                format!("could not read {}: {error}", path.display()),
                "Check that the server folder is readable.",
            ))
        }
    };
    for line in &lines {
        let _ = writeln!(out, "{line}");
    }
    if !active {
        if let Some(crash) = crate::crash::explain(&cfg.dir) {
            let _ = writeln!(out);
            let _ = writeln!(out, "Crash found: {}", crash.title);
            let _ = writeln!(out, "What happened: {}", crash.what_happened);
            let _ = writeln!(out, "What to do: {}", crash.what_to_do);
        }
    }
    let _ = out.flush();
    if !follow {
        return Ok(());
    }
    follow_log(&path, out)
}

fn follow_log(path: &Path, out: &mut dyn Write) -> Result<(), Failure> {
    let deadline = Instant::now() + Duration::from_secs(60 * 60 * 24);
    let mut position = fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    let mut pending = Vec::new();
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(250));
        let Ok(meta) = fs::metadata(path) else {
            continue;
        };
        if meta.len() < position {
            position = 0;
            pending.clear();
        }
        if meta.len() == position {
            continue;
        }
        let Ok(mut file) = fs::File::open(path) else {
            continue;
        };
        if file.seek(SeekFrom::Start(position)).is_err() {
            continue;
        }
        let mut chunk = Vec::new();
        if file.read_to_end(&mut chunk).is_err() {
            continue;
        }
        position += chunk.len() as u64;
        pending.extend_from_slice(&chunk);
        while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = pending.drain(..=end).collect();
            let text = String::from_utf8_lossy(&line);
            let _ = writeln!(out, "{}", text.trim_end_matches(['\r', '\n']));
        }
        let _ = out.flush();
    }
    Ok(())
}

fn create_server(
    app: &mut App,
    mut options: CreateOptions,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    probes: &CreateProbes,
) -> Result<(), Failure> {
    if options.guided {
        options = guided_create_options(&app.cfg, &wizard::default_base(), input, out)?;
    }
    let name = options
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| {
            usage(
                "create needs a server name.",
                "Use --name <name>, or run crafthost create with no options.",
            )
        })?
        .to_string();
    if let Some(problem) = wizard::name_problem(&name) {
        return Err(Failure::hint(
            problem,
            "Choose a name with letters and digits.",
        ));
    }
    if app
        .cfg
        .servers
        .iter()
        .any(|server| same_server_name(&server.name, &name))
    {
        return Err(Failure::hint(
            format!("a server is already named {name}."),
            "Choose another name, or remove the existing server in the desktop app.",
        ));
    }
    let software = options.software.as_deref().unwrap_or("paper");
    let flavor = ServerFlavor::from_software(software).ok_or_else(|| {
        usage(
            format!("unsupported software: {software}"),
            "Use paper, vanilla, spigot, bukkit, purpur, pufferfish, leaf, folia, fabric, quilt, forge, neoforge, velocity, bungee_cord, spongevanilla or pumpkin.",
        )
    })?;
    if !matches!(
        flavor,
        ServerFlavor::Vanilla
            | ServerFlavor::Paper
            | ServerFlavor::Fabric
            | ServerFlavor::Quilt
            | ServerFlavor::Forge
            | ServerFlavor::NeoForge
            | ServerFlavor::SpongeVanilla
            | ServerFlavor::Pumpkin
    ) {
        return Err(usage(
            format!("unsupported software: {software}"),
            "Use paper, vanilla, spigot, bukkit, purpur, pufferfish, leaf, folia, fabric, quilt, forge, neoforge, velocity, bungee_cord, spongevanilla or pumpkin.",
        ));
    }

    let folder = options
        .dir
        .clone()
        .unwrap_or_else(|| wizard::default_free_folder(&wizard::default_base(), &name));
    if let Some(problem) = wizard::folder_problem(&folder, &app.cfg.servers) {
        return Err(Failure::hint(
            format!("{problem} Folder: {}", folder.display()),
            "Use --dir with a new or empty folder.",
        ));
    }

    let reserved = reserved_ports(&app.cfg);
    let port_was_default = options.port.is_none();
    let port = options.port.unwrap_or_else(|| {
        wizard::suggest_port(25565, &reserved, crate::minecraft::port_is_available)
    });
    let other_owner = app
        .cfg
        .servers
        .iter()
        .find(|server| crate::software::configured_port(&server.dir, &server.software) == port)
        .map(|server| server.name.as_str());
    let port_free = probes
        .port_free
        .unwrap_or_else(|| crate::minecraft::port_is_available(port));
    if let Some(problem) = wizard::port_problem_with(port, other_owner, port_free) {
        return Err(Failure::hint(
            problem,
            if port_was_default {
                "Port 25565 and the next ports are busy. Use --port with a free port."
            } else {
                "Use --port with a free port, for example --port 25566."
            },
        ));
    }

    let total_ram_mb = probes.total_ram_mb.unwrap_or_else(total_ram_mb);
    let players = wizard::Purpose::Friends.players();
    let ram_mb = options
        .ram_mb
        .unwrap_or_else(|| wizard::recommend_ram(total_ram_mb, players, false));
    if let Some(problem) = wizard::ram_problem(ram_mb, total_ram_mb, players, false) {
        if u64::from(ram_mb) > total_ram_mb.saturating_sub(1024) {
            return Err(Failure::hint(problem, "Use --ram with a smaller value."));
        }
        let _ = writeln!(out, "Note: {problem}");
    }

    let world = options.world.as_deref().map(str::trim).unwrap_or("new");
    let import_world = if world.is_empty() || world.eq_ignore_ascii_case("new") {
        None
    } else {
        if !matches!(
            flavor,
            ServerFlavor::Paper
                | ServerFlavor::Fabric
                | ServerFlavor::Forge
                | ServerFlavor::NeoForge
        ) {
            return Err(usage(
                format!("{} cannot import a Java world.", flavor.label()),
                "Use Paper, Fabric, Forge or NeoForge with --world.",
            ));
        }
        let path = PathBuf::from(world);
        let worlds = world_import::scan(&path).map_err(|error| {
            Failure::hint(
                format!("could not use the world {world}: {error}"),
                "Use --world new, a world folder, or a .zip of one.",
            )
        })?;
        match worlds.as_slice() {
            [] => {
                return Err(Failure::hint(
                    format!("no Minecraft world was found in {world}."),
                    "Choose the world folder itself, or a saves folder with one world.",
                ))
            }
            [source] => Some(source.clone()),
            many => {
                let names = many
                    .iter()
                    .take(6)
                    .map(|source| source.folder_name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(Failure::hint(
                    format!(
                        "{} contains {} worlds: {names}.",
                        path.display(),
                        many.len()
                    ),
                    "Pass one world folder directly with --world.",
                ));
            }
        }
    };
    if let Some(source) = &import_world {
        if let world_import::WorldKind::Folder(world_dir) = &source.kind {
            if folder.starts_with(world_dir) {
                return Err(Failure::hint(
                    format!(
                        "the server folder {} is inside the world folder {}.",
                        folder.display(),
                        world_dir.display()
                    ),
                    "Use --dir with a folder outside the original world.",
                ));
            }
        }
    }

    // Run the shared preflight before any network access. When an explicit
    // version is given, Java can already be checked and downloaded here too.
    let explicit_version = options
        .version
        .as_deref()
        .filter(|version| !version.eq_ignore_ascii_case("latest"));
    let native = flavor.is_native_binary();
    let early_required = explicit_version
        .filter(|_| !native)
        .map(wizard::required_java);
    let early_findings = cli_preflight_findings(
        app,
        explicit_version.unwrap_or(""),
        early_required,
        flavor,
        ram_mb,
        total_ram_mb,
        players,
        port,
        &folder,
        options.accept_eula,
        true,
        None,
        probes,
    );
    if let Some(problem) = early_findings
        .iter()
        .find(|finding| finding.is_problem() && finding.kind != preflight::CheckKind::Java)
    {
        return Err(preflight_failure(problem));
    }
    if let Some(required) = early_required {
        if early_findings
            .iter()
            .any(|finding| finding.kind == preflight::CheckKind::Java && finding.is_problem())
        {
            ensure_java(app, required, probes, out)?;
        }
    }

    let _ = writeln!(out, "Loading the Minecraft version list...");
    let _ = out.flush();
    let versions = crate::minecraft::fetch_versions().map_err(|error| {
        Failure::hint(
            format!("could not load the Minecraft version list: {error:#}"),
            "Check the internet connection, then try again.",
        )
    })?;
    let requested_version = options.version.as_deref().unwrap_or("latest");
    let latest_requested = requested_version.eq_ignore_ascii_case("latest");
    let version = if latest_requested {
        versions
            .iter()
            .find(|entry| entry.kind == "release")
            .map(|entry| entry.id.clone())
            .ok_or_else(|| Failure::new("Mojang returned no stable version."))?
    } else {
        versions
            .iter()
            .find(|entry| entry.id.eq_ignore_ascii_case(requested_version))
            .map(|entry| entry.id.clone())
            .ok_or_else(|| {
                Failure::hint(
                    format!("Minecraft {requested_version} is not in Mojang's version list."),
                    "Run the command again with a released version such as 1.21.4.",
                )
            })?
    };
    app.version_list = versions.clone();
    app.releases = versions.into_iter().map(|entry| entry.id).collect();
    let java = if native {
        0
    } else {
        wizard::required_java(&version)
    };
    if latest_requested && !native {
        ensure_java(app, java, probes, out)?;
    }

    let mut loader_version = String::new();
    if flavor.needs_loader() {
        let _ = writeln!(
            out,
            "Loading {} versions for Minecraft {version}...",
            flavor.label()
        );
        let _ = out.flush();
        let key = crate::loader::LoaderKey {
            flavor,
            game: version.clone(),
        };
        let catalog = crate::loader::fetch_catalog(flavor, &version, &app.loader_sources).map_err(
            |error| {
                Failure::hint(
                    format!("could not load {} versions: {error:#}", flavor.label()),
                    "Check the internet connection, or choose another Minecraft version.",
                )
            },
        )?;
        let Some(first) = catalog.versions.first() else {
            let mut hint = match flavor.alternative_loader() {
                Some(alternative) => format!(
                    "Use --software {} for Minecraft {version}, or choose another Minecraft version.",
                    alternative.label().to_ascii_lowercase()
                ),
                None => "Choose another Minecraft version.".to_string(),
            };
            if let Ok(games) = crate::loader::supported_games(flavor, &app.loader_sources) {
                if let Some(newest) = games.first() {
                    hint.push_str(&format!(
                        " The newest Minecraft version {} supports is {newest}.",
                        flavor.label()
                    ));
                }
            }
            return Err(Failure::hint(
                crate::loader::missing_build_detail(flavor, &version),
                hint,
            ));
        };
        loader_version = first.id.clone();
        app.loader_key = Some(key);
        app.loader_catalog = catalog;
    }

    let checks = cli_preflight_findings(
        app,
        &version,
        (!native).then_some(java),
        flavor,
        ram_mb,
        total_ram_mb,
        players,
        port,
        &folder,
        options.accept_eula,
        true,
        None,
        probes,
    );
    for finding in &checks {
        let prefix = match finding.severity {
            preflight::Severity::Ok => "OK",
            preflight::Severity::Warning => "Note",
            preflight::Severity::Problem => "Problem",
        };
        let _ = writeln!(out, "{prefix}: {}: {}", finding.title, finding.detail);
    }
    if let Some(problem) = checks.iter().find(|finding| finding.is_problem()) {
        return Err(preflight_failure(problem));
    }

    app.new = crate::app::NewServerForm {
        name: name.clone(),
        dir: folder.display().to_string(),
        version: version.clone(),
        server_type: flavor,
        loader_version,
        ram: ram_mb,
        ram_auto: false,
        players,
        port,
        port_auto: false,
        accept_eula: options.accept_eula,
        start_after_create: false,
        experimental: false,
        import_world,
        apply_pro_mode: options.pro_mode,
        online_mode: Some(true),
        ..crate::app::NewServerForm::default()
    };

    let _ = writeln!(
        out,
        "Creating {} {} server {} in {}...",
        flavor.label(),
        version,
        name,
        folder.display()
    );
    let _ = out.flush();
    app.create_server();
    if app.new.pending.is_none() {
        return Err(Failure::hint(
            app.new
                .error
                .clone()
                .unwrap_or_else(|| "the server could not be created.".to_string()),
            format!("Check the folder {} and try again.", folder.display()),
        ));
    }
    let progress = app
        .new
        .pending
        .as_ref()
        .map(|pending| pending.progress.clone());
    let deadline = Instant::now() + Duration::from_secs(20 * 60);
    let mut seen = HashMap::new();
    loop {
        app.cli_poll();
        print_jobs(app, &mut seen, out);
        if app.new.pending.is_none() {
            let created = app.cfg.servers.iter().any(|server| server.dir == folder);
            if created {
                let _ = writeln!(
                    out,
                    "Created {} ({}, Minecraft {}).",
                    name,
                    flavor.label(),
                    version
                );
                let _ = writeln!(out, "Folder: {}", folder.display());
                let _ = writeln!(out, "Port: {port}");
                let _ = writeln!(out, "Memory: {ram_mb} MB");
                if native {
                    let _ = writeln!(
                        out,
                        "Java: not required ({} is a standalone binary)",
                        flavor.label()
                    );
                } else {
                    let _ = writeln!(out, "Java: {java}");
                }
                if !options.accept_eula {
                    let _ = writeln!(
                        out,
                        "EULA: not accepted yet. Accept it on the first start, or create again with --accept-eula."
                    );
                }
                let _ = writeln!(out, "Next:");
                let _ = writeln!(out, "  crafthost list");
                let _ = writeln!(out, "  crafthost start \"{name}\"");
                return Ok(());
            }
            let detail = app
                .new
                .error
                .clone()
                .or_else(|| {
                    progress.as_ref().and_then(|progress| {
                        progress.lock().ok().and_then(|guard| guard.error.clone())
                    })
                })
                .unwrap_or_else(|| "the server creation failed.".to_string());
            return Err(Failure::hint(
                detail,
                format!(
                    "Check the folder {} and the internet connection, then try again.",
                    folder.display()
                ),
            ));
        }
        if Instant::now() >= deadline {
            return Err(Failure::hint(
                format!("creating {name} did not finish within 20 minutes."),
                "Check the internet connection, then try again.",
            ));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Runs the shared preflight checks against live probes and returns the same
/// findings the Server Assistant shows. `loader_ready` is true while the
/// version or loader list is not loaded yet; loader failures return before the
/// final list is printed.
#[allow(clippy::too_many_arguments)]
fn cli_preflight_findings(
    app: &mut App,
    version: &str,
    required_java: Option<u32>,
    software: ServerFlavor,
    ram_mb: u32,
    total_ram_mb: u64,
    players: u32,
    port: u16,
    folder: &Path,
    eula_accepted: bool,
    loader_ready: bool,
    loader_error: Option<&str>,
    probes: &CreateProbes,
) -> Vec<preflight::Finding> {
    let port_owner = app
        .cfg
        .servers
        .iter()
        .find(|server| crate::software::configured_port(&server.dir, &server.software) == port)
        .map(|server| server.name.clone());
    let port_free = probes
        .port_free
        .unwrap_or_else(|| crate::minecraft::port_is_available(port));
    let folder_error = wizard::folder_problem(folder, &app.cfg.servers);
    let disk_free_bytes = probes
        .disk_free_bytes
        .or_else(|| preflight::disk_free_bytes(folder));
    let java_ready = match (required_java, probes.java_ready) {
        (None, _) => true,
        (Some(_), Some(ready)) => ready,
        (Some(required), None) => {
            app.java_list = app.node.scan_java(&app.cfg.servers);
            let majors: Vec<u32> = app
                .java_list
                .iter()
                .filter_map(crate::minecraft::JavaInstall::major)
                .collect();
            preflight::java_ready(&majors, required)
        }
    };
    let existing_tunnels = app
        .cfg
        .servers
        .iter()
        .filter(|server| server.tunnel_enabled)
        .count();
    let (playit_linked, playit_agent_installed) = match probes.playit_ready {
        Some(ready) => (ready, ready),
        None => (app.playit.linked(), app.playit.agent_installed()),
    };
    let input = preflight::Input {
        version,
        software,
        required_java,
        java_ready,
        java_busy: false,
        java_error: probes.java_download_error.as_deref(),
        ram_mb,
        total_ram_mb,
        players,
        modded: false,
        port,
        port_owner: port_owner.as_deref(),
        port_free,
        folder_error: folder_error.as_deref(),
        folder: Some(folder),
        disk_free_bytes,
        eula_accepted,
        existing_tunnels,
        playit_linked,
        playit_agent_installed,
        loader_ready,
        loader_busy: false,
        loader_error,
        remote: false,
        node_capacity_error: None,
    };
    preflight::evaluate(&input)
}

fn preflight_failure(problem: &preflight::Finding) -> Failure {
    let hint = match &problem.fix {
        Some(preflight::Fix::DownloadJava(major)) => format!(
            "Use the desktop app to install Java {major}, or check the internet connection and run create again."
        ),
        Some(preflight::Fix::UseRecommendedRam(mb)) => {
            format!("Use --ram {mb} with the recommended memory size.")
        }
        Some(preflight::Fix::FindFreePort) => {
            "Use --port with a free port, for example --port 25566.".to_string()
        }
        Some(preflight::Fix::ChooseFolder) => {
            "Use --dir with another folder that has enough free space, or free up space on this drive."
                .to_string()
        }
        Some(preflight::Fix::AcceptEula) => {
            "Add --accept-eula to accept the Minecraft EULA.".to_string()
        }
        Some(preflight::Fix::SetUpTunnel) => {
            "Open the desktop app and set up playit.gg in the tunnel card, then run create again."
                .to_string()
        }
        Some(preflight::Fix::ReloadLoader) => {
            "Check the internet connection, then run create again.".to_string()
        }
        Some(preflight::Fix::UseLoader(flavor)) => format!(
            "Run the command again with --software {} for this Minecraft version, or choose another Minecraft version.",
            flavor.label().to_ascii_lowercase()
        ),
        None => "Fix the check above, then run create again.".to_string(),
    };
    Failure::hint(problem.detail.clone(), hint)
}

/// Makes sure the matching Java major is present, either already installed or
/// downloaded through the same shared runtime cache the desktop app uses.
fn ensure_java(
    app: &mut App,
    required: u32,
    probes: &CreateProbes,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let ready = match probes.java_ready {
        Some(ready) => ready,
        None => {
            app.java_list = app.node.scan_java(&app.cfg.servers);
            let majors: Vec<u32> = app
                .java_list
                .iter()
                .filter_map(crate::minecraft::JavaInstall::major)
                .collect();
            preflight::java_ready(&majors, required)
        }
    };
    if ready {
        return Ok(());
    }
    if let Some(error) = &probes.java_download_error {
        return Err(Failure::hint(
            format!(
                "Minecraft needs Java {required}, but it is not installed and could not be downloaded: {error}"
            ),
            format!(
                "Install Java {required} in the desktop app's Java card, or check the internet connection and run create again."
            ),
        ));
    }
    let _ = writeln!(
        out,
        "Java {required} is missing. Downloading Java {required}..."
    );
    let _ = out.flush();
    app.install_java_shared(required);
    let deadline = Instant::now() + Duration::from_secs(15 * 60);
    let mut seen = HashMap::new();
    loop {
        app.cli_poll();
        print_jobs(app, &mut seen, out);
        if let Some(error) = app.java_setup.error.clone() {
            return Err(Failure::hint(
                format!("could not install Java {required}: {error}"),
                "Check the internet connection, then run create again.",
            ));
        }
        // Wait for the job to finish and write its manifest. The cache folder
        // appears while the archive is unpacked, so a folder check alone can
        // return too early and leave a half-installed runtime behind.
        if app.java_setup.done || app.java_setup.installed.is_some() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(Failure::hint(
                format!("downloading Java {required} did not finish within 15 minutes."),
                "Check the internet connection, then run create again.",
            ));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn reserved_ports(config: &AppConfig) -> Vec<u16> {
    config
        .servers
        .iter()
        .map(|server| crate::software::configured_port(&server.dir, &server.software))
        .collect()
}

fn total_ram_mb() -> u64 {
    crate::platform::resources::system_ram()
        .map(|(_, total)| total / (1024 * 1024))
        .filter(|mb| *mb > 0)
        .unwrap_or(8192)
}

/// The same defaults the Server Assistant starts with. The guided prompt and
/// the flag path both call this, so port, memory and folder rules stay in one
/// place.
fn guided_create_options(
    config: &AppConfig,
    base: &Path,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<CreateOptions, Failure> {
    let reserved = reserved_ports(config);
    let total_ram = total_ram_mb();
    let players = wizard::Purpose::Friends.players();
    let default_name = guided_default_name(config, base);
    let _ = writeln!(
        out,
        "Create a Minecraft server. Press Enter to use the value in brackets."
    );

    let name = loop {
        let value = ask(input, out, "Name", &default_name)?;
        match wizard::name_problem(&value) {
            Some(problem) => {
                let _ = writeln!(out, "  {problem}");
            }
            None => break value.trim().to_string(),
        }
    };
    let software = loop {
        let value = ask(
            input,
            out,
            "Software (paper, vanilla, fabric, quilt, forge, neoforge, spongevanilla, pumpkin)",
            "paper",
        )?;
        let value = value.to_ascii_lowercase();
        if matches!(
            value.as_str(),
            "paper"
                | "vanilla"
                | "fabric"
                | "quilt"
                | "forge"
                | "neoforge"
                | "spongevanilla"
                | "pumpkin"
        ) {
            break value;
        }
        let _ = writeln!(
            out,
            "  Use paper, vanilla, fabric, quilt, forge or neoforge, spongevanilla or pumpkin."
        );
    };
    let version = ask(input, out, "Minecraft version (or latest)", "latest")?;
    let port_default = wizard::suggest_port(25565, &reserved, crate::minecraft::port_is_available);
    let port = loop {
        let value = ask(input, out, "Port", &port_default.to_string())?;
        let Ok(port) = value.parse::<u16>() else {
            let _ = writeln!(out, "  Use a whole number between 1024 and 65535.");
            continue;
        };
        let other_owner = config
            .servers
            .iter()
            .find(|server| crate::software::configured_port(&server.dir, &server.software) == port)
            .map(|server| server.name.as_str());
        match wizard::port_problem(port, other_owner) {
            Some(problem) => {
                let _ = writeln!(out, "  {problem}");
            }
            None => break port,
        }
    };
    let ram_default = wizard::recommend_ram(total_ram, players, false);
    let ram_mb = loop {
        let value = ask(input, out, "Memory in MB", &ram_default.to_string())?;
        let Ok(ram_mb) = parse_ram(&value) else {
            let _ = writeln!(out, "  Use a size such as 4G, 4096M or 4096.");
            continue;
        };
        if let Some(problem) = wizard::ram_problem(ram_mb, total_ram, players, false) {
            if u64::from(ram_mb) > total_ram.saturating_sub(1024) {
                let _ = writeln!(out, "  {problem}");
                continue;
            }
            let _ = writeln!(out, "  Note: {problem}");
        }
        break ram_mb;
    };
    let folder_default = wizard::default_free_folder(base, &name);
    let folder = loop {
        let value = ask(
            input,
            out,
            "Server folder",
            &folder_default.display().to_string(),
        )?;
        let path = PathBuf::from(value);
        match wizard::folder_problem(&path, &config.servers) {
            Some(problem) => {
                let _ = writeln!(out, "  {problem}");
            }
            None => break path,
        }
    };
    let world = ask(input, out, "World (new, or a world folder/.zip)", "new")?;
    let pro_mode = ask_yes(
        input,
        out,
        "Pro Mode (leave the jar and launch to you)",
        false,
    )?;
    let accept_eula = ask_yes(input, out, "Accept the Minecraft EULA now", false)?;

    Ok(CreateOptions {
        name: Some(name),
        software: Some(software),
        version: Some(version.trim().to_string()),
        port: Some(port),
        ram_mb: Some(ram_mb),
        dir: Some(folder),
        world: Some(world.trim().to_string()),
        pro_mode,
        accept_eula,
        guided: true,
    })
}

/// The usual default, with a number only when the name or its folder is
/// already taken on this PC. Pressing Enter must always lead to a new server.
fn guided_default_name(config: &AppConfig, base: &Path) -> String {
    let base_name = "My Minecraft server";
    for suffix in 1..=999 {
        let name = if suffix == 1 {
            base_name.to_string()
        } else {
            format!("{base_name} {suffix}")
        };
        let duplicate = config
            .servers
            .iter()
            .any(|server| same_server_name(&server.name, &name));
        let folder = wizard::default_folder(base, &name);
        if !duplicate && wizard::folder_problem(&folder, &config.servers).is_none() {
            return name;
        }
    }
    base_name.to_string()
}

fn ask(
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    label: &str,
    default: &str,
) -> Result<String, Failure> {
    let _ = write!(out, "{label} [{default}]: ");
    let _ = out.flush();
    let mut line = String::new();
    let read = input.read_line(&mut line).map_err(|error| {
        Failure::hint(
            format!("could not read the answer: {error}"),
            "Run crafthost create with flags when input is not available.",
        )
    })?;
    if read == 0 {
        return Err(usage(
            "guided create reached the end of its input.",
            "Run crafthost create --name <name> --software <s> ... with flags instead.",
        ));
    }
    let value = line.trim();
    Ok(if value.is_empty() {
        default.to_string()
    } else {
        value.to_string()
    })
}

fn ask_yes(
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    label: &str,
    default: bool,
) -> Result<bool, Failure> {
    let default = if default { "yes" } else { "no" };
    loop {
        let value = ask(input, out, label, default)?.to_ascii_lowercase();
        match value.as_str() {
            "y" | "yes" | "true" | "1" => return Ok(true),
            "n" | "no" | "false" | "0" => return Ok(false),
            _ => {
                let _ = writeln!(out, "  Answer yes or no.");
            }
        }
    }
}

fn cfg_name(app: &App, id: &str) -> Result<String, Failure> {
    app.cfg
        .find(id)
        .map(|server| server.name.clone())
        .ok_or_else(|| Failure::new("that server is no longer configured."))
}

fn open_desktop(out: &mut dyn Write) -> Result<(), Failure> {
    if !display_available() {
        return Err(Failure::hint(
            "the desktop app needs a display, and none is available.",
            "Use crafthost tui in this terminal instead.",
        ));
    }
    let exe = std::env::current_exe()
        .map_err(|error| Failure::new(format!("could not find the Crafthost program: {error}")))?;
    let mut command = std::process::Command::new(exe);
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command.spawn().map_err(|error| {
        Failure::hint(
            format!("could not open the desktop app: {error}"),
            "Start Crafthost without arguments from your desktop.",
        )
    })?;
    let _ = writeln!(out, "Opened the Crafthost desktop app.");
    Ok(())
}

pub fn display_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        let display = std::env::var_os("DISPLAY").is_some_and(|value| !value.is_empty());
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty());
        display || wayland
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

/// The name Windows resolves for `crafthost`. A release asset keeps its
/// version in its file name, but the installed copy must always have this name.
pub const INSTALLED_EXE_NAME: &str = "crafthost.exe";
/// Windows accepts a much larger environment value. This only refuses a value
/// close to the registry's own limit instead of cutting it silently.
#[cfg(windows)]
const MAX_USER_PATH_CHARS: usize = 30_000;

/// The last startup PATH failure. A desktop launch cannot print to a terminal,
/// so the reason is kept for App settings until a later start succeeds.
static LAST_PATH_ERROR: Mutex<Option<String>> = Mutex::new(None);

pub fn last_path_error() -> Option<String> {
    LAST_PATH_ERROR.lock().ok().and_then(|guard| guard.clone())
}

#[cfg(windows)]
fn remember_path_error(error: Option<String>) {
    if let Ok(mut guard) = LAST_PATH_ERROR.lock() {
        *guard = error;
    }
}

#[cfg(windows)]
fn failure_text(failure: Failure) -> String {
    match failure.hint {
        Some(hint) => format!("{} {hint}", failure.message),
        None => failure.message,
    }
}

/// What the desktop shows for the CLI on PATH. `Ready` appears only after a
/// real shell with the entry ran `crafthost --version`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliPathStatus {
    Ready {
        version: String,
    },
    NotInPath {
        error: Option<String>,
    },
    MissingExe {
        folder: String,
    },
    /// A `portable.txt` file next to the exe opts out of any PATH change.
    Portable,
    Unsupported,
    Error(String),
}

pub fn cli_path_portable() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let Some(folder) = exe.parent() else {
        return false;
    };
    folder.join("portable.txt").is_file() || folder.join("crafthost-portable.txt").is_file()
}

/// The stable launcher beside the running exe.
pub fn installed_exe() -> Result<PathBuf, String> {
    let current = std::env::current_exe()
        .map_err(|error| format!("could not find the program file: {error}"))?;
    let folder = current
        .parent()
        .ok_or_else(|| "could not find the program folder.".to_string())?;
    Ok(folder.join(INSTALLED_EXE_NAME))
}

/// Copies the running build to `crafthost.exe` when it still has a versioned
/// release name. The copy is checked before it replaces an older stable file,
/// so a failed copy cannot break the working launcher.
#[cfg(windows)]
pub fn ensure_installed_exe() -> Result<PathBuf, String> {
    let current = std::env::current_exe()
        .map_err(|error| format!("could not find the program file: {error}"))?;
    let stable = installed_exe()?;
    let already_stable = current
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case(INSTALLED_EXE_NAME));
    if already_stable {
        return Ok(stable);
    }
    if stable.is_file() && same_file_bytes(&current, &stable) {
        return Ok(stable);
    }
    let folder = stable
        .parent()
        .ok_or_else(|| "could not find the program folder.".to_string())?;
    let temporary = folder.join(format!("crafthost.exe.{}.tmp", std::process::id()));
    let _ = fs::remove_file(&temporary);
    fs::copy(&current, &temporary).map_err(|error| {
        format!(
            "could not copy the program to {}: {error}",
            stable.display()
        )
    })?;
    let copied = fs::metadata(&temporary).map(|meta| meta.len()).unwrap_or(0);
    let running = fs::metadata(&current).map(|meta| meta.len()).unwrap_or(0);
    if copied == 0 || copied != running {
        let _ = fs::remove_file(&temporary);
        return Err("the copied launcher was incomplete, so PATH was not changed.".to_string());
    }
    if stable.exists() {
        fs::remove_file(&stable).map_err(|error| {
            let _ = fs::remove_file(&temporary);
            format!("could not replace {}: {error}", stable.display())
        })?;
    }
    fs::rename(&temporary, &stable).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        format!("could not install {}: {error}", stable.display())
    })?;
    Ok(stable)
}

#[cfg(not(windows))]
pub fn ensure_installed_exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|error| format!("could not find the program file: {error}"))
}

#[cfg(windows)]
fn same_file_bytes(left: &Path, right: &Path) -> bool {
    let (Ok(left_meta), Ok(right_meta)) = (fs::metadata(left), fs::metadata(right)) else {
        return false;
    };
    if left_meta.len() != right_meta.len() || left_meta.len() == 0 {
        return false;
    }
    match (fs::read(left), fs::read(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Clean, de-duplicated user PATH entries. Quoted entries are unquoted and a
/// missing old build folder is dropped, but every other entry is preserved in
/// its original order. No value is ever cut to a fixed length.
#[cfg(windows)]
pub fn normalized_path_entries(value: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for raw in value.split(';') {
        let entry = clean_path_entry(raw);
        if entry.is_empty() {
            continue;
        }
        if stale_dev_entry(&entry) {
            continue;
        }
        let key = entry.replace('/', "\\").to_lowercase();
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        entries.push(entry);
    }
    entries
}

#[cfg(windows)]
fn clean_path_entry(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"').trim();
    if trimmed.ends_with(":\\") || trimmed.ends_with(":/") {
        trimmed.to_string()
    } else {
        trimmed.trim_end_matches(['\\', '/']).to_string()
    }
}

/// A Crafthost build folder from a source checkout. The installed app owns the
/// user PATH and drops this exact development pattern, even when the folder is
/// still present on the build machine. Every other entry is kept.
#[cfg(windows)]
fn stale_dev_entry(entry: &str) -> bool {
    let normalized = entry.replace('/', "\\").to_lowercase();
    normalized.ends_with("\\crafthost\\target\\release")
}

/// Put the app folder first, remove duplicates of it, and keep every other
/// entry. Returns the new value and whether it differs from the stored one.
#[cfg(windows)]
pub fn path_with_folder(value: &str, folder: &str) -> (String, bool) {
    let folder = clean_path_entry(folder);
    let mut entries = normalized_path_entries(value);
    // Keep the spelling the user already has, so a case-only difference does
    // not rewrite the value on every start.
    let canonical = entries
        .iter()
        .find(|entry| path_equal(entry, &folder))
        .cloned()
        .unwrap_or(folder);
    entries.retain(|entry| !path_equal(entry, &canonical));
    entries.insert(0, canonical);
    let joined = join_path(&entries);
    let changed = joined != value.trim();
    (joined, changed)
}

/// The exact command path for a shell that must see this app folder first.
pub fn child_path_with(folder: &Path) -> String {
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let existing = existing.to_string_lossy();
    #[cfg(windows)]
    {
        format!("{};{}", folder.display(), existing)
    }
    #[cfg(not(windows))]
    {
        format!("{}:{}", folder.display(), existing)
    }
}

/// The exact command used by the PATH check. It goes through a real shell, so
/// a pass proves that a new terminal can find `crafthost` on PATH.
#[cfg(windows)]
pub const VERIFY_COMMAND: &str = "cmd.exe /D /C \"crafthost --version\"";

/// Prove the entry works with an explicit executable and stored PATH value.
/// The production caller reads the real registry; tests use a scratch value so
/// they never change the user's PATH.
#[cfg(windows)]
pub fn verify_cli_path_at(exe: &Path, stored: &str) -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let folder = exe
        .parent()
        .ok_or_else(|| "could not find the program folder.".to_string())?;
    if !normalized_path_entries(stored)
        .iter()
        .any(|entry| path_equal(entry, &folder.to_string_lossy()))
    {
        return Err(format!(
            "The Windows user PATH does not contain {}, so {} was not run.",
            folder.display(),
            VERIFY_COMMAND
        ));
    }
    if !exe.is_file() {
        return Err(format!(
            "{} is missing, so {} was not run.",
            exe.display(),
            VERIFY_COMMAND
        ));
    }
    let output = std::process::Command::new("cmd.exe")
        .args(["/D", "/C", "crafthost --version"])
        .env("PATH", child_path_with(folder))
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| format!("could not start {VERIFY_COMMAND}: {error}"))?;
    let code = output
        .status
        .code()
        .map(|code| code.to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let stdout = visible_output(&output.stdout);
    let stderr = visible_output(&output.stderr);
    if !output.status.success() {
        return Err(format!(
            "The test command {VERIFY_COMMAND} exited with code {code}. stdout: {stdout}. stderr: {stderr}."
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let expected = crate::version::version_line();
    let Some(answered) = text.lines().map(str::trim).find(|line| *line == expected) else {
        return Err(format!(
            "The test command {VERIFY_COMMAND} exited with code {code} but printed {stdout} instead of {expected}. stderr: {stderr}."
        ));
    };
    Ok(answered.to_string())
}

#[cfg(windows)]
fn visible_output(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim();
    if text.is_empty() {
        "nothing".to_string()
    } else {
        format!("{text:?}")
    }
}

/// Prove the entry works: read the registry, then run `crafthost --version`
/// through cmd with the app folder first on PATH.
#[cfg(windows)]
pub fn verify_cli_path() -> Result<String, String> {
    let exe = ensure_installed_exe()?;
    let stored = read_user_path().map_err(failure_text)?;
    verify_cli_path_at(&exe, &stored)
}

/// The folder where the Windows installer puts the normal copy. Only this
/// folder is added to PATH on first start without an explicit `mode install`.
/// A copy in any other folder stays portable and leaves PATH unchanged.
#[cfg(windows)]
fn is_standard_install_folder(folder: &Path) -> bool {
    dirs::data_local_dir().is_some_and(|base| {
        path_equal(
            &base.join("Crafthost").to_string_lossy(),
            &folder.to_string_lossy(),
        )
    })
}

/// Stored Windows user PATH for update detection. `None` when the registry
/// cannot be read, so detection falls back to this process's PATH.
#[cfg(windows)]
pub(crate) fn stored_user_path_text() -> Option<String> {
    read_user_path().ok()
}

/// First-start and post-update repair. It runs on every desktop start: it
/// checks the stable launcher, de-duplicates and cleans the stored user PATH,
/// writes only when something changed, and confirms the registry kept it.
/// A portable copy is never touched. A folder that is neither on PATH nor the
/// standard installer folder is portable, so it also stays out of PATH.
pub fn ensure_cli_path_on_start() -> Result<bool, String> {
    if cli_path_portable() {
        return Ok(false);
    }
    #[cfg(windows)]
    {
        let result = (|| -> Result<bool, String> {
            let current = std::env::current_exe()
                .map_err(|error| format!("could not find the program file: {error}"))?;
            let current_folder = current
                .parent()
                .ok_or_else(|| "could not find the program folder.".to_string())?;
            let stored = read_user_path().map_err(failure_text)?;
            let already_in_path = normalized_path_entries(&stored)
                .iter()
                .any(|entry| path_equal(entry, &current_folder.to_string_lossy()));
            if !already_in_path && !is_standard_install_folder(current_folder) {
                return Ok(false);
            }
            let exe = ensure_installed_exe()?;
            let folder = exe
                .parent()
                .ok_or_else(|| "could not find the program folder.".to_string())?
                .to_string_lossy()
                .into_owned();
            let (updated, changed) = path_with_folder(&stored, &folder);
            if updated.chars().count() > MAX_USER_PATH_CHARS {
                return Err(format!(
                    "the user PATH would be {} characters, above the safe limit. Remove an old entry in Windows Settings, then try again.",
                    updated.chars().count()
                ));
            }
            if changed {
                write_user_path(&updated).map_err(failure_text)?;
            }
            let after = read_user_path().map_err(failure_text)?;
            if !normalized_path_entries(&after)
                .iter()
                .any(|entry| path_equal(entry, &folder))
            {
                return Err(format!("Windows did not keep {} in the user PATH.", folder));
            }
            Ok(changed)
        })();
        remember_path_error(result.as_ref().err().cloned());
        result
    }
    #[cfg(not(windows))]
    {
        Ok(false)
    }
}

/// The status line in App settings. It reads the registry and runs the real
/// command through a shell, so a green state proves a new terminal works.
pub fn cli_path_status() -> CliPathStatus {
    if cli_path_portable() {
        return CliPathStatus::Portable;
    }
    #[cfg(windows)]
    {
        let folder = match current_folder() {
            Ok(folder) => folder,
            Err(error) => return CliPathStatus::Error(error),
        };
        let exe = Path::new(&folder).join(INSTALLED_EXE_NAME);
        if !exe.is_file() {
            return CliPathStatus::MissingExe { folder };
        }
        match read_user_path() {
            Ok(path) => {
                let in_path = normalized_path_entries(&path)
                    .iter()
                    .any(|entry| path_equal(entry, &folder));
                if !in_path && !is_standard_install_folder(Path::new(&folder)) {
                    return CliPathStatus::Portable;
                }
                if !in_path {
                    return CliPathStatus::NotInPath {
                        error: last_path_error(),
                    };
                }
                match verify_cli_path() {
                    Ok(version) => {
                        remember_path_error(None);
                        CliPathStatus::Ready { version }
                    }
                    Err(error) => CliPathStatus::Error(error),
                }
            }
            Err(error) => CliPathStatus::Error(failure_text(error)),
        }
    }
    #[cfg(not(windows))]
    {
        CliPathStatus::Unsupported
    }
}

/// The Fix PATH button. It repairs the launcher and the registry, then runs the
/// verification shell and returns the version line it printed.
pub fn repair_cli_path() -> Result<String, String> {
    ensure_cli_path_on_start()?;
    #[cfg(windows)]
    {
        verify_cli_path()
    }
    #[cfg(not(windows))]
    {
        Err("PATH setup is automatic only on Windows.".to_string())
    }
}

/// Add one folder to the Windows user PATH and confirm the registry kept it.
/// Used by the installation move; on other systems this is a no-op because the
/// shared user bin folder stays on PATH.
pub fn add_folder_to_user_path(folder: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        let current = read_user_path().map_err(failure_text)?;
        let folder_text = folder.to_string_lossy();
        let (updated, changed) = path_with_folder(&current, &folder_text);
        if updated.chars().count() > MAX_USER_PATH_CHARS {
            return Err(format!(
                "the user PATH would be {} characters, above the safe limit. Remove an old entry in Windows Settings, then try again.",
                updated.chars().count()
            ));
        }
        if changed {
            write_user_path(&updated).map_err(failure_text)?;
        }
        let after = read_user_path().map_err(failure_text)?;
        if !normalized_path_entries(&after)
            .iter()
            .any(|entry| path_equal(entry, &folder_text))
        {
            return Err(format!(
                "Windows did not keep {} in the user PATH.",
                folder.display()
            ));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = folder;
        Ok(())
    }
}

/// Remove one folder from the Windows user PATH. Other entries keep their
/// order and value. On other systems this is a no-op.
pub fn remove_folder_from_user_path(folder: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        let current = read_user_path().map_err(failure_text)?;
        let folder_text = folder.to_string_lossy();
        let mut entries = normalized_path_entries(&current);
        let before = entries.len();
        entries.retain(|entry| !path_equal(entry, &folder_text));
        if entries.len() != before {
            write_user_path(&join_path(&entries)).map_err(failure_text)?;
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = folder;
        Ok(())
    }
}

/// PowerShell command for the Open CLI button. The release exe is a GUI
/// subsystem program, so PowerShell does not wait for it when called directly.
/// `Start-Process -NoNewWindow` runs it in this console and `WaitForExit` keeps
/// PowerShell in the foreground until the TUI ends, with no prompt left behind.
#[cfg(windows)]
fn cli_terminal_powershell_command(exe: &Path, folder: &Path) -> String {
    let exe = exe.display().to_string().replace('\'', "''");
    let folder = folder.display().to_string().replace('\'', "''");
    format!(
        "$env:PATH = '{folder};' + $env:PATH; $p = Start-Process -FilePath '{exe}' -ArgumentList 'tui' -NoNewWindow -PassThru; $null = $p.Handle; $p.WaitForExit(); exit $p.ExitCode"
    )
}

/// Parameters for `ShellExecuteW` on `powershell.exe`. ShellExecuteW creates a
/// real console with valid handles even when the desktop app is a GUI process.
#[cfg(windows)]
fn cli_terminal_powershell_params(exe: &Path, folder: &Path) -> String {
    format!(
        "-NoLogo -NoProfile -Command \"{}\"",
        cli_terminal_powershell_command(exe, folder)
    )
}

/// cmd fallback for the Open CLI button. `/B` keeps the TUI in this console and
/// `/WAIT` keeps cmd alive until it ends.
#[cfg(windows)]
fn cli_terminal_cmd_params(exe: &Path, folder: &Path) -> String {
    format!(
        "/D /C \"set \"PATH={};%PATH%\" && start \"\" /B /WAIT \"{}\" tui\"",
        folder.display(),
        exe.display()
    )
}

#[cfg(windows)]
fn wide_chars(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Open a real terminal with this app folder first on PATH. PowerShell is the
/// first choice and cmd the second. Both wait for `crafthost tui` to end.
/// ShellExecuteW starts the shell in a new console with valid handles; a plain
/// `Command` spawn from the GUI app can inherit invalid handles and make the
/// TUI exit at once.
#[cfg(windows)]
pub fn open_cli_terminal() -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let exe = ensure_installed_exe()?;
    let folder = exe
        .parent()
        .ok_or_else(|| "could not find the program folder.".to_string())?;
    let operation = wide_chars("open");
    let mut errors = Vec::new();
    for (program, params) in [
        (
            "powershell.exe",
            cli_terminal_powershell_params(&exe, folder),
        ),
        ("cmd.exe", cli_terminal_cmd_params(&exe, folder)),
    ] {
        let file = wide_chars(program);
        let params = wide_chars(&params);
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                operation.as_ptr(),
                file.as_ptr(),
                params.as_ptr(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        let code = result as isize;
        if code > 32 {
            return Ok(());
        }
        errors.push(format!("{program}: ShellExecuteW code {code}"));
    }
    Err(format!(
        "Could not open a terminal ({}). Run this in PowerShell: Start-Process -FilePath '{}' -ArgumentList 'tui' -NoNewWindow -Wait",
        errors.join("; "),
        exe.display()
    ))
}

#[cfg(target_os = "android")]
pub fn open_cli_terminal() -> Result<(), String> {
    Err("A separate terminal is not available in the Android app.".to_string())
}

#[cfg(all(not(windows), not(target_os = "android")))]
pub fn open_cli_terminal() -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|error| format!("could not find the program file: {error}"))?;
    let folder = exe
        .parent()
        .ok_or_else(|| "could not find the program folder.".to_string())?;
    let path = child_path_with(folder);
    let mut launches: Vec<(String, Vec<String>)> = Vec::new();
    if let Ok(terminal) = std::env::var("TERMINAL") {
        if !terminal.trim().is_empty() {
            launches.push((
                terminal,
                vec![
                    "-e".to_string(),
                    exe.display().to_string(),
                    "tui".to_string(),
                ],
            ));
        }
    }
    for program in [
        "x-terminal-emulator",
        "gnome-terminal",
        "konsole",
        "xfce4-terminal",
        "xterm",
    ] {
        let args = if program == "gnome-terminal" || program == "xfce4-terminal" {
            vec![
                "--".to_string(),
                exe.display().to_string(),
                "tui".to_string(),
            ]
        } else {
            vec![
                "-e".to_string(),
                exe.display().to_string(),
                "tui".to_string(),
            ]
        };
        launches.push((program.to_string(), args));
    }
    for (program, args) in launches {
        if std::process::Command::new(&program)
            .args(args)
            .env("PATH", &path)
            .spawn()
            .is_ok()
        {
            return Ok(());
        }
    }
    Err(format!(
        "Could not open a terminal. Run this in a terminal: '{}' tui",
        exe.display()
    ))
}

#[cfg(windows)]
fn current_folder() -> Result<String, String> {
    std::env::current_exe()
        .map_err(|error| format!("could not find the program folder: {error}"))?
        .parent()
        .map(|folder| folder.to_string_lossy().into_owned())
        .ok_or_else(|| "could not find the program folder.".to_string())
}

#[cfg(windows)]
fn mode_install(out: &mut dyn Write) -> Result<(), Failure> {
    let exe = ensure_installed_exe().map_err(Failure::new)?;
    let folder = exe
        .parent()
        .ok_or_else(|| Failure::new("could not find the program folder."))?
        .to_path_buf();
    let path = read_user_path()?;
    let (updated, changed) = path_with_folder(&path, &folder.to_string_lossy());
    if updated.chars().count() > MAX_USER_PATH_CHARS {
        return Err(Failure::hint(
            "the user PATH is too long to write safely.",
            "Remove an old entry in Windows Settings, then try again.",
        ));
    }
    if changed {
        write_user_path(&updated)?;
    }
    // An explicit install removes the portable marker, so the copy stays on
    // PATH after the next start.
    for marker in ["portable.txt", "crafthost-portable.txt"] {
        let path = folder.join(marker);
        if path.is_file() {
            let _ = fs::remove_file(path);
        }
    }
    let version =
        verify_cli_path().unwrap_or_else(|_| format!("Crafthost {}", crate::version::VERSION));
    let _ = writeln!(out, "{} is in the user PATH.", folder.display());
    let _ = writeln!(out, "Verified in a new shell: {version}");
    let _ = writeln!(out, "Open a new terminal, then run: crafthost list");
    Ok(())
}

#[cfg(windows)]
fn mode_portable(path: Option<&Path>, out: &mut dyn Write) -> Result<(), Failure> {
    let folder = match path {
        Some(path) => path.to_path_buf(),
        None => std::env::current_exe()
            .map_err(|error| Failure::new(format!("could not find the program folder: {error}")))?
            .parent()
            .ok_or_else(|| Failure::new("could not find the program folder."))?
            .to_path_buf(),
    };
    let folder_text = folder.to_string_lossy().into_owned();
    let mut entries = normalized_path_entries(&read_user_path()?);
    let before = entries.len();
    entries.retain(|entry| !path_equal(entry, &folder_text));
    // Mark this copy portable when the command targets the running file. The
    // marker keeps PATH unchanged on later starts, even in the installer folder.
    let current_folder = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    if path.is_none()
        || current_folder
            .as_deref()
            .is_some_and(|current| path_equal(&current.to_string_lossy(), &folder_text))
    {
        fs::write(
            folder.join("portable.txt"),
            "Portable copy: Crafthost keeps PATH unchanged.\n",
        )
        .map_err(|error| {
            Failure::new(format!(
                "could not write {}: {error}",
                folder.join("portable.txt").display()
            ))
        })?;
    }
    if entries.len() == before {
        let _ = writeln!(out, "{} is not in the user PATH.", folder.display());
        let _ = writeln!(out, "Marked this copy as portable.");
        return Ok(());
    }
    write_user_path(&join_path(&entries))?;
    let _ = writeln!(out, "Removed {} from the user PATH.", folder.display());
    let _ = writeln!(out, "Marked this copy as portable.");
    let _ = writeln!(out, "Open a new terminal for the change to take effect.");
    Ok(())
}

#[cfg(not(windows))]
fn mode_install(_out: &mut dyn Write) -> Result<(), Failure> {
    Err(Failure::hint(
        "mode install changes the Windows user PATH and is not available on this system.",
        "Run crafthost from your shell, or add the binary folder to PATH in your shell profile.",
    ))
}

#[cfg(not(windows))]
fn mode_portable(_path: Option<&Path>, _out: &mut dyn Write) -> Result<(), Failure> {
    Err(Failure::hint(
        "mode portable changes the Windows user PATH and is not available on this system.",
        "Remove the binary folder from PATH in your shell profile.",
    ))
}

#[cfg(windows)]
fn join_path(entries: &[String]) -> String {
    entries.join(";")
}

#[cfg(windows)]
fn path_equal(left: &str, right: &str) -> bool {
    let clean = |value: &str| {
        value
            .trim()
            .trim_matches('"')
            .trim_end_matches(['\\', '/'])
            .to_lowercase()
    };
    clean(left) == clean(right)
}

#[cfg(windows)]
fn read_user_path() -> Result<String, Failure> {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegQueryValueExW, KEY_QUERY_VALUE, REG_EXPAND_SZ, REG_SZ,
    };

    const ERROR_FILE_NOT_FOUND: u32 = 2;
    const ERROR_SUCCESS: u32 = 0;
    let key = open_environment_key(KEY_QUERY_VALUE)?;
    let mut kind = 0u32;
    let mut size = 0u32;
    let status = unsafe {
        RegQueryValueExW(
            key,
            HKEY_PATH_NAME.as_ptr(),
            std::ptr::null_mut(),
            &mut kind,
            std::ptr::null_mut(),
            &mut size,
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        unsafe { RegCloseKey(key) };
        return Ok(String::new());
    }
    if status != ERROR_SUCCESS {
        unsafe { RegCloseKey(key) };
        return Err(registry_error("read the user PATH", status));
    }
    if size == 0 {
        unsafe { RegCloseKey(key) };
        return Ok(String::new());
    }
    let mut buffer = vec![0u8; size as usize];
    let mut read = size;
    let status = unsafe {
        RegQueryValueExW(
            key,
            HKEY_PATH_NAME.as_ptr(),
            std::ptr::null_mut(),
            &mut kind,
            buffer.as_mut_ptr(),
            &mut read,
        )
    };
    unsafe { RegCloseKey(key) };
    if status != ERROR_SUCCESS {
        return Err(registry_error("read the user PATH", status));
    }
    if !matches!(kind, REG_SZ | REG_EXPAND_SZ) {
        return Err(Failure::hint(
            "the user PATH has an unexpected Windows value type.",
            "Set the user PATH in Windows Settings, then try again.",
        ));
    }
    buffer.truncate(read as usize);
    let words: Vec<u16> = buffer
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|word| *word != 0)
        .collect();
    Ok(String::from_utf16_lossy(&words))
}

#[cfg(windows)]
pub(crate) fn write_user_path(value: &str) -> Result<(), Failure> {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegSetValueExW, KEY_SET_VALUE, REG_EXPAND_SZ,
    };

    if value.chars().count() > MAX_USER_PATH_CHARS {
        return Err(Failure::hint(
            "the user PATH is too long to write safely.",
            "Remove an old entry in Windows Settings, then try again.",
        ));
    }

    const ERROR_FILE_NOT_FOUND: u32 = 2;
    const ERROR_SUCCESS: u32 = 0;
    let key = open_environment_key(KEY_SET_VALUE)?;
    let status = if value.is_empty() {
        unsafe { RegDeleteValueW(key, HKEY_PATH_NAME.as_ptr()) }
    } else {
        let bytes: Vec<u8> = value
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        unsafe {
            RegSetValueExW(
                key,
                HKEY_PATH_NAME.as_ptr(),
                0,
                REG_EXPAND_SZ,
                bytes.as_ptr(),
                bytes.len() as u32,
            )
        }
    };
    unsafe { RegCloseKey(key) };
    if status != ERROR_SUCCESS && !(value.is_empty() && status == ERROR_FILE_NOT_FOUND) {
        return Err(registry_error("update the user PATH", status));
    }
    broadcast_environment_change();
    Ok(())
}

#[cfg(windows)]
fn broadcast_environment_change() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
    };

    const ENVIRONMENT: [u16; 12] = [
        b'E' as u16,
        b'n' as u16,
        b'v' as u16,
        b'i' as u16,
        b'r' as u16,
        b'o' as u16,
        b'n' as u16,
        b'm' as u16,
        b'e' as u16,
        b'n' as u16,
        b't' as u16,
        0,
    ];
    let mut result = 0usize;
    unsafe {
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            ENVIRONMENT.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            5000,
            &mut result,
        );
    }
}

#[cfg(windows)]
const HKEY_PATH_NAME: [u16; 5] = [b'P' as u16, b'a' as u16, b't' as u16, b'h' as u16, 0];

#[cfg(windows)]
fn open_environment_key(
    access: u32,
) -> Result<windows_sys::Win32::System::Registry::HKEY, Failure> {
    use windows_sys::Win32::System::Registry::{RegOpenKeyExW, HKEY, HKEY_CURRENT_USER};

    const ENVIRONMENT: [u16; 12] = [
        b'E' as u16,
        b'n' as u16,
        b'v' as u16,
        b'i' as u16,
        b'r' as u16,
        b'o' as u16,
        b'n' as u16,
        b'm' as u16,
        b'e' as u16,
        b'n' as u16,
        b't' as u16,
        0,
    ];
    let mut key: HKEY = std::ptr::null_mut();
    let status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, ENVIRONMENT.as_ptr(), 0, access, &mut key) };
    if status != 0 {
        return Err(registry_error("open the user environment", status));
    }
    Ok(key)
}

#[cfg(windows)]
fn registry_error(action: &str, status: u32) -> Failure {
    Failure::hint(
        format!("could not {action} (Windows error {status})."),
        "Run the command from your own account, or set the user PATH in Windows Settings.",
    )
}

fn install_completions(shell: &str, out: &mut dyn Write) -> Result<(), Failure> {
    let home = dirs::home_dir().ok_or_else(|| {
        Failure::hint(
            "could not find your home folder.",
            "Set HOME and run the command again.",
        )
    })?;
    match shell {
        "bash" => {
            let script = home
                .join(".config")
                .join("crafthost")
                .join("completions")
                .join("crafthost.bash");
            write_file(&script, BASH_COMPLETION)?;
            let block = format!(
                "# >>> crafthost completion >>>\n. \"{}\"\n# <<< crafthost completion <<<\n",
                shell_path(&script)
            );
            install_block(&home.join(".bashrc"), &block)?;
            let _ = writeln!(out, "Installed bash completion in {}", script.display());
        }
        "zsh" => {
            let script = home
                .join(".config")
                .join("crafthost")
                .join("completions")
                .join("crafthost.zsh");
            write_file(&script, ZSH_COMPLETION)?;
            let block = format!(
                "# >>> crafthost completion >>>\nautoload -Uz compinit\ncompinit\n. \"{}\"\n# <<< crafthost completion <<<\n",
                shell_path(&script)
            );
            install_block(&home.join(".zshrc"), &block)?;
            let _ = writeln!(out, "Installed zsh completion in {}", script.display());
        }
        "fish" => {
            let script = home
                .join(".config")
                .join("fish")
                .join("completions")
                .join("crafthost.fish");
            write_file(&script, FISH_COMPLETION)?;
            let _ = writeln!(out, "Installed fish completion in {}", script.display());
        }
        "powershell" => {
            let script = home
                .join(".config")
                .join("crafthost")
                .join("completions")
                .join("crafthost.ps1");
            write_file(&script, POWERSHELL_COMPLETION)?;
            let profile = powershell_profile()?;
            let block = format!(
                "# >>> crafthost completion >>>\n. '{}'\n# <<< crafthost completion <<<\n",
                script.display().to_string().replace('\'', "''")
            );
            install_block(&profile, &block)?;
            let _ = writeln!(
                out,
                "Installed PowerShell completion in {}",
                script.display()
            );
        }
        other => {
            return Err(usage(
                format!("unsupported shell: {other}"),
                "Use bash, zsh, fish or powershell.",
            ))
        }
    }
    let _ = writeln!(out, "Open a new terminal to use it.");
    Ok(())
}

fn write_file(path: &Path, content: &str) -> Result<(), Failure> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            Failure::new(format!("could not create {}: {error}", parent.display()))
        })?;
    }
    fs::write(path, content)
        .map_err(|error| Failure::new(format!("could not write {}: {error}", path.display())))
}

fn install_block(path: &Path, block: &str) -> Result<(), Failure> {
    let text = fs::read_to_string(path).unwrap_or_default();
    let start = "# >>> crafthost completion >>>";
    let end = "# <<< crafthost completion <<<";
    let mut cleaned = String::new();
    let mut inside = false;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line == start {
            inside = true;
            continue;
        }
        if line == end {
            inside = false;
            continue;
        }
        if !inside {
            cleaned.push_str(line);
            cleaned.push('\n');
        }
    }
    if !cleaned.is_empty() && !cleaned.ends_with('\n') {
        cleaned.push('\n');
    }
    cleaned.push_str(block);
    write_file(path, &cleaned)
}

fn shell_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn powershell_profile() -> Result<PathBuf, Failure> {
    for program in ["powershell", "pwsh"] {
        let output = std::process::Command::new(program)
            .args(["-NoProfile", "-Command", "$PROFILE.CurrentUserAllHosts"])
            .output();
        if let Ok(output) = output {
            if output.status.success() {
                let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if !path.is_empty() {
                    return Ok(PathBuf::from(path));
                }
            }
        }
    }
    Err(Failure::hint(
        "could not find the PowerShell profile.",
        "Run crafthost completions powershell from a machine with PowerShell installed.",
    ))
}

const BASH_COMPLETION: &str = r#"_crafthost() {
    local cur prev commands
    COMPREPLY=()
    cur="${COMP_WORDS[COMP_CWORD]}"
    prev="${COMP_WORDS[COMP_CWORD-1]}"
    commands="list status start stop restart logs create backup switch login logout mode node gui open completions tui help"
    case "$prev" in
        mode) COMPREPLY=( $(compgen -W "install portable --path" -- "$cur") ); return 0;;
        completions) COMPREPLY=( $(compgen -W "bash zsh fish powershell" -- "$cur") ); return 0;;
        node) COMPREPLY=( $(compgen -W "serve pair --panel --token --token-file --name --help" -- "$cur") ); return 0;;
        --software) COMPREPLY=( $(compgen -W "paper vanilla fabric quilt forge neoforge" -- "$cur") ); return 0;;
        --ram) COMPREPLY=( $(compgen -W "2G 4G 6G 8G" -- "$cur") ); return 0;;
    esac
    if [ "$COMP_CWORD" -eq 1 ]; then
        COMPREPLY=( $(compgen -W "$commands --help --version" -- "$cur") )
        return 0
    fi
    case "${COMP_WORDS[1]}" in
        logs) COMPREPLY=( $(compgen -W "--follow" -- "$cur") );;
        create) COMPREPLY=( $(compgen -W "--name --software --version --port --ram --dir --world --pro-mode --accept-eula" -- "$cur") );;
        switch) COMPREPLY=( $(compgen -W "--software --version --accept-loader-replacement --accept-downgrade" -- "$cur") );;
        mode) COMPREPLY=( $(compgen -W "install portable --path" -- "$cur") );;
        node)
            case "${COMP_WORDS[2]}" in
                serve) COMPREPLY=( $(compgen -W "--port --bind --help" -- "$cur") );;
                pair) COMPREPLY=( $(compgen -W "--address --port --help" -- "$cur") );;
                *) COMPREPLY=( $(compgen -W "serve pair --panel --token --token-file --name --help" -- "$cur") );;
            esac;;
    esac
}
complete -F _crafthost crafthost
"#;

const ZSH_COMPLETION: &str = r#"#compdef crafthost
_crafthost() {
    local -a commands
    commands=(
        'list:List servers'
        'status:Show one server'
        'start:Start a server'
        'stop:Stop a server'
        'restart:Restart a running server'
        'logs:Show server logs'
        'create:Create a server'
        'backup:Back up a server'
        'switch:Switch server software or version'
        'login:Sign in for command-line commands'
        'logout:Forget the command-line sign-in'
        'mode:Install or remove the PATH entry'
        'node:Run the headless local node agent'
        'gui:Open the desktop app'
        'open:Open the desktop app'
        'completions:Install tab completion'
        'tui:Open the terminal interface'
        'help:Show this help'
    )
    _arguments -C '1: :->command' '*::arg:->args'
    case $state in
        command) _describe 'command' commands;;
        args)
            case $words[1] in
                mode) _values 'mode' install portable;;
                node) _arguments '--panel[panel URL]:url:' '--token[node token]:token:' '--token-file[token file]:file:_files' '--name[node name]:name:' '1: :((serve pair))' '--port[port]:port:' '--bind[bind address]:address:' '--address[panel address]:url:' '--help[show help]';;
                completions) _values 'shell' bash zsh fish powershell;;
                create) _arguments '--name[server name]:name:' '--software[server software]:software:(paper vanilla fabric quilt forge neoforge)' '--version[Minecraft version]:version:' '--port[server port]:port:' '--ram[maximum memory]:size:' '--dir[server folder]:folder:_directories' '--world[new world or import path]:world:' '--pro-mode[leave jar and launch to you]' '--accept-eula[accept the Minecraft EULA]';;
                switch) _arguments '--software[server software]:software:(paper vanilla fabric quilt forge neoforge)' '--version[Minecraft version]:version:' '--accept-loader-replacement[allow replacing an imported jar]' '--accept-downgrade[allow an older Minecraft version]';;
                logs) _arguments '--follow[follow new log lines]';;
            esac;;
    esac
}
compdef _crafthost crafthost
"#;

const FISH_COMPLETION: &str = r#"complete -c crafthost -f
complete -c crafthost -n '__fish_use_subcommand' -a list -d 'List servers'
complete -c crafthost -n '__fish_use_subcommand' -a status -d 'Show one server'
complete -c crafthost -n '__fish_use_subcommand' -a start -d 'Start a server'
complete -c crafthost -n '__fish_use_subcommand' -a stop -d 'Stop a server'
complete -c crafthost -n '__fish_use_subcommand' -a restart -d 'Restart a running server'
complete -c crafthost -n '__fish_use_subcommand' -a logs -d 'Show server logs'
complete -c crafthost -n '__fish_use_subcommand' -a create -d 'Create a server'
complete -c crafthost -n '__fish_use_subcommand' -a backup -d 'Back up a server'
complete -c crafthost -n '__fish_use_subcommand' -a switch -d 'Switch server software or version'
complete -c crafthost -n '__fish_use_subcommand' -a login -d 'Sign in for command-line commands'
complete -c crafthost -n '__fish_use_subcommand' -a logout -d 'Forget the command-line sign-in'
complete -c crafthost -n '__fish_use_subcommand' -a mode -d 'Change the Windows PATH mode'
complete -c crafthost -n '__fish_use_subcommand' -a node -d 'Run the headless local node agent'
complete -c crafthost -n '__fish_use_subcommand' -a gui -d 'Open the desktop app'
complete -c crafthost -n '__fish_use_subcommand' -a open -d 'Open the desktop app'
complete -c crafthost -n '__fish_use_subcommand' -a completions -d 'Install tab completion'
complete -c crafthost -n '__fish_use_subcommand' -a tui -d 'Open the terminal interface'
complete -c crafthost -n '__fish_use_subcommand' -a help -d 'Show this help'
complete -c crafthost -n '__fish_seen_subcommand_from mode' -a 'install portable'
complete -c crafthost -n '__fish_seen_subcommand_from completions' -a 'bash zsh fish powershell'
complete -c crafthost -n '__fish_seen_subcommand_from node' -a 'serve pair'
complete -c crafthost -n '__fish_seen_subcommand_from node' -l panel -d 'Panel URL'
complete -c crafthost -n '__fish_seen_subcommand_from node' -l token -d 'Node token'
complete -c crafthost -n '__fish_seen_subcommand_from node' -l token-file -d 'Token file'
complete -c crafthost -n '__fish_seen_subcommand_from node' -l name -d 'Node name'
complete -c crafthost -n '__fish_seen_subcommand_from node' -l port -d 'Node port'
complete -c crafthost -n '__fish_seen_subcommand_from node' -l bind -d 'Bind address'
complete -c crafthost -n '__fish_seen_subcommand_from node' -l address -d 'Panel address'
complete -c crafthost -n '__fish_seen_subcommand_from create' -l name -d 'Server name'
complete -c crafthost -n '__fish_seen_subcommand_from create' -l software -a 'paper vanilla fabric quilt forge neoforge'
complete -c crafthost -n '__fish_seen_subcommand_from create' -l version -d 'Minecraft version'
complete -c crafthost -n '__fish_seen_subcommand_from create' -l port -d 'Server port'
complete -c crafthost -n '__fish_seen_subcommand_from create' -l ram -d 'Maximum memory'
complete -c crafthost -n '__fish_seen_subcommand_from create' -l dir -d 'Server folder'
complete -c crafthost -n '__fish_seen_subcommand_from create' -l world -d 'New world or import path'
complete -c crafthost -n '__fish_seen_subcommand_from create' -l pro-mode -d 'Leave jar and launch to you'
complete -c crafthost -n '__fish_seen_subcommand_from create' -l accept-eula -d 'Accept the Minecraft EULA'
complete -c crafthost -n '__fish_seen_subcommand_from switch' -l software -a 'paper vanilla fabric quilt forge neoforge'
complete -c crafthost -n '__fish_seen_subcommand_from switch' -l version -d 'Minecraft version'
complete -c crafthost -n '__fish_seen_subcommand_from switch' -l accept-loader-replacement -d 'Allow replacing an imported jar'
complete -c crafthost -n '__fish_seen_subcommand_from switch' -l accept-downgrade -d 'Allow an older Minecraft version'
complete -c crafthost -n '__fish_seen_subcommand_from logs' -l follow -d 'Follow new log lines'
"#;

const POWERSHELL_COMPLETION: &str = r#"Register-ArgumentCompleter -Native -CommandName crafthost -ScriptBlock {
    param($wordToComplete, $commandAst, $cursorPosition)
    $commands = @('list', 'status', 'start', 'stop', 'restart', 'logs', 'create', 'backup', 'switch', 'login', 'logout', 'mode', 'node', 'gui', 'open', 'completions', 'tui', 'help')
    $words = $commandAst.ToString().Split(' ')
    $choices = if ($words.Count -le 1) { $commands } else {
        switch ($words[1]) {
            'mode' { @('install', 'portable', '--path') }
            'completions' { @('bash', 'zsh', 'fish', 'powershell') }
            'node' { @('serve', 'pair', '--panel', '--token', '--token-file', '--name', '--port', '--bind', '--address', '--help') }
            'create' { @('--name', '--software', '--version', '--port', '--ram', '--dir', '--world', '--pro-mode', '--accept-eula') }
            'switch' { @('--software', '--version', '--accept-loader-replacement', '--accept-downgrade') }
            'logs' { @('--follow') }
            default { @() }
        }
    }
    $choices | Where-Object { $_ -like "$wordToComplete*" } | ForEach-Object {
        [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_)
    }
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// The two guided-create default tests probe the same real loopback port.
    static GUIDED_DEFAULTS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn start_and_wait_logs_a_start_audit_entry_before_the_launch_attempt() {
        let temp = std::env::temp_dir().join(format!(
            "crafthost-cli-start-audit-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&temp);
        fs::create_dir_all(&temp).unwrap();
        let mut server = ServerConfig::new("Solo", temp.clone());
        server.software = "Paper".to_string();
        server.version = "1.21.4".to_string();
        let config = AppConfig {
            servers: vec![server],
            ..Default::default()
        };
        let mut app = headless_app(config);
        let id = app.cfg.servers[0].id.clone();
        let mut out = Vec::new();
        let result = start_and_wait(&mut app, &id, &mut out);
        assert!(result.is_err(), "a missing launch target must fail");
        assert!(
            app.users_ui.audit_entries.iter().any(|entry| {
                entry.action == audit::action::SERVER_START && entry.target == "Solo"
            }),
            "a CLI start attempt must be audited"
        );
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn print_status_reads_the_remote_port_from_the_node() {
        use crate::node::{NodeRecord, NodeStatus, NodeTarget, NodeTransport};
        use crate::runtime::Status;
        use std::sync::Arc;

        struct PropertiesTransport;
        impl NodeTransport for PropertiesTransport {
            fn enroll(
                &self,
                _target: &NodeTarget,
                _request: &crate::node::EnrollmentRequest,
            ) -> Result<crate::node::EnrollmentResponse, String> {
                Err("not used".to_string())
            }
            fn call(
                &self,
                _target: &NodeTarget,
                _node_token_hash: &str,
                _panel_token: &str,
                request: &crate::node::WireRequest,
            ) -> Result<crate::node::WireResponse, String> {
                use crate::node::{NodeReply, WireOperation, WireResponse};
                let reply = match &request.operation {
                    WireOperation::Status { .. } => NodeReply::Status(Status::Stopped),
                    WireOperation::FileRead { relative, .. }
                        if relative == std::path::Path::new("server.properties") =>
                    {
                        NodeReply::Text("server-port=25678\n".to_string())
                    }
                    _ => return Ok(WireResponse::error("not found in test transport")),
                };
                Ok(WireResponse::ok(reply))
            }
        }

        let temp = std::env::temp_dir().join(format!(
            "crafthost-cli-remote-status-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&temp);
        fs::create_dir_all(&temp).unwrap();
        let mut server = ServerConfig::new("Remote", temp.clone());
        server.node_id = "remote-node".to_string();
        let id = server.id.clone();
        let config = AppConfig {
            servers: vec![server],
            ..Default::default()
        };
        let mut app = headless_app(config);
        app.identity_persisted = false;
        app.node_transport = Arc::new(PropertiesTransport);
        app.nodes.nodes.push(NodeRecord {
            id: "remote-node".to_string(),
            name: "Build box".to_string(),
            address: "https://node.example.test:38412".to_string(),
            certificate_fingerprint: "ab".repeat(32),
            agent_version: crate::version::VERSION.to_string(),
            protocol_version: crate::node::PROTOCOL_VERSION,
            last_seen: 1_700_000_000,
            status: NodeStatus::Online,
            token_hash: crate::node::token::hash_token(&"66".repeat(32)),
            ..Default::default()
        });
        let mut out = Vec::new();
        print_status(&mut app, &id, &mut out).expect("remote status");
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("Port: 25678"), "{text}");
        let mut list_out = Vec::new();
        print_list(&mut app, &mut list_out).expect("remote list");
        let list_text = String::from_utf8(list_out).unwrap();
        assert!(list_text.contains("25678"), "{list_text}");
        assert!(!temp.join("server.properties").exists());
        let _ = std::fs::remove_dir_all(temp);
    }

    #[test]
    fn print_logs_reads_remote_console_lines_from_the_node() {
        use crate::node::{NodeRecord, NodeStatus, NodeTarget, NodeTransport};
        use crate::runtime::Status;
        use std::sync::Arc;

        struct ConsoleTransport;
        impl NodeTransport for ConsoleTransport {
            fn enroll(
                &self,
                _target: &NodeTarget,
                _request: &crate::node::EnrollmentRequest,
            ) -> Result<crate::node::EnrollmentResponse, String> {
                Err("not used".to_string())
            }
            fn call(
                &self,
                _target: &NodeTarget,
                _node_token_hash: &str,
                _panel_token: &str,
                request: &crate::node::WireRequest,
            ) -> Result<crate::node::WireResponse, String> {
                use crate::node::{ConsoleLine, NodeReply, WireOperation, WireResponse};
                let reply = match &request.operation {
                    WireOperation::Status { .. } => NodeReply::Status(Status::Stopped),
                    WireOperation::Console { .. } => NodeReply::Console {
                        lines: vec![ConsoleLine {
                            seq: 7,
                            kind: crate::runtime::LogKind::Info,
                            text: "Remote console line".to_string(),
                        }],
                        cursor: 7,
                        reset: false,
                    },
                    WireOperation::Players { .. } => NodeReply::Players {
                        players: Vec::new(),
                        online_count: Some(0),
                        refused: Vec::new(),
                    },
                    _ => return Ok(WireResponse::error("unsupported in test transport")),
                };
                Ok(WireResponse::ok(reply))
            }
        }

        let temp = std::env::temp_dir().join(format!(
            "crafthost-cli-remote-logs-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&temp);
        fs::create_dir_all(&temp).unwrap();
        let mut server = ServerConfig::new("Remote", temp.clone());
        server.node_id = "remote-node".to_string();
        let id = server.id.clone();
        let config = AppConfig {
            servers: vec![server],
            ..Default::default()
        };
        let mut app = headless_app(config);
        app.identity_persisted = false;
        app.node_transport = Arc::new(ConsoleTransport);
        app.nodes.nodes.push(NodeRecord {
            id: "remote-node".to_string(),
            name: "Build box".to_string(),
            address: "https://node.example.test:38412".to_string(),
            certificate_fingerprint: "ab".repeat(32),
            agent_version: crate::version::VERSION.to_string(),
            protocol_version: crate::node::PROTOCOL_VERSION,
            last_seen: 1_700_000_000,
            status: NodeStatus::Online,
            token_hash: crate::node::token::hash_token(&"11".repeat(32)),
            ..Default::default()
        });
        let mut out = Vec::new();
        print_logs(&mut app, &id, false, &mut out).expect("remote console lines");
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("Remote console line"), "{text}");
        let _ = std::fs::remove_dir_all(temp);
    }

    #[test]
    fn tab_completions_list_every_documented_command_and_option() {
        let commands = [
            "list",
            "status",
            "start",
            "stop",
            "restart",
            "logs",
            "create",
            "backup",
            "switch",
            "login",
            "logout",
            "mode",
            "node",
            "gui",
            "open",
            "completions",
            "tui",
            "help",
        ];
        let bash_commands = BASH_COMPLETION
            .split("commands=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .expect("bash command list");
        for command in commands {
            assert!(
                bash_commands.split_whitespace().any(|item| item == command),
                "bash completion is missing {command}"
            );
            assert!(
                ZSH_COMPLETION.contains(&format!("'{command}:")),
                "zsh completion is missing {command}"
            );
            assert!(
                FISH_COMPLETION.contains(&format!("-a {command} -d")),
                "fish completion is missing {command}"
            );
            assert!(
                POWERSHELL_COMPLETION.contains(&format!("'{command}'")),
                "PowerShell completion is missing {command}"
            );
        }
        for option in [
            "accept-eula",
            "pro-mode",
            "world",
            "panel",
            "token-file",
            "bind",
            "address",
            "accept-loader-replacement",
            "accept-downgrade",
        ] {
            assert!(
                BASH_COMPLETION.contains(&format!("--{option}")),
                "bash completion is missing --{option}"
            );
            assert!(
                ZSH_COMPLETION.contains(&format!("--{option}")),
                "zsh completion is missing --{option}"
            );
            assert!(
                FISH_COMPLETION.contains(&format!("-l {option}")),
                "fish completion is missing -l {option}"
            );
            assert!(
                POWERSHELL_COMPLETION.contains(&format!("'--{option}'")),
                "PowerShell completion is missing --{option}"
            );
        }
    }

    #[test]
    fn parses_the_documented_commands() {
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
            parse(&["status", "My Server"]).unwrap(),
            Command::Status("My Server".to_string())
        );
        assert_eq!(
            parse(&["logs", "alpha", "--follow"]).unwrap(),
            Command::Logs {
                server: "alpha".to_string(),
                follow: true
            }
        );
        let create = parse(&[
            "create",
            "Alpha",
            "--software",
            "fabric",
            "--version",
            "1.21.4",
            "--port",
            "25565",
            "--ram",
            "4G",
        ])
        .unwrap();
        assert_eq!(
            create,
            Command::Create(CreateOptions {
                name: Some("Alpha".to_string()),
                software: Some("fabric".to_string()),
                version: Some("1.21.4".to_string()),
                port: Some(25565),
                ram_mb: Some(4096),
                dir: None,
                world: None,
                pro_mode: false,
                accept_eula: false,
                guided: false,
            })
        );
        assert_eq!(
            parse(&["mode", "portable", "--path", "C:/Tools"]).unwrap(),
            Command::ModePortable {
                path: Some(PathBuf::from("C:/Tools"))
            }
        );
        assert_eq!(
            parse(&[
                "switch",
                "Alpha",
                "--software",
                "fabric",
                "--version",
                "1.21.4",
                "--accept-loader-replacement",
                "--accept-downgrade"
            ])
            .unwrap(),
            Command::Switch(SwitchOptions {
                server: "Alpha".to_string(),
                software: Some("fabric".to_string()),
                version: Some("1.21.4".to_string()),
                accept_loader_replacement: true,
                accept_downgrade: true,
            })
        );
    }

    #[test]
    fn bad_arguments_are_usage_errors() {
        let parse = |args: &[&str]| {
            parse_args(
                &args
                    .iter()
                    .map(|value| value.to_string())
                    .collect::<Vec<_>>(),
            )
        };
        assert!(parse(&["nope"]).is_err());
        assert!(parse(&["status"]).is_err());
        assert!(parse(&["create", "x", "--software", "spigot"]).is_err());
        assert!(parse(&["create", "--software", "paper"]).is_err());
        assert!(parse(&["switch", "x"]).is_err());
        assert!(parse(&["switch", "x", "--software", "spigot"]).is_err());
        assert!(parse(&["switch", "x", "--version", "1.21.5", "--wat"]).is_err());
        assert!(parse(&["logs", "x", "--wat"]).is_err());
        assert_eq!(parse(&["--version"]).unwrap(), Command::Version);
        for command in [
            &["create", "--help"][..],
            &["login", "--help"],
            &["logout", "--help"],
            &["node", "--help"],
            &["node", "pair", "--help"],
            &["gui", "--help"],
            &["cli", "--help"],
        ] {
            assert_eq!(parse(command).unwrap(), Command::Help, "{command:?}");
        }
        assert_eq!(
            parse(&["node"]).unwrap(),
            Command::Node {
                panel: crate::node::DEFAULT_PANEL_URL.to_string(),
                token: None,
                token_file: None,
                name: None,
            }
        );
        assert_eq!(
            parse(&[
                "node",
                "--panel",
                "https://panel.example.test:8443",
                "--token",
                "abc",
                "--name",
                "Phone"
            ])
            .unwrap(),
            Command::Node {
                panel: "https://panel.example.test:8443".to_string(),
                token: Some("abc".to_string()),
                token_file: None,
                name: Some("Phone".to_string()),
            }
        );
        assert_eq!(
            parse(&["node", "--token-file", "C:/node/token"]).unwrap(),
            Command::Node {
                panel: crate::node::DEFAULT_PANEL_URL.to_string(),
                token: None,
                token_file: Some(PathBuf::from("C:/node/token")),
                name: None,
            }
        );
        assert!(parse(&["node", "--panel"]).is_err());
        assert!(parse(&["node", "--token"]).is_err());
        assert!(parse(&["node", "--token", ""]).is_err());
        assert!(parse(&["node", "--wat"]).is_err());
        assert_eq!(
            parse(&["node", "serve"]).unwrap(),
            Command::NodeServe {
                port: crate::node::DEFAULT_NODE_PORT,
                bind: "127.0.0.1".parse().unwrap(),
            }
        );
        assert_eq!(
            parse(&["node", "serve", "--port", "0"]).unwrap(),
            Command::NodeServe {
                port: 0,
                bind: "127.0.0.1".parse().unwrap(),
            }
        );
        assert_eq!(
            parse(&["node", "serve", "--bind", "::1", "--port", "0"]).unwrap(),
            Command::NodeServe {
                port: 0,
                bind: "::1".parse().unwrap(),
            }
        );
        assert!(parse(&["node", "serve", "--port"]).is_err());
        assert!(parse(&["node", "serve", "--port", "70000"]).is_err());
        assert!(parse(&["node", "serve", "--bind"]).is_err());
        assert!(parse(&["node", "serve", "--bind", "not-an-ip"]).is_err());
        assert!(parse(&["node", "serve", "--wat"]).is_err());
        assert_eq!(
            parse(&["node", "pair"]).unwrap(),
            Command::NodePair {
                address: format!("https://127.0.0.1:{}", crate::node::DEFAULT_NODE_PORT),
                port: crate::node::DEFAULT_NODE_PORT,
            }
        );
        assert_eq!(
            parse(&["node", "pair", "--port", "38412"]).unwrap(),
            Command::NodePair {
                address: "https://127.0.0.1:38412".to_string(),
                port: 38412,
            }
        );
        assert_eq!(
            parse(&[
                "node",
                "pair",
                "--address",
                "https://node.example.test:38412"
            ])
            .unwrap(),
            Command::NodePair {
                address: "https://node.example.test:38412".to_string(),
                port: 38412,
            }
        );
        assert!(parse(&["node", "pair", "--port"]).is_err());
        assert!(parse(&["node", "pair", "--port", "0"]).is_err());
        assert!(parse(&["node", "pair", "--address"]).is_err());
        assert!(parse(&["node", "pair", "--address", "http://127.0.0.1:38412"]).is_err());
        assert!(parse(&["node", "pair", "--wat"]).is_err());
    }

    #[test]
    fn node_command_reports_bad_panel_and_missing_token_without_printing_the_token() {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-cli-node-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let token = "ab".repeat(32);
        let args: Vec<OsString> = [
            "node",
            "--panel",
            "http://192.168.1.5:8443",
            "--token",
            &token,
            "--name",
            "Phone",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_with_identity_input(
            &args,
            AppConfig::default(),
            &dir,
            &mut io::empty(),
            &mut out,
            &mut err,
        );
        assert_eq!(code, 1);
        let text = String::from_utf8(err).unwrap();
        assert!(text.contains("https://"), "{text}");
        assert!(!text.contains(&token), "{text}");
        assert!(!String::from_utf8(out).unwrap().contains(&token));

        let missing = dir.join("missing-token");
        let args: Vec<OsString> = [
            OsString::from("node"),
            OsString::from("--name"),
            OsString::from("Phone"),
            OsString::from("--token-file"),
            missing.as_os_str().to_os_string(),
        ]
        .to_vec();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_with_identity_input(
            &args,
            AppConfig::default(),
            &dir,
            &mut io::empty(),
            &mut out,
            &mut err,
        );
        assert_eq!(code, 1);
        let text = String::from_utf8(err).unwrap();
        assert!(text.contains("No node token found"), "{text}");
        assert!(text.contains("CRAFTHOST_NODE_TOKEN"), "{text}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn the_windows_user_path_is_read_without_the_reg_tool() {
        let path = read_user_path().expect("the user PATH must be readable");
        assert!(!path.is_empty(), "this account should have a user PATH");
    }

    #[test]
    fn memory_sizes_accept_gigabytes_megabytes_and_plain_numbers() {
        assert_eq!(parse_ram("4G").unwrap(), 4096);
        assert_eq!(parse_ram("4096M").unwrap(), 4096);
        assert_eq!(parse_ram("4096").unwrap(), 4096);
        assert!(parse_ram("1").is_err());
        assert!(parse_ram("lots").is_err());
    }

    #[cfg(windows)]
    #[test]
    fn path_cleanup_keeps_other_entries_and_removes_duplicates() {
        let stored = r"C:\Tools;c:\tools\;C:\Users\Me\Documents\crafthost;C:\Users\Me\Documents\crafthost\;C:\Windows";
        assert_eq!(
            normalized_path_entries(stored),
            vec![
                r"C:\Tools",
                r"C:\Users\Me\Documents\crafthost",
                r"C:\Windows"
            ]
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_app_folder_is_added_once_and_expand_variables_survive() {
        let (updated, changed) =
            path_with_folder(r"%USERPROFILE%\bin;C:\Tools", r"C:\Apps\Crafthost");
        assert!(changed);
        assert_eq!(updated, r"C:\Apps\Crafthost;%USERPROFILE%\bin;C:\Tools");
        let (again, changed) = path_with_folder(&updated, r"c:\apps\crafthost\");
        assert!(!changed);
        assert_eq!(
            again
                .split(';')
                .filter(|entry| entry.to_lowercase().contains("crafthost"))
                .count(),
            1
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_source_build_folder_is_dropped_from_path_whether_or_not_it_exists() {
        let root = std::env::temp_dir().join(format!("crafthost-dev-{}", std::process::id()));
        let missing = root
            .join("missing")
            .join("crafthost")
            .join("target")
            .join("release");
        let present = root
            .join("present")
            .join("crafthost")
            .join("target")
            .join("release");
        std::fs::create_dir_all(&present).unwrap();
        let stored = format!(
            r"C:\Keep;{};C:\Other;{}",
            missing.display(),
            present.display()
        );
        assert_eq!(
            normalized_path_entries(&stored),
            vec![r"C:\Keep", r"C:\Other"]
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[test]
    fn the_open_cli_shell_waits_for_the_tui_without_a_prompt() {
        let exe = Path::new(r"C:\Program Files\Crafthost\crafthost.exe");
        let folder = Path::new(r"C:\Program Files\Crafthost");
        let powershell = cli_terminal_powershell_params(exe, folder);
        assert!(powershell.contains("-NoProfile"));
        assert!(!powershell.contains("-NoExit"));
        assert!(powershell.contains("Start-Process"));
        assert!(powershell.contains(r"'C:\Program Files\Crafthost\crafthost.exe'"));
        assert!(powershell.contains("-NoNewWindow"));
        assert!(powershell.contains("$null = $p.Handle"));
        assert!(powershell.contains("WaitForExit"));
        assert!(powershell.contains("exit $p.ExitCode"));
        assert!(powershell.contains(r"$env:PATH = 'C:\Program Files\Crafthost;'"));
        assert!(!powershell.contains("crafthost tui"));

        let cmd = cli_terminal_cmd_params(exe, folder);
        assert!(!cmd.contains("/K"));
        assert!(cmd.contains("/B"));
        assert!(cmd.contains("/WAIT"));
        assert!(cmd.contains(r#""C:\Program Files\Crafthost\crafthost.exe" tui"#));
        assert!(cmd.contains(r#"set "PATH=C:\Program Files\Crafthost;%PATH%""#));

        let quoted = cli_terminal_powershell_command(
            Path::new(r"C:\O'Brien\crafthost.exe"),
            Path::new(r"C:\O'Brien"),
        );
        assert!(quoted.contains(r"'C:\O''Brien\crafthost.exe'"));
        assert!(quoted.contains(r"'C:\O''Brien;'"));
    }

    #[cfg(windows)]
    #[test]
    fn a_drive_root_keeps_its_backslash() {
        assert_eq!(clean_path_entry(r"C:\"), r"C:\");
        assert_eq!(clean_path_entry(r"C:\Tools\"), r"C:\Tools");
        assert_eq!(clean_path_entry(r#""C:\Tools""#), r"C:\Tools");
    }

    #[test]
    fn guided_create_accepts_enter_for_every_default() {
        use std::io::Cursor;

        let _defaults = GUIDED_DEFAULTS_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let config = AppConfig::default();
        let base = std::env::temp_dir().join(format!("crafthost-guided-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mut input = Cursor::new("\n\n\n\n\n\n\n\n\n");
        let mut out = Vec::new();
        let options = guided_create_options(&config, &base, &mut input, &mut out).unwrap();
        assert_eq!(options.name.as_deref(), Some("My Minecraft server"));
        assert_eq!(options.software.as_deref(), Some("paper"));
        assert_eq!(options.version.as_deref(), Some("latest"));
        let reserved = reserved_ports(&config);
        let port = options.port.expect("a default port");
        assert!((1024..=65535).contains(&port));
        assert!(!reserved.contains(&port));
        assert_eq!(
            options.ram_mb,
            Some(wizard::recommend_ram(
                total_ram_mb(),
                wizard::Purpose::Friends.players(),
                false
            ))
        );
        assert_eq!(
            options.dir,
            Some(wizard::default_folder(&base, "My Minecraft server"))
        );
        assert_eq!(options.world.as_deref(), Some("new"));
        assert!(!options.pro_mode);
        assert!(!options.accept_eula);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("Name [My Minecraft server]: "), "{text}");
        let _ = std::fs::remove_dir_all(base);
        assert!(text.contains("Port ["));
        assert!(text.contains("Memory in MB ["));
        assert!(text.contains("World (new, or a world folder/.zip) [new]: "));
    }

    #[test]
    fn guided_create_repeats_an_invalid_answer_then_uses_the_defaults() {
        use std::io::Cursor;

        let _defaults = GUIDED_DEFAULTS_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let config = AppConfig::default();
        let base =
            std::env::temp_dir().join(format!("crafthost-guided-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mut input = Cursor::new("bad/name\nGood server\nspigot\nfabric\n\n\n\n\n\n\n\n");
        let mut out = Vec::new();
        let options = guided_create_options(&config, &base, &mut input, &mut out).unwrap();
        assert_eq!(options.name.as_deref(), Some("Good server"));
        assert_eq!(options.software.as_deref(), Some("fabric"));
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("Use letters, digits, spaces"), "{text}");
        assert!(text.contains("Use paper, vanilla, fabric"), "{text}");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn guided_create_reports_end_of_input_without_hanging() {
        use std::io::Cursor;

        let mut input = Cursor::new("");
        let mut out = Vec::new();
        let base =
            std::env::temp_dir().join(format!("crafthost-guided-empty-{}", std::process::id()));
        let error =
            guided_create_options(&AppConfig::default(), &base, &mut input, &mut out).unwrap_err();
        assert!(error.message.contains("end of its input"), "{error:?}");
        assert!(error.hint.unwrap_or_default().contains("with flags"));
    }
}
