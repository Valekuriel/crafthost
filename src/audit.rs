//! Append-only audit log for actions that change a server, a user or access.
//!
//! The UI loads the newest 500 entries. The central panel document and the
//! append-only `audit.jsonl` file both keep the full history (unless an
//! administrator sets an explicit retention window). Legacy `audit.jsonl`
//! files are imported once; a broken legacy line is skipped.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const FILE_NAME: &str = "audit.jsonl";
/// The UI shows at most this many newest entries. The file keeps the full log.
pub const VIEW_LIMIT: usize = 500;

/// Time window selected in the audit filter bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TimeRange {
    #[default]
    All,
    LastHour,
    Last24Hours,
    Last7Days,
    Last30Days,
}

impl TimeRange {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::LastHour,
        Self::Last24Hours,
        Self::Last7Days,
        Self::Last30Days,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All time",
            Self::LastHour => "Last hour",
            Self::Last24Hours => "Last 24 hours",
            Self::Last7Days => "Last 7 days",
            Self::Last30Days => "Last 30 days",
        }
    }

    /// Window length in seconds, or `None` for all time.
    pub fn seconds(self) -> Option<i64> {
        match self {
            Self::All => None,
            Self::LastHour => Some(60 * 60),
            Self::Last24Hours => Some(24 * 60 * 60),
            Self::Last7Days => Some(7 * 24 * 60 * 60),
            Self::Last30Days => Some(30 * 24 * 60 * 60),
        }
    }
}

/// Applies the audit window filters. Empty `user` and `action` mean all; the
/// input order (newest first) is kept.
pub fn filter_entries(
    entries: &[AuditEntry],
    user: &str,
    action: &str,
    range: TimeRange,
    now: i64,
) -> Vec<AuditEntry> {
    let user = user.trim();
    let action = action.trim();
    let cutoff = range.seconds().map(|seconds| now.saturating_sub(seconds));
    entries
        .iter()
        .filter(|entry| user.is_empty() || entry.actor.eq_ignore_ascii_case(user))
        .filter(|entry| action.is_empty() || entry.action == action)
        .filter(|entry| cutoff.is_none_or(|cutoff| entry.at >= cutoff))
        .cloned()
        .collect()
}

