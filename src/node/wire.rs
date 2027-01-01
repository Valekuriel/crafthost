//! Versioned JSON protocol over HTTP for remote node requests.
//!
//! Requests are small JSON envelopes carried by `POST /v1/rpc`. The ten
//! operations reuse the existing [`NodeRequest`] fields and the responses carry
//! [`NodeReply`] values. This module only frames and routes messages; TLS and
//! token checks live in the transport layer.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::backup::RestoreOutcome;
use crate::files::FileEntry;
use crate::node::protocol::{
    BackupCreateRequest, BackupRestoreRequest, FileUploadRequest, ModrinthInstallRequest,
    NodeReply, NodeRequest, ProvisionRequest, StartRequest,
};
use crate::node::token::{hash_matches, NodeToken};
use crate::node::Node;
use crate::runtime::Status;

/// Protocol version understood by this build. Every request and response
/// carries it so mismatched agents fail with a clear error.
pub const PROTOCOL_VERSION: u32 = 1;
pub const RPC_PATH: &str = "/v1/rpc";
pub const ENROLL_PATH: &str = "/v1/enroll";
/// Header the panel sends so the node can check the panel token.
pub const PANEL_TOKEN_HEADER: &str = "x-crafthost-panel-token";
/// Header the node returns so the panel can check its stored token hash.
pub const NODE_TOKEN_HEADER: &str = "x-crafthost-node-token";
/// Largest accepted HTTP body. File writes are bounded by the editor limit;
/// this cap protects the parser before JSON decoding.
pub const MAX_HTTP_BODY: usize = 4 * 1024 * 1024;

/// The ten remote node operations. Existing request structs are reused as the
/// operation payloads instead of defining a second server-control model.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum WireOperation {
    Health,
    Status {
        server_id: String,
    },
    Start(StartRequest),
    Stop {
        server_id: String,
    },
    Command {
        server_id: String,
        command: String,
    },
    CommandAndWait {
        server_id: String,
        command: String,
    },
    Console {
        server_id: String,
        after_seq: u64,
    },
    Players {
        server_id: String,
    },
    Kill {
        server_id: String,
    },
    FileList {
        root: PathBuf,
        relative: PathBuf,
    },
    FileRead {
        root: PathBuf,
        relative: PathBuf,
    },
    FileWrite {
        root: PathBuf,
        relative: PathBuf,
        original: String,
        text: String,
    },
    CreateFolder {
        root: PathBuf,
        relative: PathBuf,
        name: String,
    },
    RenameEntry {
        root: PathBuf,
        relative: PathBuf,
        new_name: String,
    },
    DeleteFile {
        root: PathBuf,
        relative: PathBuf,
    },
    ExtractZip {
        root: PathBuf,
        relative: PathBuf,
        destination: PathBuf,
    },
    InstallFile(crate::node::protocol::InstallFileRequest),
    InstallModrinth(ModrinthInstallRequest),
    FileDownload {
        root: PathBuf,
        relative: PathBuf,
        offset: u64,
        max_bytes: u32,
    },
    FileUpload(FileUploadRequest),
    Provision(ProvisionRequest),
    MigrateServer(crate::node::protocol::MigrateRequest),
    CrashExplanation {
        server_dir: PathBuf,
    },
    DeleteServerFolder {
        server_dir: PathBuf,
    },
    EnsureServerFolder {
        dir: PathBuf,
    },
    NodeStats,
    ServerUsage {
        server_id: String,
        server_dir: PathBuf,
    },
    WriteProperties {
        dir: PathBuf,
        properties: crate::minecraft::Properties,
    },
    BackupList {
        server_dir: PathBuf,
    },
    BackupCreate(BackupCreateRequest),
    BackupRestore(BackupRestoreRequest),
    DeleteBackup {
        path: PathBuf,
    },
    PruneBackups(crate::node::protocol::BackupPruneRequest),
    DiscordBotConfigure {
        token: Option<String>,
        content: crate::content_packages::DiscordBotContent,
        servers: Vec<crate::model::ServerConfig>,
        addresses: Vec<(String, String)>,
    },
}

