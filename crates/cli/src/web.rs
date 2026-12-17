//! A JSON-RPC caller's transport: a body POSTed to `host:port` (plain HTTP, as the door is asked), to
//! `http://host[:port][/path]`, or to `https://host[:port][/path]` -- TLS by rustls (ring), Mozilla's roots
//! (webpki-roots), the server's name checked. The answer is read whole and strictly: its status (interim answers
//! passed over, a redirect refused, never followed), its body by its one length, in chunks (to the trailers' end), or to
//! a clean close; each step bounded -- the name's lookup, the TLS handshake, every read and write -- and the whole
//! within a deadline.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// A head's size at the most.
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

/// What is left of a deadline, at most `cap` (none left: an error).
fn left(until: Instant, cap: Duration) -> Result<Duration, String> {
    let d = until.saturating_duration_since(Instant::now());
    if d < Duration::from_millis(1) {
        return Err("no answer in time".into());
    }
    Ok(d.min(cap))
}

/// A socket's reads and writes bounded by what is left of the deadline (at most 20 s each).
fn bound(sock: &TcpStream, until: Instant) -> Result<(), String> {
    let d = left(until, Duration::from_secs(20))?;
    sock.set_read_timeout(Some(d)).and_then(|_| sock.set_write_timeout(Some(d))).map_err(|e| format!("a timeout not set: {e}"))
}

/// A name looked up within the deadline (the system's lookup has no bound of its own: it is waited for apart).
fn resolve(host: &str, port: u16, until: Instant) -> Result<SocketAddr, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let name = host.to_string();
    std::thread::spawn(move || {
        let _ = tx.send((name.as_str(), port).to_socket_addrs().map(|mut a| a.next()));
    });
    match rx.recv_timeout(left(until, Duration::from_secs(10))?) {
        Ok(Ok(Some(a))) => Ok(a),
        Ok(Ok(None)) => Err(format!("{host}: no address")),
        Ok(Err(e)) => Err(format!("{host}: {e}")),
        Err(_) => Err(format!("{host}: no address in time")),
    }
}

/// An answer: its status and its body.
#[derive(Debug, PartialEq)]
pub struct Answer {
    pub status: u16,
    pub body: String,
}

/// `body` POSTed to `addr`; the final answer back (its status, its body of at most `max` bytes), all within `deadline`.
pub fn post(addr: &str, body: &str, deadline: Duration, max: usize) -> Result<Answer, String> {
    let url = parse(addr)?;
    let until = Instant::now() + deadline;
    let to = resolve(&url.host, url.port, until).map_err(|e| format!("{addr}: {e}"))?;
    let mut tcp = TcpStream::connect_timeout(&to, left(until, Duration::from_secs(10))?).map_err(|e| format!("{addr}: {e}"))?;
    let _ = tcp.set_nodelay(true);
    let request = format!(
        "POST {} HTTP/1.1\r\nhost: {}\r\nuser-agent: evm-shard\r\ncontent-type: application/json\r\naccept: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        url.path,
        url.authority,
        body.len()
    );
    let answer = if url.tls {
        let name = rustls::pki_types::ServerName::try_from(url.host.as_str()).map_err(|e| format!("{addr}: {e}"))?.to_owned();
        let mut conn = rustls::ClientConnection::new(tls(), name).map_err(|e| format!("{addr}: {e}"))?;
        // the handshake, its every read and write within the deadline
        while conn.is_handshaking() {
            bound(&tcp, until)?;
            conn.complete_io(&mut tcp).map_err(|e| format!("{addr}: TLS: {e}"))?;
        }
        let mut s = Tls(rustls::StreamOwned::new(conn, tcp));
        exchange(&mut s, request.as_bytes(), until, max)
    } else {
        exchange(&mut Plain(tcp), request.as_bytes(), until, max)
    };
    answer.map_err(|e| format!("{addr}: {e}"))
}

/// A connection: its socket (to bound), and whether its peer's bare close is a clean end (a TLS peer must say so).
trait Conn: Read + Write {
    fn sock(&self) -> &TcpStream;
    fn bare_close_is_an_end(&self) -> bool;
}

struct Plain(TcpStream);
struct Tls(rustls::StreamOwned<rustls::ClientConnection, TcpStream>);

impl Read for Plain {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(b)
    }
}
impl Write for Plain {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.write(b)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}
impl Conn for Plain {
    fn sock(&self) -> &TcpStream {
        &self.0
    }
    fn bare_close_is_an_end(&self) -> bool {
        true
    }
}
impl Read for Tls {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(b)
    }
}
impl Write for Tls {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.write(b)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}
impl Conn for Tls {
    fn sock(&self) -> &TcpStream {
        &self.0.sock
    }
    fn bare_close_is_an_end(&self) -> bool {
        false
    }
}

