use super::*;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use crate::audit;
use crate::files;
use crate::minecraft::JavaInstall;
use crate::model::{AppConfig, ServerConfig};
use crate::node::{ConsoleLine, NodeReply, NodeRequest, StartRequest};
use crate::panel_service::{LocalNodes, MemoryPanelStore};
use crate::runtime::{LogKind, Status, StopOutcome};
use crate::users::{hash_password, Role, ServerShare, ShareLevel, UserAccount};

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-web-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct FakeNode {
    status: Mutex<Status>,
    started: Mutex<Vec<StartRequest>>,
    stops: Mutex<u32>,
}

impl FakeNode {
    fn new() -> Self {
        Self {
            status: Mutex::new(Status::Stopped),
            started: Mutex::new(Vec::new()),
            stops: Mutex::new(0),
        }
    }

    fn status_value(&self) -> Status {
        *self
            .status
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn start_count(&self) -> usize {
        self.started
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .len()
    }
}

impl Node for FakeNode {
    fn execute(&self, request: NodeRequest) -> Result<NodeReply, String> {
        match request {
            NodeRequest::Status { .. } => Ok(NodeReply::Status(self.status_value())),
            NodeRequest::Start(request) => {
                self.started
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(request);
                *self
                    .status
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = Status::Running;
                Ok(NodeReply::Unit)
            }
            NodeRequest::Stop { .. } => {
                let mut status = self
                    .status
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if status.is_active() {
                    *status = Status::Stopped;
                    *self.stops.lock().unwrap_or_else(|error| error.into_inner()) += 1;
                    Ok(NodeReply::Stopped(StopOutcome::Sent))
                } else {
                    Ok(NodeReply::Stopped(StopOutcome::NotRunning))
                }
            }
            NodeRequest::Console { .. } => Ok(NodeReply::Console {
                lines: vec![ConsoleLine {
                    seq: 1,
                    kind: LogKind::System,
                    text: "Server ready".to_string(),
                }],
                cursor: 1,
                reset: false,
            }),
            NodeRequest::ListFiles { root, relative } => {
                files::list_directory(&root, &relative).map(NodeReply::Files)
            }
            NodeRequest::ReadFile { root, relative } => {
                files::read_text(&root, &relative).map(NodeReply::Text)
            }
            NodeRequest::WriteFile {
                root,
                relative,
                original,
                text,
            } => files::write_text_checked(&root, &relative, &original, &text)
                .map(|_| NodeReply::Unit),
            NodeRequest::ListBackups { server_dir } => {
                Ok(NodeReply::Backups(crate::backup::list(&server_dir)))
            }
            NodeRequest::CreateBackup(request) => crate::backup::create(
                &request.server_dir,
                &request.context,
                &request.level,
                request.world_only,
                request.reason,
            )
            .map(NodeReply::BackupCreated)
            .map_err(|error| format!("{error:#}")),
            NodeRequest::DeleteBackup { path } => crate::backup::delete(&path)
                .map(|_| NodeReply::Unit)
                .map_err(|error| format!("{error:#}")),
            NodeRequest::ScanJava { .. } => Ok(NodeReply::JavaInstalls(vec![JavaInstall {
                path: "java".to_string(),
                version: Some("21.0.1".to_string()),
            }])),
            NodeRequest::ServerJavaRuntime { .. } => Ok(NodeReply::JavaRuntime(None)),
            _ => Err("unexpected node request in web panel test".to_string()),
        }
    }
}

struct Fixture {
    root: Scratch,
    web: Arc<PanelWeb>,
    store: Arc<MemoryPanelStore>,
    node: Arc<FakeNode>,
    server_dir: PathBuf,
}

fn test_data(server_dir: &Path) -> PanelData {
    let hash = hash_password("secret-pass").unwrap();
    let owner = UserAccount {
        id: "u-owner".to_string(),
        username: "owner".to_string(),
        role: Role::Owner,
        password_hash: hash.clone(),
        created_at: 1,
    };
    let viewer = UserAccount {
        id: "u-viewer".to_string(),
        username: "viewer".to_string(),
        role: Role::User,
        password_hash: hash.clone(),
        created_at: 1,
    };
    let outsider = UserAccount {
        id: "u-outsider".to_string(),
        username: "outsider".to_string(),
        role: Role::User,
        password_hash: hash,
        created_at: 1,
    };
    let mut server = ServerConfig::new("Survival", server_dir.to_path_buf());
    server.id = "s1".to_string();
    server.owner = owner.id.clone();
    server.version = "1.21.4".to_string();
    server.software = "Paper".to_string();
    PanelData {
        users: vec![owner, viewer, outsider],
        config: AppConfig {
            servers: vec![server],
            shares: vec![ServerShare {
                server_id: "s1".to_string(),
                user_id: "u-viewer".to_string(),
                access: ShareLevel::View,
            }],
            ..Default::default()
        },
        // Existing desktop and CLI sessions must stay untouched by web sign-in.
        session: Some("u-owner".to_string()),
        cli_session: Some("u-viewer".to_string()),
        ..Default::default()
    }
}

fn fixture(name: &str) -> Fixture {
    let root = Scratch::new(name);
    let server_dir = root.path().join("server");
    fs::create_dir_all(server_dir.join("world")).unwrap();
    fs::write(server_dir.join("world").join("level.dat"), b"world").unwrap();
    fs::write(
        server_dir.join("server.properties"),
        "server-port=25570\nlevel-name=world\n",
    )
    .unwrap();
    fs::create_dir_all(server_dir.join("plugins")).unwrap();
    fs::write(
        server_dir.join("plugins").join("config.yml"),
        "motd: Hello\n",
    )
    .unwrap();
    fs::write(root.path().join("secret.txt"), "top secret").unwrap();
    let data = test_data(&server_dir);
    let store = Arc::new(MemoryPanelStore::new(data));
    let node = Arc::new(FakeNode::new());
    let web = Arc::new(PanelWeb::new(
        store.clone(),
        Arc::new(LocalNodes::new(node.clone())),
    ));
    Fixture {
        root,
        web,
        store,
        node,
        server_dir,
    }
}

struct Session {
    cookie: String,
    csrf: String,
    token: String,
}

fn login_post(username: &str, password: &str) -> HttpRequest {
    HttpRequest::new("POST", "/api/login")
        .with_remote_ip(IpAddr::V4(Ipv4Addr::LOCALHOST))
        .with_json(&json!({ "username": username, "password": password }))
}

fn login_at(web: &PanelWeb, username: &str, now: i64) -> Session {
    let response = web.handle_at(&login_post(username, "secret-pass"), now);
    assert_eq!(response.status, 200, "{}", response.body_text());
    let body = response.json_value().unwrap();
    let csrf = body["csrf_token"].as_str().unwrap().to_string();
    let set_cookie = response.header("Set-Cookie").unwrap();
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("Secure"));
    assert!(set_cookie.contains("SameSite=Strict"));
    assert!(set_cookie.contains("Path=/"));
    let cookie = set_cookie.split(';').next().unwrap().to_string();
    let token = cookie
        .strip_prefix("crafthost_panel_session=")
        .unwrap()
        .to_string();
    Session {
        cookie,
        csrf,
        token,
    }
}

