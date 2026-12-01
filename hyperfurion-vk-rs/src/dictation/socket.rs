//! Speech websocket over TLS.
//!
//! Certificate checks use a static root set. This connection does not call
//! the platform trust API.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, Once};
use std::time::Duration;

use rustls::client::ClientConfig;
use rustls::pki_types::ServerName;
use rustls::{ClientConnection, RootCertStore, StreamOwned};

pub struct SpeechSocket {
    stream: StreamOwned<ClientConnection, TcpStream>,
    incoming: Vec<u8>,
}

pub enum SocketMessage {
    Text(Vec<u8>),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
}

#[cfg(test)]
fn static_root_count() -> usize {
    webpki_roots::TLS_SERVER_ROOTS.len()
}

fn client_config() -> Arc<ClientConfig> {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    Arc::new(
        ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

impl SpeechSocket {
    pub fn connect(url: &str, authorization: &str) -> Result<Self, String> {
        let (host, path) = split_wss(url)?;
        let addr = (host.as_str(), 443u16)
            .to_socket_addrs()
            .map_err(|_| "could not reach the speech service".to_string())?
            .next()
            .ok_or_else(|| "could not reach the speech service".to_string())?;
        let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(8))
            .map_err(|_| "could not reach the speech service".to_string())?;
        tcp.set_read_timeout(Some(Duration::from_millis(40))).ok();
        tcp.set_write_timeout(Some(Duration::from_secs(8))).ok();
        let name = ServerName::try_from(host.clone()).map_err(|_| "speech address is invalid".to_string())?;
        let conn = ClientConnection::new(client_config(), name)
            .map_err(|_| "could not start speech tls".to_string())?;
        let mut stream = StreamOwned::new(conn, tcp);
        let key = websocket_key();
        let request = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {host}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: {key}\r\n\
             Authorization: {authorization}\r\n\r\n"
        );
        write_all(&mut stream, request.as_bytes())?;
        let status = read_status(&mut stream)?;
        if !status.starts_with("HTTP/1.1 101") && !status.starts_with("HTTP/1.0 101") {
            return Err("speech connection was refused".to_string());
        }
        Ok(Self { stream, incoming: Vec::new() })
    }

    pub fn send(&mut self, payload: &[u8], text: bool) -> Result<(), String> {
        let frame = encode_client_frame(if text { 0x1 } else { 0x2 }, payload, &mask_key());
        write_all(&mut self.stream, &frame)
    }

    pub fn recv(&mut self) -> Result<Option<SocketMessage>, String> {
        loop {
            if let Some(message) = take_frame(&mut self.incoming)? {
                if let SocketMessage::Ping(payload) = message {
                    let frame = encode_client_frame(0xA, &payload, &mask_key());
                    write_all(&mut self.stream, &frame)?;
                    continue;
                }
                return Ok(Some(message));
            }
            let mut buf = [0u8; 4096];
            match self.stream.read(&mut buf) {
                Ok(0) => return Err("speech connection closed".to_string()),
                Ok(n) => self.incoming.extend_from_slice(&buf[..n]),
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock || err.kind() == std::io::ErrorKind::TimedOut => {
                    return Ok(None);
                }
                Err(err) => return Err(format!("speech read failed: {err}")),
            }
        }
    }
}

fn write_all(stream: &mut StreamOwned<ClientConnection, TcpStream>, bytes: &[u8]) -> Result<(), String> {
    stream.write_all(bytes).map_err(|_| "speech write failed".to_string())?;
    stream.flush().map_err(|_| "speech write failed".to_string())
}

