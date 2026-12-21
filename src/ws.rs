//! A small WebSocket client (RFC 6455) over [`crate::netio::Stream`].
//!
//! It is hand-rolled for one reason: the mod polls. `next()` reads whatever has
//! arrived and returns the first complete text message, so a partial frame or a
//! quiet node never blocks the loop, and no frame is ever lost to a timeout.

use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use sha1::{Digest, Sha1};

use crate::netio::{self, Stream, Url};

const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
/// Header bytes we accept before giving up on a handshake.
const MAX_HANDSHAKE: usize = 16 << 10;
/// A relay payload is at most 64 KiB; anything much larger is not for us.
const MAX_FRAME: usize = 1 << 20;
/// How long one read may block.  `next` polls at this granularity, so this is
/// also the longest the relay loop can be held back by a quiet socket -- and a
/// loop held back sends fewer packets than its settings ask for.
const POLL: Duration = Duration::from_millis(5);

pub enum Event {
    Binary(Vec<u8>),
    Text(String),
    Closed,
}

pub struct Ws {
    stream: Stream,
    /// Bytes read but not yet parsed as a frame.
    buf: Vec<u8>,
    /// A message split over several frames.
    fragments: Vec<u8>,
    fragment_opcode: u8,
    closed: bool,
}

impl Ws {
    /// Opens the socket and performs the HTTP upgrade.
    pub fn connect(url: &Url) -> Result<Ws, String> {
        let mut stream = netio::connect(url)?;
        stream.set_read_timeout(Duration::from_millis(200)).map_err(|e| e.to_string())?;

        let key = key();
        let request = format!(
            "GET {} HTTP/1.1\r\n\
             Host: {}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {key}\r\n\
             Sec-WebSocket-Version: 13\r\n\
             \r\n",
            url.path,
            url.authority()
        );
        stream
            .write_all(request.as_bytes())
            .and_then(|()| stream.flush())
            .map_err(|e| format!("the WebSocket handshake: {e}"))?;

        let mut buf = Vec::new();
        let mut chunk = [0u8; 2048];
        loop {
            let end = buf.windows(4).position(|w| w == b"\r\n\r\n");
            if let Some(end) = end {
                let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                let rest = buf.split_off(end + 4);
                check_handshake(&head, &key)?;
                // Poll from here on: the handshake needed a patient read, a
                // running relay does not.
                stream.set_read_timeout(POLL).map_err(|e| e.to_string())?;
                return Ok(Ws { stream, buf: rest, fragments: Vec::new(), fragment_opcode: 0, closed: false });
            }
            match stream.read(&mut chunk) {
                Ok(0) => return Err("the node closed during the handshake".into()),
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.len() > MAX_HANDSHAKE {
                        return Err("the handshake response is too large".into());
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if is_timeout(&e) => continue,
                Err(e) => return Err(format!("the WebSocket handshake: {e}")),
            }
        }
    }

    pub fn send_text(&mut self, text: &str) -> Result<(), String> {
        if self.closed {
            return Err("the connection is closed".into());
        }
        write_frame(&mut self.stream, 0x1, text.as_bytes())
    }

    pub fn send_binary(&mut self, data: &[u8]) -> Result<(), String> {
        if self.closed {return Err("the node closed the connection".into());}
        write_frame(&mut self.stream, 0x2, data)
    }

    /// The next text or binary message, if one arrives within `wait`.
    pub fn next(&mut self, wait: Duration) -> Result<Option<Event>, String> {
        let deadline = Instant::now() + wait;
        loop {
            if let Some(event) = self.parse()? {
                return Ok(Some(event));
            }
            if self.closed {
                return Ok(Some(Event::Closed));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            let mut chunk = [0u8; 8192];
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    self.closed = true;
                    return Ok(Some(Event::Closed));
                }
                Ok(n) => {
                    self.buf.extend_from_slice(&chunk[..n]);
                    if self.buf.len() > MAX_FRAME << 2 {
                        return Err("the node sent more than we can buffer".into());
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if is_timeout(&e) => return Ok(None),
                Err(e) => return Err(format!("reading from the node: {e}")),
            }
        }
    }

    /// One complete frame from the buffer, if there is one. Handles the control
    /// frames here (answering pings), and assembles fragmented text.
    fn parse(&mut self) -> Result<Option<Event>, String> {
        loop {
            let Some((fin, opcode, payload)) = take_frame(&mut self.buf)? else { return Ok(None) };
            match opcode {
                0x9 => {
                    // Ping: answer with the same bytes.
                    write_frame(&mut self.stream, 0xA, &payload).map_err(|e| format!("pong: {e}"))?;
                }
                0xA => {}
                0x8 => {
                    self.closed = true;
                    let _ = write_frame(&mut self.stream, 0x8, &[]);
                    return Ok(Some(Event::Closed));
                }
                0x0..=0x2 => {
                    if opcode == 0 {
                        if self.fragment_opcode == 0 || self.fragments.len() + payload.len() > MAX_FRAME {
                            return Err("invalid or oversized fragmented message".into());
                        }
                        self.fragments.extend_from_slice(&payload);
                    } else {
                        if self.fragment_opcode != 0 {return Err("interleaved messages".into());}
                        self.fragments = payload;
                        self.fragment_opcode = opcode;
                    }
                    if fin {
                        let bytes = std::mem::take(&mut self.fragments);
                        let kind = std::mem::take(&mut self.fragment_opcode);
                        return Ok(Some(if kind == 2 { Event::Binary(bytes) } else {
                            Event::Text(String::from_utf8_lossy(&bytes).into_owned())
                        }));
                    }
                }
                _ => return Err(format!("unknown WebSocket opcode {opcode}")),
            }
        }
    }
}

fn is_timeout(e: &io::Error) -> bool {
    // Windows' own name for "nothing yet" on a socket with a pending read
    // (ERROR_IO_PENDING, 997) comes through as no kind at all: seen under larp,
    // where it dropped the lobby and dialled it again.
    matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) || e.raw_os_error() == Some(997)
}

fn check_handshake(head: &str, key: &str) -> Result<(), String> {
    let mut lines = head.lines();
    let status = lines.next().unwrap_or_default();
    if !status.contains(" 101") {
        return Err(format!("the node refused the WebSocket: {status}"));
    }
    let mut accept = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        if name.trim().eq_ignore_ascii_case("sec-websocket-accept") {
            accept = Some(value.trim().to_string());
        }
    }
    let expected = {
        let mut hasher = Sha1::new();
        hasher.update(key.as_bytes());
        hasher.update(GUID.as_bytes());
        BASE64.encode(hasher.finalize())
    };
    match accept {
        Some(got) if got == expected => Ok(()),
        Some(got) => Err(format!("the node's WebSocket accept {got} does not match")),
        None => Err("the node sent no Sec-WebSocket-Accept".into()),
    }
}

