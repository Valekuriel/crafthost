//! Permission-checked panel operations shared by the web panel.
//!
//! The HTTP handlers in [`crate::panel_web`] never touch desktop state or the
//! desktop `App`. They authenticate a web session, then call these functions,
//! which reuse [`PanelData::server_access`], the [`Node`] trait and the central
//! panel document for audit and backup metadata.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use serde::Serialize;

use crate::audit::{self, AuditEntry};
use crate::backup::{ArchiveContext, BackupInfo, Reason, Retention};
use crate::files::{self, EntryKind};
use crate::loader::ServerFlavor;
use crate::minecraft::Properties;
use crate::model::ServerConfig;
use crate::node::{
    BackupCreateRequest, BackupPruneRequest, BackupRestoreRequest, ConsoleLine, FileUploadRequest,
    Node, NodeReply, NodeRequest, NodeStats, ProvisionRequest, StartRequest,
};
use crate::panel::{self, PanelData};
use crate::presets;
use crate::runtime::{Status, StopOutcome};
use crate::schedule;
use crate::users::{self, Role, ServerAccess, UserAccount};
use crate::wizard;

/// Failure from a panel operation, with the HTTP status the web layer uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelError {
    BadRequest(String),
    Forbidden(String),
    NotFound(String),
    Conflict(String),
    Unavailable(String),
    Internal(String),
}

impl PanelError {
    pub fn status(&self) -> u16 {
        match self {
            Self::BadRequest(_) => 400,
            Self::Forbidden(_) => 403,
            Self::NotFound(_) => 404,
            Self::Conflict(_) => 409,
            Self::Unavailable(_) => 503,
            Self::Internal(_) => 500,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::BadRequest(message)
            | Self::Forbidden(message)
            | Self::NotFound(message)
            | Self::Conflict(message)
            | Self::Unavailable(message)
            | Self::Internal(message) => message,
        }
    }
}

impl fmt::Display for PanelError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for PanelError {}

/// The one storage seam for panel operations. The web binary uses
/// [`FsPanelStore`], which reads and updates the same versioned `config.json`
/// document as the desktop app. Tests use [`MemoryPanelStore`].
pub trait PanelStore: Send + Sync {
    fn load(&self) -> Result<PanelData, String>;
    fn update(
        &self,
        change: &mut dyn FnMut(&mut PanelData) -> Result<(), String>,
    ) -> Result<PanelData, String>;
}

/// Panel document on disk, written through the panel core's atomic update.
pub struct FsPanelStore {
    dir: PathBuf,
    lock: Mutex<()>,
}

impl FsPanelStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            lock: Mutex::new(()),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

impl PanelStore for FsPanelStore {
    fn load(&self) -> Result<PanelData, String> {
        panel::load_from(&self.dir)
    }

    fn update(
        &self,
        change: &mut dyn FnMut(&mut PanelData) -> Result<(), String>,
    ) -> Result<PanelData, String> {
        let _guard = self.lock.lock().unwrap_or_else(|error| error.into_inner());
        panel::update(&self.dir, |data| change(data))
    }
}

/// In-memory panel store for headless handler tests. A failed change leaves the
/// previous document untouched, like the atomic file store.
pub struct MemoryPanelStore {
    data: Mutex<PanelData>,
}

impl MemoryPanelStore {
    pub fn new(data: PanelData) -> Self {
        Self {
            data: Mutex::new(data),
        }
    }

