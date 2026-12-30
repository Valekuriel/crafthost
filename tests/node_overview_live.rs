//! Real live run of the Node overview against a second node process on this
//! computer with its own data folder and its own HTTPS port on 127.0.0.1.
//!
//! Ignored by default because it starts a real listener and a second process.
//! Run on purpose with:
//! `cargo test --test node_overview_live -- --ignored --nocapture`
//! Only temporary folders and a loopback port are used; the real app config is
//! isolated through CRAFTHOST_DATA_DIR before the app starts.

use std::fs;
use std::io::{BufRead, BufReader};
use std::net::Ipv4Addr;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crafthost::app::App;
use crafthost::model::{AppConfig, ServerConfig};
use crafthost::node::{NodeToken, TlsIdentity};

#[test]
#[ignore = "starts a real loopback node listener and a second process"]
fn node_overview_shows_live_remote_node_from_second_loopback_port() {
    let root = std::env::temp_dir().join(format!(
        "crafthost-node-overview-live-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&root);
    let panel_data = root.join("panel-data");
    let node_data = root.join("node-data");
    let remote_dir = root.join("remote-server");
    fs::create_dir_all(&panel_data).unwrap();
    fs::create_dir_all(&node_data).unwrap();
    fs::create_dir_all(&remote_dir).unwrap();

    // Isolate this test process before any app or config call.
    std::env::set_var("CRAFTHOST_DATA_DIR", &panel_data);

    let ctx = egui::Context::default();
    let mut app = App::with_config(&ctx, AppConfig::default());
    app.identity_persisted = true;
    app.java_auto_download = false;
    app.update.auto_check_pending = false;

    let issued = app.create_join_token().expect("panel creates join token");
    NodeToken::store(&node_data, issued.token.as_str()).unwrap();
    let fingerprint = TlsIdentity::load_or_create(&node_data, "node", "crafthost-node")
        .unwrap()
        .fingerprint;
    let node_exe = env!("CARGO_BIN_EXE_crafthost");
    let mut node_command = Command::new(node_exe);
    node_command
        .args(["node", "serve", "--bind", "127.0.0.1", "--port", "0"])
        .env("CRAFTHOST_DATA_DIR", &node_data)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        node_command.creation_flags(0x0800_0000);
    }
    let mut child = node_command.spawn().expect("start second node process");
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let port = read_node_port(stdout, stderr, &mut child);
    let _guard = NodeGuard(child);
    assert_ne!(port, 0);

    let address = format!("https://127.0.0.1:{port}");
    let record = app
        .add_node("Second node", &address, &fingerprint, &issued.token)
        .expect("panel enrolls the second node on its loopback port");
    app.test_node(&record.id)
        .expect("second node answers health");
    let remote_node = app
        .node_client_for_id(&record.id)
        .expect("remote node client");
    let live_stats = remote_node.node_stats();
    println!("live remote stats: {live_stats:?}");
    println!("local node stats: {:?}", app.node.node_stats());
    assert!(live_stats.cpu_percent.is_some(), "live node reports CPU");
    assert!(
        live_stats.memory_total_bytes.unwrap_or(0) > 0,
        "live node reports total RAM"
    );
    assert!(
        live_stats.disk_total_bytes.unwrap_or(0) > 0,
        "live node reports total disk size"
    );
    assert!(
        live_stats.disk_free_bytes.unwrap_or(0) <= live_stats.disk_total_bytes.unwrap_or(0),
        "free disk cannot exceed total disk"
    );

    let mut server = ServerConfig::new("Second server", remote_dir);
    server.node_id = record.id.clone();
    app.cfg.servers.push(server);

    app.refresh_node_stats();
    let rows = app.node_overview_rows();
    assert!(rows[0].local, "the first row is this computer");
    assert_eq!(rows[0].status, "Online");
    let remote = rows
        .iter()
        .find(|row| row.id == record.id)
        .expect("remote row in the overview");
    println!("live overview row: {remote:?}");
    assert!(remote.online, "remote node is online");
    assert_eq!(remote.status, "Online");
    assert_ne!(remote.cpu, "n/a");
    assert_ne!(remote.ram, "n/a");
    assert!(
        remote.disk.contains("% used"),
        "remote disk must show real usage: {}",
        remote.disk
    );
    assert!(
        remote.last_answer.ends_with(')'),
        "last answer must show a clock time and age: {}",
        remote.last_answer
    );
    assert!(
        remote
            .servers
            .iter()
            .any(|server| server.name == "Second server"),
        "assigned server must be listed under the remote node"
    );

    // The second node is reachable while it runs and the overview has its
    // values; then the child is stopped and removed by the guard.
    drop(_guard);
    let _ = fs::remove_dir_all(&root);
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
) -> u16 {
    let stderr_handle = std::thread::spawn(move || {
        let mut text = String::new();
        let mut reader = BufReader::new(stderr);
        let _ = reader.read_line(&mut text);
        text
    });
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let expected = format!("Listening on https://{}:", Ipv4Addr::LOCALHOST);
    let deadline = Instant::now() + Duration::from_secs(30);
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
            panic!("node did not print its loopback listening address");
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    let error = stderr_handle.join().unwrap_or_default();
    panic!("node exited before listening: {error}");
}
