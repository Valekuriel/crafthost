//! TLS policy and pinned-certificate connections for remote nodes.
//!
//! Remote addresses require HTTPS and a SHA-256 certificate fingerprint. The
//! loopback agent keeps its plain `127.0.0.1` bind; this module only builds
//! clients and server configs for non-loopback connections.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme};
use rustls::{Error as TlsError, ServerConfig, ServerConnection, StreamOwned};

use crate::node::wire::{
    encode_http_request_with_host, parse_http_response, HttpResponse, MAX_HTTP_BODY,
};

const TLS_IO_TIMEOUT: Duration = Duration::from_secs(15);

/// A validated node endpoint. `fingerprint` is lower-case hex for HTTPS and
/// empty only for an allowed loopback HTTP endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub fingerprint: String,
}

impl Endpoint {
    pub fn is_loopback(&self) -> bool {
        is_loopback_host(&self.host)
    }

    pub fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    pub fn url(&self) -> String {
        format!("{}://{}", self.scheme, self.authority())
    }
}

/// Validates a node address and certificate fingerprint. Plain HTTP is only
/// accepted for loopback; any remote address must use HTTPS and pin a SHA-256
/// certificate fingerprint.
pub fn validate_endpoint(address: &str, fingerprint: &str) -> Result<Endpoint, String> {
    let address = address.trim();
    if address.is_empty() {
        return Err("enter the node address".to_string());
    }
    if address.contains(char::is_whitespace) {
        return Err("the node address must not contain spaces".to_string());
    }
    let (scheme, rest) = address
        .split_once("://")
        .ok_or_else(|| "the node address must start with https://".to_string())?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return Err("the node address must use https://".to_string());
    }
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() || rest.contains(['@', '/', '?', '#']) {
        return Err("the node address must contain only a host and optional port".to_string());
    }
    let (host, port) = split_host_port(rest, &scheme)?;
    if host.is_empty() {
        return Err("the node address has no host".to_string());
    }
    let loopback = is_loopback_host(&host);
    if scheme == "http" {
        if !loopback {
            return Err(
                "plain HTTP is refused for a remote node address; use HTTPS with a certificate fingerprint"
                    .to_string(),
            );
        }
        return Ok(Endpoint {
            scheme,
            host,
            port,
            fingerprint: String::new(),
        });
    }
    let fingerprint = normalize_fingerprint(fingerprint)?;
    Ok(Endpoint {
        scheme,
        host,
        port,
        fingerprint,
    })
}

/// Validates the address and requires TLS. A disabled or local node never
/// needs this check because it cannot make remote connections.
pub fn validate_remote_endpoint(address: &str, fingerprint: &str) -> Result<Endpoint, String> {
    let endpoint = validate_endpoint(address, fingerprint)?;
    if endpoint.is_loopback() && endpoint.scheme == "http" {
        return Ok(endpoint);
    }
    if endpoint.scheme != "https" {
        return Err("TLS is required for a remote node connection".to_string());
    }
    Ok(endpoint)
}

fn split_host_port(rest: &str, scheme: &str) -> Result<(String, u16), String> {
    let default_port = if scheme == "https" { 443 } else { 80 };
    let (host, port_text) = if let Some(inner) = rest.strip_prefix('[') {
        let close = inner
            .find(']')
            .ok_or_else(|| "invalid IPv6 node address".to_string())?;
        let host = &inner[..close];
        let after = &inner[close + 1..];
        let port = if after.is_empty() {
            None
        } else if let Some(port) = after.strip_prefix(':') {
            Some(port)
        } else {
            return Err("invalid IPv6 node address".to_string());
        };
        (host, port)
    } else if let Some((host, port)) = rest.rsplit_once(':') {
        if host.contains(':') {
            return Err("put an IPv6 node host in square brackets".to_string());
        }
        (host, Some(port))
    } else {
        (rest, None)
    };
    if host.is_empty() || host.bytes().any(|byte| byte.is_ascii_control()) {
        return Err("invalid node host".to_string());
    }
    if let Some(port) = port_text {
        if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err("invalid node port".to_string());
        }
        let port = port
            .parse::<u16>()
            .map_err(|_| "invalid node port".to_string())?;
        if port == 0 {
            return Err("the node port must be 1 to 65535".to_string());
        }
        return Ok((host.to_ascii_lowercase(), port));
    }
    Ok((host.to_ascii_lowercase(), default_port))
}

fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

/// Lower-case SHA-256 hex fingerprint. Colons are allowed for copy/paste from
/// certificate tools and removed before validation.
pub fn normalize_fingerprint(fingerprint: &str) -> Result<String, String> {
    let value: String = fingerprint
        .trim()
        .chars()
        .filter(|character| *character != ':' && !character.is_whitespace())
        .map(|character| character.to_ascii_lowercase())
        .collect();
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(
            "the certificate fingerprint must be a 64-character SHA-256 hex value".to_string(),
        );
    }
    Ok(value)
}

pub fn certificate_fingerprint(certificate_der: &[u8]) -> String {
    crate::minecraft::sha256_hex(certificate_der)
}

pub fn fingerprint_matches(expected: &str, certificate_der: &[u8]) -> bool {
    let Ok(expected) = normalize_fingerprint(expected) else {
        return false;
    };
    let actual = certificate_fingerprint(certificate_der);
    constant_time_eq(expected.as_bytes(), actual.as_bytes())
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

/// A self-signed TLS certificate and private key for one node or the panel.
#[derive(Clone)]
pub struct TlsIdentity {
    pub certificate_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub fingerprint: String,
}

impl fmt::Debug for TlsIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TlsIdentity")
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

impl TlsIdentity {
    pub fn generate(common_name: &str) -> Result<Self, String> {
        let names = vec![common_name.to_string(), "localhost".to_string()];
        let certified = rcgen::generate_simple_self_signed(names)
            .map_err(|error| format!("could not generate a TLS certificate: {error}"))?;
        let certificate_der = certified.cert.der().to_vec();
        let key_der = certified.signing_key.serialize_der();
        let fingerprint = certificate_fingerprint(&certificate_der);
        Ok(Self {
            certificate_der,
            key_der,
            fingerprint,
        })
    }

    /// Loads a certificate/key pair or creates it on first use. The private key
    /// is written with mode 0600 on Unix.
    pub fn load_or_create(dir: &Path, role: &str, common_name: &str) -> Result<Self, String> {
        let cert_path = dir.join(format!("{role}_tls_cert.der"));
        let key_path = dir.join(format!("{role}_tls_key.der"));
        if cert_path.is_file() && key_path.is_file() {
            let certificate_der = fs::read(&cert_path)
                .map_err(|error| format!("could not read {}: {error}", cert_path.display()))?;
            let key_der = fs::read(&key_path)
                .map_err(|error| format!("could not read {}: {error}", key_path.display()))?;
            set_private_file(&key_path);
            let fingerprint = certificate_fingerprint(&certificate_der);
            return Ok(Self {
                certificate_der,
                key_der,
                fingerprint,
            });
        }
        let identity = Self::generate(common_name)?;
        fs::create_dir_all(dir)
            .map_err(|error| format!("could not create {}: {error}", dir.display()))?;
        fs::write(&cert_path, &identity.certificate_der)
            .map_err(|error| format!("could not write {}: {error}", cert_path.display()))?;
        write_private(&key_path, &identity.key_der)?;
        Ok(identity)
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("der.tmp");
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&tmp)
        .map_err(|error| format!("could not write {}: {error}", tmp.display()))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("could not write {}: {error}", tmp.display()))?;
    drop(file);
    set_private_file(&tmp);
    fs::rename(&tmp, path).map_err(|error| format!("could not replace {}: {error}", path.display()))
}