fn get(path: &str, session: &Session) -> HttpRequest {
    HttpRequest::new("GET", path).with_header("cookie", &session.cookie)
}

fn post(path: &str, session: &Session, body: Value) -> HttpRequest {
    HttpRequest::new("POST", path)
        .with_header("cookie", &session.cookie)
        .with_header("x-csrf-token", &session.csrf)
        .with_remote_ip(IpAddr::V4(Ipv4Addr::LOCALHOST))
        .with_json(&body)
}

fn audit_actions(web: &PanelWeb) -> Vec<String> {
    web.store()
        .load()
        .unwrap()
        .audit
        .into_iter()
        .map(|entry| entry.action)
        .collect()
}

#[test]
fn static_bundle_serves_html_css_and_js_with_security_headers() {
    let fx = fixture("static");
    let html = fx.web.handle(&HttpRequest::new("GET", "/"));
    assert_eq!(html.status, 200);
    assert!(html.body_text().contains("Crafthost Panel"));
    assert!(html.body_text().contains("/assets/panel.css"));
    assert!(html.body_text().contains("/assets/panel.js"));
    assert_eq!(html.header("X-Content-Type-Options"), Some("nosniff"));
    assert_eq!(html.header("X-Frame-Options"), Some("DENY"));
    assert!(html.header("Content-Security-Policy").is_some());
    assert_eq!(html.header("Cache-Control"), Some("no-store"));
    let css = fx.web.handle(&HttpRequest::new("GET", "/assets/panel.css"));
    assert_eq!(css.status, 200);
    assert!(css.body_text().contains("--accent: #d9a441"));
    assert!(css.body_text().contains("table.dense"));
    let js = fx.web.handle(&HttpRequest::new("GET", "/assets/panel.js"));
    assert_eq!(js.status, 200);
    assert!(js.body_text().contains("X-CSRF-Token"));
    assert_eq!(
        fx.web
            .handle(&HttpRequest::new("POST", "/assets/panel.js"))
            .status,
        405
    );
}

