//! Panel core data store.
//!
//! All panel records (settings, servers, shares, users, nodes, join tokens,
//! sessions, backup metadata and the audit log) live in one versioned JSON
//! document at `config.json`. Features mutate a section through the helpers in
//! this module; no feature keeps its own side file.
//!
//! Writes go to `config.json.tmp`, are flushed to disk, and then replace the
//! old file in one rename. A failed or partial write therefore leaves the last
//! good document untouched. Older installs are imported once from `config.json`
//! and the legacy side files, and the import is written with the same atomic
//! swap before any legacy file is removed.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::audit::AuditEntry;
use crate::backup::BackupInfo;
use crate::model::AppConfig;
use crate::node::enroll::JoinTokenRecord;
use crate::node::nodes::NodeRecord;
use crate::users::{self, Role, ServerAccess, UserAccount, UserStore};

/// Current version of the panel document. An unversioned `config.json` is
/// schema version 0 and is migrated by [`load_from`].
pub const SCHEMA_VERSION: u32 = 3;
pub const PANEL_FILE: &str = "config.json";
pub const PANEL_TEMP_FILE: &str = "config.json.tmp";

/// Legacy files imported by the one-time migration. They are removed after the
/// versioned document has been written successfully. `audit.jsonl` is not
/// listed here: it stays as the full-history log next to the panel document.
pub const LEGACY_FILES: [&str; 5] = [
    "users.json",
    "session.json",
    "cli_session.json",
    "nodes.json",
    "join_tokens.json",
];

/// One server-side session for the web panel. The cookie carries the raw token;
/// only its SHA-256 hash is stored here. Desktop and CLI sessions live in their
/// own fields and never share a web session.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WebSession {
    pub token_hash: String,
    pub csrf_token: String,
    pub user_id: String,
    pub created_at: i64,
    pub expires_at: i64,
    /// Stable public id shown in the signed-in sessions list.
    #[serde(default)]
    pub id: String,
    /// Client address or proxy-forwarded address when the session signed in.
    #[serde(default)]
    pub ip: String,
    /// Short browser description, kept only for the sessions list.
    #[serde(default)]
    pub user_agent: String,
    /// Last request time, refreshed at most once a minute.
    #[serde(default)]
    pub last_seen_at: i64,
    /// How the session signed in, for example Password or Desktop app.
    #[serde(default)]
    pub via: String,
}

impl WebSession {
    /// Stable id safe to show in the signed-in sessions list. Older sessions
    /// without an id fall back to a short prefix of their token hash.
    pub fn public_id(&self) -> String {
        if !self.id.trim().is_empty() {
            self.id.clone()
        } else {
            self.token_hash.chars().take(16).collect()
        }
    }
}

/// A TOTP secret that an account has generated but not yet confirmed with a
/// valid code. It is kept apart from the active secret so a half-finished
/// setup can never lock someone out of sign-in.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct PendingTotp {
    pub user_id: String,
    pub secret: String,
    pub created_at: i64,
}

/// A panel-wide gate token for access from another device or a tunnel. Only
/// the SHA-256 hash is stored; the raw token is shown once when it is created.
/// Loopback requests do not need a gate token.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AccessToken {
    pub id: String,
    pub label: String,
    pub token_hash: String,
    pub created_by: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    pub expires_at: Option<i64>,
}

/// A long-lived API key for read-only web panel access. Only the SHA-256 hash
/// is stored; the raw key is shown once when it is created.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ApiKey {
    pub id: String,
    pub user_id: String,
    pub label: String,
    pub token_hash: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    /// Optional Unix-second expiry. `None` means the key does not expire.
    #[serde(default)]
    pub expires_at: Option<i64>,
}

/// A short-lived, single-use sign-in token issued by the desktop app. Only the
/// SHA-256 hash is stored here; the raw token is handed to the browser once.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AutoLoginToken {
    pub token_hash: String,
    pub user_id: String,
    pub created_at: i64,
    pub expires_at: i64,
}

/// Saved progress of the automatic restart after a crash for one server.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AutoRestartState {
    pub crash_notified: bool,
    pub restart_at: Option<i64>,
    pub attempted: bool,
}

