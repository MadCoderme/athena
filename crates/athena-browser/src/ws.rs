use base64::Engine;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use url::Url;
use uuid::Uuid;

use crate::BrowserError;

/// Minimal pure-Rust RFC 6455 WebSocket reader half for local CDP `ws://` endpoints.
pub struct CdpWsReader {
    stream: OwnedReadHalf,
    leftover: Vec<u8>,
}

/// Minimal pure-Rust RFC 6455 WebSocket writer half for local CDP `ws://` endpoints.
pub struct CdpWsWriter {
    stream: OwnedWriteHalf,
}

impl CdpWsWriter {
    pub async fn send_text(&mut self, text: &str) -> Result<(), BrowserError> {
        self.send_frame(0x1, text.as_bytes()).await
    }

    pub async fn send_pong(&mut self, payload: &[u8]) -> Result<(), BrowserError> {
        self.send_frame(0xA, payload).await
    }

    async fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), BrowserError> {
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | (opcode & 0x0f)); // FIN=1

        let len = payload.len();
        if len < 126 {
            frame.push(0x80 | len as u8); // MASK=1
        } else if len <= u16::MAX as usize {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }

        let mask = *Uuid::new_v4().as_bytes();
        let mask_key = [mask[0], mask[1], mask[2], mask[3]];
        frame.extend_from_slice(&mask_key);
        for (i, b) in payload.iter().enumerate() {
            frame.push(b ^ mask_key[i & 3]);
        }

        self.stream
            .write_all(&frame)
            .await
            .map_err(|e| BrowserError::Cdp(format!("CDP frame write failed: {e}")))?;
        self.stream
            .flush()
            .await
            .map_err(|e| BrowserError::Cdp(format!("CDP frame flush failed: {e}")))
    }
}

pub enum WsIncoming {
    Text(String),
    Ping(Vec<u8>),
    Closed,
}

impl CdpWsReader {
    pub async fn recv(&mut self) -> Result<WsIncoming, BrowserError> {
        let mut message_buf = Vec::new();
        let mut in_fragment = false;

        loop {
            let mut h = [0u8; 2];
            if !self.read_exact_buffered(&mut h).await? {
                return Ok(WsIncoming::Closed);
            }
            let fin = (h[0] & 0x80) != 0;
            let opcode = h[0] & 0x0f;
            let masked = (h[1] & 0x80) != 0;
            let mut payload_len = (h[1] & 0x7f) as usize;

            if payload_len == 126 {
                let mut ext = [0u8; 2];
                if !self.read_exact_buffered(&mut ext).await? {
                    return Ok(WsIncoming::Closed);
                }
                payload_len = u16::from_be_bytes(ext) as usize;
            } else if payload_len == 127 {
                let mut ext = [0u8; 8];
                if !self.read_exact_buffered(&mut ext).await? {
                    return Ok(WsIncoming::Closed);
                }
                let raw_u64 = u64::from_be_bytes(ext);
                payload_len = usize::try_from(raw_u64)
                    .map_err(|_| BrowserError::Cdp("WebSocket frame too large".into()))?;
            }

            let mask_key = if masked {
                let mut mk = [0u8; 4];
                if !self.read_exact_buffered(&mut mk).await? {
                    return Ok(WsIncoming::Closed);
                }
                Some(mk)
            } else {
                None
            };

            let mut payload = vec![0u8; payload_len];
            if payload_len > 0 && !self.read_exact_buffered(&mut payload).await? {
                return Ok(WsIncoming::Closed);
            }
            if let Some(mk) = mask_key {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= mk[i & 3];
                }
            }

            match opcode {
                0x8 => return Ok(WsIncoming::Closed),
                0x9 => return Ok(WsIncoming::Ping(payload)),
                0xA => {}
                0x1 => {
                    message_buf = payload;
                    if fin {
                        return Ok(WsIncoming::Text(
                            String::from_utf8_lossy(&message_buf).into_owned(),
                        ));
                    }
                    in_fragment = true;
                }
                0x0 if in_fragment => {
                    message_buf.extend_from_slice(&payload);
                    if fin {
                        return Ok(WsIncoming::Text(
                            String::from_utf8_lossy(&message_buf).into_owned(),
                        ));
                    }
                }
                _ => {}
            }
        }
    }

    async fn read_exact_buffered(&mut self, out: &mut [u8]) -> Result<bool, BrowserError> {
        let mut filled = 0usize;
        if !self.leftover.is_empty() {
            let take = out.len().min(self.leftover.len());
            out[..take].copy_from_slice(&self.leftover[..take]);
            self.leftover.drain(..take);
            filled = take;
        }
        while filled < out.len() {
            let n = self
                .stream
                .read(&mut out[filled..])
                .await
                .map_err(|e| BrowserError::Cdp(format!("CDP read failed: {e}")))?;
            if n == 0 {
                return Ok(false);
            }
            filled += n;
        }
        Ok(true)
    }
}

