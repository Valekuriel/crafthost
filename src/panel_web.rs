//! HTTPS web panel handler, sessions and loopback-only listener.
//!
//! The handler works on plain [`HttpRequest`] and [`HttpResponse`] values, so
//! every route, session, CSRF and size-limit test runs in memory without a
//! socket or a real TLS connection. Only [`start_panel`] binds `127.0.0.1`,
//! and it is called by the separate `crafthost-panel` binary after an explicit
//! owner start.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::audit::{self, AuditEntry};
use crate::feedback::{self, Category};
use crate::node::enroll::TlsNodeTransport;
use crate::node::token::{generate, hash_matches, hash_token};
use crate::node::{
    LocalNode, Node, NodeHealth, NodeHealthInfo, NodeToken, RemoteNode, TlsIdentity,
};
use crate::panel::{self, AutoLoginToken, PanelData, WebSession};
use crate::panel_service::{
    FsPanelStore, PanelError, PanelService, PanelStore, PreflightInput, PropertiesUpdate,
    ProvisionInput, ServerNodes, StartupUpdate,
};
use crate::schedule::{self, ServerSchedules};
use crate::users::ShareLevel;

pub const DEFAULT_PORT: u16 = 8443;
pub const SESSION_COOKIE: &str = "crafthost_panel_session";
pub const ACCESS_COOKIE: &str = "crafthost_access";
pub const ACCESS_COOKIE_TTL_SECS: i64 = 30 * 24 * 60 * 60;
pub const SESSION_TTL_SECS: i64 = 12 * 60 * 60;
pub const MAX_SESSIONS_PER_USER: usize = 16;
pub const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_LOGIN_BODY_BYTES: usize = 16 * 1024;
pub const MAX_HEADER_BYTES: usize = 16 * 1024;
pub const MAX_TARGET_BYTES: usize = 4096;
pub const LOGIN_MAX_FAILURES: u32 = 5;
pub const LOGIN_WINDOW_SECS: i64 = 300;
/// First sign-in lockout after `LOGIN_MAX_FAILURES` failures; every further
/// failure doubles it up to `LOGIN_LOCK_MAX_SECS`.
pub const LOGIN_LOCK_BASE_SECS: i64 = 30;
pub const LOGIN_LOCK_MAX_SECS: i64 = 15 * 60;
const LOGIN_FAILURE_RESET_SECS: i64 = 60 * 60;
pub const FEEDBACK_MAX_PER_WINDOW: u32 = 5;
pub const FEEDBACK_WINDOW_SECS: i64 = 3600;
/// Lifetime of a one-time sign-in token issued by the desktop app.
pub const AUTO_LOGIN_TTL_SECS: i64 = 60;
const AUTO_LOGIN_ERROR_HTML: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>Crafthost Panel</title><link rel=\"stylesheet\" href=\"/access.css\"></head><body><main><p class=\"eyebrow\">Panel sign-in</p><h1>Sign-in link not valid</h1><p class=\"lead\">This automatic sign-in link is invalid, already used, or has expired.</p><p><a class=\"button-link\" href=\"/\">Go to the panel sign-in</a></p></main></body></html>";
const MAX_HEADERS: usize = 100;
const MAX_CONNECTIONS: usize = 64;
const ACCEPT_PAUSE: Duration = Duration::from_millis(25);
const IO_TIMEOUT: Duration = Duration::from_secs(15);
const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

const INDEX_HTML: &str = include_str!("panel_assets/index.html");
const PANEL_CSS: &str = include_str!("panel_assets/panel.css");
const ACCESS_CSS: &str = include_str!("panel_assets/access.css");
const PANEL_JS: &str = include_str!("panel_assets/panel.js");
const PANEL_HERO: &[u8] = include_bytes!("panel_assets/hero.jpg");

/// Quiet snow for the winter panel, using two radial-gradient layers and no
/// files. Reduced motion turns it off.
const WINTER_DECORATION_CSS: &str = r#"
@keyframes winter-snow {
  from { background-position: 0 -180px, 70px -120px; }
  to { background-position: 30px 620px, 90px 560px; }
}
body::before {
  content: "";
  position: fixed;
  inset: 0;
  z-index: 0;
  pointer-events: none;
  opacity: 0.5;
  background-image:
    radial-gradient(1.5px 1.5px at 24px 30px, rgba(232, 242, 251, 0.85) 50%, transparent 51%),
    radial-gradient(1px 1px at 82px 96px, rgba(232, 242, 251, 0.6) 50%, transparent 51%);
  background-size: 160px 190px, 240px 230px;
  animation: winter-snow 26s linear infinite;
}
main, .app, .admin-shell, .feedback-shell { position: relative; z-index: 1; }
@media (prefers-reduced-motion: reduce) {
  body::before { display: none; }
}
"#;

fn css_hex(color: egui::Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", color.r(), color.g(), color.b())
}

fn panel_theme_root(palette: &crate::theme::Palette) -> String {
    format!(
        ":root {{\n  --sidebar: {};\n  --bg: {};\n  --panel: {};\n  --card: {};\n  --card-hover: {};\n  --selected: {};\n  --input: {};\n  --line: {};\n  --line-strong: {};\n  --text: {};\n  --strong: {};\n  --muted: {};\n  --label: {};\n  --accent: {};\n  --accent-hover: {};\n  --accent-dim: {};\n  --on-accent: {};\n  --red: {};\n  --red-dim: {};\n  --blue: {};\n}}",
        css_hex(palette.sidebar),
        css_hex(palette.bg),
        css_hex(palette.panel),
        css_hex(palette.card),
        css_hex(palette.card_hover),
        css_hex(palette.card_selected),
        css_hex(palette.input),
        css_hex(palette.line),
        css_hex(palette.line_strong),
        css_hex(palette.text),
        css_hex(palette.text_strong),
        css_hex(palette.muted),
        css_hex(palette.label_muted),
        css_hex(palette.accent),
        css_hex(palette.accent_hover),
        css_hex(palette.accent_dim),
        css_hex(palette.on_accent),
        css_hex(palette.red),
        css_hex(palette.red_dim),
        css_hex(palette.blue),
    )
}

fn access_theme_root(palette: &crate::theme::Palette) -> String {
    let accent = palette.accent;
    let red = palette.red;
    format!(
        ":root {{\n  color-scheme: dark;\n  --bg: {};\n  --panel: {};\n  --card: {};\n  --input: {};\n  --line: {};\n  --line-strong: {};\n  --text: {};\n  --muted: {};\n  --label: {};\n  --strong: {};\n  --accent: {};\n  --accent-dim: rgba({}, {}, {}, 0.14);\n  --on-accent: {};\n  --red: {};\n  --red-dim: rgba({}, {}, {}, 0.12);\n  --radius: 4px;\n}}",
        css_hex(palette.bg),
        css_hex(palette.panel),
        css_hex(palette.card),
        css_hex(palette.input),
        css_hex(palette.line),
        css_hex(palette.line_strong),
        css_hex(palette.text),
        css_hex(palette.muted),
        css_hex(palette.label_muted),
        css_hex(palette.text_strong),
        css_hex(accent),
        accent.r(),
        accent.g(),
        accent.b(),
        css_hex(palette.on_accent),
        css_hex(red),
        red.r(),
        red.g(),
        red.b(),
    )
}

fn replace_css_root(base: &str, root: &str) -> String {
    if let Some(start) = base.find(":root {") {
        if let Some(relative_end) = base[start..].find("\n}") {
            let end = start + relative_end + 2;
            return format!("{}{}{}", &base[..start], root, &base[end..]);
        }
    }
    format!("{root}\n{base}")
}

/// The panel stylesheet for the active theme. Variables come from the shared
/// palette table; Winter adds the quiet snow decoration.
fn themed_panel_css(base: &str, scheme: crate::theme::ColorScheme) -> String {
    let palette = scheme.palette();
    let mut css = replace_css_root(base, &panel_theme_root(palette));
    let accent = palette.accent;
    css = css.replace(
        "rgba(217, 164, 65, 0.8)",
        &format!("rgba({}, {}, {}, 0.8)", accent.r(), accent.g(), accent.b()),
    );
    if scheme == crate::theme::ColorScheme::Winter {
        css.push_str(WINTER_DECORATION_CSS);
    }
    css
}

fn themed_access_css(base: &str, scheme: crate::theme::ColorScheme) -> String {
    let palette = scheme.palette();
    let mut css = replace_css_root(base, &access_theme_root(palette));
    if scheme == crate::theme::ColorScheme::Winter {
        css.push_str(WINTER_DECORATION_CSS);
    }
    css
}

// ------------------------------------------------------------------ requests

/// One HTTP request independent of any socket. Tests build these directly and
/// pass them to [`PanelWeb::handle_at`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub remote_ip: Option<IpAddr>,
}

impl HttpRequest {
    /// Builds a request from a method and an origin-form target such as
    /// `/api/servers?x=1`. The target is split into `path` and `query` only;
    /// percent-decoding happens in the route handlers.
    pub fn new(method: &str, target: &str) -> Self {
        let (path, query) = match target.split_once('?') {
            Some((path, query)) => (path.to_string(), query.to_string()),
            None => (target.to_string(), String::new()),
        };
        Self {
            method: method.to_ascii_uppercase(),
            path,
            query,
            headers: Vec::new(),
            body: Vec::new(),
            remote_ip: None,
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    pub fn with_body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    pub fn with_json(mut self, value: &Value) -> Self {
        self.body = serde_json::to_vec(value).unwrap_or_default();
        self.headers
            .push(("content-type".to_string(), "application/json".to_string()));
        self
    }

    pub fn with_remote_ip(mut self, ip: IpAddr) -> Self {
        self.remote_ip = Some(ip);
        self
    }
}

/// One HTTP response. Security headers are added by [`PanelWeb::handle_at`]
/// and by the HTTP parser's error replies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub content_type: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn json<T: serde::Serialize>(status: u16, value: &T) -> Self {
        let body = serde_json::to_vec(value)
            .unwrap_or_else(|_| br#"{"error":"Internal server error."}"#.to_vec());
        Self {
            status,
            content_type: "application/json; charset=utf-8".to_string(),
            headers: Vec::new(),
            body,
        }
    }

    pub fn error(status: u16, message: impl Into<String>) -> Self {
        let message = crate::redact::text(&message.into());
        Self::json(status, &json!({ "error": message }))
    }

    pub fn text(status: u16, content_type: &str, text: &str) -> Self {
        Self {
            status,
            content_type: content_type.to_string(),
            headers: Vec::new(),
            body: text.as_bytes().to_vec(),
        }
    }

    pub fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_string(), value.into()));
        self
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json_value(&self) -> Option<Value> {
        serde_json::from_slice(&self.body).ok()
    }
}

fn with_security_headers(mut response: HttpResponse) -> HttpResponse {
    let defaults = [
        ("Cache-Control", "no-store"),
        ("X-Content-Type-Options", "nosniff"),
        ("X-Frame-Options", "DENY"),
        ("Referrer-Policy", "no-referrer"),
        ("Content-Security-Policy", CSP),
    ];
    for (name, value) in defaults {
        if response.header(name).is_none() {
            response.headers.push((name.to_string(), value.to_string()));
        }
    }
    response
}

fn method_not_allowed(allow: &str) -> HttpResponse {
    HttpResponse::error(405, "Method not allowed.").with_header("Allow", allow)
}

// ------------------------------------------------------------- auth limiter

#[derive(Clone, Copy, Debug, Default)]
struct LoginWindow {
    failures: u32,
    last_failure: i64,
    blocked_until: i64,
    lock_level: u32,
}

#[derive(Default)]
struct AuthLimiter {
    windows: HashMap<String, LoginWindow>,
}

impl AuthLimiter {
    fn retry_after(&mut self, key: &str, now: i64) -> Option<u64> {
        self.cleanup(now);
        let window = self.windows.get(key)?;
        if window.blocked_until > now {
            return Some((window.blocked_until - now).max(1) as u64);
        }
        None
    }

    fn record_failure(&mut self, key: &str, now: i64) {
        self.cleanup(now);
        let window = self.windows.entry(key.to_string()).or_insert(LoginWindow {
            failures: 0,
            last_failure: now,
            blocked_until: 0,
            lock_level: 0,
        });
        let idle = now.saturating_sub(window.last_failure);
        if window.last_failure > 0 && idle >= LOGIN_FAILURE_RESET_SECS {
            *window = LoginWindow {
                failures: 0,
                last_failure: now,
                blocked_until: 0,
                lock_level: 0,
            };
        } else if window.lock_level == 0 && idle >= LOGIN_WINDOW_SECS {
            window.failures = 0;
        }
        window.failures = window.failures.saturating_add(1);
        window.last_failure = now;
        if window.failures >= LOGIN_MAX_FAILURES {
            window.lock_level = window.lock_level.saturating_add(1);
            let shift = (window.lock_level - 1).min(10);
            let seconds = LOGIN_LOCK_BASE_SECS
                .saturating_mul(1_i64 << shift)
                .min(LOGIN_LOCK_MAX_SECS);
            window.blocked_until = now.saturating_add(seconds);
        }
    }

    fn clear(&mut self, key: &str) {
        self.windows.remove(key);
    }

    fn cleanup(&mut self, now: i64) {
        if self.windows.len() < 512 {
            return;
        }
        self.windows.retain(|_, window| {
            window.blocked_until > now
                || now.saturating_sub(window.last_failure) < LOGIN_FAILURE_RESET_SECS
        });
    }
}

// ---------------------------------------------------------- feedback limiter

#[derive(Clone, Copy, Debug)]
struct FeedbackWindow {
    count: u32,
    started_at: i64,
}

#[derive(Default)]
struct FeedbackLimiter {
    windows: HashMap<String, FeedbackWindow>,
}

impl FeedbackLimiter {
    fn take(&mut self, key: &str, now: i64) -> Result<(), u64> {
        self.cleanup(now);
        if self
            .windows
            .get(key)
            .is_some_and(|window| now.saturating_sub(window.started_at) >= FEEDBACK_WINDOW_SECS)
        {
            self.windows.remove(key);
        }
        let window = self
            .windows
            .entry(key.to_string())
            .or_insert(FeedbackWindow {
                count: 0,
                started_at: now,
            });
        if window.count >= FEEDBACK_MAX_PER_WINDOW {
            let retry = window
                .started_at
                .saturating_add(FEEDBACK_WINDOW_SECS)
                .saturating_sub(now)
                .max(1);
            return Err(retry as u64);
        }
        window.count = window.count.saturating_add(1);
        Ok(())
    }

    fn cleanup(&mut self, now: i64) {
        if self.windows.len() < 512 {
            return;
        }
        self.windows
            .retain(|_, window| now.saturating_sub(window.started_at) < FEEDBACK_WINDOW_SECS);
    }
}

// --------------------------------------------------------------- web state

/// Web panel state: the shared panel store, the permission-checked service and
/// the in-memory sign-in and feedback limiters. It holds no desktop UI objects.
pub struct PanelWeb {
    store: Arc<dyn PanelStore>,
    service: PanelService,
    limiter: Mutex<AuthLimiter>,
    feedback_limiter: Mutex<FeedbackLimiter>,
    feedback_endpoint: String,
    session_ttl_secs: i64,
}

impl PanelWeb {
    pub fn new(store: Arc<dyn PanelStore>, nodes: Arc<dyn ServerNodes>) -> Self {
        let service = PanelService::new(Arc::clone(&store), nodes);
        Self {
            store,
            service,
            limiter: Mutex::new(AuthLimiter::default()),
            feedback_limiter: Mutex::new(FeedbackLimiter::default()),
            feedback_endpoint: feedback::FEEDBACK_URL.to_string(),
            session_ttl_secs: SESSION_TTL_SECS,
        }
    }