/// The one central panel document.
///
/// `config` is flattened into the top level so existing settings fields and
/// `AppConfig` readers keep working while the other panel sections sit beside
/// them, gated by `schema_version`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelData {
    /// Version of this document. The migrated legacy layout has no version
    /// field and is treated as version 0.
    pub schema_version: u32,
    /// Settings, server entries (local and remote in one list) and shares.
    #[serde(flatten)]
    pub config: AppConfig,
    pub users: Vec<UserAccount>,
    pub nodes: Vec<NodeRecord>,
    pub join_tokens: Vec<JoinTokenRecord>,
    pub backups: BTreeMap<String, Vec<BackupInfo>>,
    /// Desktop session user id.
    pub session: Option<String>,
    /// Command-line session user id, kept separate from the desktop session.
    pub cli_session: Option<String>,
    /// Web panel sessions, separate from both desktop and CLI sessions.
    pub web_sessions: Vec<WebSession>,
    /// One-time auto-login tokens handed to the local browser by the desktop app.
    pub auto_login_tokens: Vec<AutoLoginToken>,
    /// Read-only API keys for the web panel, stored as SHA-256 hashes.
    pub api_keys: Vec<ApiKey>,
    /// Gate tokens for access from outside this computer.
    pub access_tokens: Vec<AccessToken>,
    /// Unconfirmed two-factor setup secrets, one per account at most.
    pub totp_pending: Vec<PendingTotp>,
    pub audit: Vec<AuditEntry>,
    /// Crash restart progress per server id, so the panel tries once per crash.
    pub auto_restarts: BTreeMap<String, AutoRestartState>,
}

impl Default for PanelData {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            config: AppConfig::default(),
            users: Vec::new(),
            nodes: Vec::new(),
            join_tokens: Vec::new(),
            backups: BTreeMap::new(),
            session: None,
            cli_session: None,
            web_sessions: Vec::new(),
            auto_login_tokens: Vec::new(),
            api_keys: Vec::new(),
            access_tokens: Vec::new(),
            totp_pending: Vec::new(),
            audit: Vec::new(),
            auto_restarts: BTreeMap::new(),
        }
    }
}

/// What [`PanelData::normalize_ownership`] changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OwnershipChanges {
    pub assigned_servers: usize,
    pub pruned_shares: usize,
    pub cleared_sessions: usize,
}

impl PanelData {
    pub fn path_in(dir: &Path) -> PathBuf {
        dir.join(PANEL_FILE)
    }

    pub fn temp_path_in(dir: &Path) -> PathBuf {
        dir.join(PANEL_TEMP_FILE)
    }

    pub fn user_store(&self) -> UserStore {
        UserStore {
            users: self.users.clone(),
        }
    }

    pub fn set_user_store(&mut self, store: UserStore) {
        self.users = store.users;
    }

    pub fn node_registry(&self) -> crate::node::NodeRegistry {
        crate::node::NodeRegistry {
            nodes: self.nodes.clone(),
        }
    }

    pub fn set_node_registry(&mut self, registry: crate::node::NodeRegistry) {
        self.nodes = registry.nodes;
    }

    pub fn join_tokens(&self) -> crate::node::JoinTokens {
        crate::node::JoinTokens {
            tokens: self.join_tokens.clone(),
        }
    }

    pub fn set_join_tokens(&mut self, tokens: crate::node::JoinTokens) {
        self.join_tokens = tokens.tokens;
    }

    /// Effective access for one account on one server. Local and remote
    /// servers use the exact same owner and share rules.
    pub fn server_access(&self, user_id: &str, server_id: &str) -> ServerAccess {
        let Some(user) = self.users.iter().find(|user| user.id == user_id) else {
            return ServerAccess::None;
        };
        let Some(server) = self.config.find(server_id) else {
            return ServerAccess::None;
        };
        users::server_access(
            user,
            &server.id,
            &server.owner,
            &self.config.shares,
            &self.config.members,
        )
    }

