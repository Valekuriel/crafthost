//! Stable node identity stored with the install (`node.json`).

use std::fs;
use std::path::Path;

use argon2::password_hash::rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};

pub const NODE_FILE: &str = "node.json";
pub const DEFAULT_NODE_NAME: &str = "Local node";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeIdentity {
    pub id: String,
    pub name: String,
}

impl NodeIdentity {
    /// Stable in-memory identity for headless tests and local mode before the
    /// on-disk identity is loaded. It never touches a real data folder.
    pub fn local_default() -> Self {
        Self {
            id: "local".to_string(),
            name: DEFAULT_NODE_NAME.to_string(),
        }
    }
}

/// Loads `node.json`, creating it with a random id and the default name on the
/// first call. Invalid existing files are reported instead of overwritten.
pub fn load_or_create(dir: &Path) -> Result<NodeIdentity, String> {
    let path = dir.join(NODE_FILE);
    match fs::read_to_string(&path) {
        Ok(text) => {
            let identity: NodeIdentity = serde_json::from_str(&text)
                .map_err(|error| format!("could not read {}: {error}", path.display()))?;
            if identity.id.trim().is_empty() || identity.name.trim().is_empty() {
                return Err(format!("{} has an empty node id or name", path.display()));
            }
            Ok(identity)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let identity = NodeIdentity {
                id: random_id(),
                name: DEFAULT_NODE_NAME.to_string(),
            };
            save(&path, &identity)?;
            Ok(identity)
        }
        Err(error) => Err(format!("could not read {}: {error}", path.display())),
    }
}

fn save(path: &Path, identity: &NodeIdentity) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "the node identity path has no parent folder".to_string())?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(identity)
        .map_err(|error| format!("could not encode the node identity: {error}"))?;
    fs::write(&tmp, text).map_err(|error| format!("could not write {}: {error}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|error| format!("could not replace {}: {error}", path.display()))
}

fn random_id() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    let mut id = String::with_capacity(32);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut id, "{byte:02x}");
    }
    id
}