    /// Points the feedback relay at another site endpoint. Production keeps the
    /// public Crafthost feedback route; tests use a loopback stub.
    pub fn with_feedback_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.feedback_endpoint = endpoint.into();
        self
    }

    /// Points Modrinth search and downloads at another API base. Tests use a
    /// loopback stub; production keeps the public Modrinth v2 API.
    pub fn with_modrinth_base(mut self, base: impl Into<String>) -> Self {
        self.service = self.service.clone().with_modrinth_base(base);
        self
    }

    /// Points the update check at another release manifest. Tests use a
    /// loopback stub; production keeps the public Crafthost manifest.
    pub fn with_update_manifest(mut self, url: impl Into<String>) -> Self {
        self.service = self.service.clone().with_update_manifest(url);
        self
    }

    /// Uses the panel data folder for the shared installed-content records.
    pub fn with_data_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.service = self.service.clone().with_data_dir(dir);
        self
    }

    /// Replaces the Mojang face lookup used for player heads. Tests use a
    /// fixed face to stay offline.
    pub fn with_face_fetcher(mut self, fetcher: crate::player_skin::SkinFetcher) -> Self {
        self.service = self.service.clone().with_face_fetcher(fetcher);
        self
    }

    /// Starts the pairing gateway on loopback with a free port in tests.
    pub fn with_pairing_loopback(mut self) -> Self {
        self.service = self.service.clone().with_pairing_loopback();
        self
    }

    /// Uses a fixed Minecraft version list for the switch dialog in tests.
    pub fn with_switch_versions(mut self, versions: Vec<crate::minecraft::VersionEntry>) -> Self {
        self.service = self.service.clone().with_switch_versions(versions);
        self
    }

    pub fn store(&self) -> Arc<dyn PanelStore> {
        Arc::clone(&self.store)
    }

    pub fn service(&self) -> &PanelService {
        &self.service
    }

    fn check_login_limit(&self, keys: &[String; 2], now: i64) -> Option<u64> {
        let mut limiter = self
            .limiter
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut longest = None;
        for key in keys {
            if let Some(retry) = limiter.retry_after(key, now) {
                longest = Some(longest.map_or(retry, |current: u64| current.max(retry)));
            }
        }
        longest
    }

    fn record_login_failure(&self, keys: &[String; 2], now: i64) {
        let mut limiter = self
            .limiter
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for key in keys {
            limiter.record_failure(key, now);
        }
    }

    fn clear_login_failures(&self, keys: &[String; 2]) {
        let mut limiter = self
            .limiter
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for key in keys {
            limiter.clear(key);
        }
    }

    fn take_feedback_slot(&self, key: &str, now: i64) -> Result<(), u64> {
        self.feedback_limiter
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take(key, now)
    }

    fn check_access_limit(&self, key: &str, now: i64) -> Option<u64> {
        self.limiter
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retry_after(key, now)
    }

    fn record_access_failure(&self, key: &str, now: i64) {
        self.limiter
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .record_failure(key, now);
    }

    fn clear_access_failures(&self, key: &str) {
        self.limiter
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear(key);
    }

    /// True when an external request presents a valid access token in its
    /// cookie or the X-Crafthost-Access-Token header.
    fn external_access_allowed(&self, request: &HttpRequest, now: i64) -> bool {
        let header = request
            .header("x-crafthost-access-token")
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let cookie = cookie_value(request, ACCESS_COOKIE);
        if header.is_none() && cookie.is_none() {
            return false;
        }
        let Ok(data) = self.store.load() else {
            return false;
        };
        header.is_some_and(|raw| access_token_matches(&data, raw, now))
            || cookie.is_some_and(|raw| access_token_matches(&data, &raw, now))
    }

    fn exchange_access_token(
        &self,
        raw: &str,
        next: &str,
        request: &HttpRequest,
        now: i64,
    ) -> HttpResponse {
        let raw = raw.trim();
        let key = format!("access|{}", client_ip_label(request));
        if let Some(retry) = self.check_access_limit(&key, now) {
            return access_gate_page(429, "Too many token attempts. Try again later", next)
                .with_header("Retry-After", retry.to_string());
        }
        if raw.is_empty() || raw.len() > 256 {
            self.record_access_failure(&key, now);
            return access_gate_page(403, "Enter the access token", next);
        }
        let Ok(data) = self.store.load() else {
            return HttpResponse::error(500, "Internal server error.");
        };
        let Some(token) = data.access_tokens.iter().find(|token| {
            token.expires_at.is_none_or(|expiry| expiry > now)
                && hash_matches(&token.token_hash, raw)
        }) else {
            self.record_access_failure(&key, now);
            return access_gate_page(403, "The access token is not valid or has expired", next);
        };
        let token_id = token.id.clone();
        let _ = self.store.update(&mut |data| {
            if let Some(token) = data
                .access_tokens
                .iter_mut()
                .find(|item| item.id == token_id)
            {
                token.last_used_at = Some(now);
            }
            Ok(())
        });
        self.clear_access_failures(&key);
        HttpResponse {
            status: 303,
            content_type: String::new(),
            headers: vec![
                (
                    "Location".to_string(),
                    safe_next_path(Some(next.to_string())),
                ),
                ("Set-Cookie".to_string(), access_cookie(raw)),
            ],
            body: Vec::new(),
        }
    }

    /// Handles the token gate page and token exchange. Loopback visitors are
    /// sent straight back to the panel.
    fn access_page(&self, request: &HttpRequest, now: i64) -> HttpResponse {
        let method = request.method.as_str();
        if method == "GET" {
            if let Ok(Some(raw)) = query_param(&request.query, "token") {
                let next = safe_next_path(query_param(&request.query, "next").ok().flatten());
                return self.exchange_access_token(&raw, &next, request, now);
            }
            if request_is_external(request) && !self.external_access_allowed(request, now) {
                return access_gate_page(403, "", "/");
            }
            return HttpResponse {
                status: 303,
                content_type: String::new(),
                headers: vec![("Location".to_string(), "/".to_string())],
                body: Vec::new(),
            };
        }
        if method != "POST" {
            return method_not_allowed("GET, POST");
        }
        let text = String::from_utf8_lossy(&request.body).into_owned();
        let (raw, next) = if request
            .header("content-type")
            .is_some_and(|value| value.to_ascii_lowercase().contains("application/json"))
        {
            let value: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
            (
                value
                    .get("token")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                safe_next_path(
                    value
                        .get("next")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                ),
            )
        } else {
            (
                form_value(&text, "token").unwrap_or_default(),
                safe_next_path(form_value(&text, "next")),
            )
        };
        self.exchange_access_token(&raw, &next, request, now)
    }

    /// Handles one request using the current wall clock.
    pub fn handle(&self, request: &HttpRequest) -> HttpResponse {
        self.handle_at(request, crate::schedule::unix_now())
    }

    /// Handles one request with an explicit Unix time. Session expiry and the
    /// sign-in rate-limit window are testable without sleeping.
    pub fn handle_at(&self, request: &HttpRequest, now: i64) -> HttpResponse {
        let response = self.route(request, now);
        with_security_headers(response)
    }

    fn route(&self, request: &HttpRequest, now: i64) -> HttpResponse {
        if request.body.len() > MAX_BODY_BYTES {
            return HttpResponse::error(413, "The request body is too large.");
        }
        let external = request_is_external(request);
        let path = request.path.as_str();
        let method = request.method.as_str();
        // Node protocol calls carry their own token or one-time pairing code
        // and no browser cookies. A node on the emulator reaches the host
        // through 10.0.2.2, which arrives on loopback with that Host header.
        if !request_host_allowed(request, external || is_node_protocol_path(path)) {
            return HttpResponse::error(403, "Invalid Host header.");
        }
        if !request_origin_allowed(request, external) {
            return HttpResponse::error(403, "Cross-origin requests are not allowed.");
        }
        if path == "/access" {
            return self.access_page(request, now);
        }
        if path == "/access.css" {
            if method != "GET" {
                return method_not_allowed("GET");
            }
            let theme = self.service.effective_panel_theme();
            return HttpResponse::text(
                200,
                "text/css; charset=utf-8",
                &themed_access_css(ACCESS_CSS, theme),
            );
        }
        if external && !is_node_protocol_path(path) && !self.external_access_allowed(request, now) {
            if path == "/api" || path.starts_with("/api/") {
                return HttpResponse::error(
                    403,
                    "Enter the panel access token to use the panel from another device.",
                );
            }
            let next = safe_next_path(Some(format!("{path}?{}", request.query)));
            return access_gate_page(403, "", &next);
        }
        if path == "/" || path == "/index.html" {
            if method != "GET" {
                return method_not_allowed("GET");
            }
            return HttpResponse::text(200, "text/html; charset=utf-8", INDEX_HTML);
        }
        if path == "/assets/panel.css" {
            if method != "GET" {
                return method_not_allowed("GET");
            }
            let theme = self.service.effective_panel_theme();
            return HttpResponse::text(
                200,
                "text/css; charset=utf-8",
                &themed_panel_css(PANEL_CSS, theme),
            );
        }
        if path == "/assets/panel.js" {
            if method != "GET" {
                return method_not_allowed("GET");
            }
            return HttpResponse::text(200, "text/javascript; charset=utf-8", PANEL_JS);
        }
        if path == "/assets/hero.jpg" {
            if method != "GET" {
                return method_not_allowed("GET");
            }
            return HttpResponse {
                status: 200,
                content_type: "image/jpeg".to_string(),
                headers: Vec::new(),
                body: PANEL_HERO.to_vec(),
            };
        }
        if path == "/favicon.ico" {
            if method != "GET" {
                return method_not_allowed("GET");
            }
            return HttpResponse {
                status: 204,
                content_type: "image/x-icon".to_string(),
                headers: Vec::new(),
                body: Vec::new(),
            };
        }
        if path == "/auto-login" {
            if method != "GET" {
                return method_not_allowed("GET");
            }
            return self.auto_login(request, now);
        }
        if path == "/api" || path.starts_with("/api/") {
            return self
                .route_api(request, now)
                .unwrap_or_else(|error| HttpResponse::error(error.status(), error.message()));
        }
        HttpResponse::error(404, "Not found.")
    }

    fn route_api(&self, request: &HttpRequest, now: i64) -> Result<HttpResponse, PanelError> {
        let method = request.method.as_str();
        match request.path.as_str() {
            crate::node::NODE_PAIR_PATH => {
                if method != "POST" {
                    return Ok(method_not_allowed("POST"));
                }
                let body: crate::node::PairNodeRequest = parse_json_body(request)?;
                let response = self.service.pair_node(&body, now)?;
                return Ok(HttpResponse::json(200, &response));
            }
            crate::node::NODE_REGISTER_PATH => {
                if method != "POST" {
                    return Ok(method_not_allowed("POST"));
                }
                let body: crate::node::NodeRegisterRequest = parse_json_body(request)?;
                let response = self.service.register_node(&body, now)?;
                return Ok(HttpResponse::json(200, &response));
            }
            crate::node::NODE_HEARTBEAT_PATH => {
                if method != "POST" {
                    return Ok(method_not_allowed("POST"));
                }
                let body: crate::node::NodeHeartbeatRequest = parse_json_body(request)?;
                let response = self.service.node_heartbeat(&body, now)?;
                return Ok(HttpResponse::json(200, &response));
            }
            crate::node::NODE_OFFLINE_PATH => {
                if method != "POST" {
                    return Ok(method_not_allowed("POST"));
                }
                let body: crate::node::NodeOfflineRequest = parse_json_body(request)?;
                let response = self.service.node_offline(&body, now)?;
                return Ok(HttpResponse::json(200, &response));
            }
            "/api/login" => {
                if method != "POST" {
                    return Ok(method_not_allowed("POST"));
                }
                return Ok(self.login(request, now));
            }
            "/api/session" => {
                if method != "GET" {
                    return Ok(method_not_allowed("GET"));
                }
                return Ok(self.session_info(request, now));
            }
            "/api/logout" => {
                if method != "POST" {
                    return Ok(method_not_allowed("POST"));
                }
                return Ok(self.logout(request, now));
            }
            // Handle after sign-in and CSRF checks below like every other
            // mutating panel route.
            "/api/invites/accept" if method != "POST" => {
                return Ok(method_not_allowed("POST"));
            }
            _ => {}
        }
        if method != "GET" && method != "POST" {
            return Ok(method_not_allowed("GET, POST"));
        }
        let data = self.store.load().map_err(PanelError::Internal)?;
        let (session, user, api_key_auth) = match self.authenticated(request, &data, now) {
            Some((session, user)) => (Some(session), user, false),
            None => {
                let Some((key, user)) = self.api_key_auth(request, &data, now) else {
                    let mut response = HttpResponse::error(401, "Sign in to continue.");
                    if cookie_value(request, SESSION_COOKIE).is_some() {
                        response = response.with_header("Set-Cookie", clear_cookie());
                    }
                    return Ok(response);
                };
                self.store
                    .update(&mut |data| {
                        if let Some(entry) = data.api_keys.iter_mut().find(|item| item.id == key.id)
                        {
                            entry.last_used_at = Some(now);
                        }
                        Ok(())
                    })
                    .ok();
                (None, user, true)
            }
        };
        if method == "POST" {
            if api_key_auth {
                return Ok(HttpResponse::error(403, "API keys can only read data."));
            }
            let Some(session) = &session else {
                return Ok(HttpResponse::error(401, "Sign in to continue."));
            };
            if !csrf_matches(session, request) {
                return Ok(HttpResponse::error(403, "Invalid CSRF token."));
            }
        }
        if session.is_some() && user.needs_password_change() && request.path != "/api/account" {
            return Ok(HttpResponse::error(
                403,
                "Change your password before using the rest of the panel.",
            ));
        }
        if request.path == "/api/invites/accept" {
            let body: AcceptInviteBody = parse_json_body(request)?;
            let view = self.service.accept_invite(&user.id, &body.code)?;
            return Ok(HttpResponse::json(200, &view));
        }
        if request.path == "/api/accounts" {
            return match method {
                "GET" => {
                    let accounts = self.service.list_accounts(&user.id)?;
                    Ok(HttpResponse::json(
                        200,
                        &json!({ "accounts": accounts, "roles": role_help() }),
                    ))
                }
                "POST" => {
                    let body: CreateAccountBody = parse_json_body(request)?;
                    let role = parse_role(&body.role)?;
                    let account = self.service.create_account(
                        &user.id,
                        &body.username,
                        role,
                        &body.password,
                    )?;
                    Ok(HttpResponse::json(
                        201,
                        &json!({ "ok": true, "account": account }),
                    ))
                }
                _ => Ok(method_not_allowed("GET, POST")),
            };
        }
        if request.path == "/api/accounts/role" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: AccountRoleBody = parse_json_body(request)?;
            let role = parse_role(&body.role)?;
            let account = self.service.set_account_role(&user.id, &body.id, role)?;
            return Ok(HttpResponse::json(
                200,
                &json!({ "ok": true, "account": account }),
            ));
        }
        if request.path == "/api/accounts/rename" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: AccountRenameBody = parse_json_body(request)?;
            let account = self
                .service
                .rename_account(&user.id, &body.id, &body.username)?;
            return Ok(HttpResponse::json(
                200,
                &json!({ "ok": true, "account": account }),
            ));
        }
        if request.path == "/api/accounts/password" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: AccountPasswordBody = parse_json_body(request)?;
            let account =
                self.service
                    .reset_account_password(&user.id, &body.id, &body.password)?;
            return Ok(HttpResponse::json(
                200,
                &json!({ "ok": true, "account": account }),
            ));
        }
        if request.path == "/api/accounts/delete" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: AccountDeleteBody = parse_json_body(request)?;
            self.service.delete_account(&user.id, &body.id)?;
            return Ok(HttpResponse::json(200, &json!({ "ok": true })));
        }
        if request.path == "/api/accounts/disable" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: AccountStateBody = parse_json_body(request)?;
            let account = self
                .service
                .set_account_enabled(&user.id, &body.id, !body.disabled)?;
            return Ok(HttpResponse::json(
                200,
                &json!({ "ok": true, "account": account }),
            ));
        }
        if request.path == "/api/keys" {
            return match method {
                "GET" => {
                    let keys = self.service.list_api_keys(&user.id)?;
                    Ok(HttpResponse::json(200, &json!({ "keys": keys })))
                }
                "POST" => {
                    let body: ApiKeyCreateBody = parse_json_body(request)?;
                    let (key, token) =
                        self.service
                            .create_api_key(&user.id, &body.label, body.expires_at, now)?;
                    Ok(HttpResponse::json(
                        201,
                        &json!({ "ok": true, "key": key, "token": token }),
                    ))
                }
                _ => Ok(method_not_allowed("GET, POST")),
            };
        }
        if request.path == "/api/keys/revoke" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: ApiKeyRevokeBody = parse_json_body(request)?;
            self.service.revoke_api_key(&user.id, &body.id)?;
            return Ok(HttpResponse::json(200, &json!({ "ok": true })));
        }
        if request.path == "/api/access" {
            if method != "GET" {
                return Ok(method_not_allowed("GET"));
            }
            let tokens = self.service.list_access_tokens(&user.id)?;
            return Ok(HttpResponse::json(
                200,
                &json!({ "tokens": tokens, "loopback_only": false }),
            ));
        }
        if request.path == "/api/access/token" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: AccessTokenCreateBody = parse_json_body(request)?;
            let (token, raw) =
                self.service
                    .create_access_token(&user.id, &body.label, body.expires_at, now)?;
            return Ok(HttpResponse::json(
                201,
                &json!({ "ok": true, "token": token, "raw": raw }),
            ));
        }
        if request.path == "/api/access/revoke" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: AccessTokenRevokeBody = parse_json_body(request)?;
            self.service.revoke_access_token(&user.id, &body.id)?;
            return Ok(HttpResponse::json(200, &json!({ "ok": true })));
        }
        if request.path == "/api/sessions" {
            if method != "GET" {
                return Ok(method_not_allowed("GET"));
            }
            let current_id = session
                .as_ref()
                .map(|session| session.public_id())
                .unwrap_or_default();
            let sessions = self.service.list_sessions(&user.id, &current_id, now)?;
            return Ok(HttpResponse::json(200, &json!({ "sessions": sessions })));
        }
        if request.path == "/api/sessions/revoke" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: SessionRevokeBody = parse_json_body(request)?;
            let current_id = session
                .as_ref()
                .map(|session| session.public_id())
                .unwrap_or_default();
            self.service
                .revoke_session(&user.id, &current_id, &body.id)?;
            return Ok(HttpResponse::json(200, &json!({ "ok": true })));
        }
        if request.path == "/api/account/totp/begin" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: TotpBeginBody = parse_json_body(request)?;
            let setup = self
                .service
                .begin_totp(&user.id, &body.current_password, now)?;
            return Ok(HttpResponse::json(
                200,
                &json!({ "ok": true, "setup": setup }),
            ));
        }
        if request.path == "/api/account/totp/enable" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: TotpCodeBody = parse_json_body(request)?;
            let (account, recovery_codes) = self.service.confirm_totp(&user.id, &body.code, now)?;
            return Ok(HttpResponse::json(
                200,
                &json!({
                    "ok": true,
                    "account": account,
                    "recovery_codes": recovery_codes,
                }),
            ));
        }
        if request.path == "/api/account/totp/disable" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: TotpDisableBody = parse_json_body(request)?;
            let account =
                self.service
                    .disable_totp(&user.id, &body.current_password, &body.code, now)?;
            return Ok(HttpResponse::json(
                200,
                &json!({ "ok": true, "account": account }),
            ));
        }
        if request.path == "/api/audit" {
            if method != "GET" {
                return Ok(method_not_allowed("GET"));
            }
            let (filter_user, filter_action, range) = parse_audit_query(&request.query)?;
            let entries = self.service.list_audit_filtered(
                &user.id,
                audit::VIEW_LIMIT,
                &filter_user,
                &filter_action,
                range,
                now,
            )?;
            return Ok(HttpResponse::json(200, &json!({ "entries": entries })));
        }
        if request.path == "/api/audit/export" {
            if method != "GET" {
                return Ok(method_not_allowed("GET"));
            }
            let (filter_user, filter_action, range) = parse_audit_query(&request.query)?;
            let entries = self.service.list_audit_filtered(
                &user.id,
                audit::VIEW_LIMIT,
                &filter_user,
                &filter_action,
                range,
                now,
            )?;
            let format = query_param(&request.query, "format")?
                .unwrap_or_else(|| "csv".to_string())
                .trim()
                .to_ascii_lowercase();
            let (body, content_type, extension) = match format.as_str() {
                "json" => (
                    audit::export_json(&entries).map_err(PanelError::Internal)?,
                    "application/json; charset=utf-8",
                    "json",
                ),
                "jsonl" => (
                    audit::export_jsonl(&entries).map_err(PanelError::Internal)?,
                    "application/x-ndjson; charset=utf-8",
                    "jsonl",
                ),
                _ => (
                    audit::export_csv(&entries),
                    "text/csv; charset=utf-8",
                    "csv",
                ),
            };
            self.service
                .log_audit_export(&user.id, extension, entries.len())?;
            return Ok(HttpResponse::text(200, content_type, &body).with_header(
                "Content-Disposition",
                format!("attachment; filename=\"crafthost-audit.{extension}\""),
            ));
        }
        if request.path == "/api/account" {
            return match method {
                "GET" => {
                    let account = self.service.own_account(&user.id)?;
                    Ok(HttpResponse::json(
                        200,
                        &json!({ "account": account, "roles": role_help() }),
                    ))
                }
                "POST" => {
                    let body: AccountUpdateBody = parse_json_body(request)?;
                    let account = self.service.update_own_account(
                        &user.id,
                        body.username.as_deref(),
                        body.current_password.as_deref(),
                        body.new_password.as_deref(),
                    )?;
                    Ok(HttpResponse::json(
                        200,
                        &json!({ "ok": true, "account": account }),
                    ))
                }
                _ => Ok(method_not_allowed("GET, POST")),
            };
        }
        if request.path == "/api/about" {
            if method != "GET" {
                return Ok(method_not_allowed("GET"));
            }
            let view = self.service.about(&user.id)?;
            return Ok(HttpResponse::json(200, &view));
        }
        if request.path == "/api/dashboard" {
            if method != "GET" {
                return Ok(method_not_allowed("GET"));
            }
            let view = self.service.dashboard(&user.id)?;
            return Ok(HttpResponse::json(200, &view));
        }
        if request.path == "/api/appearance" {
            return match method {
                "GET" => {
                    let view = self.service.appearance(&user.id)?;
                    Ok(HttpResponse::json(200, &view))
                }
                "POST" => {
                    let body: AppearanceBody = parse_json_body(request)?;
                    let change = crate::panel_service::AppearanceChange {
                        scheme: body.scheme,
                        automatic: body.automatic,
                        auto_themes: body.auto_themes,
                        theme_toggle: body.theme.map(|theme| (theme.id, theme.enabled)),
                    };
                    let view = self.service.set_appearance(&user.id, change)?;
                    Ok(HttpResponse::json(200, &view))
                }
                _ => Ok(method_not_allowed("GET, POST")),
            };
        }
        if request.path == "/api/update" {
            if method != "GET" {
                return Ok(method_not_allowed("GET"));
            }
            let view = self.service.check_update(&user.id)?;
            return Ok(HttpResponse::json(200, &view));
        }
        if request.path == "/api/update/channel" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: UpdateChannelBody = parse_json_body(request)?;
            let view = self.service.set_update_channel(&user.id, body.channel)?;
            return Ok(HttpResponse::json(200, &view));
        }
        if request.path == "/api/feedback" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            return Ok(self.submit_feedback(&user.id, request, now));
        }
        if request.path == "/api/notifications" {
            if method != "GET" {
                return Ok(method_not_allowed("GET"));
            }
            let view = self.service.notifications(&user.id)?;
            return Ok(HttpResponse::json(200, &view));
        }
        if request.path == "/api/notifications/read" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let view = self.service.mark_notifications_read(&user.id)?;
            return Ok(HttpResponse::json(200, &view));
        }
        if request.path == "/api/notifications/clear" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let view = self.service.clear_notifications(&user.id)?;
            return Ok(HttpResponse::json(200, &view));
        }
        if request.path == "/api/notifications/settings" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: crate::notify::NotificationSettings = parse_json_body(request)?;
            let saved = self.service.update_notification_settings(&user.id, body)?;
            return Ok(HttpResponse::json(200, &json!({ "settings": saved })));
        }
        if request.path == "/api/notifications/test" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            self.service.send_test_notification(&user.id)?;
            return Ok(HttpResponse::json(
                200,
                &json!({ "ok": true, "message": "Test message sent to Discord." }),
            ));
        }
        if request.path == "/api/nodes" {
            if method == "GET" {
                let nodes = self.service.list_nodes(&user.id)?;
                return Ok(HttpResponse::json(200, &json!({ "nodes": nodes })));
            }
            if method == "POST" {
                let body: NodeInputBody = parse_json_body(request)?;
                let saved = self.service.create_node(&user.id, body.into_input())?;
                return Ok(HttpResponse::json(201, &saved));
            }
            return Ok(method_not_allowed("GET, POST"));
        }
        if request.path == "/api/nodes/update" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: NodeInputBody = parse_json_body(request)?;
            let saved = self.service.update_node(&user.id, body.into_input())?;
            return Ok(HttpResponse::json(200, &saved));
        }
        if request.path == "/api/nodes/test" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: NodeTestBody = parse_json_body(request)?;
            let result = self.service.test_node_connection(&user.id, &body.node_id)?;
            return Ok(HttpResponse::json(200, &result));
        }
        if request.path == "/api/nodes/rotate" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: RotateNodeBody = parse_json_body(request)?;
            let rotated = self.service.rotate_node_token(&user.id, &body.node_id)?;
            return Ok(HttpResponse::json(200, &rotated));
        }
        if request.path == "/api/nodes/remove" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: RemoveNodeBody = parse_json_body(request)?;
            let removed = self.service.remove_node(&user.id, &body.node_id)?;
            return Ok(HttpResponse::json(200, &removed));
        }
        if request.path == "/api/nodes/disable" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: NodeStateBody = parse_json_body(request)?;
            let state = self
                .service
                .set_node_disabled(&user.id, &body.node_id, true)?;
            return Ok(HttpResponse::json(200, &state));
        }
        if request.path == "/api/nodes/enable" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: NodeStateBody = parse_json_body(request)?;
            let state = self
                .service
                .set_node_disabled(&user.id, &body.node_id, false)?;
            return Ok(HttpResponse::json(200, &state));
        }
        if request.path == "/api/nodes/reconnect" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: NodeStateBody = parse_json_body(request)?;
            let result = self.service.reconnect_node(&user.id, &body.node_id)?;
            return Ok(HttpResponse::json(200, &result));
        }
        if request.path == "/api/nodes/pairing" {
            return match method {
                "GET" => {
                    let code = self.service.pairing_code_status(&user.id, now)?;
                    Ok(HttpResponse::json(200, &code))
                }
                "POST" => {
                    let code = self.service.create_pairing_code(&user.id, now)?;
                    Ok(HttpResponse::json(200, &code))
                }
                _ => Ok(method_not_allowed("GET, POST")),
            };
        }
        if request.path == "/api/nodes/pairing/stop" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let code = self.service.stop_pairing_code(&user.id, now)?;
            return Ok(HttpResponse::json(200, &code));
        }
        if request.path == "/api/node-role" {
            if method != "GET" {
                return Ok(method_not_allowed("GET"));
            }
            let role = self.service.node_role(&user.id)?;
            return Ok(HttpResponse::json(200, &role));
        }
        if request.path == "/api/node-role/connect" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: ConnectNodeRoleBody = parse_json_body(request)?;
            let role = self
                .service
                .connect_as_node_code(&user.id, &body.code, &body.name)?;
            return Ok(HttpResponse::json(200, &role));
        }
        if request.path == "/api/node-role/connect-manual" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: ManualNodeRoleBody = parse_json_body(request)?;
            let role = self.service.connect_as_node_manual(
                &user.id,
                &body.panel_url,
                &body.token,
                &body.name,
            )?;
            return Ok(HttpResponse::json(200, &role));
        }
        if request.path == "/api/node-role/stop" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let role = self.service.stop_node_agent(&user.id)?;
            return Ok(HttpResponse::json(200, &role));
        }
        if request.path == "/api/servers/create-defaults" {
            if method != "GET" {
                return Ok(method_not_allowed("GET"));
            }
            let defaults = self.service.create_defaults(&user.id)?;
            return Ok(HttpResponse::json(200, &defaults));
        }
        if request.path == "/api/servers/preflight" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: PreflightBody = parse_json_body(request)?;
            let view = self.service.preflight_server(
                &user.id,
                PreflightInput {
                    node_id: body.node_id,
                    name: body.name,
                    software: body.software,
                    version: body.version,
                    port: body.port,
                    memory_mb: body.memory_mb,
                    folder: body.folder,
                    players: body.players,
                    accept_eula: body.accept_eula,
                },
            )?;
            return Ok(HttpResponse::json(200, &view));
        }
        if request.path == "/api/servers/preflight/java" {
            if method != "POST" {
                return Ok(method_not_allowed("POST"));
            }
            let body: JavaInstallBody = parse_json_body(request)?;
            let path =
                self.service
                    .download_java_for_preflight(&user.id, &body.node_id, body.major)?;
            return Ok(HttpResponse::json(
                200,
                &json!({ "major": body.major, "path": path }),
            ));
        }
        if request.path == "/api/servers" {
            return match method {
                "GET" => {
                    let servers = self
                        .service
                        .list_servers(&user.id)
                        .map_err(|error| PanelError::Internal(error.message().to_string()))?;
                    Ok(HttpResponse::json(200, &json!({ "servers": servers })))
                }
                "POST" => {
                    let body: ProvisionBody = parse_json_body(request)?;
                    let view = self.service.provision_server(
                        &user.id,
                        ProvisionInput {
                            node_id: body.node_id,
                            name: body.name,
                            software: body.software,
                            version: body.version,
                            port: body.port,
                            memory_mb: body.memory_mb,
                            folder: body.folder,
                            players: body.players,
                            motd: body.motd,
                            accept_eula: body.accept_eula,
                            start_after: body.start_after,
                        },
                    )?;
                    Ok(HttpResponse::json(200, &view))
                }
                _ => Ok(method_not_allowed("GET, POST")),
            };
        }
        let Some(rest) = request.path.strip_prefix("/api/servers/") else {
            return Ok(HttpResponse::error(404, "Not found."));
        };
        let mut segments = Vec::new();
        for raw in rest.split('/') {
            if raw.is_empty() {
                return Ok(HttpResponse::error(404, "Not found."));
            }
            segments.push(percent_decode(raw, false)?);
        }
        let Some(id) = segments.first().map(String::as_str) else {
            return Ok(HttpResponse::error(404, "Not found."));
        };
        let action = segments.get(1).map(String::as_str);
        let sub = segments.get(2).map(String::as_str);
        let extra = segments.len() > 3;
        if extra {
            return Ok(HttpResponse::error(404, "Not found."));
        }
        let server_id = id.to_string();
        let response = match (method, action, sub) {
            ("GET", Some("console"), None) => {
                let after = match query_param(&request.query, "after")? {
                    Some(value) if !value.is_empty() => value.parse::<u64>().map_err(|_| {
                        PanelError::BadRequest("The console cursor is not valid.".to_string())
                    })?,
                    _ => 0,
                };
                let view = self.service.console(&user.id, &server_id, after)?;
                HttpResponse::json(200, &view)
            }
            ("GET", Some("console"), Some("history")) => {
                let view = self.service.console_history(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("start"), None) => {
                let view = self.service.start_server(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("stop"), None) => {
                let view = self.service.stop_server(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("kill"), None) => {
                let view = self.service.kill_server(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("restart"), None) => {
                let view = self.service.restart_server(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("command"), None) => {
                let body: CommandBody = parse_json_body(request)?;
                let view = self
                    .service
                    .send_command(&user.id, &server_id, &body.command)?;
                HttpResponse::json(200, &view)
            }
            ("GET", Some("overview"), None) => {
                let view = self.service.server_overview(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("GET", Some("update-check"), None) => {
                let view = self.service.check_server_update(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("update"), None) => {
                let view = self.service.update_server_build(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("GET", Some("properties"), None) => {
                let view = self.service.properties(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("properties"), None) => {
                let body: PropertiesUpdate = parse_json_body(request)?;
                let view = self.service.update_properties(&user.id, &server_id, body)?;
                HttpResponse::json(200, &view)
            }
            ("GET", Some("motd"), None) => {
                let view = self.service.motd(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("motd"), None) => {
                let body: MotdBody = parse_json_body(request)?;
                let view = self.service.update_motd(&user.id, &server_id, &body.motd)?;
                HttpResponse::json(200, &view)
            }
            ("GET", Some("icon"), None) => {
                let bytes = self.service.icon(&user.id, &server_id)?;
                HttpResponse {
                    status: 200,
                    content_type: "image/png".to_string(),
                    headers: vec![("cache-control".to_string(), "no-store".to_string())],
                    body: bytes,
                }
            }
            ("POST", Some("icon"), None) => {
                let body: IconBody = parse_json_body(request)?;
                let view = self.service.update_icon(&user.id, &server_id, &body.data)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("icon"), Some("remove")) => {
                let view = self.service.remove_icon(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("name"), None) => {
                let body: ServerNameBody = parse_json_body(request)?;
                let view = self
                    .service
                    .update_server_name(&user.id, &server_id, &body.name)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("move"), None) => {
                let body: crate::panel_service::MoveServerInput = parse_json_body(request)?;
                let view = self
                    .service
                    .move_server_to_node(&user.id, &server_id, body)?;
                HttpResponse::json(200, &view)
            }
            ("GET", Some("startup"), None) => {
                let view = self.service.startup(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("startup"), None) => {
                let body: StartupUpdate = parse_json_body(request)?;
                let view = self.service.update_startup(&user.id, &server_id, body)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("java"), Some("install")) => {
                let body: InstallJavaBody = parse_json_body(request)?;
                let view = self
                    .service
                    .install_java(&user.id, &server_id, body.major)?;
                HttpResponse::json(200, &view)
            }
            ("GET", Some("players"), None) => {
                let view = self.service.players(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("GET", Some("players"), Some("head")) => {
                let name = query_param(&request.query, "name")?.unwrap_or_default();
                let png = self.service.player_head(&user.id, &server_id, &name)?;
                HttpResponse {
                    status: 200,
                    content_type: "image/png".to_string(),
                    headers: vec![(
                        "cache-control".to_string(),
                        "private, max-age=3600".to_string(),
                    )],
                    body: png,
                }
            }
            ("POST", Some("players"), None) => {
                let body: PlayerListBody = parse_json_body(request)?;
                let view = self.service.update_player_list(
                    &user.id,
                    &server_id,
                    &body.list,
                    &body.action,
                    &body.name,
                    &body.reason,
                    body.level,
                )?;
                HttpResponse::json(200, &view)
            }
            ("GET", Some("mods"), None) => {
                let folder = query_param(&request.query, "folder")?;
                let view = self.service.mods(&user.id, &server_id, folder.as_deref())?;
                HttpResponse::json(200, &view)
            }
            ("GET", Some("mods"), Some("updates")) => {
                let view = self.service.mod_updates(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("GET", Some("content-warnings"), None) => {
                let view = self.service.content_warnings(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("mods"), Some("toggle")) => {
                let body: ModToggleBody = parse_json_body(request)?;
                let view = self.service.set_mod_enabled(
                    &user.id,
                    &server_id,
                    &body.folder,
                    &body.name,
                    body.enabled,
                )?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("mods"), Some("delete")) => {
                let body: ModDeleteBody = parse_json_body(request)?;
                let view =
                    self.service
                        .delete_mod(&user.id, &server_id, &body.folder, &body.name)?;
                HttpResponse::json(200, &view)
            }
            ("GET", Some("modrinth"), Some("search")) => {
                let kind = query_param(&request.query, "kind")?;
                let query = query_param(&request.query, "query")?.unwrap_or_default();
                let sort = query_param(&request.query, "sort")?.unwrap_or_default();
                let offset = match query_param(&request.query, "offset")? {
                    Some(value) if !value.is_empty() => value.parse::<usize>().map_err(|_| {
                        PanelError::BadRequest("The search offset is not valid.".to_string())
                    })?,
                    _ => 0,
                };
                let view = self.service.search_modrinth(
                    &user.id,
                    &server_id,
                    kind.as_deref(),
                    &query,
                    &sort,
                    offset,
                )?;
                HttpResponse::json(200, &view)
            }
            ("GET", Some("modrinth"), Some("versions")) => {
                let kind = query_param(&request.query, "kind")?;
                let slug = query_param(&request.query, "slug")?.unwrap_or_default();
                let view =
                    self.service
                        .modrinth_versions(&user.id, &server_id, kind.as_deref(), &slug)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("modrinth"), Some("install")) => {
                let body: ModrinthInstallBody = parse_json_body(request)?;
                let kind = if body.kind.trim().is_empty() {
                    None
                } else {
                    Some(body.kind.as_str())
                };
                let view = self.service.install_modrinth(
                    &user.id,
                    &server_id,
                    kind,
                    &body.slug,
                    &body.version_id,
                    body.overwrite,
                    body.install_dependencies,
                )?;
                HttpResponse::json(200, &json!({ "ok": true, "installed": view }))
            }
            ("GET", Some("worlds"), None) => {
                let view = self.service.worlds(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("worlds"), Some("switch")) => {
                let body: SwitchWorldBody = parse_json_body(request)?;
                let view = self
                    .service
                    .switch_world(&user.id, &server_id, &body.level_name)?;
                HttpResponse::json(200, &view)
            }
            ("GET", Some("switch"), None) => {
                let software = query_param(&request.query, "software")?;
                let version = query_param(&request.query, "version")?;
                let view = self.service.switch_options(
                    &user.id,
                    &server_id,
                    software.as_deref(),
                    version.as_deref(),
                )?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("switch"), None) => {
                let body: SwitchBody = parse_json_body(request)?;
                let view = self.service.switch_server(
                    &user.id,
                    &server_id,
                    crate::panel_service::SwitchInput {
                        software: body.software,
                        version: body.version,
                        accept_loader_replacement: body.accept_loader_replacement,
                        accept_downgrade: body.accept_downgrade,
                    },
                )?;
                HttpResponse::json(200, &view)
            }
            ("GET", Some("schedules"), None) => {
                let view = self.service.schedules(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("schedules"), None) => {
                let body: ServerSchedules = parse_json_body(request)?;
                let view = self.service.update_schedules(&user.id, &server_id, body)?;
                HttpResponse::json(200, &view)
            }
            ("GET", Some("tasks"), None) => {
                let view = self.service.tasks(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("tasks"), None) => {
                let body: TasksBody = parse_json_body(request)?;
                let view = self.service.update_tasks(
                    &user.id,
                    &server_id,
                    crate::panel_service::TasksUpdate { tasks: body.tasks },
                )?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("tasks"), Some("run")) => {
                let body: TaskRunBody = parse_json_body(request)?;
                let run = self
                    .service
                    .run_task_now(&user.id, &server_id, body.task_id)?;
                HttpResponse::json(200, &json!({ "ok": true, "run": run }))
            }
            ("GET", Some("join"), None) => {
                let view = self.service.join_info(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("files"), Some("mkdir")) => {
                let body: FolderCreateBody = parse_json_body(request)?;
                let path = self
                    .service
                    .create_folder(&user.id, &server_id, &body.path, &body.name)?;
                HttpResponse::json(200, &json!({ "ok": true, "path": path }))
            }
            ("POST", Some("files"), Some("rename")) => {
                let body: RenameEntryBody = parse_json_body(request)?;
                let path = self
                    .service
                    .rename_entry(&user.id, &server_id, &body.path, &body.name)?;
                HttpResponse::json(200, &json!({ "ok": true, "path": path }))
            }
            ("POST", Some("files"), Some("delete")) => {
                let body: DeleteEntryBody = parse_json_body(request)?;
                self.service.delete_entry(
                    &user.id,
                    &server_id,
                    &body.path,
                    body.props_hash.as_deref(),
                )?;
                HttpResponse::json(200, &json!({ "ok": true }))
            }
            ("POST", Some("files"), Some("install")) => {
                let body: InstallFileBody = parse_json_body(request)?;
                let view = self.service.install_file(
                    &user.id,
                    &server_id,
                    &body.source,
                    &body.destination,
                    body.overwrite,
                )?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("files"), Some("extract")) => {
                let body: ExtractZipBody = parse_json_body(request)?;
                let view = self.service.extract_zip(
                    &user.id,
                    &server_id,
                    &body.path,
                    &body.destination,
                )?;
                HttpResponse::json(200, &json!({ "ok": true, "extracted": view }))
            }
            ("GET", Some("files"), None) => {
                let path = query_param(&request.query, "path")?.unwrap_or_default();
                let entries = self.service.list_files(&user.id, &server_id, &path)?;
                HttpResponse::json(200, &json!({ "path": path, "entries": entries }))
            }
            ("GET", Some("file"), None) => {
                let path = query_param(&request.query, "path")?.unwrap_or_default();
                let file = self.service.read_file(&user.id, &server_id, &path)?;
                HttpResponse::json(200, &file)
            }
            ("POST", Some("file"), None) => {
                let body: WriteFileBody = parse_json_body(request)?;
                let expected = match body.expected {
                    Some(expected) => expected,
                    None => {
                        self.service
                            .read_file(&user.id, &server_id, &body.path)?
                            .text
                    }
                };
                let file = self.service.write_file(
                    &user.id,
                    &server_id,
                    &body.path,
                    &expected,
                    &body.text,
                    body.props_hash.as_deref(),
                )?;
                HttpResponse::json(200, &file)
            }
            ("GET", Some("file"), Some("download")) => {
                let path = query_param(&request.query, "path")?.unwrap_or_default();
                let offset = match query_param(&request.query, "offset")? {
                    Some(value) if !value.is_empty() => value.parse::<u64>().map_err(|_| {
                        PanelError::BadRequest("The download offset is not valid.".to_string())
                    })?,
                    _ => 0,
                };
                let max = match query_param(&request.query, "max")? {
                    Some(value) if !value.is_empty() => value.parse::<u32>().map_err(|_| {
                        PanelError::BadRequest("The download chunk size is not valid.".to_string())
                    })?,
                    _ => 0,
                };
                let chunk = self
                    .service
                    .download_file(&user.id, &server_id, &path, offset, max)?;
                HttpResponse::json(200, &chunk)
            }
            ("POST", Some("file"), Some("upload")) => {
                let body: UploadFileBody = parse_json_body(request)?;
                let uploaded = self.service.upload_file(
                    &user.id,
                    &server_id,
                    &body.path,
                    &body.upload_id,
                    body.offset,
                    body.total,
                    &body.data,
                    body.last,
                )?;
                HttpResponse::json(200, &uploaded)
            }
            ("GET", Some("backups"), None) => {
                let backups = self.service.list_backups(&user.id, &server_id)?;
                HttpResponse::json(200, &json!({ "backups": backups }))
            }
            ("POST", Some("backups"), None) | ("POST", Some("backups"), Some("create")) => {
                if !request.body.is_empty() {
                    let _: Value = parse_json_body(request)?;
                }
                let backup = self.service.create_backup(&user.id, &server_id)?;
                HttpResponse::json(200, &backup)
            }
            ("POST", Some("backups"), Some("delete")) => {
                let body: DeleteBackupBody = parse_json_body(request)?;
                self.service
                    .delete_backup(&user.id, &server_id, &body.name)?;
                HttpResponse::json(200, &json!({ "ok": true }))
            }
            ("POST", Some("backups"), Some("restore")) => {
                let body: RestoreBackupBody = parse_json_body(request)?;
                let view = self
                    .service
                    .restore_backup(&user.id, &server_id, &body.name)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("backups"), Some("prune")) => {
                let body: PruneBackupsBody = parse_json_body(request)?;
                let view = self
                    .service
                    .prune_backups(&user.id, &server_id, body.keep, body.days)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("world-download"), None) => {
                if !request.body.is_empty() {
                    let _: Value = parse_json_body(request)?;
                }
                let view = self.service.start_world_download(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("GET", Some("world-download"), None) => {
                let name = query_param(&request.query, "name")?.unwrap_or_default();
                let offset = match query_param(&request.query, "offset")? {
                    Some(value) if !value.is_empty() => value.parse::<u64>().map_err(|_| {
                        PanelError::BadRequest("The download offset is not valid.".to_string())
                    })?,
                    _ => 0,
                };
                let max = match query_param(&request.query, "max")? {
                    Some(value) if !value.is_empty() => value.parse::<u32>().map_err(|_| {
                        PanelError::BadRequest("The download chunk size is not valid.".to_string())
                    })?,
                    _ => 0,
                };
                let chunk = self
                    .service
                    .download_world(&user.id, &server_id, &name, offset, max)?;
                HttpResponse::json(200, &chunk)
            }
            ("POST", Some("world-download"), Some("finish")) => {
                let body: WorldDownloadFinishBody = parse_json_body(request)?;
                self.service
                    .finish_world_download(&user.id, &server_id, &body.name)?;
                HttpResponse::json(200, &json!({ "ok": true }))
            }
            ("GET", Some("backups"), Some("download")) => {
                let name = query_param(&request.query, "name")?.unwrap_or_default();
                let offset = match query_param(&request.query, "offset")? {
                    Some(value) if !value.is_empty() => value.parse::<u64>().map_err(|_| {
                        PanelError::BadRequest("The download offset is not valid.".to_string())
                    })?,
                    _ => 0,
                };
                let max = match query_param(&request.query, "max")? {
                    Some(value) if !value.is_empty() => value.parse::<u32>().map_err(|_| {
                        PanelError::BadRequest("The download chunk size is not valid.".to_string())
                    })?,
                    _ => 0,
                };
                let chunk = self
                    .service
                    .download_backup(&user.id, &server_id, &name, offset, max)?;
                HttpResponse::json(200, &chunk)
            }
            ("POST", Some("eula"), None) => {
                let view = self.service.accept_eula(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("delete"), None) => {
                let body: DeleteServerBody = parse_json_body(request)?;
                self.service
                    .delete_server(&user.id, &server_id, body.keep_files)?;
                HttpResponse::json(200, &json!({ "ok": true }))
            }
            ("GET", Some("members"), None) => {
                let view = self.service.members(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("members"), Some("invite")) => {
                let body: InviteMemberBody = parse_json_body(request)?;
                let role = parse_server_role(&body.role)?;
                let view = self.service.invite_member(
                    &user.id,
                    &server_id,
                    &body.username,
                    role,
                    body.expires_in_minutes,
                )?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("members"), Some("role")) => {
                let body: MemberRoleBody = parse_json_body(request)?;
                let role = parse_server_role(&body.role)?;
                let view =
                    self.service
                        .set_member_role(&user.id, &server_id, &body.user_id, role)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("members"), Some("remove")) => {
                let body: ShareRemoveBody = parse_json_body(request)?;
                let view = self
                    .service
                    .remove_member(&user.id, &server_id, &body.user_id)?;
                HttpResponse::json(200, &view)
            }
            ("GET", Some("sharing"), None) => {
                let view = self.service.server_sharing(&user.id, &server_id)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("sharing"), None) => {
                let body: ShareBody = parse_json_body(request)?;
                let access = parse_share_level(&body.access)?;
                let view =
                    self.service
                        .set_server_share(&user.id, &server_id, &body.user_id, access)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("sharing"), Some("remove")) => {
                let body: ShareRemoveBody = parse_json_body(request)?;
                let view = self
                    .service
                    .remove_server_share(&user.id, &server_id, &body.user_id)?;
                HttpResponse::json(200, &view)
            }
            ("POST", Some("owner"), None) => {
                let body: OwnerBody = parse_json_body(request)?;
                let view =
                    self.service
                        .transfer_server_ownership(&user.id, &server_id, &body.user_id)?;
                HttpResponse::json(200, &view)
            }
            ("GET", Some("start"), None)
            | ("GET", Some("stop"), None)
            | ("GET", Some("restart"), None)
            | ("GET", Some("kill"), None) => method_not_allowed("POST"),
            ("GET", Some("backups"), Some("delete")) => method_not_allowed("POST"),
            ("GET", Some("backups"), Some("create")) => method_not_allowed("POST"),
            ("GET", Some("backups"), Some("restore")) => method_not_allowed("POST"),
            ("GET", Some("backups"), Some("prune")) => method_not_allowed("POST"),
            ("GET", Some("world-download"), Some("finish")) => method_not_allowed("POST"),
            ("POST", Some("backups"), Some("download")) => method_not_allowed("GET"),
            ("GET", Some("delete"), None)
            | ("GET", Some("eula"), None)
            | ("GET", Some("sharing"), Some("remove"))
            | ("GET", Some("members"), Some("invite"))
            | ("GET", Some("members"), Some("role"))
            | ("GET", Some("members"), Some("remove"))
            | ("GET", Some("owner"), None)
            | ("GET", Some("name"), None)
            | ("GET", Some("mods"), Some("toggle"))
            | ("GET", Some("mods"), Some("delete"))
            | ("GET", Some("tasks"), Some("run"))
            | ("GET", Some("modrinth"), Some("install")) => method_not_allowed("POST"),
            ("POST", Some("modrinth"), Some("search"))
            | ("POST", Some("modrinth"), Some("versions"))
            | ("POST", Some("mods"), Some("updates")) => method_not_allowed("GET"),
            ("POST", Some("file"), Some("download")) => method_not_allowed("GET"),
            ("GET", Some("file"), Some("upload")) => method_not_allowed("POST"),
            ("POST", Some("console"), None)
            | ("POST", Some("console"), Some("history"))
            | ("POST", Some("players"), Some("head"))
            | ("POST", Some("files"), None)
            | ("GET", Some("file"), Some(_)) => method_not_allowed("GET"),
            _ => HttpResponse::error(404, "Not found."),
        };
        Ok(response)
    }

    fn submit_feedback(&self, user_id: &str, request: &HttpRequest, now: i64) -> HttpResponse {
        let draft = match feedback_draft(request) {
            Ok(draft) => draft,
            Err(error) => return HttpResponse::error(error.status(), error.message()),
        };
        if let Err(retry) = self.take_feedback_slot(user_id, now) {
            return HttpResponse::error(
                429,
                "Too many messages from this account. Try again in an hour.",
            )
            .with_header("Retry-After", retry.to_string());
        }
        match feedback::submit(&self.feedback_endpoint, &draft) {
            Ok(_) => HttpResponse::json(201, &json!({ "ok": true })),
            Err(error) => HttpResponse::error(502, error),
        }
    }

    fn authenticated(
        &self,
        request: &HttpRequest,
        data: &PanelData,
        now: i64,
    ) -> Option<(WebSession, crate::users::UserAccount)> {
        let raw = cookie_value(request, SESSION_COOKIE)?;
        let session = data
            .web_sessions
            .iter()
            .find(|session| session.expires_at > now && hash_matches(&session.token_hash, &raw))?
            .clone();
        let user = data
            .users
            .iter()
            .find(|user| user.id == session.user_id && user.is_enabled())?
            .clone();
        Some((session, user))
    }

    /// Resolves a read-only API key from `Authorization: Bearer` or
    /// `X-API-Key`. Keys are compared by hash only; disabled accounts fail.
    fn api_key_auth(
        &self,
        request: &HttpRequest,
        data: &PanelData,
        now: i64,
    ) -> Option<(crate::panel::ApiKey, crate::users::UserAccount)> {
        let raw = if let Some(value) = request.header("Authorization") {
            value
                .strip_prefix("Bearer ")
                .or_else(|| value.strip_prefix("bearer "))?
                .trim()
        } else {
            request.header("X-API-Key")?.trim()
        };
        if raw.is_empty() || raw.len() > 256 {
            return None;
        }
        let key = data
            .api_keys
            .iter()
            .find(|key| {
                hash_matches(&key.token_hash, raw)
                    && key.expires_at.is_none_or(|expiry| expiry > now)
            })?
            .clone();
        let user = data
            .users
            .iter()
            .find(|user| user.id == key.user_id && user.is_enabled())?
            .clone();
        Some((key, user))
    }

    fn login(&self, request: &HttpRequest, now: i64) -> HttpResponse {
        if request.body.len() > MAX_LOGIN_BODY_BYTES {
            return HttpResponse::error(413, "The request body is too large.");
        }
        let body: LoginBody = match parse_json_body(request) {
            Ok(body) => body,
            Err(error) => return HttpResponse::error(error.status(), error.message()),
        };
        let username = body.username.trim();
        let keys = login_keys(request, username);
        if let Some(retry) = self.check_login_limit(&keys, now) {
            return HttpResponse::error(429, "Too many sign-in attempts. Try again later.")
                .with_header("Retry-After", retry.to_string());
        }
        if username.is_empty() || username.len() > 128 || body.password.len() > 1024 {
            self.record_login_failure(&keys, now);
            return HttpResponse::error(401, "Invalid user name or password.");
        }
        let data = match self.store.load() {
            Ok(data) => data,
            Err(error) => return HttpResponse::error(500, error),
        };
        let Some(user) = data
            .users
            .iter()
            .find(|user| user.username.eq_ignore_ascii_case(username))
        else {
            self.record_login_failure(&keys, now);
            return HttpResponse::error(401, "Invalid user name or password.");
        };
        if !user.has_password() {
            self.record_login_failure(&keys, now);
            return HttpResponse::error(401, "Invalid user name or password.");
        }
        if !crate::users::verify_password(&user.password_hash, &body.password) {
            self.record_login_failure(&keys, now);
            return HttpResponse::error(401, "Invalid user name or password.");
        }
        if !user.is_enabled() {
            self.record_login_failure(&keys, now);
            return HttpResponse::error(401, "Invalid user name or password.");
        }
        let mut recovery_hash: Option<String> = None;
        if user.has_totp() {
            let code = body.code.trim();
            if code.is_empty() {
                self.record_login_failure(&keys, now);
                return HttpResponse::error(
                    401,
                    "Enter the six-digit code from your authenticator app.",
                );
            }
            if !crate::totp::verify(&user.totp_secret, code, now) {
                let matched = user
                    .recovery_code_hashes
                    .iter()
                    .find(|stored| hash_matches(stored, &code.to_ascii_uppercase()))
                    .cloned();
                if let Some(stored) = matched {
                    recovery_hash = Some(stored);
                } else {
                    self.record_login_failure(&keys, now);
                    return HttpResponse::error(401, "Invalid two-factor code.");
                }
            }
        }

        let previous_session = cookie_value(request, SESSION_COOKIE).map(|raw| hash_token(&raw));
        let raw_token = generate();
        let csrf_token = generate();
        let token_hash = hash_token(&raw_token);
        let expires_at = now.saturating_add(self.session_ttl_secs);
        let user_id = user.id.clone();
        let csrf_for_session = csrf_token.clone();
        let update = self.store.update(&mut |data| {
            if let Some(recovery) = recovery_hash.as_deref() {
                let Some(current) = data.users.iter_mut().find(|user| user.id == user_id) else {
                    return Err("That account no longer exists.".to_string());
                };
                let Some(index) = current
                    .recovery_code_hashes
                    .iter()
                    .position(|stored| stored == recovery)
                else {
                    return Err("invalid recovery code".to_string());
                };
                current.recovery_code_hashes.remove(index);
            }
            let Some(current) = data.users.iter().find(|user| user.id == user_id) else {
                return Err("That account no longer exists.".to_string());
            };
            data.web_sessions.retain(|session| session.expires_at > now);
            // Session fixation protection: discard any session presented with
            // the login request before issuing the fresh token and CSRF token.
            if let Some(previous) = previous_session.as_deref() {
                data.web_sessions
                    .retain(|session| session.token_hash != previous);
            }
            let mut for_user: Vec<(String, i64)> = data
                .web_sessions
                .iter()
                .filter(|session| session.user_id == user_id)
                .map(|session| (session.token_hash.clone(), session.created_at))
                .collect();
            while for_user.len() >= MAX_SESSIONS_PER_USER {
                let Some((oldest, _)) = for_user
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, (_, created))| *created)
                    .map(|(_, item)| item.clone())
                else {
                    break;
                };
                data.web_sessions
                    .retain(|session| session.token_hash != oldest);
                for_user.retain(|(hash, _)| hash != &oldest);
            }
            data.web_sessions.push(WebSession {
                id: format!("sess-{}", generate()),
                token_hash: token_hash.clone(),
                csrf_token: csrf_for_session.clone(),
                user_id: user_id.clone(),
                created_at: now,
                expires_at,
                ip: client_ip_label(request),
                user_agent: client_user_agent(request),
                last_seen_at: now,
                via: "Password sign-in".to_string(),
            });
            data.audit.push(AuditEntry::new(
                current.username.clone(),
                current.id.clone(),
                audit::action::SIGN_IN,
                current.username.clone(),
                "Web panel sign-in",
            ));
            Ok(())
        });
        if let Err(error) = update {
            if error == "invalid recovery code" {
                self.record_login_failure(&keys, now);
                return HttpResponse::error(401, "Invalid two-factor code.");
            }
            return HttpResponse::error(500, error);
        }
        self.clear_login_failures(&keys);
        HttpResponse::json(
            200,
            &json!({
                "ok": true,
                "user": user_json(user),
                "csrf_token": csrf_token,
                "expires_at": expires_at,
            }),
        )
        .with_header(
            "Set-Cookie",
            session_cookie(&raw_token, self.session_ttl_secs),
        )
    }

    /// Consumes a one-time desktop sign-in token and creates a normal web
    /// session. The token is removed atomically, so a second use fails even if
    /// two requests arrive together. Expired and unknown tokens get the same
    /// 401 page. The session, CSRF token, rate limits and audit log stay the
    /// same as for a password sign-in.
    fn auto_login(&self, request: &HttpRequest, now: i64) -> HttpResponse {
        let raw = match query_param(&request.query, "token") {
            Ok(Some(value)) => value,
            _ => return invalid_auto_login(),
        };
        let next = safe_next_path(query_param(&request.query, "next").ok().flatten());
        if raw.is_empty() || raw.len() > 256 {
            return invalid_auto_login();
        }
        let mut user_id: Option<String> = None;
        let consumed = self.store.update(&mut |data| {
            data.auto_login_tokens
                .retain(|token| token.expires_at > now);
            let Some(index) = data
                .auto_login_tokens
                .iter()
                .position(|token| hash_matches(&token.token_hash, &raw))
            else {
                return Err("invalid auto-login token".to_string());
            };
            let token = data.auto_login_tokens.remove(index);
            if token.expires_at <= now
                || !data
                    .users
                    .iter()
                    .any(|user| user.id == token.user_id && user.is_enabled())
            {
                return Err("invalid auto-login token".to_string());
            }
            user_id = Some(token.user_id);
            Ok(())
        });
        let Some(user_id) = user_id else {
            return invalid_auto_login();
        };
        if consumed.is_err() {
            return invalid_auto_login();
        }
        let previous_session = cookie_value(request, SESSION_COOKIE).map(|raw| hash_token(&raw));
        let raw_session = generate();
        let token_hash = hash_token(&raw_session);
        let csrf = generate();
        let expires_at = now.saturating_add(self.session_ttl_secs);
        let update = self.store.update(&mut |data| {
            let Some(current) = data.users.iter().find(|user| user.id == user_id).cloned() else {
                return Err("That account no longer exists.".to_string());
            };
            data.web_sessions.retain(|session| session.expires_at > now);
            if let Some(previous) = previous_session.as_deref() {
                data.web_sessions
                    .retain(|session| session.token_hash != previous);
            }
            let mut for_user: Vec<(String, i64)> = data
                .web_sessions
                .iter()
                .filter(|session| session.user_id == user_id)
                .map(|session| (session.token_hash.clone(), session.created_at))
                .collect();
            while for_user.len() >= MAX_SESSIONS_PER_USER {
                let Some((oldest, _)) = for_user
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, (_, created))| *created)
                    .map(|(_, item)| item.clone())
                else {
                    break;
                };
                data.web_sessions
                    .retain(|session| session.token_hash != oldest);
                for_user.retain(|(hash, _)| hash != &oldest);
            }
            data.web_sessions.push(WebSession {
                id: format!("sess-{}", generate()),
                token_hash: token_hash.clone(),
                csrf_token: csrf.clone(),
                user_id: user_id.clone(),
                created_at: now,
                expires_at,
                ip: client_ip_label(request),
                user_agent: client_user_agent(request),
                last_seen_at: now,
                via: "Desktop sign-in".to_string(),
            });
            data.auto_login_tokens
                .retain(|token| token.user_id != user_id);
            data.audit.push(AuditEntry::new(
                current.username.clone(),
                current.id.clone(),
                audit::action::SIGN_IN,
                current.username.clone(),
                "Automatic sign-in from the desktop app",
            ));
            Ok(())
        });
        if let Err(error) = update {
            return HttpResponse::error(500, error);
        }
        HttpResponse {
            status: 303,
            content_type: String::new(),
            headers: vec![
                ("Location".to_string(), next),
                (
                    "Set-Cookie".to_string(),
                    session_cookie(&raw_session, self.session_ttl_secs),
                ),
            ],
            body: Vec::new(),
        }
    }

    fn session_info(&self, request: &HttpRequest, now: i64) -> HttpResponse {
        let data = match self.store.load() {
            Ok(data) => data,
            Err(error) => return HttpResponse::error(500, error),
        };
        let token = cookie_value(request, SESSION_COOKIE);
        if let Some((mut session, user)) = self.authenticated(request, &data, now) {
            if now.saturating_sub(session.last_seen_at) >= 30 {
                let hash = session.token_hash.clone();
                let _ = self.store.update(&mut |data| {
                    if let Some(stored) = data
                        .web_sessions
                        .iter_mut()
                        .find(|candidate| candidate.token_hash == hash)
                    {
                        stored.last_seen_at = now;
                    }
                    Ok(())
                });
                session.last_seen_at = now;
            }
            return HttpResponse::json(
                200,
                &json!({
                    "authenticated": true,
                    "user": user_json(&user),
                    "csrf_token": session.csrf_token,
                    "expires_at": session.expires_at,
                    "session_id": session.public_id(),
                    "ip": session.ip,
                    "via": session.via,
                }),
            );
        }
        let mut response = HttpResponse::error(401, "Sign in to continue.");
        if token.is_some() {
            response = response.with_header("Set-Cookie", clear_cookie());
        }
        response
    }

    fn logout(&self, request: &HttpRequest, now: i64) -> HttpResponse {
        let data = match self.store.load() {
            Ok(data) => data,
            Err(error) => return HttpResponse::error(500, error),
        };
        let Some((session, user)) = self.authenticated(request, &data, now) else {
            let mut response = HttpResponse::error(401, "Sign in to continue.");
            if cookie_value(request, SESSION_COOKIE).is_some() {
                response = response.with_header("Set-Cookie", clear_cookie());
            }
            return response;
        };
        if !csrf_matches(&session, request) {
            return HttpResponse::error(403, "Invalid CSRF token.");
        }
        let token_hash = session.token_hash.clone();
        let entry = AuditEntry::new(
            user.username.clone(),
            user.id.clone(),
            audit::action::SIGN_OUT,
            user.username.clone(),
            "Web panel sign-out",
        );
        if let Err(error) = self.store.update(&mut |data| {
            data.web_sessions
                .retain(|candidate| candidate.token_hash != token_hash);
            data.audit.push(entry.clone());
            Ok(())
        }) {
            return HttpResponse::error(500, error);
        }
        HttpResponse::json(200, &json!({ "ok": true })).with_header("Set-Cookie", clear_cookie())
    }
}

#[derive(Deserialize)]
struct LoginBody {
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    code: String,
}

#[derive(Deserialize)]
struct AccountStateBody {
    id: String,
    #[serde(default)]
    disabled: bool,
}

#[derive(Deserialize)]
struct CreateAccountBody {
    username: String,
    role: String,
    password: String,
}

#[derive(Deserialize)]
struct AccountRoleBody {
    id: String,
    role: String,
}

#[derive(Deserialize)]
struct AccountRenameBody {
    id: String,
    username: String,
}

#[derive(Deserialize)]
struct AccountPasswordBody {
    id: String,
    password: String,
}

#[derive(Deserialize)]
struct AccountDeleteBody {
    id: String,
}

#[derive(Deserialize)]
struct ShareBody {
    user_id: String,
    access: String,
}

#[derive(Deserialize)]
struct ShareRemoveBody {
    user_id: String,
}

#[derive(Deserialize)]
struct InviteMemberBody {
    #[serde(default)]
    username: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    expires_in_minutes: Option<i64>,
}

#[derive(Deserialize)]
struct MemberRoleBody {
    #[serde(default)]
    user_id: String,
    #[serde(default)]
    role: String,
}

#[derive(Deserialize)]
struct AcceptInviteBody {
    #[serde(default)]
    code: String,
}

#[derive(Deserialize)]
struct OwnerBody {
    user_id: String,
}

#[derive(Deserialize)]
struct ApiKeyCreateBody {
    #[serde(default)]
    label: String,
    #[serde(default)]
    expires_at: Option<i64>,
}

#[derive(Deserialize)]
struct ApiKeyRevokeBody {
    id: String,
}

#[derive(Deserialize)]
struct AccessTokenCreateBody {
    #[serde(default)]
    label: String,
    #[serde(default)]
    expires_at: Option<i64>,
}

#[derive(Deserialize)]
struct AccessTokenRevokeBody {
    id: String,
}

#[derive(Deserialize)]
struct SessionRevokeBody {
    id: String,
}

#[derive(Deserialize)]
struct TotpBeginBody {
    #[serde(default)]
    current_password: String,
}

#[derive(Deserialize)]
struct TotpCodeBody {
    #[serde(default)]
    code: String,
}

#[derive(Deserialize)]
struct TotpDisableBody {
    #[serde(default)]
    current_password: String,
    #[serde(default)]
    code: String,
}

#[derive(Deserialize)]
struct WriteFileBody {
    path: String,
    #[serde(default)]
    expected: Option<String>,
    text: String,
    /// SHA-256 of the server.properties copy Settings holds, when the browser
    /// has one loaded. A raw save is refused while the file differs from it.
    #[serde(default)]
    props_hash: Option<String>,
}

#[derive(Deserialize)]
struct InstallFileBody {
    source: String,
    #[serde(default)]
    destination: String,
    #[serde(default)]
    overwrite: bool,
}

#[derive(Deserialize)]
struct MotdBody {
    motd: String,
}

#[derive(Deserialize)]
struct IconBody {
    data: String,
}

#[derive(Deserialize)]
struct DeleteBackupBody {
    name: String,
}

#[derive(Deserialize)]
struct TasksBody {
    #[serde(default)]
    tasks: Vec<schedule::ScheduledTask>,
}

#[derive(Deserialize)]
struct TaskRunBody {
    task_id: u64,
}

#[derive(Deserialize)]
struct RestoreBackupBody {
    name: String,
}

#[derive(Deserialize)]
struct DeleteServerBody {
    #[serde(default)]
    keep_files: bool,
}

#[derive(Deserialize)]
struct PruneBackupsBody {
    keep: u32,
    #[serde(default)]
    days: u32,
}

#[derive(Deserialize)]
struct WorldDownloadFinishBody {
    name: String,
}

#[derive(Deserialize)]
struct UpdateChannelBody {
    channel: crate::update::Channel,
}

#[derive(Deserialize)]
struct AppearanceBody {
    #[serde(default)]
    scheme: Option<crate::theme::ColorScheme>,
    #[serde(default)]
    automatic: bool,
    #[serde(default)]
    auto_themes: Option<bool>,
    #[serde(default)]
    theme: Option<ThemeToggleBody>,
}

#[derive(Deserialize)]
struct ThemeToggleBody {
    id: crate::theme::ColorScheme,
    enabled: bool,
}

#[derive(Deserialize)]
struct AccountUpdateBody {
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    current_password: Option<String>,
    #[serde(default)]
    new_password: Option<String>,
}

#[derive(Deserialize)]
struct UploadFileBody {
    path: String,
    upload_id: String,
    offset: u64,
    total: u64,
    data: String,
    #[serde(default)]
    last: bool,
}

#[derive(Deserialize)]
struct CommandBody {
    #[serde(default)]
    command: String,
}

#[derive(Deserialize)]
struct FolderCreateBody {
    #[serde(default)]
    path: String,
    name: String,
}

#[derive(Deserialize)]
struct RenameEntryBody {
    path: String,
    name: String,
}

#[derive(Deserialize)]
struct DeleteEntryBody {
    path: String,
    #[serde(default)]
    props_hash: Option<String>,
}

#[derive(Deserialize)]
struct ExtractZipBody {
    path: String,
    #[serde(default)]
    destination: String,
}

#[derive(Deserialize)]
struct InstallJavaBody {
    major: u32,
}

#[derive(Deserialize)]
struct PlayerListBody {
    list: String,
    action: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    level: Option<u32>,
}

#[derive(Deserialize)]
struct ModToggleBody {
    folder: String,
    name: String,
    enabled: bool,
}

#[derive(Deserialize)]
struct ModDeleteBody {
    folder: String,
    name: String,
}

#[derive(Deserialize)]
struct ServerNameBody {
    name: String,
}

#[derive(Deserialize)]
struct ModrinthInstallBody {
    #[serde(default)]
    kind: String,
    slug: String,
    version_id: String,
    #[serde(default)]
    overwrite: bool,
    #[serde(default)]
    install_dependencies: bool,
}

#[derive(Deserialize)]
struct SwitchWorldBody {
    level_name: String,
}

#[derive(Deserialize)]
struct SwitchBody {
    #[serde(default)]
    software: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    accept_loader_replacement: bool,
    #[serde(default)]
    accept_downgrade: bool,
}

#[derive(Deserialize)]
struct NodeInputBody {
    #[serde(default)]
    node_id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    address: String,
    #[serde(default)]
    port: u16,
    #[serde(default)]
    token: String,
    #[serde(default)]
    total_ram_mb: u64,
    #[serde(default)]
    total_disk_mb: u64,
    #[serde(default)]
    max_servers: u32,
}

impl NodeInputBody {
    fn into_input(self) -> crate::panel_service::NodeInput {
        crate::panel_service::NodeInput {
            node_id: self.node_id,
            name: self.name,
            address: self.address,
            port: self.port,
            token: self.token,
            total_ram_mb: self.total_ram_mb,
            total_disk_mb: self.total_disk_mb,
            max_servers: self.max_servers,
        }
    }
}

#[derive(Deserialize)]
struct NodeTestBody {
    node_id: String,
}

#[derive(Deserialize)]
struct RotateNodeBody {
    node_id: String,
}

#[derive(Deserialize)]
struct RemoveNodeBody {
    node_id: String,
}

#[derive(Deserialize)]
struct NodeStateBody {
    node_id: String,
}

#[derive(Deserialize)]
struct ConnectNodeRoleBody {
    #[serde(default)]
    code: String,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct ManualNodeRoleBody {
    #[serde(default)]
    panel_url: String,
    #[serde(default)]
    token: String,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct PreflightBody {
    #[serde(default)]
    node_id: String,
    name: String,
    software: String,
    version: String,
    port: u16,
    memory_mb: u32,
    folder: String,
    #[serde(default)]
    players: Option<u32>,
    #[serde(default)]
    accept_eula: Option<bool>,
}

#[derive(Deserialize)]
struct JavaInstallBody {
    #[serde(default)]
    node_id: String,
    major: u32,
}

#[derive(Deserialize)]
struct ProvisionBody {
    #[serde(default)]
    node_id: String,
    name: String,
    software: String,
    version: String,
    port: u16,
    memory_mb: u32,
    folder: String,
    #[serde(default)]
    players: Option<u32>,
    #[serde(default)]
    motd: Option<String>,
    #[serde(default)]
    accept_eula: Option<bool>,
    #[serde(default)]
    start_after: Option<bool>,
}

fn parse_json_body<T: DeserializeOwned>(request: &HttpRequest) -> Result<T, PanelError> {
    serde_json::from_slice(&request.body)
        .map_err(|_| PanelError::BadRequest("The request body is not valid JSON.".to_string()))
}

/// Validate one panel feedback form before it goes to the site. The rules are
/// the same as the desktop form and the site's worker: category bug/idea/praise,
/// integer rating 1-5, and a message of 10-2000 UTF-16 units after trimming.
/// The panel keeps the message only in memory for this request.
fn feedback_draft(request: &HttpRequest) -> Result<feedback::Draft, PanelError> {
    let value: Value = parse_json_body(request)?;
    let Some(object) = value.as_object() else {
        return Err(PanelError::BadRequest(
            "The request body is not valid JSON.".to_string(),
        ));
    };
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "category" | "rating" | "message"))
    {
        return Err(PanelError::BadRequest(
            "Unexpected feedback field.".to_string(),
        ));
    }
    let category = match object.get("category").and_then(Value::as_str) {
        Some("bug") => Category::Bug,
        Some("idea") => Category::Idea,
        Some("praise") => Category::Other,
        _ => {
            return Err(PanelError::BadRequest(
                "Choose bug, idea or praise.".to_string(),
            ))
        }
    };
    let rating = match object.get("rating").and_then(Value::as_u64) {
        Some(rating) if (1..=5).contains(&rating) => rating as u8,
        _ => {
            return Err(PanelError::BadRequest(
                "Choose a rating from 1 to 5 stars.".to_string(),
            ))
        }
    };
    let Some(message) = object.get("message").and_then(Value::as_str) else {
        return Err(PanelError::BadRequest(
            "Write at least 10 characters.".to_string(),
        ));
    };
    let message = message.trim();
    let units = message.encode_utf16().count();
    if units < feedback::MIN_MESSAGE_CHARS {
        return Err(PanelError::BadRequest(
            "Write at least 10 characters.".to_string(),
        ));
    }
    if units > feedback::MAX_MESSAGE_CHARS {
        return Err(PanelError::BadRequest(
            "Write at most 2000 characters.".to_string(),
        ));
    }
    Ok(feedback::Draft {
        category,
        rating,
        message: message.to_string(),
        email: String::new(),
    })
}

fn invalid_auto_login() -> HttpResponse {
    HttpResponse::text(401, "text/html; charset=utf-8", AUTO_LOGIN_ERROR_HTML)
}

/// Issues a one-time sign-in token in an existing panel store. The raw token is
/// returned once; only its hash is stored.
pub fn issue_auto_login_token_in(
    store: &dyn PanelStore,
    user_id: &str,
    now: i64,
    ttl_secs: i64,
) -> Result<String, String> {
    if ttl_secs <= 0 {
        return Err("The auto-login token lifetime must be positive.".to_string());
    }
    let raw = generate();
    let token_hash = hash_token(&raw);
    let expires_at = now.saturating_add(ttl_secs);
    store.update(&mut |data| {
        if !data
            .users
            .iter()
            .any(|user| user.id == user_id && user.is_enabled())
        {
            return Err("That account does not exist or is disabled.".to_string());
        }
        data.auto_login_tokens
            .retain(|token| token.expires_at > now && token.user_id != user_id);
        data.auto_login_tokens.push(AutoLoginToken {
            token_hash: token_hash.clone(),
            user_id: user_id.to_string(),
            created_at: now,
            expires_at,
        });
        Ok(())
    })?;
    Ok(raw)
}

/// Issues a one-time sign-in token in the panel document on disk. The desktop
/// app calls this before opening the browser so the local owner is signed in
/// without typing a password.
pub fn issue_auto_login_token(
    data_dir: &Path,
    user_id: &str,
    now: i64,
    ttl_secs: i64,
) -> Result<String, String> {
    let store = FsPanelStore::new(data_dir.to_path_buf());
    issue_auto_login_token_in(&store, user_id, now, ttl_secs)
}

/// Browsers send only the loopback authority when they open the local panel.
/// Any other Host header is rejected so a DNS-rebinding page cannot reach the
/// panel through a name that resolves to 127.0.0.1.
fn loopback_authority(authority: &str) -> bool {
    let authority = authority.trim();
    if authority.is_empty() {
        return false;
    }
    let host = if let Some(rest) = authority.strip_prefix('[') {
        match rest.split_once(']') {
            Some((host, _)) => format!("[{host}]"),
            None => return false,
        }
    } else {
        authority.split(':').next().unwrap_or("").to_string()
    };
    matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "[::1]"
    )
}

/// Any syntactically valid Host authority for a request that reached the panel
/// from another device or through a reverse proxy. Loopback requests still
/// accept only loopback names, so DNS rebinding cannot reach the local panel.
fn external_authority(authority: &str) -> bool {
    let authority = authority.trim();
    !authority.is_empty()
        && authority.len() <= 255
        && authority.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'.' | b'-' | b'_' | b':' | b'[' | b']' | b'%')
        })
}

fn request_host_allowed(request: &HttpRequest, external: bool) -> bool {
    match request.header("host") {
        None => true,
        Some(host) => {
            if external {
                external_authority(host)
            } else {
                loopback_authority(host)
            }
        }
    }
}

/// Rejects cross-origin browser requests in addition to the CSRF token. Local
/// requests must come from a loopback origin. Requests from another device or
/// tunnel may use a valid http(s) origin; the access-token cookie and CSRF
/// token still guard state-changing calls.
fn request_origin_allowed(request: &HttpRequest, external: bool) -> bool {
    let mut null_origin = false;
    if let Some(origin) = request.header("origin") {
        let lower = origin.trim().to_ascii_lowercase();
        if lower == "null" {
            null_origin = true;
        } else {
            let rest = lower
                .strip_prefix("https://")
                .or_else(|| lower.strip_prefix("http://"));
            let Some(rest) = rest else {
                return false;
            };
            let authority = rest.split('/').next().unwrap_or("");
            if external {
                if !external_authority(authority) {
                    return false;
                }
            } else if !loopback_authority(authority) {
                return false;
            }
        }
    }
    let site = request
        .header("sec-fetch-site")
        .map(|value| value.trim().to_ascii_lowercase());
    if let Some(site) = &site {
        if !matches!(site.as_str(), "same-origin" | "none") {
            return false;
        }
    }
    // A form on a page with Referrer-Policy: no-referrer sends Origin: null.
    // Browsers mark that same-origin navigation with Sec-Fetch-Site, so it is
    // safe to accept only when the request is not cross-site.
    !null_origin || matches!(site.as_deref(), Some("same-origin" | "none"))
}

fn forwarded_ip(request: &HttpRequest) -> Option<IpAddr> {
    for name in ["cf-connecting-ip", "x-forwarded-for", "x-real-ip"] {
        let Some(value) = request.header(name) else {
            continue;
        };
        let first = value.split(',').next().unwrap_or("").trim();
        if let Ok(ip) = first.parse::<IpAddr>() {
            return Some(ip);
        }
    }
    None
}

/// Effective client address. A directly connected non-loopback peer is never
/// overwritten by headers. A loopback reverse proxy may report the real phone or
/// tunnel visitor through a forwarding header.
fn effective_client_ip(request: &HttpRequest) -> Option<IpAddr> {
    match request.remote_ip {
        Some(ip) if !ip.is_loopback() => Some(ip),
        direct => forwarded_ip(request).or(direct),
    }
}

fn request_is_external(request: &HttpRequest) -> bool {
    effective_client_ip(request).is_some_and(|ip| !ip.is_loopback())
}

fn client_ip_label(request: &HttpRequest) -> String {
    effective_client_ip(request)
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "local".to_string())
}

fn client_user_agent(request: &HttpRequest) -> String {
    request
        .header("user-agent")
        .unwrap_or("")
        .trim()
        .chars()
        .take(200)
        .collect()
}

fn is_node_protocol_path(path: &str) -> bool {
    matches!(
        path,
        crate::node::NODE_REGISTER_PATH
            | crate::node::NODE_HEARTBEAT_PATH
            | crate::node::NODE_OFFLINE_PATH
            | crate::node::NODE_PAIR_PATH
    )
}

fn access_token_matches(data: &PanelData, raw: &str, now: i64) -> bool {
    !raw.is_empty()
        && raw.len() <= 256
        && data.access_tokens.iter().any(|token| {
            token.expires_at.is_none_or(|expiry| expiry > now)
                && hash_matches(&token.token_hash, raw)
        })
}

fn access_cookie(token: &str) -> String {
    format!(
        "{ACCESS_COOKIE}={token}; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age={ACCESS_COOKIE_TTL_SECS}"
    )
}

fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn access_gate_page(status: u16, error: &str, next: &str) -> HttpResponse {
    let error_html = if error.is_empty() {
        String::new()
    } else {
        format!(
            "<p class=\"error\" role=\"alert\">{}.</p>",
            html_escape(error.trim_end_matches('.'))
        )
    };
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>Crafthost Panel - Access token</title><link rel=\"stylesheet\" href=\"/access.css\"></head><body><main><div class=\"brand-row\"><span class=\"brand-mark\" aria-hidden=\"true\">C</span><div><p class=\"eyebrow\">Remote access</p><h1>Crafthost Panel</h1></div></div><p class=\"lead\">This panel is reachable from other devices only with an access token. Enter the token you created under Your account.</p>{}<form method=\"post\" action=\"/access\"><input type=\"hidden\" name=\"next\" value=\"{}\"><label for=\"access-token\">Access token</label><input id=\"access-token\" name=\"token\" type=\"password\" autocomplete=\"off\" maxlength=\"256\" required autofocus><button type=\"submit\">Continue</button></form><small class=\"small\">After the token is accepted, sign in with your account.</small></main></body></html>",
        error_html,
        html_escape(next)
    );
    HttpResponse::text(status, "text/html; charset=utf-8", &html)
        .with_header("Referrer-Policy", "same-origin")
}

fn form_value(body: &str, key: &str) -> Option<String> {
    for pair in body.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        if percent_decode(name, true).ok().as_deref() == Some(key) {
            return percent_decode(value, true).ok();
        }
    }
    None
}

fn parse_role(raw: &str) -> Result<crate::users::Role, PanelError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "owner" => Ok(crate::users::Role::Owner),
        "admin" => Ok(crate::users::Role::Admin),
        "user" => Ok(crate::users::Role::User),
        _ => Err(PanelError::BadRequest(
            "Choose Owner, Admin or User as the role.".to_string(),
        )),
    }
}

fn parse_share_level(raw: &str) -> Result<ShareLevel, PanelError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "view" => Ok(ShareLevel::View),
        "control" => Ok(ShareLevel::Control),
        _ => Err(PanelError::BadRequest(
            "Choose View or Control as the access level.".to_string(),
        )),
    }
}

fn parse_server_role(raw: &str) -> Result<crate::users::ServerRole, PanelError> {
    crate::users::ServerRole::parse(raw).ok_or_else(|| {
        PanelError::BadRequest("Choose Owner, Admin, Operator or Viewer as the role.".to_string())
    })
}

fn role_help() -> Value {
    let mut roles = serde_json::Map::new();
    for role in crate::users::Role::ALL {
        roles.insert(
            role.label().to_string(),
            Value::String(role.description().to_string()),
        );
    }
    Value::Object(roles)
}

/// Rejects redirect targets that could leave the panel. Only same-origin
/// paths are allowed, never a scheme, host or control character.
fn safe_next_path(raw: Option<String>) -> String {
    let Some(next) = raw else {
        return "/".to_string();
    };
    let valid = next.starts_with('/')
        && !next.starts_with("//")
        && next.len() <= 256
        && next.chars().all(|ch| {
            ch.is_ascii_alphanumeric()
                || matches!(ch, '/' | '-' | '_' | '.' | '?' | '=' | '&' | '%' | '#')
        });
    if valid {
        next
    } else {
        "/".to_string()
    }
}

fn user_json(user: &crate::users::UserAccount) -> Value {
    json!({
        "id": user.id,
        "username": user.username,
        "role": user.role.label(),
        "must_change_password": user.needs_password_change(),
    })
}

fn session_cookie(token: &str, ttl_secs: i64) -> String {
    format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age={ttl_secs}"
    )
}

fn clear_cookie() -> String {
    format!("{SESSION_COOKIE}=; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age=0")
}

fn cookie_value(request: &HttpRequest, name: &str) -> Option<String> {
    let header = request.header("cookie")?;
    for part in header.split(';') {
        let Some((key, value)) = part.trim().split_once('=') else {
            continue;
        };
        if key.trim() == name {
            let value = value.trim();
            if !value.is_empty() && value.len() <= 256 {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right) {
        diff |= a ^ b;
    }
    diff == 0
}

fn csrf_matches(session: &WebSession, request: &HttpRequest) -> bool {
    let Some(value) = request.header("x-csrf-token") else {
        return false;
    };
    let value = value.trim();
    !value.is_empty() && constant_time_eq(session.csrf_token.as_bytes(), value.as_bytes())
}

fn percent_decode(input: &str, plus_as_space: bool) -> Result<String, PanelError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes.get(index).copied() {
            Some(b'%') => {
                let Some(high) = bytes.get(index + 1).copied().and_then(hex_value) else {
                    return Err(PanelError::BadRequest(
                        "The request address contains invalid encoding.".to_string(),
                    ));
                };
                let Some(low) = bytes.get(index + 2).copied().and_then(hex_value) else {
                    return Err(PanelError::BadRequest(
                        "The request address contains invalid encoding.".to_string(),
                    ));
                };
                out.push((high << 4) | low);
                index += 3;
            }
            Some(b'+') if plus_as_space => {
                out.push(b' ');
                index += 1;
            }
            Some(byte) => {
                out.push(byte);
                index += 1;
            }
            None => break,
        }
    }
    String::from_utf8(out)
        .map_err(|_| PanelError::BadRequest("The request address is not valid UTF-8.".to_string()))
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn query_param(query: &str, key: &str) -> Result<Option<String>, PanelError> {
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        if percent_decode(name, true)? == key {
            return Ok(Some(percent_decode(value, true)?));
        }
    }
    Ok(None)
}

fn login_keys(request: &HttpRequest, username: &str) -> [String; 2] {
    let ip = request
        .remote_ip
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "loopback".to_string());
    [
        format!("ip|{ip}"),
        format!("account|{}", username.trim().to_ascii_lowercase()),
    ]
}

fn parse_audit_range(raw: &str) -> Result<audit::TimeRange, PanelError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "all" | "all_time" => Ok(audit::TimeRange::All),
        "hour" | "1h" | "last_hour" | "last-hour" => Ok(audit::TimeRange::LastHour),
        "24h" | "day" | "last_24_hours" | "last-24-hours" | "last24h" => {
            Ok(audit::TimeRange::Last24Hours)
        }
        "7d" | "week" | "last_7_days" | "last-7-days" | "last7d" => Ok(audit::TimeRange::Last7Days),
        "30d" | "month" | "last_30_days" | "last-30-days" | "last30d" => {
            Ok(audit::TimeRange::Last30Days)
        }
        _ => Err(PanelError::BadRequest(
            "Choose a valid audit time range.".to_string(),
        )),
    }
}

fn parse_audit_query(query: &str) -> Result<(String, String, audit::TimeRange), PanelError> {
    let user = query_param(query, "user")?.unwrap_or_default();
    let action = query_param(query, "action")?.unwrap_or_default();
    let range = parse_audit_range(&query_param(query, "range")?.unwrap_or_default())?;
    if user.len() > 128 || action.len() > 128 {
        return Err(PanelError::BadRequest(
            "The audit filter is too long.".to_string(),
        ));
    }
    Ok((user.trim().to_string(), action.trim().to_string(), range))
}

// --------------------------------------------------------------- HTTP parser

fn parse_error(status: u16, message: &str) -> HttpResponse {
    with_security_headers(HttpResponse::error(status, message))
}

/// Reads one bounded HTTP/1.x request from `reader`. Tests call this with a
/// `Cursor`; production calls it with a rustls stream. It never opens a socket.
fn read_http_request<R: Read>(
    reader: &mut R,
    remote_ip: Option<IpAddr>,
) -> Result<HttpRequest, HttpResponse> {
    let mut buffer = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            let end = position + 4;
            if end > MAX_HEADER_BYTES {
                return Err(parse_error(431, "Request headers are too large."));
            }
            break end;
        }
        if buffer.len() >= MAX_HEADER_BYTES {
            return Err(parse_error(431, "Request headers are too large."));
        }
        let read = reader
            .read(&mut chunk)
            .map_err(|_| parse_error(400, "The HTTP request could not be read."))?;
        if read == 0 {
            return Err(parse_error(400, "Incomplete HTTP request."));
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.len() > MAX_HEADER_BYTES + 4096 {
            return Err(parse_error(431, "Request headers are too large."));
        }
    };
    let head = std::str::from_utf8(&buffer[..header_end - 4])
        .map_err(|_| parse_error(400, "The HTTP headers are not valid UTF-8."))?;
    let mut lines = head.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| parse_error(400, "The HTTP request line is missing."))?;
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(parse_error(400, "The HTTP request line is invalid."));
    };
    if parts.next().is_some() {
        return Err(parse_error(400, "The HTTP request line is invalid."));
    }
    if !version.starts_with("HTTP/1.") {
        return Err(parse_error(400, "Unsupported HTTP version."));
    }
    if method.is_empty()
        || !method
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte == b'-')
    {
        return Err(parse_error(400, "The HTTP method is invalid."));
    }
    if target.len() > MAX_TARGET_BYTES {
        return Err(parse_error(414, "The request address is too long."));
    }
    if !target.starts_with('/') || target.contains('#') {
        return Err(parse_error(400, "The request address is invalid."));
    }
    let mut headers = Vec::new();
    let mut content_length: Option<usize> = None;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(parse_error(400, "An HTTP header is malformed."));
        };
        let name = name.trim();
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(parse_error(400, "An HTTP header name is invalid."));
        }
        if headers.len() >= MAX_HEADERS {
            return Err(parse_error(431, "Too many HTTP headers."));
        }
        let lower = name.to_ascii_lowercase();
        let value = value.trim().to_string();
        if lower == "transfer-encoding" {
            return Err(parse_error(
                400,
                "Chunked request bodies are not supported.",
            ));
        }
        if lower == "content-length" {
            let parsed = value
                .parse::<usize>()
                .map_err(|_| parse_error(400, "The Content-Length header is invalid."))?;
            if let Some(previous) = content_length {
                if previous != parsed {
                    return Err(parse_error(400, "The Content-Length header is ambiguous."));
                }
            }
            if parsed > MAX_BODY_BYTES {
                return Err(parse_error(413, "The request body is too large."));
            }
            content_length = Some(parsed);
        }
        headers.push((lower, value));
    }
    let content_length = content_length.unwrap_or(0);
    let mut body = buffer[header_end..].to_vec();
    if body.len() > content_length {
        body.truncate(content_length);
    }
    while body.len() < content_length {
        let remaining = content_length - body.len();
        let want = remaining.min(8192);
        let mut part = vec![0u8; want];
        let read = reader
            .read(&mut part)
            .map_err(|_| parse_error(400, "The HTTP request body could not be read."))?;
        if read == 0 {
            return Err(parse_error(400, "The HTTP request body is incomplete."));
        }
        body.extend_from_slice(&part[..read]);
    }
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path.to_string(), query.to_string()),
        None => (target.to_string(), String::new()),
    };
    Ok(HttpRequest {
        method: method.to_string(),
        path,
        query,
        headers,
        body,
        remote_ip,
    })
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        303 => "See Other",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        414 => "URI Too Long",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

