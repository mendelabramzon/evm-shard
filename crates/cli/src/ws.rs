// From cochain at 8a9ad63 (crates/rpc/src/ws.rs): evm-shard's own copy, so that it builds alone. Kept in step by hand.
// Not in cochain's yet (2026-12-23): one deadline for all of a connection's opening and for each wait (`web::Timed`); each of a
// server's addresses its share of the first until it takes the connection (`web::first_of`), and which of them is first.
//! A WebSocket client (RFC 6455): as much of one as a listener of a public feed needs -- `ws://` and `wss://`, text and
//! binary messages whole or in fragments, pings answered, a close answered and said. TLS is rustls, its roots Mozilla's
//! (web.rs's settings).
//!
//! Its one extension is permessage-deflate, where a feed asks for it. Not here: subprotocols, proxies, IPv6 literals.
//! A message is bounded (64 MiB unless set), and a frame begun stays in the buffer when a wait ends: nothing is lost
//! to a timeout.

use crate::web::{self, Timed};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

trait Conn: Read + Write + Send {
    /// When its reads and writes are to end.
    fn until(&mut self, t: Instant);
}
impl Conn for Timed {
    fn until(&mut self, t: Instant) {
        Timed::until(self, t)
    }
}
impl Conn for rustls::StreamOwned<rustls::ClientConnection, Timed> {
    fn until(&mut self, t: Instant) {
        self.sock.until(t)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Msg {
    Text(Vec<u8>),
    Binary(Vec<u8>),
}

/// permessage-deflate (RFC 7692) as the handshake agreed it: what the server compresses is inflated here, its window
/// kept from one message to the next unless it said `server_no_context_takeover` (or a message ended its stream).
/// Nothing is compressed on the way out: an endpoint may send any message uncompressed.
struct Inflate {
    state: Box<miniz_oxide::inflate::stream::InflateState>,
    reset_each: bool,
}

impl Inflate {
    fn new(reset_each: bool) -> Inflate {
        Inflate { state: miniz_oxide::inflate::stream::InflateState::new_boxed(miniz_oxide::DataFormat::Raw), reset_each }
    }

    /// A whole message's payload, inflated (the four bytes a sync flush ends with put back); at most `max` bytes.
    fn message(&mut self, mut data: Vec<u8>, max: usize) -> io::Result<Vec<u8>> {
        use miniz_oxide::{MZError, MZFlush, MZStatus};
        data.extend_from_slice(&[0, 0, 0xff, 0xff]);
        let (mut out, mut buf, mut pos, mut ended) = (Vec::with_capacity(data.len() * 4), vec![0u8; 64 << 10], 0, false);
        loop {
            let r = miniz_oxide::inflate::stream::inflate(&mut self.state, &data[pos..], &mut buf, MZFlush::Sync);
            pos += r.bytes_consumed;
            out.extend_from_slice(&buf[..r.bytes_written]);
            if out.len() > max {
                return Err(bad("a message larger than this client takes, once inflated"));
            }
            match r.status {
                Ok(MZStatus::StreamEnd) => {
                    ended = true;
                    break;
                }
                Ok(_) if pos >= data.len() && r.bytes_written < buf.len() => break,
                Ok(_) => {}
                Err(MZError::Buf) if pos >= data.len() => break,
                Err(MZError::Buf) if r.bytes_consumed > 0 || r.bytes_written > 0 => {}
                Err(_) => return Err(bad("a compressed message that does not inflate")),
            }
        }
        if ended || self.reset_each {
            self.state.reset(miniz_oxide::DataFormat::Raw);
        }
        Ok(out)
    }
}

/// A frame at the head of the buffer: fin, opcode, compressed (RSV1), where its payload starts, its length.
type FrameAt = (bool, u8, bool, usize, usize);

pub struct Ws {
    conn: Box<dyn Conn>,
    to: SocketAddr,
    /// How long a write may take.
    timeout: Duration,
    buf: Vec<u8>,
    /// Bytes of `buf` already taken.
    at: usize,
    /// A message being put together from fragments, and its kind (0: none), and whether it is compressed.
    msg: Vec<u8>,
    msg_op: u8,
    msg_z: bool,
    max: usize,
    rng: u64,
    /// permessage-deflate, when agreed.
    deflate: Option<Inflate>,
}

fn err(kind: ErrorKind, what: &str) -> io::Error {
    io::Error::new(kind, what.to_string())
}

fn bad(what: &str) -> io::Error {
    err(ErrorKind::InvalidData, what)
}

/// SHA-1 (FIPS 180-4): the handshake's proof that the server read our key. Nothing else here hashes with it.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let mut m = data.to_vec();
    m.push(0x80);
    while m.len() % 64 != 56 {
        m.push(0);
    }
    m.extend_from_slice(&(data.len() as u64).wrapping_mul(8).to_be_bytes());
    for chunk in m.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(chunk[4 * i..4 * i + 4].try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, x) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

/// What the server must answer to `key`.
pub fn accept_of(key: &str) -> String {
    let mut s = String::new();
    shard_base::b64::encode(&sha1(format!("{key}{GUID}").as_bytes()), &mut s);
    s
}

fn seed() -> u64 {
    let mut b = [0u8; 8];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
        b = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos() as u64).to_le_bytes();
    }
    u64::from_le_bytes(b) | 1
}