    /// Applies the ownership rules shared by local and remote servers:
    /// every server owned by an account belongs to that account, servers with
    /// no valid owner fall back to the first Owner-role account, shares must
    /// point at an existing server and account, and sessions must point at an
    /// existing account. With no accounts the records are left untouched so
    /// the first local owner bootstrap can assign them.
    pub fn normalize_ownership(&mut self) -> OwnershipChanges {
        let mut changes = OwnershipChanges::default();
        let Some(owner_id) = self
            .users
            .iter()
            .find(|user| user.role == Role::Owner)
            .or_else(|| self.users.first())
            .map(|user| user.id.clone())
        else {
            return changes;
        };
        for server in &mut self.config.servers {
            let known = !server.owner.trim().is_empty()
                && self.users.iter().any(|user| user.id == server.owner);
            if !known {
                server.owner = owner_id.clone();
                changes.assigned_servers += 1;
            }
        }
        let server_ids: Vec<String> = self
            .config
            .servers
            .iter()
            .map(|server| server.id.clone())
            .collect();
        let user_ids: Vec<String> = self.users.iter().map(|user| user.id.clone()).collect();
        let before = self.config.shares.len();
        let mut seen: Vec<(String, String)> = Vec::new();
        self.config.shares.retain(|share| {
            let valid = server_ids.iter().any(|id| id == &share.server_id)
                && user_ids.iter().any(|id| id == &share.user_id);
            if !valid {
                return false;
            }
            let key = (share.server_id.clone(), share.user_id.clone());
            if seen.contains(&key) {
                return false;
            }
            seen.push(key);
            true
        });
        changes.pruned_shares = before.saturating_sub(self.config.shares.len());
        let before_members = self.config.members.len();
        let mut seen_members: Vec<(String, String)> = Vec::new();
        self.config.members.retain(|member| {
            let valid = server_ids.iter().any(|id| id == &member.server_id)
                && user_ids.iter().any(|id| id == &member.user_id);
            if !valid {
                return false;
            }
            let key = (member.server_id.clone(), member.user_id.clone());
            if seen_members.contains(&key) {
                return false;
            }
            seen_members.push(key);
            true
        });
        self.config.invites.retain(|invite| {
            server_ids.iter().any(|id| id == &invite.server_id)
                && user_ids.iter().any(|id| id == &invite.user_id)
        });
        changes.pruned_shares += before_members.saturating_sub(self.config.members.len());
        if self
            .session
            .as_ref()
            .is_some_and(|id| !user_ids.iter().any(|known| known == id))
        {
            self.session = None;
            changes.cleared_sessions += 1;
        }
        if self
            .cli_session
            .as_ref()
            .is_some_and(|id| !user_ids.iter().any(|known| known == id))
        {
            self.cli_session = None;
            changes.cleared_sessions += 1;
        }
        let before_web = self.web_sessions.len();
        self.web_sessions
            .retain(|session| user_ids.iter().any(|id| id == &session.user_id));
        if self.web_sessions.len() != before_web {
            changes.cleared_sessions += 1;
        }
        self.auto_login_tokens
            .retain(|token| user_ids.iter().any(|id| id == &token.user_id));
        self.api_keys
            .retain(|key| user_ids.iter().any(|id| id == &key.user_id));
        self.totp_pending
            .retain(|pending| user_ids.iter().any(|id| id == &pending.user_id));
        self.backups
            .retain(|server_id, _| server_ids.iter().any(|id| id == server_id));
        changes
    }
}

/// Loads the panel document, migrating an unversioned legacy install once.
pub fn load_from(dir: &Path) -> Result<PanelData, String> {
    let path = PanelData::path_in(dir);
    match fs::read_to_string(&path) {
        Ok(text) => load_text(dir, &path, &text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if legacy_files_present(dir) {
                migrate_legacy(dir, None)
            } else {
                Ok(PanelData::default())
            }
        }
        Err(error) => Err(format!("could not read {}: {error}", path.display())),
    }
}

fn load_text(dir: &Path, path: &Path, text: &str) -> Result<PanelData, String> {
    let value: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(error) => {
            if text.contains("\"schema_version\"") {
                return Err(format!("could not read {}: {error}", path.display()));
            }
            // Preserve the old behaviour for an unreadable legacy config:
            // keep the broken file and start from the side files/defaults.
            let _ = fs::rename(path, path.with_extension("json.broken"));
            return migrate_legacy(dir, None);
        }
    };
    if value.get("schema_version").is_some() {
        let mut data: PanelData = serde_json::from_str(text)
            .map_err(|error| format!("could not read {}: {error}", path.display()))?;
        if data.schema_version > SCHEMA_VERSION {
            return Err(format!(
                "{} was written by a newer Crafthost (schema version {}, this build reads up to {})",
                path.display(),
                data.schema_version,
                SCHEMA_VERSION
            ));
        }
        if data.schema_version == 0 {
            return migrate_legacy(dir, Some(text.to_string()));
        }
        // Version 1 -> 2: node records gained heartbeat fields. Deserialization
        // fills the defaults; normalize the stored values once.
        if data.schema_version < 2 {
            for node in &mut data.nodes {
                node.normalize_heartbeat();
            }
            data.schema_version = 2;
        }
        // Version 2 -> 3: node records gained an optional token expiry time
        // (`token_expires_at`, 0 means no expiry).
        if data.schema_version < 3 {
            for node in &mut data.nodes {
                node.normalize_heartbeat();
            }
            data.schema_version = 3;
        }
        // Future document upgrades belong here, keyed by schema_version.
        data.schema_version = SCHEMA_VERSION;
        for entry in &mut data.audit {
            entry.sanitize();
        }
        return Ok(data);
    }
    migrate_legacy(dir, Some(text.to_string()))
}

fn legacy_files_present(dir: &Path) -> bool {
    LEGACY_FILES.iter().any(|name| dir.join(name).exists())
        || dir.join(crate::audit::FILE_NAME).exists()
}

