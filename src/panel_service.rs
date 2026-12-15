//! Permission-checked panel operations shared by the web panel.
//!
//! The HTTP handlers in [`crate::panel_web`] never touch desktop state or the
//! desktop `App`. They authenticate a web session, then call these functions,
//! which reuse [`PanelData::server_access`], the [`Node`] trait and the central
//! panel document for audit and backup metadata.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use serde::Serialize;

use crate::audit::{self, AuditEntry};
use crate::backup::{ArchiveContext, BackupInfo, Reason};
use crate::files::{self, EntryKind};
use crate::minecraft::Properties;
use crate::model::ServerConfig;
use crate::node::{BackupCreateRequest, ConsoleLine, Node, NodeReply, NodeRequest, StartRequest};
use crate::panel::{self, PanelData};
use crate::runtime::{Status, StopOutcome};
use crate::users::{ServerAccess, UserAccount};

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
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ServerSummary {
    pub id: String,
    pub name: String,
    pub node_id: String,
    pub version: String,
    pub software: String,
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

    fn user(&self, data: &PanelData, user_id: &str) -> Result<UserAccount, PanelError> {
        data.users
            .iter()
            .find(|user| user.id == user_id)
            .cloned()
            .ok_or_else(|| PanelError::Forbidden("Sign in to continue.".to_string()))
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
            let (status, status_label, running, active, error) = match self.nodes.node_for(server) {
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
                    Some(error),
                ),
            };
            out.push(ServerSummary {
                id: server.id.clone(),
                name: server.name.clone(),
                node_id: server.node_id.clone(),
                version: server.version.clone(),
                software: server.software.clone(),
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
        let valid_name = !name.is_empty()
            && name.len() <= 255
            && !name.contains(['/', '\\', ':', '\0'])
            && name != "."
            && name != ".."
            && name.ends_with(".zip");
        if !valid_name {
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
