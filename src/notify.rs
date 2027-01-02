//! In-app notifications and external channels.
//!
//! Crafthost records important events (server crash, failed task, node
//! offline/online, server update) in one short list that the desktop app and
//! the web panel both show. When a Discord webhook is configured, each new
//! notification is also posted to it in the background while the app or panel
//! is open. The e-mail field is still a prepared switch: the panel stores and
//! validates it, but no message is sent yet.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::model::AppConfig;

/// The list keeps only the newest entries.
pub const MAX_NOTIFICATIONS: usize = 100;
/// The same dedupe key is not recorded twice inside this window.
pub const DEDUPE_SECONDS: i64 = 24 * 60 * 60;
/// Discord accepts 2000 characters per message; leave room for the markdown
/// wrapper and never risk a rejected payload.
pub const DISCORD_CONTENT_LIMIT: usize = 1900;
const DISCORD_HTTP_TIMEOUT: Duration = Duration::from_secs(8);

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
    Resource,
    Test,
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
            NotificationKind::Resource => "Resource",
            NotificationKind::Test => "Test",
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
/// Discord posts new alerts to the configured webhook while the app or panel
/// is open; e-mail is still a prepared switch and does not send messages yet.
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
    /// Discord webhook URL.
    pub fn discord_ready(&self) -> bool {
        self.discord_enabled && webhook_url_allowed(&self.discord_webhook)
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
    if cfg.notifications.discord_ready() {
        let url = cfg.notifications.discord_webhook.clone();
        spawn_discord_delivery(url, entry.clone());
    }
    Some(entry)
}

/// Builds the Discord message body for one notification. Mentions are broken
/// with a zero-width space and `allowed_mentions` is empty, so server or task
/// names cannot ping a Discord channel.
fn discord_payload(entry: &Notification) -> serde_json::Value {
    let mut content = format!("**{}** - {}", entry.kind.label(), entry.title);
    if !entry.detail.trim().is_empty() {
        content.push('\n');
        content.push_str(entry.detail.trim());
    }
    let content: String = content
        .replace('@', "@\u{200b}")
        .chars()
        .take(DISCORD_CONTENT_LIMIT)
        .collect();
    serde_json::json!({
        "content": content,
        "allowed_mentions": { "parse": [] }
    })
}

fn webhook_url_allowed(url: &str) -> bool {
    let url = url.trim();
    if url.starts_with("https://discord.com/api/webhooks/")
        || url.starts_with("https://discordapp.com/api/webhooks/")
    {
        return true;
    }
    // Unit tests deliver to a loopback HTTP server. Production accepts only
    // the two Discord HTTPS prefixes above.
    #[cfg(test)]
    if url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:") {
        return true;
    }
    false
}

/// Sends one notification to a Discord webhook and waits for the answer. The
/// app calls this on a worker thread; tests call it directly against loopback.
pub fn send_discord_webhook(url: &str, entry: &Notification) -> Result<(), String> {
    let url = url.trim();
    if !webhook_url_allowed(url) {
        return Err("The Discord webhook URL is not a Discord webhook.".to_string());
    }
    let payload = discord_payload(entry);
    let body = serde_json::to_string(&payload)
        .map_err(|error| format!("could not build the Discord message: {error}"))?;
    let response = ureq::post(url)
        .config()
        .timeout_connect(Some(DISCORD_HTTP_TIMEOUT))
        .timeout_recv_response(Some(DISCORD_HTTP_TIMEOUT))
        .timeout_global(Some(DISCORD_HTTP_TIMEOUT))
        .http_status_as_error(false)
        .build()
        .header("User-Agent", crate::version::USER_AGENT)
        .header("Content-Type", "application/json")
        .send(body)
        .map_err(|error| format!("could not reach the Discord webhook: {error}"))?;
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(format!("the Discord webhook returned HTTP {status}"))
    }
}

/// Sends a test message to the saved Discord webhook and waits for the answer.
/// The desktop notifications card and the web panel use this when the user
/// asks for a test message. The URL goes through the same validation as a new
/// alert, so an incomplete or invalid webhook fails with a clear message.
pub fn send_test_message(settings: &NotificationSettings) -> Result<(), String> {
    let valid = settings.clone().validate()?;
    if !valid.discord_ready() {
        return Err("Turn on the Discord webhook and enter a valid URL first.".to_string());
    }
    let entry = Notification {
        id: "test".to_string(),
        at: 0,
        kind: NotificationKind::Test,
        server_id: String::new(),
        server_name: String::new(),
        title: "Crafthost test notification".to_string(),
        detail: "Discord notifications are connected. New alerts post here while Crafthost or the web panel is open.".to_string(),
        read: true,
        dedupe_key: String::new(),
    };
    send_discord_webhook(&valid.discord_webhook, &entry)
}

