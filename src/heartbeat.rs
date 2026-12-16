//! Anonymous running-server heartbeat.
//!
//! Once every interval the app sends a random install ID, its version, the
//! operating system and how many Minecraft servers are in the Running state to
//! the Crafthost site. That is the whole body. No server names, folders, ports,
//! player data, user name, hardware ID or machine fingerprint is read, stored
//! or sent. The site adds up the running counts for its live number.
//!
//! One worker thread owns the schedule and the HTTP call, so a slow or dead
//! network never touches the UI. Every failure is dropped: no dialog, no log,
//! no retry before the next interval. The setting stops the worker from making
//! a request, and `Drop` tells it to exit and sends one fail-safe stopped
//! heartbeat so the live counter drops without waiting for the two-minute
//! window.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::model;
use crate::update::{HTTP_CONNECT_TIMEOUT, HTTP_TIMEOUT};
use crate::version;

/// The one Crafthost-site route for the heartbeat. The host is taken from the
/// release-manifest URL, so the app never has a second site address to keep in
/// sync.
const HEARTBEAT_PATH: &str = "/api/instances/heartbeat";
/// Beside `config.json`, not inside any server folder. An executable update
/// replaces the program file and leaves this file untouched.
const INSTALL_ID_FILE: &str = "install-id";
const FIRST_DELAY: Duration = Duration::from_secs(3);
const INTERVAL: Duration = Duration::from_secs(60);
const TICK: Duration = Duration::from_millis(200);
const GOODBYE_TIMEOUT: Duration = Duration::from_secs(2);
/// The site clamps the count to this range too. A count above it is capped.
const MAX_RUNNING_SERVERS: u32 = 50;

/// Owns the on/off flag shared with the worker. `idle` is used by the CLI, the
/// terminal UI and headless tests; only the desktop constructor starts a
/// worker.
pub struct Heartbeat {
    enabled: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    running_servers: Arc<AtomicU32>,
    endpoint: String,
    data_dir: PathBuf,
    goodbye_started: Arc<AtomicBool>,
}

impl Heartbeat {
    /// No thread, no file access and no request. Used by every app that is not
    /// the desktop window.
    pub fn idle() -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(false)),
            running: Arc::new(AtomicBool::new(false)),
            running_servers: Arc::new(AtomicU32::new(0)),
            endpoint: String::new(),
            data_dir: PathBuf::new(),
            goodbye_started: Arc::new(AtomicBool::new(true)),
        }
    }

    /// Starts the one worker. This call itself does no file or network work;
    /// the first request is due three seconds later.
    pub fn start(enabled: bool) -> Self {
        Self::start_with(
            crate::update::MANIFEST_URL,
            &model::data_dir(),
            enabled,
            FIRST_DELAY,
        )
    }

    /// The same worker with the site address, the install-ID folder and the
    /// first delay injected. `start` uses the production values; the test runs
    /// it against a loopback server in a scratch folder, on Windows and Linux.
    fn start_with(manifest_url: &str, data_dir: &Path, enabled: bool, first: Duration) -> Self {
        let enabled = Arc::new(AtomicBool::new(enabled));
        let running = Arc::new(AtomicBool::new(true));
        let running_servers = Arc::new(AtomicU32::new(0));
        let worker_enabled = enabled.clone();
        let worker_running = running.clone();
        let worker_running_servers = running_servers.clone();
        let endpoint = endpoint_for(manifest_url);
        let dir = data_dir.to_path_buf();
        let worker_endpoint = endpoint.clone();
        let worker_dir = dir.clone();
        let _ = std::thread::Builder::new()
            .name("crafthost-heartbeat".to_string())
            .spawn(move || {
                run(
                    &worker_endpoint,
                    &worker_dir,
                    first,
                    &worker_enabled,
                    &worker_running,
                    &worker_running_servers,
                )
            });
        Self {
            enabled,
            running,
            running_servers,
            endpoint,
            data_dir: dir,
            goodbye_started: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Takes effect on the next worker tick. When this is false the worker
    /// makes no request at all.
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }

    /// Sets how many Minecraft servers are in the Running state. The next
    /// heartbeat reports this number, clamped to 0..=50.
    pub fn set_running_servers(&self, count: usize) {
        self.running_servers
            .store(clamp_running(count), Ordering::SeqCst);
    }

    /// The count the next heartbeat will report.
    pub fn running_servers(&self) -> u32 {
        self.running_servers.load(Ordering::SeqCst)
    }

    /// Sends one stopped heartbeat on a detached thread. This never waits for
    /// the network, logs nothing, ignores a spawn failure and runs at most once.
    /// The setting still wins: with sharing off no request is made. Called when
    /// a clean window close is allowed and again from `Drop` as a backstop.
    pub fn goodbye(&self) {
        if !self.enabled.load(Ordering::SeqCst) {
            return;
        }
        if self.goodbye_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let endpoint = self.endpoint.clone();
        let data_dir = self.data_dir.clone();
        let _ = std::thread::Builder::new()
            .name("crafthost-heartbeat-goodbye".to_string())
            .spawn(move || {
                let Ok(id) = install_id_in(&data_dir) else {
                    return;
                };
                let body = stopped_body_json(&id, version::VERSION, os_name());
                post(&endpoint, &body, GOODBYE_TIMEOUT);
            });
    }
}

