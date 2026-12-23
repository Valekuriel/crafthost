//! End-to-end pairing through the loopback-only pairing gateway: short code,
//! pinned TLS, single use, expiry, replacement and outbound heartbeat.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crafthost::node::discovery::DiscoveryReply;
use crafthost::node::{
    pair_with_offers, NodeAgentSettings, NodeStatus, PairingGateway, PanelPairingCodes,
    PAIRING_TTL_SECS, PANEL_PAIRING_FILE,
};
use crafthost::schedule::unix_now;

fn temp_dir(name: &str) -> PathBuf {
    let unique = format!(
        "{}-{}-{}",
        name,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    );
    let dir = std::env::temp_dir().join(format!("crafthost-pair-{unique}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn offer_for(gateway: &PairingGateway) -> DiscoveryReply {
    DiscoveryReply {
        kind: "crafthost-pair-offer".to_string(),
        v: 1,
        nonce: "test".to_string(),
        fingerprint: gateway.fingerprint().to_string(),
        urls: gateway.urls().to_vec(),
    }
}

#[test]
fn pairing_code_pairs_a_node_over_pinned_tls_and_heartbeats_outbound() {
    let main_dir = temp_dir("main");
    let node_dir = temp_dir("node");
    let now = unix_now();
    let mut codes = PanelPairingCodes::load(&main_dir).unwrap();
    let issued = codes.issue(now, PAIRING_TTL_SECS).unwrap();
    codes.save(&main_dir).unwrap();
    let stored = fs::read_to_string(main_dir.join(PANEL_PAIRING_FILE)).unwrap();
    assert!(
        !stored.contains(&issued.code),
        "raw code must not be stored"
    );
    assert!(!stored.contains(&issued.display_code()));

    let gateway = PairingGateway::start_loopback(main_dir.clone(), 0).expect("gateway starts");
    let offer = offer_for(&gateway);

    // A wrong code is refused with a clear message and does not burn the code
    // or create a node record.
    let wrong = pair_with_offers(
        std::slice::from_ref(&offer),
        "AAAA-BBBB",
        "Living room PC",
        &node_dir,
    )
    .expect_err("wrong code is refused");
    assert!(wrong.contains("not valid or has expired"), "{wrong}");
    assert!(!node_dir.join("node_agent.json").exists());

    // The correct code creates the node record with name, platform and a
    // hashed token, and saves the node-side settings.
    let paired = pair_with_offers(
        std::slice::from_ref(&offer),
        &issued.display_code(),
        "Living room PC",
        &node_dir,
    )
    .expect("right code pairs");
    assert_eq!(paired.name, "Living room PC");
    assert_eq!(paired.panel_url, gateway.loopback_url());
    assert!(!paired.platform.is_empty());
    let token = fs::read_to_string(node_dir.join("node_token")).unwrap();
    let token = token.trim().to_string();
    assert_eq!(token.len(), 64);
    let saved = NodeAgentSettings::load(&node_dir)
        .unwrap()
        .expect("settings saved");
    assert_eq!(saved.panel_url, gateway.loopback_url());
    assert_eq!(saved.panel_fingerprint, gateway.fingerprint());
    assert_eq!(saved.node_id, paired.node_id);
    assert!(!fs::read_to_string(main_dir.join("panel.json"))
        .unwrap_or_default()
        .contains(&token));

    let nodes = crafthost::panel::load_nodes_from(&main_dir).unwrap();
    let record = nodes.find(&paired.node_id).expect("node record stored");
    assert_eq!(record.name, "Living room PC");
    assert_eq!(record.platform, paired.platform);
    assert_eq!(record.status, NodeStatus::Unknown);
    assert!(record.verify_token(&token));
    assert!(!record.token_hash.contains(&token));

    // The same code cannot be used a second time.
    let reuse = pair_with_offers(&[offer], &issued.display_code(), "Second PC", &node_dir)
        .expect_err("used code is refused");
    assert!(reuse.contains("already used"), "{reuse}");
    assert!(crafthost::panel::load_nodes_from(&main_dir)
        .unwrap()
        .find(&paired.node_id)
        .is_some());
    assert_eq!(
        crafthost::panel::load_nodes_from(&main_dir)
            .unwrap()
            .nodes
            .len(),
        1
    );

    // The saved settings start the outbound agent; the node registers with
    // its platform and heartbeat marks it online with load. No node port was
    // opened.
    let agent = crafthost::node::start_pairing_agent(&saved, &node_dir).expect("agent starts");
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut online = None;
    while Instant::now() < deadline {
        let loaded = crafthost::panel::load_nodes_from(&main_dir).unwrap();
        if let Some(record) = loaded.find(&paired.node_id) {
            if record.status == NodeStatus::Online {
                online = Some(record.clone());
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let online = online.expect("node turns online after register and heartbeat");
    assert_eq!(online.platform, paired.platform);
    assert_eq!(online.name, "Living room PC");
    assert!(online.last_seen > 0);
    drop(agent);
    drop(gateway);
    let _ = fs::remove_dir_all(&main_dir);
    let _ = fs::remove_dir_all(&node_dir);
}

#[test]
fn expired_and_replaced_codes_are_refused() {
    let main_dir = temp_dir("expired-main");
    let node_dir = temp_dir("expired-node");
    let now = unix_now();
    // An already expired code was issued 11 minutes ago.
    let mut codes = PanelPairingCodes::load(&main_dir).unwrap();
    let expired = codes
        .issue(now - PAIRING_TTL_SECS - 60, PAIRING_TTL_SECS)
        .unwrap();
    codes.save(&main_dir).unwrap();
    let gateway = PairingGateway::start_loopback(main_dir.clone(), 0).unwrap();
    let offer = offer_for(&gateway);
    let error = pair_with_offers(
        std::slice::from_ref(&offer),
        &expired.display_code(),
        "Old",
        &node_dir,
    )
    .expect_err("expired code is refused");
    assert!(error.contains("not valid or has expired"), "{error}");

    // A new code invalidates the previous unused code at once.
    let mut codes = PanelPairingCodes::load(&main_dir).unwrap();
    let first = codes.issue(now, PAIRING_TTL_SECS).unwrap();
    let second = codes.issue(now, PAIRING_TTL_SECS).unwrap();
    codes.save(&main_dir).unwrap();
    let error = pair_with_offers(
        std::slice::from_ref(&offer),
        &first.display_code(),
        "First",
        &node_dir,
    )
    .expect_err("replaced code is refused");
    assert!(error.contains("not valid or has expired"), "{error}");
    assert!(crafthost::panel::load_nodes_from(&main_dir)
        .unwrap()
        .nodes
        .is_empty());
    let paired = pair_with_offers(&[offer], &second.display_code(), "Fresh node", &node_dir)
        .expect("newest code works once");
    assert_eq!(paired.name, "Fresh node");
    drop(gateway);
    let _ = fs::remove_dir_all(&main_dir);
    let _ = fs::remove_dir_all(&node_dir);
}

/// Manual emulator harness, run with `--ignored --nocapture`. Starts the
/// loopback pairing gateway on the fixed pairing port, prints a fresh code
/// and waits for an Android emulator node (which reaches the host through
/// 10.0.2.2) to pair, register and heartbeat.
#[test]
#[ignore]
fn emulator_pairing_harness() {
    use std::io::Write;
    let dir = std::env::temp_dir().join(format!("crafthost-emulator-pair-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let mut codes = PanelPairingCodes::load(&dir).unwrap();
    let issued = codes.issue(unix_now(), PAIRING_TTL_SECS).unwrap();
    codes.save(&dir).unwrap();
    let gateway = PairingGateway::start_loopback(dir.clone(), 38413)
        .expect("loopback gateway starts on 38413");
    println!("PAIR_CODE={}", issued.display_code());
    let _ = std::io::stdout().flush();
    let deadline = Instant::now() + Duration::from_secs(240);
    let mut paired = None;
    while Instant::now() < deadline {
        let loaded = crafthost::panel::load_nodes_from(&dir).unwrap();
        if let Some(record) = loaded
            .nodes
            .iter()
            .find(|record| record.status == NodeStatus::Online)
        {
            paired = Some(record.clone());
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    match paired {
        Some(record) => {
            println!(
                "EMULATOR_PAIRING_OK name={} platform={} agent={} cpu={:?} last_seen={}",
                record.name,
                record.platform,
                record.agent_version,
                record.cpu_percent,
                record.last_seen
            );
        }
        None => {
            let loaded = crafthost::panel::load_nodes_from(&dir).unwrap();
            println!(
                "EMULATOR_PAIRING_TIMEOUT nodes={:?}",
                loaded
                    .nodes
                    .iter()
                    .map(|record| (&record.name, &record.platform, record.status))
                    .collect::<Vec<_>>()
            );
            panic!("emulator node did not come online");
        }
    }
    let _ = std::io::stdout().flush();
    drop(gateway);
    let _ = fs::remove_dir_all(&dir);
}
