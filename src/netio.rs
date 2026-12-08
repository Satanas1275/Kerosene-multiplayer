//! Sockets and TLS: a URL, a stream that may be TLS, and a plain HTTP GET.
//!
//! The TLS is the platform's own (`native-tls`: SChannel on Windows, which is
//! what Wine implements, OpenSSL on Linux), so the mod carries no TLS code and
//! trusts the machine's root certificates.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc;
use std::time::Duration;

/// A parsed `ws://`, `wss://`, `http://` or `https://` URL.
#[derive(Debug, Clone, PartialEq)]
pub struct Url {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl Url {
    pub fn parse(text: &str) -> Result<Url, String> {
        let (scheme, rest) = text
            .split_once("://")
            .ok_or_else(|| format!("not a URL: {text}"))?;
        let scheme = scheme.to_ascii_lowercase();
        let default_port = match scheme.as_str() {
            "ws" | "http" => 80,
            "wss" | "https" => 443,
            other => return Err(format!("unsupported scheme {other}")),
        };
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        if authority.is_empty() {
            return Err(format!("no host in {text}"));
        }
        let (host, port) = match authority.rsplit_once(':') {
            Some((h, p)) if !h.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => {
                (h.to_string(), p.parse().map_err(|_| format!("bad port in {text}"))?)
            }
            _ => (authority.to_string(), default_port),
        };
        Ok(Url { scheme, host, port, path: path.to_string() })
    }

    pub fn secure(&self) -> bool {
        self.scheme == "wss" || self.scheme == "https"
    }

    /// The `Host:` header value: the port only when it is not the default.
    pub fn authority(&self) -> String {
        let default = if self.secure() { 443 } else { 80 };
        if self.port == default { self.host.clone() } else { format!("{}:{}", self.host, self.port) }
    }
}

/// A TCP stream, optionally wrapped in TLS.
pub enum Stream {
    Plain(TcpStream),
    Tls(native_tls::TlsStream<TcpStream>),
}

impl Stream {
    pub fn set_read_timeout(&self, timeout: Duration) -> io::Result<()> {
        match self {
            Stream::Plain(s) => s.set_read_timeout(Some(timeout)),
            Stream::Tls(s) => s.get_ref().set_read_timeout(Some(timeout)),
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            Stream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            Stream::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

/// How long one address gets. A node that is up answers in tens of
/// milliseconds, so this is only a ceiling for the ones that never answer.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// Dials the first address of `addr` that answers: IPv4 first, and the
/// addresses of one family raced against each other.
///
/// The order is deliberate. Wine's stack has no IPv6, so an IPv6 address only
/// ever answers EADDRNOTAVAIL (os error 10049) and must not delay a working
/// IPv4 one; racing keeps one blackholed address from costing the whole
/// timeout before the next is tried.
fn dial(addr: &str) -> Result<TcpStream, String> {
    let addrs: Vec<SocketAddr> =
        addr.to_socket_addrs().map_err(|e| format!("{addr}: {e}"))?.collect();
    if addrs.is_empty() {
        return Err(format!("{addr}: no address"));
    }
    let mut last = String::from("no address answered");
    for ipv4 in [true, false] {
        let group: Vec<SocketAddr> =
            addrs.iter().copied().filter(|a| a.is_ipv4() == ipv4).collect();
        if group.is_empty() {
            continue;
        }
        let (answers, heard) = mpsc::channel();
        for sock in group {
            let answers = answers.clone();
            std::thread::spawn(move || {
                let _ = answers.send((sock, TcpStream::connect_timeout(&sock, CONNECT_TIMEOUT)));
            });
        }
        drop(answers);
        // The first success ends the round; the sockets still dialling are
        // dropped with their threads, and every failure is kept for the error.
        for (sock, answer) in heard {
            match answer {
                Ok(stream) => return Ok(stream),
                Err(e) => last = format!("{sock}: {e}"),
            }
        }
    }
    Err(format!("{addr}: {last}"))
}

/// Connects to `url`, TLS when the scheme says so. The stream is left blocking
/// with no read timeout; callers set the one they want.
pub fn connect(url: &Url) -> Result<Stream, String> {
    let tcp = dial(&format!("{}:{}", url.host, url.port))?;
    let _ = tcp.set_nodelay(true);
    if !url.secure() {
        return Ok(Stream::Plain(tcp));
    }
    let tls = native_tls::TlsConnector::builder()
        .build()
        .map_err(|e| format!("TLS: {e}"))?;
    let stream = tls.connect(&url.host, tcp).map_err(|e| format!("TLS to {}: {e}", url.host))?;
    Ok(Stream::Tls(stream))
}

/// `GET url`, read to the end, body only. Handles `Content-Length` and chunked
/// bodies; `Connection: close` keeps it to one round trip.
pub fn http_get(url: &Url) -> Result<String, String> {
    const MAX: usize = 4 << 20;
    let mut stream = connect(url)?;
    stream.set_read_timeout(Duration::from_secs(20)).map_err(|e| e.to_string())?;
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: kerosene-multi\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
        url.path,
        url.authority()
    );
    stream.write_all(request.as_bytes()).map_err(|e| format!("GET {url:?}: {e}"))?;
    stream.flush().map_err(|e| e.to_string())?;

    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                if raw.len() > MAX {
                    return Err("the response is too large".into());
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("reading the response: {e}")),
        }
    }

    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("no HTTP headers in the response")?;
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let body = &raw[split + 4..];
    let mut lines = head.lines();
    let status = lines.next().unwrap_or_default();
    if !status.contains(" 200") {
        return Err(format!("HTTP said {status}"));
    }
    let mut chunked = false;
    let mut length: Option<usize> = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "transfer-encoding" if value.eq_ignore_ascii_case("chunked") => chunked = true,
            "content-length" => length = value.parse().ok(),
            _ => {}
        }
    }
    let body = if chunked {
        unchunk(body)?
    } else if let Some(n) = length {
        body[..n.min(body.len())].to_vec()
    } else {
        body.to_vec()
    };
    String::from_utf8(body).map_err(|e| format!("the response is not UTF-8: {e}"))
}