impl Drop for Heartbeat {
    fn drop(&mut self) {
        self.goodbye();
        self.running.store(false, Ordering::SeqCst);
    }
}

fn run(
    endpoint: &str,
    data_dir: &Path,
    first: Duration,
    enabled: &AtomicBool,
    running: &AtomicBool,
    running_servers: &AtomicU32,
) {
    // The ID is created on first start even when sharing is off. It stays local
    // until a heartbeat is allowed.
    let id = install_id_in(data_dir).ok();
    run_loop(
        enabled,
        running,
        first,
        Instant::now,
        || std::thread::sleep(TICK),
        || {
            if let Some(id) = &id {
                let body = body_json(
                    id,
                    version::VERSION,
                    os_name(),
                    running_servers.load(Ordering::SeqCst),
                );
                post(endpoint, &body, HTTP_TIMEOUT);
            }
        },
    );
}

/// The timing part, with time and action injected so tests never sleep.
fn run_loop(
    enabled: &AtomicBool,
    running: &AtomicBool,
    first: Duration,
    mut now: impl FnMut() -> Instant,
    mut wait: impl FnMut(),
    mut send: impl FnMut(),
) {
    let mut schedule = Schedule::new(now(), first);
    while running.load(Ordering::SeqCst) {
        if enabled.load(Ordering::SeqCst) && schedule.due(now()) {
            send();
        }
        wait();
    }
}

struct Schedule {
    next: Instant,
}

impl Schedule {
    fn new(start: Instant, first: Duration) -> Self {
        Self {
            next: start + first,
        }
    }

    /// True once per due time. The next time is measured from this call, so a
    /// slow or failed request can never create a retry storm.
    fn due(&mut self, now: Instant) -> bool {
        if now < self.next {
            return false;
        }
        self.next = now + INTERVAL;
        true
    }
}

/// The site root is the update-feed URL without its file name.
fn endpoint_for(manifest_url: &str) -> String {
    let base = manifest_url
        .trim_end_matches('/')
        .trim_end_matches("/updates.json");
    format!("{base}{HEARTBEAT_PATH}")
}

fn os_name() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        std::env::consts::OS
    }
}

#[derive(Serialize)]
struct Body<'a> {
    id: &'a str,
    version: &'a str,
    os: &'a str,
    running: u32,
}

/// Exactly four fields, in this order. Kept as a struct so no accidental
/// field can be added by hand to a format string.
fn body_json(id: &str, version: &str, os: &str, running: u32) -> String {
    serde_json::to_string(&Body {
        id,
        version,
        os,
        running: running.min(MAX_RUNNING_SERVERS),
    })
    .unwrap_or_default()
}

fn clamp_running(count: usize) -> u32 {
    count.min(MAX_RUNNING_SERVERS as usize) as u32
}

#[derive(Serialize)]
struct StoppedBody<'a> {
    id: &'a str,
    version: &'a str,
    os: &'a str,
    stopped: bool,
}

/// The goodbye adds one boolean to the same heartbeat body. An older worker
/// ignores it and treats the message as a normal heartbeat; a worker that knows
/// the flag removes this install from the live count immediately.
fn stopped_body_json(id: &str, version: &str, os: &str) -> String {
    serde_json::to_string(&StoppedBody {
        id,
        version,
        os,
        stopped: true,
    })
    .unwrap_or_default()
}

/// Fire and forget. A timeout, a 404, a 500 and a closed port all land here
/// and are dropped. The caller never sees a result and nothing is logged.
fn post(endpoint: &str, body: &str, timeout: Duration) {
    let _ = ureq::post(endpoint)
        .config()
        .timeout_connect(Some(HTTP_CONNECT_TIMEOUT))
        .timeout_recv_response(Some(timeout))
        .timeout_global(Some(timeout))
        .build()
        .header("User-Agent", version::USER_AGENT)
        .header("Content-Type", "application/json")
        .send(body);
}