fn write_http_response<W: Write>(writer: &mut W, response: &HttpResponse) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n",
        response.status,
        reason_phrase(response.status)
    );
    if !response.content_type.is_empty() {
        head.push_str(&format!("Content-Type: {}\r\n", response.content_type));
    }
    for (name, value) in &response.headers {
        if name.eq_ignore_ascii_case("content-length") || name.eq_ignore_ascii_case("connection") {
            continue;
        }
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        response.body.len()
    ));
    writer.write_all(head.as_bytes())?;
    writer.write_all(&response.body)?;
    writer.flush()
}

// ------------------------------------------------------------ loopback server

/// Fixed loopback address for the web panel. The port is the only variable.
pub fn loopback_addr(port: u16) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, port))
}

/// Refuses to bind anything that is not a loopback address. Kept separate from
/// the listener so tests can check the guard without opening a socket.
pub fn ensure_loopback(ip: IpAddr) -> Result<(), String> {
    if ip.is_loopback() {
        Ok(())
    } else {
        Err("The web panel only listens on a loopback address (127.0.0.1).".to_string())
    }
}

pub fn validate_port(port: u16) -> Result<(), String> {
    if port == 0 {
        Err("The panel port must be between 1 and 65535.".to_string())
    } else {
        Ok(())
    }
}