fn unchunk(mut body: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let line_end = body
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or("truncated chunked body")?;
        let size_text = std::str::from_utf8(&body[..line_end]).map_err(|_| "bad chunk size")?;
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16).map_err(|_| "bad chunk size")?;
        body = &body[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if body.len() < size {
            return Err("truncated chunk".into());
        }
        out.extend_from_slice(&body[..size]);
        body = &body[size..];
        if body.starts_with(b"\r\n") {
            body = &body[2..];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_carry_their_default_port() {
        let u = Url::parse("wss://node-eu-fr-1.rocknite-studio.com/ws").unwrap();
        assert_eq!((u.host.as_str(), u.port, u.path.as_str()), ("node-eu-fr-1.rocknite-studio.com", 443, "/ws"));
        assert!(u.secure());
        assert_eq!(u.authority(), "node-eu-fr-1.rocknite-studio.com");
    }

    #[test]
    fn a_named_port_and_path_survive() {
        let u = Url::parse("ws://127.0.0.1:5001/ws").unwrap();
        assert_eq!((u.host.as_str(), u.port, u.path.as_str()), ("127.0.0.1", 5001, "/ws"));
        assert!(!u.secure());
        assert_eq!(u.authority(), "127.0.0.1:5001");
    }

    #[test]
    fn a_url_without_a_path_asks_for_the_root() {
        assert_eq!(Url::parse("https://example.test").unwrap().path, "/");
    }

    #[test]
    fn an_ipv4_listener_is_reached_though_ipv6_is_tried_first_by_the_system() {
        // `localhost` resolves to ::1 as well; only the 127.0.0.1 address is
        // listening, so this goes through the family fallback.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(connect(&Url::parse(&format!("http://localhost:{port}/")).unwrap()).is_ok());
    }

    #[test]
    fn chunks_are_put_back_together() {
        let body = b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
        assert_eq!(unchunk(body).unwrap(), b"Wikipedia");
    }
}