/// Bytes for the masks and the key (xorshift64*: a mask needs to be unforeseeable to a cache between us, not secret).
fn fill(s: &mut u64, out: &mut [u8]) {
    for b in out {
        *s ^= *s >> 12;
        *s ^= *s << 25;
        *s ^= *s >> 27;
        *b = (s.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 56) as u8;
    }
}

struct Url {
    tls: bool,
    host: String,
    port: u16,
    path: String,
}

fn parse_url(u: &str) -> Option<Url> {
    let (tls, rest) = match (u.strip_prefix("wss://"), u.strip_prefix("ws://")) {
        (Some(r), _) => (true, r),
        (None, Some(r)) => (false, r),
        _ => return None,
    };
    let (authority, path) = match rest.find(['/', '?']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let path = if path.starts_with('?') { format!("/{path}") } else { path.to_string() };
    if authority.is_empty() || authority.contains('@') || authority.contains('[') {
        return None;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().ok()?),
        None => (authority, if tls { 443 } else { 80 }),
    };
    (!host.is_empty() && path.bytes().all(|c| c > b' ' && c < 0x7f)).then(|| Url { tls, host: host.to_string(), port, path })
}

impl Ws {
    /// Opens `url` (`ws://` or `wss://`), sending `headers` with the handshake; `timeout` bounds all of that together, and
    /// every write after it.
    #[cfg(test)]
    pub fn connect(url: &str, headers: &[(&str, &str)], timeout: Duration) -> io::Result<Ws> {
        Self::open(url, headers, timeout, false, &mut None)
    }

    /// As `connect`, offering permessage-deflate: a server that requires it (Robinhood Chain's feed answers 400,
    /// "Compression is required") or takes it sends its messages compressed, and they are inflated here. `not`: the one of the
    /// server's addresses that brought nothing the last time, tried as the last; and afterwards the last that failed.
    pub fn connect_deflate(url: &str, headers: &[(&str, &str)], timeout: Duration, not: &mut Option<SocketAddr>) -> io::Result<Ws> {
        Self::open(url, headers, timeout, true, not)
    }

    /// Which of the server's addresses this is with.
    pub fn to(&self) -> SocketAddr {
        self.to
    }

