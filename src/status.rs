//! Minecraft Server List Ping (status protocol).
//!
//! This is deliberately a read-only diagnostic: it performs the handshake and
//! status request, parses the JSON response, and closes the socket. It never
//! starts a client and never writes launcher preferences.

use std::fmt;
use std::io::{Cursor, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use serde_json::Value;

/// A protocol version understood by modern vanilla servers. The status
/// handshake does not require the client's exact version.
const STATUS_PROTOCOL: i32 = 769;
const CONNECT_TIMEOUT: Duration = Duration::from_millis(700);
const IO_TIMEOUT: Duration = Duration::from_millis(1_500);
const MAX_PACKET: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusErrorKind {
    /// The socket could not be opened or resolved.
    Connection,
    /// Bytes arrived, but they were not a Minecraft status response.
    Malformed,
    /// The connection opened, but the handshake was rejected or timed out.
    Handshake,
}

impl StatusErrorKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Connection => "Connection refused or timed out",
            Self::Malformed => "Not a Minecraft status server (malformed response)",
            Self::Handshake => "Minecraft handshake rejected or timed out",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusError {
    pub kind: StatusErrorKind,
    pub detail: String,
}

impl StatusError {
    pub fn new(kind: StatusErrorKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }

    pub fn connection(detail: impl Into<String>) -> Self {
        Self::new(StatusErrorKind::Connection, detail)
    }

    pub fn malformed(detail: impl Into<String>) -> Self {
        Self::new(StatusErrorKind::Malformed, detail)
    }

    pub fn handshake(detail: impl Into<String>) -> Self {
        Self::new(StatusErrorKind::Handshake, detail)
    }

    pub fn label(&self) -> &'static str {
        self.kind.label()
    }
}

impl fmt::Display for StatusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.label(), self.detail)
    }
}

/// What a successful Server List Ping actually returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerStatus {
    pub motd: String,
    pub version_name: Option<String>,
    pub protocol: Option<i32>,
    pub players_online: Option<u32>,
    pub players_max: Option<u32>,
    pub latency_ms: u128,
}

/// Performs the Minecraft status handshake against one resolved socket.
pub fn check(address: &str) -> Result<ServerStatus, StatusError> {
    let started = Instant::now();
    let sockets = address
        .to_socket_addrs()
        .map_err(|err| StatusError::connection(format!("Could not resolve {address}: {err}")))?;
    let sockets: Vec<_> = sockets.collect();
    if sockets.is_empty() {
        return Err(StatusError::connection(format!(
            "No address resolved for {address}."
        )));
    }

    let mut last_error = None;
    for socket in sockets {
        match TcpStream::connect_timeout(&socket, CONNECT_TIMEOUT) {
            Ok(mut stream) => {
                if let Err(err) = stream.set_read_timeout(Some(IO_TIMEOUT)) {
                    return Err(StatusError::connection(format!(
                        "Could not configure the status connection: {err}"
                    )));
                }
                if let Err(err) = stream.set_write_timeout(Some(IO_TIMEOUT)) {
                    return Err(StatusError::connection(format!(
                        "Could not configure the status connection: {err}"
                    )));
                }
                return ping_stream(&mut stream, socket.ip().to_string(), socket.port(), started);
            }
            Err(err) => last_error = Some(err),
        }
    }

    Err(StatusError::connection(format!(
        "Could not connect to {address}: {}",
        last_error
            .map(|err| err.to_string())
            .unwrap_or_else(|| "connection failed".to_string())
    )))
}

fn ping_stream(
    stream: &mut TcpStream,
    host: String,
    port: u16,
    started: Instant,
) -> Result<ServerStatus, StatusError> {
    let mut handshake = Vec::new();
    write_varint(&mut handshake, 0); // packet id: handshake
    write_varint(&mut handshake, STATUS_PROTOCOL);
    write_string(&mut handshake, &host);
    handshake.extend_from_slice(&port.to_be_bytes());
    write_varint(&mut handshake, 1); // next state: status
    write_frame(stream, &handshake).map_err(|err| {
        StatusError::handshake(format!("Could not send the Minecraft handshake: {err}"))
    })?;

    let status_request = [0u8]; // packet id: status request
    write_frame(stream, &status_request).map_err(|err| {
        StatusError::handshake(format!("Could not send the status request: {err}"))
    })?;

    let body = read_status_packet(stream)?;
    let json = parse_status_body(&body)?;
    let latency_ms = started.elapsed().as_millis();
    parse_status(&json, latency_ms)
}