/// Connects to a local CDP `ws://` endpoint and splits into independent reader/writer halves.
pub async fn connect_cdp_ws(ws_url: &str) -> Result<(CdpWsReader, CdpWsWriter), BrowserError> {
    let parsed =
        Url::parse(ws_url).map_err(|e| BrowserError::Cdp(format!("invalid ws URL: {e}")))?;
    if parsed.scheme() != "ws" {
        return Err(BrowserError::Cdp(format!(
            "unsupported WebSocket scheme `{}` (expected ws://)",
            parsed.scheme()
        )));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| BrowserError::Cdp("ws URL missing host".into()))?;
    let port = parsed.port().unwrap_or(80);
    let addr = format!("{host}:{port}");
    let mut stream = TcpStream::connect(&addr)
        .await
        .map_err(|e| BrowserError::Cdp(format!("failed to connect CDP at {addr}: {e}")))?;

    let path = match parsed.query() {
        Some(q) => format!("{}?{q}", parsed.path()),
        None => parsed.path().to_string(),
    };
    let key = base64::engine::general_purpose::STANDARD.encode(Uuid::new_v4().as_bytes());
    let req = format!(
        "GET {path} HTTP/1.1\r\n\
Host: {addr}\r\n\
Upgrade: websocket\r\n\
Connection: Upgrade\r\n\
Sec-WebSocket-Key: {key}\r\n\
Sec-WebSocket-Version: 13\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| BrowserError::Cdp(format!("CDP handshake write failed: {e}")))?;
    stream
        .flush()
        .await
        .map_err(|e| BrowserError::Cdp(format!("CDP handshake flush failed: {e}")))?;

    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    let header_end = loop {
        if let Some(pos) = find_double_crlf(&buf) {
            break pos;
        }
        if buf.len() > 16_384 {
            return Err(BrowserError::Cdp("CDP handshake response too large".into()));
        }
        let n = stream
            .read(&mut tmp)
            .await
            .map_err(|e| BrowserError::Cdp(format!("CDP handshake read failed: {e}")))?;
        if n == 0 {
            return Err(BrowserError::Cdp("CDP closed during handshake".into()));
        }
        buf.extend_from_slice(&tmp[..n]);
    };

    let header_text = String::from_utf8_lossy(&buf[..header_end]);
    let status_line = header_text.lines().next().unwrap_or("");
    if !status_line.contains("101") {
        return Err(BrowserError::Cdp(format!(
            "CDP WebSocket upgrade rejected: {status_line}"
        )));
    }
    let leftover = buf[header_end + 4..].to_vec();
    let (read_half, write_half) = stream.into_split();
    Ok((
        CdpWsReader {
            stream: read_half,
            leftover,
        },
        CdpWsWriter { stream: write_half },
    ))
}

fn find_double_crlf(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|w| w == b"\r\n\r\n")
}