/// Reads the ID from `dir`, or makes one and writes it atomically. An invalid
/// or empty file is replaced; a good file is never changed.
fn install_id_in(dir: &Path) -> Result<String, String> {
    let path = dir.join(INSTALL_ID_FILE);
    if let Ok(text) = fs::read_to_string(&path) {
        let id = text.trim();
        if is_uuid_v4(id) {
            return Ok(id.to_string());
        }
    }

    let id = new_uuid_v4()?;
    fs::create_dir_all(dir)
        .map_err(|error| format!("could not create {}: {error}", dir.display()))?;
    let temp = path.with_extension("tmp");
    if let Err(error) = fs::write(&temp, format!("{id}\n")) {
        let _ = fs::remove_file(&temp);
        return Err(format!("could not write {}: {error}", temp.display()));
    }
    if let Err(error) = fs::rename(&temp, &path) {
        let _ = fs::remove_file(&temp);
        return Err(format!("could not replace {}: {error}", path.display()));
    }
    Ok(id)
}

fn is_uuid_v4(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
        && bytes[14].eq_ignore_ascii_case(&b'4')
        && matches!(bytes[19], b'8' | b'9' | b'a' | b'b' | b'A' | b'B')
}

fn new_uuid_v4() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    random_bytes(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    ))
}

#[cfg(windows)]
fn random_bytes(bytes: &mut [u8; 16]) -> Result<(), String> {
    use windows_sys::Win32::Security::Cryptography::{
        BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
    };
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status < 0 {
        return Err("the system random source failed".to_string());
    }
    Ok(())
}

#[cfg(not(windows))]
fn random_bytes(bytes: &mut [u8; 16]) -> Result<(), String> {
    use std::io::Read;
    fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(bytes))
        .map_err(|error| format!("the system random source failed: {error}"))
}