pub mod action {
    pub const SERVER_START: &str = "server_start";
    pub const SERVER_STOP: &str = "server_stop";
    pub const SERVER_KILL: &str = "server_kill";
    pub const SERVER_RESTART: &str = "server_restart";
    pub const SERVER_CREATE: &str = "server_create";
    pub const SERVER_PROVISION: &str = "server_provision";
    pub const SERVER_DELETE: &str = "server_delete";
    pub const CONFIG_CHANGE: &str = "config_change";
    pub const FILE_EDIT: &str = "file_edit";
    pub const FILE_DELETE: &str = "file_delete";
    pub const FILE_RENAME: &str = "file_rename";
    pub const FILE_UPLOAD: &str = "file_upload";
    pub const FILE_DOWNLOAD: &str = "file_download";
    pub const FILE_MKDIR: &str = "file_mkdir";
    pub const FILE_EXTRACT: &str = "file_extract";
    pub const BACKUP_CREATE: &str = "backup_create";
    pub const BACKUP_RESTORE: &str = "backup_restore";
    pub const BACKUP_DELETE: &str = "backup_delete";
    pub const BACKUP_RETENTION: &str = "backup_retention";
    pub const BACKUP_DOWNLOAD: &str = "backup_download";
    pub const WORLD_DOWNLOAD: &str = "world_download";
    pub const ACCESS_TOKEN_CREATE: &str = "access_token_create";
    pub const ACCESS_TOKEN_REVOKE: &str = "access_token_revoke";
    pub const SESSION_REVOKE: &str = "session_revoke";
    pub const CONTENT_INSTALL: &str = "content_install";
    pub const TASK_RUN: &str = "task_run";
    pub const USER_CREATE: &str = "user_create";
    pub const USER_RENAME: &str = "user_rename";
    pub const USER_DELETE: &str = "user_delete";
    pub const ROLE_CHANGE: &str = "role_change";
    pub const PASSWORD_SET: &str = "password_set";
    pub const SHARE_CHANGE: &str = "share_change";
    pub const MEMBER_INVITE: &str = "member_invite";
    pub const MEMBER_ACCEPT: &str = "member_accept";
    pub const MEMBER_ROLE: &str = "member_role";
    pub const MEMBER_REMOVE: &str = "member_remove";
    pub const OWNER_TRANSFER: &str = "owner_transfer";
    pub const SIGN_IN: &str = "sign_in";
    pub const SIGN_OUT: &str = "sign_out";
    pub const SESSION_LOCK: &str = "session_lock";
    pub const SESSION_UNLOCK: &str = "session_unlock";
    pub const OWNER_BOOTSTRAP: &str = "owner_bootstrap";
    pub const NODE_ADD: &str = "node_add";
    pub const NODE_EDIT: &str = "node_edit";
    pub const NODE_ROTATE: &str = "node_rotate";
    pub const NODE_TEST: &str = "node_test";
    pub const NODE_DISABLE: &str = "node_disable";
    pub const NODE_ENABLE: &str = "node_enable";
    pub const NODE_REMOVE: &str = "node_remove";
    pub const NODE_JOIN_TOKEN: &str = "node_join_token";
    pub const NODE_STATS: &str = "node_stats";
    pub const NODE_OFFLINE: &str = "node_offline";
    pub const NODE_ONLINE: &str = "node_online";
    pub const USER_DISABLE: &str = "user_disable";
    pub const USER_ENABLE: &str = "user_enable";
    pub const API_KEY_CREATE: &str = "api_key_create";
    pub const API_KEY_REVOKE: &str = "api_key_revoke";
    pub const TOTP_ENABLE: &str = "totp_enable";
    pub const TOTP_DISABLE: &str = "totp_disable";
    pub const AUDIT_EXPORT: &str = "audit_export";
    pub const AUDIT_PRUNE: &str = "audit_prune";
}