#[test]
fn owner_sign_in_creates_a_hashed_web_session_separate_from_desktop_and_cli() {
    let fx = fixture("login");
    let session = login_at(&fx.web, "owner", 1_000);
    let data = fx.store.snapshot();
    assert_eq!(data.web_sessions.len(), 1);
    let stored = &data.web_sessions[0];
    assert_ne!(stored.token_hash, session.token);
    assert_eq!(stored.token_hash, hash_token(&session.token));
    assert_eq!(stored.token_hash.len(), 64);
    assert_eq!(stored.csrf_token, session.csrf);
    assert_ne!(stored.csrf_token, session.token);
    assert_eq!(stored.user_id, "u-owner");
    assert_eq!(data.session.as_deref(), Some("u-owner"));
    assert_eq!(data.cli_session.as_deref(), Some("u-viewer"));
    let audit = data.audit.last().unwrap();
    assert_eq!(audit.action, audit::action::SIGN_IN);
    assert_eq!(audit.actor, "owner");
    assert_eq!(audit.actor_id, "u-owner");
    let raw = fx.web.handle_at(&login_post("owner", "secret-pass"), 1_001);
    assert_eq!(raw.status, 200);
    assert!(!raw.body_text().contains(&session.token));
    let second = login_at(&fx.web, "owner", 1_002);
    assert_ne!(second.token, session.token);
    assert_ne!(second.csrf, session.csrf);
    assert_eq!(fx.store.snapshot().web_sessions.len(), 3);

    let info = fx.web.handle_at(&get("/api/session", &session), 1_002);
    assert_eq!(info.status, 200);
    let body = info.json_value().unwrap();
    assert_eq!(body["authenticated"], true);
    assert_eq!(body["user"]["username"], "owner");
    assert_eq!(body["csrf_token"], session.csrf.as_str());

    let anonymous = fx
        .web
        .handle_at(&HttpRequest::new("GET", "/api/session"), 1_002);
    assert_eq!(anonymous.status, 401);
    let wrong = HttpRequest::new("GET", "/api/session")
        .with_header("cookie", "crafthost_panel_session=not-a-real-token");
    let response = fx.web.handle_at(&wrong, 1_002);
    assert_eq!(response.status, 401);
    assert!(response.header("Set-Cookie").unwrap().contains("Max-Age=0"));
    let servers = fx.web.handle_at(&get("/api/servers", &session), 1_002);
    assert_eq!(servers.status, 200);
    assert_eq!(
        servers.json_value().unwrap()["servers"][0]["name"],
        "Survival"
    );
}

#[test]
fn passwordless_account_cannot_sign_in_from_the_web_panel() {
    let _root = Scratch::new("passwordless");
    let mut data = PanelData::default();
    data.users.push(UserAccount {
        id: "u1".to_string(),
        username: "owner".to_string(),
        role: Role::Owner,
        password_hash: String::new(),
        created_at: 1,
    });
    let store = Arc::new(MemoryPanelStore::new(data));
    let web = PanelWeb::new(
        store.clone(),
        Arc::new(LocalNodes::new(Arc::new(FakeNode::new()))),
    );
    for password in ["", "anything"] {
        let response = web.handle_at(
            &HttpRequest::new("POST", "/api/login")
                .with_remote_ip(IpAddr::V4(Ipv4Addr::LOCALHOST))
                .with_json(&json!({ "username": "owner", "password": password })),
            1_000,
        );
        assert_eq!(response.status, 401, "{}", response.body_text());
    }
    assert!(store.snapshot().web_sessions.is_empty());
}