// --------------------------------------------------------------- node router

/// Routes local servers to the in-process node and enrolled remote servers to
/// their pinned HTTPS transport. The panel token and node records come from
/// the same central panel store as the desktop app.
pub struct PanelNodeRouter {
    local_id: String,
    local: Arc<dyn Node>,
    data_dir: PathBuf,
    panel_token: NodeToken,
    health: Arc<NodeHealth>,
    transport: Arc<dyn crate::node::NodeTransport>,
}

impl PanelNodeRouter {
    pub fn new(
        local_id: impl Into<String>,
        local: Arc<dyn Node>,
        data_dir: impl Into<PathBuf>,
        panel_token: NodeToken,
    ) -> Self {
        Self {
            local_id: local_id.into(),
            local,
            data_dir: data_dir.into(),
            panel_token,
            health: Arc::new(NodeHealth::default()),
            transport: Arc::new(TlsNodeTransport),
        }
    }
}

impl ServerNodes for PanelNodeRouter {
    fn probe_node(&self, node_id: &str) -> Result<NodeHealthInfo, String> {
        let node_id = node_id.trim();
        if node_id.is_empty() || node_id == self.local_id || node_id == crate::node::LOCAL_NODE_ID {
            return self.local.health();
        }
        let data = panel::load_from(&self.data_dir)?;
        let registry = data.node_registry();
        let record = registry
            .find(node_id)
            .ok_or_else(|| format!("The node {node_id} is not enrolled."))?;
        if record.is_disabled() {
            return Err(format!("The node {} is disabled.", record.name));
        }
        if record.certificate_fingerprint.trim().is_empty() {
            return Err(format!("The node {} only sends heartbeats.", record.name));
        }
        let target = crate::node::enroll::NodeTarget {
            address: record.endpoint(),
            certificate_fingerprint: record.certificate_fingerprint.clone(),
        };
        let remote = RemoteNode::new(
            node_id.to_string(),
            Arc::clone(&self.health),
            Arc::clone(&self.transport),
            target,
            record.token_hash.clone(),
            self.panel_token.as_str().to_string(),
        );
        remote.health()
    }