/// A short English label for the audit table.
pub fn action_label(action: &str) -> &str {
    match action {
        action::SERVER_START => "Server start",
        action::SERVER_STOP => "Server stop",
        action::SERVER_KILL => "Server kill",
        action::SERVER_RESTART => "Server restart",
        action::SERVER_CREATE => "Server create",
        action::SERVER_PROVISION => "Server provision",
        action::SERVER_DELETE => "Server delete",
        action::CONFIG_CHANGE => "Config change",
        action::FILE_EDIT => "File edit",
        action::FILE_DELETE => "File delete",
        action::FILE_RENAME => "File rename",
        action::FILE_UPLOAD => "File upload",
        action::FILE_DOWNLOAD => "File download",
        action::FILE_MKDIR => "Folder create",
        action::FILE_EXTRACT => "ZIP extract",
        action::BACKUP_CREATE => "Backup create",
        action::BACKUP_RESTORE => "Backup restore",
        action::BACKUP_DELETE => "Backup delete",
        action::BACKUP_RETENTION => "Backup retention",
        action::BACKUP_DOWNLOAD => "Backup download",
        action::WORLD_DOWNLOAD => "World download",
        action::ACCESS_TOKEN_CREATE => "Access token created",
        action::ACCESS_TOKEN_REVOKE => "Access token revoked",
        action::SESSION_REVOKE => "Session revoked",
        action::CONTENT_INSTALL => "Content install",
        action::TASK_RUN => "Task run",
        action::USER_CREATE => "User create",
        action::USER_RENAME => "User rename",
        action::USER_DELETE => "User delete",
        action::ROLE_CHANGE => "Role change",
        action::PASSWORD_SET => "Password set",
        action::SHARE_CHANGE => "Share change",
        action::MEMBER_INVITE => "Member invite",
        action::MEMBER_ACCEPT => "Member joined",
        action::MEMBER_ROLE => "Member role",
        action::MEMBER_REMOVE => "Member remove",
        action::OWNER_TRANSFER => "Ownership transfer",
        action::SIGN_IN => "Sign in",
        action::SIGN_OUT => "Sign out",
        action::SESSION_LOCK => "Session locked",
        action::SESSION_UNLOCK => "Session unlocked",
        action::OWNER_BOOTSTRAP => "First owner",
        action::NODE_ADD => "Node add",
        action::NODE_EDIT => "Node edit",
        action::NODE_ROTATE => "Node token",
        action::NODE_TEST => "Node test",
        action::NODE_DISABLE => "Node disable",
        action::NODE_ENABLE => "Node enable",
        action::NODE_REMOVE => "Node remove",
        action::NODE_JOIN_TOKEN => "Node join token",
        action::NODE_STATS => "Node capacity",
        action::NODE_OFFLINE => "Node offline",
        action::NODE_ONLINE => "Node online",
        action::USER_DISABLE => "User disabled",
        action::USER_ENABLE => "User enabled",
        action::API_KEY_CREATE => "API key created",
        action::API_KEY_REVOKE => "API key revoked",
        action::TOTP_ENABLE => "Two-factor enabled",
        action::TOTP_DISABLE => "Two-factor disabled",
        action::AUDIT_EXPORT => "Audit export",
        action::AUDIT_PRUNE => "Audit retention",
        _ => action,
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct AuditEntry {
    /// Unix seconds when the action happened.
    pub at: i64,
    /// User name at the time of the action, kept even after the account is gone.
    pub actor: String,
    /// Stable account id, or `system` for automatic work.
    pub actor_id: String,
    /// One of the `action` constants.
    pub action: String,
    /// Server name or account name.
    pub target: String,
    /// Short detail: changed field, file path, role before and after.
    pub detail: String,
}

impl AuditEntry {
    pub fn new(
        actor: impl Into<String>,
        actor_id: impl Into<String>,
        action: impl Into<String>,
        target: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        let mut entry = Self {
            at: unix_now(),
            actor: actor.into(),
            actor_id: actor_id.into(),
            action: action.into(),
            target: target.into(),
            detail: detail.into(),
        };
        entry.sanitize();
        entry
    }

    /// Removes secrets and home folder user names from free-text fields.
    pub fn sanitize(&mut self) {
        self.target = crate::redact::text(&self.target);
        self.detail = crate::redact::text(&self.detail);
    }

    /// Local date and time for the table, or the raw value if it is invalid.
    pub fn time_label(&self) -> String {
        chrono::DateTime::from_timestamp(self.at, 0)
            .map(|utc| {
                utc.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            })
            .unwrap_or_else(|| self.at.to_string())
    }
}

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// Full-history JSONL file path.
pub fn path_in(dir: &Path) -> PathBuf {
    dir.join(FILE_NAME)
}

/// Appends one entry to the central panel store's audit section. The panel
/// store mirrors the full log to `audit.jsonl` on every save.
pub fn append_in(dir: &Path, entry: &AuditEntry) -> Result<(), String> {
    crate::panel::append_audit_in(dir, entry)
}

/// Writes the complete audit history as JSON Lines with private file mode.
/// The file is replaced atomically, so a crash never leaves a partial line.
pub fn write_log_in(dir: &Path, entries: &[AuditEntry]) -> Result<(), String> {
    use std::io::Write as _;
    std::fs::create_dir_all(dir)
        .map_err(|error| format!("could not create {}: {error}", dir.display()))?;
    let path = path_in(dir);
    let tmp = dir.join(format!("{FILE_NAME}.tmp"));
    let mut text = String::new();
    for entry in entries {
        let mut entry = entry.clone();
        entry.sanitize();
        let line = serde_json::to_string(&entry)
            .map_err(|error| format!("could not encode the audit log: {error}"))?;
        text.push_str(&line);
        text.push('\n');
    }
    let write = || -> Result<(), String> {
        let mut file = std::fs::OpenOptions::new()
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
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    };
    if let Err(error) = write() {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("could not replace {}: {error}", path.display()));
    }
    Ok(())
}

/// Reads every valid entry, oldest first. The central panel store keeps the
/// full history and mirrors it to `audit.jsonl`; a missing log is empty.
pub fn read_all_in(dir: &Path) -> Vec<AuditEntry> {
    crate::panel::read_audit_in(dir)
}

/// Newest entries first, capped at `limit`. The UI uses this view.
pub fn recent_in(dir: &Path, limit: usize) -> Vec<AuditEntry> {
    let mut entries = read_all_in(dir);
    entries.reverse();
    entries.truncate(limit);
    entries
}

/// CSV export for the audit page. The header is stable and every field is
/// quoted when needed, so commas and newlines in a detail stay in one cell.
pub fn export_csv(entries: &[AuditEntry]) -> String {
    let mut out = String::from("time_utc,actor,actor_id,action,target,detail\n");
    for source in entries {
        let mut entry = source.clone();
        entry.sanitize();
        let entry = &entry;
        let time = chrono::DateTime::from_timestamp(entry.at, 0)
            .map(|utc| utc.format("%Y-%m-%dT%H:%M:%SZ").to_string())
            .unwrap_or_else(|| entry.at.to_string());
        let cells = [
            time,
            entry.actor.clone(),
            entry.actor_id.clone(),
            entry.action.clone(),
            entry.target.clone(),
            entry.detail.clone(),
        ];
        for (index, cell) in cells.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            if cell.contains([',', '"', '\n', '\r']) {
                out.push('"');
                out.push_str(&cell.replace('"', "\"\""));
                out.push('"');
            } else {
                out.push_str(cell);
            }
        }
        out.push('\n');
    }
    out
}

