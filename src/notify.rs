//! In-app notifications and prepared external channels.
//!
//! Crafthost records important events (server crash, failed task, node
//! offline/online, server update) in one short list that the desktop app and
//! the web panel both show. The Discord webhook and e-mail fields are prepared
//! switches: the panel stores and validates them, but no message is sent yet.

use serde::{Deserialize, Serialize};

use crate::model::AppConfig;

/// The list keeps only the newest entries.
pub const MAX_NOTIFICATIONS: usize = 100;
/// The same dedupe key is not recorded twice inside this window.
pub const DEDUPE_SECONDS: i64 = 24 * 60 * 60;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum NotificationKind {
    #[default]
    Crash,
    Restart,
    Backup,
    Task,
    Node,
    ServerUpdate,
    Disk,
}

impl NotificationKind {
    pub fn label(self) -> &'static str {
        match self {
            NotificationKind::Crash => "Crash",
            NotificationKind::Restart => "Restart",
            NotificationKind::Backup => "Backup",
            NotificationKind::Task => "Task",
            NotificationKind::Node => "Node",
            NotificationKind::ServerUpdate => "Server update",
            NotificationKind::Disk => "Disk space",
        }
    }
}

/// One in-app notification. `server_id` is empty for node and panel events.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Notification {
    pub id: String,
    pub at: i64,
    pub kind: NotificationKind,
    pub server_id: String,
    pub server_name: String,
    pub title: String,
    pub detail: String,
    pub read: bool,
    /// Events with the same key inside `DEDUPE_SECONDS` are recorded once.
    pub dedupe_key: String,
}

/// Switches for notifications. In-app notifications are on by default;
/// Discord and e-mail are prepared switches and do not send messages yet.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct NotificationSettings {
    pub in_app: bool,
    pub discord_enabled: bool,
    pub discord_webhook: String,
    pub email_enabled: bool,
    pub email_to: String,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            in_app: true,
            discord_enabled: false,
            discord_webhook: String::new(),
            email_enabled: false,
            email_to: String::new(),
        }
    }
}

impl NotificationSettings {
    /// True when the Discord switch is on and the webhook looks like a
    /// Discord webhook URL. The channel is prepared, not connected yet.
    pub fn discord_ready(&self) -> bool {
        self.discord_enabled
            && (self
                .discord_webhook
                .starts_with("https://discord.com/api/webhooks/")
                || self
                    .discord_webhook
                    .starts_with("https://discordapp.com/api/webhooks/"))
    }

    /// True when the e-mail switch is on and the address has a basic valid
    /// shape. The channel is prepared, not connected yet.
    pub fn email_ready(&self) -> bool {
        self.email_enabled && valid_email(&self.email_to)
    }

    /// Trims the fields and checks the prepared switches. A switched-on
    /// channel needs a valid value so a later sender cannot fail silently.
    pub fn validate(mut self) -> Result<Self, String> {
        self.discord_webhook = self.discord_webhook.trim().to_string();
        self.email_to = self.email_to.trim().to_string();
        if self.discord_enabled && !self.discord_ready() {
            return Err(
                "Enter a Discord webhook URL that starts with https://discord.com/api/webhooks/."
                    .to_string(),
            );
        }
        if self.discord_webhook.len() > 400 {
            return Err("The Discord webhook URL is too long.".to_string());
        }
        if self.email_enabled && !self.email_ready() {
            return Err("Enter an e-mail address for notifications.".to_string());
        }
        if self.email_to.len() > 254 {
            return Err("The e-mail address is too long.".to_string());
        }
        Ok(self)
    }
}

fn valid_email(value: &str) -> bool {
    let value = value.trim();
    let Some((name, domain)) = value.split_once('@') else {
        return false;
    };
    !name.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && !value.contains(char::is_whitespace)
        && domain.contains('.')
}

fn next_id(existing: &[Notification], at: i64) -> String {
    let mut candidate = format!("n-{at}-{}", existing.len() + 1);
    let mut bump = 1;
    while existing.iter().any(|entry| entry.id == candidate) {
        bump += 1;
        candidate = format!("n-{at}-{}-{bump}", existing.len() + 1);
    }
    candidate
}

/// Records one in-app notification when the master switch is on. The same
/// dedupe key inside `DEDUPE_SECONDS` returns `None`. The caller saves the
/// config through its own owner.
#[allow(clippy::too_many_arguments)]
pub fn push(
    cfg: &mut AppConfig,
    at: i64,
    kind: NotificationKind,
    server_id: &str,
    server_name: &str,
    title: &str,
    detail: &str,
    dedupe_key: &str,
) -> Option<Notification> {
    if !cfg.notifications.in_app {
        return None;
    }
    if !dedupe_key.is_empty()
        && cfg
            .notification_log
            .iter()
            .any(|entry| entry.dedupe_key == dedupe_key && at - entry.at < DEDUPE_SECONDS)
    {
        return None;
    }
    let entry = Notification {
        id: next_id(&cfg.notification_log, at),
        at,
        kind,
        server_id: server_id.to_string(),
        server_name: server_name.to_string(),
        title: title.chars().take(160).collect(),
        detail: detail.chars().take(600).collect(),
        read: false,
        dedupe_key: dedupe_key.to_string(),
    };
    cfg.notification_log.push(entry.clone());
    if cfg.notification_log.len() > MAX_NOTIFICATIONS {
        let extra = cfg.notification_log.len() - MAX_NOTIFICATIONS;
        cfg.notification_log.drain(0..extra);
    }
    Some(entry)
}

