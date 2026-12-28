//! End-to-end remote node run on one computer with two separate data folders.
//!
//! The panel app and the node agent are two separate Crafthost instances. The
//! node listens on this computer's real LAN IPv4 address, not on loopback, and
//! the panel reaches it through HTTPS with certificate pinning. The test covers
//! server setup, node enrollment, Start, Stop, console, files and a server move
//! to the node. It only uses temporary folders and test ports.

use crafthost::app::App;
use crafthost::model::{AppConfig, ServerConfig};
use crafthost::node::{
    self, Node, NodeReply, NodeRequest, NodeToken, StartRequest, TlsIdentity, PROTOCOL_VERSION,
};
use crafthost::runtime::{Status, StopOutcome};
use std::fs;
use std::io::{BufRead, BufReader};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// On Windows this test binds a real LAN address and may make Windows
/// Firewall ask about the test binary. Run it locally on purpose with
/// `cargo test --test lan_node -- --ignored`. On Linux CI it runs normally.
#[cfg_attr(windows, ignore = "binds a LAN address; run on purpose with --ignored")]
#[test]
fn panel_and_node_complete_a_server_run_over_the_lan_address() {
    let root = std::env::temp_dir().join(format!(
        "crafthost-lan-node-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&root);
    let panel_data = root.join("panel-data");
    let node_data = root.join("node-data");
    let local_server = root.join("panel-server");
    let node_server = root.join("node-server");
    fs::create_dir_all(&panel_data).unwrap();
    fs::create_dir_all(&node_data).unwrap();
    fs::create_dir_all(&local_server).unwrap();

    // Isolate this process before any App or data_dir call touches real app data.
    std::env::set_var("CRAFTHOST_DATA_DIR", &panel_data);

    let lan = lan_ipv4().expect("this computer needs a LAN IPv4 address for the LAN node test");
    let fake_java = compile_fake_java(&root);
    let server_port = {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.local_addr().unwrap().port()
    };

    // Server files as server creation leaves them: jar, eula, properties, plugin data.
    fs::write(local_server.join("server.jar"), b"fake server jar").unwrap();
    fs::write(local_server.join("eula.txt"), "eula=true\n").unwrap();
    fs::write(
        local_server.join("server.properties"),
        format!(
            "server-port={server_port}\nserver-ip=127.0.0.1\nonline-mode=false\nmotd=LAN test\n"
        ),
    )
    .unwrap();
    fs::write(local_server.join("lan-note.txt"), "created on panel\n").unwrap();
    fs::create_dir_all(local_server.join("plugins").join("Example")).unwrap();
    fs::write(
        local_server
            .join("plugins")
            .join("Example")
            .join("config.yml"),
        "enabled: true\n",
    )
    .unwrap();

    let server = ServerConfig {
        id: "lan-server".to_string(),
        owner: String::new(),
        node_id: String::new(),
        name: "LAN Test Server".to_string(),
        dir: local_server.clone(),
        jar: "server.jar".to_string(),
        launch_args: String::new(),
        version: "1.21.4".to_string(),
        software: "Paper".to_string(),
        memory_min_mb: 256,
        memory_max_mb: 512,
        cpu_cores: 0,
        disk_limit_mb: 0,
        java_path: fake_java.to_string_lossy().into_owned(),
        firewall_java_paths: Vec::new(),
        jvm_args: "-Xmx512M".to_string(),
        server_args: "--nogui".to_string(),
        pro_mode: false,
        pro_launch_override: String::new(),
        auto_restart: false,
        join_launcher: String::new(),
        join_instance: String::new(),
        tunnel_enabled: false,
        tunnel_provider: Default::default(),
        tunnel_fallback: false,
        playit_tunnel: Default::default(),
        geyser: false,
        bedrock_port: 19132,
        playit_bedrock: false,
    };

    let ctx = egui::Context::default();
    let mut app = App::with_config(
        &ctx,
        AppConfig {
            servers: vec![server.clone()],
            ..Default::default()
        },
    );
    app.identity_persisted = true;
    app.java_auto_download = false;
    app.show_server_list = false;

    // Panel creates a one-time join token. The node process starts with that
    // token in its own data folder and its own TLS certificate.
    let issued = app.create_join_token().expect("panel creates join token");
    NodeToken::store(&node_data, issued.token.as_str()).unwrap();
    let fingerprint = TlsIdentity::load_or_create(&node_data, "node", "crafthost-node")
        .unwrap()
        .fingerprint;
    let node_exe = env!("CARGO_BIN_EXE_crafthost");
    let mut node_command = Command::new(node_exe);
    node_command
        .args(["node", "serve", "--bind", &lan.to_string(), "--port", "0"])
        .env("CRAFTHOST_DATA_DIR", &node_data)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        node_command.creation_flags(0x0800_0000);
    }
    let mut child = node_command.spawn().expect("start node agent process");
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let port = read_node_port(stdout, stderr, &mut child, lan);
    let _node_guard = NodeGuard(child);

    // The panel connects to the node over the LAN address, not loopback.
    let address = format!("https://{lan}:{port}");
    assert!(!address.contains("127.0.0.1"));
    let record = app
        .add_node("LAN Node", &address, &fingerprint, &issued.token)
        .expect("panel enrolls the node over the LAN address");
    assert_eq!(record.address, address);
    assert_eq!(record.name, "LAN Node");
    assert_eq!(record.protocol_version, PROTOCOL_VERSION);
    assert_eq!(record.status, node::NodeStatus::Online);
    app.test_node(&record.id)
        .expect("node answers over the LAN");

    // Server actions before the move run through the normal server/node path.
    let local = app.node_for_server("lan-server").unwrap();
    assert_local_run(&local, &server.id, &server, &fake_java, server_port);
    assert_file_roundtrip(&local, &local_server, "panel before move");

    // Node move copies the stopped server in chunks through the LAN node.
    let moved = app
        .move_server_to_node("lan-server", &record.id, &node_server.to_string_lossy())
        .expect("move server to LAN node");
    assert!(
        moved.contains(&record.name),
        "unexpected move notice: {moved}"
    );
    let moved_cfg = app.cfg.find("lan-server").unwrap().clone();
    assert_eq!(moved_cfg.node_id, record.id);
    assert_eq!(moved_cfg.dir, node_server);
    assert!(node_server.join("server.jar").is_file());
    assert!(node_server.join("plugins/Example/config.yml").is_file());
    assert_eq!(
        fs::read_to_string(node_server.join("lan-note.txt")).unwrap(),
        "edited by panel before move\n"
    );
    assert!(!app.server_node_offline("lan-server"));

    // Start, Stop, console and files now go through the real remote node.
    let remote = app.node_for_server("lan-server").unwrap();
    let mut remote_cfg = moved_cfg.clone();
    remote_cfg.java_path = fake_java.to_string_lossy().into_owned();
    assert_node_run(&remote, "lan-server", &remote_cfg, &fake_java, server_port);
    assert_file_roundtrip(&remote, &node_server, "node after move");
    assert!(local_server.join("server.jar").is_file());
}

struct NodeGuard(Child);

impl Drop for NodeGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn read_node_port(
    stdout: impl std::io::Read,
    stderr: impl std::io::Read + Send + 'static,
    child: &mut Child,
    lan: Ipv4Addr,
) -> u16 {
    let stderr_handle = std::thread::spawn(move || {
        let mut text = String::new();
        let mut reader = BufReader::new(stderr);
        let _ = reader.read_line(&mut text);
        text
    });
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let expected = format!("Listening on https://{lan}:");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if let Some(port) = trimmed.strip_prefix(&expected) {
                    return port.trim().parse().expect("node port in startup line");
                }
            }
            Err(error) => panic!("could not read node startup output: {error}"),
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("node agent did not print its LAN listening address");
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    let error = stderr_handle.join().unwrap_or_default();
    panic!("node agent exited before listening: {error}");
}

