//! Node enrollment in both directions: a node can call the panel, or the panel
//! can call an address the admin entered. A one-time join token becomes the
//! node's long-lived token, and the panel stores only its SHA-256 hash.

use std::fmt;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::node::identity::NodeIdentity;
use crate::node::nodes::{NodeRecord, NodeRegistry, NodeStatus};
use crate::node::protocol::NodeReply;
use crate::node::tls::{self, validate_endpoint, validate_remote_endpoint};
use crate::node::token::{generate, hash_matches, hash_token, valid_token, NodeToken};
use crate::node::wire::{
    parse_wire_response, WireRequest, WireResponse, ENROLL_PATH, NODE_TOKEN_HEADER,
    PANEL_TOKEN_HEADER, PROTOCOL_VERSION, RPC_PATH,
};

pub const JOIN_TOKENS_FILE: &str = "join_tokens.json";
pub const NODE_ACCESS_FILE: &str = "node_access.json";
pub const DEFAULT_JOIN_TTL_SECS: i64 = 15 * 60;
pub const MAX_JOIN_TTL_SECS: i64 = 24 * 60 * 60;

/// One unused join token returned to the admin once. Its raw value is not
/// written to panel storage.
#[derive(Clone, PartialEq, Eq)]
pub struct IssuedJoinToken {
    pub token: String,
    pub expires_at: i64,
}

impl fmt::Debug for IssuedJoinToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IssuedJoinToken")
            .field("token", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct JoinTokenRecord {
    pub id: String,
    pub token_hash: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub used_at: Option<i64>,
}

/// Panel-side one-time join tokens. Only SHA-256 hashes are persisted.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct JoinTokens {
    pub tokens: Vec<JoinTokenRecord>,
}

impl JoinTokens {
    pub fn load(dir: &Path) -> Result<Self, String> {
        crate::panel::load_join_tokens_from(dir)
    }

    pub fn save(&self, dir: &Path) -> Result<(), String> {
        crate::panel::save_join_tokens_to(dir, self)
    }

    /// Creates a random one-time token and stores only its hash. The caller
    /// must keep the returned raw value until it is shown or sent to the node.
    pub fn issue(&mut self, now: i64, ttl_secs: i64) -> Result<IssuedJoinToken, String> {
        if ttl_secs <= 0 || ttl_secs > MAX_JOIN_TTL_SECS {
            return Err(format!(
                "the join token lifetime must be between 1 and {MAX_JOIN_TTL_SECS} seconds"
            ));
        }
        let token = generate();
        let id = format!("jt-{}", &generate()[..12]);
        let expires_at = now.saturating_add(ttl_secs);
        self.tokens.push(JoinTokenRecord {
            id,
            token_hash: hash_token(&token),
            created_at: now,
            expires_at,
            used_at: None,
        });
        Ok(IssuedJoinToken { token, expires_at })
    }

    fn matching_index(&self, raw: &str, now: i64) -> Result<usize, String> {
        if !valid_token(raw) {
            return Err("invalid join token".to_string());
        }
        let index = self
            .tokens
            .iter()
            .position(|record| hash_matches(&record.token_hash, raw))
            .ok_or_else(|| "invalid join token".to_string())?;
        let record = &self.tokens[index];
        if record.used_at.is_some() {
            return Err("the join token was already used".to_string());
        }
        if now >= record.expires_at {
            return Err("the join token expired".to_string());
        }
        Ok(index)
    }

    /// Checks a token without consuming it.
    pub fn check(&self, raw: &str, now: i64) -> Result<(), String> {
        self.matching_index(raw, now).map(|_| ())
    }

    /// Consumes a one-time token. A missing, used or expired token is refused.
    pub fn redeem(&mut self, raw: &str, now: i64) -> Result<JoinTokenRecord, String> {
        let index = self.matching_index(raw, now)?;
        let record = &mut self.tokens[index];
        record.used_at = Some(now);
        Ok(record.clone())
    }
}

/// Node-side enrollment access data. It stores only the hash of the panel
/// token plus the pinned panel certificate fingerprint.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeAccess {
    pub panel_token_hash: String,
    pub panel_certificate_fingerprint: String,
    pub address: String,
}