/// Records one notification and saves the config. The desktop app uses this
/// helper; the web panel writes through its panel store.
#[allow(clippy::too_many_arguments)]
pub fn push_config(
    cfg: &mut AppConfig,
    at: i64,
    kind: NotificationKind,
    server_id: &str,
    server_name: &str,
    title: &str,
    detail: &str,
    dedupe_key: &str,
) -> Option<Notification> {
    let entry = push(
        cfg,
        at,
        kind,
        server_id,
        server_name,
        title,
        detail,
        dedupe_key,
    );
    if entry.is_some() {
        cfg.save();
    }
    entry
}

pub fn unread_count(cfg: &AppConfig) -> usize {
    cfg.notification_log
        .iter()
        .filter(|entry| !entry.read)
        .count()
}

/// Marks every notification as read. Returns true when something changed.
pub fn mark_all_read(cfg: &mut AppConfig) -> bool {
    let mut changed = false;
    for entry in &mut cfg.notification_log {
        if !entry.read {
            entry.read = true;
            changed = true;
        }
    }
    changed
}

/// Removes every notification. Returns true when something was removed.
pub fn clear(cfg: &mut AppConfig) -> bool {
    let had = !cfg.notification_log.is_empty();
    cfg.notification_log.clear();
    had
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> AppConfig {
        AppConfig::default()
    }

    #[test]
    fn in_app_notifications_are_on_by_default_and_channels_are_prepared() {
        let settings = NotificationSettings::default();
        assert!(settings.in_app);
        assert!(!settings.discord_enabled);
        assert!(!settings.email_enabled);
        assert!(!settings.discord_ready());
        assert!(!settings.email_ready());
    }

    #[test]
    fn push_records_dedupes_caps_and_marks_read() {
        let mut cfg = config();
        let first = push(
            &mut cfg,
            1000,
            NotificationKind::Crash,
            "s1",
            "Survival",
            "Server crashed: Survival",
            "Stopped unexpectedly.",
            "crash-s1",
        )
        .expect("first notification");
        assert_eq!(first.kind, NotificationKind::Crash);
        assert_eq!(unread_count(&cfg), 1);
        // Same dedupe key inside the window is dropped.
        assert!(push(
            &mut cfg,
            2000,
            NotificationKind::Crash,
            "s1",
            "Survival",
            "Server crashed: Survival",
            "Stopped unexpectedly.",
            "crash-s1",
        )
        .is_none());
        // A different key or a later day is recorded again.
        assert!(push(
            &mut cfg,
            1000 + DEDUPE_SECONDS + 1,
            NotificationKind::Crash,
            "s1",
            "Survival",
            "Server crashed: Survival",
            "Stopped unexpectedly.",
            "crash-s1",
        )
        .is_some());
        for index in 0..(MAX_NOTIFICATIONS + 5) {
            push(
                &mut cfg,
                10_000 + index as i64,
                NotificationKind::Task,
                "s1",
                "Survival",
                "Task failed",
                "detail",
                &format!("task-{index}"),
            );
        }
        assert_eq!(cfg.notification_log.len(), MAX_NOTIFICATIONS);
        assert_eq!(unread_count(&cfg), MAX_NOTIFICATIONS);
        assert!(mark_all_read(&mut cfg));
        assert_eq!(unread_count(&cfg), 0);
        assert!(!mark_all_read(&mut cfg));
        assert!(clear(&mut cfg));
        assert!(!clear(&mut cfg));
    }

    #[test]
    fn the_master_switch_stops_new_entries() {
        let mut cfg = config();
        cfg.notifications.in_app = false;
        assert!(push(
            &mut cfg,
            100,
            NotificationKind::Node,
            "",
            "",
            "Node offline",
            "node-1",
            "node-node-1-offline-100",
        )
        .is_none());
        assert!(cfg.notification_log.is_empty());
    }

    #[test]
    fn prepared_channels_validate_their_fields() {
        let ok = NotificationSettings {
            in_app: true,
            discord_enabled: true,
            discord_webhook: " https://discord.com/api/webhooks/123/abc ".to_string(),
            email_enabled: true,
            email_to: " owner@example.org ".to_string(),
        }
        .validate()
        .expect("valid settings");
        assert_eq!(
            ok.discord_webhook,
            "https://discord.com/api/webhooks/123/abc"
        );
        assert_eq!(ok.email_to, "owner@example.org");
        assert!(ok.discord_ready());
        assert!(ok.email_ready());

        let bad_discord = NotificationSettings {
            discord_enabled: true,
            discord_webhook: "http://example.org/hook".to_string(),
            ..Default::default()
        }
        .validate();
        assert!(bad_discord.is_err());

        let bad_email = NotificationSettings {
            email_enabled: true,
            email_to: "not-an-address".to_string(),
            ..Default::default()
        }
        .validate();
        assert!(bad_email.is_err());

        // A switched-off channel may keep an empty field.
        let off = NotificationSettings {
            discord_webhook: String::new(),
            email_to: String::new(),
            ..Default::default()
        }
        .validate();
        assert!(off.is_ok());
    }

    #[test]
    fn notification_settings_and_log_survive_a_config_round_trip() {
        let mut cfg = config();
        cfg.notifications = NotificationSettings {
            in_app: true,
            discord_enabled: true,
            discord_webhook: "https://discord.com/api/webhooks/1/token".to_string(),
            email_enabled: false,
            email_to: String::new(),
        }
        .validate()
        .unwrap();
        push(
            &mut cfg,
            50,
            NotificationKind::Node,
            "",
            "",
            "Node offline",
            "Phone: no heartbeat",
            "node-phone-offline",
        );
        let json = serde_json::to_string(&cfg).unwrap();
        let back: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.notifications, cfg.notifications);
        assert_eq!(back.notification_log, cfg.notification_log);
        // Older configs without the fields keep the defaults.
        let old: AppConfig = serde_json::from_str("{}").unwrap();
        assert!(old.notifications.in_app);
        assert!(old.notification_log.is_empty());
    }
}
