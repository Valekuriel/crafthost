//! Panel-side node records stored in `nodes.json`.
//!
//! One record exists per enrolled machine. The plain node token never appears
//! in this file: only its SHA-256 hex hash is stored.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::node::token::hash_matches;

pub const NODES_FILE: &str = "nodes.json";
/// Stable id reserved for the local embedded node. It is never stored and
/// cannot be removed or disabled.
pub const LOCAL_NODE_ID: &str = "local";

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
/// token; the raw value stays only on the node.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeRecord {
    pub id: String,
    pub name: String,
    pub address: String,
    pub certificate_fingerprint: String,
    pub agent_version: String,
    pub protocol_version: u32,
    pub last_seen: i64,
    pub status: NodeStatus,
    pub token_hash: String,
}

impl NodeRecord {
    pub fn is_disabled(&self) -> bool {
        self.status == NodeStatus::Disabled
    }

    /// Constant-time check of the raw node token against the stored hash.
    pub fn verify_token(&self, token: &str) -> bool {
        !token.is_empty() && hash_matches(&self.token_hash, token)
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
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeRegistry {
    pub nodes: Vec<NodeRecord>,
}

impl NodeRegistry {
    pub fn load(dir: &Path) -> Result<Self, String> {
        let path = dir.join(NODES_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .map_err(|error| format!("could not read {}: {error}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(format!("could not read {}: {error}", path.display())),
        }
    }

    pub fn save(&self, dir: &Path) -> Result<(), String> {
        let path = dir.join(NODES_FILE);
        write_json(&path, self)
    }

    pub fn find(&self, id: &str) -> Option<&NodeRecord> {
        self.nodes.iter().find(|record| record.id == id)
    }

    pub fn find_mut(&mut self, id: &str) -> Option<&mut NodeRecord> {
        self.nodes.iter_mut().find(|record| record.id == id)
    }

    pub fn add(&mut self, record: NodeRecord) -> Result<(), String> {
        if record.id.trim().is_empty()
            || record.name.trim().is_empty()
            || record.address.trim().is_empty()
            || record.token_hash.trim().is_empty()
            || record.certificate_fingerprint.trim().is_empty()
        {
            return Err(
                "a node record needs an id, name, address, fingerprint and token hash".to_string(),
            );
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
        }
    }

    #[test]
    fn node_records_store_only_the_token_hash() {
        let dir = scratch();
        let token = NodeToken::from_value(&"c".repeat(64));
        let mut registry = NodeRegistry::default();
        registry.add(record(token.as_str())).unwrap();
        registry.save(&dir).unwrap();
        let text = fs::read_to_string(dir.join(NODES_FILE)).unwrap();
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
}