    pub fn snapshot(&self) -> PanelData {
        self.data
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

impl PanelStore for MemoryPanelStore {
    fn load(&self) -> Result<PanelData, String> {
        Ok(self.snapshot())
    }

    fn update(
        &self,
        change: &mut dyn FnMut(&mut PanelData) -> Result<(), String>,
    ) -> Result<PanelData, String> {
        let mut guard = self.data.lock().unwrap_or_else(|error| error.into_inner());
        let mut next = guard.clone();
        change(&mut next)?;
        *guard = next.clone();
        Ok(next)
    }
}

/// Resolves the node that runs a server. Local mode returns the same node for
/// every server; the web binary routes enrolled remote servers to a remote node.
pub trait ServerNodes: Send + Sync {
    fn node_for(&self, server: &ServerConfig) -> Result<Arc<dyn Node>, String>;
    /// Resolves one node id for node capacity and provisioning. The local node
    /// id and an empty id both address the local node.
    fn node_for_id(&self, node_id: &str) -> Result<Arc<dyn Node>, String>;
    fn local_node_id(&self) -> String;
}

/// Local-only node directory, used by tests and single-machine setups.
pub struct LocalNodes {
    node: Arc<dyn Node>,
}

impl LocalNodes {
    pub fn new(node: Arc<dyn Node>) -> Self {
        Self { node }
    }
}

impl ServerNodes for LocalNodes {
    fn node_for(&self, _server: &ServerConfig) -> Result<Arc<dyn Node>, String> {
        Ok(Arc::clone(&self.node))
    }

    fn node_for_id(&self, node_id: &str) -> Result<Arc<dyn Node>, String> {
        if node_id.trim().is_empty() || node_id.trim() == crate::node::LOCAL_NODE_ID {
            Ok(Arc::clone(&self.node))
        } else {
            Err(format!("The node {node_id} is not enrolled."))
        }
    }

    fn local_node_id(&self) -> String {
        crate::node::LOCAL_NODE_ID.to_string()
    }
}

/// One account row for the owner/admin accounts view and the signed-in user's
/// own account area. Last seen is derived from the shared audit history, so no
/// separate timestamp has to be migrated on existing accounts.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct AccountSummary {
    pub id: String,
    pub username: String,
    pub role: String,
    pub created_at: i64,
    pub last_seen_at: Option<i64>,
    pub enabled: bool,
    pub password_set: bool,
    pub two_factor: bool,
}

/// One read-only API key row. The hash and raw token never leave the server.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ApiKeySummary {
    pub id: String,
    pub label: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

/// Secret and `otpauth://` URI for a pending two-factor setup. Returned once.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct TotpSetup {
    pub secret: String,
    pub uri: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ServerSummary {
    pub id: String,
    pub name: String,
    pub node_id: String,
    pub version: String,
    pub software: String,
    pub folder: String,
    pub port: u16,
    pub memory_mb: u32,
    pub java_major: Option<u32>,
    pub players_online: Option<u32>,
    pub players_max: Option<u32>,
    pub status: String,
    pub status_label: String,
    pub running: bool,
    pub active: bool,
    pub access: String,
    pub can_control: bool,
    pub can_manage: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ActionView {
    pub ok: bool,
    pub message: String,
    pub status: String,
    pub status_label: String,
    pub running: bool,
    pub active: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ConsoleView {
    pub status: String,
    pub status_label: String,
    pub running: bool,
    pub active: bool,
    pub lines: Vec<ConsoleLine>,
    pub cursor: u64,
    pub reset: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct FileView {
    pub name: String,
    pub path: String,
    pub kind: String,
    pub is_dir: bool,
    pub size: u64,
    /// Unix seconds, when the node reports a modification time.
    pub modified: Option<u64>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct FileContent {
    pub path: String,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct BackupView {
    pub name: String,
    pub size: u64,
    pub created: String,
    pub reason: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct FileChunkView {
    pub path: String,
    pub offset: u64,
    pub total: u64,
    pub data: String,
    pub eof: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct FileUploadView {
    pub path: String,
    pub size: u64,
    pub done: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct RestoreView {
    pub worlds: Vec<String>,
    pub before: Option<String>,
    pub progress: Vec<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct PruneView {
    pub removed: usize,
    pub cleanup_error: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct NodeStatsView {
    pub cpu_percent: Option<f32>,
    pub memory_used_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    pub disk_free_bytes: Option<u64>,
}

impl From<NodeStats> for NodeStatsView {
    fn from(stats: NodeStats) -> Self {
        Self {
            cpu_percent: stats.cpu_percent,
            memory_used_bytes: stats.memory_used_bytes,
            memory_total_bytes: stats.memory_total_bytes,
            disk_free_bytes: stats.disk_free_bytes,
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct NodeView {
    pub id: String,
    pub name: String,
    pub local: bool,
    pub status: String,
    pub address: String,
    pub last_seen: i64,
    pub stats: NodeStatsView,
}

/// Input for creating a server on a chosen node through the web panel.
#[derive(Clone, Debug)]
pub struct ProvisionInput {
    pub node_id: String,
    pub name: String,
    pub software: String,
    pub version: String,
    pub port: u16,
    pub memory_mb: u32,
    pub folder: String,
    pub players: Option<u32>,
    pub motd: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ProvisionView {
    pub id: String,
    pub name: String,
    pub node_id: String,
    pub dir: String,
    pub software: String,
    pub version: String,
    pub port: u16,
    pub memory_mb: u32,
    pub progress: Vec<String>,
}

fn status_key(status: Status) -> &'static str {
    match status {
        Status::Stopped => "stopped",
        Status::StoppedUnexpectedly => "stopped_unexpectedly",
        Status::Starting => "starting",
        Status::Running => "running",
        Status::Stopping => "stopping",
    }
}

fn access_label(access: ServerAccess) -> &'static str {
    match access {
        ServerAccess::None => "none",
        ServerAccess::View => "view",
        ServerAccess::Control => "control",
        ServerAccess::Owner => "owner",
    }
}

fn path_display(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Validates a path from the web API before it reaches the node. The node's
/// own file functions also canonicalise and reject escapes; this second check
/// refuses parent components, absolute paths, drive prefixes and alternate
/// Windows separators before any node work starts.
pub fn safe_relative_path(value: &str) -> Result<PathBuf, PanelError> {
    if value.is_empty() {
        return Ok(PathBuf::new());
    }
    if value.len() > 4096 {
        return Err(PanelError::BadRequest("That path is too long.".to_string()));
    }
    if value.contains('\0') || value.contains('\\') {
        return Err(PanelError::BadRequest(
            "That path is outside the server folder.".to_string(),
        ));
    }
    if value.starts_with('/') || value.contains(':') {
        return Err(PanelError::BadRequest(
            "That path is outside the server folder.".to_string(),
        ));
    }
    let mut relative = PathBuf::new();
    for segment in value.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(PanelError::BadRequest(
                "That path is outside the server folder.".to_string(),
            ));
        }
        relative.push(segment);
    }
    Ok(relative)
}

fn map_file_error(error: String) -> PanelError {
    let lower = error.to_ascii_lowercase();
    if lower.contains("outside the server folder") {
        PanelError::BadRequest(error)
    } else if lower.contains("no such file")
        || lower.contains("not found")
        || lower.contains("could not open")
    {
        PanelError::NotFound(error)
    } else if lower.contains("changed on disk") {
        PanelError::Conflict(error)
    } else {
        PanelError::BadRequest(error)
    }
}

fn backup_view(info: &BackupInfo) -> BackupView {
    BackupView {
        name: info.name.clone(),
        size: info.size,
        created: info.created.clone(),
        reason: info.reason.label().to_string(),
        sha256: info.sha256.clone(),
    }
}

/// Service layer reused by the web panel. Every method takes the signed-in
/// account id, loads a fresh panel document and applies
/// [`PanelData::server_access`] before touching the node.
#[derive(Clone)]
pub struct PanelService {
    store: Arc<dyn PanelStore>,
    nodes: Arc<dyn ServerNodes>,
}

impl PanelService {
    pub fn new(store: Arc<dyn PanelStore>, nodes: Arc<dyn ServerNodes>) -> Self {
        Self { store, nodes }
    }

    pub fn store(&self) -> Arc<dyn PanelStore> {
        Arc::clone(&self.store)
    }

    fn account_summary(data: &PanelData, user: &UserAccount) -> AccountSummary {
        let last_seen_at = data
            .audit
            .iter()
            .filter(|entry| entry.actor_id == user.id)
            .map(|entry| entry.at)
            .max();
        AccountSummary {
            id: user.id.clone(),
            username: user.username.clone(),
            role: user.role.label().to_string(),
            created_at: user.created_at,
            last_seen_at,
            enabled: user.is_enabled(),
            password_set: user.has_password(),
            two_factor: user.has_totp(),
        }
    }

    /// Lists every local account. Only owners and admins may see the list.
    pub fn list_accounts(&self, actor_id: &str) -> Result<Vec<AccountSummary>, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let actor = self.user(&data, actor_id)?;
        if actor.role == Role::User {
            return Err(PanelError::Forbidden(
                "Only owners and admins can see all accounts.".to_string(),
            ));
        }
        Ok(data
            .users
            .iter()
            .map(|user| Self::account_summary(&data, user))
            .collect())
    }

    /// Returns the signed-in user's own account details.
    pub fn own_account(&self, actor_id: &str) -> Result<AccountSummary, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, actor_id)?;
        Ok(Self::account_summary(&data, &user))
    }

    /// Changes the signed-in user's display name and/or password. A password
    /// change requires the current password except for the auto-created local
    /// owner that has no password yet. Owner and admin roles are not changed
    /// here, so the last owner can never be removed or demoted by this path.
    pub fn update_own_account(
        &self,
        actor_id: &str,
        username: Option<&str>,
        current_password: Option<&str>,
        new_password: Option<&str>,
    ) -> Result<AccountSummary, PanelError> {
        if username.is_none() && new_password.is_none() {
            return Err(PanelError::BadRequest(
                "Nothing to change. Enter a new name or a new password.".to_string(),
            ));
        }
        let mut failure: Option<PanelError> = None;
        let updated = self.store.update(&mut |data| {
            let Some(user) = data.users.iter().find(|user| user.id == actor_id).cloned() else {
                failure = Some(PanelError::Forbidden("Sign in to continue.".to_string()));
                return Err("sign in to continue".to_string());
            };
            if let Some(password) = new_password {
                if let Err(error) = users::validate_password(password) {
                    failure = Some(PanelError::BadRequest(error));
                    return Err("invalid password".to_string());
                }
                let current = current_password.unwrap_or("");
                let accepted = if user.has_password() {
                    users::verify_password(&user.password_hash, current)
                } else {
                    current.is_empty()
                };
                if !accepted {
                    failure = Some(PanelError::BadRequest(
                        "The current password is not correct.".to_string(),
                    ));
                    return Err("wrong current password".to_string());
                }
            }
            let mut store = data.user_store();
            let mut entries = Vec::new();
            if let Some(name) = username {
                let renamed = match store.rename_user(actor_id, actor_id, name) {
                    Ok(name) => name,
                    Err(error) => {
                        failure = Some(PanelError::BadRequest(error));
                        return Err("invalid user name".to_string());
                    }
                };
                if renamed != user.username {
                    entries.push(AuditEntry::new(
                        user.username.clone(),
                        user.id.clone(),
                        audit::action::USER_RENAME,
                        renamed.clone(),
                        format!("{} -> {renamed}", user.username),
                    ));
                }
            }
            if let Some(password) = new_password {
                if let Err(error) = store.set_password(actor_id, password) {
                    failure = Some(PanelError::BadRequest(error));
                    return Err("invalid password".to_string());
                }
                let current_name = store
                    .find(actor_id)
                    .map(|account| account.username.clone())
                    .unwrap_or_else(|| user.username.clone());
                entries.push(AuditEntry::new(
                    current_name.clone(),
                    user.id.clone(),
                    audit::action::PASSWORD_SET,
                    current_name,
                    "Own password changed from the web panel",
                ));
            }
            data.users = store.users;
            data.audit.extend(entries);
            Ok(())
        });
        let data = match updated {
            Ok(data) => data,
            Err(error) => {
                return Err(failure.unwrap_or(PanelError::Internal(error)));
            }
        };
        let user = self.user(&data, actor_id)?;
        Ok(Self::account_summary(&data, &user))
    }

    fn user(&self, data: &PanelData, user_id: &str) -> Result<UserAccount, PanelError> {
        data.users
            .iter()
            .find(|user| user.id == user_id && user.is_enabled())
            .cloned()
            .ok_or_else(|| PanelError::Forbidden("Sign in to continue.".to_string()))
    }

    /// Disables or enables one account. Owners and admins follow the same rules
    /// as the desktop app. Disabling also ends the account's web sessions and
    /// removes pending desktop sign-in links.
    pub fn set_account_enabled(
        &self,
        actor_id: &str,
        target_id: &str,
        enabled: bool,
    ) -> Result<AccountSummary, PanelError> {
        let mut failure: Option<PanelError> = None;
        let updated = self.store.update(&mut |data| {
            let mut store = data.user_store();
            let actor = match store.find(actor_id) {
                Some(actor) if actor.is_enabled() => actor.clone(),
                _ => {
                    failure = Some(PanelError::Forbidden("Sign in to continue.".to_string()));
                    return Err("sign in to continue".to_string());
                }
            };
            let target = match store.find(target_id) {
                Some(target) => target.clone(),
                None => {
                    failure = Some(PanelError::NotFound(
                        "That account no longer exists.".to_string(),
                    ));
                    return Err("account not found".to_string());
                }
            };
            if !matches!(actor.role, Role::Owner | Role::Admin) {
                failure = Some(PanelError::Forbidden(
                    "Only owners and admins can change accounts.".to_string(),
                ));
                return Err("forbidden".to_string());
            }
            if let Err(error) = store.set_disabled(actor_id, target_id, !enabled) {
                failure = Some(PanelError::BadRequest(error));
                return Err("invalid account change".to_string());
            }
            data.users = store.users;
            if !enabled {
                data.web_sessions
                    .retain(|session| session.user_id != target_id);
                data.auto_login_tokens
                    .retain(|token| token.user_id != target_id);
                data.totp_pending
                    .retain(|pending| pending.user_id != target_id);
            }
            data.audit.push(AuditEntry::new(
                actor.username.clone(),
                actor.id.clone(),
                if enabled {
                    audit::action::USER_ENABLE
                } else {
                    audit::action::USER_DISABLE
                },
                target.username.clone(),
                if enabled {
                    "Account enabled from the web panel"
                } else {
                    "Account disabled from the web panel"
                },
            ));
            Ok(())
        });
        let data = match updated {
            Ok(data) => data,
            Err(error) => {
                return Err(failure.unwrap_or(PanelError::Internal(error)));
            }
        };
        let target = data
            .users
            .iter()
            .find(|user| user.id == target_id)
            .ok_or_else(|| PanelError::NotFound("That account no longer exists.".to_string()))?;
        Ok(Self::account_summary(&data, target))
    }

    fn verify_current_password(user: &UserAccount, password: &str) -> Result<(), PanelError> {
        let accepted = if user.has_password() {
            users::verify_password(&user.password_hash, password)
        } else {
            password.is_empty()
        };
        if accepted {
            Ok(())
        } else {
            Err(PanelError::BadRequest(
                "The current password is not correct.".to_string(),
            ))
        }
    }

    /// Creates a pending TOTP secret. The account is not protected until the
    /// user confirms it with a valid code via [`Self::confirm_totp`].
    pub fn begin_totp(
        &self,
        actor_id: &str,
        current_password: &str,
        now: i64,
    ) -> Result<TotpSetup, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, actor_id)?;
        if user.has_totp() {
            return Err(PanelError::Conflict(
                "Two-factor sign-in is already on. Turn it off before setting it up again."
                    .to_string(),
            ));
        }
        Self::verify_current_password(&user, current_password)?;
        let secret = crate::totp::generate_secret();
        let uri = crate::totp::otpauth_uri("Crafthost", &user.username, &secret);
        self.store
            .update(&mut |data| {
                if !data
                    .users
                    .iter()
                    .any(|user| user.id == actor_id && user.is_enabled())
                {
                    return Err("sign in to continue".to_string());
                }
                data.totp_pending
                    .retain(|pending| pending.user_id != actor_id);
                data.totp_pending.push(crate::panel::PendingTotp {
                    user_id: actor_id.to_string(),
                    secret: secret.clone(),
                    created_at: now,
                });
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        Ok(TotpSetup { secret, uri })
    }

    /// Confirms the pending secret with a six-digit code and turns 2FA on.
    pub fn confirm_totp(
        &self,
        actor_id: &str,
        code: &str,
        now: i64,
    ) -> Result<AccountSummary, PanelError> {
        let mut failure: Option<PanelError> = None;
        let updated = self.store.update(&mut |data| {
            let Some(user) = data
                .users
                .iter()
                .find(|user| user.id == actor_id && user.is_enabled())
                .cloned()
            else {
                failure = Some(PanelError::Forbidden("Sign in to continue.".to_string()));
                return Err("sign in to continue".to_string());
            };
            let Some(pending) = data
                .totp_pending
                .iter()
                .find(|pending| pending.user_id == actor_id)
                .cloned()
            else {
                failure = Some(PanelError::BadRequest(
                    "Start two-factor setup first.".to_string(),
                ));
                return Err("no pending setup".to_string());
            };
            if !crate::totp::verify(&pending.secret, code, now) {
                failure = Some(PanelError::BadRequest(
                    "That code is not valid. Check the clock on your phone and try again."
                        .to_string(),
                ));
                return Err("invalid code".to_string());
            }
            let mut store = data.user_store();
            if let Err(error) = store.set_totp_secret(actor_id, &pending.secret) {
                failure = Some(PanelError::BadRequest(error));
                return Err("invalid user".to_string());
            }
            data.users = store.users;
            data.totp_pending
                .retain(|pending| pending.user_id != actor_id);
            data.audit.push(AuditEntry::new(
                user.username.clone(),
                user.id.clone(),
                audit::action::TOTP_ENABLE,
                user.username.clone(),
                "Two-factor sign-in enabled from the web panel",
            ));
            Ok(())
        });
        let data = match updated {
            Ok(data) => data,
            Err(error) => {
                return Err(failure.unwrap_or(PanelError::Internal(error)));
            }
        };
        let user = self.user(&data, actor_id)?;
        Ok(Self::account_summary(&data, &user))
    }

    /// Turns 2FA off after checking the password and a current code.
    pub fn disable_totp(
        &self,
        actor_id: &str,
        current_password: &str,
        code: &str,
        now: i64,
    ) -> Result<AccountSummary, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, actor_id)?;
        if !user.has_totp() {
            return Err(PanelError::BadRequest(
                "Two-factor sign-in is not on.".to_string(),
            ));
        }
        Self::verify_current_password(&user, current_password)?;
        if !crate::totp::verify(&user.totp_secret, code, now) {
            return Err(PanelError::BadRequest(
                "That code is not valid. Check the clock on your phone and try again.".to_string(),
            ));
        }
        self.store
            .update(&mut |data| {
                let mut store = data.user_store();
                store.set_totp_secret(actor_id, "")?;
                data.users = store.users;
                data.totp_pending
                    .retain(|pending| pending.user_id != actor_id);
                data.audit.push(AuditEntry::new(
                    user.username.clone(),
                    user.id.clone(),
                    audit::action::TOTP_DISABLE,
                    user.username.clone(),
                    "Two-factor sign-in disabled from the web panel",
                ));
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, actor_id)?;
        Ok(Self::account_summary(&data, &user))
    }

    /// Lists the signed-in account's read-only API keys.
    pub fn list_api_keys(&self, actor_id: &str) -> Result<Vec<ApiKeySummary>, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, actor_id)?;
        Ok(data
            .api_keys
            .iter()
            .filter(|key| key.user_id == user.id)
            .map(|key| ApiKeySummary {
                id: key.id.clone(),
                label: key.label.clone(),
                created_at: key.created_at,
                last_used_at: key.last_used_at,
            })
            .collect())
    }

    /// Creates a read-only API key for the signed-in account. The raw key is
    /// returned once and never stored in plain text.
    pub fn create_api_key(
        &self,
        actor_id: &str,
        label: &str,
        now: i64,
    ) -> Result<(ApiKeySummary, String), PanelError> {
        let label = label.trim();
        if label.is_empty() {
            return Err(PanelError::BadRequest(
                "Give the key a short label so you can recognise it later.".to_string(),
            ));
        }
        if label.chars().count() > 60 {
            return Err(PanelError::BadRequest(
                "The key label can have at most 60 characters.".to_string(),
            ));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, actor_id)?;
        if data
            .api_keys
            .iter()
            .filter(|key| key.user_id == user.id)
            .count()
            >= 20
        {
            return Err(PanelError::Conflict(
                "This account already has 20 API keys. Revoke an old key first.".to_string(),
            ));
        }
        let raw = format!("ck_{}", crate::node::token::generate());
        let token_hash = crate::node::token::hash_token(&raw);
        let id = format!("key-{}", crate::node::token::generate());
        let key = crate::panel::ApiKey {
            id: id.clone(),
            user_id: user.id.clone(),
            label: label.to_string(),
            token_hash,
            created_at: now,
            last_used_at: None,
        };
        let summary = ApiKeySummary {
            id,
            label: key.label.clone(),
            created_at: now,
            last_used_at: None,
        };
        self.store
            .update(&mut |data| {
                if !data
                    .users
                    .iter()
                    .any(|user| user.id == actor_id && user.is_enabled())
                {
                    return Err("sign in to continue".to_string());
                }
                data.api_keys.push(key.clone());
                data.audit.push(AuditEntry::new(
                    user.username.clone(),
                    user.id.clone(),
                    audit::action::API_KEY_CREATE,
                    label.to_string(),
                    "Read-only API key created",
                ));
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        Ok((summary, raw))
    }

    /// Revokes one of the signed-in account's API keys.
    pub fn revoke_api_key(&self, actor_id: &str, key_id: &str) -> Result<(), PanelError> {
        let mut failure: Option<PanelError> = None;
        self.store
            .update(&mut |data| {
                let Some(user) = data
                    .users
                    .iter()
                    .find(|user| user.id == actor_id && user.is_enabled())
                    .cloned()
                else {
                    failure = Some(PanelError::Forbidden("Sign in to continue.".to_string()));
                    return Err("sign in to continue".to_string());
                };
                let Some(index) = data
                    .api_keys
                    .iter()
                    .position(|key| key.id == key_id && key.user_id == actor_id)
                else {
                    failure = Some(PanelError::NotFound(
                        "That API key no longer exists.".to_string(),
                    ));
                    return Err("key not found".to_string());
                };
                let removed = data.api_keys.remove(index);
                data.audit.push(AuditEntry::new(
                    user.username.clone(),
                    user.id.clone(),
                    audit::action::API_KEY_REVOKE,
                    removed.label,
                    "Read-only API key revoked",
                ));
                Ok(())
            })
            .map_err(|error| failure.unwrap_or(PanelError::Internal(error)))?;
        Ok(())
    }

    /// Returns the newest audit entries. Owners and admins only.
    pub fn list_audit(&self, actor_id: &str, limit: usize) -> Result<Vec<AuditEntry>, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let actor = self.user(&data, actor_id)?;
        if actor.role == Role::User {
            return Err(PanelError::Forbidden(
                "Only owners and admins can see the audit log.".to_string(),
            ));
        }
        let mut entries = data.audit;
        entries.reverse();
        entries.truncate(limit.min(5000));
        Ok(entries)
    }

    /// Records that an owner or admin exported the audit log.
    pub fn log_audit_export(
        &self,
        actor_id: &str,
        format: &str,
        count: usize,
    ) -> Result<(), PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let actor = self.user(&data, actor_id)?;
        self.store
            .update(&mut |data| {
                data.audit.push(AuditEntry::new(
                    actor.username.clone(),
                    actor.id.clone(),
                    audit::action::AUDIT_EXPORT,
                    format.to_string(),
                    format!("Exported {count} entries from the web panel"),
                ));
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        Ok(())
    }

    fn server_view(
        &self,
        data: &PanelData,
        user_id: &str,
        server_id: &str,
    ) -> Result<(ServerConfig, UserAccount, ServerAccess), PanelError> {
        let user = self.user(data, user_id)?;
        let server = data.config.find(server_id).cloned().ok_or_else(|| {
            PanelError::NotFound("That server is no longer in the list.".to_string())
        })?;
        let access = data.server_access(user_id, server_id);
        if !access.can_view() {
            return Err(PanelError::Forbidden(format!(
                "You do not have access to {}.",
                server.name
            )));
        }
        Ok((server, user, access))
    }

    fn require_control(server: &ServerConfig, access: ServerAccess) -> Result<(), PanelError> {
        if !access.can_control() {
            return Err(PanelError::Forbidden(format!(
                "Your access to {} is view only.",
                server.name
            )));
        }
        Ok(())
    }

    fn node_for(&self, server: &ServerConfig) -> Result<Arc<dyn Node>, PanelError> {
        self.nodes.node_for(server).map_err(PanelError::Unavailable)
    }

    fn record_audit(
        &self,
        user: &UserAccount,
        action: &str,
        target: &str,
        detail: &str,
    ) -> Result<(), PanelError> {
        let entry = AuditEntry::new(
            user.username.clone(),
            user.id.clone(),
            action,
            target,
            detail,
        );
        self.store
            .update(&mut |data| {
                data.audit.push(entry.clone());
                Ok(())
            })
            .map(|_| ())
            .map_err(PanelError::Internal)
    }

    fn read_properties(node: &dyn Node, server: &ServerConfig) -> Properties {
        match node.read_file(&server.dir, Path::new("server.properties")) {
            Ok(text) => Properties::from_text(&text),
            Err(_) => Properties::default(),
        }
    }

    fn resolve_java(
        node: &dyn Node,
        server: &ServerConfig,
    ) -> Result<(String, Option<u32>), String> {
        let runtime = node.server_java_runtime(server);
        let configured = server.java_path.trim();
        if !configured.is_empty() {
            let major = runtime
                .filter(|info| info.java.to_string_lossy().eq_ignore_ascii_case(configured))
                .map(|info| info.manifest.major);
            return Ok((configured.to_string(), major));
        }
        if let Some(info) = runtime {
            return Ok((
                info.java.to_string_lossy().into_owned(),
                Some(info.manifest.major),
            ));
        }
        let installs = node.scan_java(std::slice::from_ref(server));
        let install = installs
            .iter()
            .find(|java| java.major().map(|major| major >= 17).unwrap_or(true))
            .or_else(|| installs.first());
        if let Some(install) = install {
            return Ok((install.path.clone(), install.major()));
        }
        Err(format!(
            "No Java runtime is available on the node for {}. Set the Java path in the desktop app first.",
            server.name
        ))
    }

    fn refresh_backups(&self, server_id: &str, backups: &[BackupInfo]) {
        let backups = backups.to_vec();
        let _ = self.store.update(&mut |data| {
            if data.config.find(server_id).is_none() {
                return Ok(());
            }
            if backups.is_empty() {
                data.backups.remove(server_id);
            } else {
                data.backups.insert(server_id.to_string(), backups.clone());
            }
            Ok(())
        });
    }

    /// Lists every server the account may view. A node that cannot be reached
    /// leaves its servers in the list with an offline status and a reason.
    pub fn list_servers(&self, user_id: &str) -> Result<Vec<ServerSummary>, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        self.user(&data, user_id)?;
        let mut out = Vec::new();
        for server in &data.config.servers {
            let access = data.server_access(user_id, &server.id);
            if !access.can_view() {
                continue;
            }
            let node = self.nodes.node_for(server);
            let (status, status_label, running, active, error) = match &node {
                Ok(node) => {
                    let status = node.status(&server.id);
                    (
                        status_key(status).to_string(),
                        status.label().to_string(),
                        status == Status::Running,
                        status.is_active(),
                        None,
                    )
                }
                Err(error) => (
                    "offline".to_string(),
                    "Offline".to_string(),
                    false,
                    false,
                    Some(error.clone()),
                ),
            };
            let (port, memory_mb, java_major, players_online, players_max) = match &node {
                Ok(node) => {
                    let properties = Self::read_properties(node.as_ref(), server);
                    let players_max = Some(properties.get_u32("max-players", 20).max(1));
                    let players_online = if running {
                        match node.execute(NodeRequest::Players {
                            server_id: server.id.clone(),
                        }) {
                            Ok(NodeReply::Players {
                                players,
                                online_count,
                            }) => online_count.or(Some(players.len() as u32)),
                            _ => None,
                        }
                    } else {
                        Some(0)
                    };
                    let java_major = node
                        .server_java_runtime(server)
                        .map(|info| info.manifest.major);
                    (
                        properties.port(),
                        server.memory_max_mb,
                        java_major,
                        players_online,
                        players_max,
                    )
                }
                Err(_) => (25565, server.memory_max_mb, None, None, None),
            };
            out.push(ServerSummary {
                id: server.id.clone(),
                name: server.name.clone(),
                node_id: server.node_id.clone(),
                version: server.version.clone(),
                software: server.software.clone(),
                folder: path_display(&server.dir),
                port,
                memory_mb,
                java_major,
                players_online,
                players_max,
                status,
                status_label,
                running,
                active,
                access: access_label(access).to_string(),
                can_control: access.can_control(),
                can_manage: access.can_manage(),
                error,
            });
        }
        Ok(out)
    }

    /// Returns console lines after `after_seq` plus the current runtime state.
    pub fn console(
        &self,
        user_id: &str,
        server_id: &str,
        after_seq: u64,
    ) -> Result<ConsoleView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let node = self.node_for(&server)?;
        let reply = node
            .execute(NodeRequest::Console {
                server_id: server.id.clone(),
                after_seq,
            })
            .map_err(PanelError::Unavailable)?;
        let (lines, cursor, reset) = match reply {
            NodeReply::Console {
                lines,
                cursor,
                reset,
            } => (lines, cursor, reset),
            _ => {
                return Err(PanelError::Internal(
                    "The node returned an unexpected console reply.".to_string(),
                ))
            }
        };
        let status = node.status(&server.id);
        Ok(ConsoleView {
            status: status_key(status).to_string(),
            status_label: status.label().to_string(),
            running: status == Status::Running,
            active: status.is_active(),
            lines,
            cursor,
            reset,
        })
    }

    /// Starts one server on its node after checking control access and resolving
    /// a Java runtime and the launch port from `server.properties`.
    pub fn start_server(&self, user_id: &str, server_id: &str) -> Result<ActionView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        let current = node.status(&server.id);
        if current.is_active() {
            return Err(PanelError::Conflict(format!(
                "{} is already running.",
                server.name
            )));
        }
        let properties = Self::read_properties(node.as_ref(), &server);
        let (java, java_major) =
            Self::resolve_java(node.as_ref(), &server).map_err(PanelError::Conflict)?;
        let request = StartRequest {
            config: server.clone(),
            java,
            java_major,
            port: properties.port(),
        };
        node.start(request).map_err(PanelError::Unavailable)?;
        self.record_audit(
            &user,
            audit::action::SERVER_START,
            &server.name,
            "Start requested from the web panel",
        )?;
        let status = node.status(&server.id);
        Ok(ActionView {
            ok: true,
            message: format!("Start requested for {}.", server.name),
            status: status_key(status).to_string(),
            status_label: status.label().to_string(),
            running: status == Status::Running,
            active: status.is_active(),
        })
    }

    /// Requests a graceful stop for one server after checking control access.
    pub fn stop_server(&self, user_id: &str, server_id: &str) -> Result<ActionView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        match node.stop(&server.id) {
            StopOutcome::Sent => {
                self.record_audit(
                    &user,
                    audit::action::SERVER_STOP,
                    &server.name,
                    "Stop requested from the web panel",
                )?;
                let status = node.status(&server.id);
                Ok(ActionView {
                    ok: true,
                    message: format!("Stop requested for {}.", server.name),
                    status: status_key(status).to_string(),
                    status_label: status.label().to_string(),
                    running: status == Status::Running,
                    active: status.is_active(),
                })
            }
            StopOutcome::NotRunning => Err(PanelError::Conflict(format!(
                "{} is not running.",
                server.name
            ))),
            StopOutcome::Failed(error) => Err(PanelError::Unavailable(error)),
        }
    }

    /// Lists one folder inside the server folder.
    pub fn list_files(
        &self,
        user_id: &str,
        server_id: &str,
        relative: &str,
    ) -> Result<Vec<FileView>, PanelError> {
        let relative_path = safe_relative_path(relative)?;
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let node = self.node_for(&server)?;
        let entries = node
            .list_files(&server.dir, &relative_path)
            .map_err(map_file_error)?;
        Ok(entries
            .into_iter()
            .map(|entry| {
                let is_dir = entry.kind == EntryKind::Directory;
                let path = path_display(&entry.relative);
                let modified = entry
                    .modified
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map(|duration| duration.as_secs());
                FileView {
                    name: entry.name,
                    path,
                    kind: if is_dir { "directory" } else { "file" }.to_string(),
                    is_dir,
                    size: entry.size,
                    modified,
                }
            })
            .collect())
    }

    /// Reads one text file inside the server folder.
    pub fn read_file(
        &self,
        user_id: &str,
        server_id: &str,
        relative: &str,
    ) -> Result<FileContent, PanelError> {
        let relative_path = safe_relative_path(relative)?;
        if relative_path.as_os_str().is_empty() {
            return Err(PanelError::BadRequest("Choose a file.".to_string()));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let node = self.node_for(&server)?;
        let text = node
            .read_file(&server.dir, &relative_path)
            .map_err(map_file_error)?;
        Ok(FileContent {
            path: path_display(&relative_path),
            text,
        })
    }

    /// Saves an existing text file after checking control access and the
    /// editor size limit, then records the edit in the shared audit log.
    pub fn write_file(
        &self,
        user_id: &str,
        server_id: &str,
        relative: &str,
        expected: &str,
        text: &str,
    ) -> Result<FileContent, PanelError> {
        let relative_path = safe_relative_path(relative)?;
        if relative_path.as_os_str().is_empty() {
            return Err(PanelError::BadRequest("Choose a file.".to_string()));
        }
        if text.len() as u64 > files::MAX_EDIT_BYTES {
            return Err(PanelError::BadRequest(format!(
                "The file is larger than the {} MiB editor limit.",
                files::MAX_EDIT_BYTES / (1024 * 1024)
            )));
        }
        if expected.len() as u64 > files::MAX_EDIT_BYTES {
            return Err(PanelError::BadRequest(
                "The original file text is too large.".to_string(),
            ));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        node.write_file(&server.dir, &relative_path, expected, text)
            .map_err(map_file_error)?;
        let display = path_display(&relative_path);
        self.record_audit(
            &user,
            audit::action::FILE_EDIT,
            &server.name,
            &format!("Edited {display} from the web panel"),
        )?;
        Ok(FileContent {
            path: display,
            text: text.to_string(),
        })
    }

    /// Lists backups for one server and refreshes the central metadata cache.
    pub fn list_backups(
        &self,
        user_id: &str,
        server_id: &str,
    ) -> Result<Vec<BackupView>, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, _user, _access) = self.server_view(&data, user_id, server_id)?;
        let node = self.node_for(&server)?;
        let backups = node
            .list_backups(&server.dir)
            .map_err(PanelError::Unavailable)?;
        self.refresh_backups(&server.id, &backups);
        Ok(backups.iter().map(backup_view).collect())
    }

    /// Creates a manual backup of the server folder.
    pub fn create_backup(&self, user_id: &str, server_id: &str) -> Result<BackupView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        let properties = Self::read_properties(node.as_ref(), &server);
        let context = ArchiveContext {
            server_id: server.id.clone(),
            server_name: server.name.clone(),
            minecraft_version: server.version.clone(),
            loader: server.software.clone(),
        };
        let created = node
            .create_backup(BackupCreateRequest {
                server_dir: server.dir.clone(),
                context,
                level: properties.level_name(),
                world_only: false,
                reason: Reason::Manual,
            })
            .map_err(PanelError::BadRequest)?;
        let name = created
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "backup.zip".to_string());
        self.record_audit(
            &user,
            audit::action::BACKUP_CREATE,
            &server.name,
            &format!("Created {name} from the web panel"),
        )?;
        if let Ok(backups) = node.list_backups(&server.dir) {
            self.refresh_backups(&server.id, &backups);
        }
        Ok(BackupView {
            name,
            size: created.manifest.size,
            created: created.manifest.created,
            reason: created.manifest.reason.label().to_string(),
            sha256: created.manifest.sha256,
        })
    }

    /// Deletes one backup by its listed file name. Only a name that matches the
    /// node's own backup list is accepted; paths from the request are never used.
    pub fn delete_backup(
        &self,
        user_id: &str,
        server_id: &str,
        name: &str,
    ) -> Result<(), PanelError> {
        if !valid_backup_name(name) {
            return Err(PanelError::BadRequest(
                "That backup name is not valid.".to_string(),
            ));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        let backups = node
            .list_backups(&server.dir)
            .map_err(PanelError::Unavailable)?;
        let Some(backup) = backups.iter().find(|backup| backup.name == name) else {
            return Err(PanelError::NotFound(format!(
                "The backup {name} is no longer in the list."
            )));
        };
        node.delete_backup(&backup.path)
            .map_err(PanelError::Unavailable)?;
        self.record_audit(
            &user,
            audit::action::BACKUP_DELETE,
            &server.name,
            &format!("Deleted {name} from the web panel"),
        )?;
        if let Ok(remaining) = node.list_backups(&server.dir) {
            self.refresh_backups(&server.id, &remaining);
        }
        Ok(())
    }

    /// Downloads one bounded chunk of a server file through the node. The node
    /// enforces path containment and the transfer size limit.
    pub fn download_file(
        &self,
        user_id: &str,
        server_id: &str,
        relative: &str,
        offset: u64,
        max_bytes: u32,
    ) -> Result<FileChunkView, PanelError> {
        let relative_path = safe_relative_path(relative)?;
        if relative_path.as_os_str().is_empty() {
            return Err(PanelError::BadRequest("Choose a file.".to_string()));
        }
        let max_bytes = if max_bytes == 0 {
            files::TRANSFER_CHUNK_BYTES as u32
        } else {
            max_bytes.min(files::TRANSFER_CHUNK_BYTES as u32)
        };
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, _access) = self.server_view(&data, user_id, server_id)?;
        let node = self.node_for(&server)?;
        let chunk = node
            .download_file_chunk(&server.dir, &relative_path, offset, max_bytes)
            .map_err(map_file_error)?;
        let display = path_display(&relative_path);
        self.record_audit(
            &user,
            audit::action::FILE_DOWNLOAD,
            &server.name,
            &format!("Downloaded {display} from the web panel"),
        )?;
        Ok(FileChunkView {
            path: display,
            offset: chunk.offset,
            total: chunk.total,
            data: chunk.data,
            eof: chunk.eof,
        })
    }

    /// Uploads one chunk of a file through the node. The final chunk records
    /// the upload in the audit log.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_file(
        &self,
        user_id: &str,
        server_id: &str,
        relative: &str,
        upload_id: &str,
        offset: u64,
        total: u64,
        data: &str,
        last: bool,
    ) -> Result<FileUploadView, PanelError> {
        let relative_path = safe_relative_path(relative)?;
        if relative_path.as_os_str().is_empty() {
            return Err(PanelError::BadRequest("Choose a file name.".to_string()));
        }
        if upload_id.len() < 8
            || upload_id.len() > 64
            || !upload_id
                .chars()
                .all(|character| character.is_ascii_hexdigit())
        {
            return Err(PanelError::BadRequest(
                "The upload id is not valid.".to_string(),
            ));
        }
        if total > files::MAX_TRANSFER_BYTES {
            return Err(PanelError::BadRequest(format!(
                "That file is larger than the {} MiB transfer limit.",
                files::MAX_TRANSFER_BYTES / (1024 * 1024)
            )));
        }
        if offset > total {
            return Err(PanelError::BadRequest(
                "The upload offset is not valid.".to_string(),
            ));
        }
        let max_base64 = files::TRANSFER_CHUNK_BYTES.div_ceil(3) * 4 + 4;
        if data.len() > max_base64 {
            return Err(PanelError::BadRequest(format!(
                "The upload chunk is larger than the {} KiB limit.",
                files::TRANSFER_CHUNK_BYTES / 1024
            )));
        }
        let panel_data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&panel_data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        let size = node
            .upload_file_chunk(FileUploadRequest {
                root: server.dir.clone(),
                relative: relative_path.clone(),
                upload_id: upload_id.to_string(),
                offset,
                total,
                data: data.to_string(),
                last,
            })
            .map_err(map_file_error)?;
        let display = path_display(&relative_path);
        if last {
            self.record_audit(
                &user,
                audit::action::FILE_UPLOAD,
                &server.name,
                &format!("Uploaded {display} from the web panel"),
            )?;
        }
        Ok(FileUploadView {
            path: display,
            size,
            done: last,
        })
    }

    /// Restores one listed backup through the node. The node keeps a
    /// before-restore undo copy and reports progress; the server must be
    /// stopped first.
    pub fn restore_backup(
        &self,
        user_id: &str,
        server_id: &str,
        name: &str,
    ) -> Result<RestoreView, PanelError> {
        if !valid_backup_name(name) {
            return Err(PanelError::BadRequest(
                "That backup name is not valid.".to_string(),
            ));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        if node.status(&server.id).is_active() {
            return Err(PanelError::Conflict(format!(
                "Stop {} before restoring a backup.",
                server.name
            )));
        }
        let backups = node
            .list_backups(&server.dir)
            .map_err(PanelError::Unavailable)?;
        let Some(backup) = backups.iter().find(|backup| backup.name == name) else {
            return Err(PanelError::NotFound(format!(
                "The backup {name} is no longer in the list."
            )));
        };
        let properties = Self::read_properties(node.as_ref(), &server);
        let context = ArchiveContext {
            server_id: server.id.clone(),
            server_name: server.name.clone(),
            minecraft_version: server.version.clone(),
            loader: server.software.clone(),
        };
        let mut progress = Vec::new();
        let outcome = node
            .restore_backup_with_progress(
                BackupRestoreRequest {
                    server_dir: server.dir.clone(),
                    archive: backup.path.clone(),
                    context,
                    level: properties.level_name(),
                },
                &mut |fraction, message| {
                    progress.push(format!("{:.0}% {}", (fraction * 100.0).round(), message));
                },
            )
            .map_err(PanelError::BadRequest)?;
        self.record_audit(
            &user,
            audit::action::BACKUP_RESTORE,
            &server.name,
            &format!("Restored {name} from the web panel"),
        )?;
        if let Ok(remaining) = node.list_backups(&server.dir) {
            self.refresh_backups(&server.id, &remaining);
        }
        let before = outcome.before.and_then(|created| {
            created
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        });
        Ok(RestoreView {
            worlds: outcome.report.worlds,
            before,
            progress,
        })
    }

    /// Applies backup retention through the node. Only scheduled archives are
    /// removed; manual and before-restore archives are kept.
    pub fn prune_backups(
        &self,
        user_id: &str,
        server_id: &str,
        keep: u32,
        days: u32,
    ) -> Result<PruneView, PanelError> {
        if !(1..=1000).contains(&keep) {
            return Err(PanelError::BadRequest(
                "Keep between 1 and 1000 automatic backups.".to_string(),
            ));
        }
        if days > 3650 {
            return Err(PanelError::BadRequest(
                "The retention day window must be 3650 days or less.".to_string(),
            ));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (server, user, access) = self.server_view(&data, user_id, server_id)?;
        Self::require_control(&server, access)?;
        let node = self.node_for(&server)?;
        let outcome = node
            .prune_backups(BackupPruneRequest {
                server_dir: server.dir.clone(),
                retention: Retention { keep, days },
                now: schedule::unix_now(),
            })
            .map_err(PanelError::Unavailable)?;
        self.record_audit(
            &user,
            audit::action::BACKUP_RETENTION,
            &server.name,
            &format!(
                "Retention keep {keep}, days {days}: removed {} from the web panel",
                outcome.removed
            ),
        )?;
        if let Ok(remaining) = node.list_backups(&server.dir) {
            self.refresh_backups(&server.id, &remaining);
        }
        Ok(PruneView {
            removed: outcome.removed,
            cleanup_error: outcome.cleanup_error,
        })
    }

    /// Lists every node with live disk, memory and CPU capacity. Only owners
    /// and admins may see node capacity and pick a node.
    pub fn list_nodes(&self, user_id: &str) -> Result<Vec<NodeView>, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can view node capacity.".to_string(),
            ));
        }
        let local_id = self.nodes.local_node_id();
        let mut out = Vec::new();
        let (local_name, local_stats) = match self.nodes.node_for_id(&local_id) {
            Ok(node) => {
                let name = node.identity().name;
                (
                    if name.trim().is_empty() {
                        "Local node".to_string()
                    } else {
                        name
                    },
                    node.node_stats(),
                )
            }
            Err(_) => ("Local node".to_string(), NodeStats::default()),
        };
        out.push(NodeView {
            id: local_id.clone(),
            name: local_name,
            local: true,
            status: "online".to_string(),
            address: "127.0.0.1".to_string(),
            last_seen: schedule::unix_now(),
            stats: local_stats.into(),
        });
        for record in &data.nodes {
            let (status, stats) = if record.is_disabled() {
                ("disabled".to_string(), NodeStats::default())
            } else {
                match self.nodes.node_for_id(&record.id) {
                    Ok(node) => ("online".to_string(), node.node_stats()),
                    Err(_) => ("offline".to_string(), NodeStats::default()),
                }
            };
            out.push(NodeView {
                id: record.id.clone(),
                name: record.name.clone(),
                local: false,
                status,
                address: record.address.clone(),
                last_seen: record.last_seen,
                stats: stats.into(),
            });
        }
        self.record_audit(
            &user,
            audit::action::NODE_STATS,
            "Nodes",
            "Listed node capacity from the web panel",
        )?;
        Ok(out)
    }

    /// Creates a server on a chosen node. The node does the folder setup and
    /// jar download; the panel registers the server only after it succeeds.
    pub fn provision_server(
        &self,
        user_id: &str,
        input: ProvisionInput,
    ) -> Result<ProvisionView, PanelError> {
        let data = self.store.load().map_err(PanelError::Internal)?;
        let user = self.user(&data, user_id)?;
        if !users::can_manage_nodes(&user) {
            return Err(PanelError::Forbidden(
                "Only an owner or admin can create a server on a node.".to_string(),
            ));
        }
        let name = input.name.trim().to_string();
        if let Some(problem) = wizard::name_problem(&name) {
            return Err(PanelError::BadRequest(problem));
        }
        let version = input.version.trim().to_string();
        if version.is_empty() {
            return Err(PanelError::BadRequest(
                "Choose a Minecraft version.".to_string(),
            ));
        }
        if !(1024..=65535).contains(&input.port) {
            return Err(PanelError::BadRequest(
                "Use a port between 1024 and 65535.".to_string(),
            ));
        }
        if !(wizard::MIN_RAM_MB..=wizard::MAX_RAM_MB).contains(&input.memory_mb) {
            return Err(PanelError::BadRequest(format!(
                "Use between {} and {} MB of memory.",
                wizard::MIN_RAM_MB,
                wizard::MAX_RAM_MB
            )));
        }
        let software = ServerFlavor::from_software(&input.software).ok_or_else(|| {
            PanelError::BadRequest(format!("Unknown server software: {}.", input.software))
        })?;
        if !crate::node::provision::supported_software(software) {
            return Err(PanelError::BadRequest(format!(
                "{} is not supported for node provisioning yet. Choose Vanilla or Paper.",
                software.label()
            )));
        }
        let dir = PathBuf::from(input.folder.trim());
        if let Some(problem) = wizard::node_folder_problem(&dir) {
            return Err(PanelError::BadRequest(problem));
        }
        let local_id = self.nodes.local_node_id();
        let node_id = if input.node_id.trim().is_empty() {
            local_id.clone()
        } else {
            input.node_id.trim().to_string()
        };
        let node = self
            .nodes
            .node_for_id(&node_id)
            .map_err(PanelError::Unavailable)?;
        let server_id = crate::model::new_id();
        let players = input.players.unwrap_or(20).clamp(1, 200);
        let motd = input
            .motd
            .filter(|motd| !motd.trim().is_empty())
            .unwrap_or_else(|| presets::suggested_motd(&name));
        let request = ProvisionRequest {
            server_id: server_id.clone(),
            name: name.clone(),
            dir: dir.clone(),
            software,
            version: version.clone(),
            port: input.port,
            memory_mb: input.memory_mb,
            players,
            motd,
            accept_eula: true,
        };
        let mut progress = Vec::new();
        let result = node
            .provision(
                request,
                &AtomicBool::new(false),
                &mut |fraction, message| {
                    progress.push(format!("{:.0}% {}", (fraction * 100.0).round(), message));
                },
            )
            .map_err(PanelError::BadRequest)?;
        let is_local_node = node_id == local_id || node_id == crate::node::LOCAL_NODE_ID;
        let mut cfg = ServerConfig::new(&name, result.dir.clone());
        cfg.id = server_id.clone();
        cfg.owner = user.id.clone();
        cfg.node_id = if is_local_node {
            String::new()
        } else {
            node_id.clone()
        };
        cfg.version = result.version.clone();
        cfg.software = result.software.software().to_string();
        cfg.jar = result.jar.clone();
        cfg.memory_max_mb = result.memory_mb;
        cfg.memory_min_mb = (result.memory_mb / 2).max(512);
        let cfg_for_store = cfg.clone();
        self.store
            .update(&mut |data| {
                data.config.servers.push(cfg_for_store.clone());
                Ok(())
            })
            .map_err(PanelError::Internal)?;
        self.record_audit(
            &user,
            audit::action::SERVER_PROVISION,
            &name,
            &format!(
                "Created {} {} on node {}",
                result.software.label(),
                result.version,
                if cfg.node_id.is_empty() {
                    &local_id
                } else {
                    &node_id
                }
            ),
        )?;
        Ok(ProvisionView {
            id: server_id,
            name,
            node_id: if cfg.node_id.is_empty() {
                local_id
            } else {
                node_id
            },
            dir: result.dir.to_string_lossy().into_owned(),
            software: result.software.label().to_string(),
            version: result.version,
            port: result.port,
            memory_mb: result.memory_mb,
            progress,
        })
    }
}

fn valid_backup_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.contains(['/', '\\', ':', '\0'])
        && name != "."
        && name != ".."
        && name.ends_with(".zip")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_relative_path_accepts_normal_nested_names() {
        assert_eq!(safe_relative_path("").unwrap(), PathBuf::new());
        assert_eq!(
            safe_relative_path("plugins/config.yml").unwrap(),
            PathBuf::from("plugins").join("config.yml")
        );
        assert_eq!(
            safe_relative_path("world/region").unwrap(),
            PathBuf::from("world").join("region")
        );
    }

    #[test]
    fn safe_relative_path_rejects_traversal_and_absolute_paths() {
        for bad in [
            "..",
            "../secret.txt",
            "plugins/../../secret.txt",
            "a/./b",
            "/etc/passwd",
            "C:/Windows/win.ini",
            "C:\\Windows\\win.ini",
            "..\\secret.txt",
            "a//b",
            "a/",
            "null\0byte",
        ] {
            let error = safe_relative_path(bad).unwrap_err();
            assert_eq!(error.status(), 400, "{bad}");
        }
    }
}