/// Records resource warnings for one server when RAM or disk usage reaches the
/// warning threshold. The caller saves the config when the returned list is
/// not empty. The same warning is recorded once per day per server.
#[allow(clippy::too_many_arguments)]
pub fn resource_alerts(
    cfg: &mut AppConfig,
    at: i64,
    server_id: &str,
    server_name: &str,
    memory_max_mb: u32,
    ram_bytes: Option<u64>,
    disk_limit_mb: u64,
    disk_bytes: Option<u64>,
) -> Vec<Notification> {
    let mut out = Vec::new();
    if let Some(bytes) = ram_bytes {
        if let Some(percent) = crate::limits::usage_percent(bytes, u64::from(memory_max_mb)) {
            if crate::limits::is_warning_percent(Some(percent)) {
                if let Some(entry) = push(
                    cfg,
                    at,
                    NotificationKind::Resource,
                    server_id,
                    server_name,
                    &format!("High memory use: {server_name}"),
                    &format!(
                        "RAM is at {}% of the {} MB limit.",
                        percent.round() as u32,
                        memory_max_mb
                    ),
                    &format!("resource-ram-{server_id}"),
                ) {
                    out.push(entry);
                }
            }
        }
    }
    if disk_limit_mb > 0 {
        if let Some(bytes) = disk_bytes {
            if let Some(percent) = crate::limits::usage_percent(bytes, disk_limit_mb) {
                if crate::limits::is_warning_percent(Some(percent)) {
                    if let Some(entry) = push(
                        cfg,
                        at,
                        NotificationKind::Resource,
                        server_id,
                        server_name,
                        &format!("Disk space low: {server_name}"),
                        &format!(
                            "Disk usage is at {}% of the {} MB limit.",
                            percent.round() as u32,
                            disk_limit_mb
                        ),
                        &format!("resource-disk-{server_id}"),
                    ) {
                        out.push(entry);
                    }
                }
            }
        }
    }
    out
}