/// A fresh 16-byte key, base64 (the handshake's nonce).
fn key() -> String {
    let mut bytes = [0u8; 16];
    let mut x = seed();
    for b in &mut bytes {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *b = x as u8;
    }
    BASE64.encode(bytes)
}

/// Mask keys need to be unpredictable, not secret.
fn seed() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0x2545_f491_4f6c_dd1d);
    let n = COUNTER.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    n ^ now ^ (&n as *const u64 as u64)
}

/// A whole masked client frame: FIN set, one opcode, the mask, the payload.
fn frame_bytes(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(14 + payload.len());
    out.push(0x80 | opcode);
    let len = payload.len();
    if len < 126 {
        out.push(0x80 | len as u8);
    } else if len <= u16::MAX as usize {
        out.push(0x80 | 126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    // Exactly four mask bytes: eight would become part of the payload.
    let mask = seed().to_le_bytes();
    out.extend_from_slice(&mask[..4]);
    for (i, byte) in payload.iter().enumerate() {
        out.push(byte ^ mask[i & 3]);
    }
    out
}

fn write_frame(stream: &mut Stream, opcode: u8, payload: &[u8]) -> Result<(), String> {
    let frame = frame_bytes(opcode, payload);
    stream.write_all(&frame).and_then(|()| stream.flush()).map_err(|e| format!("sending to the node: {e}"))
}

/// Pops one complete frame off `buf`.
fn take_frame(buf: &mut Vec<u8>) -> Result<Option<(bool, u8, Vec<u8>)>, String> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let fin = buf[0] & 0x80 != 0;
    let opcode = buf[0] & 0x0F;
    let masked = buf[1] & 0x80 != 0;
    let mut len = (buf[1] & 0x7F) as usize;
    let mut at = 2;
    if len == 126 {
        if buf.len() < at + 2 {
            return Ok(None);
        }
        len = u16::from_be_bytes([buf[at], buf[at + 1]]) as usize;
        at += 2;
    } else if len == 127 {
        if buf.len() < at + 8 {
            return Ok(None);
        }
        len = u64::from_be_bytes(buf[at..at + 8].try_into().unwrap()) as usize;
        at += 8;
    }
    if len > MAX_FRAME {
        return Err(if opcode == 0x8 { "the node closed the connection".into() } else { "a frame is too large".to_string() });
    }
    let mask = if masked {
        if buf.len() < at + 4 {
            return Ok(None);
        }
        let m = [buf[at], buf[at + 1], buf[at + 2], buf[at + 3]];
        at += 4;
        Some(m)
    } else {
        None
    };
    if buf.len() < at + len {
        return Ok(None);
    }
    let mut payload = buf[at..at + len].to_vec();
    if let Some(mask) = mask {
        for (i, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[i & 3];
        }
    }
    buf.drain(..at + len);
    Ok(Some((fin, opcode, payload)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_frame_is_read_and_unmasked() {
        let mut buf = vec![0x81, 0x85, 1, 2, 3, 4];
        buf.extend(b"hello".iter().enumerate().map(|(i, b)| b ^ [1u8, 2, 3, 4][i & 3]));
        let (fin, op, payload) = take_frame(&mut buf).unwrap().unwrap();
        assert!(fin);
        assert_eq!(op, 1);
        assert_eq!(payload, b"hello");
        assert!(buf.is_empty());
    }

    #[test]
    fn a_partial_frame_is_not_consumed() {
        let mut buf = vec![0x81, 0x05, b'h', b'e'];
        assert!(take_frame(&mut buf).unwrap().is_none());
        assert_eq!(buf.len(), 4);
    }

    #[test]
    fn a_written_frame_reads_back() {
        let text = r#"{"v":1,"op":"hello","payload":{"game_id":"gta-vi"}}"#;
        let bytes = frame_bytes(0x1, text.as_bytes());
        assert_eq!(bytes[0], 0x81);
        assert_eq!(bytes[1] as usize, 0x80 | text.len());
        let mut buf = bytes.clone();
        let (fin, op, payload) = take_frame(&mut buf).unwrap().unwrap();
        assert!(fin);
        assert_eq!(op, 1);
        assert_eq!(payload, text.as_bytes());
        assert!(buf.is_empty());
    }

    #[test]
    fn the_mask_is_four_bytes_even_on_a_long_payload() {
        let payload = vec![b'a'; 300];
        let bytes = frame_bytes(0x1, &payload);
        assert_eq!(bytes[2], 0x01);
        assert_eq!(bytes[3], 0x2c);
        assert_eq!(bytes.len(), 4 + 4 + 300);
    }

    #[test]
    fn a_16_bit_length_is_read() {
        let payload = vec![b'x'; 300];
        let mut buf = vec![0x81, 126, 0x01, 0x2c];
        buf.extend_from_slice(&payload);
        let (_, _, got) = take_frame(&mut buf).unwrap().unwrap();
        assert_eq!(got.len(), 300);
    }
}
