//! Private node token stored with the install (`node_token`).
//!
//! The token is generated on first node start, written with mode 0600 on Unix
//! and never logged or shown in the UI. Its `Debug` form is redacted.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use argon2::password_hash::rand_core::{OsRng, RngCore};

pub const NODE_TOKEN_FILE: &str = "node_token";
/// Private bearer token the panel sends to enrolled nodes.
pub const PANEL_TOKEN_FILE: &str = "panel_token";
const TOKEN_BYTES: usize = 32;

/// A private bearer token for the loopback node connection.
#[derive(Clone, PartialEq, Eq)]
pub struct NodeToken(String);

impl fmt::Debug for NodeToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("NodeToken(<redacted>)")
    }
}

impl NodeToken {
    /// Loads the token or generates a fresh one on the first node start.
    pub fn load_or_create(dir: &Path) -> Result<Self, String> {
        Self::load_or_create_named(dir, NODE_TOKEN_FILE)
    }

    /// Loads or creates the private bearer token the panel sends to enrolled
    /// nodes (`panel_token`). The headless panel binary uses the same token as
    /// the desktop app so node enrollment works on both sides.
    pub fn load_or_create_panel(dir: &Path) -> Result<Self, String> {
        Self::load_or_create_named(dir, PANEL_TOKEN_FILE)
    }

    /// Loads or creates one named private token in the app data folder.
    pub(crate) fn load_or_create_named(dir: &Path, file_name: &str) -> Result<Self, String> {
        let path = dir.join(file_name);
        match fs::read_to_string(&path) {
            Ok(text) => {
                let value = text.trim().to_string();
                if !valid_token(&value) {
                    return Err(format!(
                        "{} is not a valid node token; delete it to generate a new one",
                        path.display()
                    ));
                }
                set_private_file(&path);
                Ok(Self(value))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let token = Self(generate());
                save(&path, token.as_str())?;
                Ok(token)
            }
            Err(error) => Err(format!("could not read {}: {error}", path.display())),
        }
    }

    /// Promotes a one-time join token into the node's long-lived `node_token`.
    pub fn store(dir: &Path, value: &str) -> Result<Self, String> {
        if !valid_token(value) {
            return Err("the node token must be 64 hex characters".to_string());
        }
        save(&dir.join(NODE_TOKEN_FILE), value)?;
        Ok(Self(value.to_string()))
    }

    /// Builds a token from an explicit value. Used by tests and by future
    /// transports that receive the token outside the data folder.
    pub fn from_value(value: &str) -> Self {
        Self(value.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Constant-time comparison; an empty or differently sized value is never
    /// accepted.
    pub fn verify(&self, candidate: &str) -> bool {
        let expected = self.0.as_bytes();
        let actual = candidate.as_bytes();
        if expected.is_empty() || expected.len() != actual.len() {
            return false;
        }
        let mut diff = 0u8;
        for (left, right) in expected.iter().zip(actual) {
            diff |= left ^ right;
        }
        diff == 0
    }
}

/// Random 64-character hex token material. Callers keep the raw value private.
pub(crate) fn generate() -> String {
    let mut bytes = [0u8; TOKEN_BYTES];
    OsRng.fill_bytes(&mut bytes);
    let mut token = String::with_capacity(TOKEN_BYTES * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut token, "{byte:02x}");
    }
    token
}

pub(crate) fn valid_token(value: &str) -> bool {
    value.len() == TOKEN_BYTES * 2 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// SHA-256 of a token, stored as lowercase hex. Only this hash leaves the
/// owner of the raw token.
pub fn hash_token(value: &str) -> String {
    crate::minecraft::sha256_hex(value.as_bytes())
}

/// Constant-time check of a raw token against its stored SHA-256 hex hash.
pub fn hash_matches(stored_hash: &str, candidate: &str) -> bool {
    let actual = hash_token(candidate);
    let expected = stored_hash.trim().to_ascii_lowercase();
    let left = expected.as_bytes();
    let right = actual.as_bytes();
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right) {
        diff |= a ^ b;
    }
    diff == 0
}

fn save(path: &Path, value: &str) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "the node token path has no parent folder".to_string())?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    let tmp = path.with_extension("tmp");
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&tmp)
        .map_err(|error| format!("could not write {}: {error}", tmp.display()))?;
    file.write_all(value.as_bytes())
        .and_then(|()| file.write_all(b"\n"))
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("could not write {}: {error}", tmp.display()))?;
    drop(file);
    set_private_file(&tmp);
    fs::rename(&tmp, path).map_err(|error| format!("could not replace {}: {error}", path.display()))
}

#[cfg(unix)]
fn set_private_file(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_private_file(_path: &Path) {}
