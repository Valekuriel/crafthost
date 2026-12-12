//! A tiny HTTP host for merged required resource packs.
//!
//! Crafthost serves the finished ZIP itself. The listener is reachable on the
//! local network address while the app is open. A playit raw-TCP tunnel can
//! point at the same port for players outside that network.

use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crate::content_install;

pub struct PackHost {
    port: u16,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl PackHost {
    pub fn start(root: PathBuf) -> Result<Self, String> {
        let listener = TcpListener::bind(("0.0.0.0", 0))
            .map_err(|error| format!("Could not start the resource-pack host: {error}"))?;
        let port = listener
            .local_addr()
            .map_err(|error| format!("Could not read the resource-pack host port: {error}"))?
            .port();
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
            port,
            shutdown,
            thread: Some(thread),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// The URL for players on the same network. The host listens on all
    /// interfaces, so the LAN address is the reachable one.
    pub fn local_url(&self, server_id: &str) -> String {
        let ip = local_ipv4().unwrap_or(IpAddr::from([127, 0, 0, 1]));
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
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn url_id(server_id: &str) -> String {
    content_install::sanitize_install_name(server_id).unwrap_or_else(|_| "server".to_string())
}

fn local_ipv4() -> Option<IpAddr> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn the_http_host_serves_only_a_finished_required_pack() {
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
        let host = PackHost::start(root.clone()).unwrap();
        let url = host.local_url(id);
        let address = url
            .trim_start_matches("http://")
            .split('/')
            .next()
            .unwrap()
            .to_string();
        let mut stream = TcpStream::connect(address).unwrap();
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