/// Test-only access to the install ID directory helper.
#[cfg(test)]
fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir =
        std::env::temp_dir().join(format!("crafthost-heartbeat-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn install_id_is_created_once_and_is_a_valid_uuid_v4() {
        let dir = temp_dir("install-id");
        let id = install_id_in(&dir).unwrap();
        assert!(is_uuid_v4(&id), "{id}");
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"));

        // Reloads, including after an executable update, read the same file.
        assert_eq!(install_id_in(&dir).unwrap(), id);
        assert_eq!(install_id_in(&dir).unwrap(), id);
        let stored = fs::read_to_string(dir.join(INSTALL_ID_FILE)).unwrap();
        assert_eq!(stored.trim(), id);
        assert!(
            !stored.contains(version::VERSION),
            "the install ID must not depend on the app version"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_corrupt_install_id_is_replaced_once() {
        let dir = temp_dir("corrupt-id");
        fs::write(dir.join(INSTALL_ID_FILE), "not-a-uuid").unwrap();
        let replacement = install_id_in(&dir).unwrap();
        assert!(is_uuid_v4(&replacement));
        assert_eq!(install_id_in(&dir).unwrap(), replacement);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_body_has_exactly_the_four_documented_fields() {
        let text = body_json(
            "7f1c2a44-0000-4000-8000-000000000000",
            "0.3.5",
            "windows",
            2,
        );
        assert_eq!(
            text,
            r#"{"id":"7f1c2a44-0000-4000-8000-000000000000","version":"0.3.5","os":"windows","running":2}"#
        );
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let object = value.as_object().unwrap();
        assert_eq!(object.len(), 4);
        assert_eq!(object["version"], "0.3.5");
        assert_eq!(object["os"], "windows");
        assert_eq!(object["id"], "7f1c2a44-0000-4000-8000-000000000000");
        assert_eq!(object["running"], 2);
        if cfg!(windows) {
            assert_eq!(os_name(), "windows");
        } else if cfg!(target_os = "linux") {
            assert_eq!(os_name(), "linux");
        }
    }

    #[test]
    fn the_running_count_is_zero_when_no_server_runs_and_clamped_to_fifty() {
        let zero = body_json("id", "0.3.9", "windows", 0);
        assert!(zero.ends_with(r#","running":0}"#), "{zero}");
        let high = body_json("id", "0.3.9", "windows", 999);
        assert!(high.ends_with(r#","running":50}"#), "{high}");

        let worker = Heartbeat::idle();
        assert_eq!(worker.running_servers(), 0);
        worker.set_running_servers(2);
        assert_eq!(worker.running_servers(), 2);
        worker.set_running_servers(999);
        assert_eq!(worker.running_servers(), 50);
    }

    #[test]
    fn the_endpoint_uses_the_update_site_and_the_one_path() {
        assert_eq!(
            endpoint_for("https://example.test/updates.json"),
            "https://example.test/api/instances/heartbeat"
        );
        assert_eq!(
            endpoint_for("http://127.0.0.1:1234/updates.json"),
            "http://127.0.0.1:1234/api/instances/heartbeat"
        );
        assert_eq!(
            endpoint_for(crate::update::MANIFEST_URL),
            "https://crafthost.freebuff.site/api/instances/heartbeat"
        );
    }

    #[test]
    fn the_first_send_is_after_three_seconds_and_then_each_sixty() {
        let start = Instant::now();
        let clock = Cell::new(0u64);
        let running = AtomicBool::new(true);
        let enabled = AtomicBool::new(true);
        let sends = RefCell::new(Vec::new());
        run_loop(
            &enabled,
            &running,
            FIRST_DELAY,
            || start + Duration::from_secs(clock.get()),
            || {
                clock.set(clock.get() + 1);
                if clock.get() > 200 {
                    running.store(false, Ordering::SeqCst);
                }
            },
            || sends.borrow_mut().push(clock.get()),
        );
        assert_eq!(&*sends.borrow(), &[3, 63, 123, 183]);
    }

    #[test]
    fn the_off_switch_makes_no_request_at_all() {
        let start = Instant::now();
        let clock = Cell::new(0u64);
        let running = AtomicBool::new(true);
        let enabled = AtomicBool::new(false);
        let sends = RefCell::new(Vec::new());
        run_loop(
            &enabled,
            &running,
            FIRST_DELAY,
            || start + Duration::from_secs(clock.get()),
            || {
                clock.set(clock.get() + 1);
                if clock.get() > 120 {
                    running.store(false, Ordering::SeqCst);
                }
            },
            || sends.borrow_mut().push(clock.get()),
        );
        assert!(sends.borrow().is_empty());
    }

    #[test]
    fn a_failed_request_is_retried_only_at_the_next_interval() {
        let start = Instant::now();
        let clock = Cell::new(0u64);
        let running = AtomicBool::new(true);
        let enabled = AtomicBool::new(true);
        let attempts = RefCell::new(Vec::new());
        run_loop(
            &enabled,
            &running,
            FIRST_DELAY,
            || start + Duration::from_secs(clock.get()),
            || {
                clock.set(clock.get() + 1);
                if clock.get() > 130 {
                    running.store(false, Ordering::SeqCst);
                }
            },
            || attempts.borrow_mut().push(clock.get()),
        );
        assert_eq!(&*attempts.borrow(), &[3, 63, 123]);
    }

    #[test]
    fn a_500_response_is_swallowed() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 2048];
            let read = stream.read(&mut request).unwrap_or(0);
            let request = String::from_utf8_lossy(&request[..read]).to_string();
            let _ = stream.write_all(
                b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            request
        });
        post(
            &format!("http://127.0.0.1:{port}/api/instances/heartbeat"),
            &body_json("id", "0.3.5", "windows", 0),
            Duration::from_secs(2),
        );
        let request = server.join().unwrap();
        assert!(
            request.starts_with("POST /api/instances/heartbeat HTTP/1.1"),
            "{request}"
        );
        assert!(
            request
                .to_ascii_lowercase()
                .contains("content-type: application/json"),
            "{request}"
        );
    }

    #[test]
    fn a_timeout_is_swallowed() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 2048];
            let _ = stream.read(&mut request);
            std::thread::sleep(Duration::from_millis(400));
        });
        post(
            &format!("http://127.0.0.1:{port}/api/instances/heartbeat"),
            &body_json("id", "0.3.5", "windows", 0),
            Duration::from_millis(100),
        );
        server.join().unwrap();
    }

    #[test]
    fn the_started_worker_posts_this_system_and_version() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let (mut stream, _) = loop {
                match listener.accept() {
                    Ok(pair) => break pair,
                    Err(error) if Instant::now() < deadline => {
                        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(error) => panic!("no heartbeat arrived: {error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            // Headers and body can arrive in separate segments.
            let mut request = Vec::new();
            let mut buffer = [0u8; 1024];
            loop {
                let read = stream.read(&mut buffer).unwrap_or(0);
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                let Some(head_end) = request.windows(4).position(|window| window == b"\r\n\r\n")
                else {
                    continue;
                };
                let header = String::from_utf8_lossy(&request[..head_end + 4]).to_string();
                let length = header
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .and_then(|value| value.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                if request.len() >= head_end + 4 + length {
                    break;
                }
            }
            let _ = stream.write_all(
                b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            String::from_utf8_lossy(&request).to_string()
        });
        let dir = temp_dir("started-worker");
        let worker = Heartbeat::start_with(
            &format!("http://127.0.0.1:{port}/updates.json"),
            &dir,
            true,
            Duration::from_millis(20),
        );
        let request = server.join().unwrap();
        drop(worker);
        assert!(
            request.starts_with("POST /api/instances/heartbeat HTTP/1.1"),
            "{request}"
        );
        let body = request.split("\r\n\r\n").nth(1).unwrap_or_default();
        let value: serde_json::Value =
            serde_json::from_str(body.trim()).expect("the heartbeat body is JSON");
        assert_eq!(value["os"], os_name(), "the platform must be named");
        assert_eq!(value["version"], version::VERSION);
        assert_eq!(value["running"], 0, "no server is running in this test");
        assert_eq!(value.as_object().unwrap().len(), 4);
        let id = value["id"].as_str().expect("an install id");
        assert!(is_uuid_v4(id), "{id}");
        assert_eq!(
            fs::read_to_string(dir.join(INSTALL_ID_FILE))
                .unwrap()
                .trim(),
            id,
            "the next start must reuse the same install id"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_started_worker_reports_the_current_running_server_count() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let (mut stream, _) = loop {
                match listener.accept() {
                    Ok(pair) => break pair,
                    Err(error) if Instant::now() < deadline => {
                        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(error) => panic!("no heartbeat arrived: {error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            let request = read_request(&mut stream);
            let _ = stream.write_all(
                b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            request
        });
        let dir = temp_dir("running-count");
        let worker = Heartbeat::start_with(
            &format!("http://127.0.0.1:{port}/updates.json"),
            &dir,
            true,
            Duration::from_millis(80),
        );
        worker.set_running_servers(2);
        let request = server.join().unwrap();
        drop(worker);
        let body = request.split("\r\n\r\n").nth(1).unwrap_or_default();
        let value: serde_json::Value =
            serde_json::from_str(body.trim()).expect("the heartbeat body is JSON");
        assert_eq!(value["running"], 2);
        assert_eq!(value.as_object().unwrap().len(), 4);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_closed_port_is_swallowed() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        post(
            &format!("http://127.0.0.1:{port}/api/instances/heartbeat"),
            &body_json("id", "0.3.5", "windows", 0),
            Duration::from_millis(200),
        );
    }

    fn read_request(stream: &mut std::net::TcpStream) -> String {
        let mut request = Vec::new();
        let mut buffer = [0u8; 1024];
        loop {
            let read = stream.read(&mut buffer).unwrap_or(0);
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
            let Some(head_end) = request.windows(4).position(|window| window == b"\r\n\r\n") else {
                continue;
            };
            let header = String::from_utf8_lossy(&request[..head_end + 4]).to_string();
            let length = header
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .and_then(|value| value.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            if request.len() >= head_end + 4 + length {
                break;
            }
        }
        String::from_utf8_lossy(&request).to_string()
    }

    fn wait_for_install_id(dir: &Path) -> String {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Ok(text) = fs::read_to_string(dir.join(INSTALL_ID_FILE)) {
                let id = text.trim().to_string();
                if is_uuid_v4(&id) {
                    return id;
                }
            }
            assert!(Instant::now() < deadline, "the install id was not created");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn the_goodbye_body_keeps_the_heartbeat_fields_and_adds_stopped_true() {
        let text = stopped_body_json("7f1c2a44-0000-4000-8000-000000000000", "0.3.9", "windows");
        assert_eq!(
            text,
            r#"{"id":"7f1c2a44-0000-4000-8000-000000000000","version":"0.3.9","os":"windows","stopped":true}"#
        );
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let object = value.as_object().unwrap();
        assert_eq!(object.len(), 4);
        assert_eq!(object["id"], "7f1c2a44-0000-4000-8000-000000000000");
        assert_eq!(object["version"], "0.3.9");
        assert_eq!(object["os"], "windows");
        assert_eq!(object["stopped"], true);
        // An old worker ignores the extra field and sees a normal heartbeat;
        // a worker that knows stopped=true removes this install immediately.
    }

    #[test]
    fn clean_exit_sends_stopped_heartbeat_for_the_same_install_id_without_waiting() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let (mut stream, _) = loop {
                match listener.accept() {
                    Ok(pair) => break pair,
                    Err(error) if Instant::now() < deadline => {
                        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(error) => panic!("no goodbye arrived: {error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            let request = read_request(&mut stream);
            let _ = stream.write_all(
                b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            request
        });
        let dir = temp_dir("goodbye");
        let worker = Heartbeat::start_with(
            &format!("http://127.0.0.1:{port}/updates.json"),
            &dir,
            true,
            Duration::from_secs(3600),
        );
        let id = wait_for_install_id(&dir);
        let started = Instant::now();
        drop(worker);
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "drop waited for the goodbye"
        );
        let request = server.join().unwrap();
        assert!(
            request.starts_with("POST /api/instances/heartbeat HTTP/1.1"),
            "{request}"
        );
        let body = request.split("\r\n\r\n").nth(1).unwrap_or_default();
        let value: serde_json::Value = serde_json::from_str(body.trim()).unwrap();
        let object = value.as_object().unwrap();
        assert_eq!(object.len(), 4);
        assert_eq!(value["id"], id.as_str());
        assert_eq!(value["version"], version::VERSION);
        assert_eq!(value["os"], os_name());
        assert_eq!(value["stopped"], true);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_slow_goodbye_never_blocks_drop_or_waits_for_the_reply() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_request(&mut stream);
            std::thread::sleep(Duration::from_millis(300));
            let _ = stream.write_all(
                b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        });
        let dir = temp_dir("slow-goodbye");
        let worker = Heartbeat::start_with(
            &format!("http://127.0.0.1:{port}/updates.json"),
            &dir,
            true,
            Duration::from_secs(3600),
        );
        wait_for_install_id(&dir);
        let started = Instant::now();
        drop(worker);
        assert!(
            started.elapsed() < Duration::from_millis(150),
            "a slow goodbye delayed exit"
        );
        server.join().unwrap();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failed_goodbye_is_swallowed_and_the_off_switch_sends_nothing() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let dir = temp_dir("failed-goodbye");
        let worker = Heartbeat::start_with(
            &format!("http://127.0.0.1:{port}/updates.json"),
            &dir,
            true,
            Duration::from_secs(3600),
        );
        wait_for_install_id(&dir);
        let started = Instant::now();
        drop(worker);
        assert!(started.elapsed() < Duration::from_millis(250));
        std::thread::sleep(Duration::from_millis(50));
        let _ = fs::remove_dir_all(dir);

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = temp_dir("off-goodbye");
        let worker = Heartbeat::start_with(
            &format!("http://127.0.0.1:{port}/updates.json"),
            &dir,
            false,
            Duration::from_secs(3600),
        );
        wait_for_install_id(&dir);
        drop(worker);
        std::thread::sleep(Duration::from_millis(150));
        match listener.accept() {
            Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock),
            Ok(_) => panic!("sharing is off but a goodbye was sent"),
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn goodbye_is_sent_at_most_once() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_request(&mut stream);
            let _ = stream.write_all(
                b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            std::thread::sleep(Duration::from_millis(250));
            listener.set_nonblocking(true).unwrap();
            match listener.accept() {
                Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock),
                Ok(_) => panic!("a second goodbye was sent"),
            }
        });
        let dir = temp_dir("once-goodbye");
        let worker = Heartbeat::start_with(
            &format!("http://127.0.0.1:{port}/updates.json"),
            &dir,
            true,
            Duration::from_secs(3600),
        );
        wait_for_install_id(&dir);
        worker.goodbye();
        worker.goodbye();
        drop(worker);
        server.join().unwrap();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_setting_defaults_on_and_survives_a_reload() {
        assert!(model::AppConfig::default().share_anonymous_usage.0);
        let fresh: model::AppConfig = serde_json::from_str("{}").unwrap();
        assert!(fresh.share_anonymous_usage.0);

        let off = model::AppConfig {
            share_anonymous_usage: model::AnonymousUsage(false),
            ..Default::default()
        };
        let text = serde_json::to_string(&off).unwrap();
        assert!(text.contains(r#""share_anonymous_usage":false"#));
        let restored: model::AppConfig = serde_json::from_str(&text).unwrap();
        assert!(!restored.share_anonymous_usage.0);
    }
}
