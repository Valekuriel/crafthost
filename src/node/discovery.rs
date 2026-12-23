//! Local-network discovery for node pairing.
//!
//! The main computer answers a small UDP discovery request while its pairing
//! code dialog is open. The answer carries the panel certificate fingerprint
//! and the HTTPS URLs of the pairing gateway. The node then connects outbound
//! over pinned TLS; it never opens a listening port. No secret is sent in the
//! discovery packets: the short pairing code only travels inside TLS.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const REQUEST_KIND: &str = "crafthost-pair-discover";
const REPLY_KIND: &str = "crafthost-pair-offer";
const PROTOCOL_VERSION: u8 = 1;
const MAX_PACKET: usize = 2048;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DiscoveryRequest {
    pub kind: String,
    pub v: u8,
    pub nonce: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DiscoveryReply {
    pub kind: String,
    pub v: u8,
    pub nonce: String,
    /// SHA-256 fingerprint of the main computer's panel certificate.
    pub fingerprint: String,
    /// HTTPS base URLs of the pairing gateway, without a trailing slash.
    pub urls: Vec<String>,
}

/// Requests are tiny and carry a random nonce so an old or unrelated answer
/// cannot be mistaken for a reply to this pairing attempt.
pub fn request_json(nonce: &str) -> Vec<u8> {
    serde_json::to_vec(&DiscoveryRequest {
        kind: REQUEST_KIND.to_string(),
        v: PROTOCOL_VERSION,
        nonce: nonce.to_string(),
    })
    .unwrap_or_default()
}

pub fn parse_request(bytes: &[u8]) -> Option<DiscoveryRequest> {
    let request: DiscoveryRequest = serde_json::from_slice(bytes).ok()?;
    (request.kind == REQUEST_KIND && request.v == PROTOCOL_VERSION && !request.nonce.is_empty())
        .then_some(request)
}

pub fn parse_reply(bytes: &[u8], nonce: &str) -> Option<DiscoveryReply> {
    let reply: DiscoveryReply = serde_json::from_slice(bytes).ok()?;
    if reply.kind != REPLY_KIND || reply.v != PROTOCOL_VERSION || reply.nonce != nonce {
        return None;
    }
    if crate::node::tls::normalize_fingerprint(&reply.fingerprint).is_err() {
        return None;
    }
    if reply.urls.is_empty()
        || reply.urls.len() > 8
        || reply
            .urls
            .iter()
            .any(|url| !url.starts_with("https://") || url.len() > 255)
    {
        return None;
    }
    Some(reply)
}

/// Answers discovery requests on the main computer while a pairing code is
/// active. Dropping it stops the responder thread.
pub struct DiscoveryResponder {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    addr: SocketAddr,
}

impl DiscoveryResponder {
    /// Production responder: listens on all IPv4 interfaces so broadcast and
    /// emulator loopback forwarding reach it while the owner explicitly shows
    /// a pairing code.
    pub fn start(port: u16, urls: Vec<String>, fingerprint: String) -> Result<Self, String> {
        // firewall: explicit pairing opt-in on the main computer; the node opens no port.
        let bind = SocketAddr::from(([0, 0, 0, 0], port));
        Self::bind(bind, urls, fingerprint)
    }

    /// Loopback-only responder used by tests and the emulator harness. It
    /// never asks Windows Firewall for network access.
    pub fn start_loopback(
        port: u16,
        urls: Vec<String>,
        fingerprint: String,
    ) -> Result<Self, String> {
        Self::bind(SocketAddr::from(([127, 0, 0, 1], port)), urls, fingerprint)
    }

    fn bind(addr: SocketAddr, urls: Vec<String>, fingerprint: String) -> Result<Self, String> {
        let socket = UdpSocket::bind(addr)
            .map_err(|error| format!("could not listen for node pairing on {addr}: {error}"))?;
        socket.set_nonblocking(true).map_err(|error| {
            format!("could not configure the pairing discovery socket: {error}")
        })?;
        let local = socket
            .local_addr()
            .map_err(|error| format!("could not read the pairing discovery address: {error}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let loop_stop = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("crafthost-pair-discovery".to_string())
            .spawn(move || {
                let mut buffer = [0u8; MAX_PACKET];
                while !loop_stop.load(Ordering::SeqCst) {
                    match socket.recv_from(&mut buffer) {
                        Ok((read, peer)) => {
                            let Some(request) = parse_request(&buffer[..read]) else {
                                continue;
                            };
                            let reply = DiscoveryReply {
                                kind: REPLY_KIND.to_string(),
                                v: PROTOCOL_VERSION,
                                nonce: request.nonce,
                                fingerprint: fingerprint.clone(),
                                urls: urls.clone(),
                            };
                            if let Ok(bytes) = serde_json::to_vec(&reply) {
                                let _ = socket.send_to(&bytes, peer);
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(25));
                        }
                        Err(_) => thread::sleep(Duration::from_millis(25)),
                    }
                }
            })
            .map_err(|error| format!("could not start the pairing discovery thread: {error}"))?;
        Ok(Self {
            stop,
            thread: Some(thread),
            addr: local,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for DiscoveryResponder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn random_nonce() -> String {
    use argon2::password_hash::rand_core::{OsRng, RngCore};
    let mut bytes = [0u8; 12];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Sends discovery requests on the local network and from the emulator host
/// loopback alias, then waits briefly for the first valid answers.
pub fn discover_panels(port: u16, timeout: Duration) -> Vec<DiscoveryReply> {
    // firewall: short-lived outbound UDP socket on the node; no port is opened for listening.
    let socket = match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
        Ok(socket) => socket,
        Err(_) => return Vec::new(),
    };
    let targets = [
        SocketAddr::from((Ipv4Addr::BROADCAST, port)),
        SocketAddr::from(([127, 0, 0, 1], port)),
        SocketAddr::from(([10, 0, 2, 2], port)),
    ];
    discover_with_socket(&socket, &targets, timeout)
}

/// Testable discovery loop. `socket` can be bound to loopback in tests so no
/// wildcard socket is created.
pub fn discover_with_socket(
    socket: &UdpSocket,
    targets: &[SocketAddr],
    timeout: Duration,
) -> Vec<DiscoveryReply> {
    let nonce = random_nonce();
    let request = request_json(&nonce);
    for target in targets {
        let _ = socket.send_to(&request, target);
    }
    let _ = socket.set_read_timeout(Some(Duration::from_millis(150)));
    let deadline = Instant::now() + timeout;
    let mut replies: Vec<DiscoveryReply> = Vec::new();
    let mut buffer = [0u8; MAX_PACKET];
    while Instant::now() < deadline {
        match socket.recv_from(&mut buffer) {
            Ok((read, _)) => {
                if let Some(reply) = parse_reply(&buffer[..read], &nonce) {
                    if !replies.iter().any(|known| {
                        known.fingerprint == reply.fingerprint && known.urls == reply.urls
                    }) {
                        replies.push(reply);
                    }
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                if !replies.is_empty() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    replies
}

/// Orders gateway URLs for this device: the emulator host alias first on
/// Android, loopback first on desktop, and the LAN address next.
pub fn ordered_urls(reply: &DiscoveryReply) -> Vec<String> {
    let mut urls = reply.urls.clone();
    let score = |url: &str| -> u8 {
        let host = url
            .strip_prefix("https://")
            .unwrap_or(url)
            .split(':')
            .next()
            .unwrap_or("");
        let loopback = host == "127.0.0.1" || host == "localhost";
        if cfg!(target_os = "android") {
            if host == "10.0.2.2" {
                0
            } else if !loopback {
                1
            } else {
                2
            }
        } else if loopback {
            0
        } else if host == "10.0.2.2" {
            2
        } else {
            1
        }
    };
    urls.sort_by_key(|url| score(url));
    urls
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_answers_with_nonce_fingerprint_and_urls() {
        let fingerprint = "ab".repeat(32);
        let urls = vec![
            "https://127.0.0.1:38413".to_string(),
            "https://192.168.1.20:38413".to_string(),
        ];
        let responder =
            DiscoveryResponder::start_loopback(0, urls.clone(), fingerprint.clone()).unwrap();
        let addr = responder.local_addr();
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let replies = discover_with_socket(&socket, &[addr], Duration::from_millis(800));
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].fingerprint, fingerprint);
        assert_eq!(replies[0].urls, urls);
        assert!(parse_request(b"{}").is_none());
        assert!(parse_reply(b"{}", "nonce").is_none());
        drop(responder);
    }

    #[test]
    fn a_reply_with_another_nonce_is_ignored() {
        let reply = DiscoveryReply {
            kind: REPLY_KIND.to_string(),
            v: PROTOCOL_VERSION,
            nonce: "other".to_string(),
            fingerprint: "ab".repeat(32),
            urls: vec!["https://127.0.0.1:38413".to_string()],
        };
        let bytes = serde_json::to_vec(&reply).unwrap();
        assert!(parse_reply(&bytes, "mine").is_none());
        assert!(parse_reply(&bytes, "other").is_some());
    }
}