#[test]
fn csrf_is_required_for_start_stop_and_file_writes() {
    let fx = fixture("csrf");
    let session = login_at(&fx.web, "owner", 1_000);

    let no_csrf = HttpRequest::new("POST", "/api/servers/s1/start")
        .with_header("cookie", &session.cookie)
        .with_json(&json!({}));
    assert_eq!(fx.web.handle_at(&no_csrf, 1_001).status, 403);
    let wrong_csrf = HttpRequest::new("POST", "/api/servers/s1/start")
        .with_header("cookie", &session.cookie)
        .with_header("x-csrf-token", "wrong")
        .with_json(&json!({}));
    assert_eq!(fx.web.handle_at(&wrong_csrf, 1_001).status, 403);
    assert_eq!(fx.node.start_count(), 0);
    assert_eq!(fx.node.status_value(), Status::Stopped);

    let start = fx
        .web
        .handle_at(&post("/api/servers/s1/start", &session, json!({})), 1_002);
    assert_eq!(start.status, 200, "{}", start.body_text());
    assert_eq!(start.json_value().unwrap()["status"], "running");
    assert_eq!(fx.node.status_value(), Status::Running);
    let started = fx.node.started.lock().unwrap()[0].clone();
    assert_eq!(started.java, "java");
    assert_eq!(started.port, 25570);

    let console = fx
        .web
        .handle_at(&get("/api/servers/s1/console?after=0", &session), 1_003);
    assert_eq!(console.status, 200);
    let console_body = console.json_value().unwrap();
    assert_eq!(console_body["lines"][0]["text"], "Server ready");
    assert_eq!(console_body["status"], "running");

    let file_path = "/api/servers/s1/file";
    let no_csrf_write = HttpRequest::new("POST", file_path)
        .with_header("cookie", &session.cookie)
        .with_json(&json!({
            "path": "plugins/config.yml",
            "expected": "motd: Hello\n",
            "text": "motd: Changed\n"
        }));
    assert_eq!(fx.web.handle_at(&no_csrf_write, 1_004).status, 403);
    assert_eq!(
        fs::read_to_string(fx.server_dir.join("plugins").join("config.yml")).unwrap(),
        "motd: Hello\n"
    );

    let stop = fx
        .web
        .handle_at(&post("/api/servers/s1/stop", &session, json!({})), 1_005);
    assert_eq!(stop.status, 200, "{}", stop.body_text());
    assert_eq!(fx.node.status_value(), Status::Stopped);
    let actions = audit_actions(&fx.web);
    assert!(actions.contains(&audit::action::SERVER_START.to_string()));
    assert!(actions.contains(&audit::action::SERVER_STOP.to_string()));
}

#[test]
fn sign_in_rate_limit_blocks_after_five_failures_and_expires() {
    let fx = fixture("ratelimit");
    let now = 10_000;
    for attempt in 1..=LOGIN_MAX_FAILURES {
        let response = fx.web.handle_at(&login_post("owner", "wrong"), now);
        assert_eq!(response.status, 401, "attempt {attempt}");
    }
    let blocked = fx
        .web
        .handle_at(&login_post("owner", "secret-pass"), now + 1);
    assert_eq!(blocked.status, 429);
    assert!(blocked.header("Retry-After").is_some());
    assert!(fx.store.snapshot().web_sessions.is_empty());

    let later = now + LOGIN_WINDOW_SECS + 1;
    let ok = fx.web.handle_at(&login_post("owner", "secret-pass"), later);
    assert_eq!(ok.status, 200, "{}", ok.body_text());
    assert_eq!(fx.store.snapshot().web_sessions.len(), 1);
}