fn read_status_packet(stream: &mut TcpStream) -> Result<Vec<u8>, StatusError> {
    let length = read_varint(stream)?;
    if length <= 0 {
        return Err(StatusError::malformed(
            "The status response packet had an invalid length.",
        ));
    }
    let length = length as usize;
    if length > MAX_PACKET {
        return Err(StatusError::malformed(format!(
            "The status response is larger than {} bytes.",
            MAX_PACKET
        )));
    }
    let mut body = vec![0u8; length];
    stream.read_exact(&mut body).map_err(|err| {
        StatusError::malformed(format!(
            "The status response was incomplete or timed out after the packet length: {err}"
        ))
    })?;
    Ok(body)
}

fn parse_status_body(body: &[u8]) -> Result<String, StatusError> {
    let mut cursor = Cursor::new(body);
    let packet_id = read_varint_slice(&mut cursor).ok_or_else(|| {
        StatusError::malformed("The status response did not contain a packet id.")
    })?;
    if packet_id != 0 {
        return Err(StatusError::malformed(format!(
            "Unexpected status packet id {packet_id}."
        )));
    }
    let length = read_varint_slice(&mut cursor)
        .ok_or_else(|| StatusError::malformed("The status response did not contain JSON."))?;
    if length < 0 {
        return Err(StatusError::malformed(
            "The status response declared a negative JSON length.",
        ));
    }
    let length = length as usize;
    let remaining = body.len().saturating_sub(cursor.position() as usize);
    if length > remaining {
        return Err(StatusError::malformed(
            "The status response ended before its JSON was complete.",
        ));
    }
    let start = cursor.position() as usize;
    let json = body
        .get(start..start.saturating_add(length))
        .ok_or_else(|| {
            StatusError::malformed("The status response ended before its JSON was complete.")
        })?;
    let text = std::str::from_utf8(json).map_err(|err| {
        StatusError::malformed(format!("The status response was not valid UTF-8: {err}"))
    })?;
    Ok(text.to_string())
}

fn parse_status(json: &str, latency_ms: u128) -> Result<ServerStatus, StatusError> {
    let value: Value = serde_json::from_str(json).map_err(|err| {
        StatusError::malformed(format!("The status response was not valid JSON: {err}"))
    })?;
    if !value.is_object() {
        return Err(StatusError::malformed(
            "The status response was not a JSON object.",
        ));
    }

    // A status response must have the Minecraft status shape. Accepting any
    // JSON object would let an unrelated HTTP/JSON listener look online.
    let version = value
        .get("version")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            StatusError::malformed("The status response did not include a version object.")
        })?;
    let version_name = version
        .get("name")
        .and_then(Value::as_str)
        .map(strip_formatting)
        .ok_or_else(|| {
            StatusError::malformed("The status response did not include a version name.")
        })?;
    let protocol = version
        .get("protocol")
        .and_then(Value::as_i64)
        .map(|protocol| protocol as i32)
        .ok_or_else(|| {
            StatusError::malformed("The status response did not include a protocol number.")
        })?;
    let players = value
        .get("players")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            StatusError::malformed("The status response did not include a players object.")
        })?;
    let players_online = players
        .get("online")
        .and_then(Value::as_u64)
        .map(|online| online.min(u32::MAX as u64) as u32)
        .ok_or_else(|| {
            StatusError::malformed("The status response did not include an online player count.")
        })?;
    let players_max = players
        .get("max")
        .and_then(Value::as_u64)
        .map(|max| max.min(u32::MAX as u64) as u32)
        .ok_or_else(|| {
            StatusError::malformed("The status response did not include a maximum player count.")
        })?;
    let motd = value
        .get("description")
        .map(description_text)
        .unwrap_or_default();
    let motd = if motd.is_empty() {
        "(no MOTD)".to_string()
    } else {
        motd
    };

    Ok(ServerStatus {
        motd,
        version_name: Some(version_name),
        protocol: Some(protocol),
        players_online: Some(players_online),
        players_max: Some(players_max),
        latency_ms,
    })
}

fn description_text(value: &Value) -> String {
    match value {
        Value::String(text) => strip_formatting(text),
        Value::Array(parts) => parts
            .iter()
            .map(description_text)
            .collect::<Vec<_>>()
            .join(""),
        Value::Object(object) => {
            let mut text = object
                .get("text")
                .and_then(Value::as_str)
                .map(strip_formatting)
                .unwrap_or_default();
            if let Some(extra) = object.get("extra").and_then(Value::as_array) {
                for part in extra {
                    text.push_str(&description_text(part));
                }
            }
            text
        }
        _ => String::new(),
    }
}

fn strip_formatting(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '§' {
            chars.next();
        } else {
            out.push(ch);
        }
    }
    out
}

fn read_varint(stream: &mut TcpStream) -> Result<i32, StatusError> {
    let mut value = 0i32;
    let mut shift = 0u32;
    for _ in 0..5 {
        let mut byte = [0u8];
        stream.read_exact(&mut byte).map_err(|err| {
            StatusError::handshake(format!("The server did not answer the handshake: {err}"))
        })?;
        value |= ((byte[0] & 0x7f) as i32) << shift;
        if byte[0] & 0x80 == 0 {
            return Ok(value);
        }
        shift += 7;
    }
    Err(StatusError::malformed(
        "The status response packet length VarInt was too long.",
    ))
}