/// Imports an existing install from the unversioned `config.json` and the old
/// side files, writes the first versioned document atomically, and only then
/// removes the side files. If any step before the swap fails, the legacy files
/// stay exactly as they were and the next start retries.
fn migrate_legacy(dir: &Path, config_text: Option<String>) -> Result<PanelData, String> {
    let mut data = PanelData {
        schema_version: SCHEMA_VERSION,
        ..Default::default()
    };

    if let Some(text) = config_text.as_deref() {
        match serde_json::from_str::<AppConfig>(text) {
            Ok(config) => {
                data.config = config;
                crate::model::migrate_legacy_backup_fields(text, &mut data.config);
            }
            Err(error) => {
                return Err(format!(
                    "could not read {}: {error}",
                    PanelData::path_in(dir).display()
                ));
            }
        }
    }
    data.users = read_legacy_users(dir)?;
    data.nodes = read_legacy_optional::<crate::node::NodeRegistry>(dir, "nodes.json")?
        .map(|registry| registry.nodes)
        .unwrap_or_default();
    data.join_tokens = read_legacy_optional::<crate::node::JoinTokens>(dir, "join_tokens.json")?
        .map(|tokens| tokens.tokens)
        .unwrap_or_default();
    data.session = read_legacy_session(dir, "session.json");
    data.cli_session = read_legacy_session(dir, "cli_session.json");
    data.audit = read_legacy_audit(dir);
    data.backups = read_legacy_backups(dir, &data.config);
    data.normalize_ownership();

    save_to(dir, &data)?;
    for name in LEGACY_FILES {
        let path = dir.join(name);
        if path.exists() {
            let _ = fs::remove_file(path);
        }
    }
    Ok(data)
}

fn read_legacy_users(dir: &Path) -> Result<Vec<UserAccount>, String> {
    let path = dir.join("users.json");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("could not read {}: {error}", path.display())),
    };
    let store: UserStore = serde_json::from_str(&text)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    Ok(store.users)
}

fn read_legacy_optional<T: serde::de::DeserializeOwned>(
    dir: &Path,
    name: &str,
) -> Result<Option<T>, String> {
    let path = dir.join(name);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("could not read {}: {error}", path.display())),
    };
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|error| format!("could not read {}: {error}", path.display()))
}

fn read_legacy_session(dir: &Path, name: &str) -> Option<String> {
    let text = fs::read_to_string(dir.join(name)).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value
        .get("user_id")
        .and_then(|id| id.as_str())
        .map(|id| id.to_string())
}

fn read_legacy_audit(dir: &Path) -> Vec<AuditEntry> {
    let Ok(text) = fs::read_to_string(dir.join(crate::audit::FILE_NAME)) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| serde_json::from_str::<AuditEntry>(line).ok())
        .collect()
}

fn read_legacy_backups(dir: &Path, config: &AppConfig) -> BTreeMap<String, Vec<BackupInfo>> {
    let mut backups = BTreeMap::new();
    for server in &config.servers {
        let list = crate::backup::list(&server.dir);
        if !list.is_empty() {
            backups.insert(server.id.clone(), list);
        }
        if let Some(external) = external_backup_dir_in(dir, &server.id) {
            let mut extra = crate::backup::list_archives(&external);
            if !extra.is_empty() {
                let entry = backups.entry(server.id.clone()).or_default();
                for item in extra.drain(..) {
                    if !entry.iter().any(|known| known.path == item.path) {
                        entry.push(item);
                    }
                }
            }
        }
    }
    backups
}

fn external_backup_dir_in(dir: &Path, server_id: &str) -> Option<PathBuf> {
    if server_id.is_empty()
        || !server_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    {
        return None;
    }
    Some(dir.join("backups").join(server_id))
}

/// Temp file for one document save. Tests keep the fixed name so they can
/// block it with a directory; production uses a unique name per save.
fn save_temp_path(dir: &Path) -> PathBuf {
    #[cfg(test)]
    {
        PanelData::temp_path_in(dir)
    }
    #[cfg(not(test))]
    {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        dir.join(format!(
            "config.json.{}.{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }
}

/// Writes the complete panel document atomically. The previous file is only
/// replaced after the temporary file is fully written and flushed.
pub fn save_to(dir: &Path, data: &PanelData) -> Result<(), String> {
    // Serialise document saves inside one process so two threads never share a
    // temp file. Outside tests each save also gets its own temp name, so the
    // desktop app and a separate panel process cannot collide either.
    static SAVE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _save_guard = SAVE_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    fs::create_dir_all(dir)
        .map_err(|error| format!("could not create {}: {error}", dir.display()))?;
    let path = PanelData::path_in(dir);
    let tmp = save_temp_path(dir);
    let mut document = data.clone();
    document.schema_version = SCHEMA_VERSION;
    for entry in &mut document.audit {
        entry.sanitize();
    }
    let text = serde_json::to_string_pretty(&document)
        .map_err(|error| format!("could not serialize panel data: {error}"))?;
    let write = || -> Result<(), String> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)
            .map_err(|error| format!("could not write {}: {error}", tmp.display()))?;
        file.write_all(text.as_bytes())
            .map_err(|error| format!("could not write {}: {error}", tmp.display()))?;
        file.sync_all()
            .map_err(|error| format!("could not flush {}: {error}", tmp.display()))?;
        drop(file);
        set_private_file(&tmp);
        Ok(())
    };
    if let Err(error) = write() {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    if let Err(error) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("could not replace {}: {error}", path.display()));
    }
    crate::audit::write_log_in(dir, &document.audit)?;
    Ok(())
}