#[cfg(unix)]
fn set_private_file(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_private_file(_path: &Path) {}

fn crypto_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Pins one server certificate by the SHA-256 fingerprint of its DER bytes.
/// Hostname and CA checks are intentionally replaced by this exact pin.
struct PinnedVerifier {
    fingerprint: String,
    provider: Arc<CryptoProvider>,
}

impl fmt::Debug for PinnedVerifier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PinnedVerifier")
            .field("fingerprint", &self.fingerprint)
            .finish()
    }
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let actual = certificate_fingerprint(end_entity.as_ref());
        if constant_time_eq(self.fingerprint.as_bytes(), actual.as_bytes()) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(TlsError::General(
                "the node certificate fingerprint does not match".to_string(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Builds a TLS client that accepts only a server certificate with the pinned
/// fingerprint. Other certificates, including valid public CA chains, fail.
pub fn client_config(fingerprint: &str) -> Result<Arc<ClientConfig>, String> {
    let fingerprint = normalize_fingerprint(fingerprint)?;
    let provider = crypto_provider();
    let verifier = Arc::new(PinnedVerifier {
        fingerprint,
        provider: Arc::clone(&provider),
    });
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| format!("could not configure TLS: {error}"))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// Builds a TLS server config from a node or panel identity.
pub fn server_config(identity: &TlsIdentity) -> Result<Arc<ServerConfig>, String> {
    let provider = crypto_provider();
    let certs = vec![CertificateDer::from(identity.certificate_der.clone())];
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_der.clone()));
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| format!("could not configure TLS: {error}"))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|error| format!("invalid TLS certificate or key: {error}"))?;
    Ok(Arc::new(config))
}

/// Sends one HTTP request over TLS to a validated remote endpoint. This is
/// the only function that opens an outbound connection; tests keep their
/// transport in memory and never call it.
pub fn post_http(
    endpoint: &Endpoint,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Result<HttpResponse, String> {
    request_http(endpoint, "POST", path, headers, body)
}

/// Sends one HTTP request with the pinned certificate or loopback plain HTTP.
/// The panel web tests use this to exercise the real TLS listener headless.
pub fn request_http(
    endpoint: &Endpoint,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Result<HttpResponse, String> {
    request_http_with_timeout(endpoint, method, path, headers, body, TLS_IO_TIMEOUT)
}

/// Like [`request_http`], but with a caller-chosen connect and read timeout.
/// Pairing tries a few candidate addresses and must not wait 15 seconds on a
/// route that does not exist.
pub fn request_http_with_timeout(
    endpoint: &Endpoint,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
    timeout: Duration,
) -> Result<HttpResponse, String> {
    let raw = encode_http_request_with_host(method, &endpoint.authority(), path, headers, body);
    let stream = connect_endpoint(endpoint, timeout)?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let raw_response = if endpoint.scheme == "https" {
        let config = client_config(&endpoint.fingerprint)?;
        let server_name = ServerName::try_from(endpoint.host.clone())
            .map_err(|_| "invalid node host name".to_string())?;
        let connection = ClientConnection::new(config, server_name)
            .map_err(|error| format!("could not start TLS: {error}"))?;
        let mut tls = StreamOwned::new(connection, stream);
        exchange_http(&mut tls, &raw)?
    } else if endpoint.is_loopback() {
        let mut stream = stream;
        exchange_http(&mut stream, &raw)?
    } else {
        return Err("plain HTTP is refused for a remote node address".to_string());
    };
    parse_http_response(&raw_response)
}

fn connect_endpoint(endpoint: &Endpoint, timeout: Duration) -> Result<TcpStream, String> {
    let mut last_error = format!("no address for {}", endpoint.authority());
    let addrs: Vec<SocketAddr> = endpoint
        .authority()
        .to_socket_addrs()
        .map_err(|error| format!("could not resolve {}: {error}", endpoint.authority()))?
        .collect();
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = error.to_string(),
        }
    }
    Err(format!(
        "could not connect to {}: {last_error}",
        endpoint.address()
    ))
}

impl Endpoint {
    fn address(&self) -> String {
        self.url()
    }
}

fn exchange_http<S: Read + Write>(stream: &mut S, raw_request: &[u8]) -> Result<Vec<u8>, String> {
    stream
        .write_all(raw_request)
        .and_then(|()| stream.flush())
        .map_err(|error| format!("could not send the node request: {error}"))?;
    let mut response = Vec::new();
    let limit = (MAX_HTTP_BODY + 64 * 1024 + 1) as u64;
    stream
        .take(limit)
        .read_to_end(&mut response)
        .map_err(|error| format!("could not read the node response: {error}"))?;
    if response.len() as u64 >= limit {
        return Err("the node response is too large".to_string());
    }
    Ok(response)
}