    fn node_for(&self, server: &crate::model::ServerConfig) -> Result<Arc<dyn Node>, String> {
        if server.is_local_node(&self.local_id) {
            return Ok(Arc::clone(&self.local));
        }
        let data = panel::load_from(&self.data_dir)?;
        let registry = data.node_registry();
        let node_id = server.node_id.trim();
        let record = registry
            .find(node_id)
            .ok_or_else(|| format!("The node for {} is not enrolled.", server.name))?;
        if record.is_disabled() {
            return Err(format!(
                "The node for {} is disabled in the panel data.",
                server.name
            ));
        }
        let online =
            record.effective_status(crate::schedule::unix_now()) == crate::node::NodeStatus::Online;
        if !online {
            return Err(format!(
                "The node for {} is offline ({}).",
                server.name, record.name
            ));
        }
        if record.certificate_fingerprint.trim().is_empty() {
            return Err(format!(
                "The node for {} only sends heartbeats. Starting, stopping and console actions on this node are not available yet ({}).",
                server.name, record.name
            ));
        }
        if let Some(contact) = self.health.contact(node_id) {
            if contact.online == Some(false) {
                return Err(format!(
                    "The node for {} is offline: {}",
                    server.name,
                    contact
                        .last_error
                        .unwrap_or_else(|| format!("{} did not answer", record.name))
                ));
            }
        }
        let target = crate::node::enroll::NodeTarget {
            address: record.endpoint(),
            certificate_fingerprint: record.certificate_fingerprint.clone(),
        };
        Ok(Arc::new(RemoteNode::new(
            node_id.to_string(),
            Arc::clone(&self.health),
            Arc::clone(&self.transport),
            target,
            record.token_hash.clone(),
            self.panel_token.as_str().to_string(),
        )))
    }

