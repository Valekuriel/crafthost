use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;

use crate::loader::ServerFlavor;
use crate::minecraft::Properties;
use crate::node::protocol::{BackupPruneRequest, FileUploadRequest, NodeRequest, ProvisionRequest};
use crate::node::{identity, LocalNode, LoopbackClient, Node, NodeIdentity, NodeServer, NodeToken};
use crate::schedule::Scheduler;

static NEXT_SCRATCH: AtomicUsize = AtomicUsize::new(1);

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "crafthost-node-{name}-{}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0),
        NEXT_SCRATCH.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create node scratch folder");
    dir
}

fn local_node(name: &str) -> (Arc<LocalNode>, PathBuf) {
    let dir = scratch(name);
    let state = dir.join("state");
    let ctx = egui::Context::default();
    let node = Arc::new(LocalNode::new(&ctx, NodeIdentity::local_default(), state));
    (node, dir)
}

#[test]
fn local_node_identity_is_stable_and_node_interface_handles_files_and_schedules() {
    let (local, dir) = local_node("interface");
    let root = dir.join("server");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("server.properties"), "server-port=25565\n").unwrap();

    let node: &dyn Node = local.as_ref();
    assert_eq!(node.identity(), NodeIdentity::local_default());
    let entries = node.list_files(&root, std::path::Path::new("")).unwrap();
    assert!(entries
        .iter()
        .any(|entry| entry.name == "server.properties"));
    assert_eq!(
        node.read_file(&root, std::path::Path::new("server.properties"))
            .unwrap(),
        "server-port=25565\n"
    );
    node.create_folder(&root, std::path::Path::new(""), "plugins")
        .unwrap();
    fs::write(root.join("notes.txt"), "before").unwrap();
    node.write_file(&root, std::path::Path::new("notes.txt"), "before", "after")
        .unwrap();
    assert_eq!(fs::read_to_string(root.join("notes.txt")).unwrap(), "after");
    let mut properties = Properties::load(&root);
    properties.set("server-port", "25570");
    properties.set_bool("white-list", true);
    node.write_properties(&root, &properties).unwrap();
    let saved = Properties::load(&root);
    assert_eq!(saved.get("server-port"), Some("25570"));
    assert!(saved.get_bool("white-list", false));
    let renamed = node
        .rename_entry(&root, std::path::Path::new("notes.txt"), "renamed.txt")
        .unwrap();
    assert_eq!(renamed, PathBuf::from("renamed.txt"));
    node.delete_file(&root, std::path::Path::new("renamed.txt"))
        .unwrap();
    assert!(!root.join("renamed.txt").exists());

    let (schedules, changed) = node.normalize_schedules(Scheduler::default(), 100);
    assert!(!changed);
    assert_eq!(schedules, Scheduler::default());
    let pruned = node
        .prune_backups(BackupPruneRequest {
            server_dir: root.clone(),
            retention: Default::default(),
            now: 0,
        })
        .unwrap();
    assert_eq!(pruned.removed, 0);
    assert_eq!(
        node.stop("not-running"),
        crate::runtime::StopOutcome::NotRunning
    );
    assert!(!node.send("not-running", "say hi"));
    assert_eq!(node.status("not-running"), crate::runtime::Status::Stopped);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn local_node_serves_chunked_files_stats_and_refuses_bad_provision() {
    let (local, dir) = local_node("step8");
    let root = dir.join("server");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("data.bin"), b"hello world").unwrap();
    let node: &dyn Node = local.as_ref();
    let chunk = node
        .download_file_chunk(&root, Path::new("data.bin"), 0, 4)
        .unwrap();
    assert_eq!(chunk.offset, 0);
    assert_eq!(chunk.total, 11);
    assert!(!chunk.eof);
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(&chunk.data)
            .unwrap(),
        b"hell"
    );
    let tail = node
        .download_file_chunk(&root, Path::new("data.bin"), 8, 4)
        .unwrap();
    assert!(tail.eof);
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(&tail.data)
            .unwrap(),
        b"rld"
    );
    let size = node
        .upload_file_chunk(FileUploadRequest {
            root: root.clone(),
            relative: PathBuf::from("uploaded.bin"),
            upload_id: "0123456789abcdef".to_string(),
            offset: 0,
            total: 3,
            data: "YWJj".to_string(),
            last: true,
        })
        .unwrap();
    assert_eq!(size, 3);
    assert_eq!(fs::read(root.join("uploaded.bin")).unwrap(), b"abc");
    assert!(node
        .download_file_chunk(&root, Path::new("../outside"), 0, 4)
        .is_err());
    assert!(node
        .upload_file_chunk(FileUploadRequest {
            root: root.clone(),
            relative: PathBuf::from("../outside.bin"),
            upload_id: "0123456789abcdef".to_string(),
            offset: 0,
            total: 1,
            data: "eA==".to_string(),
            last: true,
        })
        .is_err());
    let stats = node.node_stats();
    assert!(stats.memory_total_bytes.is_some() || stats.disk_free_bytes.is_some());
    let bad = node
        .provision(
            ProvisionRequest {
                server_id: "srv".to_string(),
                name: "Bad".to_string(),
                dir: PathBuf::from("relative/server"),
                software: ServerFlavor::Paper,
                version: "1.21.4".to_string(),
                port: 25565,
                memory_mb: 2048,
                players: 20,
                motd: "Bad".to_string(),
                accept_eula: true,
            },
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap_err();
    assert!(bad.contains("full folder path"), "{bad}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn node_identity_file_persists_id_and_name() {
    let dir = scratch("identity");
    let first = identity::load_or_create(&dir).expect("create identity");
    assert_eq!(first.name, identity::DEFAULT_NODE_NAME);
    assert!(!first.id.is_empty());
    let second = identity::load_or_create(&dir).expect("reload identity");
    assert_eq!(first, second);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn token_is_generated_persisted_and_redacted() {
    let dir = scratch("token");
    let first = NodeToken::load_or_create(&dir).expect("create token");
    let second = NodeToken::load_or_create(&dir).expect("reload token");
    assert!(first.verify(second.as_str()));
    assert_eq!(first.as_str().len(), 64);
    assert!(first.as_str().bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert!(!format!("{first:?}").contains(first.as_str()));
    assert!(!first.verify(""));
    assert!(!first.verify("wrong"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(dir.join(crate::node::token::NODE_TOKEN_FILE))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "token file must be private");
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn valid_wrong_and_missing_tokens_gate_the_loopback_node() {
    let (local, dir) = local_node("auth");
    let token = NodeToken::load_or_create(&dir).unwrap();
    let server = NodeServer::start(Arc::clone(&local), token.clone(), 0).expect("start node");
    let addr = server.local_addr();
    assert_eq!(addr.ip().to_string(), "127.0.0.1");

    let valid = LoopbackClient::connect(addr, token.clone()).unwrap();
    assert_eq!(valid.identity(), NodeIdentity::local_default());

    let root = dir.join("server");
    fs::create_dir_all(&root).unwrap();
    let victim = root.join("keep.txt");
    fs::write(&victim, "keep").unwrap();

    let wrong = LoopbackClient::connect(addr, NodeToken::from_value(&"0".repeat(64))).unwrap();
    let error = wrong.identity_err();
    assert!(error.to_lowercase().contains("unauthorized"), "{error}");
    assert!(wrong
        .delete_file(&root, std::path::Path::new("keep.txt"))
        .is_err());
    assert!(victim.exists(), "an unauthorized request must not run");

    let missing = LoopbackClient::without_token(addr).unwrap();
    assert!(missing
        .identity_err()
        .to_lowercase()
        .contains("unauthorized"));
    assert!(missing
        .delete_file(&root, std::path::Path::new("keep.txt"))
        .is_err());
    assert!(victim.exists());

    assert!(valid
        .delete_file(&root, std::path::Path::new("keep.txt"))
        .is_ok());
    assert!(!victim.exists());

    // The request/response interface also works through the explicit enum.
    assert!(matches!(
        valid.execute(NodeRequest::Identity),
        Ok(crate::node::NodeReply::Identity(_))
    ));
    drop(server);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn loopback_client_refuses_a_non_loopback_address() {
    let addr = "0.0.0.0:38412".parse().unwrap();
    assert!(LoopbackClient::connect(addr, NodeToken::from_value("token")).is_err());
    let addr = "192.168.1.10:38412".parse().unwrap();
    assert!(LoopbackClient::without_token(addr).is_err());
}

#[test]
fn node_protocol_carries_schedule_operations_over_loopback() {
    let (local, dir) = local_node("schedules");
    let token = NodeToken::load_or_create(&dir).unwrap();
    let server = NodeServer::start(Arc::clone(&local), token.clone(), 0).expect("start node");
    let client = LoopbackClient::connect(server.local_addr(), token).unwrap();
    let (schedules, changed) = client.normalize_schedules(Scheduler::default(), 42);
    assert!(!changed);
    assert_eq!(schedules, Scheduler::default());
    let (schedules, actions) = client.advance_schedules(Scheduler::default(), 42, &[]);
    assert!(actions.is_empty());
    assert_eq!(schedules, Scheduler::default());
    drop(server);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn protocol_requests_type_checks_the_server_config_payload() {
    // Keep the helper used by the protocol tests honest: ServerConfig itself is
    // serializable, so a start request can cross the node boundary.
    let config = crate::model::ServerConfig::default();
    let request = NodeRequest::Start(crate::node::StartRequest {
        config: config.clone(),
        java: "java".to_string(),
        java_major: Some(21),
        port: 25565,
    });
    let text = serde_json::to_string(&request).unwrap();
    let round: NodeRequest = serde_json::from_str(&text).unwrap();
    match round {
        NodeRequest::Start(start) => assert_eq!(start.config.id, config.id),
        _ => panic!("wrong request variant"),
    }
}

#[test]
fn node_health_reports_the_agent_version_without_touching_servers() {
    let (local, dir) = local_node("health");
    let node: &dyn Node = local.as_ref();
    let health = node.health().unwrap();
    assert_eq!(health.agent_version, crate::version::VERSION);
    assert_eq!(health.protocol_version, crate::node::PROTOCOL_VERSION);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn local_node_reconciles_saved_processes_and_blocks_duplicate_starts() {
    let root = scratch("reconcile");
    let state_root = root.join("state");
    let ctx = egui::Context::default();
    let node: Arc<dyn Node> = Arc::new(LocalNode::new(
        &ctx,
        NodeIdentity::local_default(),
        state_root.clone(),
    ));
    assert_eq!(node.status("untracked"), crate::runtime::Status::Stopped);

    let pid = std::process::id();
    let start = crate::process_state::process_start_time(pid).expect("test process start time");
    let alive = crate::process_state::ServerProcessState::new(
        "untracked",
        "Untracked server",
        &root.join("server"),
        &root.join("server/server.jar"),
        pid,
        start,
        25565,
        1024,
        2048,
    );
    crate::process_state::write_in(&state_root, &alive).unwrap();
    assert_eq!(
        node.status("untracked"),
        crate::runtime::Status::RunningUntracked
    );
    let mut config = crate::model::ServerConfig::new("Untracked server", root.join("server"));
    config.id = "untracked".to_string();
    let error = node
        .execute(NodeRequest::Start(crate::node::StartRequest {
            config,
            java: "java".to_string(),
            java_major: Some(21),
            port: 25565,
        }))
        .unwrap_err();
    assert!(error.contains("running (untracked)"), "{error}");

    let stale = crate::process_state::ServerProcessState::new(
        "stale",
        "Stale server",
        &root.join("stale"),
        &root.join("stale/server.jar"),
        u32::MAX,
        1,
        25566,
        1024,
        2048,
    );
    crate::process_state::write_in(&state_root, &stale).unwrap();
    assert_eq!(node.status("stale"), crate::runtime::Status::Stopped);
    assert!(
        crate::process_state::load_from(&state_root, "stale")
            .unwrap()
            .is_none(),
        "a dead saved process must be removed so it cannot stick"
    );
    crate::process_state::remove_in(&state_root, "untracked");
    let _ = fs::remove_dir_all(root);
}

trait IdentityTestExt {
    fn identity_err(&self) -> String;
}

impl IdentityTestExt for LoopbackClient {
    fn identity_err(&self) -> String {
        self.execute(NodeRequest::Identity)
            .expect_err("unauthorized identity request must fail")
            .to_string()
    }
}

#[test]
fn manual_connect_saves_token_and_pins_local_panel_certificate() {
    let dir = scratch("manual-connect");
    fs::write(dir.join("panel_tls_cert.der"), b"local-panel-cert").unwrap();
    let token = "a".repeat(64);
    let result =
        crate::node::connect_manual("https://127.0.0.1:8443/", &token, "  ", &dir).unwrap();
    assert_eq!(result.panel_url, "https://127.0.0.1:8443");
    assert_eq!(
        result.settings.panel_fingerprint,
        crate::minecraft::sha256_hex(b"local-panel-cert")
    );
    assert!(!result.name.is_empty());
    let saved = crate::node::NodeAgentSettings::load(&dir)
        .unwrap()
        .expect("saved settings");
    assert_eq!(saved.panel_url, result.panel_url);
    assert_eq!(saved.node_id, result.node_id);
    assert_eq!(
        NodeToken::load_or_create(&dir).unwrap().as_str(),
        token,
        "the typed node token is kept for the next start"
    );
}

#[test]
fn manual_connect_uses_system_trust_for_remote_https_and_rejects_bad_input() {
    let dir = scratch("manual-connect-remote");
    let token = "b".repeat(64);
    let result =
        crate::node::connect_manual("https://panel.example.org/", &token, "Laptop", &dir).unwrap();
    assert!(
        result.settings.panel_fingerprint.is_empty(),
        "a remote https panel with a public certificate must use the system trust store"
    );
    assert_eq!(result.name, "Laptop");
    assert!(crate::node::NodeAgentSettings::load(&dir)
        .unwrap()
        .unwrap()
        .panel_fingerprint
        .is_empty());
    assert!(crate::node::connect_manual("", &token, "", &dir)
        .unwrap_err()
        .contains("address"));
    assert!(
        crate::node::connect_manual("http://192.168.1.5:8443", &token, "", &dir)
            .unwrap_err()
            .contains("https")
    );
    assert!(
        crate::node::connect_manual("https://panel.example.org", "short", "", &dir)
            .unwrap_err()
            .contains("64")
    );
}