#[cfg(unix)]
fn set_private_file(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_private_file(_path: &Path) {}

/// Reads the document, changes it in one step, and writes it atomically. A
/// failed change leaves both the file and the returned error clean.
pub fn update<F>(dir: &Path, change: F) -> Result<PanelData, String>
where
    F: FnOnce(&mut PanelData) -> Result<(), String>,
{
    let mut data = load_from(dir)?;
    change(&mut data)?;
    save_to(dir, &data)?;
    Ok(data)
}

pub fn load_config_from(dir: &Path) -> Result<AppConfig, String> {
    Ok(load_from(dir)?.config)
}

pub fn save_config_to(dir: &Path, config: &AppConfig) -> Result<(), String> {
    let config = config.clone();
    update(dir, |data| {
        data.config = config;
        data.backups.retain(|id, _| data.config.find(id).is_some());
        Ok(())
    })
    .map(|_| ())
}

pub fn load_users_from(dir: &Path) -> Result<Option<UserStore>, String> {
    let data = load_from(dir)?;
    if data.users.is_empty() {
        Ok(None)
    } else {
        Ok(Some(data.user_store()))
    }
}

pub fn save_users_to(dir: &Path, store: &UserStore) -> Result<(), String> {
    let users = store.users.clone();
    update(dir, |data| {
        data.users = users;
        Ok(())
    })
    .map(|_| ())
}

pub fn load_nodes_from(dir: &Path) -> Result<crate::node::NodeRegistry, String> {
    Ok(load_from(dir)?.node_registry())
}

pub fn save_nodes_to(dir: &Path, registry: &crate::node::NodeRegistry) -> Result<(), String> {
    let nodes = registry.nodes.clone();
    update(dir, |data| {
        data.nodes = nodes;
        Ok(())
    })
    .map(|_| ())
}

pub fn load_join_tokens_from(dir: &Path) -> Result<crate::node::JoinTokens, String> {
    Ok(load_from(dir)?.join_tokens())
}

pub fn save_join_tokens_to(dir: &Path, tokens: &crate::node::JoinTokens) -> Result<(), String> {
    let join_tokens = tokens.tokens.clone();
    update(dir, |data| {
        data.join_tokens = join_tokens;
        Ok(())
    })
    .map(|_| ())
}

pub fn load_session_from(dir: &Path) -> Option<String> {
    load_from(dir).ok().and_then(|data| data.session)
}

pub fn save_session_to(dir: &Path, user_id: &str) -> Result<(), String> {
    let session = user_id.to_string();
    update(dir, |data| {
        data.session = Some(session);
        Ok(())
    })
    .map(|_| ())
}

pub fn clear_session_in(dir: &Path) {
    let _ = update(dir, |data| {
        data.session = None;
        Ok(())
    });
}

pub fn load_cli_session_from(dir: &Path) -> Option<String> {
    load_from(dir).ok().and_then(|data| data.cli_session)
}

pub fn save_cli_session_to(dir: &Path, user_id: &str) -> Result<(), String> {
    let session = user_id.to_string();
    update(dir, |data| {
        data.cli_session = Some(session);
        Ok(())
    })
    .map(|_| ())
}

pub fn clear_cli_session_in(dir: &Path) {
    let _ = update(dir, |data| {
        data.cli_session = None;
        Ok(())
    });
}

pub fn load_web_sessions_from(dir: &Path) -> Result<Vec<WebSession>, String> {
    Ok(load_from(dir)?.web_sessions)
}

pub fn save_web_sessions_to(dir: &Path, sessions: &[WebSession]) -> Result<(), String> {
    let sessions = sessions.to_vec();
    update(dir, |data| {
        data.web_sessions = sessions;
        Ok(())
    })
    .map(|_| ())
}

pub fn append_audit_in(dir: &Path, entry: &AuditEntry) -> Result<(), String> {
    let mut entry = entry.clone();
    entry.sanitize();
    update(dir, |data| {
        data.audit.push(entry);
        Ok(())
    })
    .map(|_| ())
}

pub fn read_audit_in(dir: &Path) -> Vec<AuditEntry> {
    load_from(dir)
        .map(|data| {
            // The central log is append-only in order; callers ask for oldest
            // first or reverse for the view.
            data.audit
        })
        .unwrap_or_default()
}

pub fn save_backups_in(dir: &Path, server_id: &str, backups: &[BackupInfo]) -> Result<(), String> {
    let mut data = load_from(dir)?;
    // Only refresh metadata for a server that the central store already knows.
    // A headless in-memory app (or a test) must not create a settings document
    // with no servers just because a backup tab was opened.
    if data.config.find(server_id).is_none() {
        return Ok(());
    }
    if backups.is_empty() {
        data.backups.remove(server_id);
    } else {
        data.backups.insert(server_id.to_string(), backups.to_vec());
    }
    save_to(dir, &data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ServerConfig;
    use crate::node::enroll::JoinTokenRecord;
    use crate::node::nodes::{NodeRecord, NodeStatus};
    use crate::node::NodeRegistry;
    use crate::users::{hash_password, Role, ServerShare, ShareLevel, UserAccount};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-panel-{name}-{}-{}",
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

    fn user(id: &str, name: &str, role: Role) -> UserAccount {
        UserAccount {
            id: id.to_string(),
            username: name.to_string(),
            role,
            password_hash: hash_password("password-123").unwrap(),
            created_at: 10,
            disabled: false,
            totp_secret: String::new(),
            must_change_password: false,
            recovery_code_hashes: Vec::new(),
        }
    }

    fn server(id: &str, owner: &str, node_id: &str, dir: &Path) -> ServerConfig {
        let mut server = ServerConfig::new(id, dir.to_path_buf());
        server.id = id.to_string();
        server.owner = owner.to_string();
        server.node_id = node_id.to_string();
        server
    }

    #[test]
    fn legacy_install_migrates_once_without_loss() {
        let dir = scratch("migrate");
        let owner = user("u-owner", "owner", Role::Owner);
        let alice = user("u-alice", "alice", Role::User);
        let local = server("local-1", "u-owner", "", &dir.join("servers/local"));
        let mut remote = server("remote-1", "u-owner", "node-1", &dir.join("servers/remote"));
        remote.name = "Remote server".to_string();
        let shares = vec![
            ServerShare {
                server_id: "local-1".to_string(),
                user_id: "u-alice".to_string(),
                access: ShareLevel::View,
            },
            ServerShare {
                server_id: "remote-1".to_string(),
                user_id: "u-alice".to_string(),
                access: ShareLevel::Control,
            },
        ];
        let mut config = AppConfig {
            servers: vec![local, remote],
            shares,
            idle_lock_minutes: 17,
            ..Default::default()
        };
        config.color_scheme = crate::theme::ColorScheme::Classic;
        let legacy_config = serde_json::to_string_pretty(&config).unwrap();
        fs::write(dir.join("config.json"), &legacy_config).unwrap();
        fs::write(
            dir.join("users.json"),
            serde_json::to_string_pretty(&UserStore {
                users: vec![owner.clone(), alice.clone()],
            })
            .unwrap(),
        )
        .unwrap();
        let mut registry = NodeRegistry::default();
        registry
            .add(NodeRecord {
                id: "node-1".to_string(),
                name: "Build machine".to_string(),
                address: "https://node.example.test:38412".to_string(),
                certificate_fingerprint: "ab".repeat(32),
                agent_version: "0.3.7".to_string(),
                protocol_version: 1,
                last_seen: 1000,
                status: NodeStatus::Online,
                token_hash: "cd".repeat(32),
                ..Default::default()
            })
            .unwrap();
        fs::write(
            dir.join("nodes.json"),
            serde_json::to_string_pretty(&registry).unwrap(),
        )
        .unwrap();
        let mut tokens = crate::node::JoinTokens::default();
        tokens.tokens.push(JoinTokenRecord {
            id: "jt-1".to_string(),
            token_hash: "ef".repeat(32),
            created_at: 100,
            expires_at: 200,
            used_at: None,
        });
        fs::write(
            dir.join("join_tokens.json"),
            serde_json::to_string_pretty(&tokens).unwrap(),
        )
        .unwrap();
        fs::write(dir.join("session.json"), r#"{"user_id":"u-owner"}"#).unwrap();
        fs::write(dir.join("cli_session.json"), r#"{"user_id":"u-alice"}"#).unwrap();
        let entry = AuditEntry::new("owner", "u-owner", "server_create", "Local", "created");
        fs::write(
            dir.join("audit.jsonl"),
            format!("{}\n", serde_json::to_string(&entry).unwrap()),
        )
        .unwrap();

        let loaded = load_from(&dir).expect("legacy install loads");
        assert_eq!(loaded.schema_version, SCHEMA_VERSION);
        assert_eq!(loaded.config.servers.len(), 2);
        assert_eq!(loaded.config.servers[0].node_id, "");
        assert_eq!(loaded.config.servers[1].node_id, "node-1");
        assert_eq!(loaded.config.shares.len(), 2);
        assert_eq!(loaded.config.idle_lock_minutes, 17);
        assert_eq!(
            loaded.config.color_scheme,
            crate::theme::ColorScheme::Classic
        );
        assert_eq!(loaded.users.len(), 2);
        assert_eq!(loaded.nodes.len(), 1);
        assert_eq!(loaded.join_tokens.len(), 1);
        assert_eq!(loaded.session.as_deref(), Some("u-owner"));
        assert_eq!(loaded.cli_session.as_deref(), Some("u-alice"));
        assert_eq!(loaded.audit.len(), 1);
        assert_eq!(loaded.audit[0].action, "server_create");
        assert!(
            dir.join("audit.jsonl").exists(),
            "the full audit log stays on disk"
        );

        // The central document has the version marker and every section, and
        // the old side files are gone.
        let central: Value =
            serde_json::from_str(&fs::read_to_string(PanelData::path_in(&dir)).unwrap()).unwrap();
        assert_eq!(
            central["schema_version"].as_u64(),
            Some(SCHEMA_VERSION as u64)
        );
        assert_eq!(central["servers"].as_array().unwrap().len(), 2);
        assert_eq!(central["users"].as_array().unwrap().len(), 2);
        assert_eq!(central["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(central["join_tokens"].as_array().unwrap().len(), 1);
        assert_eq!(central["audit"].as_array().unwrap().len(), 1);
        for name in LEGACY_FILES {
            assert!(!dir.join(name).exists(), "{name} should be migrated");
        }

        // Second load does not re-import anything, even if a legacy file
        // appears again later.
        fs::write(
            dir.join("users.json"),
            serde_json::to_string_pretty(&UserStore {
                users: vec![user("u-new", "new", Role::User)],
            })
            .unwrap(),
        )
        .unwrap();
        let again = load_from(&dir).unwrap();
        assert_eq!(again.users, loaded.users);
        assert_eq!(again.config.servers, loaded.config.servers);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn failed_migration_leaves_legacy_files_untouched() {
        let dir = scratch("migrate-fail");
        let legacy =
            r#"{"servers":[{"id":"s1","name":"Keep me","dir":"C:\\srv","jar":"server.jar"}]}"#;
        fs::write(dir.join("config.json"), legacy).unwrap();
        fs::write(
            dir.join("users.json"),
            serde_json::to_string_pretty(&UserStore {
                users: vec![user("u1", "owner", Role::Owner)],
            })
            .unwrap(),
        )
        .unwrap();
        // A directory at the temp path makes the atomic write fail before the
        // swap, like a full disk or a locked temp file.
        fs::create_dir(dir.join(PANEL_TEMP_FILE)).unwrap();
        let error = load_from(&dir).unwrap_err();
        assert!(error.contains("config.json.tmp"), "{error}");
        assert_eq!(fs::read_to_string(dir.join("config.json")).unwrap(), legacy);
        assert!(dir.join("users.json").is_file());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn failed_save_keeps_the_previous_document() {
        let dir = scratch("save-fail");
        let mut data = PanelData::default();
        data.config
            .servers
            .push(server("s1", "", "node-1", &dir.join("servers/s1")));
        save_to(&dir, &data).unwrap();
        let before = fs::read_to_string(PanelData::path_in(&dir)).unwrap();
        let mut changed = data.clone();
        changed.config.servers[0].name = "Changed".to_string();
        fs::create_dir(dir.join(PANEL_TEMP_FILE)).unwrap();
        assert!(save_to(&dir, &changed).is_err());
        assert_eq!(
            fs::read_to_string(PanelData::path_in(&dir)).unwrap(),
            before
        );
        let loaded = load_from(&dir).unwrap();
        assert_eq!(loaded.config.servers[0].name, data.config.servers[0].name);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn local_and_remote_servers_use_the_same_ownership_and_share_rules() {
        let dir = scratch("ownership");
        let owner = user("u-owner", "owner", Role::Owner);
        let alice = user("u-alice", "alice", Role::User);
        let bob = user("u-bob", "bob", Role::User);
        let local = server("local-1", "u-owner", "", &dir.join("servers/local"));
        let remote = server("remote-1", "u-owner", "node-1", &dir.join("servers/remote"));
        let mut data = PanelData {
            users: vec![owner, alice, bob],
            config: AppConfig {
                servers: vec![local, remote],
                shares: vec![
                    ServerShare {
                        server_id: "local-1".to_string(),
                        user_id: "u-alice".to_string(),
                        access: ShareLevel::View,
                    },
                    ServerShare {
                        server_id: "remote-1".to_string(),
                        user_id: "u-alice".to_string(),
                        access: ShareLevel::View,
                    },
                    ServerShare {
                        server_id: "local-1".to_string(),
                        user_id: "u-bob".to_string(),
                        access: ShareLevel::Control,
                    },
                    ServerShare {
                        server_id: "remote-1".to_string(),
                        user_id: "u-bob".to_string(),
                        access: ShareLevel::Control,
                    },
                ],
                ..Default::default()
            },
            ..Default::default()
        };
        save_to(&dir, &data).unwrap();
        let loaded = load_from(&dir).unwrap();
        for server_id in ["local-1", "remote-1"] {
            assert_eq!(
                loaded.server_access("u-owner", server_id),
                ServerAccess::Owner
            );
            assert_eq!(
                loaded.server_access("u-alice", server_id),
                ServerAccess::Viewer
            );
            assert_eq!(
                loaded.server_access("u-bob", server_id),
                ServerAccess::Admin
            );
            assert_eq!(
                loaded.server_access("u-unknown", server_id),
                ServerAccess::None
            );
        }
        assert_eq!(loaded.config.servers, data.config.servers);
        assert_eq!(loaded.config.shares, data.config.shares);

        // Ownership normalisation treats both node kinds the same and cleans
        // stale shares and sessions.
        data.config.servers[1].owner.clear();
        data.config.shares.push(ServerShare {
            server_id: "missing".to_string(),
            user_id: "u-alice".to_string(),
            access: ShareLevel::View,
        });
        data.session = Some("missing-user".to_string());
        let changes = data.normalize_ownership();
        assert_eq!(changes.assigned_servers, 1);
        assert_eq!(changes.pruned_shares, 1);
        assert_eq!(changes.cleared_sessions, 1);
        assert_eq!(
            data.config
                .servers
                .iter()
                .map(|s| s.owner.as_str())
                .collect::<Vec<_>>(),
            vec!["u-owner", "u-owner"]
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn section_updates_preserve_the_other_sections() {
        let dir = scratch("sections");
        let mut data = PanelData::default();
        data.users.push(user("u1", "owner", Role::Owner));
        data.config
            .servers
            .push(server("s1", "u1", "", &dir.join("servers/s1")));
        data.nodes.push(NodeRecord {
            id: "node-1".to_string(),
            name: "Node".to_string(),
            ..Default::default()
        });
        save_to(&dir, &data).unwrap();

        let mut config = data.config.clone();
        config.idle_lock_minutes = 99;
        save_config_to(&dir, &config).unwrap();
        let after_config = load_from(&dir).unwrap();
        assert_eq!(after_config.users, data.users);
        assert_eq!(after_config.nodes, data.nodes);

        let mut store = after_config.user_store();
        store.users.push(user("u2", "alice", Role::User));
        save_users_to(&dir, &store).unwrap();
        let after_users = load_from(&dir).unwrap();
        assert_eq!(after_users.config.idle_lock_minutes, 99);
        assert_eq!(after_users.users.len(), 2);
        assert_eq!(after_users.nodes, data.nodes);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn version_one_nodes_migrate_to_heartbeat_fields() {
        let dir = scratch("node-v1");
        let path = PanelData::path_in(&dir);
        fs::create_dir_all(&dir).unwrap();
        let v1 = serde_json::json!({
            "schema_version": 1,
            "nodes": [{
                "id": "node-1",
                "name": "Phone",
                "address": "https://phone.example.test:38412",
                "certificate_fingerprint": "ab".repeat(32),
                "agent_version": "0.4.2",
                "protocol_version": 1,
                "last_seen": 500,
                "status": "online",
                "token_hash": "cd".repeat(32)
            }]
        });
        fs::write(&path, serde_json::to_string_pretty(&v1).unwrap()).unwrap();
        let loaded = load_from(&dir).expect("version 1 store loads");
        assert_eq!(loaded.schema_version, SCHEMA_VERSION);
        assert_eq!(loaded.schema_version, 3);
        let node = &loaded.nodes[0];
        assert_eq!(node.name, "Phone");
        assert_eq!(node.server_count, 0);
        assert!(node.servers.is_empty());
        assert_eq!(node.cpu_percent, None);
        assert_eq!(node.memory_used_bytes, None);
        assert_eq!(node.memory_total_bytes, None);
        assert_eq!(node.last_seen, 500);

        let mut migrated = loaded.clone();
        migrated.nodes[0].apply_heartbeat(
            1_000,
            2,
            vec!["Survival".to_string(), "Creative".to_string()],
            Some(42.0),
            Some(700),
            Some(2_000),
            None,
            None,
        );
        save_to(&dir, &migrated).unwrap();
        let reloaded = load_from(&dir).unwrap();
        assert_eq!(reloaded.schema_version, 3);
        assert_eq!(reloaded.nodes[0], migrated.nodes[0]);
        assert_eq!(reloaded.nodes[0].server_count, 2);
        assert_eq!(reloaded.nodes[0].servers, vec!["Survival", "Creative"]);
        assert_eq!(reloaded.nodes[0].cpu_percent, Some(42.0));
        let _ = fs::remove_dir_all(dir);
    }
}
