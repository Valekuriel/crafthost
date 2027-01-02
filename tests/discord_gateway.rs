//! End-to-end tests for the Discord bot against local fake servers. The token
//! in these tests is fake and never leaves the loopback connection.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crafthost::discord::{default_content, BotAction, BotControl, BotStatus, BotWorker};

const FAKE_TOKEN: &str = "fake-test-token.for-crafthost-tests.0123456789";

struct RecordingControl {
    actions: Mutex<Vec<(BotAction, bool, String)>>,
}

impl BotControl for RecordingControl {
    fn handle(&self, action: BotAction, allowed_control: bool, actor: &str) -> String {
        let text = match &action {
            BotAction::Status { .. } => "My Minecraft server: Online, 0 of 20 players.".to_string(),
            BotAction::Address { .. } => "No public invite address is active.".to_string(),
            BotAction::Start { .. } if allowed_control => "Start requested.".to_string(),
            BotAction::Stop { .. } if allowed_control => "Stop requested.".to_string(),
            _ => "Not allowed.".to_string(),
        };
        self.actions
            .lock()
            .unwrap()
            .push((action, allowed_control, actor.to_string()));
        text
    }
}

fn read_http_request(stream: &mut TcpStream) -> Option<(String, String)> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut raw = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        raw.extend_from_slice(&buffer[..read]);
        if let Some(head_end) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&raw[..head_end]).to_string();
            let length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if raw.len() >= head_end + 4 + length {
                let body =
                    String::from_utf8_lossy(&raw[head_end + 4..head_end + 4 + length]).to_string();
                return Some((head, body));
            }
        }
    }
    None
}

struct ApiServer {
    base: String,
    bodies: Arc<Mutex<Vec<(String, String)>>>,
    stop: Arc<AtomicBool>,
}

impl ApiServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_bodies = Arc::clone(&bodies);
        let thread_stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // The nonblocking listener can hand out nonblocking sockets
                        // on Windows; make each request socket blocking so a slow
                        // request is read instead of dropped.
                        stream.set_nonblocking(false).unwrap();
                        if let Some((head, body)) = read_http_request(&mut stream) {
                            let request_line = head.lines().next().unwrap_or("").to_string();
                            thread_bodies.lock().unwrap().push((request_line, body));
                            let _ = stream.write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]",
                            );
                            let _ = stream.flush();
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            base: format!("http://127.0.0.1:{port}"),
            bodies,
            stop,
        }
    }
}

impl Drop for ApiServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn write_server_frame(stream: &mut TcpStream, opcode: u8, payload: &[u8]) {
    let mut frame = vec![0x80 | opcode];
    if payload.len() < 126 {
        frame.push(payload.len() as u8);
    } else {
        frame.push(126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    let _ = stream.write_all(&frame);
    let _ = stream.flush();
}

fn send_json(stream: &mut TcpStream, value: serde_json::Value) {
    write_server_frame(stream, 0x1, value.to_string().as_bytes());
}

fn read_client_frame(stream: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut header = [0u8; 2];
    stream.read_exact(&mut header).ok()?;
    let opcode = header[0] & 0x0f;
    let masked = header[1] & 0x80 != 0;
    let mut length = (header[1] & 0x7f) as usize;
    if length == 126 {
        let mut bytes = [0u8; 2];
        stream.read_exact(&mut bytes).ok()?;
        length = u16::from_be_bytes(bytes) as usize;
    } else if length == 127 {
        let mut bytes = [0u8; 8];
        stream.read_exact(&mut bytes).ok()?;
        length = u64::from_be_bytes(bytes) as usize;
    }
    let mut mask = [0u8; 4];
    if masked {
        stream.read_exact(&mut mask).ok()?;
    }
    let mut payload = vec![0u8; length];
    stream.read_exact(&mut payload).ok()?;
    if masked {
        for (index, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[index % 4];
        }
    }
    Some((opcode, payload))
}

fn accept_ws(listener: &TcpListener) -> TcpStream {
    listener.set_nonblocking(false).unwrap();
    let (mut stream, _) = listener.accept().unwrap();
    let mut raw = Vec::new();
    let mut byte = [0u8; 1];
    while !raw.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        raw.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&raw);
    let key = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("sec-websocket-key")
                .then(|| value.trim().to_string())
        })
        .expect("websocket key");
    let mut input = key.into_bytes();
    input.extend_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, &input);
    let accept =
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, digest.as_ref());
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(response.as_bytes()).unwrap();
    stream.flush().unwrap();
    stream
}

