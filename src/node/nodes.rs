//! Panel-side node records stored in the central panel document.
//!
//! One record exists per enrolled machine. The plain node token never appears
//! in panel storage: only its SHA-256 hex hash is stored.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::node::token::{generate, hash_matches, hash_token};

pub const NODES_FILE: &str = "nodes.json";
/// Stable id reserved for the local embedded node. It is never stored and
/// cannot be removed or disabled.
pub const LOCAL_NODE_ID: &str = "local";
/// What a node tells the panel to use as its heartbeat interval.
pub const NODE_HEARTBEAT_SECONDS: u32 = 30;
/// A node that has not sent a heartbeat for this many seconds is offline.
pub const NODE_HEARTBEAT_TIMEOUT_SECONDS: i64 = 90;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    #[default]
    Unknown,
    Online,
    Offline,
    Disabled,
}

impl NodeStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "Not tested",
            Self::Online => "Online",
            Self::Offline => "Offline",
            Self::Disabled => "Disabled",
        }
    }
}

/// One enrolled machine. `token_hash` is SHA-256 of the node's long-lived
/// token; the raw value stays only on the node and is shown once when the
/// panel creates the record. The heartbeat fields are the last load report
/// from the node; an old `last_seen` makes `effective_status` return offline.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeRecord {
    pub id: String,
    pub name: String,
    pub address: String,
    /// Endpoint port. Zero keeps the port written inside `address` for older
    /// records; a non-zero value is combined with `address` when it has no port.
    pub port: u16,
    /// Configured machine capacity in MB. Zero means not configured.
    pub total_ram_mb: u64,
    pub total_disk_mb: u64,
    /// Maximum number of servers this node may host. Zero means no limit.
    pub max_servers: u32,
    pub certificate_fingerprint: String,
    pub agent_version: String,
    /// Platform label reported at pairing or registration, for example
    /// `Windows`, `Linux` or `Android`. Empty for older records.
    #[serde(default)]
    pub platform: String,
    pub protocol_version: u32,
    pub last_seen: i64,
    pub status: NodeStatus,
    pub token_hash: String,
    /// Number of servers this node reported in its last heartbeat.
    pub server_count: u32,
    /// Server names or ids from the last heartbeat.
    pub servers: Vec<String>,
    /// Last reported CPU load in percent.
    pub cpu_percent: Option<f32>,
    pub memory_used_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    /// Last reported disk space of the node's data folder.
    #[serde(default)]
    pub disk_free_bytes: Option<u64>,
    #[serde(default)]
    pub disk_total_bytes: Option<u64>,
    /// Unix time when the node token expires; zero means no expiry. Rotation
    /// replaces the hash and makes the old token invalid at once.
    pub token_expires_at: i64,
}

impl NodeRecord {
    /// Creates a new token node record and returns the raw token once. Only
    /// the token hash is kept in the record.
    pub fn new_token_node(id: &str, name: &str, address: &str) -> (Self, String) {
        let token = generate();
        let record = Self {
            id: id.trim().to_string(),
            name: name.trim().to_string(),
            address: address.trim().to_string(),
            status: NodeStatus::Unknown,
            token_hash: hash_token(&token),
            ..Self::default()
        };
        (record, token)
    }

    /// Full HTTPS endpoint used for probes and server actions. Older records
    /// store the port in `address`; new records may keep it in `port`.
    pub fn endpoint(&self) -> String {
        endpoint_for(&self.address, self.port)
    }

    pub fn is_disabled(&self) -> bool {
        self.status == NodeStatus::Disabled
    }

    /// Constant-time check of the raw node token against the stored hash.
    pub fn verify_token(&self, token: &str) -> bool {
        !token.is_empty() && hash_matches(&self.token_hash, token)
    }

    pub fn is_token_expired(&self, now: i64) -> bool {
        self.token_expires_at > 0 && now >= self.token_expires_at
    }

    /// Replaces the token hash with a fresh token and returns the raw token
    /// once. The old token stops working at once; the node stays offline until
    /// it registers again with the new token. The last server report is
    /// cleared because it belongs to the old connection.
    pub fn rotate_token(&mut self) -> String {
        let token = generate();
        self.token_hash = hash_token(&token);
        self.token_expires_at = 0;
        if self.status != NodeStatus::Disabled {
            self.status = NodeStatus::Offline;
        }
        self.server_count = 0;
        self.servers.clear();
        self.cpu_percent = None;
        self.memory_used_bytes = None;
        self.memory_total_bytes = None;
        self.disk_free_bytes = None;
        self.disk_total_bytes = None;
        token
    }

