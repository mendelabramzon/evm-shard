//! A JSON-RPC caller's transport: a body POSTed to `host:port` (plain HTTP, as the door is asked), to
//! `http://host[:port][/path]`, or to `https://host[:port][/path]` -- TLS by rustls (ring), Mozilla's roots
//! (webpki-roots), the server's name checked. The answer is read whole: by its length, in chunks, or to the
//! connection's close; each step bounded, the whole within a deadline.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// An answer's body at the most.
const MAX_ANSWER: usize = 256 << 20;
/// A head's at the most.
const MAX_HEAD: usize = 64 << 10;

/// Where a call goes.
#[derive(Debug, PartialEq)]
pub struct Url {
    pub tls: bool,
    pub host: String,
    pub port: u16,
    /// What the Host header says: the host, and its port when it is not the scheme's own.
    pub authority: String,
    pub path: String,
}

/// `host:port`, `http://host[:port][/path]`, `https://host[:port][/path]` (a host in brackets for IPv6).
pub fn parse(addr: &str) -> Result<Url, String> {
    let bad = |what: &str| format!("{addr}: {what}");
    let (tls, rest) = match (addr.strip_prefix("https://"), addr.strip_prefix("http://")) {
        (Some(r), _) => (true, r),
        (_, Some(r)) => (false, r),
        _ => (false, addr),
    };
    let (authority, path) = match rest.find(['/', '?']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let path = if path.starts_with('?') { format!("/{path}") } else { path.to_string() };
    if authority.is_empty() || authority.contains('@') || path.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(bad("no host, a user in it, or a path with spaces"));
    }
    let default = if tls { 443 } else { 80 };
    let (host, port) = if let Some(r) = authority.strip_prefix('[') {
        let (h, after) = r.split_once(']').ok_or_else(|| bad("an address in brackets not closed"))?;
        match after.strip_prefix(':') {
            Some(p) => (h.to_string(), p.parse::<u16>().map_err(|_| bad("not a port"))?),
            None if after.is_empty() => (h.to_string(), default),
            None => return Err(bad("words after the address")),
        }
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.parse::<u16>().map_err(|_| bad("not a port"))?),
            None => (authority.to_string(), default),
        }
    };
    if host.is_empty() {
        return Err(bad("no host"));
    }
    Ok(Url { tls, host, port, authority: authority.to_string(), path })
}

/// The TLS settings, made once: ring, the safe defaults' versions, Mozilla's roots.
fn tls() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
            // ring (no C toolchain beyond a compiler, no OpenSSL); its key exchange is not post-quantum, which rustls
            // marks deprecated: a JSON-RPC's reads and signed transactions are public anyway
            #[allow(deprecated)]
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let config = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().expect("ring has the default versions").with_root_certificates(roots).with_no_client_auth();
            Arc::new(config)
        })
        .clone()
}

/// A connection whose reads and writes can be bounded.
trait Conn: Read + Write {
    fn bound(&self, d: Duration);
}

impl Conn for TcpStream {
    fn bound(&self, d: Duration) {
        let _ = self.set_read_timeout(Some(d));
        let _ = self.set_write_timeout(Some(d));
    }
}

impl Conn for rustls::StreamOwned<rustls::ClientConnection, TcpStream> {
    fn bound(&self, d: Duration) {
        let _ = self.sock.set_read_timeout(Some(d));
        let _ = self.sock.set_write_timeout(Some(d));
    }
}

/// What is left of a deadline, at most `cap` (none left: an error).
fn left(until: Instant, cap: Duration) -> Result<Duration, String> {
    let d = until.saturating_duration_since(Instant::now());
    if d.is_zero() {
        return Err("no answer in time".into());
    }
    Ok(d.min(cap))
}

