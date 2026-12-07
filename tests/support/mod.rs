//! Shared test support for the Minecraft Server List Ping tests.
//!
//! This file is included by the `src/status.rs` unit tests and by
//! `tests/ui.rs`. It deliberately performs the same handshake assertions in
//! both places, so a protocol regression cannot pass through one test path.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub fn read_varint(stream: &mut TcpStream) -> i32 {
    let mut value = 0i32;
    let mut shift = 0u32;
    loop {
        let mut byte = [0u8];
        stream.read_exact(&mut byte).unwrap();
        value |= ((byte[0] & 0x7f) as i32) << shift;
        if byte[0] & 0x80 == 0 {
            return value;
        }
        shift += 7;
    }
}

pub fn read_packet(stream: &mut TcpStream) -> Vec<u8> {
    let length = read_varint(stream) as usize;
    let mut body = vec![0u8; length];
    stream.read_exact(&mut body).unwrap();
    body
}

pub fn write_varint(out: &mut Vec<u8>, value: i32) {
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

pub fn write_string(out: &mut Vec<u8>, text: &str) {
    write_varint(out, text.len() as i32);
    out.extend_from_slice(text.as_bytes());
}

pub fn status_frame(json: &str) -> Vec<u8> {
    let mut payload = vec![0u8];
    write_string(&mut payload, json);
    let mut frame = Vec::new();
    write_varint(&mut frame, payload.len() as i32);
    frame.extend_from_slice(&payload);
    frame
}

pub fn take_varint(bytes: &mut &[u8]) -> i32 {
    let mut value = 0i32;
    let mut shift = 0u32;
    loop {
        let byte = bytes[0];
        *bytes = &bytes[1..];
        value |= ((byte & 0x7f) as i32) << shift;
        if byte & 0x80 == 0 {
            return value;
        }
        shift += 7;
    }
}

/// Asserts the exact Clientbound Server List Ping handshake sent by Crafthost.
pub fn assert_handshake(body: &[u8], port: u16) {
    let mut bytes = body;
    assert_eq!(take_varint(&mut bytes), 0, "packet id");
    assert_eq!(take_varint(&mut bytes), 769, "protocol");
    let host_len = take_varint(&mut bytes) as usize;
    assert_eq!(&bytes[..host_len], b"127.0.0.1", "host");
    bytes = &bytes[host_len..];
    assert_eq!(&bytes[..2], &port.to_be_bytes(), "port");
    bytes = &bytes[2..];
    assert_eq!(take_varint(&mut bytes), 1, "next state");
    assert!(bytes.is_empty(), "handshake has no trailing bytes");
}

pub fn assert_status_request(body: &[u8]) {
    assert_eq!(body, [0], "status request packet");
}

/// A loopback server that accepts `connections` clients, validates each
/// handshake, and answers with the supplied status JSON.
pub fn status_server(json: &str, connections: usize) -> (u16, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let json = json.to_string();
    let handle = thread::spawn(move || {
        for _ in 0..connections {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let handshake = read_packet(&mut stream);
            assert_handshake(&handshake, port);
            let status_request = read_packet(&mut stream);
            assert_status_request(&status_request);
            stream.write_all(&status_frame(&json)).unwrap();
        }
    });
    (port, handle)
}

/// A listener that accepts exactly one connection and deliberately never
/// answers the status handshake.
pub fn silent_server() -> (u16, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let (_stream, _) = listener.accept().unwrap();
        thread::sleep(Duration::from_secs(3));
    });
    (port, handle)
}

/// A loopback port with no listener.
pub fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}