impl NodeAccess {
    pub fn load(dir: &Path) -> Result<Self, String> {
        let path = dir.join(NODE_ACCESS_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .map_err(|error| format!("could not read {}: {error}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(format!("could not read {}: {error}", path.display())),
        }
    }

    pub fn save(&self, dir: &Path) -> Result<(), String> {
        crate::node::nodes::write_json(&dir.join(NODE_ACCESS_FILE), self)
    }

    pub fn verify_panel_token(&self, token: &str) -> bool {
        !token.is_empty()
            && !self.panel_token_hash.is_empty()
            && hash_matches(&self.panel_token_hash, token)
    }
}

/// One enrollment message used in both directions. Tokens are redacted from
/// `Debug` output and are only accepted over TLS for remote addresses.
#[derive(Clone, Serialize, Deserialize)]
pub struct EnrollmentRequest {
    pub protocol_version: u32,
    pub join_token: String,
    pub panel_token: String,
    #[serde(default)]
    pub node_id: String,
    pub node_name: String,
    pub address: String,
    pub agent_version: String,
    pub certificate_fingerprint: String,
    #[serde(default)]
    pub panel_certificate_fingerprint: String,
}

impl fmt::Debug for EnrollmentRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EnrollmentRequest")
            .field("protocol_version", &self.protocol_version)
            .field("join_token", &"<redacted>")
            .field("panel_token", &"<redacted>")
            .field("node_id", &self.node_id)
            .field("node_name", &self.node_name)
            .field("address", &self.address)
            .field("agent_version", &self.agent_version)
            .field("certificate_fingerprint", &self.certificate_fingerprint)
            .field(
                "panel_certificate_fingerprint",
                &self.panel_certificate_fingerprint,
            )
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrolledNode {
    pub id: String,
    pub name: String,
    pub agent_version: String,
    pub certificate_fingerprint: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentResponse {
    pub protocol_version: u32,
    pub ok: bool,
    #[serde(default)]
    pub node: Option<EnrolledNode>,
    #[serde(default)]
    pub error: Option<String>,
}

impl EnrollmentResponse {
    fn ok(node: EnrolledNode) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            ok: true,
            node: Some(node),
            error: None,
        }
    }
}

/// Data returned when a node accepts a panel's enrollment request.
#[derive(Debug)]
pub struct NodeEnrollmentResult {
    pub response: EnrollmentResponse,
    pub access: NodeAccess,
    pub node_token: NodeToken,
}

pub(crate) fn validate_request_common(request: &EnrollmentRequest) -> Result<(), String> {
    if request.protocol_version != PROTOCOL_VERSION {
        return Err(format!(
            "unsupported node protocol version {}; expected {PROTOCOL_VERSION}",
            request.protocol_version
        ));
    }
    if request.node_name.trim().is_empty() {
        return Err("the node needs a name".to_string());
    }
    if request.node_name.chars().count() > 64 {
        return Err("the node name must be 64 characters or less".to_string());
    }
    if !valid_token(&request.join_token) {
        return Err("invalid join token".to_string());
    }
    if !valid_token(&request.panel_token) {
        return Err("invalid panel token".to_string());
    }
    if request.agent_version.trim().is_empty() {
        return Err("the node agent version is missing".to_string());
    }
    let endpoint = validate_endpoint(&request.address, &request.certificate_fingerprint)?;
    if endpoint.scheme == "https" && endpoint.fingerprint.is_empty() {
        return Err("HTTPS needs a certificate fingerprint".to_string());
    }
    tls::normalize_fingerprint(&request.panel_certificate_fingerprint)
        .map_err(|_| "the panel certificate fingerprint is missing or invalid".to_string())?;
    Ok(())
}

/// Node side of a panel-initiated enrollment. The node must have the same
/// one-time join token configured locally. On success the join token becomes
/// the node's long-lived token and the panel token is stored only as a hash.
pub fn accept_panel_enrollment(
    request: &EnrollmentRequest,
    identity: &NodeIdentity,
    expected_join_token: &str,
) -> Result<NodeEnrollmentResult, String> {
    validate_request_common(request)?;
    if !valid_token(expected_join_token)
        || !NodeToken::from_value(expected_join_token).verify(&request.join_token)
    {
        return Err("the join token does not match this node".to_string());
    }
    finish_accept_panel_enrollment(request, identity)
}

/// Node side of a pairing-code enrollment. The pairing offer stores only the
/// hash of the derived one-time join token, so the node never needs the raw
/// short code after it was displayed.
pub(crate) fn accept_panel_enrollment_with_hash(
    request: &EnrollmentRequest,
    identity: &NodeIdentity,
    expected_join_token_hash: &str,
) -> Result<NodeEnrollmentResult, String> {
    validate_request_common(request)?;
    if !hash_matches(expected_join_token_hash, &request.join_token) {
        return Err("the pairing code does not match this node".to_string());
    }
    finish_accept_panel_enrollment(request, identity)
}

fn finish_accept_panel_enrollment(
    request: &EnrollmentRequest,
    identity: &NodeIdentity,
) -> Result<NodeEnrollmentResult, String> {
    let fingerprint = tls::normalize_fingerprint(&request.certificate_fingerprint)?;
    let panel_fingerprint = tls::normalize_fingerprint(&request.panel_certificate_fingerprint)?;
    let access = NodeAccess {
        panel_token_hash: hash_token(&request.panel_token),
        panel_certificate_fingerprint: panel_fingerprint,
        address: request.address.trim().to_string(),
    };
    let node_token = NodeToken::from_value(&request.join_token);
    let node = EnrolledNode {
        id: identity.id.clone(),
        name: identity.name.clone(),
        agent_version: crate::version::VERSION.to_string(),
        certificate_fingerprint: fingerprint,
    };
    Ok(NodeEnrollmentResult {
        response: EnrollmentResponse::ok(node),
        access,
        node_token,
    })
}

/// Writes the promoted node token and access data on the node machine.
pub fn save_node_enrollment(dir: &Path, result: &NodeEnrollmentResult) -> Result<(), String> {
    NodeToken::store(dir, result.node_token.as_str())?;
    result.access.save(dir)
}

/// Panel side of a node-initiated enrollment. Checks the panel token, node
/// certificate fingerprint, TLS address policy, and single-use join token.
pub fn accept_node_offer(
    registry: &mut NodeRegistry,
    join_tokens: &mut JoinTokens,
    panel_token: &NodeToken,
    request: &EnrollmentRequest,
    now: i64,
) -> Result<NodeRecord, String> {
    validate_request_common(request)?;
    if !panel_token.verify(&request.panel_token) {
        return Err("the panel token does not match".to_string());
    }
    if request.node_id.trim().is_empty() {
        return Err("the node id is missing".to_string());
    }
    if request.agent_version.trim().is_empty() {
        return Err("the node agent version is missing".to_string());
    }
    let fingerprint = tls::normalize_fingerprint(&request.certificate_fingerprint)?;
    let endpoint = validate_endpoint(&request.address, &fingerprint)?;
    if endpoint.scheme == "https" && endpoint.fingerprint.is_empty() {
        return Err("HTTPS needs a certificate fingerprint".to_string());
    }
    if registry.find(&request.node_id).is_some() {
        return Err("a node with that id is already enrolled".to_string());
    }
    join_tokens.redeem(&request.join_token, now)?;
    let record = NodeRecord {
        id: request.node_id.trim().to_string(),
        name: request.node_name.trim().to_string(),
        address: request.address.trim().to_string(),
        certificate_fingerprint: fingerprint,
        agent_version: request.agent_version.trim().to_string(),
        protocol_version: request.protocol_version,
        last_seen: now,
        status: NodeStatus::Online,
        token_hash: hash_token(&request.join_token),
        ..Default::default()
    };
    registry.add(record.clone())?;
    Ok(record)
}

/// Builds the request a panel sends to a node address the admin typed in.
pub fn panel_enrollment_request(
    node_name: &str,
    address: &str,
    fingerprint: &str,
    join_token: &str,
    panel_token: &NodeToken,
    panel_certificate_fingerprint: &str,
) -> Result<EnrollmentRequest, String> {
    let endpoint = validate_remote_endpoint(address, fingerprint)?;
    let name = node_name.trim();
    if name.is_empty() {
        return Err("enter a name for the node".to_string());
    }
    if name.chars().count() > 64 {
        return Err("the node name must be 64 characters or less".to_string());
    }
    if !valid_token(join_token) {
        return Err("invalid join token".to_string());
    }
    let panel_fingerprint = tls::normalize_fingerprint(panel_certificate_fingerprint)?;
    Ok(EnrollmentRequest {
        protocol_version: PROTOCOL_VERSION,
        join_token: join_token.to_string(),
        panel_token: panel_token.as_str().to_string(),
        node_id: String::new(),
        node_name: name.to_string(),
        address: endpoint.url(),
        agent_version: crate::version::VERSION.to_string(),
        certificate_fingerprint: endpoint.fingerprint,
        panel_certificate_fingerprint: panel_fingerprint,
    })
}

/// Builds the request a node sends outbound to the panel. The node cert
/// fingerprint is the node's own TLS certificate pin.
#[allow(clippy::too_many_arguments)]
pub fn node_enrollment_request(
    identity: &NodeIdentity,
    address: &str,
    fingerprint: &str,
    join_token: &str,
    panel_token: &NodeToken,
    panel_certificate_fingerprint: &str,
    agent_version: &str,
) -> Result<EnrollmentRequest, String> {
    let endpoint = validate_remote_endpoint(address, fingerprint)?;
    if !valid_token(join_token) {
        return Err("invalid join token".to_string());
    }
    let panel_fingerprint = tls::normalize_fingerprint(panel_certificate_fingerprint)?;
    if agent_version.trim().is_empty() {
        return Err("the node agent version is missing".to_string());
    }
    Ok(EnrollmentRequest {
        protocol_version: PROTOCOL_VERSION,
        join_token: join_token.to_string(),
        panel_token: panel_token.as_str().to_string(),
        node_id: identity.id.clone(),
        node_name: identity.name.clone(),
        address: endpoint.url(),
        agent_version: agent_version.to_string(),
        certificate_fingerprint: endpoint.fingerprint,
        panel_certificate_fingerprint: panel_fingerprint,
    })
}

/// Transport boundary used by the panel. Tests replace it with an in-memory
/// implementation so no listening socket is opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeTarget {
    pub address: String,
    pub certificate_fingerprint: String,
}