/// `body` POSTed to `addr`, the answer's body back (whatever its status: a JSON-RPC error is in the body), all within
/// `deadline`.
pub fn post(addr: &str, body: &str, deadline: Duration) -> Result<String, String> {
    let url = parse(addr)?;
    let until = Instant::now() + deadline;
    let to = (url.host.as_str(), url.port).to_socket_addrs().map_err(|e| format!("{addr}: {e}"))?.next().ok_or_else(|| format!("{addr}: no address"))?;
    let tcp = TcpStream::connect_timeout(&to, left(until, Duration::from_secs(10))?).map_err(|e| format!("{addr}: {e}"))?;
    let _ = tcp.set_nodelay(true);
    let request = format!(
        "POST {} HTTP/1.1\r\nhost: {}\r\nuser-agent: evm-shard\r\ncontent-type: application/json\r\naccept: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        url.path,
        url.authority,
        body.len()
    );
    let answer = if url.tls {
        let name = rustls::pki_types::ServerName::try_from(url.host.as_str()).map_err(|e| format!("{addr}: {e}"))?.to_owned();
        let conn = rustls::ClientConnection::new(tls(), name).map_err(|e| format!("{addr}: {e}"))?;
        exchange(&mut rustls::StreamOwned::new(conn, tcp), request.as_bytes(), until)
    } else {
        exchange(&mut { tcp }, request.as_bytes(), until)
    };
    answer.map_err(|e| format!("{addr}: {e}"))
}