#[test]
fn file_api_rejects_path_traversal_and_keeps_valid_paths_working() {
    let fx = fixture("traversal");
    let session = login_at(&fx.web, "owner", 1_000);
    let bad_paths = [
        "..",
        "../secret.txt",
        "..%2Fsecret.txt",
        "%2e%2e%2fsecret.txt",
        "plugins%2F..%2F..%2Fsecret.txt",
        "..%5Csecret.txt",
        "%2Fetc%2Fpasswd",
        "C%3A%2FWindows%2Fwin.ini",
        "%2e%2e%2f%2e%2e%2fsecret.txt",
        "a%00b",
    ];
    for path in bad_paths {
        let list = fx.web.handle_at(
            &get(&format!("/api/servers/s1/files?path={path}"), &session),
            1_001,
        );
        assert_eq!(list.status, 400, "list path {path}: {}", list.body_text());
        let read = fx.web.handle_at(
            &get(&format!("/api/servers/s1/file?path={path}"), &session),
            1_001,
        );
        assert_eq!(read.status, 400, "read path {path}: {}", read.body_text());
        assert!(!read.body_text().contains("top secret"));
    }
    let write = fx.web.handle_at(
        &post(
            "/api/servers/s1/file",
            &session,
            json!({ "path": "../escaped.txt", "text": "escaped" }),
        ),
        1_002,
    );
    assert_eq!(write.status, 400);
    assert!(!fx.root.path().join("escaped.txt").exists());
    assert!(!fx.server_dir.join("escaped.txt").exists());

    let list = fx
        .web
        .handle_at(&get("/api/servers/s1/files?path=", &session), 1_003);
    assert_eq!(list.status, 200, "{}", list.body_text());
    let entries = list.json_value().unwrap()["entries"].clone();
    assert!(entries
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"] == "plugins" && entry["is_dir"] == true));
    let read = fx.web.handle_at(
        &get("/api/servers/s1/file?path=plugins%2Fconfig.yml", &session),
        1_003,
    );
    assert_eq!(read.status, 200);
    assert_eq!(read.json_value().unwrap()["text"], "motd: Hello\n");
}

#[test]
fn request_size_limits_reject_large_bodies_headers_and_editor_text() {
    let fx = fixture("sizelimit");
    let session = login_at(&fx.web, "owner", 1_000);
    let mut huge = post("/api/servers/s1/file", &session, json!({}));
    huge.body = vec![b'a'; MAX_BODY_BYTES + 1];
    let response = fx.web.handle_at(&huge, 1_001);
    assert_eq!(response.status, 413);

    let too_big_text = "a".repeat(files::MAX_EDIT_BYTES as usize + 1);
    let editor = fx.web.handle_at(
        &post(
            "/api/servers/s1/file",
            &session,
            json!({
                "path": "plugins/config.yml",
                "expected": "motd: Hello\n",
                "text": too_big_text
            }),
        ),
        1_002,
    );
    assert_eq!(editor.status, 400, "{}", editor.body_text());

    let mut header = format!(
        "POST /api/servers/s1/file HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n",
        MAX_BODY_BYTES + 1
    )
    .into_bytes();
    header.extend_from_slice(b"{}");
    let error = read_http_request(&mut Cursor::new(header), None).unwrap_err();
    assert_eq!(error.status, 413);

    let oversized_header = vec![b'x'; MAX_HEADER_BYTES + 512];
    let error = read_http_request(&mut Cursor::new(oversized_header), None).unwrap_err();
    assert_eq!(error.status, 431);

    let mut login = login_post("owner", "secret-pass");
    login.body = vec![b'{'; MAX_LOGIN_BODY_BYTES + 1];
    assert_eq!(fx.web.handle_at(&login, 1_003).status, 413);
}

#[test]
fn http_parser_reads_valid_requests_and_refuses_bad_framing_without_sockets() {
    let raw = b"POST /api/login HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}";
    let request = read_http_request(
        &mut Cursor::new(&raw[..]),
        Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
    )
    .unwrap();
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/api/login");
    assert_eq!(request.query, "");
    assert_eq!(request.body, b"{}");
    assert_eq!(request.header("content-type"), Some("application/json"));

    let get = read_http_request(
        &mut Cursor::new(&b"GET /api/servers?x=1 HTTP/1.1\r\n\r\n"[..]),
        None,
    )
    .unwrap();
    assert_eq!(get.path, "/api/servers");
    assert_eq!(get.query, "x=1");

    let chunked = b"POST /api/login HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n";
    assert_eq!(
        read_http_request(&mut Cursor::new(&chunked[..]), None)
            .unwrap_err()
            .status,
        400
    );
    let bad_line = b"BROKEN\r\n\r\n";
    assert_eq!(
        read_http_request(&mut Cursor::new(&bad_line[..]), None)
            .unwrap_err()
            .status,
        400
    );
    let long_target = format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(MAX_TARGET_BYTES + 1));
    assert_eq!(
        read_http_request(&mut Cursor::new(long_target.as_bytes()), None)
            .unwrap_err()
            .status,
        414
    );
    let ambiguous = b"POST /x HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n";
    assert_eq!(
        read_http_request(&mut Cursor::new(&ambiguous[..]), None)
            .unwrap_err()
            .status,
        400
    );
    let huge_text_under_body_limit = "b".repeat(MAX_BODY_BYTES + 10);
    assert!(huge_text_under_body_limit.len() > MAX_BODY_BYTES);
}

