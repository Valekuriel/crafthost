//! A tiny HTTP host for merged required resource packs.
//!
//! Firewall rule: this module is the only place that may bind a non-loopback
//! address. It does so only when the owner ticks the network-sharing box in the
//! serve panel, and the checkbox tells them Windows may ask for network access.
//! Every other caller, every start and every test uses `127.0.0.1`.
//!
//! The listener serves the finished ZIP to this computer by default. When LAN
//! sharing is explicitly turned on it is also reachable on the local network,
//! and a playit raw-TCP tunnel can point at the same port.

use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crate::content_install;

pub struct PackHost {
    port: u16,
    address: SocketAddr,
    lan: bool,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl PackHost {
    /// Start the host. `lan` must come from an explicit owner choice; it binds
    /// all interfaces only when true. The default and every test pass false.
    pub fn start(root: PathBuf, lan: bool) -> Result<Self, String> {
        // firewall: LAN opt-in only. A false value binds loopback and cannot
        // make Windows ask for network access.
        let bind = if lan {
            SocketAddr::from(([0, 0, 0, 0], 0))
        } else {
            SocketAddr::from(([127, 0, 0, 1], 0))
        };
        // firewall: loopback unless the explicit LAN choice set `lan`.
        let listener = TcpListener::bind(bind)
            .map_err(|error| format!("Could not start the resource-pack host: {error}"))?;
        let address = listener
            .local_addr()
            .map_err(|error| format!("Could not read the resource-pack host port: {error}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|error| format!("Could not prepare the resource-pack host: {error}"))?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop = shutdown.clone();
        let thread = std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = serve(stream, &root);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(30));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            port: address.port(),
            address,
            lan,
            shutdown,
            thread: Some(thread),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// The real bound socket. Tests use this to prove the default is loopback.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    pub fn lan(&self) -> bool {
        self.lan
    }

    /// The URL for this computer. Only an explicitly LAN-enabled host uses the
    /// machine's network address; otherwise the URL cannot leave the machine.
    pub fn local_url(&self, server_id: &str) -> String {
        let ip = if self.lan {
            local_ipv4().unwrap_or(IpAddr::from([127, 0, 0, 1]))
        } else {
            IpAddr::from([127, 0, 0, 1])
        };
        format!(
            "http://{ip}:{}/packs/{}/required.zip",
            self.port,
            url_id(server_id)
        )
    }

    pub fn tunnel_url(&self, server_id: &str, address: &str) -> String {
        let address = address.trim().trim_end_matches('/');
        format!("http://{address}/packs/{}/required.zip", url_id(server_id))
    }
}

impl Drop for PackHost {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect((IpAddr::from([127, 0, 0, 1]), self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn url_id(server_id: &str) -> String {
    content_install::sanitize_install_name(server_id).unwrap_or_else(|_| "server".to_string())
}

/// The machine's LAN address. Reached only after the explicit LAN opt-in; a
/// wildcard UDP bind on its own opens no listener but can still make Windows
/// Firewall ask, so it must never run on a default path.
fn local_ipv4() -> Option<IpAddr> {
    // firewall: LAN opt-in only, called from a LAN-enabled PackHost.
    let socket = UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    socket.connect(("8.8.8.8", 80)).ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

fn serve(mut stream: TcpStream, root: &Path) -> Result<(), String> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let mut request = [0u8; 8192];
    let read = stream
        .read(&mut request)
        .map_err(|error| format!("Could not read the pack request: {error}"))?;
    let text = String::from_utf8_lossy(&request[..read]);
    let mut parts = text.lines().next().unwrap_or("").split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    if method != "GET" && method != "HEAD" {
        return reply(
            &mut stream,
            "405 Method Not Allowed",
            "text/plain",
            b"GET only",
        );
    }
    let path = path.split('?').next().unwrap_or("");
    let Some((id, file)) = request_file(path) else {
        return reply(&mut stream, "404 Not Found", "text/plain", b"not found");
    };
    let path = root.join("served-packs").join(id).join(file);
    let Ok(bytes) = fs::read(&path) else {
        return reply(&mut stream, "404 Not Found", "text/plain", b"not found");
    };
    if method == "HEAD" {
        return reply(&mut stream, "200 OK", "application/zip", &[]);
    }
    reply(&mut stream, "200 OK", "application/zip", &bytes)
}

fn request_file(path: &str) -> Option<(String, String)> {
    let rest = path.strip_prefix("/packs/")?;
    let mut parts = rest.split('/');
    let id = parts.next()?.trim();
    let file = parts.next()?.trim();
    if id.is_empty()
        || file != "required.zip"
        || parts.next().is_some()
        || content_install::sanitize_install_name(id).is_err()
        || Path::new(id).components().count() != 1
    {
        return None;
    }
    Some((id.to_string(), file.to_string()))
}

fn reply(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> Result<(), String> {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(header.as_bytes())
        .and_then(|()| stream.write_all(body))
        .map_err(|error| format!("Could not answer the pack request: {error}"))
}

/// Why the tests below use loopback only:
/// a bind to `0.0.0.0` makes Windows Defender Firewall show a prompt for the
/// test executable. The tests never ask for network access; `tests/loopback.rs`
/// fails the build when test code tries to bind a non-loopback address.
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn the_default_host_stays_on_loopback() {
        let root = std::env::temp_dir().join(format!(
            "crafthost-pack-host-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let id = "server-one";
        fs::create_dir_all(root.join("served-packs").join(id)).unwrap();
        fs::write(
            root.join("served-packs").join(id).join("required.zip"),
            b"PK\x03\x04pack",
        )
        .unwrap();
        let host = PackHost::start(root.clone(), false).unwrap();
        assert!(host.address().ip().is_loopback(), "no network prompt");
        assert!(!host.lan());
        let url = host.local_url(id);
        assert!(
            url.starts_with("http://127.0.0.1:"),
            "the default link stays on this computer: {url}"
        );
        let mut stream = TcpStream::connect(host.address()).unwrap();
        stream
            .write_all(
                format!("GET /packs/{id}/required.zip HTTP/1.1\r\nHost: test\r\n\r\n").as_bytes(),
            )
            .unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        let text = String::from_utf8_lossy(&answer);
        assert!(text.contains("200 OK"));
        assert!(text.contains("PK\x03\x04pack"));
        drop(host);
        let _ = fs::remove_dir_all(root);
    }
}