pub trait NodeTransport: Send + Sync {
    fn enroll(
        &self,
        target: &NodeTarget,
        request: &EnrollmentRequest,
    ) -> Result<EnrollmentResponse, String>;

    fn call(
        &self,
        target: &NodeTarget,
        node_token_hash: &str,
        panel_token: &str,
        request: &WireRequest,
    ) -> Result<WireResponse, String>;

    /// Calls a node operation and may report progress while it runs. The
    /// default forwards to [`NodeTransport::call`] for transports that do not
    /// stream progress yet.
    fn call_with_progress(
        &self,
        target: &NodeTarget,
        node_token_hash: &str,
        panel_token: &str,
        request: &WireRequest,
        progress: &mut dyn FnMut(f32, &str),
    ) -> Result<WireResponse, String> {
        let _ = progress;
        self.call(target, node_token_hash, panel_token, request)
    }
}

/// Real HTTPS transport. It pins the node certificate fingerprint, sends the
/// panel token, and verifies the node token hash returned by the node.
#[derive(Default)]
pub struct TlsNodeTransport;

impl NodeTransport for TlsNodeTransport {
    fn enroll(
        &self,
        target: &NodeTarget,
        request: &EnrollmentRequest,
    ) -> Result<EnrollmentResponse, String> {
        let endpoint = validate_remote_endpoint(&target.address, &target.certificate_fingerprint)?;
        let body = serde_json::to_vec(request)
            .map_err(|error| format!("could not encode the enrollment request: {error}"))?;
        let headers = [(PANEL_TOKEN_HEADER, request.panel_token.as_str())];
        let response = tls::post_http(&endpoint, ENROLL_PATH, &headers, &body)?;
        if response.status != 200 {
            return Err(format!(
                "the node refused enrollment with HTTP status {}",
                response.status
            ));
        }
        let parsed: EnrollmentResponse = serde_json::from_slice(&response.body)
            .map_err(|error| format!("invalid enrollment reply: {error}"))?;
        if parsed.protocol_version != PROTOCOL_VERSION {
            return Err(format!(
                "unsupported node protocol version {}; expected {PROTOCOL_VERSION}",
                parsed.protocol_version
            ));
        }
        if !parsed.ok {
            return Err(parsed
                .error
                .unwrap_or_else(|| "the node refused enrollment".to_string()));
        }
        Ok(parsed)
    }