    pub fn mark_disabled(&mut self) {
        self.status = NodeStatus::Disabled;
    }

    pub fn mark_seen(&mut self, now: i64) {
        if self.status != NodeStatus::Disabled {
            self.status = NodeStatus::Online;
            self.last_seen = now;
        }
    }

    /// The status shown to the owner. A node whose last heartbeat is older
    /// than the timeout is offline even when the stored status says online.
    pub fn effective_status(&self, now: i64) -> NodeStatus {
        if self.status == NodeStatus::Online
            && self.last_seen > 0
            && now.saturating_sub(self.last_seen) > NODE_HEARTBEAT_TIMEOUT_SECONDS
        {
            NodeStatus::Offline
        } else {
            self.status
        }
    }

    /// Keeps stored heartbeat values inside the ranges the panel displays.
    pub fn normalize_heartbeat(&mut self) {
        self.servers.truncate(500);
        self.server_count = self.server_count.max(self.servers.len() as u32);
        self.cpu_percent = self
            .cpu_percent
            .and_then(|cpu| cpu.is_finite().then(|| cpu.clamp(0.0, 100.0)));
        if let (Some(used), Some(total)) = (self.memory_used_bytes, self.memory_total_bytes) {
            if total > 0 && used > total {
                self.memory_used_bytes = Some(total);
            }
        }
    }