#[test]
fn shares_limit_every_web_operation_and_hide_other_servers() {
    let fx = fixture("shares");
    let viewer = login_at(&fx.web, "viewer", 1_000);
    let servers = fx.web.handle_at(&get("/api/servers", &viewer), 1_001);
    assert_eq!(servers.status, 200);
    let body = servers.json_value().unwrap();
    assert_eq!(body["servers"].as_array().unwrap().len(), 1);
    assert_eq!(body["servers"][0]["access"], "view");
    assert_eq!(body["servers"][0]["can_control"], false);

    let list = fx
        .web
        .handle_at(&get("/api/servers/s1/files?path=", &viewer), 1_001);
    assert_eq!(list.status, 200);
    let read = fx.web.handle_at(
        &get("/api/servers/s1/file?path=plugins%2Fconfig.yml", &viewer),
        1_001,
    );
    assert_eq!(read.status, 200);
    let console = fx
        .web
        .handle_at(&get("/api/servers/s1/console", &viewer), 1_001);
    assert_eq!(console.status, 200);

    assert_eq!(
        fx.web
            .handle_at(&post("/api/servers/s1/start", &viewer, json!({})), 1_002)
            .status,
        403
    );
    assert_eq!(
        fx.web
            .handle_at(&post("/api/servers/s1/stop", &viewer, json!({})), 1_002)
            .status,
        403
    );
    assert_eq!(
        fx.web
            .handle_at(
                &post(
                    "/api/servers/s1/file",
                    &viewer,
                    json!({
                        "path": "plugins/config.yml",
                        "expected": "motd: Hello\n",
                        "text": "hacked"
                    }),
                ),
                1_002,
            )
            .status,
        403
    );
    assert_eq!(
        fx.web
            .handle_at(&post("/api/servers/s1/backups", &viewer, json!({})), 1_002)
            .status,
        403
    );
    assert_eq!(fx.node.start_count(), 0);
    assert_eq!(
        fs::read_to_string(fx.server_dir.join("plugins").join("config.yml")).unwrap(),
        "motd: Hello\n"
    );
    let actions = audit_actions(&fx.web);
    assert!(!actions.contains(&audit::action::SERVER_START.to_string()));
    assert!(!actions.contains(&audit::action::FILE_EDIT.to_string()));
    assert!(!actions.contains(&audit::action::BACKUP_CREATE.to_string()));

    let outsider = login_at(&fx.web, "outsider", 1_000);
    let servers = fx.web.handle_at(&get("/api/servers", &outsider), 1_001);
    assert_eq!(servers.status, 200);
    assert_eq!(
        servers.json_value().unwrap()["servers"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    for path in [
        "/api/servers/s1/console",
        "/api/servers/s1/files?path=",
        "/api/servers/s1/file?path=server.properties",
        "/api/servers/s1/backups",
    ] {
        assert_eq!(
            fx.web.handle_at(&get(path, &outsider), 1_001).status,
            403,
            "{path}"
        );
    }
    assert_eq!(
        fx.web
            .handle_at(&post("/api/servers/s1/start", &outsider, json!({})), 1_002)
            .status,
        403
    );
}

#[test]
fn backups_files_and_logout_round_trip_with_shared_audit() {
    let fx = fixture("roundtrip");
    let session = login_at(&fx.web, "owner", 1_000);

    let empty = fx
        .web
        .handle_at(&get("/api/servers/s1/backups", &session), 1_001);
    assert_eq!(empty.status, 200);
    assert_eq!(
        empty.json_value().unwrap()["backups"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    let created = fx
        .web
        .handle_at(&post("/api/servers/s1/backups", &session, json!({})), 1_002);
    assert_eq!(created.status, 200, "{}", created.body_text());
    let backup = created.json_value().unwrap();
    let name = backup["name"].as_str().unwrap().to_string();
    assert!(name.ends_with(".zip"), "{name}");
    assert_eq!(backup["reason"], "Manual");
    assert!(fx.server_dir.join("backups").join(&name).is_file());

    let listed = fx
        .web
        .handle_at(&get("/api/servers/s1/backups", &session), 1_003);
    assert_eq!(listed.status, 200);
    assert_eq!(
        listed.json_value().unwrap()["backups"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let data = fx.store.snapshot();
    assert_eq!(data.backups.get("s1").map(Vec::len), Some(1));

    let bad_delete = fx.web.handle_at(
        &post(
            "/api/servers/s1/backups/delete",
            &session,
            json!({ "name": "../" }),
        ),
        1_004,
    );
    assert_eq!(bad_delete.status, 400);
    let deleted = fx.web.handle_at(
        &post(
            "/api/servers/s1/backups/delete",
            &session,
            json!({ "name": name }),
        ),
        1_005,
    );
    assert_eq!(deleted.status, 200, "{}", deleted.body_text());
    assert!(!fx.server_dir.join("backups").join(&name).is_file());
    assert!(!fx.store.snapshot().backups.contains_key("s1"));

    let opened = fx.web.handle_at(
        &get("/api/servers/s1/file?path=plugins%2Fconfig.yml", &session),
        1_006,
    );
    assert_eq!(opened.status, 200);
    assert_eq!(opened.json_value().unwrap()["text"], "motd: Hello\n");
    let saved = fx.web.handle_at(
        &post(
            "/api/servers/s1/file",
            &session,
            json!({
                "path": "plugins/config.yml",
                "expected": "motd: Hello\n",
                "text": "motd: Changed\n"
            }),
        ),
        1_007,
    );
    assert_eq!(saved.status, 200, "{}", saved.body_text());
    assert_eq!(
        fs::read_to_string(fx.server_dir.join("plugins").join("config.yml")).unwrap(),
        "motd: Changed\n"
    );
    let stale = fx.web.handle_at(
        &post(
            "/api/servers/s1/file",
            &session,
            json!({
                "path": "plugins/config.yml",
                "expected": "motd: Hello\n",
                "text": "motd: Lost\n"
            }),
        ),
        1_008,
    );
    assert_eq!(stale.status, 409, "{}", stale.body_text());
    assert_eq!(
        fs::read_to_string(fx.server_dir.join("plugins").join("config.yml")).unwrap(),
        "motd: Changed\n"
    );

    let actions = audit_actions(&fx.web);
    assert!(actions.contains(&audit::action::BACKUP_CREATE.to_string()));
    assert!(actions.contains(&audit::action::BACKUP_DELETE.to_string()));
    assert!(actions.contains(&audit::action::FILE_EDIT.to_string()));

    let no_csrf_logout = HttpRequest::new("POST", "/api/logout")
        .with_header("cookie", &session.cookie)
        .with_json(&json!({}));
    assert_eq!(fx.web.handle_at(&no_csrf_logout, 1_009).status, 403);
    let logout = fx
        .web
        .handle_at(&post("/api/logout", &session, json!({})), 1_010);
    assert_eq!(logout.status, 200);
    assert!(logout.header("Set-Cookie").unwrap().contains("Max-Age=0"));
    assert!(fx.store.snapshot().web_sessions.is_empty());
    assert_eq!(fx.store.snapshot().session.as_deref(), Some("u-owner"));
    assert_eq!(
        fx.web
            .handle_at(&get("/api/session", &session), 1_011)
            .status,
        401
    );
    assert_eq!(
        fx.web
            .handle_at(&get("/api/servers", &session), 1_011)
            .status,
        401
    );
    assert!(audit_actions(&fx.web).contains(&audit::action::SIGN_OUT.to_string()));
}

#[test]
fn web_session_expires_and_cookie_flags_stay_strict() {
    let fx = fixture("expiry");
    let session = login_at(&fx.web, "owner", 5_000);
    let valid_until = 5_000 + SESSION_TTL_SECS - 1;
    assert_eq!(
        fx.web
            .handle_at(&get("/api/session", &session), valid_until)
            .status,
        200
    );
    assert_eq!(
        fx.web
            .handle_at(&get("/api/session", &session), 5_000 + SESSION_TTL_SECS)
            .status,
        401
    );
    assert_eq!(fx.store.snapshot().web_sessions.len(), 1);
}

#[test]
fn loopback_guard_rejects_any_non_loopback_address_without_binding() {
    assert!(ensure_loopback(IpAddr::V4(Ipv4Addr::LOCALHOST)).is_ok());
    assert!(ensure_loopback("::1".parse().unwrap()).is_ok());
    for bad in ["0.0.0.0", "192.168.1.20", "10.0.0.5", "::"] {
        let ip: IpAddr = bad.parse().unwrap();
        assert!(ensure_loopback(ip).is_err(), "{bad}");
    }
    assert!(loopback_addr(8443).ip().is_loopback());
    assert_eq!(loopback_addr(8443).port(), 8443);
    assert!(validate_port(0).is_err());
    assert!(validate_port(8443).is_ok());
}