    fn open(url: &str, headers: &[(&str, &str)], timeout: Duration, offer_deflate: bool, not: &mut Option<SocketAddr>) -> io::Result<Ws> {
        let u = parse_url(url).ok_or_else(|| err(ErrorKind::InvalidInput, "not a ws:// or wss:// URL"))?;
        let until = Instant::now() + timeout;
        let mut rng = seed();
        let mut kb = [0u8; 16];
        fill(&mut rng, &mut kb);
        let mut key = String::new();
        shard_base::b64::encode(&kb, &mut key);
        let host = if u.port == if u.tls { 443 } else { 80 } { u.host.clone() } else { format!("{}:{}", u.host, u.port) };
        let mut req = format!(
            "GET {} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nUser-Agent: evm-shard\r\n",
            u.path
        );
        for (k, v) in headers {
            if k.contains(['\r', '\n', ':']) || v.contains(['\r', '\n']) {
                return Err(err(ErrorKind::InvalidInput, "a header with a line break"));
            }
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        if offer_deflate {
            req.push_str("Sec-WebSocket-Extensions: permessage-deflate\r\n");
        }
        req.push_str("\r\n");
        let all = web::behind(web::resolve(&u.host, u.port, until).map_err(|e| err(ErrorKind::NotFound, &e))?, *not);
        // (one that takes the connection has all the time there is for its answer: a feed is slow just when many come back to it.
        // One that ends it instead is passed over at once)
        let ((conn, buf, end), to) = web::first_of(&all, until, |to, by| {
            let tcp = TcpStream::connect_timeout(to, by.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)));
            tcp.and_then(|tcp| Self::ask(&u, tcp, until, &req)).map_err(|e| e.to_string()).inspect_err(|_| *not = Some(*to))
        })
        .map_err(|e| err(ErrorKind::NotConnected, &e))?;
        let deflate = Self::taken(&buf[..end], &key, offer_deflate).inspect_err(|_| *not = Some(to))?;
        Ok(Ws { conn, to, timeout, buf: buf[end..].to_vec(), at: 0, msg: Vec::new(), msg_op: 0, msg_z: false, max: 64 << 20, rng, deflate })
    }

    /// Whether the server took us, by its answer's head; and how it will send its messages.
    fn taken(head: &[u8], key: &str, offer_deflate: bool) -> io::Result<Option<Inflate>> {
        let head = String::from_utf8_lossy(head).into_owned();
        let mut lines = head.split("\r\n");
        let status = lines.next().unwrap_or("");
        if !(status.starts_with("HTTP/1.1 101") || status.starts_with("HTTP/1.0 101")) {
            return Err(err(ErrorKind::ConnectionRefused, &format!("the server answered \"{}\"", status.chars().take(60).collect::<String>())));
        }
        let fields: Vec<(String, String)> = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string())).collect();
        let field = |name: &str| fields.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
        if field("sec-websocket-accept") != Some(accept_of(key).as_str()) {
            return Err(bad("the server's Sec-WebSocket-Accept is not the one for our key"));
        }
        // the extension, if the server took it (an extension never offered is refused)
        Ok(match field("sec-websocket-extensions").map(str::to_ascii_lowercase) {
            Some(x) if x.split([',', ';']).next().is_some_and(|e| e.trim() == "permessage-deflate") => {
                if !offer_deflate {
                    return Err(bad("an extension the client did not offer"));
                }
                Some(Inflate::new(x.contains("server_no_context_takeover")))
            }
            Some(x) if !x.trim().is_empty() => return Err(bad("an extension the client did not offer")),
            _ => None,
        })
    }

    /// `req` put to a server over a connection to one of its addresses: the connection, what was read of it, and where the
    /// answer's head ends in that (what follows is already frames).
    fn ask(u: &Url, tcp: TcpStream, until: Instant, req: &str) -> io::Result<(Box<dyn Conn>, Vec<u8>, usize)> {
        tcp.set_nodelay(true)?;
        let tcp = Timed::new(tcp, until);
        let mut conn: Box<dyn Conn> = if u.tls {
            let name = rustls::pki_types::ServerName::try_from(u.host.clone()).map_err(|_| err(ErrorKind::InvalidInput, "not a host name"))?;
            let c = rustls::ClientConnection::new(web::tls(), name).map_err(|e| err(ErrorKind::Other, &e.to_string()))?;
            Box::new(rustls::StreamOwned::new(c, tcp))
        } else {
            Box::new(tcp)
        };
        conn.write_all(req.as_bytes())?;
        conn.flush()?;
        let (mut buf, mut chunk) = (Vec::with_capacity(4096), [0u8; 4096]);
        loop {
            if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                return Ok((conn, buf, p + 4));
            }
            if buf.len() > 16 << 10 {
                return Err(bad("an answer's head over 16 KiB"));
            }
            let n = conn.read(&mut chunk)?;
            if n == 0 {
                return Err(err(ErrorKind::UnexpectedEof, "closed before it answered"));
            }
            buf.extend_from_slice(&chunk[..n]);
        }
    }

    /// The largest message taken (bytes); a larger one ends the connection.
    #[cfg(test)]
    pub fn set_max(&mut self, max: usize) {
        self.max = max;
    }

    fn send_frame(&mut self, op: u8, payload: &[u8]) -> io::Result<()> {
        let mut f = Vec::with_capacity(payload.len() + 14);
        f.push(0x80 | op);
        match payload.len() {
            n if n < 126 => f.push(0x80 | n as u8),
            n if n <= 0xffff => {
                f.push(0x80 | 126);
                f.extend_from_slice(&(n as u16).to_be_bytes());
            }
            n => {
                f.push(0x80 | 127);
                f.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        let mut mask = [0u8; 4];
        fill(&mut self.rng, &mut mask);
        f.extend_from_slice(&mask);
        f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i & 3]));
        self.conn.until(Instant::now() + self.timeout);
        self.conn.write_all(&f)?;
        self.conn.flush()
    }

    #[cfg(test)]
    pub fn send_text(&mut self, text: &str) -> io::Result<()> {
        self.send_frame(0x1, text.as_bytes())
    }

    /// Says goodbye (1000, "normal closure"); the connection is not read after it.
    pub fn close(mut self) {
        let _ = self.send_frame(0x8, &1000u16.to_be_bytes());
    }

    /// The frame at the head of the buffer, if it is whole: (fin, opcode, compressed, where its payload starts, its
    /// length).
    fn frame_at(&self) -> io::Result<Option<FrameAt>> {
        let b = &self.buf[self.at..];
        if b.len() < 2 {
            return Ok(None);
        }
        let (fin, op, rsv1) = (b[0] & 0x80 != 0, b[0] & 0x0f, b[0] & 0x40 != 0);
        // RSV1 is permessage-deflate's, on a message's first frame only; nothing else agreed a bit
        if b[0] & 0x30 != 0 || (rsv1 && (self.deflate.is_none() || !(op == 0x1 || op == 0x2))) {
            return Err(bad("a frame with a reserved bit set that no extension agreed"));
        }
        if b[1] & 0x80 != 0 {
            return Err(bad("a masked frame from the server"));
        }
        let (len, head) = match b[1] & 0x7f {
            126 if b.len() < 4 => return Ok(None),
            126 => (u16::from_be_bytes([b[2], b[3]]) as u64, 4),
            127 if b.len() < 10 => return Ok(None),
            127 => (u64::from_be_bytes(b[2..10].try_into().unwrap()), 10),
            n => (n as u64, 2),
        };
        if op >= 8 && (!fin || len > 125) {
            return Err(bad("a control frame in fragments or over 125 bytes"));
        }
        if len.saturating_add(self.msg.len() as u64) > self.max as u64 {
            return Err(bad("a message larger than this client takes"));
        }
        let len = len as usize;
        Ok((b.len() >= head + len).then_some((fin, op, rsv1, self.at + head, len)))
    }

    fn inflate(&mut self, m: Vec<u8>) -> io::Result<Vec<u8>> {
        let max = self.max;
        self.deflate.as_mut().ok_or_else(|| bad("a compressed message with no extension agreed"))?.message(m, max)
    }

    /// The next message, waiting at most `wait`. Ok(None): none came in that time (a frame begun stays). Err: the
    /// connection is over -- a close from the server is one of kind `ConnectionAborted`, with its code.
    pub fn recv(&mut self, wait: Duration) -> io::Result<Option<Msg>> {
        let until = Instant::now() + wait;
        let mut chunk = [0u8; 16 << 10];
        loop {
            while let Some((fin, op, z, start, len)) = self.frame_at()? {
                let payload = self.buf[start..start + len].to_vec();
                self.at = start + len;
                match op {
                    0x0 => {
                        if self.msg_op == 0 {
                            return Err(bad("a continuation with no message begun"));
                        }
                        self.msg.extend_from_slice(&payload);
                        if fin {
                            let m = std::mem::take(&mut self.msg);
                            let op = std::mem::replace(&mut self.msg_op, 0);
                            let m = if std::mem::take(&mut self.msg_z) { self.inflate(m)? } else { m };
                            return Ok(Some(if op == 0x1 { Msg::Text(m) } else { Msg::Binary(m) }));
                        }
                    }
                    0x1 | 0x2 => {
                        if self.msg_op != 0 {
                            return Err(bad("a message begun inside another"));
                        }
                        if fin {
                            let payload = if z { self.inflate(payload)? } else { payload };
                            return Ok(Some(if op == 0x1 { Msg::Text(payload) } else { Msg::Binary(payload) }));
                        }
                        (self.msg_op, self.msg, self.msg_z) = (op, payload, z);
                    }
                    0x8 => {
                        let code = if payload.len() >= 2 { u16::from_be_bytes([payload[0], payload[1]]) } else { 1005 };
                        let _ = self.send_frame(0x8, &payload[..payload.len().min(2)]);
                        let why = String::from_utf8_lossy(payload.get(2..).unwrap_or(&[])).chars().filter(|c| !c.is_control()).take(80).collect::<String>();
                        return Err(err(ErrorKind::ConnectionAborted, &format!("the server closed: {code} {why}")));
                    }
                    0x9 => self.send_frame(0xA, &payload)?,
                    0xA => {}
                    _ => return Err(bad("an opcode RFC 6455 does not have")),
                }
            }
            if self.at > 0 {
                self.buf.drain(..self.at);
                self.at = 0;
            }
            if Instant::now() >= until {
                return Ok(None);
            }
            self.conn.until(until);
            match self.conn.read(&mut chunk) {
                Ok(0) => return Err(err(ErrorKind::UnexpectedEof, "the server closed the connection")),
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Ok(None),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn sha1_and_the_handshakes_own_example() {
        assert_eq!(hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(hex(&sha1(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(hex(&sha1(&[b'a'; 1000])), "291e9a6c66994949b57ba5e650361e98fc36b1ba");
        // RFC 6455, section 1.3
        assert_eq!(accept_of("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    #[test]
    fn urls() {
        let u = parse_url("wss://arb1.arbitrum.io/feed").unwrap();
        assert_eq!((u.tls, u.host.as_str(), u.port, u.path.as_str()), (true, "arb1.arbitrum.io", 443, "/feed"));
        let u = parse_url("ws://127.0.0.1:9000").unwrap();
        assert_eq!((u.tls, u.host.as_str(), u.port, u.path.as_str()), (false, "127.0.0.1", 9000, "/"));
        let u = parse_url("wss://feed.example?key=K&x=1").unwrap();
        assert_eq!((u.host.as_str(), u.port, u.path.as_str()), ("feed.example", 443, "/?key=K&x=1"));
        for no in ["https://x.y/", "wss://", "wss://?x", "wss://user@x.y/", "wss://[::1]:80/", "wss://x.y:port/", "wss://x.y/a b"] {
            assert!(parse_url(no).is_none(), "{no}");
        }
    }

    /// A server frame (never masked).
    fn frame(fin: bool, op: u8, payload: &[u8]) -> Vec<u8> {
        let mut f = vec![if fin { 0x80 } else { 0 } | op];
        match payload.len() {
            n if n < 126 => f.push(n as u8),
            n if n <= 0xffff => {
                f.push(126);
                f.extend_from_slice(&(n as u16).to_be_bytes());
            }
            n => {
                f.push(127);
                f.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        f.extend_from_slice(payload);
        f
    }

    /// Reads one client frame: (opcode, unmasked payload). Every client frame must be masked.
    fn client_frame(s: &mut TcpStream) -> (u8, Vec<u8>) {
        let mut h = [0u8; 2];
        s.read_exact(&mut h).unwrap();
        assert!(h[1] & 0x80 != 0, "a client frame is masked");
        let len = match h[1] & 0x7f {
            126 => {
                let mut b = [0u8; 2];
                s.read_exact(&mut b).unwrap();
                u16::from_be_bytes(b) as usize
            }
            127 => {
                let mut b = [0u8; 8];
                s.read_exact(&mut b).unwrap();
                u64::from_be_bytes(b) as usize
            }
            n => n as usize,
        };
        let mut mask = [0u8; 4];
        s.read_exact(&mut mask).unwrap();
        let mut p = vec![0u8; len];
        s.read_exact(&mut p).unwrap();
        for (i, b) in p.iter_mut().enumerate() {
            *b ^= mask[i & 3];
        }
        (h[0] & 0x0f, p)
    }

    /// A server on this machine: it answers the handshake (`answer` makes the head from the client's key) and then
    /// plays `then`.
    fn server(answer: fn(&str) -> String, then: impl FnOnce(&mut TcpStream) + Send + 'static) -> (String, std::thread::JoinHandle<()>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://127.0.0.1:{}/feed", l.local_addr().unwrap().port());
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut req = Vec::new();
            let mut b = [0u8; 1];
            while !req.ends_with(b"\r\n\r\n") {
                s.read_exact(&mut b).unwrap();
                req.push(b[0]);
            }
            let req = String::from_utf8(req).unwrap();
            assert!(req.starts_with("GET /feed HTTP/1.1\r\n") && req.contains("\r\nUpgrade: websocket\r\n") && req.contains("\r\nX-Test: yes\r\n"), "{req}");
            let key = req.lines().find_map(|l| l.strip_prefix("Sec-WebSocket-Key: ")).unwrap().to_string();
            s.write_all(answer(&key).as_bytes()).unwrap();
            then(&mut s);
        });
        (url, t)
    }

    fn good(key: &str) -> String {
        format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n", accept_of(key))
    }

    #[test]
    fn messages_whole_and_in_fragments_pings_and_a_close() {
        let big: Vec<u8> = (0..70_000u32).map(|i| (i * 7) as u8).collect();
        let big2 = big.clone();
        let (url, t) = server(good, move |s| {
            // a text; a ping (answered with a pong); a message in three fragments with a ping between them
            let mut out = frame(true, 0x1, b"hello");
            out.extend(frame(true, 0x9, b"are you there"));
            out.extend(frame(false, 0x1, b"frag"));
            out.extend(frame(true, 0x9, b"x"));
            out.extend(frame(false, 0x0, b"men"));
            out.extend(frame(true, 0x0, b"ted"));
            s.write_all(&out).unwrap();
            assert_eq!(client_frame(s), (0xA, b"are you there".to_vec()));
            assert_eq!(client_frame(s), (0xA, b"x".to_vec()));
            // what the client says
            assert_eq!(client_frame(s), (0x1, b"{\"method\":\"subscribe\"}".to_vec()));
            // a binary of 70,000 bytes (the 64-bit length), one of 300 (16-bit), sent a few bytes at a time
            let mut out = frame(true, 0x2, &big2);
            out.extend(frame(true, 0x2, &[9u8; 300]));
            for piece in out.chunks(7_777) {
                s.write_all(piece).unwrap();
                std::thread::sleep(Duration::from_millis(3));
            }
            // half a frame, a pause longer than the client's wait, the rest
            let f = frame(true, 0x1, b"in two halves");
            s.write_all(&f[..5]).unwrap();
            std::thread::sleep(Duration::from_millis(300));
            s.write_all(&f[5..]).unwrap();
            // goodbye: the client answers with the same code
            s.write_all(&frame(true, 0x8, &[0x03, 0xe9, b'b', b'y', b'e'])).unwrap();
            assert_eq!(client_frame(s), (0x8, vec![0x03, 0xe9]));
        });
        let mut ws = Ws::connect(&url, &[("X-Test", "yes")], Duration::from_secs(5)).unwrap();
        assert_eq!(ws.recv(Duration::from_secs(5)).unwrap(), Some(Msg::Text(b"hello".to_vec())));
        assert_eq!(ws.recv(Duration::from_secs(5)).unwrap(), Some(Msg::Text(b"fragmented".to_vec())));
        ws.send_text("{\"method\":\"subscribe\"}").unwrap();
        assert_eq!(ws.recv(Duration::from_secs(5)).unwrap(), Some(Msg::Binary(big)));
        assert_eq!(ws.recv(Duration::from_secs(5)).unwrap(), Some(Msg::Binary(vec![9u8; 300])));
        assert_eq!(ws.recv(Duration::from_millis(100)).unwrap(), None, "the wait ends in the middle of a frame");
        assert_eq!(ws.recv(Duration::from_secs(5)).unwrap(), Some(Msg::Text(b"in two halves".to_vec())));
        let e = ws.recv(Duration::from_secs(5)).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::ConnectionAborted);
        assert!(e.to_string().contains("1001 bye"), "{e}");
        t.join().unwrap();
    }

    /// A server's compressor (raw DEFLATE, its window kept), each message flushed and its last four bytes cut off.
    struct Deflater(miniz_oxide::deflate::core::CompressorOxide);
    impl Deflater {
        fn new() -> Deflater {
            Deflater(miniz_oxide::deflate::core::CompressorOxide::new(miniz_oxide::deflate::core::create_comp_flags_from_zip_params(6, 0, 0)))
        }
        fn message(&mut self, m: &[u8]) -> Vec<u8> {
            let mut out = vec![0u8; m.len() + 1024];
            let r = miniz_oxide::deflate::stream::deflate(&mut self.0, m, &mut out, miniz_oxide::MZFlush::Sync);
            assert_eq!(r.bytes_consumed, m.len());
            out.truncate(r.bytes_written);
            assert!(out.ends_with(&[0, 0, 0xff, 0xff]));
            out.truncate(out.len() - 4);
            out
        }
    }

    fn deflating(key: &str) -> String {
        format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\nSec-WebSocket-Extensions: permessage-deflate\r\n\r\n", accept_of(key))
    }

    #[test]
    fn compressed_messages_are_inflated() {
        let first = br#"{"version":1,"messages":[{"sequenceNumber":134823985,"message":{"message":{"header":{"kind":3}}}}]}"#.to_vec();
        let second = br#"{"version":1,"messages":[{"sequenceNumber":134823986,"message":{"message":{"header":{"kind":3}}}}]}"#.to_vec();
        let (f2, s2) = (first.clone(), second.clone());
        let (url, t) = server(deflating, move |s| {
            let mut z = Deflater::new();
            // one compressed message, whole (RSV1 on its frame)
            let mut f = frame(true, 0x1, &z.message(&f2));
            f[0] |= 0x40;
            s.write_all(&f).unwrap();
            // the next in two fragments, RSV1 on the first only: it leans on the first one's window
            let c = z.message(&s2);
            assert!(c.len() < s2.len() / 2, "the window is kept: the second costs little");
            let (a, b) = c.split_at(c.len() / 2);
            let mut f = frame(false, 0x1, a);
            f[0] |= 0x40;
            f.extend(frame(true, 0x0, b));
            s.write_all(&f).unwrap();
            // a reserved bit on a continuation: not agreed
            let mut f = frame(false, 0x1, b"x");
            f.extend(frame(true, 0x0, b"y"));
            // the continuation's first byte: after the first frame's two bytes of head and one of payload
            f[3] |= 0x40;
            s.write_all(&f).unwrap();
        });
        let mut ws = Ws::connect_deflate(&url, &[("X-Test", "yes")], Duration::from_secs(5), &mut None).unwrap();
        assert_eq!(ws.recv(Duration::from_secs(5)).unwrap(), Some(Msg::Text(first)));
        assert_eq!(ws.recv(Duration::from_secs(5)).unwrap(), Some(Msg::Text(second)));
        assert!(ws.recv(Duration::from_secs(5)).unwrap_err().to_string().contains("reserved bit"));
        t.join().unwrap();
        // an extension the client never offered
        let (url, t) = server(deflating, |_| {});
        assert!(Ws::connect(&url, &[("X-Test", "yes")], Duration::from_secs(5)).err().unwrap().to_string().contains("did not offer"));
        t.join().unwrap();
    }

    /// A server's address that took the connection and then ended it, or did not take us, comes last at the next try, in
    /// whatever order the name server says them then.
    #[test]
    fn an_address_that_failed_comes_last_in_whatever_order_they_are_said() {
        let [a, b, c] = [1, 2, 3].map(|i| SocketAddr::from(([9, 9, 9, i], 443)));
        for (said, not, tried) in [([a, b, c], a, [b, c, a]), ([b, a, c], a, [c, b, a]), ([c, b, a], a, [c, b, a]), ([a, b, c], SocketAddr::from(([9, 9, 9, 9], 443)), [a, b, c])] {
            assert_eq!(web::behind(said.to_vec(), Some(not)), tried);
        }
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let ends = l.local_addr().unwrap();
        let t = std::thread::spawn(move || drop(l.accept()));
        let mut not = None;
        let open = |url: &str, not: &mut Option<SocketAddr>| Ws::connect_deflate(url, &[("X-Test", "yes")], Duration::from_secs(5), not).map(|ws| ws.to());
        assert!(open(&format!("ws://{ends}/feed"), &mut not).is_err());
        assert_eq!(not, Some(ends));
        t.join().unwrap();
        let at = |url: &str| url[5..url.len() - 5].parse::<SocketAddr>().unwrap();
        let (url, t) = server(|_| "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\n\r\n".into(), |_| {});
        assert_eq!((open(&url, &mut not).err().map(|e| e.kind()), not), (Some(ErrorKind::ConnectionRefused), Some(at(&url))));
        t.join().unwrap();
        // one that takes us: whoever failed before is still the last
        let (url, t) = server(good, |_| {});
        not = Some(ends);
        assert_eq!((open(&url, &mut not).unwrap(), not), (at(&url), Some(ends)));
        t.join().unwrap();
    }

    #[test]
    fn a_server_that_is_not_one_or_breaks_the_rules() {
        // a refusal; an answer to someone else's key
        let (url, t) = server(|_| "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n".into(), |_| {});
        assert_eq!(Ws::connect(&url, &[("X-Test", "yes")], Duration::from_secs(5)).err().unwrap().kind(), ErrorKind::ConnectionRefused);
        t.join().unwrap();
        let (url, t) = server(|_| good("c29tZWJvZHkgZWxzZSdzIGtleQ=="), |_| {});
        assert!(Ws::connect(&url, &[("X-Test", "yes")], Duration::from_secs(5)).err().unwrap().to_string().contains("not the one for our key"));
        t.join().unwrap();
        // a masked frame, a fragmented ping, a message over the bound, a continuation of nothing
        for (bytes, what) in [
            (vec![0x81, 0x85, 1, 2, 3, 4, 0, 0, 0, 0, 0], "masked"),
            (frame(false, 0x9, b"p"), "control frame"),
            (frame(true, 0x2, &[0u8; 2000]), "larger than"),
            (frame(true, 0x0, b"x"), "continuation"),
        ] {
            let (url, t) = server(good, move |s| s.write_all(&bytes).unwrap());
            let mut ws = Ws::connect(&url, &[("X-Test", "yes")], Duration::from_secs(5)).unwrap();
            ws.set_max(1000);
            let e = ws.recv(Duration::from_secs(5)).unwrap_err();
            assert!(e.to_string().contains(what), "{what}: {e}");
            t.join().unwrap();
        }
    }
}