    /// Applies one heartbeat: marks the node online, updates the last seen
    /// time and stores the reported server list and load values.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_heartbeat(
        &mut self,
        now: i64,
        server_count: u32,
        servers: Vec<String>,
        cpu_percent: Option<f32>,
        memory_used_bytes: Option<u64>,
        memory_total_bytes: Option<u64>,
        disk_free_bytes: Option<u64>,
        disk_total_bytes: Option<u64>,
    ) {
        if self.is_disabled() {
            return;
        }
        self.status = NodeStatus::Online;
        self.last_seen = now;
        self.server_count = server_count.max(servers.len() as u32);
        self.servers = servers;
        self.cpu_percent = cpu_percent;
        self.memory_used_bytes = memory_used_bytes;
        self.memory_total_bytes = memory_total_bytes;
        self.disk_free_bytes = disk_free_bytes;
        self.disk_total_bytes = disk_total_bytes;
        self.normalize_heartbeat();
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeRegistry {
    pub nodes: Vec<NodeRecord>,
}

/// True when the address already carries an explicit port after its host.
pub fn address_has_port(address: &str) -> bool {
    let rest = address
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(address);
    let host_port = rest.split('/').next().unwrap_or_default();
    if let Some((host, port)) = host_port.rsplit_once(':') {
        !host.trim().is_empty() && port.parse::<u16>().is_ok_and(|port| port != 0)
    } else {
        false
    }
}

/// Combines an address and a separate port. A zero port or an address that
/// already contains a port is returned unchanged.
pub fn endpoint_for(address: &str, port: u16) -> String {
    let address = address.trim();
    if port == 0 || address_has_port(address) {
        return address.to_string();
    }
    let (scheme, rest) = match address.split_once("://") {
        Some((scheme, rest)) => (Some(scheme), rest),
        None => (None, address),
    };
    let (host, path) = match rest.split_once('/') {
        Some((host, path)) => (host, format!("/{path}")),
        None => (rest, String::new()),
    };
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    match scheme {
        Some(scheme) => format!("{scheme}://{host}:{port}{path}"),
        None => format!("{host}:{port}{path}"),
    }
}

impl NodeRegistry {
    pub fn load(dir: &Path) -> Result<Self, String> {
        crate::panel::load_nodes_from(dir)
    }

    pub fn save(&self, dir: &Path) -> Result<(), String> {
        crate::panel::save_nodes_to(dir, self)
    }

    pub fn find(&self, id: &str) -> Option<&NodeRecord> {
        self.nodes.iter().find(|record| record.id == id)
    }

    pub fn find_mut(&mut self, id: &str) -> Option<&mut NodeRecord> {
        self.nodes.iter_mut().find(|record| record.id == id)
    }

    /// Finds the node whose stored token hash matches. The comparison is
    /// constant-time and an empty token never matches.
    pub fn find_by_token(&self, token: &str) -> Option<&NodeRecord> {
        self.nodes.iter().find(|record| record.verify_token(token))
    }

    pub fn find_by_token_mut(&mut self, token: &str) -> Option<&mut NodeRecord> {
        self.nodes
            .iter_mut()
            .find(|record| record.verify_token(token))
    }

    pub fn add(&mut self, record: NodeRecord) -> Result<(), String> {
        if record.id.trim().is_empty()
            || record.name.trim().is_empty()
            || record.address.trim().is_empty()
            || record.token_hash.trim().is_empty()
        {
            return Err("a node record needs an id, name, address and token hash".to_string());
        }
        if record.id == LOCAL_NODE_ID {
            return Err("the local node cannot be replaced".to_string());
        }
        if self.nodes.iter().any(|existing| existing.id == record.id) {
            return Err("a node with that id is already enrolled".to_string());
        }
        self.nodes.push(record);
        Ok(())
    }

    /// Removes one remote node. The local node is never removable.
    pub fn remove(&mut self, id: &str) -> Result<NodeRecord, String> {
        if id == LOCAL_NODE_ID {
            return Err("the local node cannot be removed".to_string());
        }
        let index = self
            .nodes
            .iter()
            .position(|record| record.id == id)
            .ok_or_else(|| "that node is no longer in the list".to_string())?;
        Ok(self.nodes.remove(index))
    }
}

pub(crate) fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "the node record path has no parent folder".to_string())?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    let tmp: PathBuf = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(value)
        .map_err(|error| format!("could not encode {}: {error}", path.display()))?;
    fs::write(&tmp, text).map_err(|error| format!("could not write {}: {error}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|error| format!("could not replace {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::token::{hash_token, NodeToken};

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-nodes-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn record(token: &str) -> NodeRecord {
        NodeRecord {
            id: "node-1".to_string(),
            name: "Build machine".to_string(),
            address: "https://nodes.example.test:38412".to_string(),
            certificate_fingerprint: "ab".repeat(32),
            agent_version: "0.3.7".to_string(),
            protocol_version: 1,
            last_seen: 1000,
            status: NodeStatus::Online,
            token_hash: hash_token(token),
            ..NodeRecord::default()
        }
    }

    #[test]
    fn node_records_store_only_the_token_hash() {
        let dir = scratch();
        let token = NodeToken::from_value(&"c".repeat(64));
        let mut registry = NodeRegistry::default();
        registry.add(record(token.as_str())).unwrap();
        registry.save(&dir).unwrap();
        let text = fs::read_to_string(crate::panel::PanelData::path_in(&dir)).unwrap();
        assert!(!text.contains(token.as_str()));
        assert!(text.contains(&hash_token(token.as_str())));
        let loaded = NodeRegistry::load(&dir).unwrap();
        assert_eq!(loaded.nodes.len(), 1);
        assert!(loaded.nodes[0].verify_token(token.as_str()));
        assert!(!loaded.nodes[0].verify_token("wrong"));
        assert_eq!(loaded.nodes[0].token_hash, hash_token(token.as_str()));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn node_endpoint_combines_address_and_port() {
        assert_eq!(
            endpoint_for("https://node.example", 38412),
            "https://node.example:38412"
        );
        assert_eq!(endpoint_for("192.168.1.20", 38412), "192.168.1.20:38412");
        assert_eq!(
            endpoint_for("https://node.example:38412", 0),
            "https://node.example:38412"
        );
        assert_eq!(
            endpoint_for("https://node.example:38412", 9999),
            "https://node.example:38412"
        );
    }

    #[test]
    fn local_node_cannot_be_removed_or_replaced() {
        let mut registry = NodeRegistry::default();
        let mut local = record("d");
        local.id = LOCAL_NODE_ID.to_string();
        assert!(registry.add(local).is_err());
        registry.add(record("e")).unwrap();
        assert!(registry.remove(LOCAL_NODE_ID).is_err());
        assert!(registry.remove("node-1").is_ok());
        assert!(registry.nodes.is_empty());
    }

    #[test]
    fn records_survive_a_disk_round_trip_with_all_required_fields() {
        let dir = scratch();
        let mut registry = NodeRegistry::default();
        registry.add(record("f")).unwrap();
        registry.save(&dir).unwrap();
        let loaded = NodeRegistry::load(&dir).unwrap();
        assert_eq!(loaded, registry);
        let record = &loaded.nodes[0];
        assert_eq!(record.name, "Build machine");
        assert_eq!(record.address, "https://nodes.example.test:38412");
        assert_eq!(record.agent_version, "0.3.7");
        assert_eq!(record.last_seen, 1000);
        assert_eq!(record.status, NodeStatus::Online);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn token_node_returns_the_raw_token_once_and_stores_only_its_hash() {
        let (record, token) =
            NodeRecord::new_token_node("node-phone", "Phone", "http://192.168.1.20:38412");
        assert_eq!(token.len(), 64);
        assert!(!record.token_hash.contains(&token));
        assert!(record.verify_token(&token));
        assert!(!record.verify_token(&format!("{token}0")));
        assert_eq!(record.status, NodeStatus::Unknown);
        assert_eq!(record.server_count, 0);
        let json = serde_json::to_string(&record).unwrap();
        assert!(!json.contains(&token));
    }

    #[test]
    fn heartbeat_updates_load_and_server_list() {
        let (mut record, token) =
            NodeRecord::new_token_node("node-phone", "Phone", "https://phone.example.test:38412");
        record.apply_heartbeat(
            1_000,
            2,
            vec!["Survival".to_string(), "Creative".to_string()],
            Some(37.5),
            Some(1_500),
            Some(4_000),
            Some(10_000),
            Some(20_000),
        );
        assert_eq!(record.status, NodeStatus::Online);
        assert_eq!(record.last_seen, 1_000);
        assert_eq!(record.server_count, 2);
        assert_eq!(record.servers, vec!["Survival", "Creative"]);
        assert_eq!(record.cpu_percent, Some(37.5));
        assert_eq!(record.memory_used_bytes, Some(1_500));
        assert_eq!(record.memory_total_bytes, Some(4_000));
        assert_eq!(record.disk_free_bytes, Some(10_000));
        assert_eq!(record.disk_total_bytes, Some(20_000));
        assert!(record.verify_token(&token));
        let mut registry = NodeRegistry::default();
        registry.add(record).unwrap();
        assert!(registry.find_by_token(&token).is_some());
        assert!(registry.find_by_token("wrong").is_none());
    }

    #[test]
    fn a_missing_heartbeat_turns_online_into_offline() {
        let (mut record, _) =
            NodeRecord::new_token_node("node-phone", "Phone", "https://phone.example.test:38412");
        record.apply_heartbeat(
            1_000,
            1,
            vec!["Survival".to_string()],
            None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(record.effective_status(1_000), NodeStatus::Online);
        assert_eq!(
            record.effective_status(1_000 + NODE_HEARTBEAT_TIMEOUT_SECONDS),
            NodeStatus::Online
        );
        assert_eq!(
            record.effective_status(1_000 + NODE_HEARTBEAT_TIMEOUT_SECONDS + 1),
            NodeStatus::Offline
        );
        record.mark_disabled();
        assert_eq!(record.effective_status(9_999), NodeStatus::Disabled);
        record.apply_heartbeat(
            10_000,
            3,
            Vec::new(),
            Some(1.0),
            Some(2),
            Some(4),
            None,
            None,
        );
        assert_eq!(record.status, NodeStatus::Disabled);
        assert_eq!(record.last_seen, 1_000);
    }

    #[test]
    fn token_rotation_replaces_the_old_token_and_clears_the_report() {
        let (mut record, old_token) =
            NodeRecord::new_token_node("node-phone", "Phone", "https://phone.test:38412");
        record.apply_heartbeat(
            1_000,
            2,
            vec!["Survival".to_string(), "Creative".to_string()],
            Some(10.0),
            Some(100),
            Some(200),
            Some(300),
            Some(400),
        );
        let new_token = record.rotate_token();
        assert_ne!(new_token, old_token);
        assert!(!record.verify_token(&old_token));
        assert!(record.verify_token(&new_token));
        assert_eq!(record.status, NodeStatus::Offline);
        assert_eq!(record.server_count, 0);
        assert!(record.servers.is_empty());
        assert_eq!(record.cpu_percent, None);
        assert_eq!(record.disk_free_bytes, None);
        assert_eq!(record.disk_total_bytes, None);
        assert!(!serde_json::to_string(&record).unwrap().contains(&new_token));
    }

    #[test]
    fn token_expiry_is_optional_and_checked_against_now() {
        let (mut record, _) =
            NodeRecord::new_token_node("node-phone", "Phone", "https://phone.test:38412");
        assert!(!record.is_token_expired(9_999));
        record.token_expires_at = 1_000;
        assert!(!record.is_token_expired(999));
        assert!(record.is_token_expired(1_000));
        assert!(record.is_token_expired(1_001));
    }
}