fn assert_local_run(node: &Arc<dyn Node>, id: &str, cfg: &ServerConfig, java: &Path, port: u16) {
    let reply = node
        .start(StartRequest {
            config: cfg.clone(),
            java: java.to_string_lossy().into_owned(),
            java_major: None,
            port,
        })
        .expect("start local server");
    let _ = reply;
    wait_for_running(node, id);
    wait_for_console(node, id, "Done (0.1s)");
    assert!(node.send(id, "say hallo"));
    wait_for_console(node, id, "say hallo");
    assert!(
        matches!(node.stop(id), StopOutcome::Sent | StopOutcome::NotRunning),
        "server did not accept the stop command"
    );
    wait_for_stopped(node, id);
}

fn assert_node_run(node: &Arc<dyn Node>, id: &str, cfg: &ServerConfig, java: &Path, port: u16) {
    node.start(StartRequest {
        config: cfg.clone(),
        java: java.to_string_lossy().into_owned(),
        java_major: None,
        port,
    })
    .expect("start server on LAN node");
    wait_for_running(node, id);
    wait_for_console(node, id, "Done (0.1s)");
    assert!(node.send(id, "say remote"));
    wait_for_console(node, id, "say remote");
    assert!(matches!(
        node.stop(id),
        StopOutcome::Sent | StopOutcome::NotRunning
    ));
    wait_for_stopped(node, id);
}