    fn node_for_id(&self, node_id: &str) -> Result<Arc<dyn Node>, String> {
        let node_id = node_id.trim();
        if node_id.is_empty() || node_id == self.local_id || node_id == crate::node::LOCAL_NODE_ID {
            return Ok(Arc::clone(&self.local));
        }
        let data = panel::load_from(&self.data_dir)?;
        let registry = data.node_registry();
        let record = registry
            .find(node_id)
            .ok_or_else(|| format!("The node {node_id} is not enrolled."))?;
        if record.is_disabled() {
            return Err(format!("The node {} is disabled.", record.name));
        }
        if record.effective_status(crate::schedule::unix_now()) != crate::node::NodeStatus::Online {
            return Err(format!("The node {} is offline.", record.name));
        }
        if record.certificate_fingerprint.trim().is_empty() {
            return Err(format!(
                "The node {} only sends heartbeats and cannot run server actions yet.",
                record.name
            ));
        }
        if let Some(contact) = self.health.contact(node_id) {
            if contact.online == Some(false) {
                return Err(format!(
                    "The node {} is offline: {}",
                    record.name,
                    contact
                        .last_error
                        .unwrap_or_else(|| format!("{} did not answer", record.name))
                ));
            }
        }
        let target = crate::node::enroll::NodeTarget {
            address: record.endpoint(),
            certificate_fingerprint: record.certificate_fingerprint.clone(),
        };
        Ok(Arc::new(RemoteNode::new(
            node_id.to_string(),
            Arc::clone(&self.health),
            Arc::clone(&self.transport),
            target,
            record.token_hash.clone(),
            self.panel_token.as_str().to_string(),
        )))
    }