fn identify_contains_token(frame: &(u8, Vec<u8>)) -> serde_json::Value {
    assert_eq!(frame.0, 0x1);
    let value: serde_json::Value = serde_json::from_slice(&frame.1).unwrap();
    value
}

#[test]
fn gateway_identifies_handles_commands_and_resumes_after_reconnect() {
    let api = ApiServer::start();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let ws_port = listener.local_addr().unwrap().port();
    let gateway_url = format!("ws://127.0.0.1:{ws_port}/?v=10&encoding=json");

    let server_api = api.base.clone();
    let server = std::thread::spawn(move || {
        // Connection 1: HELLO, IDENTIFY, READY, commands, authenticated start.
        let mut first = accept_ws(&listener);
        send_json(
            &mut first,
            serde_json::json!({"op": 10, "d": {"heartbeat_interval": 5000}}),
        );
        let identify = identify_contains_token(&read_client_frame(&mut first).unwrap());
        assert_eq!(identify["op"], 2);
        assert_eq!(identify["d"]["token"], FAKE_TOKEN);
        assert_eq!(identify["d"]["intents"], 1);
        send_json(
            &mut first,
            serde_json::json!({
                "op": 0, "s": 1, "t": "READY",
                "d": {
                    "session_id": "session-1",
                    "resume_gateway_url": "",
                    "user": {"username": "CrafthostTest"},
                    "application": {"id": "123456789012345678"}
                }
            }),
        );
        let interaction = serde_json::json!({
            "op": 0, "s": 2, "t": "INTERACTION_CREATE",
            "d": {
                "id": "interaction-1",
                "token": "fake-interaction-token",
                "type": 2,
                "data": {
                    "name": "status",
                    "options": [{"name": "server", "value": "Survival"}]
                },
                "member": {"permissions": "32", "user": {"username": "owner"}}
            }
        });
        send_json(&mut first, interaction);
        // Read the heartbeat or wait briefly; then force a reconnect.
        std::thread::sleep(Duration::from_millis(300));
        send_json(&mut first, serde_json::json!({"op": 7}));

        // Connection 2: RESUME with the old session.
        let mut second = accept_ws(&listener);
        send_json(
            &mut second,
            serde_json::json!({"op": 10, "d": {"heartbeat_interval": 5000}}),
        );
        let resume = identify_contains_token(&read_client_frame(&mut second).unwrap());
        assert_eq!(resume["op"], 6);
        assert_eq!(resume["d"]["session_id"], "session-1");
        assert_eq!(resume["d"]["token"], FAKE_TOKEN);
        send_json(
            &mut second,
            serde_json::json!({
                "op": 0, "s": 3, "t": "RESUMED", "d": {}
            }),
        );
        // An unauthorized start must be refused without calling the control.
        let denied = serde_json::json!({
            "op": 0, "s": 4, "t": "INTERACTION_CREATE",
            "d": {
                "id": "interaction-2",
                "token": "fake-interaction-token-2",
                "type": 2,
                "data": {"name": "start", "options": []},
                "member": {"permissions": "0", "user": {"username": "guest"}}
            }
        });
        send_json(&mut second, denied);
        std::thread::sleep(Duration::from_secs(2));
        let _ = server_api;
    });

    let control = Arc::new(RecordingControl {
        actions: Mutex::new(Vec::new()),
    });
    let mut worker = BotWorker::start(
        FAKE_TOKEN.to_string(),
        default_content(),
        control.clone(),
        &gateway_url,
        &api.base,
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some((line, body)) = api
            .bodies
            .lock()
            .unwrap()
            .iter()
            .find(|(_, body)| body.contains("My Minecraft server: Online"))
            .cloned()
        {
            assert!(
                line.contains("POST /interactions/interaction-1/fake-interaction-token/callback"),
                "unexpected request line: {line}"
            );
            assert!(body.contains("0 of 20 players"));
            break;
        }
        assert!(Instant::now() < deadline, "callback was not received");
        std::thread::sleep(Duration::from_millis(50));
    }
    // Wait for the resumed connection to process the denied start.
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if api
            .bodies
            .lock()
            .unwrap()
            .iter()
            .any(|(_, body)| body.contains("Manage Server permission"))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "permission reply was not received"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let actions = control.actions.lock().unwrap().clone();
    assert_eq!(actions.len(), 1);
    assert_eq!(
        actions[0].0,
        BotAction::Status {
            server: Some("Survival".to_string())
        }
    );
    assert!(api
        .bodies
        .lock()
        .unwrap()
        .iter()
        .any(|(line, _)| line.starts_with("PUT /applications/123456789012345678/commands")));
    let _ = &control;
    worker.stop();
    assert_eq!(worker.status(), BotStatus::Offline);
    let _ = server.join();
}

