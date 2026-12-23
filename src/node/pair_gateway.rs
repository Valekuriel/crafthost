//! Pairing gateway on the main computer.
//!
//! The desktop app starts this gateway when the owner creates a node pairing
//! code. It reuses the existing panel node endpoints over pinned TLS and adds
//! the small discovery responder. Listening addresses are explicit: loopback
//! plus one LAN address, never a wildcard TCP listener. The node connects
//! outbound and opens no port.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::PathBuf;

use crate::node::discovery::DiscoveryResponder;
use crate::node::tls::TlsIdentity;
use crate::panel_web::{start_pairing_gateway, PanelServer};

pub struct PairingGateway {
    servers: Vec<PanelServer>,
    responder: Option<DiscoveryResponder>,
    urls: Vec<String>,
    fingerprint: String,
    port: u16,
}

impl PairingGateway {
    /// Production gateway on the fixed pairing port. It listens on loopback
    /// and, when a LAN IPv4 address exists, on that one address. The UDP
    /// responder answers discovery broadcasts while the gateway runs.
    pub fn start(data_dir: PathBuf, port: u16) -> Result<Self, String> {
        let fingerprint =
            TlsIdentity::load_or_create(&data_dir, "panel", "crafthost-panel")?.fingerprint;
        let loopback =
            start_pairing_gateway(data_dir.clone(), IpAddr::V4(Ipv4Addr::LOCALHOST), port)
                .map_err(|error| {
                    format!("could not start the pairing gateway on 127.0.0.1:{port}: {error}")
                })?;
        let bound_port = loopback.local_addr().port();
        let mut servers = vec![loopback];
        let mut urls = vec![
            format!("https://127.0.0.1:{bound_port}"),
            format!("https://10.0.2.2:{bound_port}"),
        ];
        if let Some(lan) = local_ipv4() {
            match start_pairing_gateway(data_dir, lan, bound_port) {
                Ok(server) => {
                    urls.push(format!("https://{lan}:{bound_port}"));
                    servers.push(server);
                }
                Err(error) => {
                    return Err(format!(
                        "could not start the pairing gateway on {lan}:{bound_port}: {error}"
                    ));
                }
            }
        }
        let responder = DiscoveryResponder::start(bound_port, urls.clone(), fingerprint.clone())?;
        Ok(Self {
            servers,
            responder: Some(responder),
            urls,
            fingerprint,
            port: bound_port,
        })
    }

    /// Loopback-only gateway for tests and the emulator harness. It never
    /// binds a LAN or wildcard address; the emulator reaches loopback through
    /// its host alias 10.0.2.2.
    pub fn start_loopback(data_dir: PathBuf, port: u16) -> Result<Self, String> {
        let fingerprint =
            TlsIdentity::load_or_create(&data_dir, "panel", "crafthost-panel")?.fingerprint;
        let loopback = start_pairing_gateway(data_dir, IpAddr::V4(Ipv4Addr::LOCALHOST), port)?;
        let bound_port = loopback.local_addr().port();
        let urls = vec![
            format!("https://127.0.0.1:{bound_port}"),
            format!("https://10.0.2.2:{bound_port}"),
        ];
        let responder =
            DiscoveryResponder::start_loopback(bound_port, urls.clone(), fingerprint.clone())?;
        Ok(Self {
            servers: vec![loopback],
            responder: Some(responder),
            urls,
            fingerprint,
            port: bound_port,
        })
    }

    pub fn urls(&self) -> &[String] {
        &self.urls
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn loopback_url(&self) -> String {
        self.urls[0].clone()
    }
}

impl Drop for PairingGateway {
    fn drop(&mut self) {
        // Stop discovery first, then the HTTPS listeners.
        self.responder.take();
        self.servers.clear();
    }
}

/// Primary LAN IPv4 address of this computer. Uses an outbound UDP connect
/// probe; no packet is sent and no listener is opened.
fn local_ipv4() -> Option<IpAddr> {
    // firewall: explicit pairing opt-in only; outbound probe socket, no listener.
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(8, 8, 8, 8), 80)).ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

/// Socket address helper used by tests.
#[allow(dead_code)]
pub fn loopback_socket(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}