/// JSON export for the audit page.
fn sanitized_entries(entries: &[AuditEntry]) -> Vec<AuditEntry> {
    entries
        .iter()
        .cloned()
        .map(|mut entry| {
            entry.sanitize();
            entry
        })
        .collect()
}

pub fn export_json(entries: &[AuditEntry]) -> Result<String, String> {
    serde_json::to_string_pretty(&sanitized_entries(entries))
        .map_err(|error| format!("could not encode the audit log: {error}"))
}

/// JSON Lines export: one complete entry per line.
pub fn export_jsonl(entries: &[AuditEntry]) -> Result<String, String> {
    let mut out = String::new();
    for entry in sanitized_entries(entries) {
        out.push_str(
            &serde_json::to_string(&entry)
                .map_err(|error| format!("could not encode the audit log: {error}"))?,
        );
        out.push('\n');
    }
    Ok(out)
}

/// Drops entries older than `retention_days`. Zero keeps everything.
pub fn prune_entries(entries: &mut Vec<AuditEntry>, retention_days: u32, now: i64) -> usize {
    if retention_days == 0 {
        return 0;
    }
    let cutoff = now.saturating_sub(i64::from(retention_days) * 24 * 60 * 60);
    let before = entries.len();
    entries.retain(|entry| entry.at >= cutoff);
    before.saturating_sub(entries.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-audit-{name}-{}-{}",
            std::process::id(),
            unix_now()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn entries_are_appended_as_json_lines_and_read_newest_first() {
        let dir = scratch("order");
        let mut first = AuditEntry::new("Owner", "u1", action::SERVER_START, "Survival", "started");
        first.at = 1_000;
        let mut second = AuditEntry::new(
            "Alex",
            "u2",
            action::CONFIG_CHANGE,
            "Survival",
            "memory_max_mb 2048 -> 4096",
        );
        second.at = 2_000;
        append_in(&dir, &first).unwrap();
        append_in(&dir, &second).unwrap();

        let text = fs::read_to_string(crate::panel::PanelData::path_in(&dir)).unwrap();
        let stored: serde_json::Value = serde_json::from_str(&text).unwrap();
        let entries = stored["audit"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["actor"], "Owner");
        assert_eq!(entries[0]["action"], "server_start");

        let recent = recent_in(&dir, 10);
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0], second);
        assert_eq!(recent[1], first);
        assert_eq!(recent_in(&dir, 1).len(), 1);
        assert_eq!(recent_in(&dir, 1)[0].actor, "Alex");
        let log = fs::read_to_string(path_in(&dir)).unwrap();
        assert_eq!(log.lines().count(), 2, "audit.jsonl keeps every entry");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(path_in(&dir)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn ui_loads_newest_500_while_audit_jsonl_keeps_the_full_history() {
        let dir = scratch("retention-limit");
        let total = VIEW_LIMIT + 25;
        for index in 0..total {
            let mut entry = AuditEntry::new(
                "Owner",
                "u1",
                action::SERVER_START,
                "Survival",
                format!("entry {index}"),
            );
            entry.at = 1_000 + index as i64;
            append_in(&dir, &entry).unwrap();
        }
        let recent = recent_in(&dir, VIEW_LIMIT);
        assert_eq!(recent.len(), VIEW_LIMIT);
        assert_eq!(recent[0].detail, format!("entry {}", total - 1));
        assert_eq!(
            recent[VIEW_LIMIT - 1].detail,
            format!("entry {}", total - VIEW_LIMIT)
        );
        let log = fs::read_to_string(path_in(&dir)).unwrap();
        let lines: Vec<AuditEntry> = log
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), total, "the full history stays in audit.jsonl");
        assert_eq!(lines.first().unwrap().detail, "entry 0");
        assert_eq!(lines.last().unwrap().detail, format!("entry {}", total - 1));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_missing_or_partly_broken_log_keeps_every_valid_line() {
        let dir = scratch("broken");
        assert!(read_all_in(&dir).is_empty());
        let good = AuditEntry::new(
            "Owner",
            "u1",
            action::FILE_EDIT,
            "server.properties",
            "save",
        );
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            path_in(&dir),
            format!(
                "not json\n{}\n{{\"at\":",
                serde_json::to_string(&good).unwrap()
            ),
        )
        .unwrap();
        assert_eq!(read_all_in(&dir), vec![good]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn every_action_has_a_human_label_and_an_unknown_action_stays_visible() {
        for value in [
            action::SERVER_START,
            action::SERVER_STOP,
            action::CONFIG_CHANGE,
            action::FILE_EDIT,
            action::USER_CREATE,
            action::USER_RENAME,
            action::ROLE_CHANGE,
            action::SHARE_CHANGE,
        ] {
            assert_ne!(action_label(value), value, "{value} needs a label");
        }
        assert_eq!(action_label("custom_event"), "custom_event");
    }

    #[test]
    fn export_helpers_escape_csv_and_round_trip_json() {
        let mut entry = AuditEntry::new(
            "Owner",
            "u1",
            action::SERVER_START,
            "Survival, main",
            "detail with \"quotes\"",
        );
        entry.at = 1_700_000_000;
        let csv = export_csv(std::slice::from_ref(&entry));
        assert!(csv.starts_with("time_utc,actor,actor_id,action,target,detail\n"));
        assert!(csv.contains("\"Survival, main\",\"detail with \"\"quotes\"\"\""));
        let json = export_json(std::slice::from_ref(&entry)).unwrap();
        let parsed: Vec<AuditEntry> = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, vec![entry.clone()]);
        let jsonl = export_jsonl(std::slice::from_ref(&entry)).unwrap();
        assert_eq!(jsonl.lines().count(), 1);
        let parsed: AuditEntry = serde_json::from_str(jsonl.lines().next().unwrap()).unwrap();
        assert_eq!(parsed, entry);
    }

    #[test]
    fn prune_entries_keeps_the_window_and_zero_keeps_everything() {
        let now = 10_000_000;
        let mut entries = vec![
            AuditEntry::new("a", "u", action::SERVER_START, "s", "old"),
            AuditEntry::new("a", "u", action::SERVER_STOP, "s", "new"),
        ];
        entries[0].at = now - 40 * 24 * 60 * 60;
        entries[1].at = now - 24 * 60 * 60;
        assert_eq!(prune_entries(&mut entries, 0, now), 0);
        assert_eq!(entries.len(), 2);
        assert_eq!(prune_entries(&mut entries, 30, now), 1);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].detail, "new");
    }

    #[test]
    fn filters_by_user_action_and_time_range_keep_newest_first() {
        let now = 1_700_000_000;
        let mut newest = AuditEntry::new("alice", "u1", action::SERVER_START, "Alpha", "Start");
        newest.at = now - 30;
        let mut other_action =
            AuditEntry::new("alice", "u1", action::CONFIG_CHANGE, "Alpha", "Port");
        other_action.at = now - 120;
        let mut bob = AuditEntry::new("bob", "u2", action::SERVER_START, "Beta", "Start");
        bob.at = now - 3600;
        let mut old = AuditEntry::new("alice", "u1", action::SERVER_START, "Alpha", "Old");
        old.at = now - 8 * 24 * 3600;
        let entries = vec![
            newest.clone(),
            other_action.clone(),
            bob.clone(),
            old.clone(),
        ];

        assert_eq!(
            filter_entries(&entries, "", "", TimeRange::All, now),
            entries
        );
        assert_eq!(
            filter_entries(&entries, "alice", "", TimeRange::All, now),
            vec![newest.clone(), other_action.clone(), old.clone()]
        );
        assert_eq!(
            filter_entries(&entries, "", action::SERVER_START, TimeRange::All, now),
            vec![newest.clone(), bob.clone(), old.clone()]
        );
        assert_eq!(
            filter_entries(
                &entries,
                "alice",
                action::SERVER_START,
                TimeRange::LastHour,
                now
            ),
            vec![newest.clone()]
        );
        assert_eq!(
            filter_entries(&entries, "", "", TimeRange::Last24Hours, now),
            vec![newest.clone(), other_action.clone(), bob.clone()]
        );
        assert_eq!(
            filter_entries(&entries, "", "", TimeRange::Last7Days, now),
            vec![newest, other_action, bob]
        );
    }

    #[test]
    fn audit_entries_exports_and_storage_redact_secrets_and_home_paths() {
        let dir = scratch("redact");
        let token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let raw = format!(
            "password=hunter2 token={token} node_token={token} C:\\Users\\Joris\\AppData\\Crafthost\\config.json"
        );
        let created = AuditEntry::new(
            "Owner",
            "u1",
            action::CONFIG_CHANGE,
            format!("token={token}"),
            raw.clone(),
        );
        append_in(&dir, &created).unwrap();

        // A directly changed field must also be cleaned on the write path.
        let mut mutated = AuditEntry::new("Owner", "u1", action::SERVER_START, "Survival", "ok");
        mutated.detail = raw.clone();
        append_in(&dir, &mutated).unwrap();

        let stored = fs::read_to_string(crate::panel::PanelData::path_in(&dir)).unwrap();
        let audit_file = fs::read_to_string(path_in(&dir)).unwrap();
        let recent = recent_in(&dir, 10);
        let csv = export_csv(&recent);
        let json = export_json(&recent).unwrap();
        let jsonl = export_jsonl(&recent).unwrap();
        for output in [stored, audit_file, csv, json, jsonl] {
            for secret in ["hunter2", token, "Joris"] {
                assert!(!output.contains(secret), "{secret:?} leaked in {output:?}");
            }
            assert!(output.contains("[redacted]"), "{output:?}");
            assert!(output.contains("[home]"), "{output:?}");
        }
        assert_eq!(recent.len(), 2);
        assert!(recent.iter().all(|entry| !entry.detail.contains(token)));
        let _ = fs::remove_dir_all(dir);
    }
}