    fn local_node_id(&self) -> String {
        self.local_id.clone()
    }

    fn node_label(&self, server: &crate::model::ServerConfig) -> String {
        if server.is_local_node(&self.local_id) {
            return "This computer".to_string();
        }
        let node_id = server.node_id.trim();
        panel::load_from(&self.data_dir)
            .ok()
            .and_then(|data| data.nodes.into_iter().find(|record| record.id == node_id))
            .map(|record| {
                if record.name.trim().is_empty() {
                    node_id.to_string()
                } else {
                    record.name
                }
            })
            .unwrap_or_else(|| node_id.to_string())
    }

    fn action_unavailable_reason(&self, server: &crate::model::ServerConfig) -> Option<String> {
        if server.is_local_node(&self.local_id) {
            return None;
        }
        let node_id = server.node_id.trim();
        if node_id.is_empty() {
            return Some("This server has no node assigned.".to_string());
        }
        let Ok(data) = panel::load_from(&self.data_dir) else {
            return Some("The panel data for this server's node could not be read.".to_string());
        };
        let Some(record) = data.nodes.iter().find(|record| record.id == node_id) else {
            return Some(format!(
                "The node for {} is not enrolled in this panel.",
                server.name
            ));
        };
        if record.is_disabled() {
            return Some(format!(
                "Node {} is disabled. Enable it in the panel to control this server.",
                record.name
            ));
        }
        if record.effective_status(crate::schedule::unix_now()) != crate::node::NodeStatus::Online {
            return Some(format!(
                "Node {} is offline. Server actions are unavailable until it reconnects.",
                record.name
            ));
        }
        if record.certificate_fingerprint.trim().is_empty() {
            return Some(format!(
                "Node {} only sends heartbeats. Server actions on this node are not available yet.",
                record.name
            ));
        }
        if let Some(contact) = self.health.contact(node_id) {
            if contact.online == Some(false) {
                let detail = contact
                    .last_error
                    .unwrap_or_else(|| "it did not answer".to_string());
                return Some(format!("Node {} is offline: {detail}", record.name));
            }
        }
        None
    }
}