fn wait_for_running(node: &Arc<dyn Node>, id: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let status = node.status(id);
        if matches!(status, Status::Running | Status::RunningUntracked) {
            return;
        }
        if Instant::now() > deadline {
            panic!(
                "server {id} did not reach Running; last status {}; console: {}",
                status.label(),
                console_text(node, id)
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wait_for_stopped(node: &Arc<dyn Node>, id: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let status = node.status(id);
        if !status.is_active() {
            return;
        }
        if Instant::now() > deadline {
            panic!(
                "server {id} did not stop; last status {}; console: {}",
                status.label(),
                console_text(node, id)
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wait_for_console(node: &Arc<dyn Node>, id: &str, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let text = console_text(node, id);
        if text.contains(needle) {
            return;
        }
        if Instant::now() > deadline {
            panic!("console for {id} never showed {needle:?}: {text}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn console_text(node: &Arc<dyn Node>, id: &str) -> String {
    match node.execute(NodeRequest::Console {
        server_id: id.to_string(),
        after_seq: 0,
    }) {
        Ok(NodeReply::Console { lines, .. }) => lines
            .into_iter()
            .map(|line| line.text)
            .collect::<Vec<_>>()
            .join("\n"),
        Ok(other) => format!("unexpected console reply: {other:?}"),
        Err(error) => format!("console error: {error}"),
    }
}

fn assert_file_roundtrip(node: &Arc<dyn Node>, root: &Path, marker: &str) {
    let entries = node.list_files(root, Path::new("")).unwrap();
    assert!(
        entries
            .iter()
            .any(|entry| entry.name == "server.properties"),
        "file list over node is missing server.properties: {entries:?}"
    );
    let properties = node
        .read_file(root, Path::new("server.properties"))
        .unwrap();
    assert!(properties.contains("motd=LAN test"));
    let old = node.read_file(root, Path::new("lan-note.txt")).unwrap();
    let updated = format!("edited by {marker}\n");
    node.write_file(root, Path::new("lan-note.txt"), &old, &updated)
        .unwrap();
    assert_eq!(
        node.read_file(root, Path::new("lan-note.txt")).unwrap(),
        updated
    );
}

fn compile_fake_java(root: &Path) -> PathBuf {
    let source = root.join("lan-fake-java.rs");
    fs::write(
        &source,
        r#"use std::io::{BufRead, Write};
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "-version") {
        eprintln!("openjdk version \"21.0.1\" 2024-01-16");
        return;
    }
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let _ = writeln!(out, "[12:00:00 INFO]: Starting minecraft server version 1.21.4");
    let _ = writeln!(out, "[12:00:00 INFO]: Done (0.1s)! For help, type \"help\"");
    let _ = out.flush();
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let command = line.trim();
        if command.is_empty() {
            continue;
        }
        if command == "stop" {
            let _ = writeln!(out, "[12:00:00 INFO]: Stopping the server");
            let _ = out.flush();
            break;
        }
        if command == "list" {
            let _ = writeln!(out, "[12:00:00 INFO]: There are 0 of a max of 20 players online:");
        } else {
            let _ = writeln!(out, "[12:00:00 INFO]: <{command}>");
        }
        let _ = out.flush();
    }
}
"#,
    )
    .unwrap();
    let exe = root.join(format!("lan-fake-java{}", std::env::consts::EXE_SUFFIX));
    let output = Command::new("rustc")
        .args(["--edition=2021", "-O"])
        .arg(&source)
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("rustc is available for the fake Java fixture");
    assert!(
        output.status.success(),
        "fake Java compile failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    exe
}

fn lan_ipv4() -> Option<Ipv4Addr> {
    if let Ok(value) = std::env::var("CRAFTHOST_LAN_IP") {
        if let Ok(ip) = value.trim().parse::<Ipv4Addr>() {
            if !ip.is_loopback() && !ip.is_unspecified() {
                return Some(ip);
            }
        }
    }
    let mut candidates = Vec::new();
    #[cfg(windows)]
    {
        let output = Command::new("ipconfig").output().ok()?;
        let text = String::from_utf8_lossy(&output.stdout);
        for line in text.lines() {
            if !line.contains("IPv4") {
                continue;
            }
            if let Some((_, value)) = line.rsplit_once(':') {
                if let Ok(ip) = value.trim().parse::<Ipv4Addr>() {
                    candidates.push(ip);
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(output) = Command::new("hostname").arg("-I").output() {
            let text = String::from_utf8_lossy(&output.stdout);
            for word in text.split_whitespace() {
                if let Ok(ip) = word.parse::<Ipv4Addr>() {
                    candidates.push(ip);
                }
            }
        }
    }
    candidates
        .into_iter()
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local())
        .max_by_key(|ip| match ip.octets()[0] {
            192 => 3,
            10 => 2,
            172 => 1,
            _ => 0,
        })
}