    fn call(
        &self,
        target: &NodeTarget,
        node_token_hash: &str,
        panel_token: &str,
        request: &WireRequest,
    ) -> Result<WireResponse, String> {
        let endpoint = validate_remote_endpoint(&target.address, &target.certificate_fingerprint)?;
        let body = serde_json::to_vec(request)
            .map_err(|error| format!("could not encode the node request: {error}"))?;
        let headers = [(PANEL_TOKEN_HEADER, panel_token)];
        let response = tls::post_http(&endpoint, RPC_PATH, &headers, &body)?;
        let parsed = parse_wire_response(&response)?;
        let node_token = response.header(NODE_TOKEN_HEADER).unwrap_or_default();
        if !hash_matches(node_token_hash, node_token) {
            return Err("the node token does not match the stored hash".to_string());
        }
        if response.status == 401 {
            return Err(parsed
                .error
                .unwrap_or_else(|| "the node rejected the panel token".to_string()));
        }
        if response.status != 200 {
            return Err(parsed
                .error
                .unwrap_or_else(|| format!("the node returned HTTP status {}", response.status)));
        }
        Ok(parsed)
    }
}

/// Panel-initiated enrollment: the panel calls a node address the admin typed
/// in, consumes the one-time join token, and stores only the token hash.
#[allow(clippy::too_many_arguments)]
pub fn enroll_panel_to_node(
    transport: &dyn NodeTransport,
    registry: &mut NodeRegistry,
    join_tokens: &mut JoinTokens,
    panel_token: &NodeToken,
    panel_certificate_fingerprint: &str,
    node_name: &str,
    address: &str,
    fingerprint: &str,
    join_token: &str,
    now: i64,
) -> Result<NodeRecord, String> {
    join_tokens.check(join_token, now)?;
    let request = panel_enrollment_request(
        node_name,
        address,
        fingerprint,
        join_token,
        panel_token,
        panel_certificate_fingerprint,
    )?;
    let target = NodeTarget {
        address: request.address.clone(),
        certificate_fingerprint: request.certificate_fingerprint.clone(),
    };
    let response = transport.enroll(&target, &request)?;
    if response.protocol_version != PROTOCOL_VERSION {
        return Err(format!(
            "unsupported node protocol version {}; expected {PROTOCOL_VERSION}",
            response.protocol_version
        ));
    }
    if !response.ok {
        return Err(response
            .error
            .unwrap_or_else(|| "the node refused enrollment".to_string()));
    }
    let enrolled = response
        .node
        .ok_or_else(|| "the node returned no identity".to_string())?;
    if enrolled.id.trim().is_empty() || enrolled.name.trim().is_empty() {
        return Err("the node returned an invalid identity".to_string());
    }
    let returned_fingerprint = tls::normalize_fingerprint(&enrolled.certificate_fingerprint)?;
    if returned_fingerprint != request.certificate_fingerprint {
        return Err("the node certificate fingerprint changed during enrollment".to_string());
    }
    join_tokens.redeem(join_token, now)?;
    // The typed name is the admin's label for this node. Fall back to the
    // node's own identity name only when the label is empty.
    let label = node_name.trim();
    let record = NodeRecord {
        id: enrolled.id,
        name: if label.is_empty() {
            enrolled.name
        } else {
            label.to_string()
        },
        address: request.address,
        certificate_fingerprint: returned_fingerprint,
        agent_version: enrolled.agent_version,
        protocol_version: response.protocol_version,
        last_seen: now,
        status: NodeStatus::Online,
        token_hash: hash_token(join_token),
        ..Default::default()
    };
    registry.add(record.clone())?;
    Ok(record)
}