fn read_varint_slice(cursor: &mut Cursor<&[u8]>) -> Option<i32> {
    let mut value = 0i32;
    let mut shift = 0u32;
    for _ in 0..5 {
        let mut byte = [0u8];
        cursor.read_exact(&mut byte).ok()?;
        value |= ((byte[0] & 0x7f) as i32) << shift;
        if byte[0] & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
    }
    None
}

fn write_frame(stream: &mut TcpStream, body: &[u8]) -> std::io::Result<()> {
    let mut frame = Vec::with_capacity(body.len() + 5);
    write_varint(&mut frame, body.len() as i32);
    frame.extend_from_slice(body);
    stream.write_all(&frame)
}

fn write_string(out: &mut Vec<u8>, text: &str) {
    write_varint(out, text.len() as i32);
    out.extend_from_slice(text.as_bytes());
}

fn write_varint(out: &mut Vec<u8>, value: i32) {
    let mut value = value as u32;
    loop {
        if value & !0x7f == 0 {
            out.push(value as u8);
            return;
        }
        out.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;
    use std::thread;

    mod support {
        // Shared with tests/ui.rs. include! resolves from this source file, so
        // rustfmt does not need to resolve a module path outside src/.
        include!("../tests/support/mod.rs");
    }

    #[test]
    fn reads_motd_version_and_players_from_a_status_response() {
        let (port, handle) = support::status_server(
            r#"{"version":{"name":"1.21.4","protocol":769},"players":{"max":20,"online":3},"description":{"text":"Crafthost Test Server"}}"#,
            1,
        );
        let status = check(&format!("127.0.0.1:{port}")).expect("status ping");
        handle.join().unwrap();
        assert_eq!(status.motd, "Crafthost Test Server");
        assert_eq!(status.version_name.as_deref(), Some("1.21.4"));
        assert_eq!(status.protocol, Some(769));
        assert_eq!(status.players_online, Some(3));
        assert_eq!(status.players_max, Some(20));
    }

    #[test]
    fn accepts_a_plain_string_motd_and_strips_formatting() {
        let (port, handle) = support::status_server(
            r#"{"version":{"name":"Test","protocol":1},"players":{"max":10,"online":1},"description":"§aHello §rworld"}"#,
            1,
        );
        let status = check(&format!("127.0.0.1:{port}")).expect("status ping");
        handle.join().unwrap();
        assert_eq!(status.motd, "Hello world");
    }

    #[test]
    fn reports_a_closed_port_as_a_connection_error() {
        // The OS may reuse a just-released ephemeral port for another test's
        // listener. Retry with a fresh port and keep the strict class check.
        for _ in 0..5 {
            let port = support::closed_port();
            match check(&format!("127.0.0.1:{port}")) {
                Err(error) if error.kind == StatusErrorKind::Connection => return,
                _ => {}
            }
        }
        panic!("every freshly released port was answered instead of refused");
    }

    #[test]
    fn reports_a_listener_that_never_answers_as_a_handshake_error() {
        let (port, handle) = support::silent_server();
        let error = check(&format!("127.0.0.1:{port}")).expect_err("silent listener");
        assert_eq!(error.kind, StatusErrorKind::Handshake);
        assert!(error.detail.contains("did not answer"));
        handle.join().unwrap();
    }

    #[test]
    fn reports_a_non_minecraft_json_payload_as_malformed() {
        let (port, handle) = support::status_server("not json", 1);
        let error = check(&format!("127.0.0.1:{port}")).expect_err("malformed response");
        handle.join().unwrap();
        assert_eq!(error.kind, StatusErrorKind::Malformed);
    }

    #[test]
    fn a_packet_with_the_wrong_id_is_not_a_status_success() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let handshake = support::read_packet(&mut stream);
            support::assert_handshake(&handshake, port);
            let status_request = support::read_packet(&mut stream);
            support::assert_status_request(&status_request);
            let mut frame = Vec::new();
            support::write_varint(&mut frame, 2);
            support::write_varint(&mut frame, 5);
            frame.push(0);
            stream.write_all(&frame).unwrap();
        });
        let error = check(&format!("127.0.0.1:{port}")).expect_err("wrong packet id");
        handle.join().unwrap();
        assert_eq!(error.kind, StatusErrorKind::Malformed);
    }

    #[test]
    fn empty_or_unrelated_json_is_not_a_status_success() {
        for json in ["{}", r#"{"foo":1}"#] {
            let error = parse_status(json, 1).expect_err("not a status object");
            assert_eq!(error.kind, StatusErrorKind::Malformed);
        }
    }
}