fn spawn_discord_delivery(url: String, entry: Notification) {
    // Never make the UI or a server event wait for Discord. A failed send is
    // written to the app log and does not stop the in-app notification.
    std::thread::spawn(move || {
        if let Err(error) = send_discord_webhook(&url, &entry) {
            crate::applog::info(&format!("discord webhook: {error}"));
        }
    });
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
    fn discord_payload_names_the_kind_title_and_detail_without_mentions() {
        let entry = Notification {
            id: "n-1".to_string(),
            at: 100,
            kind: NotificationKind::Crash,
            server_id: "s1".to_string(),
            server_name: "Survival".to_string(),
            title: "Server crashed: Survival (@everyone)".to_string(),
            detail: "Stopped unexpectedly. Check @here".to_string(),
            read: false,
            dedupe_key: "crash-s1".to_string(),
        };
        let payload = discord_payload(&entry);
        let content = payload["content"].as_str().unwrap();
        assert!(content.contains("**Crash**"), "{content}");
        assert!(content.contains("Server crashed: Survival"), "{content}");
        assert!(content.contains("Stopped unexpectedly."), "{content}");
        assert!(!content.contains("@everyone") && !content.contains("@here"));
        assert_eq!(payload["allowed_mentions"]["parse"], serde_json::json!([]));
        let long = Notification {
            detail: "x".repeat(5000),
            ..entry
        };
        let payload = discord_payload(&long);
        assert!(payload["content"].as_str().unwrap().chars().count() <= DISCORD_CONTENT_LIMIT);
    }

    #[test]
    fn discord_webhook_posts_the_message_and_reports_http_errors() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 1024];
            loop {
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                let Some(head) = request.windows(4).position(|window| window == b"\r\n\r\n") else {
                    continue;
                };
                let headers = String::from_utf8_lossy(&request[..head]).to_ascii_lowercase();
                let length = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .and_then(|value| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if request.len() >= head + 4 + length {
                    break;
                }
            }
            let head = request
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
                .unwrap();
            let headers = String::from_utf8_lossy(&request[..head]).to_ascii_lowercase();
            assert!(
                headers.contains("content-type: application/json"),
                "{headers}"
            );
            let body = String::from_utf8_lossy(&request[head + 4..]).to_string();
            let json: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert!(json["content"].as_str().unwrap().contains("Server crashed"));
            write!(
                stream,
                "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
        });
        let entry = Notification {
            id: "n-1".to_string(),
            at: 100,
            kind: NotificationKind::Crash,
            server_id: "s1".to_string(),
            server_name: "Survival".to_string(),
            title: "Server crashed: Survival".to_string(),
            detail: "Stopped unexpectedly.".to_string(),
            read: false,
            dedupe_key: "crash-s1".to_string(),
        };
        let url = format!("http://{address}/api/webhooks/1/token");
        send_discord_webhook(&url, &entry).expect("loopback webhook must accept the message");
        server.join().unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 1024];
            loop {
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                let Some(head) = request.windows(4).position(|window| window == b"\r\n\r\n") else {
                    continue;
                };
                let headers = String::from_utf8_lossy(&request[..head]).to_ascii_lowercase();
                let length = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .and_then(|value| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if request.len() >= head + 4 + length {
                    break;
                }
            }
            write!(
                stream,
                "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
        });
        let url = format!("http://{address}/api/webhooks/1/token");
        let error = send_discord_webhook(&url, &entry).unwrap_err();
        assert!(error.contains("HTTP 400"), "{error}");
        server.join().unwrap();
        assert!(send_discord_webhook("http://example.org/hook", &entry).is_err());
    }

    #[test]
    fn push_posts_a_discord_message_when_the_webhook_is_ready() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let (mut stream, _) = loop {
                match listener.accept() {
                    Ok(accepted) => break accepted,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "no Discord post arrived"
                        );
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("accept failed: {error}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 2048];
            loop {
                let read = stream.read(&mut buffer).unwrap_or(0);
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let text = String::from_utf8_lossy(&request);
                    if text.contains("Server crashed: Survival") {
                        break;
                    }
                }
            }
            let text = String::from_utf8_lossy(&request).to_string();
            assert!(
                text.contains("POST /api/webhooks/1/token HTTP/1.1"),
                "{text}"
            );
            assert!(text.contains("Server crashed: Survival"), "{text}");
            write!(
                stream,
                "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
        });
        let mut cfg = config();
        cfg.notifications = NotificationSettings {
            in_app: true,
            discord_enabled: true,
            discord_webhook: format!("http://{address}/api/webhooks/1/token"),
            email_enabled: false,
            email_to: String::new(),
        };
        assert!(cfg.notifications.discord_ready());
        let entry = push(
            &mut cfg,
            100,
            NotificationKind::Crash,
            "s1",
            "Survival",
            "Server crashed: Survival",
            "Stopped unexpectedly.",
            "crash-s1",
        )
        .expect("the in-app notification");
        assert_eq!(entry.kind, NotificationKind::Crash);
        server.join().unwrap();
    }

    #[test]
    fn resource_alerts_warn_once_per_day_for_ram_and_disk_at_85_percent() {
        let mut cfg = config();
        let mb = 1024 * 1024;
        // Below the warning threshold nothing is recorded.
        assert!(resource_alerts(
            &mut cfg,
            100,
            "s1",
            "Survival",
            2048,
            Some(1700 * mb),
            10_240,
            Some(5_000 * mb),
        )
        .is_empty());
        assert!(cfg.notification_log.is_empty());

        let alerts = resource_alerts(
            &mut cfg,
            200,
            "s1",
            "Survival",
            2048,
            Some(1800 * mb),
            10_240,
            Some(9_000 * mb),
        );
        assert_eq!(alerts.len(), 2);
        assert!(alerts
            .iter()
            .all(|entry| entry.kind == NotificationKind::Resource));
        assert_eq!(alerts[0].title, "High memory use: Survival");
        assert!(alerts[0].detail.contains("88%"));
        assert_eq!(alerts[1].title, "Disk space low: Survival");
        assert!(alerts[1].detail.contains("88%"));

        // The same warning is not recorded on every dashboard poll.
        assert!(resource_alerts(
            &mut cfg,
            300,
            "s1",
            "Survival",
            2048,
            Some(1900 * mb),
            10_240,
            Some(9_500 * mb),
        )
        .is_empty());

        // After the dedupe window the warning is recorded again.
        let later = resource_alerts(
            &mut cfg,
            200 + DEDUPE_SECONDS + 1,
            "s1",
            "Survival",
            2048,
            Some(1900 * mb),
            0,
            Some(10_000 * mb),
        );
        assert_eq!(later.len(), 1);
    }

    #[test]
    fn test_message_uses_the_same_validation_and_posts_a_test_notification() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let bad = NotificationSettings {
            discord_enabled: true,
            discord_webhook: "http://example.org/hook".to_string(),
            ..Default::default()
        };
        assert!(send_test_message(&bad)
            .unwrap_err()
            .contains("Discord webhook"));
        let off = NotificationSettings {
            discord_webhook: "https://discord.com/api/webhooks/1/token".to_string(),
            ..Default::default()
        };
        assert!(send_test_message(&off).unwrap_err().contains("Turn on"));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 1024];
            loop {
                let read = stream.read(&mut buffer).unwrap_or(0);
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                let Some(head) = request.windows(4).position(|window| window == b"\r\n\r\n") else {
                    continue;
                };
                let headers = String::from_utf8_lossy(&request[..head]).to_ascii_lowercase();
                let length = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .and_then(|value| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if request.len() >= head + 4 + length {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&request).to_string();
            assert!(text.contains("Crafthost test notification"), "{text}");
            assert!(text.contains("**Test**"), "{text}");
            write!(
                stream,
                "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
        });
        let settings = NotificationSettings {
            in_app: true,
            discord_enabled: true,
            discord_webhook: format!("http://{address}/api/webhooks/1/token"),
            email_enabled: false,
            email_to: String::new(),
        };
        send_test_message(&settings).expect("loopback test message");
        server.join().unwrap();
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