/// Outbound node request enrollment: the node sends its offer to the panel,
/// and the panel accepts it with the same single-use checks.
pub fn enroll_node_to_panel(
    transport: &dyn NodeTransport,
    registry: &mut NodeRegistry,
    join_tokens: &mut JoinTokens,
    panel_token: &NodeToken,
    request: &EnrollmentRequest,
    now: i64,
) -> Result<NodeRecord, String> {
    let target = NodeTarget {
        address: request.address.clone(),
        certificate_fingerprint: request.certificate_fingerprint.clone(),
    };
    let response = transport.enroll(&target, request)?;
    if response.protocol_version != PROTOCOL_VERSION {
        return Err(format!(
            "unsupported node protocol version {}; expected {PROTOCOL_VERSION}",
            response.protocol_version
        ));
    }
    if !response.ok {
        return Err(response
            .error
            .unwrap_or_else(|| "the panel refused enrollment".to_string()));
    }
    accept_node_offer(registry, join_tokens, panel_token, request, now)
}

/// Panel-side check of an authenticated node protocol reply header. Kept
/// public so custom transports use the exact same hash check.
pub fn verify_node_response_token(record: &NodeRecord, node_token: &str) -> bool {
    record.verify_token(node_token)
}

/// Minimal OS-level helper for the node outbound offer: validates a response
/// node identity came back before the node stores its promoted token.
pub fn validate_enrollment_reply(response: &EnrollmentResponse) -> Result<(), String> {
    if response.protocol_version != PROTOCOL_VERSION {
        return Err(format!(
            "unsupported node protocol version {}; expected {PROTOCOL_VERSION}",
            response.protocol_version
        ));
    }
    if !response.ok {
        return Err(response
            .error
            .clone()
            .unwrap_or_else(|| "enrollment was refused".to_string()));
    }
    if response.node.is_none() {
        return Err("the enrollment reply has no node identity".to_string());
    }
    Ok(())
}

/// Applies an accepted outbound enrollment to the node's local data folder.
pub fn finish_node_outbound_enrollment(
    dir: &Path,
    request: &EnrollmentRequest,
    response: &EnrollmentResponse,
) -> Result<NodeEnrollmentResult, String> {
    validate_enrollment_reply(response)?;
    let fingerprint = tls::normalize_fingerprint(&request.certificate_fingerprint)?;
    let panel_fingerprint = tls::normalize_fingerprint(&request.panel_certificate_fingerprint)?;
    let access = NodeAccess {
        panel_token_hash: hash_token(&request.panel_token),
        panel_certificate_fingerprint: panel_fingerprint,
        address: request.address.clone(),
    };
    let node_token = NodeToken::store(dir, &request.join_token)?;
    access.save(dir)?;
    let node = response
        .node
        .clone()
        .ok_or_else(|| "the enrollment reply has no node identity".to_string())?;
    Ok(NodeEnrollmentResult {
        response: EnrollmentResponse::ok(EnrolledNode {
            certificate_fingerprint: fingerprint,
            ..node
        }),
        access,
        node_token,
    })
}

