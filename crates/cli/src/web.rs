//! A JSON-RPC caller's transport: a body POSTed to `host:port` (plain HTTP, as the door is asked), to
//! `http://host[:port][/path]`, or to `https://host[:port][/path]` -- TLS by rustls (ring), Mozilla's roots
//! (webpki-roots), the server's name checked. The answer is read whole and strictly: its status (interim answers
//! passed over, a redirect refused, never followed), its body by its one length, in chunks (to the trailers' end), or to
//! a clean close; each step bounded -- the name's lookup, the TLS handshake, every read and write -- and the whole
//! within a deadline. [`post`] makes a connection a call; [`Kept`] keeps one for call after call, and takes answers
//! compressed; [`InTurn`] keeps one while there is something to send, and puts nothing twice.

use std::io::{ErrorKind, Read, Write};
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

/// An address as it may be shown -- in a log, in an error, at the door: with many providers what comes after the host is
/// the key somebody pays for.
pub(crate) fn shown(addr: &str) -> String {
    let (scheme, rest) = addr.split_at(addr.find("://").map_or(0, |i| i + 3));
    let (authority, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    format!("{scheme}{}{}", authority.rsplit('@').next().unwrap_or(""), if path.len() > 1 { "/.." } else { "" })
}

/// The beginning of what the server at `addr` said, as it may be shown: some name the path they were asked at, which `shown`
/// keeps back -- whole, or the long parts of it, the key among them.
pub(crate) fn words(addr: &str, said: &str, most: usize) -> String {
    // (first some more than is shown: what is cut in the middle is not found)
    let mut said: String = said.chars().take(most.saturating_add(4096)).collect();
    let rest = &addr[addr.find("://").map_or(0, |i| i + 3)..];
    let secret = &rest[rest.find(['/', '?', '#']).unwrap_or(rest.len())..];
    let (path, query) = secret.split_at(secret.find(['?', '#']).unwrap_or(secret.len()));
    let long = secret.split(['/', '?', '#', '&', '=']).filter(|p| p.len() >= 12);
    for part in [secret, path, query].into_iter().filter(|p| p.len() > 1).chain(long) {
        said = said.replace(part, "..");
    }
    said.chars().take(most).collect()
}

/// `host:port`, `http://host[:port][/path]`, `https://host[:port][/path]` (a host in brackets for IPv6).
pub fn parse(addr: &str) -> Result<Url, String> {
    let bad = |what: &str| format!("{}: {what}", shown(addr));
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
pub(crate) fn tls() -> Arc<rustls::ClientConfig> {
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

/// What is said (last) of a server that said nothing in the time it had; and of one that had begun to answer.
pub(crate) const SILENT: &str = "no answer in time";
pub(crate) const HALF: &str = "an answer not whole in time";

fn half(e: String) -> String {
    if e == SILENT { HALF.into() } else { e }
}

/// What is left of a deadline, at most `cap` (none left: an error).
fn left(until: Instant, cap: Duration) -> Result<Duration, String> {
    let d = until.saturating_duration_since(Instant::now());
    if d < Duration::from_millis(1) {
        return Err(SILENT.into());
    }
    Ok(d.min(cap))
}

/// Until when one of a server's addresses may take, where `others` are still to be tried after it: its share of what is
/// left, two seconds at the least. (One that swallows what is sent to it must not have the others' time.)
pub(crate) fn share(until: Instant, others: usize) -> Instant {
    let now = Instant::now();
    let left = until.saturating_duration_since(now);
    now + (left / (others as u32 + 1)).max(Duration::from_secs(2)).min(left)
}

/// A socket whose every read and write ends by one time (and takes 20 s at the most). What stands on it, TLS, makes many
/// of them in one call: with a bound for each alone, a peer that gives a byte at a time would be waited for without end.
pub(crate) struct Timed {
    tcp: TcpStream,
    until: Instant,
}

impl Timed {
    pub(crate) fn new(tcp: TcpStream, until: Instant) -> Timed {
        Timed { tcp, until }
    }

    pub(crate) fn until(&mut self, t: Instant) {
        self.until = t;
    }

    fn left(&self) -> std::io::Result<Duration> {
        left(self.until, Duration::from_secs(20)).map_err(|_| ErrorKind::TimedOut.into())
    }
}

/// A wait that ended is told as one, whatever word the system has for it.
fn late(e: std::io::Error) -> std::io::Error {
    if e.kind() == ErrorKind::WouldBlock { ErrorKind::TimedOut.into() } else { e }
}

impl Read for Timed {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        self.tcp.set_read_timeout(Some(self.left()?))?;
        self.tcp.read(b).map_err(late)
    }
}

impl Write for Timed {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.tcp.set_write_timeout(Some(self.left()?))?;
        self.tcp.write(b).map_err(late)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.tcp.flush()
    }
}

/// A name looked up within the deadline (the system's lookup has no bound of its own: it is waited for apart): its
/// addresses, one at the least.
pub(crate) fn resolve(host: &str, port: u16, until: Instant) -> Result<Vec<SocketAddr>, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let name = host.to_string();
    // (a process may have only so many threads: one more that is not to be had is this question's failure, not the process's end)
    let looks = std::thread::Builder::new().name("name".into()).spawn(move || {
        let _ = tx.send((name.as_str(), port).to_socket_addrs().map(|a| a.collect::<Vec<_>>()));
    });
    looks.map_err(|e| format!("{host}: no thread to look for its address: {e}"))?;
    match rx.recv_timeout(left(until, Duration::from_secs(10))?) {
        Ok(Ok(a)) if !a.is_empty() => Ok(a),
        Ok(Ok(_)) => Err(format!("{host}: no address")),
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
    let request = request(&url, body, "connection: close\r\n");
    once(&url, &request, deadline, max).and_then(Raw::text).map_err(|e| format!("{}: {e}", shown(addr)))
}

/// What a server has at `path` (below what `addr` names), asked for as `accept` says: its status and its bytes (they may
/// travel compressed: `max` bounds them as they travel and as they are).
pub fn get(addr: &str, path: &str, accept: &str, deadline: Duration, max: usize) -> Result<(u16, Vec<u8>), String> {
    let whole = format!("{}{path}", addr.trim_end_matches('/'));
    let url = parse(&whole)?;
    let request = format!("GET {} HTTP/1.1\r\nhost: {}\r\nuser-agent: evm-shard\r\naccept: {accept}\r\naccept-encoding: gzip\r\nconnection: close\r\n\r\n", url.path, url.authority);
    let answer = once(&url, &request, deadline, max).and_then(|r| {
        let body = if r.gzip && !r.body.is_empty() { gunzip(&r.body, max).ok_or("a compressed answer that does not read")? } else { r.body };
        Ok((r.status, body))
    });
    answer.map_err(|e| format!("{}: {e}", shown(addr)))
}

/// One request on a connection of its own.
fn once(url: &Url, request: &str, deadline: Duration, max: usize) -> Result<Raw, String> {
    let until = Instant::now() + deadline;
    let mut s = reach(url, until, &mut None)?.0;
    exchange(&mut *s, request.as_bytes(), until, max)
}

/// A connection to the first of the server's addresses that takes one, and which that is. (A name may have one that is not
/// to be reached from here; nothing was said to anybody before one is.) `not`: the one that did not answer the last time,
/// tried as the last; and afterwards the last that took no connection, so that the next call begins behind it: one that
/// swallows all the time there was must not have the next call's too.
pub(crate) fn reach(url: &Url, until: Instant, not: &mut Option<SocketAddr>) -> Result<(Box<dyn Conn>, SocketAddr), String> {
    let all = behind(resolve(&url.host, url.port, until)?, *not);
    first_of(&all, until, |to, by| connect(url, to, by).inspect_err(|_| *not = Some(*to)))
}

/// A server's addresses, begun behind `not`, which so comes last. (By the address and not by its place: a name server may
/// give them in another order each time.)
pub(crate) fn behind(mut all: Vec<SocketAddr>, not: Option<SocketAddr>) -> Vec<SocketAddr> {
    if let Some(i) = not.and_then(|a| all.iter().position(|x| *x == a)) {
        all.rotate_left(i + 1);
    }
    all
}

/// The first of `all` that `take` makes something of, each given its share of the time.
pub(crate) fn first_of<T>(all: &[SocketAddr], until: Instant, mut take: impl FnMut(&SocketAddr, Instant) -> Result<T, String>) -> Result<(T, SocketAddr), String> {
    let mut why = "the host has no address".to_string();
    for (i, to) in all.iter().enumerate() {
        match take(to, share(until, all.len() - 1 - i)) {
            Ok(x) => return Ok((x, *to)),
            Err(e) => why = e,
        }
        // (with next to no time the next would fail for that alone, and be taken for the one that is not well)
        if until.saturating_duration_since(Instant::now()) < Duration::from_millis(200) {
            break;
        }
    }
    Err(why)
}

pub(crate) fn request(url: &Url, body: &str, more: &str) -> String {
    format!(
        "POST {} HTTP/1.1\r\nhost: {}\r\nuser-agent: evm-shard\r\ncontent-type: application/json\r\naccept: application/json\r\ncontent-length: {}\r\n{more}\r\n{body}",
        url.path,
        url.authority,
        body.len()
    )
}

/// A connection to `to`, its TLS handshake done.
fn connect(url: &Url, to: &SocketAddr, until: Instant) -> Result<Box<dyn Conn>, String> {
    let tcp = TcpStream::connect_timeout(to, left(until, Duration::from_secs(10))?).map_err(|e| e.to_string())?;
    let _ = tcp.set_nodelay(true);
    let mut tcp = Timed::new(tcp, until);
    if !url.tls {
        return Ok(Box::new(Plain(tcp)));
    }
    let name = rustls::pki_types::ServerName::try_from(url.host.as_str()).map_err(|e| e.to_string())?.to_owned();
    let mut conn = rustls::ClientConnection::new(tls(), name).map_err(|e| e.to_string())?;
    // the handshake, its every read and write within the deadline
    while conn.is_handshaking() {
        conn.complete_io(&mut tcp).map_err(|e| format!("TLS: {e}"))?;
    }
    Ok(Box::new(Tls(rustls::StreamOwned::new(conn, tcp))))
}

/// One connection kept for call after call -- questions only, never a transaction ([`crate::warm`] keeps those for one): a
/// connection found ended when the next call is written is made again and the call put a second time. Answers are asked for
/// compressed (gzip).
pub struct Kept {
    addr: String,
    url: Url,
    conn: Option<Box<dyn Conn>>,
    /// The address that answered the last time; and one that did not.
    to: Option<SocketAddr>,
    not: Option<SocketAddr>,
    /// Bytes of answers as they travelled, and of the texts that these were; and connections made.
    pub received: u64,
    pub text: u64,
    pub connects: u64,
}

impl Kept {
    pub fn new(addr: &str) -> Result<Kept, String> {
        Ok(Kept { addr: addr.to_string(), url: parse(addr)?, conn: None, to: None, not: None, received: 0, text: 0, connects: 0 })
    }

    pub fn addr(&self) -> &str {
        &self.addr
    }

    /// The next call goes over a new connection, and to another address if there is one.
    pub fn anew(&mut self) {
        self.conn = None;
        self.not = self.to.take().or(self.not);
    }

    /// `body` POSTed; its answer, as [`post`] gives it.
    pub fn post(&mut self, body: &str, deadline: Duration, max: usize) -> Result<Answer, String> {
        let until = Instant::now() + deadline;
        let request = request(&self.url, body, "accept-encoding: gzip\r\n");
        let mut fresh = false;
        let raw = loop {
            let mut conn = match self.conn.take() {
                Some(c) => c,
                None => {
                    fresh = true;
                    self.connects += 1;
                    // (one that takes no connection any more, or takes it and does not answer, is no more begun with)
                    let got = match self.to.take() {
                        Some(to) => connect(&self.url, &to, until).map(|s| (s, to)).inspect_err(|_| self.not = Some(to)),
                        None => reach(&self.url, until, &mut self.not),
                    };
                    let (s, to) = got.map_err(|e| format!("{}: {e}", shown(&self.addr)))?;
                    self.to = Some(to);
                    s
                }
            };
            match exchange(&mut *conn, request.as_bytes(), until, max) {
                Ok(r) => {
                    if r.keep {
                        self.conn = Some(conn);
                    }
                    break r;
                }
                Err(_) if !fresh && Instant::now() + Duration::from_millis(200) < until => {}
                Err(e) => {
                    if fresh {
                        self.not = self.to.take();
                    }
                    return Err(format!("{}: {e}", shown(&self.addr)));
                }
            }
        };
        self.received += raw.body.len() as u64;
        let body = if raw.gzip { gunzip(&raw.body, max).ok_or_else(|| format!("{}: a compressed answer that does not read", shown(&self.addr)))? } else { raw.body };
        self.text += body.len() as u64;
        let body = String::from_utf8(body).map_err(|_| format!("{}: an answer that is not text", shown(&self.addr)))?;
        Ok(Answer { status: raw.status, body })
    }
}

/// Calls to one server, one right after the other, over one connection for as long as he keeps it. None is put twice, as [`Kept`] does
/// with a question: whether one that had no answer was read is for him to judge who sends it.
pub struct InTurn {
    addr: String,
    conn: Option<Box<dyn Conn>>,
}

impl InTurn {
    pub fn new(addr: &str) -> InTurn {
        InTurn { addr: addr.to_string(), conn: None }
    }

    /// Whether the next call goes over a connection that was made before: it may have ended since.
    pub fn stands(&self) -> bool {
        self.conn.is_some()
    }

    /// The connection for the next call, made now if there is none. (That may take seconds: so something can be looked at between that and the call.)
    pub fn ready(&mut self, deadline: Duration) -> Result<(), String> {
        if self.conn.is_none() {
            let made = parse(&self.addr).and_then(|url| reach(&url, Instant::now() + deadline, &mut None));
            self.conn = Some(made.map_err(|e| format!("{}: {e}", shown(&self.addr)))?.0);
        }
        Ok(())
    }

    /// `body` POSTed, with more lines in the request's head, each of which ends as a line there does; its answer, as [`post`] gives it.
    pub fn post(&mut self, body: &str, lines: &str, deadline: Duration, max: usize) -> Result<Answer, String> {
        let (url, until) = (parse(&self.addr)?, Instant::now() + deadline);
        let mut put = || {
            let mut conn = match self.conn.take() {
                Some(c) => c,
                None => reach(&url, until, &mut None)?.0,
            };
            let raw = exchange(&mut *conn, request(&url, body, lines).as_bytes(), until, max)?;
            if raw.keep {
                self.conn = Some(conn);
            }
            raw.text()
        };
        put().map_err(|e| format!("{}: {e}", shown(&self.addr)))
    }
}

/// A gzip member (RFC 1952) undone, `max` bytes at the most, its length as its end says.
fn gunzip(b: &[u8], max: usize) -> Option<Vec<u8>> {
    if b.len() < 18 || b[..3] != [0x1f, 0x8b, 8] {
        return None;
    }
    let (flags, mut at) = (b[3], 10);
    if flags & 4 != 0 {
        at += 2 + u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?) as usize;
    }
    // a name, a remark: each to its zero byte
    for bit in [8, 16] {
        if flags & bit != 0 {
            at += b.get(at..)?.iter().position(|c| *c == 0)? + 1;
        }
    }
    if flags & 2 != 0 {
        at += 2;
    }
    let out = miniz_oxide::inflate::decompress_to_vec_with_limit(b.get(at..b.len() - 8)?, max).ok()?;
    (out.len() as u32 == u32::from_le_bytes(b[b.len() - 4..].try_into().unwrap())).then_some(out)
}