/// A read within the deadline: Ok(0) at the connection's end (a TLS peer that closes without saying so ends it too).
fn read(s: &mut dyn Conn, buf: &mut [u8], until: Instant) -> Result<usize, String> {
    s.bound(left(until, Duration::from_secs(20))?);
    match s.read(buf) {
        Ok(n) => Ok(n),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(0),
        Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => Err("no answer in time".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// More of the answer onto `raw`; its end now is an answer cut short.
fn more(s: &mut dyn Conn, raw: &mut Vec<u8>, until: Instant) -> Result<(), String> {
    let mut chunk = [0u8; 16 << 10];
    match read(s, &mut chunk, until)? {
        0 => Err("the answer cut short".into()),
        n => {
            raw.extend_from_slice(&chunk[..n]);
            if raw.len() > MAX_ANSWER + MAX_HEAD {
                return Err("an answer past 256 MiB".into());
            }
            Ok(())
        }
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The request written; the answer's body read whole.
fn exchange(s: &mut dyn Conn, request: &[u8], until: Instant) -> Result<String, String> {
    s.bound(left(until, Duration::from_secs(20))?);
    s.write_all(request).and_then(|_| s.flush()).map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    let head_end = loop {
        if let Some(i) = find(&raw, b"\r\n\r\n") {
            break i + 4;
        }
        if raw.len() > MAX_HEAD {
            return Err("a head past 64 KiB".into());
        }
        more(s, &mut raw, until)?;
    };
    let head = String::from_utf8_lossy(&raw[..head_end]).to_ascii_lowercase();
    if !head.starts_with("http/1.") {
        return Err("not an HTTP answer".into());
    }
    let field = |name: &str| head.lines().find_map(|l| l.strip_prefix(name).map(|v| v.trim().to_string()));
    let body = if field("transfer-encoding:").is_some_and(|v| v.contains("chunked")) {
        dechunk(s, raw, head_end, until)?
    } else if let Some(len) = field("content-length:") {
        let len: usize = len.parse().map_err(|_| "a length that does not read")?;
        if len > MAX_ANSWER {
            return Err("an answer past 256 MiB".into());
        }
        while raw.len() < head_end + len {
            more(s, &mut raw, until)?;
        }
        raw[head_end..head_end + len].to_vec()
    } else {
        // to the connection's close
        let mut chunk = [0u8; 16 << 10];
        loop {
            match read(s, &mut chunk, until)? {
                0 => break,
                n => raw.extend_from_slice(&chunk[..n]),
            }
            if raw.len() > MAX_ANSWER + head_end {
                return Err("an answer past 256 MiB".into());
            }
        }
        raw[head_end..].to_vec()
    };
    String::from_utf8(body).map_err(|_| "an answer that is not text".into())
}

/// A chunked body, whole (its trailers left).
fn dechunk(s: &mut dyn Conn, mut raw: Vec<u8>, from: usize, until: Instant) -> Result<Vec<u8>, String> {
    let (mut out, mut at) = (Vec::new(), from);
    loop {
        let line_end = loop {
            if let Some(i) = find(&raw[at..], b"\r\n") {
                break at + i;
            }
            if raw.len() - at > 1024 {
                return Err("a chunk's size line past 1 KiB".into());
            }
            more(s, &mut raw, until)?;
        };
        let size = std::str::from_utf8(&raw[at..line_end]).ok().and_then(|l| l.split(';').next()).and_then(|h| usize::from_str_radix(h.trim(), 16).ok()).ok_or("a chunk's size that does not read")?;
        at = line_end + 2;
        if size == 0 {
            return Ok(out);
        }
        if out.len() + size > MAX_ANSWER {
            return Err("an answer past 256 MiB".into());
        }
        while raw.len() < at + size + 2 {
            more(s, &mut raw, until)?;
        }
        if &raw[at + size..at + size + 2] != b"\r\n" {
            return Err("a chunk not ended where its size says".into());
        }
        out.extend_from_slice(&raw[at..at + size]);
        at += size + 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn where_a_call_goes() {
        let u = parse("127.0.0.1:8547").unwrap();
        assert_eq!((u.tls, u.host.as_str(), u.port, u.authority.as_str(), u.path.as_str()), (false, "127.0.0.1", 8547, "127.0.0.1:8547", "/"));
        let u = parse("https://rpc.example.org/fast?x=1").unwrap();
        assert_eq!((u.tls, u.host.as_str(), u.port, u.authority.as_str(), u.path.as_str()), (true, "rpc.example.org", 443, "rpc.example.org", "/fast?x=1"));
        let u = parse("http://[::1]:8545").unwrap();
        assert_eq!((u.host.as_str(), u.port, u.path.as_str()), ("::1", 8545, "/"));
        assert!(parse("https://user@host/").is_err() && parse("https://:443").is_err() && parse("host:notaport").is_err() && parse("https://h/a b").is_err());
    }

    /// A server that answers one request with `answer` as written (its own framing), then closes.
    fn serve(answer: &'static [u8]) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let _ = s.write_all(answer);
        });
        addr
    }

    #[test]
    fn answers_by_length_in_chunks_and_to_the_close() {
        let by_length = serve(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n{\"a\":1}xyzEXTRA");
        assert_eq!(post(&by_length, "{}", Duration::from_secs(5)).unwrap(), "{\"a\":1}xyz");
        let chunked = serve(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"\r\n3;x=y\r\n:1}\r\n0\r\nTrailer: t\r\n\r\n");
        assert_eq!(post(&chunked, "{}", Duration::from_secs(5)).unwrap(), "{\"a\":1}");
        let to_close = serve(b"HTTP/1.0 200 OK\r\n\r\n{\"result\":\"0x1\"}");
        assert_eq!(post(&to_close, "{}", Duration::from_secs(5)).unwrap(), "{\"result\":\"0x1\"}");
        let cut = serve(b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\n{\"a\":1}");
        assert!(post(&cut, "{}", Duration::from_secs(5)).is_err());
        let bad_chunk = serve(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"XX0\r\n\r\n");
        assert!(post(&bad_chunk, "{}", Duration::from_secs(5)).is_err());
        // a server that says nothing: no answer in time
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let silent = l.local_addr().unwrap().to_string();
        let t = Instant::now();
        assert!(post(&silent, "{}", Duration::from_millis(600)).is_err());
        assert!(t.elapsed() < Duration::from_secs(3));
        drop(l);
    }
}