/// Creates a server TLS connection object around an already accepted stream.
/// Future remote listeners use this; the local loopback agent never does.
pub fn accept_tls(identity: &TlsIdentity) -> Result<ServerConnection, String> {
    let config = server_config(identity)?;
    ServerConnection::new(config).map_err(|error| format!("could not start node TLS: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::pki_types::UnixTime;
    use std::time::Duration;

    #[test]
    fn plain_http_is_refused_for_a_remote_address() {
        let fingerprint = "ab".repeat(32);
        let error = validate_endpoint("http://192.168.1.20:38412", &fingerprint).unwrap_err();
        assert!(error.contains("plain HTTP is refused"), "{error}");
        let error = validate_endpoint("http://node.example.test:38412", &fingerprint).unwrap_err();
        assert!(error.contains("plain HTTP is refused"), "{error}");
        let error =
            validate_remote_endpoint("http://node.example.test:38412", &fingerprint).unwrap_err();
        assert!(error.contains("plain HTTP"), "{error}");
        let loopback = validate_endpoint("http://127.0.0.1:38412", "").unwrap();
        assert!(loopback.is_loopback());
        assert_eq!(loopback.fingerprint, "");
    }

    #[test]
    fn tls_is_required_for_a_remote_address_and_needs_a_fingerprint() {
        let error = validate_endpoint("https://node.example.test:38412", "").unwrap_err();
        assert!(error.contains("fingerprint"), "{error}");
        let error =
            validate_endpoint("https://node.example.test:38412", "not-a-fingerprint").unwrap_err();
        assert!(error.contains("fingerprint"), "{error}");
        let endpoint = validate_remote_endpoint("https://node.example.test:38412", "ab:cd");
        assert!(endpoint.is_err(), "a short fingerprint is rejected");
        let fingerprint = format!("{}:{}", "ab".repeat(16), "cd".repeat(16));
        let endpoint =
            validate_remote_endpoint("https://node.example.test:38412", &fingerprint).unwrap();
        assert_eq!(endpoint.scheme, "https");
        assert_eq!(endpoint.port, 38412);
        assert_eq!(endpoint.fingerprint, "ab".repeat(16) + &"cd".repeat(16));
        let default = validate_endpoint("https://node.example.test", &"cd".repeat(32)).unwrap();
        assert_eq!(default.port, 443);
        assert!(validate_endpoint("ftp://node.example.test", &"cd".repeat(32)).is_err());
    }

    #[test]
    fn tls_identity_has_a_stable_fingerprint_and_rejects_a_wrong_pin() {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-tls-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let first = TlsIdentity::load_or_create(&dir, "node", "crafthost-node").unwrap();
        let second = TlsIdentity::load_or_create(&dir, "node", "crafthost-node").unwrap();
        assert_eq!(first.fingerprint, second.fingerprint);
        assert_eq!(
            first.fingerprint,
            certificate_fingerprint(&first.certificate_der)
        );
        assert!(fingerprint_matches(
            &first.fingerprint,
            &first.certificate_der
        ));
        assert!(!fingerprint_matches(
            &"00".repeat(32),
            &first.certificate_der
        ));
        let config = client_config(&first.fingerprint).unwrap();
        let _ = config;
        assert!(server_config(&first).is_ok());

        let verifier = PinnedVerifier {
            fingerprint: first.fingerprint.clone(),
            provider: crypto_provider(),
        };
        let cert = CertificateDer::from(first.certificate_der.clone());
        let name = ServerName::try_from("crafthost-node".to_string()).unwrap();
        let now = UnixTime::since_unix_epoch(Duration::from_secs(0));
        assert!(verifier
            .verify_server_cert(&cert, &[], &name, &[], now)
            .is_ok());
        let wrong = PinnedVerifier {
            fingerprint: "11".repeat(32),
            provider: crypto_provider(),
        };
        assert!(wrong
            .verify_server_cert(&cert, &[], &name, &[], now)
            .is_err());
        let _ = fs::remove_dir_all(dir);
    }
}