#[test]
fn headless_app_flow_saves_fake_token_connects_and_runs_commands() {
    let data = std::env::temp_dir().join(format!("crafthost-discord-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&data).unwrap();
    std::env::set_var("CRAFTHOST_DATA_DIR", &data);
    // This headless run uses the private-file fallback and must never read or
    // write a real Linux desktop keyring on a developer machine.
    std::env::set_var("CRAFTHOST_NO_SECRET_SERVICE", "1");

    let api = ApiServer::start();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let ws_port = listener.local_addr().unwrap().port();
    let gateway_url = format!("ws://127.0.0.1:{ws_port}/?v=10&encoding=json");
    std::thread::spawn(move || {
        let mut first = accept_ws(&listener);
        send_json(
            &mut first,
            serde_json::json!({"op": 10, "d": {"heartbeat_interval": 5000}}),
        );
        let identify = identify_contains_token(&read_client_frame(&mut first).unwrap());
        assert_eq!(identify["d"]["token"], FAKE_TOKEN);
        send_json(
            &mut first,
            serde_json::json!({
                "op": 0, "s": 1, "t": "READY",
                "d": {
                    "session_id": "e2e-session",
                    "user": {"username": "CrafthostFake"},
                    "application": {"id": "123456789012345678"}
                }
            }),
        );
        send_json(
            &mut first,
            serde_json::json!({
                "op": 0, "s": 2, "t": "INTERACTION_CREATE",
                "d": {
                    "id": "e2e-status",
                    "token": "fake-e2e-token",
                    "type": 2,
                    "data": {"name": "status", "options": []},
                    "member": {"permissions": "32", "user": {"username": "owner"}}
                }
            }),
        );
        std::thread::sleep(Duration::from_millis(250));
        send_json(
            &mut first,
            serde_json::json!({
                "op": 0, "s": 3, "t": "INTERACTION_CREATE",
                "d": {
                    "id": "e2e-stop",
                    "token": "fake-e2e-token",
                    "type": 2,
                    "data": {"name": "stop", "options": [{"name": "server", "value": "Test server"}]},
                    "member": {"permissions": "32", "user": {"username": "owner"}}
                }
            }),
        );
        std::thread::sleep(Duration::from_secs(5));
    });

    let ctx = egui::Context::default();
    let mut app = crafthost::app::App::new_without_heartbeat(&ctx);
    app.discord_bot.gateway_url = gateway_url;
    app.discord_bot.api_base = api.base.clone();
    app.cfg.servers.push(crafthost::model::ServerConfig::new(
        "Test server",
        data.join("server"),
    ));
    app.discord_bot.token_input = FAKE_TOKEN.to_string();
    app.discord_save_token();
    assert!(app.discord_bot.token_present);
    assert!(app.discord_bot.token_input.is_empty());
    assert_ne!(
        app.discord_bot.token_hint, FAKE_TOKEN,
        "the full token must never be shown"
    );
    assert_eq!(
        crafthost::discord::load_token(&data)
            .unwrap()
            .expect("saved token")
            .value,
        FAKE_TOKEN
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        app.poll_discord_bot();
        let bodies = api.bodies.lock().unwrap().clone();
        let status = bodies.iter().any(|(line, body)| {
            line.contains("POST /interactions/e2e-status/") && body.contains("Test server: Offline")
        });
        let stop = bodies.iter().any(|(line, body)| {
            line.contains("POST /interactions/e2e-stop/") && body.contains("already offline")
        });
        if status && stop {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "bot replies were not received: {bodies:?}; status={:?}",
            app.discord_bot.status
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(matches!(app.discord_bot.status, BotStatus::Online { .. }));
    // Removing the token stops the worker and clears the vault.
    app.discord_remove_token();
    assert!(!app.discord_bot.token_present);
    assert_eq!(crafthost::discord::load_token(&data).unwrap(), None);
    assert_eq!(app.discord_bot.status, BotStatus::Offline);
    let _ = std::fs::remove_dir_all(&data);
}