impl WireOperation {
    pub fn to_node_request(&self) -> NodeRequest {
        match self {
            Self::Health => NodeRequest::Health,
            Self::Status { server_id } => NodeRequest::Status {
                server_id: server_id.clone(),
            },
            Self::Start(request) => NodeRequest::Start(request.clone()),
            Self::Stop { server_id } => NodeRequest::Stop {
                server_id: server_id.clone(),
            },
            Self::Command { server_id, command } => NodeRequest::Command {
                server_id: server_id.clone(),
                command: command.clone(),
            },
            Self::CommandAndWait { server_id, command } => NodeRequest::CommandAndWait {
                server_id: server_id.clone(),
                command: command.clone(),
            },
            Self::Console {
                server_id,
                after_seq,
            } => NodeRequest::Console {
                server_id: server_id.clone(),
                after_seq: *after_seq,
            },
            Self::Players { server_id } => NodeRequest::Players {
                server_id: server_id.clone(),
            },
            Self::Kill { server_id } => NodeRequest::Kill {
                server_id: server_id.clone(),
            },
            Self::FileList { root, relative } => NodeRequest::ListFiles {
                root: root.clone(),
                relative: relative.clone(),
            },
            Self::FileRead { root, relative } => NodeRequest::ReadFile {
                root: root.clone(),
                relative: relative.clone(),
            },
            Self::FileWrite {
                root,
                relative,
                original,
                text,
            } => NodeRequest::WriteFile {
                root: root.clone(),
                relative: relative.clone(),
                original: original.clone(),
                text: text.clone(),
            },
            Self::CreateFolder {
                root,
                relative,
                name,
            } => NodeRequest::CreateFolder {
                root: root.clone(),
                relative: relative.clone(),
                name: name.clone(),
            },
            Self::RenameEntry {
                root,
                relative,
                new_name,
            } => NodeRequest::RenameEntry {
                root: root.clone(),
                relative: relative.clone(),
                new_name: new_name.clone(),
            },
            Self::DeleteFile { root, relative } => NodeRequest::DeleteFile {
                root: root.clone(),
                relative: relative.clone(),
            },
            Self::ExtractZip {
                root,
                relative,
                destination,
            } => NodeRequest::ExtractZip {
                root: root.clone(),
                relative: relative.clone(),
                destination: destination.clone(),
            },
            Self::InstallFile(request) => NodeRequest::InstallFile(request.clone()),
            Self::InstallModrinth(request) => NodeRequest::InstallModrinth(request.clone()),
            Self::FileDownload {
                root,
                relative,
                offset,
                max_bytes,
            } => NodeRequest::FileDownload {
                root: root.clone(),
                relative: relative.clone(),
                offset: *offset,
                max_bytes: *max_bytes,
            },
            Self::FileUpload(request) => NodeRequest::FileUpload(request.clone()),
            Self::Provision(request) => NodeRequest::Provision(request.clone()),
            Self::MigrateServer(request) => NodeRequest::MigrateServer(request.clone()),
            Self::CrashExplanation { server_dir } => NodeRequest::CrashExplanation {
                server_dir: server_dir.clone(),
            },
            Self::DeleteServerFolder { server_dir } => NodeRequest::DeleteServerFolder {
                server_dir: server_dir.clone(),
            },
            Self::EnsureServerFolder { dir } => {
                NodeRequest::EnsureServerFolder { dir: dir.clone() }
            }
            Self::NodeStats => NodeRequest::NodeStats,
            Self::ServerUsage {
                server_id,
                server_dir,
            } => NodeRequest::ServerUsage {
                server_id: server_id.clone(),
                server_dir: server_dir.clone(),
            },
            Self::WriteProperties { dir, properties } => NodeRequest::WriteProperties {
                dir: dir.clone(),
                properties: properties.clone(),
            },
            Self::BackupList { server_dir } => NodeRequest::ListBackups {
                server_dir: server_dir.clone(),
            },
            Self::BackupCreate(request) => NodeRequest::CreateBackup(request.clone()),
            Self::BackupRestore(request) => NodeRequest::RestoreBackup(request.clone()),
            Self::DeleteBackup { path } => NodeRequest::DeleteBackup { path: path.clone() },
            Self::PruneBackups(request) => NodeRequest::PruneBackups(request.clone()),
            Self::DiscordBotConfigure {
                token,
                content,
                servers,
                addresses,
            } => NodeRequest::DiscordBotConfigure {
                token: token.clone(),
                content: content.clone(),
                servers: servers.clone(),
                addresses: addresses.clone(),
            },
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WireRequest {
    pub version: u32,
    pub operation: WireOperation,
}

impl WireRequest {
    pub fn new(operation: WireOperation) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            operation,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WireResponse {
    pub version: u32,
    pub ok: bool,
    #[serde(default)]
    pub reply: Option<Box<NodeReply>>,
    #[serde(default)]
    pub error: Option<String>,
}

impl WireResponse {
    pub fn ok(reply: NodeReply) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            ok: true,
            reply: Some(Box::new(reply)),
            error: None,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        let message: String = message.into();
        Self {
            version: PROTOCOL_VERSION,
            ok: false,
            reply: None,
            error: Some(crate::redact::text(&message)),
        }
    }
}

/// Runs one versioned request against a node. A wrong version is refused
/// before the operation reaches the node. Returns the HTTP status code too.
pub fn handle_wire_request(node: &dyn Node, request: &WireRequest) -> (u16, WireResponse) {
    if request.version != PROTOCOL_VERSION {
        return (
            400,
            WireResponse::error(format!(
                "unsupported node protocol version {}; this node speaks version {PROTOCOL_VERSION}",
                request.version
            )),
        );
    }
    if let Some(message) = wire_payload_too_large(&request.operation) {
        return (413, WireResponse::error(message));
    }
    match node.execute(request.operation.to_node_request()) {
        Ok(reply) => (200, WireResponse::ok(reply)),
        Err(error) => (200, WireResponse::error(error)),
    }
}

fn wire_payload_too_large(operation: &WireOperation) -> Option<String> {
    match operation {
        WireOperation::FileUpload(upload) => {
            if upload.total > crate::files::MAX_TRANSFER_BYTES {
                return Some(format!(
                    "That file is larger than the {} MiB transfer limit.",
                    crate::files::MAX_TRANSFER_BYTES / (1024 * 1024)
                ));
            }
            let max_base64 = crate::files::TRANSFER_CHUNK_BYTES.div_ceil(3) * 4 + 4;
            if upload.data.len() > max_base64 {
                return Some(format!(
                    "The upload chunk is larger than the {} KiB limit.",
                    crate::files::TRANSFER_CHUNK_BYTES / 1024
                ));
            }
            None
        }
        WireOperation::FileWrite { original, text, .. } => {
            if text.len() as u64 > crate::files::MAX_EDIT_BYTES
                || original.len() as u64 > crate::files::MAX_EDIT_BYTES
            {
                return Some(format!(
                    "The file is larger than the {} MiB editor limit.",
                    crate::files::MAX_EDIT_BYTES / (1024 * 1024)
                ));
            }
            None
        }
        _ => None,
    }
}

/// Maps a parser error to HTTP 413 for oversized messages and 400 otherwise.
pub fn parse_error_status(error: &str) -> u16 {
    if error.contains("larger than") || error.contains("too large") {
        413
    } else {
        400
    }
}

/// Checks the operation reply matches the operation that was sent. This keeps
/// a malformed or confused peer from passing an unrelated reply to the panel.
pub fn reply_matches(operation: &WireOperation, reply: &NodeReply) -> bool {
    match operation {
        WireOperation::Health => matches!(reply, NodeReply::Health(_)),
        WireOperation::Status { .. } => matches!(
            reply,
            NodeReply::Status(Status::Stopped)
                | NodeReply::Status(Status::Starting)
                | NodeReply::Status(Status::Running)
                | NodeReply::Status(Status::RunningUntracked)
                | NodeReply::Status(Status::Stopping)
                | NodeReply::Status(Status::StoppedUnexpectedly)
        ),
        WireOperation::Start(_) | WireOperation::Stop { .. } => {
            matches!(reply, NodeReply::Unit) || matches!(reply, NodeReply::Stopped(_))
        }
        WireOperation::Command { .. } => matches!(reply, NodeReply::Delivered(_)),
        WireOperation::CommandAndWait { .. } => matches!(reply, NodeReply::Confirmed(_)),
        WireOperation::Console { .. } => matches!(reply, NodeReply::Console { .. }),
        WireOperation::Players { .. } => matches!(reply, NodeReply::Players { .. }),
        WireOperation::Kill { .. } => matches!(reply, NodeReply::Unit),
        WireOperation::FileList { .. } => matches!(reply, NodeReply::Files(_)),
        WireOperation::FileRead { .. } => matches!(reply, NodeReply::Text(_)),
        WireOperation::FileDownload { .. } => matches!(reply, NodeReply::FileChunk(_)),
        WireOperation::FileUpload(_) => matches!(reply, NodeReply::FileWritten(_)),
        WireOperation::Provision(_) => matches!(reply, NodeReply::Provisioned(_)),
        WireOperation::MigrateServer(_) => matches!(reply, NodeReply::Migrated(_)),
        WireOperation::CrashExplanation { .. } => matches!(reply, NodeReply::Crash(_)),
        WireOperation::InstallModrinth(_) => matches!(reply, NodeReply::ModrinthInstalled(_)),
        WireOperation::DeleteServerFolder { .. } | WireOperation::EnsureServerFolder { .. } => {
            matches!(reply, NodeReply::Unit)
        }
        WireOperation::NodeStats => matches!(reply, NodeReply::Stats(_)),
        WireOperation::ServerUsage { .. } => matches!(reply, NodeReply::ServerUsage(_)),
        WireOperation::FileWrite { .. }
        | WireOperation::CreateFolder { .. }
        | WireOperation::RenameEntry { .. }
        | WireOperation::DeleteFile { .. }
        | WireOperation::InstallFile(_)
        | WireOperation::WriteProperties { .. } => match reply {
            NodeReply::Unit => true,
            NodeReply::Path(_) => matches!(
                operation,
                WireOperation::CreateFolder { .. } | WireOperation::RenameEntry { .. }
            ),
            _ => false,
        },
        WireOperation::ExtractZip { .. } => matches!(reply, NodeReply::Extracted(_)),
        WireOperation::BackupList { .. } => matches!(reply, NodeReply::Backups(_)),
        WireOperation::BackupCreate(_) => matches!(reply, NodeReply::BackupCreated(_)),
        WireOperation::BackupRestore(_) => matches!(reply, NodeReply::Restored(_)),
        WireOperation::DeleteBackup { .. } => matches!(reply, NodeReply::Unit),
        WireOperation::PruneBackups(_) => matches!(reply, NodeReply::PruneOutcome(_)),
        WireOperation::DiscordBotConfigure { .. } => matches!(reply, NodeReply::Unit),
    }
}

/// Parsed HTTP request with case-insensitive header lookup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

pub fn encode_http_request(
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Vec<u8> {
    encode_http_request_with_host(method, "crafthost", path, headers, body)
}

/// Same as [`encode_http_request`] with an explicit Host header. The panel
/// checks the Host header, so the panel heartbeat transport sends its loopback
/// authority here.
pub fn encode_http_request_with_host(
    method: &str,
    host: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Vec<u8> {
    let mut out = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\n");
    for (name, value) in headers {
        let name = name.replace(['\r', '\n'], "");
        let value = value.replace(['\r', '\n'], "");
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str(&format!(
        "Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    ));
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

pub fn parse_http_request(raw: &[u8]) -> Result<HttpRequest, String> {
    let (head, body) = split_http_message(raw)?;
    let mut lines = head.lines();
    let request_line = lines
        .next()
        .ok_or_else(|| "empty HTTP request".to_string())?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| "missing HTTP method".to_string())?
        .to_string();
    let path = parts
        .next()
        .ok_or_else(|| "missing HTTP path".to_string())?
        .to_string();
    if !path.starts_with('/') || path.contains("..") || path.contains('\r') || path.contains('\n') {
        return Err("invalid HTTP path".to_string());
    }
    let version = parts
        .next()
        .ok_or_else(|| "missing HTTP version".to_string())?;
    if !version.starts_with("HTTP/1.") {
        return Err("unsupported HTTP version".to_string());
    }
    let headers = parse_headers(lines)?;
    let length = content_length(&headers)?;
    if length > MAX_HTTP_BODY {
        return Err(format!(
            "HTTP body is larger than the {} byte limit",
            MAX_HTTP_BODY
        ));
    }
    if body.len() != length {
        return Err(format!(
            "HTTP body length {} does not match Content-Length {length}",
            body.len()
        ));
    }
    Ok(HttpRequest {
        method,
        path,
        headers,
        body: body.to_vec(),
    })
}

pub fn encode_http_response(response: &HttpResponse) -> Vec<u8> {
    let reason = match response.status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        413 => "Payload Too Large",
        _ => "Error",
    };
    let mut out = format!("HTTP/1.1 {} {reason}\r\n", response.status);
    for (name, value) in &response.headers {
        let name = name.replace(['\r', '\n'], "");
        let value = value.replace(['\r', '\n'], "");
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    if !response
        .headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
    {
        out.push_str("Content-Type: application/json\r\n");
    }
    out.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        response.body.len()
    ));
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(&response.body);
    bytes
}

pub fn parse_http_response(raw: &[u8]) -> Result<HttpResponse, String> {
    let (head, body) = split_http_message(raw)?;
    let mut lines = head.lines();
    let status_line = lines
        .next()
        .ok_or_else(|| "empty HTTP response".to_string())?;
    let mut parts = status_line.split_whitespace();
    let version = parts
        .next()
        .ok_or_else(|| "missing HTTP version".to_string())?;
    if !version.starts_with("HTTP/1.") {
        return Err("unsupported HTTP version".to_string());
    }
    let status = parts
        .next()
        .ok_or_else(|| "missing HTTP status".to_string())?
        .parse::<u16>()
        .map_err(|_| "invalid HTTP status".to_string())?;
    let headers = parse_headers(lines)?;
    let length = content_length(&headers)?;
    if body.len() != length {
        return Err(format!(
            "HTTP body length {} does not match Content-Length {length}",
            body.len()
        ));
    }
    if length > MAX_HTTP_BODY {
        return Err(format!(
            "HTTP body is larger than the {} byte limit",
            MAX_HTTP_BODY
        ));
    }
    Ok(HttpResponse {
        status,
        headers,
        body: body.to_vec(),
    })
}

fn split_http_message(raw: &[u8]) -> Result<(String, &[u8]), String> {
    if raw.len() > MAX_HTTP_BODY + 64 * 1024 {
        return Err("HTTP message is too large".to_string());
    }
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| "HTTP headers are incomplete".to_string())?;
    let head =
        std::str::from_utf8(&raw[..split]).map_err(|_| "HTTP headers are not text".to_string())?;
    Ok((head.to_string(), &raw[split + 4..]))
}

fn parse_headers<'a>(
    lines: impl Iterator<Item = &'a str>,
) -> Result<Vec<(String, String)>, String> {
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| "invalid HTTP header".to_string())?;
        let name = name.trim();
        if name.is_empty() {
            return Err("empty HTTP header name".to_string());
        }
        headers.push((name.to_string(), value.trim().to_string()));
        if headers.len() > 64 {
            return Err("too many HTTP headers".to_string());
        }
    }
    Ok(headers)
}

fn content_length(headers: &[(String, String)]) -> Result<usize, String> {
    let values: Vec<&str> = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map(|(_, value)| value.as_str())
        .collect();
    if values.is_empty() {
        return Ok(0);
    }
    if values.len() > 1 {
        return Err("duplicate Content-Length header".to_string());
    }
    values
        .first()
        .copied()
        .ok_or_else(|| "invalid Content-Length header".to_string())?
        .parse::<usize>()
        .map_err(|_| "invalid Content-Length header".to_string())
}

fn json_response(status: u16, response: &WireResponse) -> HttpResponse {
    let body = serde_json::to_vec(response)
        .unwrap_or_else(|_| bridge_error_body("could not encode the node response"));
    HttpResponse {
        status,
        headers: Vec::new(),
        body,
    }
}

fn bridge_error_body(message: &str) -> Vec<u8> {
    format!(
        r#"{{"version":{PROTOCOL_VERSION},"ok":false,"error":{}}}"#,
        json_string(&crate::redact::text(message))
    )
    .into_bytes()
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"error\"".to_string())
}

/// Decodes one HTTP request and routes it to the node. Malformed requests and
/// wrong versions get a JSON error response; no operation runs on either.
pub fn http_request_to_wire(raw: &[u8]) -> Result<(HttpRequest, WireRequest), HttpResponse> {
    let request = parse_http_request(raw).map_err(|error| {
        json_response(
            parse_error_status(&error),
            &WireResponse::error(format!("invalid HTTP request: {error}")),
        )
    })?;
    if request.method != "POST" || request.path != RPC_PATH {
        return Err(json_response(
            404,
            &WireResponse::error(format!(
                "unknown node endpoint {} {}; use POST {RPC_PATH}",
                request.method, request.path
            )),
        ));
    }
    let wire: WireRequest = serde_json::from_slice(&request.body).map_err(|error| {
        json_response(
            400,
            &WireResponse::error(format!("invalid node protocol message: {error}")),
        )
    })?;
    Ok((request, wire))
}

/// Handles one raw HTTP request for the node protocol without opening a
/// socket. The loopback agent uses its own JSON-line socket; the remote
/// endpoint and tests call this function.
pub fn handle_http_request(node: &dyn Node, raw: &[u8]) -> Vec<u8> {
    let response = match http_request_to_wire(raw) {
        Ok((_, wire)) => {
            let (status, response) = handle_wire_request(node, &wire);
            json_response(status, &response)
        }
        Err(response) => response,
    };
    encode_http_response(&response)
}

/// Node-side authenticated HTTP handler. It checks the panel token before any
/// operation runs and attaches the node token to the response so the panel can
/// check it against its stored hash.
pub fn handle_authorized_http_request(
    node: &dyn Node,
    panel_token_hash: &str,
    node_token: &NodeToken,
    raw: &[u8],
) -> Vec<u8> {
    let request = match parse_http_request(raw) {
        Ok(request) => request,
        Err(error) => {
            return encode_http_response(&json_response(
                parse_error_status(&error),
                &WireResponse::error(format!("invalid HTTP request: {error}")),
            ));
        }
    };
    let presented = request.header(PANEL_TOKEN_HEADER).unwrap_or_default();
    if !hash_matches(panel_token_hash, presented) {
        return encode_http_response(&json_response(
            401,
            &WireResponse::error("unauthorized: panel token is missing or wrong"),
        ));
    }
    let response = match http_request_to_wire(raw) {
        Ok((_, wire)) => {
            let (status, response) = handle_wire_request(node, &wire);
            json_response(status, &response)
        }
        Err(response) => response,
    };
    let mut response = response;
    response.headers.push((
        NODE_TOKEN_HEADER.to_string(),
        node_token.as_str().to_string(),
    ));
    encode_http_response(&response)
}

/// Extracts and verifies a protocol reply from a node response. Both the HTTP
/// status and the protocol version are checked.
pub fn parse_wire_response(response: &HttpResponse) -> Result<WireResponse, String> {
    let wire: WireResponse = serde_json::from_slice(&response.body)
        .map_err(|error| crate::redact::text(&format!("invalid node protocol reply: {error}")))?;
    if wire.version != PROTOCOL_VERSION {
        return Err(format!(
            "unsupported node protocol version {}; expected {PROTOCOL_VERSION}",
            wire.version
        ));
    }
    Ok(wire)
}

/// Convenience used by remote clients: verifies that a restore reply contains
/// a restore outcome rather than an unrelated node reply.
pub fn restore_outcome(reply: &NodeReply) -> Option<&RestoreOutcome> {
    match reply {
        NodeReply::Restored(outcome) => Some(outcome),
        _ => None,
    }
}

/// Convenience used by remote clients: verifies a file listing reply.
pub fn file_entries(reply: &NodeReply) -> Option<&[FileEntry]> {
    match reply {
        NodeReply::Files(entries) => Some(entries),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::ArchiveContext;
    use crate::node::{LocalNode, NodeIdentity};
    use base64::Engine as _;
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(1);

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "crafthost-wire-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn all_operations(root: &Path) -> Vec<WireOperation> {
        let context = ArchiveContext {
            server_id: "srv".to_string(),
            server_name: "Server".to_string(),
            minecraft_version: "1.21.4".to_string(),
            loader: "Paper".to_string(),
        };
        vec![
            WireOperation::Health,
            WireOperation::Status {
                server_id: "srv".to_string(),
            },
            WireOperation::Start(StartRequest {
                config: crate::model::ServerConfig::new("Server", root.to_path_buf()),
                java: "java".to_string(),
                java_major: Some(21),
                port: 25565,
            }),
            WireOperation::Stop {
                server_id: "srv".to_string(),
            },
            WireOperation::Command {
                server_id: "srv".to_string(),
                command: "say hi".to_string(),
            },
            WireOperation::FileList {
                root: root.to_path_buf(),
                relative: PathBuf::new(),
            },
            WireOperation::FileRead {
                root: root.to_path_buf(),
                relative: PathBuf::from("server.properties"),
            },
            WireOperation::FileWrite {
                root: root.to_path_buf(),
                relative: PathBuf::from("server.properties"),
                original: "server-port=25565\n".to_string(),
                text: "server-port=25570\n".to_string(),
            },
            WireOperation::BackupList {
                server_dir: root.to_path_buf(),
            },
            WireOperation::BackupCreate(BackupCreateRequest {
                server_dir: root.to_path_buf(),
                context: context.clone(),
                level: "world".to_string(),
                world_only: true,
                reason: crate::backup::Reason::Manual,
            }),
            WireOperation::BackupRestore(BackupRestoreRequest {
                server_dir: root.to_path_buf(),
                archive: root.join("backups/world.zip"),
                context: context.clone(),
                level: "world".to_string(),
            }),
            WireOperation::FileDownload {
                root: root.to_path_buf(),
                relative: PathBuf::from("server.properties"),
                offset: 0,
                max_bytes: 4096,
            },
            WireOperation::FileUpload(FileUploadRequest {
                root: root.to_path_buf(),
                relative: PathBuf::from("plugins/upload.bin"),
                upload_id: "0123456789abcdef".to_string(),
                offset: 0,
                total: 3,
                data: "YWJj".to_string(),
                last: true,
            }),
            WireOperation::Provision(ProvisionRequest {
                server_id: "srv".to_string(),
                name: "Server".to_string(),
                dir: root.join("new-server"),
                software: crate::loader::ServerFlavor::Paper,
                version: "1.21.4".to_string(),
                port: 25565,
                memory_mb: 2048,
                players: 20,
                motd: "A Minecraft server".to_string(),
                accept_eula: true,
            }),
            WireOperation::InstallModrinth(ModrinthInstallRequest {
                server_dir: root.to_path_buf(),
                kind: crate::content_install::InstallContentKind::Plugins,
                slug: "test-plugin".to_string(),
                version_id: "ver-1".to_string(),
                overwrite: false,
                api_base: "https://api.modrinth.com/v2".to_string(),
            }),
            WireOperation::DeleteServerFolder {
                server_dir: root.join("server"),
            },
            WireOperation::NodeStats,
            WireOperation::PruneBackups(crate::node::protocol::BackupPruneRequest {
                server_dir: root.to_path_buf(),
                retention: crate::backup::Retention { keep: 5, days: 0 },
                now: 100,
            }),
        ]
    }

    #[test]
    fn protocol_round_trips_all_operations_over_http() {
        let root = scratch("roundtrip");
        let operations = all_operations(&root);
        assert_eq!(operations.len(), 18);
        for operation in operations {
            let wire = WireRequest::new(operation);
            let body = serde_json::to_vec(&wire).unwrap();
            let raw = encode_http_request(
                "POST",
                RPC_PATH,
                &[("Content-Type", "application/json")],
                &body,
            );
            let (http, decoded) = http_request_to_wire(&raw).expect("valid HTTP request");
            assert_eq!(http.method, "POST");
            assert_eq!(http.path, RPC_PATH);
            assert_eq!(decoded.version, PROTOCOL_VERSION);
            let before = serde_json::to_value(&wire.operation).unwrap();
            let after = serde_json::to_value(&decoded.operation).unwrap();
            assert_eq!(before, after);
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn protocol_version_mismatch_is_refused_before_the_node_runs() {
        let local = LocalNode::new(
            &egui::Context::default(),
            NodeIdentity::local_default(),
            scratch("state"),
        );
        let request = WireRequest {
            version: PROTOCOL_VERSION + 1,
            operation: WireOperation::FileWrite {
                root: PathBuf::from("unused"),
                relative: PathBuf::from("unused"),
                original: String::new(),
                text: String::new(),
            },
        };
        let (status, response) = handle_wire_request(&local, &request);
        assert_eq!(status, 400);
        assert!(!response.ok);
        let error = response.error.unwrap();
        assert!(error.contains("protocol version"), "{error}");
        let raw = encode_http_request(
            "POST",
            RPC_PATH,
            &[],
            &serde_json::to_vec(&request).unwrap(),
        );
        let reply = parse_http_response(&handle_http_request(&local, &raw)).unwrap();
        assert_eq!(reply.status, 400);
        let wire = parse_wire_response(&reply).unwrap();
        assert!(!wire.ok);
        assert!(wire
            .error
            .unwrap()
            .contains("unsupported node protocol version"));
    }

    #[test]
    fn http_file_operations_route_through_the_wire_handler() {
        let root = scratch("files");
        fs::create_dir_all(root.join("plugins")).unwrap();
        fs::write(root.join("server.properties"), "server-port=25565\n").unwrap();
        let local = LocalNode::new(
            &egui::Context::default(),
            NodeIdentity::local_default(),
            scratch("state2"),
        );
        let call = |operation: WireOperation| {
            let request = WireRequest::new(operation);
            let raw = encode_http_request(
                "POST",
                RPC_PATH,
                &[],
                &serde_json::to_vec(&request).unwrap(),
            );
            let reply = parse_http_response(&handle_http_request(&local, &raw)).unwrap();
            assert_eq!(reply.status, 200);
            parse_wire_response(&reply).unwrap()
        };

        let listed = call(WireOperation::FileList {
            root: root.clone(),
            relative: PathBuf::new(),
        });
        assert!(listed.ok);
        let entries = file_entries(listed.reply.as_deref().unwrap()).unwrap();
        assert!(entries
            .iter()
            .any(|entry| entry.name == "server.properties"));

        let read = call(WireOperation::FileRead {
            root: root.clone(),
            relative: PathBuf::from("server.properties"),
        });
        assert_eq!(
            match read.reply.as_deref().unwrap() {
                NodeReply::Text(text) => text.as_str(),
                _ => panic!("expected text"),
            },
            "server-port=25565\n"
        );

        let written = call(WireOperation::FileWrite {
            root: root.clone(),
            relative: PathBuf::from("server.properties"),
            original: "server-port=25565\n".to_string(),
            text: "server-port=25570\n".to_string(),
        });
        assert!(written.ok);
        assert_eq!(
            fs::read_to_string(root.join("server.properties")).unwrap(),
            "server-port=25570\n"
        );

        let backups = call(WireOperation::BackupList {
            server_dir: root.clone(),
        });
        assert!(backups.ok);
        assert!(matches!(
            backups.reply.as_deref(),
            Some(NodeReply::Backups(_))
        ));

        let chunk = call(WireOperation::FileDownload {
            root: root.clone(),
            relative: PathBuf::from("server.properties"),
            offset: 0,
            max_bytes: 8,
        });
        assert!(chunk.ok);
        match chunk.reply.as_deref().unwrap() {
            NodeReply::FileChunk(chunk) => {
                assert_eq!(chunk.offset, 0);
                assert_eq!(chunk.total, 18);
                assert!(!chunk.eof);
                assert_eq!(
                    base64::engine::general_purpose::STANDARD
                        .decode(&chunk.data)
                        .unwrap(),
                    b"server-p"
                );
            }
            _ => panic!("expected a file chunk"),
        }
        let uploaded = call(WireOperation::FileUpload(FileUploadRequest {
            root: root.clone(),
            relative: PathBuf::from("plugins/upload.bin"),
            upload_id: "0123456789abcdef".to_string(),
            offset: 0,
            total: 3,
            data: "YWJj".to_string(),
            last: true,
        }));
        assert!(uploaded.ok);
        assert!(matches!(
            uploaded.reply.as_deref(),
            Some(NodeReply::FileWritten(3))
        ));
        assert_eq!(fs::read(root.join("plugins/upload.bin")).unwrap(), b"abc");
        let stats = call(WireOperation::NodeStats);
        assert!(stats.ok);
        assert!(matches!(stats.reply.as_deref(), Some(NodeReply::Stats(_))));
        let traversal = call(WireOperation::FileDownload {
            root: root.clone(),
            relative: PathBuf::from("../outside.txt"),
            offset: 0,
            max_bytes: 8,
        });
        assert!(!traversal.ok);
        assert!(traversal
            .error
            .unwrap_or_default()
            .contains("outside the server folder"));
        let bad_upload = call(WireOperation::FileUpload(FileUploadRequest {
            root: root.clone(),
            relative: PathBuf::from("../outside.bin"),
            upload_id: "0123456789abcdef".to_string(),
            offset: 0,
            total: 1,
            data: "eA==".to_string(),
            last: true,
        }));
        assert!(!bad_upload.ok);
        let bad_provision = call(WireOperation::Provision(ProvisionRequest {
            server_id: "srv".to_string(),
            name: "Bad".to_string(),
            dir: PathBuf::from("relative/server"),
            software: crate::loader::ServerFlavor::Paper,
            version: "1.21.4".to_string(),
            port: 25565,
            memory_mb: 2048,
            players: 20,
            motd: "Bad".to_string(),
            accept_eula: true,
        }));
        assert!(!bad_provision.ok);

        let malformed = parse_http_response(&handle_http_request(&local, b"nope")).unwrap();
        assert_eq!(malformed.status, 400);
        assert!(!parse_wire_response(&malformed).unwrap().ok);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn token_headers_are_checked_before_operation_and_node_token_returns() {
        let root = scratch("auth");
        fs::write(root.join("keep.txt"), "keep").unwrap();
        let local = LocalNode::new(
            &egui::Context::default(),
            NodeIdentity::local_default(),
            scratch("state3"),
        );
        let panel = NodeToken::from_value("a".repeat(64).as_str());
        let panel_hash = crate::node::token::hash_token(panel.as_str());
        let node_token = NodeToken::from_value("b".repeat(64).as_str());
        let request = WireRequest::new(WireOperation::FileWrite {
            root: root.clone(),
            relative: PathBuf::from("keep.txt"),
            original: "keep".to_string(),
            text: "changed".to_string(),
        });
        let body = serde_json::to_vec(&request).unwrap();

        let missing = encode_http_request("POST", RPC_PATH, &[], &body);
        let reply = parse_http_response(&handle_authorized_http_request(
            &local,
            &panel_hash,
            &node_token,
            &missing,
        ))
        .unwrap();
        assert_eq!(reply.status, 401);
        assert!(!parse_wire_response(&reply).unwrap().ok);
        assert_eq!(fs::read_to_string(root.join("keep.txt")).unwrap(), "keep");

        let wrong = encode_http_request("POST", RPC_PATH, &[(PANEL_TOKEN_HEADER, "wrong")], &body);
        let reply = parse_http_response(&handle_authorized_http_request(
            &local,
            &panel_hash,
            &node_token,
            &wrong,
        ))
        .unwrap();
        assert_eq!(reply.status, 401);
        assert_eq!(fs::read_to_string(root.join("keep.txt")).unwrap(), "keep");

        let valid = encode_http_request(
            "POST",
            RPC_PATH,
            &[(PANEL_TOKEN_HEADER, panel.as_str())],
            &body,
        );
        let reply = parse_http_response(&handle_authorized_http_request(
            &local,
            &panel_hash,
            &node_token,
            &valid,
        ))
        .unwrap();
        assert_eq!(reply.status, 200);
        let wire = parse_wire_response(&reply).unwrap();
        assert!(wire.ok);
        assert!(
            matches!(reply.header(NODE_TOKEN_HEADER), Some(value) if value == node_token.as_str())
        );
        assert_eq!(
            fs::read_to_string(root.join("keep.txt")).unwrap(),
            "changed"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn oversized_requests_get_413_and_file_rpcs_stay_inside_the_server_folder() {
        let root = scratch("payload-root");
        let outside = scratch("payload-outside");
        fs::write(root.join("keep.txt"), "keep").unwrap();
        fs::write(outside.join("secret.txt"), "top secret").unwrap();
        let local = LocalNode::new(
            &egui::Context::default(),
            NodeIdentity::local_default(),
            scratch("payload-state"),
        );
        let call = |operation: WireOperation| {
            let request = WireRequest::new(operation);
            let body = serde_json::to_vec(&request).unwrap();
            let raw = encode_http_request("POST", RPC_PATH, &[], &body);
            parse_http_response(&handle_http_request(&local, &raw)).unwrap()
        };

        let big_upload = call(WireOperation::FileUpload(FileUploadRequest {
            root: root.clone(),
            relative: PathBuf::from("big.bin"),
            upload_id: "0123456789abcdef".to_string(),
            offset: 0,
            total: crate::files::MAX_TRANSFER_BYTES + 1,
            data: "eA==".to_string(),
            last: false,
        }));
        assert_eq!(big_upload.status, 413);
        assert!(!parse_wire_response(&big_upload).unwrap().ok);

        let big_write = call(WireOperation::FileWrite {
            root: root.clone(),
            relative: PathBuf::from("keep.txt"),
            original: String::new(),
            text: "a".repeat(crate::files::MAX_EDIT_BYTES as usize + 1),
        });
        assert_eq!(big_write.status, 413);
        assert!(!parse_wire_response(&big_write).unwrap().ok);
        assert_eq!(fs::read_to_string(root.join("keep.txt")).unwrap(), "keep");

        let mut oversized_http = format!(
            "POST {RPC_PATH} HTTP/1.1\r\nHost: crafthost\r\nContent-Length: {}\r\n\r\n",
            MAX_HTTP_BODY + 1
        )
        .into_bytes();
        oversized_http.extend_from_slice(b"{}");
        let response = parse_http_response(&handle_http_request(&local, &oversized_http)).unwrap();
        assert_eq!(response.status, 413);

        let bad_operations = vec![
            WireOperation::FileList {
                root: root.clone(),
                relative: PathBuf::from("../"),
            },
            WireOperation::FileRead {
                root: root.clone(),
                relative: PathBuf::from("../secret.txt"),
            },
            WireOperation::FileWrite {
                root: root.clone(),
                relative: PathBuf::from("../secret.txt"),
                original: "top secret".to_string(),
                text: "changed".to_string(),
            },
            WireOperation::CreateFolder {
                root: root.clone(),
                relative: PathBuf::from("../"),
                name: "escaped".to_string(),
            },
            WireOperation::RenameEntry {
                root: root.clone(),
                relative: PathBuf::from("../secret.txt"),
                new_name: "renamed.txt".to_string(),
            },
            WireOperation::DeleteFile {
                root: root.clone(),
                relative: PathBuf::from("../secret.txt"),
            },
            WireOperation::FileDownload {
                root: root.clone(),
                relative: PathBuf::from("../secret.txt"),
                offset: 0,
                max_bytes: 64,
            },
            WireOperation::FileUpload(FileUploadRequest {
                root: root.clone(),
                relative: PathBuf::from("../upload.bin"),
                upload_id: "0123456789abcdef".to_string(),
                offset: 0,
                total: 1,
                data: "eA==".to_string(),
                last: true,
            }),
        ];
        for operation in bad_operations {
            let response = call(operation);
            assert_eq!(response.status, 200);
            let wire = parse_wire_response(&response).unwrap();
            assert!(!wire.ok, "traversal must be refused");
            assert!(wire
                .error
                .unwrap_or_default()
                .contains("outside the server folder"));
        }
        assert_eq!(
            fs::read_to_string(outside.join("secret.txt")).unwrap(),
            "top secret"
        );
        assert!(!outside.join("escaped").exists());
        assert!(!outside.join("upload.bin").exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(&outside, root.join("escape-link")).unwrap();
            let linked_operations = vec![
                WireOperation::FileList {
                    root: root.clone(),
                    relative: PathBuf::from("escape-link"),
                },
                WireOperation::FileRead {
                    root: root.clone(),
                    relative: PathBuf::from("escape-link/secret.txt"),
                },
                WireOperation::FileWrite {
                    root: root.clone(),
                    relative: PathBuf::from("escape-link/secret.txt"),
                    original: "top secret".to_string(),
                    text: "changed".to_string(),
                },
                WireOperation::DeleteFile {
                    root: root.clone(),
                    relative: PathBuf::from("escape-link/secret.txt"),
                },
                WireOperation::FileUpload(FileUploadRequest {
                    root: root.clone(),
                    relative: PathBuf::from("escape-link/upload.bin"),
                    upload_id: "0123456789abcdef".to_string(),
                    offset: 0,
                    total: 1,
                    data: "eA==".to_string(),
                    last: true,
                }),
            ];
            for operation in linked_operations {
                let response = call(operation);
                let wire = parse_wire_response(&response).unwrap();
                assert!(!wire.ok, "symlink escape must be refused");
                assert!(wire
                    .error
                    .unwrap_or_default()
                    .contains("outside the server folder"));
            }
            assert_eq!(
                fs::read_to_string(outside.join("secret.txt")).unwrap(),
                "top secret"
            );
            assert!(!outside.join("upload.bin").exists());
        }
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(outside);
    }

    #[test]
    fn wire_errors_mask_tokens_passwords_and_home_user_names() {
        let token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let response = WireResponse::error(format!(
            "node failed at C:\\Users\\Joris\\node token={token} password=hunter2 node_token=abc123secret"
        ));
        let error = response.error.unwrap_or_default();
        for secret in [token, "hunter2", "abc123secret", "Joris"] {
            assert!(!error.contains(secret), "{secret:?} leaked in {error:?}");
        }
        assert!(error.contains("[redacted]"), "{error:?}");
        assert!(error.contains("[home]"), "{error:?}");

        let fallback = String::from_utf8(bridge_error_body(
            "bridge token=abc123secret at C:\\Users\\Joris\\bridge",
        ))
        .unwrap();
        for secret in ["abc123secret", "Joris"] {
            assert!(
                !fallback.contains(secret),
                "{secret:?} leaked in {fallback:?}"
            );
        }
        assert!(fallback.contains("[redacted]") && fallback.contains("[home]"));
    }
}