/// Maps a panel-side node test to the protocol's status operation. Sending a
/// status request with an empty server id proves TLS, both tokens and the
/// protocol version without needing a server on the remote machine.
pub fn test_request() -> WireRequest {
    WireRequest::new(crate::node::wire::WireOperation::Status {
        server_id: String::new(),
    })
}

/// Cheap health request used by periodic node checks. It returns the agent
/// version without reading server state or node capacity.
pub fn health_request() -> WireRequest {
    WireRequest::new(crate::node::wire::WireOperation::Health)
}

/// Extracts the node reply from a successful wire response.
/// Clear result categories for a manual node connection test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeProbeOutcome {
    Reachable,
    WrongToken,
    Timeout,
    VersionMismatch,
    Unreachable,
}

impl NodeProbeOutcome {
    pub fn code(self) -> &'static str {
        match self {
            Self::Reachable => "reachable",
            Self::WrongToken => "wrong_token",
            Self::Timeout => "timeout",
            Self::VersionMismatch => "version_mismatch",
            Self::Unreachable => "unreachable",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Reachable => "Reachable",
            Self::WrongToken => "Token is wrong",
            Self::Timeout => "Timed out",
            Self::VersionMismatch => "Version does not match",
            Self::Unreachable => "Not reachable",
        }
    }
}

/// Maps transport and protocol errors to one of the four test messages.
pub fn classify_probe_error(error: &str) -> NodeProbeOutcome {
    let lower = error.to_ascii_lowercase();
    if lower.contains("protocol version")
        || lower.contains("version does not match")
        || lower.contains("unsupported node protocol")
        || lower.contains("version mismatch")
    {
        return NodeProbeOutcome::VersionMismatch;
    }
    if lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("deadline")
        || lower.contains("would block")
        || lower.contains("connection reset")
        || lower.contains("connection refused")
        || lower.contains("network is unreachable")
        || lower.contains("dns")
    {
        return NodeProbeOutcome::Timeout;
    }
    if lower.contains("token")
        || lower.contains("unauthorized")
        || lower.contains("401")
        || lower.contains("forbidden")
        || lower.contains("403")
        || lower.contains("rejected the panel")
    {
        return NodeProbeOutcome::WrongToken;
    }
    NodeProbeOutcome::Unreachable
}