/// How a read ended.
enum Got {
    Bytes(usize),
    /// The peer closed: cleanly (Plain's close, TLS's close_notify), or not (TLS without it).
    End { clean: bool },
}

fn read(s: &mut dyn Conn, buf: &mut [u8], until: Instant) -> Result<Got, String> {
    bound(s.sock(), until)?;
    match s.read(buf) {
        Ok(0) => Ok(Got::End { clean: true }),
        Ok(n) => Ok(Got::Bytes(n)),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(Got::End { clean: s.bare_close_is_an_end() }),
        Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => Err("no answer in time".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// More of the answer onto `raw`; the connection's end now is an answer cut short.
fn more(s: &mut dyn Conn, raw: &mut Vec<u8>, until: Instant, cap: usize) -> Result<(), String> {
    let mut chunk = [0u8; 16 << 10];
    match read(s, &mut chunk, until)? {
        Got::End { .. } => Err("the answer cut short".into()),
        Got::Bytes(n) => {
            raw.extend_from_slice(&chunk[..n]);
            if raw.len() > cap {
                return Err(format!("an answer past {cap} bytes"));
            }
            Ok(())
        }
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The request written; the final answer read whole.
fn exchange(s: &mut dyn Conn, request: &[u8], until: Instant, max: usize) -> Result<Answer, String> {
    bound(s.sock(), until)?;
    s.write_all(request).and_then(|_| s.flush()).map_err(|e| e.to_string())?;
    let cap = max.saturating_add(MAX_HEAD);
    let mut raw = Vec::new();
    loop {
        let head_end = loop {
            if let Some(i) = find(&raw, b"\r\n\r\n") {
                break i + 4;
            }
            if raw.len() > MAX_HEAD {
                return Err("a head past 64 KiB".into());
            }
            more(s, &mut raw, until, cap)?;
        };
        let head = String::from_utf8_lossy(&raw[..head_end]).to_ascii_lowercase();
        let mut lines = head.split("\r\n");
        let status_line = lines.next().unwrap_or("");
        let status: u16 = match status_line.split(' ').collect::<Vec<_>>()[..] {
            [v, code, ..] if v.starts_with("http/1.") && code.len() == 3 => code.parse().map_err(|_| "a status that does not read")?,
            _ => return Err("not an HTTP answer".into()),
        };
        // an interim answer (100, 103, ...) passed over; a redirect not followed (a signed request is not sent twice)
        if (100..200).contains(&status) && status != 101 {
            raw.drain(..head_end);
            continue;
        }
        if (300..400).contains(&status) {
            return Err(format!("a redirect ({status}): not followed"));
        }
        let fields: Vec<(&str, &str)> = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim(), v.trim())).collect();
        let lengths: Vec<&str> = fields.iter().filter(|(k, _)| *k == "content-length").map(|(_, v)| *v).collect();
        let codings: Vec<&str> = fields.iter().filter(|(k, _)| *k == "transfer-encoding").flat_map(|(_, v)| v.split(',')).map(str::trim).filter(|c| !c.is_empty()).collect();
        let body = if !codings.is_empty() {
            if codings != ["chunked"] {
                return Err(format!("a transfer coding not read here: {codings:?}"));
            }
            dechunk(s, raw, head_end, until, max)?
        } else if !lengths.is_empty() {
            let len: usize = lengths[0].parse().map_err(|_| "a length that does not read")?;
            if lengths.iter().any(|l| *l != lengths[0]) {
                return Err("lengths that disagree".into());
            }
            if len > max {
                return Err(format!("an answer past {max} bytes"));
            }
            while raw.len() < head_end + len {
                more(s, &mut raw, until, cap)?;
            }
            raw.truncate(head_end + len);
            raw.drain(..head_end);
            raw
        } else {
            // to the connection's close, which must be a clean one
            let mut chunk = [0u8; 16 << 10];
            loop {
                match read(s, &mut chunk, until)? {
                    Got::End { clean: true } => break,
                    Got::End { clean: false } => return Err("the connection ended without TLS's close: an answer that may be cut".into()),
                    Got::Bytes(n) => raw.extend_from_slice(&chunk[..n]),
                }
                if raw.len() > cap {
                    return Err(format!("an answer past {max} bytes"));
                }
            }
            raw.drain(..head_end);
            raw
        };
        let body = String::from_utf8(body).map_err(|_| "an answer that is not text")?;
        return Ok(Answer { status, body });
    }
}

/// A chunked body, whole: each chunk's size, its data and its CRLF, to the last chunk and the trailers' empty line.
fn dechunk(s: &mut dyn Conn, mut raw: Vec<u8>, from: usize, until: Instant, max: usize) -> Result<Vec<u8>, String> {
    let cap = max.saturating_add(MAX_HEAD).saturating_mul(2);
    let (mut out, mut at) = (Vec::new(), from);
    let line = |s: &mut dyn Conn, raw: &mut Vec<u8>, at: usize| -> Result<usize, String> {
        loop {
            if let Some(i) = find(&raw[at..], b"\r\n") {
                return Ok(at + i);
            }
            if raw.len() - at > 8 << 10 {
                return Err("a chunk's line past 8 KiB".into());
            }
            more(s, raw, until, cap)?;
        }
    };
    loop {
        let end = line(s, &mut raw, at)?;
        let size = std::str::from_utf8(&raw[at..end]).ok().and_then(|l| l.split(';').next()).and_then(|h| usize::from_str_radix(h.trim(), 16).ok()).ok_or("a chunk's size that does not read")?;
        at = end + 2;
        if size == 0 {
            // the trailers, each a line, to the empty one
            loop {
                let end = line(s, &mut raw, at)?;
                let empty = end == at;
                at = end + 2;
                if empty {
                    return Ok(out);
                }
            }
        }
        if size > max.saturating_sub(out.len()) {
            return Err(format!("an answer past {max} bytes"));
        }
        let need = at.checked_add(size).and_then(|x| x.checked_add(2)).ok_or("a chunk's size past what is read here")?;
        while raw.len() < need {
            more(s, &mut raw, until, cap.max(need))?;
        }
        if &raw[at + size..need] != b"\r\n" {
            return Err("a chunk not ended where its size says".into());
        }
        out.extend_from_slice(&raw[at..at + size]);
        at = need;
        // what is read is let go as it is taken
        if at > 1 << 20 {
            raw.drain(..at);
            at = 0;
        }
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
    fn serve(answer: Vec<u8>) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let _ = s.write_all(&answer);
        });
        addr
    }

    fn ask(answer: &[u8], max: usize) -> Result<Answer, String> {
        post(&serve(answer.to_vec()), "{}", Duration::from_secs(5), max)
    }

    #[test]
    fn answers_by_length_in_chunks_and_to_the_close() {
        let a = ask(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n{\"a\":1}xyzEXTRA", 1 << 20).unwrap();
        assert_eq!((a.status, a.body.as_str()), (200, "{\"a\":1}xyz"));
        let a = ask(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"\r\n3;x=y\r\n:1}\r\n0\r\nTrailer: t\r\n\r\n", 1 << 20).unwrap();
        assert_eq!(a.body, "{\"a\":1}");
        let a = ask(b"HTTP/1.0 200 OK\r\n\r\n{\"result\":\"0x1\"}", 1 << 20).unwrap();
        assert_eq!(a.body, "{\"result\":\"0x1\"}");
        // an interim answer passed over; the final status kept
        let a = ask(b"HTTP/1.1 103 Early Hints\r\nLink: </x>\r\n\r\nHTTP/1.1 502 Bad Gateway\r\nContent-Length: 2\r\n\r\nno", 1 << 20).unwrap();
        assert_eq!((a.status, a.body.as_str()), (502, "no"));
        // cut short, a chunk misframed, its trailers unended, lengths at odds, a coding not read, a redirect, a size
        // past every bound: errors
        for bad in [
            &b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\n{\"a\":1}"[..],
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"XX0\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\n",
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 3\r\n\r\nabc",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n0\r\n\r\n",
            b"HTTP/1.1 301 Moved\r\nLocation: http://elsewhere/\r\nContent-Length: 0\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\nfffffffffffffffe\r\nxx",
        ] {
            assert!(ask(bad, 1 << 20).is_err(), "{}", String::from_utf8_lossy(bad));
        }
        // past the size given
        assert!(ask(b"HTTP/1.1 200 OK\r\nContent-Length: 2000\r\n\r\n", 1000).is_err());
        // a server that says nothing: no answer in time
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let silent = l.local_addr().unwrap().to_string();
        let t = Instant::now();
        assert!(post(&silent, "{}", Duration::from_millis(600), 1 << 20).is_err());
        assert!(t.elapsed() < Duration::from_secs(3));
        drop(l);
    }
}