/// A connection: when its reads and writes are to end, whether its peer's bare close is a clean end (a TLS peer must
/// say so), and the socket it stands on.
pub(crate) trait Conn: Read + Write + Send {
    fn until(&mut self, t: Instant);
    fn bare_close_is_an_end(&self) -> bool;
    fn tcp(&self) -> &TcpStream;
}

struct Plain(Timed);
struct Tls(rustls::StreamOwned<rustls::ClientConnection, Timed>);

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
    fn until(&mut self, t: Instant) {
        self.0.until(t)
    }
    fn bare_close_is_an_end(&self) -> bool {
        true
    }
    fn tcp(&self) -> &TcpStream {
        &self.0.tcp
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
    fn until(&mut self, t: Instant) {
        self.0.sock.until(t)
    }
    fn bare_close_is_an_end(&self) -> bool {
        false
    }
    fn tcp(&self) -> &TcpStream {
        &self.0.sock.tcp
    }
}

/// How a read ended.
enum Got {
    Bytes(usize),
    /// The peer closed: cleanly (Plain's close, TLS's close_notify), or not (TLS without it).
    End { clean: bool },
}

fn read(s: &mut dyn Conn, buf: &mut [u8], until: Instant) -> Result<Got, String> {
    s.until(until);
    match s.read(buf) {
        Ok(0) => Ok(Got::End { clean: true }),
        Ok(n) => Ok(Got::Bytes(n)),
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => Ok(Got::End { clean: s.bare_close_is_an_end() }),
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => Err(SILENT.into()),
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

/// An answer as it travelled: its body perhaps compressed, and whether the connection may be used again.
pub(crate) struct Raw {
    status: u16,
    body: Vec<u8>,
    gzip: bool,
    pub(crate) keep: bool,
}

impl Raw {
    /// The answer to a request that did not ask for it compressed, if it is text.
    pub(crate) fn text(self) -> Result<Answer, String> {
        let body = String::from_utf8(self.body).map_err(|_| "an answer that is not text")?;
        Ok(Answer { status: self.status, body })
    }
}

/// The request written; the final answer read whole.
pub(crate) fn exchange(s: &mut dyn Conn, request: &[u8], until: Instant, max: usize) -> Result<Raw, String> {
    s.until(until);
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
            let begun = !raw.is_empty();
            more(s, &mut raw, until, cap).map_err(|e| if begun { half(e) } else { e })?;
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
        let gzip = fields.iter().any(|(k, v)| *k == "content-encoding" && matches!(*v, "gzip" | "x-gzip"));
        let mut keep = status_line.starts_with("http/1.1") && !fields.iter().any(|(k, v)| *k == "connection" && v.contains("close"));
        let codings: Vec<&str> = fields.iter().filter(|(k, _)| *k == "transfer-encoding").flat_map(|(_, v)| v.split(',')).map(str::trim).filter(|c| !c.is_empty()).collect();
        let body = if !codings.is_empty() {
            if codings != ["chunked"] {
                return Err(format!("a transfer coding not read here: {codings:?}"));
            }
            dechunk(s, raw, head_end, until, max).map_err(half)?
        } else if !lengths.is_empty() {
            let len: usize = lengths[0].parse().map_err(|_| "a length that does not read")?;
            if lengths.iter().any(|l| *l != lengths[0]) {
                return Err("lengths that disagree".into());
            }
            if len > max {
                return Err(format!("an answer past {max} bytes"));
            }
            while raw.len() < head_end + len {
                more(s, &mut raw, until, cap).map_err(half)?;
            }
            // (words past the answer's end answer nothing that was asked: the connection is let go)
            keep &= raw.len() == head_end + len;
            raw.truncate(head_end + len);
            raw.drain(..head_end);
            raw
        } else {
            keep = false;
            // to the connection's close, which must be a clean one
            let mut chunk = [0u8; 16 << 10];
            loop {
                match read(s, &mut chunk, until).map_err(half)? {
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
        return Ok(Raw { status, body, gzip, keep });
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
    fn an_address_is_shown_without_what_may_be_a_key() {
        for (addr, as_shown) in [
            ("https://a.example/v2/KEY", "https://a.example/.."),
            ("https://a.example:8443?k=KEY", "https://a.example:8443/.."),
            ("https://me:KEY@a.example/", "https://a.example"),
            ("wss://a.example/feed", "wss://a.example/.."),
            ("[::1]:80/KEY", "[::1]:80/.."),
            ("http://127.0.0.1:8545", "http://127.0.0.1:8545"),
            ("127.0.0.1:8545", "127.0.0.1:8545"),
        ] {
            assert_eq!(shown(addr), as_shown);
        }
        // (nor does an error say it: nobody is there, or it is no address)
        let (addr, short) = ("http://127.0.0.1:1/KEY", Duration::from_secs(2));
        let said = [post(addr, "{}", short, 99).unwrap_err(), get(addr, "/x", "*/*", short, 99).unwrap_err(), Kept::new(addr).unwrap().post("{}", short, 99).unwrap_err(), parse("https://me:KEY@h/KEY").unwrap_err()];
        assert!(said.iter().all(|e| !e.contains("KEY") && e.contains("/..: ")), "{said:?}");
    }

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

    /// (Found by a review: nothing tried it.)
    #[test]
    fn a_connection_that_ends_with_its_answer_does_not_stand_for_the_next_call() {
        for (head, stands) in [("HTTP/1.1 200 so", true), ("HTTP/1.1 200 so\r\nconnection: close", false), ("HTTP/1.0 200 so", false)] {
            let mut line = InTurn::new(&serve(format!("{head}\r\ncontent-length: 2\r\n\r\n{{}}").into_bytes()));
            assert!(!line.stands() && line.post("{}", "", Duration::from_secs(5), 99).unwrap().body == "{}");
            assert_eq!(line.stands(), stands, "{head}");
        }
    }

    /// Two calls over one connection, an answer compressed; a connection the server ended between calls is made again, and so is
    /// one that is to be another.
    #[test]
    fn a_kept_connection_carries_call_after_call_and_is_made_again() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let text = "{\"result\":\"0x".to_string() + &"ab".repeat(4000) + "\"}";
        // gzip as a server writes it: a header with a name, the stream, a CRC (not looked at), the length
        let mut z = vec![0x1f, 0x8b, 8, 8, 0, 0, 0, 0, 0, 3];
        z.extend_from_slice(b"name\0");
        z.extend(miniz_oxide::deflate::compress_to_vec(text.as_bytes(), 6));
        z.extend_from_slice(&[0; 4]);
        z.extend_from_slice(&(text.len() as u32).to_le_bytes());
        assert_eq!((gunzip(&z, 1 << 20).as_deref(), gunzip(&z, 100), gunzip(&z[..z.len() - 1], 1 << 20)), (Some(text.as_bytes()), None, None));
        let packed = z.len();
        let served = std::thread::spawn(move || {
            let mut calls = Vec::new();
            for answers in [2, 2, 1] {
                let (mut s, _) = l.accept().unwrap();
                for _ in 0..answers {
                    let mut buf = [0u8; 4096];
                    let n = s.read(&mut buf).unwrap();
                    if n == 0 {
                        break;
                    }
                    calls.push(String::from_utf8_lossy(&buf[..n]).into_owned());
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n", z.len());
                    s.write_all(head.as_bytes()).unwrap();
                    s.write_all(&z).unwrap();
                }
            }
            calls
        });
        let mut k = Kept::new(&addr).unwrap();
        for i in 1..=4u64 {
            if i == 4 {
                k.anew();
                assert_eq!((k.to, k.not), (None, Some(addr.parse().unwrap())));
            }
            let a = k.post(&format!("{{\"n\":{i}}}"), Duration::from_secs(5), 1 << 20).unwrap();
            assert_eq!((a.status, a.body.as_str()), (200, text.as_str()));
            assert_eq!((k.connects, k.received, k.text), ([1, 1, 2, 3][i as usize - 1], i * packed as u64, i * text.len() as u64));
            std::thread::sleep(Duration::from_millis(30));
        }
        let calls = served.join().unwrap();
        assert!(calls.len() == 4 && calls.iter().zip(1..).all(|(c, i)| c.ends_with(&format!("{{\"n\":{i}}}")) && c.contains("accept-encoding: gzip") && !c.contains("connection: close")));
        // nobody there: an error, in time
        assert!(k.post("{}", Duration::from_millis(500), 1 << 20).is_err());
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

    /// Error pages of common servers name the path that was asked for, and with many providers the path is the key.
    #[test]
    fn what_a_server_says_is_shown_without_the_path_it_was_asked_at() {
        let key = "0123456789abcdef0123456789abcdef";
        let at = format!("https://gw.example/v2/{key}");
        for (said, shown) in [
            (format!("{{\"status\":500,\"path\":\"/v2/{key}\"}}"), "{\"status\":500,\"path\":\"..\"}"),
            (format!("<pre>Cannot POST /v2/{key}/more</pre>"), "<pre>Cannot POST ../more</pre>"),
            (format!("the key {key} is over its limit"), "the key .. is over its limit"),
            ("over the limit of /v1 and v2".into(), "over the limit of /v1 and v2"),
        ] {
            assert_eq!(words(&at, &said, 200), shown);
        }
        // (one that what is shown would have ended in; and an address with nothing to keep back)
        assert_eq!(words(&at, &format!("{} {key}", "x".repeat(189)), 200), format!("{} ..", "x".repeat(189)));
        let at = format!("https://gw.example?key={key}&x=1");
        assert_eq!(words(&at, &format!("GET /?key={key}&x=1, by {key}"), 200), "GET /.., by ..");
        assert_eq!(words("https://gw.example/", "GET / and more", 9), "GET / and");
    }

    /// A server of two addresses, the first of which swallows what is sent to it: the second gets its time, and the next
    /// call begins with it.
    #[test]
    fn an_address_that_swallows_everything_does_not_take_the_others_time() {
        let (dead, well) = (TcpListener::bind("127.0.0.1:0").unwrap(), TcpListener::bind("127.0.0.1:0").unwrap());
        let all = [dead.local_addr().unwrap(), well.local_addr().unwrap()];
        let t = Instant::now();
        let got = first_of(&all, t + Duration::from_secs(8), |to, by| {
            if *to == all[1] {
                return Ok(by);
            }
            std::thread::sleep(Duration::from_millis(50));
            assert!((Duration::from_millis(3900)..Duration::from_millis(4100)).contains(&(by - t)), "half of it");
            Err("silent".into())
        });
        assert_eq!(got.map(|(by, to)| (by, to)), Ok((t + Duration::from_secs(8), all[1])));
        // (the shares: never under two seconds, never past the end; nobody left: an error)
        let part = |ms: u64, others: usize| share(Instant::now() + Duration::from_millis(ms), others).saturating_duration_since(Instant::now()).as_millis().div_ceil(100);
        assert_eq!([part(10_000, 0), part(9000, 2), part(4000, 7), part(1000, 3)], [100, 30, 20, 10]);
        assert!(first_of(&[], t, |_, _| Ok(())).is_err());
        // one kept: its address took the connection and said nothing, so it is not begun with again
        let mut k = Kept::new(&all[0].to_string()).unwrap();
        assert!(k.post("{}", Duration::from_millis(300), 100).is_err());
        assert_eq!((k.to, k.not), (None, Some(all[0])));
        let end = Instant::now() + Duration::from_secs(1);
        assert_eq!(reach(&k.url, end, &mut k.not).map(|x| x.1), Ok(all[0]), "(the only one it has)");
        // one that takes no connection is remembered too: the next call begins behind it
        drop(dead);
        assert!(k.post("{}", Duration::from_millis(300), 100).is_err());
        k.not = None;
        assert!(reach(&k.url, Instant::now() + Duration::from_secs(1), &mut k.not).is_err());
        assert_eq!(k.not, Some(all[0]));
    }

    /// One that says a byte now and then: whatever it says by TLS's own records or in the open, it is left in time.
    #[test]
    fn a_server_that_gives_a_byte_at_a_time_is_left_at_the_deadline() {
        for (scheme, words) in [("http://", b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n".to_vec()), ("https://", vec![0x16, 3, 3, 0x3f, 0xff, 2])] {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = format!("{scheme}localhost:{}", l.local_addr().unwrap().port());
            let served = std::thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                for b in words.iter().chain(&[0; 200]) {
                    if s.write_all(&[*b]).is_err() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            });
            let t = Instant::now();
            // (`localhost` may be an address nobody listens at first, and then this one)
            let e = post(&addr, "{}", Duration::from_millis(800), 1 << 20).unwrap_err();
            // (one that has begun to answer said something: it is not told as silent)
            assert!(e.ends_with(if scheme == "http://" { HALF } else { "timed out" }), "{e}");
            assert!(t.elapsed() < Duration::from_millis(1500), "{:?}", t.elapsed());
            served.join().unwrap();
        }
    }
}