pub fn reply_from_wire(response: WireResponse) -> Result<NodeReply, String> {
    if !response.ok {
        return Err(response
            .error
            .unwrap_or_else(|| "the node request failed".to_string()));
    }
    response
        .reply
        .map(|reply| *reply)
        .ok_or_else(|| "the node returned no reply".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::nodes::{NodeRegistry, NodeStatus};
    use crate::node::protocol::NodeReply;
    use std::sync::Mutex;

    struct FakeTransport {
        enroll_response: Mutex<Option<EnrollmentResponse>>,
        call_response: Mutex<Option<Result<WireResponse, String>>>,
        enroll_targets: Mutex<Vec<NodeTarget>>,
    }

    impl FakeTransport {
        fn ok(node: EnrolledNode) -> Self {
            let call = WireResponse::ok(NodeReply::Status(crate::runtime::Status::Stopped));
            Self {
                enroll_response: Mutex::new(Some(EnrollmentResponse::ok(node))),
                call_response: Mutex::new(Some(Ok(call))),
                enroll_targets: Mutex::new(Vec::new()),
            }
        }
    }

    impl NodeTransport for FakeTransport {
        fn enroll(
            &self,
            target: &NodeTarget,
            _request: &EnrollmentRequest,
        ) -> Result<EnrollmentResponse, String> {
            self.enroll_targets.lock().unwrap().push(target.clone());
            self.enroll_response
                .lock()
                .unwrap()
                .clone()
                .ok_or_else(|| "no fake enrollment response".to_string())
        }

        fn call(
            &self,
            _target: &NodeTarget,
            _node_token_hash: &str,
            _panel_token: &str,
            _request: &WireRequest,
        ) -> Result<WireResponse, String> {
            self.call_response
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| Err("no fake call".to_string()))
        }
    }

    fn secret(byte: char) -> String {
        byte.to_string().repeat(64)
    }

    fn panel_token() -> NodeToken {
        NodeToken::from_value(&secret('a'))
    }

    fn panel_fingerprint() -> String {
        "cd".repeat(32)
    }

    fn node_fingerprint() -> String {
        "ef".repeat(32)
    }

    fn request(name: &str, join_token: &str) -> EnrollmentRequest {
        EnrollmentRequest {
            protocol_version: PROTOCOL_VERSION,
            join_token: join_token.to_string(),
            panel_token: secret('a'),
            node_id: "node-1".to_string(),
            node_name: name.to_string(),
            address: "https://node.example.test:38412".to_string(),
            agent_version: crate::version::VERSION.to_string(),
            certificate_fingerprint: node_fingerprint(),
            panel_certificate_fingerprint: panel_fingerprint(),
        }
    }

    #[test]
    fn join_token_is_single_use_expires_and_stores_only_a_hash() {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-join-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let mut tokens = JoinTokens::default();
        let issued = tokens.issue(1000, 60).unwrap();
        assert_eq!(issued.expires_at, 1060);
        assert!(valid_token(&issued.token));
        assert!(!format!("{issued:?}").contains(&issued.token));
        tokens.save(&dir).unwrap();
        let text = fs::read_to_string(crate::panel::PanelData::path_in(&dir)).unwrap();
        assert!(
            !text.contains(&issued.token),
            "raw join token must not be stored"
        );
        assert!(text.contains(&hash_token(&issued.token)));

        let mut loaded = JoinTokens::load(&dir).unwrap();
        assert!(loaded.redeem(&issued.token, 1001).is_ok());
        let reused = loaded.redeem(&issued.token, 1002).unwrap_err();
        assert!(reused.contains("already used"), "{reused}");

        let expiring = loaded.issue(2000, 30).unwrap();
        let expired = loaded.redeem(&expiring.token, 2030).unwrap_err();
        assert!(expired.contains("expired"), "{expired}");
        assert!(loaded.check(&secret('9'), 2000).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn panel_enrollment_promotes_the_join_token_to_a_hashed_node_record() {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-enroll-panel-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let mut tokens = JoinTokens::default();
        let issued = tokens.issue(1000, 300).unwrap();
        let mut registry = NodeRegistry::default();
        let transport = FakeTransport::ok(EnrolledNode {
            id: "node-1".to_string(),
            name: "Build machine".to_string(),
            agent_version: crate::version::VERSION.to_string(),
            certificate_fingerprint: node_fingerprint(),
        });
        let record = enroll_panel_to_node(
            &transport,
            &mut registry,
            &mut tokens,
            &panel_token(),
            &panel_fingerprint(),
            "Office label",
            "https://node.example.test:38412",
            &node_fingerprint(),
            &issued.token,
            1100,
        )
        .unwrap();
        assert_eq!(record.id, "node-1");
        assert_eq!(record.name, "Office label");
        assert_eq!(record.status, NodeStatus::Online);
        assert_eq!(record.token_hash, hash_token(&issued.token));
        assert!(!record.token_hash.contains(&issued.token));
        assert!(record.verify_token(&issued.token));
        assert!(!record.verify_token(&secret('b')));
        assert_eq!(
            transport.enroll_targets.lock().unwrap()[0].certificate_fingerprint,
            node_fingerprint()
        );
        registry.save(&dir).unwrap();
        tokens.save(&dir).unwrap();
        assert!(!fs::read_to_string(crate::panel::PanelData::path_in(&dir))
            .unwrap()
            .contains(&issued.token));
        let again = enroll_panel_to_node(
            &transport,
            &mut registry,
            &mut tokens,
            &panel_token(),
            &panel_fingerprint(),
            "Build machine",
            "https://node.example.test:38412",
            &node_fingerprint(),
            &issued.token,
            1200,
        )
        .unwrap_err();
        assert!(again.contains("already used"), "{again}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn panel_initiated_flow_is_accepted_by_the_node_and_stores_hashes() {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-node-accept-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let join = secret('5');
        let identity = NodeIdentity {
            id: "node-abc".to_string(),
            name: "Build machine".to_string(),
        };
        let request = panel_enrollment_request(
            "Build machine",
            "https://node.example.test:38412",
            &node_fingerprint(),
            &join,
            &panel_token(),
            &panel_fingerprint(),
        )
        .unwrap();
        let result = accept_panel_enrollment(&request, &identity, &join).unwrap();
        assert!(result.response.ok);
        let node = result.response.node.as_ref().unwrap();
        assert_eq!(node.id, "node-abc");
        assert_eq!(node.certificate_fingerprint, node_fingerprint());
        assert!(result.access.verify_panel_token(&secret('a')));
        assert!(!result.access.verify_panel_token(&secret('b')));
        assert_eq!(result.access.panel_token_hash, hash_token(&secret('a')));
        assert!(!result.access.panel_token_hash.contains(&secret('a')));
        save_node_enrollment(&dir, &result).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join(crate::node::token::NODE_TOKEN_FILE))
                .unwrap()
                .trim(),
            join
        );
        let access_text = fs::read_to_string(dir.join(NODE_ACCESS_FILE)).unwrap();
        assert!(!access_text.contains(&secret('a')));
        assert!(access_text.contains(&hash_token(&secret('a'))));
        assert_eq!(
            NodeAccess::load(&dir).unwrap(),
            result.access,
            "node access data must reload"
        );
        let wrong = accept_panel_enrollment(&request, &identity, &secret('6')).unwrap_err();
        assert!(wrong.contains("does not match this node"), "{wrong}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn outbound_node_offer_is_accepted_by_the_panel_with_single_use_checks() {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-node-offer-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let mut tokens = JoinTokens::default();
        let issued = tokens.issue(1000, 300).unwrap();
        let mut registry = NodeRegistry::default();
        let offer = request("Build machine", &issued.token);
        let record =
            accept_node_offer(&mut registry, &mut tokens, &panel_token(), &offer, 1100).unwrap();
        assert_eq!(record.token_hash, hash_token(&issued.token));
        assert_eq!(record.status, NodeStatus::Online);
        assert!(!record.token_hash.contains(&issued.token));
        assert!(tokens.redeem(&issued.token, 1101).is_err());
        let mut wrong_panel = offer.clone();
        wrong_panel.panel_token = secret('b');
        wrong_panel.node_id = "node-2".to_string();
        let error = accept_node_offer(
            &mut registry,
            &mut tokens,
            &panel_token(),
            &wrong_panel,
            1100,
        )
        .unwrap_err();
        assert!(error.contains("panel token"), "{error}");

        // A TLS node request must be authenticated before any operation runs.
        let transport = FakeTransport::ok(EnrolledNode {
            id: "node-1".to_string(),
            name: "Build machine".to_string(),
            agent_version: crate::version::VERSION.to_string(),
            certificate_fingerprint: node_fingerprint(),
        });
        let join2 = tokens.issue(2000, 300).unwrap();
        let second = request("Build machine 2", &join2.token);
        let via_transport = enroll_node_to_panel(
            &transport,
            &mut registry,
            &mut tokens,
            &panel_token(),
            &second,
            2100,
        );
        assert!(via_transport.is_err(), "duplicate node id must be refused");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn plain_http_enrollment_is_refused_before_transport() {
        let mut tokens = JoinTokens::default();
        let issued = tokens.issue(1000, 300).unwrap();
        let mut registry = NodeRegistry::default();
        let transport = FakeTransport::ok(EnrolledNode {
            id: "node-1".to_string(),
            name: "Build machine".to_string(),
            agent_version: "0.3.7".to_string(),
            certificate_fingerprint: node_fingerprint(),
        });
        let error = enroll_panel_to_node(
            &transport,
            &mut registry,
            &mut tokens,
            &panel_token(),
            &panel_fingerprint(),
            "Build machine",
            "http://192.168.1.20:38412",
            &node_fingerprint(),
            &issued.token,
            1100,
        )
        .unwrap_err();
        assert!(error.contains("plain HTTP"), "{error}");
        assert!(transport.enroll_targets.lock().unwrap().is_empty());
        assert!(registry.nodes.is_empty());
    }

    #[test]
    fn connection_test_errors_map_to_clear_messages() {
        let cases = [
            (
                "request timed out",
                NodeProbeOutcome::Timeout,
                "timeout",
                "Timed out",
            ),
            (
                "connection refused",
                NodeProbeOutcome::Timeout,
                "timeout",
                "Timed out",
            ),
            (
                "the node rejected the panel token",
                NodeProbeOutcome::WrongToken,
                "wrong_token",
                "Token is wrong",
            ),
            (
                "HTTP 401 Unauthorized",
                NodeProbeOutcome::WrongToken,
                "wrong_token",
                "Token is wrong",
            ),
            (
                "node protocol version 2 does not match panel protocol 1",
                NodeProbeOutcome::VersionMismatch,
                "version_mismatch",
                "Version does not match",
            ),
            (
                "version mismatch",
                NodeProbeOutcome::VersionMismatch,
                "version_mismatch",
                "Version does not match",
            ),
            (
                "unexpected reply",
                NodeProbeOutcome::Unreachable,
                "unreachable",
                "Not reachable",
            ),
        ];
        for (error, outcome, code, message) in cases {
            assert_eq!(classify_probe_error(error), outcome, "{error}");
            assert_eq!(outcome.code(), code);
            assert_eq!(outcome.message(), message);
        }
        assert_eq!(NodeProbeOutcome::Reachable.code(), "reachable");
        assert_eq!(NodeProbeOutcome::Reachable.message(), "Reachable");
    }
}