fn read_status(stream: &mut StreamOwned<ClientConnection, TcpStream>) -> Result<String, String> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    while std::time::Instant::now() < deadline {
        match stream.read(&mut byte) {
            Ok(0) => return Err("speech connection closed".to_string()),
            Ok(_) => {
                buf.push(byte[0]);
                if buf.windows(4).any(|window| window == b"\r\n\r\n") {
                    let text = String::from_utf8_lossy(&buf);
                    return Ok(text.lines().next().unwrap_or("").to_string());
                }
                if buf.len() > 16_384 {
                    return Err("speech connection was refused".to_string());
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock || err.kind() == std::io::ErrorKind::TimedOut => {
                continue;
            }
            Err(_) => return Err("speech connection was refused".to_string()),
        }
    }
    Err("timed out connecting to speech".to_string())
}

fn split_wss(url: &str) -> Result<(String, String), String> {
    let rest = url.strip_prefix("wss://").ok_or_else(|| "speech address is invalid".to_string())?;
    let (host, path) = rest.split_once('/').ok_or_else(|| "speech address is invalid".to_string())?;
    if host.is_empty() || host.contains('@') {
        return Err("speech address is invalid".to_string());
    }
    Ok((host.to_string(), format!("/{path}")))
}

fn mask_key() -> [u8; 4] {
    let bytes = random_bytes(4);
    [bytes[0], bytes[1], bytes[2], bytes[3]]
}

pub(crate) fn encode_client_frame(opcode: u8, payload: &[u8], mask: &[u8; 4]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() + 14);
    frame.push(0x80 | (opcode & 0x0f));
    let len = payload.len();
    if len < 126 {
        frame.push(0x80 | len as u8);
    } else if len <= u16::MAX as usize {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    frame.extend_from_slice(mask);
    for (index, byte) in payload.iter().enumerate() {
        frame.push(byte ^ mask[index % 4]);
    }
    frame
}

fn take_frame(buf: &mut Vec<u8>) -> Result<Option<SocketMessage>, String> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let opcode = buf[0] & 0x0f;
    let masked = buf[1] & 0x80 != 0;
    let mut len = (buf[1] & 0x7f) as usize;
    let mut header = 2;
    if len == 126 {
        if buf.len() < 4 {
            return Ok(None);
        }
        len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        header = 4;
    } else if len == 127 {
        if buf.len() < 10 {
            return Ok(None);
        }
        let wide = u64::from_be_bytes(buf[2..10].try_into().unwrap());
        if wide > 1_048_576 {
            return Err("speech message too large".to_string());
        }
        len = wide as usize;
        header = 10;
    }
    let mask_len = if masked { 4 } else { 0 };
    if buf.len() < header + mask_len + len {
        return Ok(None);
    }
    let mask = if masked {
        let mut mask = [0u8; 4];
        mask.copy_from_slice(&buf[header..header + 4]);
        header += 4;
        Some(mask)
    } else {
        None
    };
    let mut payload = buf[header..header + len].to_vec();
    if let Some(mask) = mask {
        for (index, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[index % 4];
        }
    }
    buf.drain(..header + len);
    match opcode {
        0x1 => Ok(Some(SocketMessage::Text(payload))),
        0x2 => Ok(Some(SocketMessage::Binary(payload))),
        0x8 => Err("speech connection closed".to_string()),
        0x9 => Ok(Some(SocketMessage::Ping(payload))),
        0xA => Ok(None),
        _ => Ok(None),
    }
}

fn websocket_key() -> String {
    base64(&random_bytes(16))
}

fn random_bytes(n: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; n];
    let _ = rustls::crypto::ring::default_provider().secure_random.fill(&mut bytes);
    bytes
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    let mut index = 0;
    while index + 3 <= bytes.len() {
        let n = ((bytes[index] as u32) << 16) | ((bytes[index + 1] as u32) << 8) | bytes[index + 2] as u32;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push(TABLE[(n & 63) as usize] as char);
        index += 3;
    }
    if index < bytes.len() {
        let mut n = (bytes[index] as u32) << 16;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        if index + 1 < bytes.len() {
            n |= (bytes[index + 1] as u32) << 8;
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
            out.push('=');
        } else {
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
            out.push('=');
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_roots_are_present_and_frames_round_trip() {
        assert!(static_root_count() > 100);
        let payload = b"{\"type\":\"transcript.created\"}";
        let frame = encode_client_frame(0x1, payload, &[1, 2, 3, 4]);
        let mut server = frame;
        let message = take_frame(&mut server).expect("frame").expect("text");
        match message {
            SocketMessage::Text(text) => assert_eq!(text, payload),
            SocketMessage::Binary(_) | SocketMessage::Ping(_) => panic!("text frame"),
        }
        assert!(server.is_empty());
    }

    #[test]
    #[ignore]
    fn a_live_handshake_rejects_a_probe_key_after_static_verification() {
        let err = match SpeechSocket::connect("wss://api.x.ai/v1/stt", "Bearer probe") {
            Ok(_) => panic!("a probe key must not open a speech session"),
            Err(err) => err,
        };
        assert_eq!(err, "speech connection was refused");
        assert!(!err.contains("Bearer"));
    }

    #[test]
    fn a_speech_address_cannot_hide_credentials() {
        assert!(split_wss("wss://api.x.ai/v1/stt?model=grok").is_ok());
        assert!(split_wss("wss://user:secret@api.x.ai/v1/stt").is_err());
        assert!(split_wss("https://api.x.ai/v1/stt").is_err());
    }
}