/// Running HTTPS panel listener bound to `127.0.0.1` only.
/// A running panel service as the desktop app sees it. Tests replace this
/// with a small fake so the start/open flow runs without a real listener.
pub trait RunningPanel: Send {
    fn url(&self) -> String;
    /// Full loopback address shown in the desktop UI, including the port, so
    /// the user can see where the panel is listening.
    fn display_address(&self) -> String {
        self.url()
    }
    fn wait_until_ready(&self) -> Result<(), String> {
        Ok(())
    }
}

pub struct PanelServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    health_thread: Option<JoinHandle<()>>,
    scheduler_thread: Option<JoinHandle<()>>,
}

impl PanelServer {
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn url(&self) -> String {
        format!("https://{}", self.addr)
    }

    /// Waits until the loopback listener accepts a TCP connection. The
    /// listener is bound before this is called, so it normally returns at once.
    pub fn wait_ready(&self, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            if TcpStream::connect_timeout(&self.addr, Duration::from_millis(100)).is_ok() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!("The panel did not answer at {}.", self.url()));
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Keeps the foreground `crafthost-panel` process alive until stopped.
    pub fn wait_forever(self) -> ! {
        loop {
            thread::park();
        }
    }

    fn start_on(
        listener: TcpListener,
        tls_config: Arc<rustls::ServerConfig>,
        web: Arc<PanelWeb>,
        addr: SocketAddr,
        background: bool,
    ) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let loop_stop = Arc::clone(&stop);
        let mut health_thread = None;
        let mut scheduler_thread = None;
        if background {
            let health_web = Arc::clone(&web);
            let health_stop = Arc::clone(&stop);
            health_thread = Some(
                thread::Builder::new()
                    .name("crafthost-panel-health".to_string())
                    .spawn(move || {
                        while !health_stop.load(Ordering::SeqCst) {
                            let _ = health_web.service().refresh_node_health();
                            for _ in 0..10 {
                                if health_stop.load(Ordering::SeqCst) {
                                    break;
                                }
                                thread::sleep(Duration::from_millis(100));
                            }
                        }
                    })
                    .map_err(|error| format!("could not start the panel health thread: {error}"))?,
            );
            let scheduler_web = Arc::clone(&web);
            let scheduler_stop = Arc::clone(&stop);
            scheduler_thread = Some(
                thread::Builder::new()
                    .name("crafthost-panel-scheduler".to_string())
                    .spawn(move || {
                        let mut last_update_check = 0i64;
                        while !scheduler_stop.load(Ordering::SeqCst) {
                            for _ in 0..50 {
                                if scheduler_stop.load(Ordering::SeqCst) {
                                    break;
                                }
                                thread::sleep(Duration::from_millis(100));
                            }
                            if scheduler_stop.load(Ordering::SeqCst) {
                                break;
                            }
                            let now = schedule::unix_now();
                            let _ = scheduler_web.service().run_due_backups(now);
                            let _ = scheduler_web.service().run_due_restarts(now);
                            let _ = scheduler_web.service().run_due_tasks(now);
                            // Server update checks are cheap but remote: run them
                            // at panel start and then every six hours.
                            if now - last_update_check >= 6 * 60 * 60 {
                                last_update_check = now;
                                let _ = scheduler_web.service().check_server_updates(now);
                            }
                        }
                    })
                    .map_err(|error| {
                        format!("could not start the panel schedule thread: {error}")
                    })?,
            );
        }
        let thread = thread::Builder::new()
            .name("crafthost-panel".to_string())
            .spawn(move || accept_loop(listener, tls_config, web, loop_stop))
            .map_err(|error| format!("could not start the panel listener thread: {error}"))?;
        Ok(Self {
            addr,
            stop,
            thread: Some(thread),
            health_thread,
            scheduler_thread,
        })
    }
}

impl RunningPanel for PanelServer {
    fn url(&self) -> String {
        PanelServer::url(self)
    }

    fn wait_until_ready(&self) -> Result<(), String> {
        self.wait_ready(Duration::from_secs(5))
    }
}

impl Drop for PanelServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        if let Some(thread) = self.health_thread.take() {
            let _ = thread.join();
        }
        if let Some(thread) = self.scheduler_thread.take() {
            let _ = thread.join();
        }
    }
}

fn start_panel_with_port(
    data_dir: PathBuf,
    port: u16,
    allow_ephemeral: bool,
) -> Result<PanelServer, String> {
    start_panel_on(data_dir, port, allow_ephemeral, None, false, true, false)
}

fn start_panel_on(
    data_dir: PathBuf,
    port: u16,
    allow_ephemeral: bool,
    bind: Option<IpAddr>,
    pairing_gateway: bool,
    background: bool,
    resume_agent: bool,
) -> Result<PanelServer, String> {
    if !allow_ephemeral {
        validate_port(port)?;
    }
    let addr = match bind {
        Some(ip) => SocketAddr::new(ip, port),
        None => loopback_addr(port),
    };
    let data = panel::load_from(&data_dir)?;
    if addr.ip().is_loopback() {
        ensure_loopback(addr.ip())?;
    } else {
        if addr.ip().is_unspecified() || addr.ip().is_multicast() {
            return Err(
                "Use one specific LAN address with --bind. The panel refuses wildcard listeners."
                    .to_string(),
            );
        }
        let now = schedule::unix_now();
        let has_token = data
            .access_tokens
            .iter()
            .any(|token| token.expires_at.is_none_or(|expiry| expiry > now));
        if !has_token && !pairing_gateway {
            return Err(
                "Remote access needs an access token. Start the panel on 127.0.0.1, create a token under Your account, then start again with --bind."
                    .to_string(),
            );
        }
    }
    let identity = crate::node::ensure_identity(&data_dir)?;
    let panel_token = NodeToken::load_or_create_panel(&data_dir)?;
    let local = Arc::new(LocalNode::new(
        &egui::Context::default(),
        identity.clone(),
        data_dir.join("server-state"),
    ));
    let nodes = Arc::new(PanelNodeRouter::new(
        identity.id.clone(),
        local,
        data_dir.clone(),
        panel_token,
    ));
    let store = Arc::new(FsPanelStore::new(data_dir.clone()));
    let web = Arc::new(PanelWeb::new(store, nodes).with_data_dir(data_dir.clone()));
    if resume_agent {
        if let Err(error) = web.service().resume_node_agent() {
            crate::applog::info(&format!(
                "The saved node connection could not start: {}",
                crate::redact::text(error.message())
            ));
        }
    }
    let tls_identity = TlsIdentity::load_or_create(&data_dir, "panel", "crafthost-panel")?;
    let tls_config = crate::node::server_config(&tls_identity)?;
    let listener =
        TcpListener::bind(addr).map_err(|error| format!("could not listen on {addr}: {error}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|error| format!("could not configure the panel listener: {error}"))?;
    let bound = listener
        .local_addr()
        .map_err(|error| format!("could not read the panel listener address: {error}"))?;
    if bound.ip().is_loopback() {
        ensure_loopback(bound.ip())?;
    }
    PanelServer::start_on(listener, tls_config, web, bound, background)
}

/// Starts the HTTPS web panel on `127.0.0.1:<port>`. The separate
/// `crafthost-panel` binary calls this after an explicit owner start.
pub fn start_panel(data_dir: PathBuf, port: u16) -> Result<PanelServer, String> {
    start_panel_with_port(data_dir, port, false)
}

/// Starts one listener of the node pairing gateway on a specific address.
/// Only the token/code-gated node protocol routes are reachable without a
/// panel access token; every browser route still requires one. The gateway
/// runs without health or scheduler threads so a second listener never
/// starts duplicate scheduled work.
pub fn start_pairing_gateway(
    data_dir: PathBuf,
    bind: IpAddr,
    port: u16,
) -> Result<PanelServer, String> {
    // Port 0 is only used by loopback tests; production uses the fixed pairing
    // port through `PairingGateway::start`.
    start_panel_on(data_dir, port, port == 0, Some(bind), true, false, false)
}

/// Starts the HTTPS web panel on a specific bind address. A non-loopback
/// address is only accepted when the data folder already has an access token,
/// and wildcard addresses are refused.
pub fn start_panel_with_bind(
    data_dir: PathBuf,
    port: u16,
    bind: Option<IpAddr>,
) -> Result<PanelServer, String> {
    start_panel_on(data_dir, port, false, bind, false, true, true)
}

/// Starts the HTTPS web panel on a free loopback port chosen by the OS. The
/// desktop app uses this so starting the panel never conflicts with another
/// local service and never needs a fixed port.
pub fn start_panel_auto(data_dir: PathBuf) -> Result<PanelServer, String> {
    start_panel_with_port(data_dir, 0, true)
}

fn accept_loop(
    listener: TcpListener,
    tls_config: Arc<rustls::ServerConfig>,
    web: Arc<PanelWeb>,
    stop: Arc<AtomicBool>,
) {
    let active = Arc::new(AtomicUsize::new(0));
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, peer)) => {
                if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                    active.fetch_sub(1, Ordering::SeqCst);
                    drop(stream);
                    continue;
                }
                let config = Arc::clone(&tls_config);
                let web = Arc::clone(&web);
                let active_for_thread = Arc::clone(&active);
                let spawn = thread::Builder::new()
                    .name("crafthost-panel-conn".to_string())
                    .spawn(move || {
                        handle_tls_connection(stream, peer.ip(), config, web);
                        active_for_thread.fetch_sub(1, Ordering::SeqCst);
                    });
                if spawn.is_err() {
                    active.fetch_sub(1, Ordering::SeqCst);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_PAUSE);
            }
            Err(_) => thread::sleep(ACCEPT_PAUSE),
        }
    }
}

fn handle_tls_connection(
    stream: TcpStream,
    remote_ip: IpAddr,
    tls_config: Arc<rustls::ServerConfig>,
    web: Arc<PanelWeb>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let Ok(connection) = rustls::ServerConnection::new(tls_config) else {
        return;
    };
    let mut tls = rustls::StreamOwned::new(connection, stream);
    match read_http_request(&mut tls, Some(remote_ip)) {
        Ok(request) => {
            let response = web.handle(&request);
            let _ = write_http_response(&mut tls, &response);
        }
        Err(response) => {
            let _ = write_http_response(&mut tls, &response);
        }
    }
    tls.conn.send_close_notify();
    let _ = tls.flush();
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod parity_routes {
    use super::*;
    use crate::model::{AppConfig, ServerConfig};
    use crate::node::{LocalNode, NodeIdentity};
    use crate::panel_service::{LocalNodes, MemoryPanelStore};
    use crate::users::{hash_password, Role, ServerShare, ShareLevel, UserAccount};

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn web_fixture() -> (TempDir, Arc<PanelWeb>) {
        let root = std::env::temp_dir().join(format!(
            "crafthost-panel-routes-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let server_dir = root.join("server");
        for folder in ["world", "plugins"] {
            std::fs::create_dir_all(server_dir.join(folder)).unwrap();
        }
        std::fs::write(server_dir.join("world").join("level.dat"), b"world").unwrap();
        std::fs::write(server_dir.join("server.jar"), b"jar").unwrap();
        std::fs::write(server_dir.join("plugins").join("sample.jar"), b"jar").unwrap();
        std::fs::write(
            server_dir.join("server.properties"),
            "server-port=25571\nlevel-name=world\nmotd=Hello\n",
        )
        .unwrap();
        let hash = hash_password("secret-pass").unwrap();
        let owner = UserAccount {
            id: "u-owner".to_string(),
            username: "owner".to_string(),
            role: Role::Owner,
            password_hash: hash.clone(),
            created_at: 1,
            disabled: false,
            totp_secret: String::new(),
            must_change_password: false,
            recovery_code_hashes: Vec::new(),
        };
        let viewer = UserAccount {
            id: "u-viewer".to_string(),
            username: "viewer".to_string(),
            role: Role::User,
            password_hash: hash,
            created_at: 1,
            disabled: false,
            totp_secret: String::new(),
            must_change_password: false,
            recovery_code_hashes: Vec::new(),
        };
        let mut server = ServerConfig::new("Survival", server_dir);
        server.id = "s1".to_string();
        server.owner = "u-owner".to_string();
        server.software = "Paper".to_string();
        let data = PanelData {
            users: vec![owner, viewer],
            config: AppConfig {
                servers: vec![server],
                shares: vec![ServerShare {
                    server_id: "s1".to_string(),
                    user_id: "u-viewer".to_string(),
                    access: ShareLevel::View,
                }],
                ..Default::default()
            },
            ..Default::default()
        };
        let store = Arc::new(MemoryPanelStore::new(data));
        let ctx = egui::Context::default();
        let node: Arc<dyn Node> = Arc::new(LocalNode::new(
            &ctx,
            NodeIdentity::local_default(),
            root.join("state"),
        ));
        let web = Arc::new(PanelWeb::new(store, Arc::new(LocalNodes::new(node))));
        (TempDir(root), web)
    }

    fn login(web: &PanelWeb, username: &str) -> (String, String) {
        let response = web.handle_at(
            &HttpRequest::new("POST", "/api/login")
                .with_json(&json!({ "username": username, "password": "secret-pass" })),
            10,
        );
        assert_eq!(response.status, 200, "{}", response.body_text());
        let body = response.json_value().unwrap();
        let csrf = body["csrf_token"].as_str().unwrap().to_string();
        let cookie = response
            .header("Set-Cookie")
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        (cookie, csrf)
    }

    #[test]
    fn new_panel_routes_work_and_check_control_access() {
        let (_root, web) = web_fixture();
        let (owner_cookie, owner_csrf) = login(&web, "owner");
        let (viewer_cookie, viewer_csrf) = login(&web, "viewer");
        let get_owner = |path: &str| {
            web.handle_at(
                &HttpRequest::new("GET", path).with_header("cookie", &owner_cookie),
                10,
            )
        };
        for path in [
            "/api/servers/s1/overview",
            "/api/servers/s1/players",
            "/api/servers/s1/mods",
            "/api/servers/s1/properties",
            "/api/servers/s1/startup",
            "/api/servers/s1/worlds",
            "/api/servers/s1/schedules",
            "/api/servers/s1/join",
        ] {
            let response = get_owner(path);
            assert_eq!(response.status, 200, "{path}: {}", response.body_text());
        }
        let overview = get_owner("/api/servers/s1/overview").json_value().unwrap();
        assert_eq!(overview["port"], 25571);
        assert_eq!(overview["can_control"], true);
        let mods = get_owner("/api/servers/s1/mods").json_value().unwrap();
        assert_eq!(mods["folder"], "plugins");
        assert_eq!(mods["files"].as_array().unwrap().len(), 1);

        let viewer_post = web.handle_at(
            &HttpRequest::new("POST", "/api/servers/s1/properties")
                .with_header("cookie", &viewer_cookie)
                .with_header("x-csrf-token", &viewer_csrf)
                .with_json(&json!({ "motd": "Nope" })),
            10,
        );
        assert_eq!(viewer_post.status, 403);

        let owner_post = web.handle_at(
            &HttpRequest::new("POST", "/api/servers/s1/properties")
                .with_header("cookie", &owner_cookie)
                .with_header("x-csrf-token", &owner_csrf)
                .with_json(&json!({ "motd": "Updated" })),
            10,
        );
        assert_eq!(owner_post.status, 200, "{}", owner_post.body_text());
        assert_eq!(owner_post.json_value().unwrap()["motd"], "Updated");

        let mkdir = web.handle_at(
            &HttpRequest::new("POST", "/api/servers/s1/files/mkdir")
                .with_header("cookie", &owner_cookie)
                .with_header("x-csrf-token", &owner_csrf)
                .with_json(&json!({ "path": "", "name": "backups2" })),
            10,
        );
        assert_eq!(mkdir.status, 200, "{}", mkdir.body_text());
        let player = web.handle_at(
            &HttpRequest::new("POST", "/api/servers/s1/players")
                .with_header("cookie", &owner_cookie)
                .with_header("x-csrf-token", &owner_csrf)
                .with_json(&json!({ "list": "whitelist", "action": "add", "name": "Alex" })),
            10,
        );
        assert_eq!(player.status, 200, "{}", player.body_text());
        assert_eq!(
            player.json_value().unwrap()["whitelist"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let command = web.handle_at(
            &HttpRequest::new("POST", "/api/servers/s1/command")
                .with_header("cookie", &owner_cookie)
                .with_header("x-csrf-token", &owner_csrf)
                .with_json(&json!({ "command": "say hi" })),
            10,
        );
        assert_eq!(command.status, 409);
    }
}
