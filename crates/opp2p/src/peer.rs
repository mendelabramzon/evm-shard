// From cochain at 815eec8 (crates/opp2p/src/peer.rs): evm-shard's own copy, so that it builds alone. Kept in step by hand.
// Not in cochain's yet (2026-12-24): numbers that never end, the bound of all streams together, buffers walked and not moved
// at every step, one deadline for the handshake and one for every write, pings of a ping's size, news looked for at every
// frame (a peer that never stops talking is left for telling nothing, too), `Sink::news` and
// `Sink::enough`; and for peers that call: `serve`'s `who` may send one away, `Sink::came`, `mesh`, `grafted`, `pruned`,
// `announce`, and the peer's window on our gossip stream. And: messages of topics that nobody subscribed to are passed over,
// `Sink::enough` is asked after each message, `Sink::idle`, small answers go together, no room is kept for what has gone, a
// peer's own words are cut short, and one that was told no is not asked for its mesh itself before the time that it was given.
//! One connection to one peer of an OP Stack chain's network, from the TCP connection to its end: multistream-select
//! (`/noise`), the Noise handshake (our libp2p identity signed over the Noise key; the peer's checked against the key
//! its node record names), multistream-select again (`/yamux/1.0.0`), and then yamux's streams. Both ways: `run`
//! dials (multistream's and Noise's initiator, yamux's client: our streams odd), `serve` takes a peer that dialled us
//! (their responder, yamux's server: our streams even; the peer is whoever it proves to be) --
//!
//! * ours (stream 1, or 2 when serving): `/meshsub/1.1.0`, one RPC that subscribes to the blocks topics and asks to be in
//!   each one's mesh, and later the ids we want of those a peer only announced (IHAVE -> IWANT), and what the owner of the
//!   session passes on, no more of it than the peer's window has room for;
//! * the peer's: its own gossipsub stream (its RPCs: the messages, the announcements), `/ipfs/id/1.0.0` (who we
//!   are: answered and closed), `/ipfs/ping/1.0.0` (echoed); anything else is answered `na`.
//!
//! Nothing is published here of itself, and nothing passed on but what the session's owner gives (`Sink::outbox`, `announce`,
//! `wanted`). One blocking thread a connection; nothing a peer sends makes this side hold more than one message
//! (`Me::max_msg`) and a few streams' windows, all its streams together.

use crate::noise::{Cipher, Handshake, MAX_PLAIN};
use crate::wire::*;
use secp256k1::{Message, PublicKey, Secp256k1, SecretKey};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

/// Who this side is.
pub struct Me<'a> {
    pub key: &'a SecretKey,
    pub agent: &'a str,
    /// The topics subscribed to, asking to be in each one's mesh.
    pub topics: &'a [String],
    /// Topics subscribed to without asking to be in their mesh: their messages come when asked for (IHAVE -> IWANT),
    /// and there is no duty to pass them on.
    pub lazy: &'a [String],
    /// The largest message taken (its compressed and its uncompressed size).
    pub max_msg: usize,
    /// A peer that tells nothing new for this long is left, its slot given to another: no message of a topic, no
    /// announcement of one already held, no answer to an ask (pings answered are no news).
    pub no_news: Duration,
    /// A message's id, by the network's own rule: (topic, data as it travelled, the largest message taken).
    pub msg_id: fn(&[u8], &[u8], usize) -> [u8; 20],
    /// The request/response protocols answered (as multistream-select names them).
    pub serve: &'a [&'a str],
    /// The longest a read waits when nothing comes: the pace at which messages to pass on leave.
    pub tick: Duration,
    /// The stream multiplexers spoken, in our order of preference (`/yamux/1.0.0`, `/mplex/6.7.0`).
    pub muxers: &'a [&'a str],
}

/// Both multiplexers libp2p's Ethereum and OP Stack nodes speak: yamux first (the consensus spec's MAY, preferred
/// where both are), mplex (its MUST).
pub const MUXERS: [&str; 2] = [YAMUX, MPLEX];
const YAMUX: &str = "/yamux/1.0.0";
const MPLEX: &str = "/mplex/6.7.0";
/// mplex: a frame's message is a mebibyte at the most; the flags of its header.
const MPLEX_MAX: usize = 1 << 20;
const MP_NEW: u64 = 0;
const MP_MSG_R: u64 = 1;
const MP_MSG_I: u64 = 2;
const MP_CLOSE_R: u64 = 3;
const MP_CLOSE_I: u64 = 4;
const MP_RESET_R: u64 = 5;
const MP_RESET_I: u64 = 6;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mux {
    Yamux,
    /// mplex: a stream is its id and which side opened it -- ours have even keys (2 x id), the peer's odd.
    Mplex,
}

/// One frame of either multiplexer, as the session takes it.
struct Frame {
    stream: u32,
    open: bool,
    data: Vec<u8>,
    fin: bool,
    rst: bool,
    /// A yamux ping: its value, and whether it asks for an answer.
    ping: Option<(u32, bool)>,
    /// How much more the peer takes on the stream (yamux).
    window: u32,
    goaway: bool,
}

impl<'a> Me<'a> {
    /// A listener of an OP Stack chain's gossip: its message ids, no requests answered, a second's tick.
    pub fn op(key: &'a SecretKey, agent: &'a str, topics: &'a [String], max_msg: usize, no_news: Duration) -> Me<'a> {
        Me { key, agent, topics, lazy: &[], max_msg, no_news, msg_id: op_id, serve: &[], tick: Duration::from_secs(1), muxers: &MUXERS }
    }
}

/// What a connection tells its owner, and asks of it.
pub trait Sink {
    /// Whether a message of this id is already known (from this peer or another).
    fn seen(&mut self, id: &[u8; 20]) -> bool;
    /// A message: its id, its topic and its data (as it travelled: compressed). Called once an id.
    fn message(&mut self, id: &[u8; 20], topic: &[u8], data: &[u8]);
    /// Whether to be told of this message now (known by then, whoever brought it) is news worth a peer's place; `whole`: the
    /// message came, and not its id alone.
    fn news(&mut self, _id: &[u8; 20], _whole: bool) -> bool {
        true
    }
    /// It told no news for `Me::no_news`: whether it is to be left for that. (No: it is given as long again.)
    fn idle(&mut self) -> bool {
        true
    }
    /// Why this peer is to be left, if it is: it has told enough of what is nobody's, say.
    fn enough(&self) -> Option<&'static str> {
        None
    }
    /// So many bytes came of this peer, whatever they are.
    fn came(&mut self, _bytes: usize) {}
    /// Whether to ask this peer now to have us in its mesh: asked when the session is ready, and again and again while we are
    /// not in it.
    fn mesh(&mut self) -> bool {
        true
    }
    /// The peer has us in its mesh of this topic from now on, if that is well with us (no: it is told so, and sends us what
    /// it announces and we ask for).
    fn grafted(&mut self, _topic: &[u8]) -> bool {
        true
    }
    /// The peer has taken us out of its mesh of this topic.
    fn pruned(&mut self, _topic: &[u8]) {}
    /// Once, when the connection is ready (the peer took our subscription).
    fn ready(&mut self) {}
    /// The peer subscribed to a topic (true), or left it.
    fn subscribed(&mut self, _topic: &[u8], _on: bool) {}
    /// The peer has a message of this id, it says (IHAVE): whether it is known.
    fn announced(&mut self, id: &[u8; 20]) -> bool {
        self.seen(id)
    }
    /// Whether to ask this peer for a message it announced and we do not hold (false: another peer was asked lately).
    fn ask(&mut self, _id: &[u8; 20]) -> bool {
        true
    }
    /// Messages to pass on to this peer, (topic, data): asked once a tick, but not while it has not taken what went before.
    fn outbox(&mut self) -> Vec<(Vec<u8>, Vec<u8>)> {
        Vec::new()
    }
    /// Messages to tell this peer of, by their ids: (topic, ids). Asked as often as `outbox`. (What is announced and not given
    /// when it is asked for counts against us.)
    fn announce(&mut self) -> Vec<(Vec<u8>, Vec<[u8; 20]>)> {
        Vec::new()
    }
    /// A message the peer asks for by its id (IWANT), if it is still held: (topic, data).
    fn wanted(&mut self, _id: &[u8; 20]) -> Option<(Vec<u8>, Vec<u8>)> {
        None
    }
    /// A request of the peer's (`protocol`, one of `Me::serve`; its bytes, read until it half-closed the stream): the
    /// bytes to answer with before closing ours (None: the stream is reset).
    fn request(&mut self, _protocol: &str, _req: &[u8]) -> Option<Vec<u8>> {
        None
    }
    /// The requests to make as the session begins: (protocol, bytes).
    fn hello(&mut self) -> Vec<(String, Vec<u8>)> {
        Vec::new()
    }
    /// The answer to one of our requests, as it came until the peer closed the stream (empty: refused or reset).
    fn response(&mut self, _protocol: &str, _resp: &[u8]) {}
}

#[derive(Debug, PartialEq, Eq)]
pub enum End {
    Io(String),
    /// The peer would not speak what this side needs (`/noise`, `/yamux`, gossipsub), or proved another identity.
    Refused(String),
    Protocol(&'static str),
    /// Nothing for too long.
    Silent,
    /// Pings answered, and nothing of the topics for `Me::no_news`: a peer that never took our subscription, or took
    /// us out of its mesh and gossips nothing to us.
    Idle,
    GoAway,
    Deadline,
}

/// Why one is left whose address another node answers at than its record names.
pub const ANOTHER: &str = "another identity than its record's";

/// A peer's own words, short, and nothing in them that a terminal would take for an order: they are counted and printed.
fn words(line: &str) -> String {
    line.chars().take(40).map(|c| if c.is_ascii_graphic() || c == ' ' { c } else { '?' }).collect()
}

fn io_end(e: io::Error) -> End {
    // (what this side has to say of it, where it does; else the kind: there are few of both, and they are counted by name. That it
    // "would block" is how a socket says that its time is up)
    let kind = if e.kind() == io::ErrorKind::WouldBlock { io::ErrorKind::TimedOut } else { e.kind() };
    End::Io(e.get_ref().map_or_else(|| kind.to_string(), |own| own.to_string()))
}

const ACCEPT: [&str; 5] = ["/meshsub/1.1.0", "/meshsub/1.0.0", "/meshsub/1.2.0", "/ipfs/id/1.0.0", "/ipfs/ping/1.0.0"];
const OURS: [&str; 2] = ["/meshsub/1.1.0", "/meshsub/1.0.0"];
const QUIET: Duration = Duration::from_secs(45);
/// Everything up to the open channel, from the connection on.
const HANDSHAKE: Duration = Duration::from_secs(10);
/// Everything of one write, and a second more for every 100 KB of it: a peer that reads a little now and then holds this
/// side no longer.
const WRITING: Duration = Duration::from_secs(10);
/// Lines of multistream-select on one stream at the most, whoever says them, and in a call before its multiplexer is taken; and bytes
/// of pings not echoed yet (a ping is 32, and waits for its echo).
const LINES: u32 = 12;
const PINGS: usize = 1 << 10;
const PING_EVERY: Duration = Duration::from_secs(15);
/// Of the messages a peer asks for so many bytes go at once (the rest when it has taken them); and how long, in seconds, a peer
/// that asked to have us in its mesh and was told no is to wait (gossipsub's minute).
const AT_ONCE: usize = 1 << 20;
const NOT_NOW: u64 = 60;
/// Of what waits for the peer's window so much goes at once, if that is not all (it may open it by a byte at a time); after a read
/// that brought less than so many bytes the next one waits a moment; and what is read is given no more room than this, or twice what
/// it is.
const PIECE: usize = 16 << 10;
const LITTLE: usize = 256;
const MOMENT: Duration = Duration::from_millis(1);
const ROOM: usize = 64 << 10;

/// The encrypted channel after the handshake: Noise messages of two bytes of length each.
struct Chan {
    s: TcpStream,
    send: Cipher,
    recv: Cipher,
    raw: Vec<u8>,
    /// Bytes decrypted, and how many of them are taken (they go when more is read).
    plain: Vec<u8>,
    taken: usize,
    /// Bytes read since the last time that was asked; and whether the last read brought hardly any.
    came: usize,
    little: bool,
    /// What is to go: together, before more is read. (To a thousand small questions there are a thousand small answers, and each on
    /// its own would cost more than it cost the peer to ask.)
    held: Vec<u8>,
}

impl Chan {
    fn new(s: TcpStream, send: Cipher, recv: Cipher) -> Chan {
        Chan { s, send, recv, raw: Vec::new(), plain: Vec::new(), taken: 0, came: 0, little: false, held: Vec::new() }
    }

    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.held.extend_from_slice(data);
        if self.held.len() < MAX_PLAIN { Ok(()) } else { self.send() }
    }

    fn send(&mut self) -> io::Result<()> {
        if self.held.is_empty() {
            return Ok(());
        }
        let data = std::mem::take(&mut self.held);
        let mut out = Vec::with_capacity(data.len() + 32);
        for chunk in data.chunks(MAX_PLAIN) {
            let c = self.send.encrypt(&[], chunk);
            out.extend_from_slice(&(c.len() as u16).to_be_bytes());
            out.extend_from_slice(&c);
        }
        let until = Instant::now() + WRITING + Duration::from_millis(out.len() as u64 / 100);
        Until(&mut self.s, until).write_all(&out)
    }

    /// Reads what there is (one read, waiting at most until `until`), once all that was written has gone, and decrypts every whole
    /// message. Ok(false): the wait ended with nothing new.
    fn fill(&mut self, until: Instant) -> io::Result<bool> {
        self.send()?;
        // (who sends a byte at a time does not make this side go round for each)
        if std::mem::take(&mut self.little) {
            std::thread::sleep(MOMENT);
        }
        self.plain.drain(..std::mem::take(&mut self.taken));
        spare(&mut self.plain);
        let wait = until.saturating_duration_since(Instant::now()).max(Duration::from_millis(5));
        self.s.set_read_timeout(Some(wait))?;
        let mut chunk = [0u8; 64 << 10];
        let n = match self.s.read(&mut chunk) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => n,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => return Ok(false),
            Err(e) => return Err(e),
        };
        (self.came, self.little) = (self.came + n, n < LITTLE);
        self.raw.extend_from_slice(&chunk[..n]);
        let mut at = 0;
        while self.raw.len() - at >= 2 {
            let len = u16::from_be_bytes([self.raw[at], self.raw[at + 1]]) as usize;
            if self.raw.len() - at - 2 < len {
                break;
            }
            let p = self.recv.decrypt(&[], &self.raw[at + 2..at + 2 + len]).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "a Noise message does not open"))?;
            self.plain.extend_from_slice(&p);
            at += 2 + len;
        }
        self.raw.drain(..at);
        Ok(true)
    }
}

/// The room of what has gone is given back: else a peer could have a whole message's room kept for it in each of its streams.
fn spare(b: &mut Vec<u8>) {
    if b.capacity() > ROOM && b.len() < b.capacity() / 2 {
        b.shrink_to(b.len().max(ROOM / 4));
    }
}

/// A socket whose reads and writes all end by one time, however few bytes each brings or takes.
struct Until<'a>(&'a mut TcpStream, Instant);

impl Until<'_> {
    fn left(&self) -> io::Result<Duration> {
        let left = self.1.saturating_duration_since(Instant::now());
        if left < Duration::from_millis(1) { Err(io::ErrorKind::TimedOut.into()) } else { Ok(left) }
    }
}

impl Read for Until<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.0.set_read_timeout(Some(self.left()?))?;
        self.0.read(b)
    }
}

impl Write for Until<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.set_write_timeout(Some(self.left()?))?;
        self.0.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

fn read_frame(s: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 2];
    s.read_exact(&mut len)?;
    let mut m = vec![0u8; u16::from_be_bytes(len) as usize];
    s.read_exact(&mut m)?;
    Ok(m)
}

fn write_frame(s: &mut TcpStream, m: &[u8]) -> io::Result<()> {
    let mut o = (m.len() as u16).to_be_bytes().to_vec();
    o.extend_from_slice(m);
    s.write_all(&o)
}

/// Lines of multistream-select read from a plain stream (before the channel is secure), `n` of them.
fn mss_read_plain(s: &mut impl Read, n: usize) -> io::Result<Vec<String>> {
    let (mut buf, mut out, mut byte) = (Vec::new(), Vec::new(), [0u8; 1]);
    while out.len() < n {
        s.read_exact(&mut byte)?;
        buf.push(byte[0]);
        match mss_take(&buf) {
            None => {
                if buf.len() > 1100 {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "a line over 1 kB"));
                }
            }
            Some(Ok((line, _))) => {
                out.push(line);
                buf.clear();
            }
            Some(Err(())) => return Err(io::Error::new(io::ErrorKind::InvalidData, "not a multistream line")),
        }
    }
    Ok(out)
}

/// The libp2p peer behind a connection: its identity key, from the Noise payload, checked against its signature.
fn check_identity(payload: &[u8], remote_static: &[u8; 32]) -> Option<[u8; 33]> {
    let key = payload_identity(payload)?;
    let sig = fields(payload)?.into_iter().find_map(|f| if let Field::Bytes(2, s) = f { Some(s) } else { None })?;
    let mut msg = b"noise-libp2p-static-key:".to_vec();
    msg.extend_from_slice(remote_static);
    let digest: [u8; 32] = Sha256::digest(&msg).into();
    let pk = PublicKey::from_slice(&key).ok()?;
    let sig = secp256k1::ecdsa::Signature::from_der(sig).ok()?;
    Secp256k1::verification_only().verify_ecdsa(&Message::from_digest(digest), &sig, &pk).ok()?;
    Some(key)
}

#[derive(PartialEq, Eq)]
enum Proto {
    Negotiating,
    Gossip,
    Ping,
    /// A request of the peer's, read until it half-closes the stream.
    Req(String),
    /// A request of ours: its protocol, its bytes (sent once the peer takes the protocol), whether it was taken.
    Out(String, Vec<u8>, bool),
    Closed,
}

struct Stream {
    buf: Vec<u8>,
    proto: Proto,
    said_header: bool,
    consumed: u32,
    /// Protocols the peer proposed on it so far.
    lines: u32,
}

struct Session<'a> {
    c: Chan,
    mux: Mux,
    me: &'a Me<'a>,
    identity: Vec<u8>,
    streams: HashMap<u32, Stream>,
    /// Our gossipsub stream: its id (1 when we dialled, 2 when we were dialled), which proposal is out, and whether the
    /// peer took it.
    ours: u32,
    ours_try: usize,
    ours_open: bool,
    ours_buf: Vec<u8>,
    ours_lines: u32,
    /// What waits to go on it, how much of it the peer's window has room for (yamux), and when some of it last went.
    out: Vec<u8>,
    room: u64,
    moved: Instant,
    /// The id of the next stream we open (ours are odd when we dialled, even when we were dialled).
    next_out: u32,
    wanted: HashSet<[u8; 20]>,
    iwant: Vec<Vec<u8>>,
    /// Ids the peer asked us for (IWANT), to be answered.
    asked: VecDeque<[u8; 20]>,
    /// Whether the peer was asked to have us in its mesh, or asked itself, and has not taken us out since; and the topics it
    /// asked for and is to be told no.
    meshed: bool,
    refused: Vec<Vec<u8>>,
    pub pruned: u32,
    /// When the peer last told something of the topics (a message, or an announcement of one held already).
    news: Instant,
    /// When to ask again to be in the mesh, after a PRUNE (its backoff, a minute at the least, and a second more).
    regraft_at: Option<Instant>,
}

impl Session<'_> {
    fn frame(&mut self, ty: u8, flags: u16, stream: u32, len: u32, data: &[u8]) -> io::Result<()> {
        let mut o = Vec::with_capacity(12 + data.len());
        y_frame(&mut o, ty, flags, stream, len, data);
        self.c.write(&o)
    }

    /// Data on a stream; SYN opens it, FIN closes our side (either multiplexer).
    fn data(&mut self, stream: u32, flags: u16, data: &[u8]) -> io::Result<()> {
        match self.mux {
            Mux::Yamux => {
                if stream == self.ours {
                    self.room = self.room.saturating_sub(data.len() as u64);
                }
                self.frame(Y_DATA, flags, stream, data.len() as u32, data)
            }
            Mux::Mplex => {
                let (id, ours) = ((stream / 2) as u64, stream % 2 == 0);
                let mut o = Vec::with_capacity(data.len() + 24);
                if flags & SYN != 0 {
                    mplex_frame(&mut o, id, MP_NEW, id.to_string().as_bytes());
                }
                for chunk in data.chunks(MPLEX_MAX) {
                    mplex_frame(&mut o, id, if ours { MP_MSG_I } else { MP_MSG_R }, chunk);
                }
                if flags & FIN != 0 {
                    mplex_frame(&mut o, id, if ours { MP_CLOSE_I } else { MP_CLOSE_R }, &[]);
                }
                if o.is_empty() {
                    return Ok(());
                }
                self.c.write(&o)
            }
        }
    }

    fn reset(&mut self, stream: u32) -> io::Result<()> {
        match self.mux {
            Mux::Yamux => self.frame(Y_WINDOW, RST, stream, 0, &[]),
            Mux::Mplex => {
                let mut o = Vec::new();
                mplex_frame(&mut o, (stream / 2) as u64, if stream % 2 == 0 { MP_RESET_I } else { MP_RESET_R }, &[]);
                self.c.write(&o)
            }
        }
    }

    /// A stream the peer opened, taken (yamux answers with an ACK; mplex says nothing).
    fn accept_stream(&mut self, stream: u32) -> io::Result<()> {
        match self.mux {
            Mux::Yamux => self.frame(Y_WINDOW, ACK, stream, 0, &[]),
            Mux::Mplex => Ok(()),
        }
    }

    /// More of a stream's window granted (yamux; mplex has no flow control).
    fn grant(&mut self, stream: u32, n: u32) -> io::Result<()> {
        match self.mux {
            Mux::Yamux => self.frame(Y_WINDOW, 0, stream, n, &[]),
            Mux::Mplex => Ok(()),
        }
    }

    fn ping(&mut self, n: u32) -> io::Result<()> {
        match self.mux {
            Mux::Yamux => self.frame(Y_PING, SYN, 0, n, &[]),
            Mux::Mplex => Ok(()),
        }
    }

    fn goaway(&mut self) {
        if self.mux == Mux::Yamux {
            let _ = self.frame(Y_GOAWAY, 0, 0, 0, &[]);
        }
        let _ = self.c.send();
    }

    /// Whether it told no news for so long that it is left for that: a slot held by a peer that tells nothing is a slot another
    /// peer could fill.
    fn idle(&mut self, sink: &mut dyn Sink) -> bool {
        if self.news.elapsed() <= self.me.no_news {
            return false;
        }
        if sink.idle() {
            self.goaway();
            return true;
        }
        self.news = Instant::now();
        false
    }

    /// The next whole frame already read, in either multiplexer's format (None: not whole yet).
    fn take_frame(&mut self) -> Result<Option<Frame>, End> {
        let p = &self.c.plain[self.c.taken..];
        match self.mux {
            Mux::Yamux => {
                if p.len() < 12 {
                    return Ok(None);
                }
                let h = y_head(p[..12].try_into().unwrap()).ok_or(End::Protocol("not a yamux frame"))?;
                let body = if h.ty == Y_DATA { h.len as usize } else { 0 };
                if body > (WINDOW as usize) * 4 {
                    return Err(End::Protocol("a yamux frame larger than the window"));
                }
                if p.len() < 12 + body {
                    return Ok(None);
                }
                let data = p[12..12 + body].to_vec();
                self.c.taken += 12 + body;
                Ok(Some(Frame {
                    stream: h.stream,
                    open: h.flags & SYN != 0,
                    data,
                    fin: h.flags & FIN != 0,
                    rst: h.flags & RST != 0,
                    ping: (h.ty == Y_PING).then_some((h.len, h.flags & SYN != 0)),
                    window: if h.ty == Y_WINDOW { h.len } else { 0 },
                    goaway: h.ty == Y_GOAWAY,
                }))
            }
            Mux::Mplex => {
                let cut = |b: &[u8]| if endless(b) { Err(End::Protocol("a number longer than ten bytes")) } else { Ok(None) };
                let Some((head, n1)) = varint(p) else { return cut(p) };
                let Some((len, n2)) = varint(&p[n1..]) else { return cut(&p[n1..]) };
                if len as usize > MPLEX_MAX + 64 {
                    return Err(End::Protocol("an mplex frame over a mebibyte"));
                }
                let at = n1 + n2;
                if p.len() < at + len as usize {
                    return Ok(None);
                }
                let data = p[at..at + len as usize].to_vec();
                self.c.taken += at + len as usize;
                let (id, flag) = (head >> 3, head & 7);
                if id > (u32::MAX / 2) as u64 {
                    return Err(End::Protocol("an mplex stream id out of range"));
                }
                // a frame from the side that opened the stream names the peer's stream (odd key); the other, ours
                let theirs = matches!(flag, MP_NEW | MP_MSG_I | MP_CLOSE_I | MP_RESET_I);
                let stream = (id as u32) * 2 + theirs as u32;
                let f = |open, data, fin, rst| Frame { stream, open, data, fin, rst, ping: None, window: 0, goaway: false };
                Ok(Some(match flag {
                    MP_NEW => f(true, Vec::new(), false, false),
                    MP_MSG_R | MP_MSG_I => f(false, data, false, false),
                    MP_CLOSE_R | MP_CLOSE_I => f(false, Vec::new(), true, false),
                    MP_RESET_R | MP_RESET_I => f(false, Vec::new(), false, true),
                    _ => return Err(End::Protocol("an mplex frame of no known kind")),
                }))
            }
        }
    }

    /// One RPC on our gossipsub stream, or as much of it as the peer has room for now.
    fn rpc(&mut self, rpc: &[u8]) -> io::Result<()> {
        if self.out.is_empty() {
            self.moved = Instant::now();
        }
        put_varint(&mut self.out, rpc.len() as u64);
        self.out.extend_from_slice(rpc);
        self.flush()
    }

    /// What waits on our gossipsub stream goes, as far as the peer's window is open (mplex has none), and not by the crumb.
    fn flush(&mut self) -> io::Result<()> {
        let n = if self.mux == Mux::Yamux { self.out.len().min(self.room as usize) } else { self.out.len() };
        if n == 0 || n < self.out.len().min(PIECE) {
            return Ok(());
        }
        let rest = self.out.split_off(n);
        let now = std::mem::replace(&mut self.out, rest);
        self.moved = Instant::now();
        self.data(self.ours, 0, &now)
    }

    fn propose_ours(&mut self) -> io::Result<()> {
        let mut o = Vec::new();
        if self.ours_try == 0 {
            mss_line(&mut o, MSS);
        }
        mss_line(&mut o, OURS[self.ours_try]);
        let flags = if self.ours_try == 0 { SYN } else { 0 };
        self.data(self.ours, flags, &o)
    }

    /// What came on our own stream: the answers to our proposals.
    fn on_ours(&mut self, sink: &mut dyn Sink) -> Result<(), End> {
        while !self.ours_open {
            let Some(r) = mss_take(&self.ours_buf) else { return Ok(()) };
            let (line, used) = r.map_err(|_| End::Protocol("not a multistream line on our stream"))?;
            self.ours_buf.drain(..used);
            self.ours_lines += 1;
            if self.ours_lines > LINES {
                return Err(End::Protocol("many words on our stream and no answer"));
            }
            if line == MSS {
                continue;
            }
            if line == OURS[self.ours_try] {
                self.ours_open = true;
                self.meshed = sink.mesh();
                let all: Vec<String>;
                let (mesh, lazy) = if self.meshed {
                    (self.me.topics, self.me.lazy)
                } else {
                    all = self.me.topics.iter().chain(self.me.lazy).cloned().collect();
                    (&[][..], &all[..])
                };
                self.rpc(&rpc_subscribe_lazy(mesh, lazy)).map_err(io_end)?;
                sink.ready();
            } else if line == "na" && self.ours_try + 1 < OURS.len() {
                self.ours_try += 1;
                self.propose_ours().map_err(io_end)?;
            } else {
                return Err(End::Refused(format!("gossipsub ({})", words(&line))));
            }
        }
        self.ours_buf.clear(); // (a peer says nothing on a stream it reads)
        Ok(())
    }

    /// Opens a stream of ours for a request: the protocol proposed, the request sent once it is taken.
    fn open(&mut self, protocol: String, req: Vec<u8>) -> io::Result<()> {
        let id = self.next_out;
        self.next_out += 2;
        let mut o = Vec::new();
        mss_line(&mut o, MSS);
        mss_line(&mut o, &protocol);
        self.data(id, SYN, &o)?;
        self.streams.insert(id, Stream { buf: Vec::new(), proto: Proto::Out(protocol, req, false), said_header: true, consumed: 0, lines: 0 });
        Ok(())
    }

    /// What came on a stream other than our gossipsub one (`flags`: the frame's, FIN and RST told).
    fn on_stream(&mut self, id: u32, flags: u16, sink: &mut dyn Sink) -> Result<(), End> {
        let Some(mut st) = self.streams.remove(&id) else { return Ok(()) };
        let r = self.drive(id, &mut st, flags, sink);
        if st.proto != Proto::Closed {
            self.streams.insert(id, st);
        }
        r
    }

    fn drive(&mut self, id: u32, st: &mut Stream, flags: u16, sink: &mut dyn Sink) -> Result<(), End> {
        let (fin, rst) = (flags & FIN != 0, flags & RST != 0);
        loop {
            match &mut st.proto {
                Proto::Closed => return Ok(()),
                Proto::Req(protocol) => {
                    if rst {
                        st.proto = Proto::Closed;
                    } else if fin {
                        // the request is whole: answered, and our side closed
                        match sink.request(protocol, &st.buf) {
                            Some(answer) => self.data(id, FIN, &answer).map_err(io_end)?,
                            None => self.reset(id).map_err(io_end)?,
                        }
                        st.proto = Proto::Closed;
                    }
                    return Ok(());
                }
                Proto::Out(protocol, req, taken) => {
                    if !*taken {
                        match mss_take(&st.buf) {
                            Some(Ok((line, used))) => {
                                st.buf.drain(..used);
                                // (its greeting too: each is taken off the front of all that came after it)
                                st.lines += 1;
                                if st.lines > LINES {
                                    return Err(End::Protocol("many words on a stream of ours and no answer"));
                                }
                                if line == MSS {
                                    continue;
                                }
                                if line == *protocol {
                                    *taken = true;
                                    let req = std::mem::take(req);
                                    self.data(id, FIN, &req).map_err(io_end)?;
                                    continue;
                                }
                                // refused
                                sink.response(protocol, &[]);
                                let _ = self.reset(id);
                                st.proto = Proto::Closed;
                                return Ok(());
                            }
                            Some(Err(())) => return Err(End::Protocol("not a multistream line on a stream of ours")),
                            None => {}
                        }
                    }
                    if rst || fin {
                        let answer = if *taken && !rst { std::mem::take(&mut st.buf) } else { Vec::new() };
                        sink.response(protocol, &answer);
                        st.proto = Proto::Closed;
                    }
                    return Ok(());
                }
                Proto::Negotiating => {
                    let Some(r) = mss_take(&st.buf) else { return Ok(()) };
                    let (line, used) = r.map_err(|_| End::Protocol("not a multistream line"))?;
                    st.buf.drain(..used);
                    st.lines += 1;
                    if st.lines > LINES {
                        return Err(End::Protocol("a stream that is all proposals"));
                    }
                    if line == MSS {
                        continue;
                    }
                    let mut o = Vec::new();
                    if !st.said_header {
                        mss_line(&mut o, MSS);
                        st.said_header = true;
                    }
                    let served = self.me.serve.contains(&line.as_str());
                    if !ACCEPT.contains(&line.as_str()) && !served {
                        mss_line(&mut o, "na");
                        self.data(id, 0, &o).map_err(io_end)?;
                        continue;
                    }
                    if served {
                        mss_line(&mut o, &line);
                        self.data(id, 0, &o).map_err(io_end)?;
                        st.proto = Proto::Req(line);
                        continue;
                    }
                    mss_line(&mut o, &line);
                    if line == "/ipfs/id/1.0.0" {
                        // who we are, and the stream is done
                        // (what we speak: libp2p's protocols, and the requests we answer)
                        let protocols: Vec<&str> = ACCEPT.iter().copied().chain(self.me.serve.iter().copied()).collect();
                        let msg = identify(&self.identity, self.me.agent, &protocols);
                        put_varint(&mut o, msg.len() as u64);
                        o.extend_from_slice(&msg);
                        self.data(id, FIN, &o).map_err(io_end)?;
                        st.proto = Proto::Closed;
                        return Ok(());
                    }
                    self.data(id, 0, &o).map_err(io_end)?;
                    st.proto = if line.starts_with("/ipfs/ping/") { Proto::Ping } else { Proto::Gossip };
                }
                Proto::Ping => {
                    if st.buf.len() > PINGS {
                        return Err(End::Protocol("pings by the kilobyte"));
                    }
                    let echo: Vec<u8> = st.buf.drain(..st.buf.len() / 32 * 32).collect();
                    if !echo.is_empty() {
                        self.data(id, 0, &echo).map_err(io_end)?;
                    }
                    return Ok(());
                }
                Proto::Gossip => {
                    // (what is taken goes off the buffer once, at the end: not at every RPC, of which a byte can be one)
                    let mut taken = 0;
                    loop {
                        let rest = &st.buf[taken..];
                        let Some((len, n)) = varint(rest) else {
                            if endless(rest) {
                                return Err(End::Protocol("a number longer than ten bytes"));
                            }
                            st.buf.drain(..taken);
                            return Ok(());
                        };
                        if len as usize > self.me.max_msg + 4096 {
                            return Err(End::Protocol("an RPC larger than a listener takes"));
                        }
                        let end = n + len as usize;
                        if rest.len() < end {
                            st.buf.drain(..taken);
                            return Ok(());
                        }
                        let rpc = &rest[n..end];
                        taken += end;
                        let r = rpc_read(rpc).ok_or(End::Protocol("an RPC does not read"))?;
                        for (on, topic) in r.subs {
                            sink.subscribed(topic, on);
                        }
                        for (topic, data) in r.publish {
                            // (one of a topic that nobody here subscribed to is nobody's, whatever it carries)
                            if data.len() > self.me.max_msg || !self.me.topics.iter().chain(self.me.lazy).any(|x| x.as_bytes() == topic) {
                                continue;
                            }
                            let mid = (self.me.msg_id)(topic, data, self.me.max_msg);
                            if !sink.seen(&mid) {
                                sink.message(&mid, topic, data);
                                // (at each: some thousand of them go into one RPC)
                                if let Some(why) = sink.enough() {
                                    self.goaway();
                                    return Err(End::Protocol(why));
                                }
                            }
                            // (whether or not another peer brought it first)
                            if sink.news(&mid, true) {
                                self.news = Instant::now();
                            }
                        }
                        for mid in r.iwant {
                            if let (Ok(mid), true) = (<[u8; 20]>::try_from(mid), self.asked.len() < 512) {
                                self.asked.push_back(mid);
                            }
                        }
                        // (one of a topic that is not ours is passed over, as gossipsub says)
                        for topic in r.graft.into_iter().filter(|t| self.me.topics.iter().any(|x| x.as_bytes() == *t)) {
                            if sink.grafted(topic) {
                                self.meshed = true;
                                continue;
                            }
                            if !self.refused.iter().any(|x| x == topic) {
                                self.refused.push(topic.to_vec());
                            }
                            // (whoever tells another to wait waits as long himself, says gossipsub: a GRAFT before that counts against him)
                            self.regraft_at = self.regraft_at.max(Some(Instant::now() + regraft_after(NOT_NOW)));
                        }
                        for mid in r.ihave {
                            let Ok(mid) = <[u8; 20]>::try_from(mid) else { continue };
                            if sink.announced(&mid) {
                                // it is as far as we are: news. (An id not held is news only when its message comes:
                                // a peer that announces and never answers is not kept for it.)
                                if sink.news(&mid, false) {
                                    self.news = Instant::now();
                                }
                            } else if self.iwant.len() < 256 && !self.wanted.contains(&mid) && sink.ask(&mid) {
                                self.wanted.insert(mid);
                                self.iwant.push(mid.to_vec());
                            }
                        }
                        if !r.prune.is_empty() {
                            self.meshed = false;
                            self.regraft_at = Some(Instant::now() + regraft_after(r.backoff));
                            r.prune.iter().for_each(|t| sink.pruned(t));
                        }
                        self.pruned += r.prune.len() as u32;
                        if self.wanted.len() > 50_000 {
                            self.wanted.clear();
                        }
                    }
                }
            }
        }
    }
}

/// An mplex frame: the header (the stream's id and the frame's kind), the length, the data.
fn mplex_frame(o: &mut Vec<u8>, id: u64, flag: u64, data: &[u8]) {
    put_varint(o, id << 3 | flag);
    put_varint(o, data.len() as u64);
    o.extend_from_slice(data);
}

/// How long after a PRUNE to ask again to be in the mesh: the backoff it named (gossipsub v1.1: a minute when it names
/// none), a minute at the least and fifteen at the most, and a second more (a GRAFT inside the backoff is penalized).
fn regraft_after(backoff: u64) -> Duration {
    Duration::from_secs(backoff.clamp(60, 900) + 1)
}

/// Our Noise payload: our identity key, signed over our Noise key.
fn our_payload(me: &Me, hs: &Handshake) -> (Vec<u8>, Vec<u8>) {
    let secp = Secp256k1::signing_only();
    let identity = identity_key(&PublicKey::from_secret_key(&secp, me.key).serialize());
    let mut msg = b"noise-libp2p-static-key:".to_vec();
    msg.extend_from_slice(&hs.static_public());
    let digest: [u8; 32] = Sha256::digest(&msg).into();
    let sig = secp.sign_ecdsa(&Message::from_digest(digest), me.key).serialize_der().to_vec();
    (noise_payload(&identity, &sig), identity)
}

/// Runs a connection to the peer at `addr` (its identity: `remote`, if known), until it ends or `deadline` comes.
pub fn run(addr: SocketAddr, remote: Option<&PublicKey>, me: &Me, deadline: Option<Instant>, sink: &mut dyn Sink) -> End {
    let mut s = match TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
        Ok(s) => s,
        Err(e) => return io_end(e),
    };
    let _ = s.set_nodelay(true);
    let _ = s.set_write_timeout(Some(Duration::from_secs(10)));
    let until = Instant::now() + HANDSHAKE;
    // multistream-select: Noise
    let mut o = Vec::new();
    mss_line(&mut o, MSS);
    mss_line(&mut o, "/noise");
    if let Err(e) = s.write_all(&o) {
        return io_end(e);
    }
    match mss_read_plain(&mut Until(&mut s, until), 2) {
        Ok(l) if l[0] == MSS && l[1] == "/noise" => {}
        Ok(l) => return End::Refused(format!("noise ({})", words(&l.join(" ")))),
        Err(e) => return io_end(e),
    }
    // the handshake
    let mut hs = Handshake::new();
    if let Err(e) = write_frame(&mut s, &hs.write_1()) {
        return io_end(e);
    }
    let m2 = match read_frame(&mut Until(&mut s, until)) {
        Ok(m) => m,
        Err(e) => return io_end(e),
    };
    let Some(their_payload) = hs.read_2(&m2) else { return End::Protocol("the handshake's second message does not open") };
    let (payload, identity) = our_payload(me, &hs);
    let Some((m3, keys)) = hs.write_3(&payload) else { return End::Protocol("the handshake") };
    match check_identity(&their_payload, &keys.remote_static) {
        None => return End::Refused("its identity does not prove itself".into()),
        Some(k) if remote.is_some_and(|r| r.serialize() != k) => return End::Refused(ANOTHER.into()),
        Some(_) => {}
    }
    if let Err(e) = write_frame(&mut s, &m3) {
        return io_end(e);
    }
    let mut c = Chan::new(s, keys.send, keys.recv);
    // multistream-select again, inside: our multiplexers in our order, until the peer takes one
    let mut chosen = None;
    for (i, m) in me.muxers.iter().enumerate() {
        let mut o = Vec::new();
        if i == 0 {
            mss_line(&mut o, MSS);
        }
        mss_line(&mut o, m);
        if let Err(e) = c.write(&o) {
            return io_end(e);
        }
        let lines = match read_lines(&mut c, if i == 0 { 2 } else { 1 }, until) {
            Ok(l) => l,
            Err(e) => return e,
        };
        let answer = lines.last().cloned().unwrap_or_default();
        if answer == *m {
            chosen = Some(if *m == MPLEX { Mux::Mplex } else { Mux::Yamux });
            break;
        }
        if answer != "na" {
            return End::Protocol("an answer to a multiplexer that is neither it nor na");
        }
    }
    let Some(mux) = chosen else { return End::Refused(format!("a multiplexer (none of {})", me.muxers.join(", "))) };
    session(c, mux, false, identity, me, deadline, sink)
}

/// `n` lines of multistream-select inside the encrypted channel, waiting until `until` at the most.
fn read_lines(c: &mut Chan, n: usize, until: Instant) -> Result<Vec<String>, End> {
    let mut lines = Vec::new();
    while lines.len() < n {
        match mss_take(&c.plain) {
            Some(Ok((l, used))) => {
                c.plain.drain(..used);
                lines.push(l);
            }
            Some(Err(())) => return Err(End::Protocol("not a multistream line")),
            None if Instant::now() >= until => return Err(End::Silent),
            None => match c.fill(until) {
                Ok(true) => {}
                Ok(false) => return Err(End::Silent),
                Err(e) => return Err(io_end(e)),
            },
        }
    }
    Ok(lines)
}

/// A peer that dialled us, until it ends or `deadline` comes: multistream-select and Noise as the responder (it
/// proposes, we take `/noise`, then `/yamux/1.0.0`), yamux as its server. The peer is whoever it proves to be: its
/// identity key is told to `who` once the handshake has checked it, who says whether it is to stay.
pub fn serve(mut s: TcpStream, me: &Me, deadline: Option<Instant>, sink: &mut dyn Sink, who: &mut dyn FnMut(&[u8; 33]) -> bool) -> End {
    let _ = s.set_nodelay(true);
    let _ = s.set_write_timeout(Some(Duration::from_secs(10)));
    let until = Instant::now() + HANDSHAKE;
    // multistream-select: its header and a proposal; `na` to anything but Noise, four proposals at the most
    let mut first = true;
    for tries in 0.. {
        let lines = match mss_read_plain(&mut Until(&mut s, until), if first { 2 } else { 1 }) {
            Ok(l) => l,
            Err(e) => return io_end(e),
        };
        if first && lines[0] != MSS {
            return End::Protocol("not multistream-select");
        }
        let mut o = Vec::new();
        if first {
            mss_line(&mut o, MSS);
            first = false;
        }
        let take = lines.last().is_some_and(|l| l == "/noise");
        mss_line(&mut o, if take { "/noise" } else { "na" });
        if let Err(e) = s.write_all(&o) {
            return io_end(e);
        }
        if take {
            break;
        }
        if tries >= 3 {
            return End::Refused("no /noise among its proposals".into());
        }
    }
    // Noise, as the responder: its ephemeral key, ours with our payload, its static key with its payload
    let mut hs = Handshake::new();
    let m1 = match read_frame(&mut Until(&mut s, until)) {
        Ok(m) => m,
        Err(e) => return io_end(e),
    };
    if hs.read_1(&m1).is_none() {
        return End::Protocol("the handshake's first message");
    }
    let (payload, identity) = our_payload(me, &hs);
    let Some(m2) = hs.write_2(&payload) else { return End::Protocol("the handshake") };
    if let Err(e) = write_frame(&mut s, &m2) {
        return io_end(e);
    }
    let m3 = match read_frame(&mut Until(&mut s, until)) {
        Ok(m) => m,
        Err(e) => return io_end(e),
    };
    let Some((their_payload, keys)) = hs.read_3(&m3) else { return End::Protocol("the handshake's third message does not open") };
    let Some(key) = check_identity(&their_payload, &keys.remote_static) else { return End::Refused("its identity does not prove itself".into()) };
    if !who(&key) {
        return End::Refused("not one to stay".into());
    }
    let mut c = Chan::new(s, keys.send, keys.recv);
    // multistream-select again, inside: it proposes, we take a multiplexer of ours. (Its greeting counts as well as its proposals:
    // each line is taken off the front of all that came after it, and nobody counts yet what this caller costs.)
    let (mut said_header, mut tries, mut said) = (false, 0, 0);
    let mux = loop {
        match mss_take(&c.plain) {
            Some(Ok((l, used))) => {
                c.plain.drain(..used);
                said += 1;
                if said > LINES {
                    return End::Protocol("a call that is all greetings");
                }
                if l == MSS {
                    continue;
                }
                let mut o = Vec::new();
                if !said_header {
                    mss_line(&mut o, MSS);
                    said_header = true;
                }
                let take = me.muxers.contains(&l.as_str());
                mss_line(&mut o, if take { &l } else { "na" });
                if let Err(e) = c.write(&o) {
                    return io_end(e);
                }
                if take {
                    break if l == MPLEX { Mux::Mplex } else { Mux::Yamux };
                }
                tries += 1;
                if tries >= 4 {
                    let _ = c.send();
                    return End::Refused("no multiplexer of ours among its proposals".into());
                }
            }
            Some(Err(())) => return End::Protocol("not a multistream line"),
            None if Instant::now() >= until => return End::Silent,
            None => match c.fill(until) {
                Ok(true) => {}
                Ok(false) => return End::Silent,
                Err(e) => return io_end(e),
            },
        }
    };
    session(c, mux, true, identity, me, deadline, sink)
}

/// The session over a multiplexer, either way: our gossipsub stream (yamux: 1 when we dialled, 2 when we were
/// dialled; mplex: our first, key 0), the peer's streams answered, until it ends.
fn session(c: Chan, mux: Mux, server: bool, identity: Vec<u8>, me: &Me, deadline: Option<Instant>, sink: &mut dyn Sink) -> End {
    let ours = match mux {
        Mux::Yamux => 1 + server as u32,
        Mux::Mplex => 0,
    };
    let mut ss = Session {
        c,
        mux,
        me,
        identity,
        streams: HashMap::new(),
        ours,
        ours_try: 0,
        ours_open: false,
        ours_buf: Vec::new(),
        ours_lines: 0,
        out: Vec::new(),
        room: WINDOW as u64,
        moved: Instant::now(),
        next_out: ours + 2,
        wanted: HashSet::new(),
        iwant: Vec::new(),
        asked: VecDeque::new(),
        meshed: false,
        refused: Vec::new(),
        pruned: 0,
        news: Instant::now(),
        regraft_at: None,
    };
    if let Err(e) = ss.propose_ours() {
        return io_end(e);
    }
    for (protocol, req) in sink.hello() {
        if let Err(e) = ss.open(protocol, req) {
            return io_end(e);
        }
    }
    let (mut heard, mut pinged, mut ping_n) = (Instant::now(), Instant::now(), 1u32);
    loop {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            ss.goaway();
            return End::Deadline;
        }
        if pinged.elapsed() >= PING_EVERY {
            pinged = Instant::now();
            ping_n += 1;
            if let Err(e) = ss.ping(ping_n) {
                return io_end(e);
            }
        }
        // the frames already here
        loop {
            let fr = match ss.take_frame() {
                Ok(Some(f)) => f,
                Ok(None) => break,
                Err(e) => return e,
            };
            let step = (|| -> Result<(), End> {
                if fr.goaway {
                    return Err(End::GoAway);
                }
                if let Some((v, syn)) = fr.ping {
                    if syn {
                        ss.frame(Y_PING, ACK, 0, v, &[]).map_err(io_end)?;
                    }
                    return Ok(());
                }
                if fr.stream == ss.ours {
                    if fr.window > 0 {
                        ss.room = ss.room.saturating_add(fr.window as u64);
                        ss.flush().map_err(io_end)?;
                    }
                    // (a peer says nothing on a stream it reads, but whether it takes it)
                    if ss.ours_open {
                        return Ok(());
                    }
                    if ss.ours_buf.len() + fr.data.len() > 4096 {
                        return Err(End::Protocol("many words on our stream and no answer"));
                    }
                    ss.ours_buf.extend_from_slice(&fr.data);
                    return ss.on_ours(sink);
                }
                if ss.mux == Mux::Yamux && fr.stream == 0 {
                    return Ok(()); // (yamux's own frames name stream 0)
                }
                if fr.open && !ss.streams.contains_key(&fr.stream) {
                    if ss.streams.len() >= 64 {
                        return ss.reset(fr.stream).map_err(io_end);
                    }
                    ss.streams.insert(fr.stream, Stream { buf: Vec::new(), proto: Proto::Negotiating, said_header: false, consumed: 0, lines: 0 });
                    ss.accept_stream(fr.stream).map_err(io_end)?;
                }
                if !fr.data.is_empty() && ss.streams.values().map(|s| s.buf.len()).sum::<usize>() + fr.data.len() > me.max_msg + 4 * WINDOW as usize {
                    return Err(End::Protocol("streams that hold more than a message together"));
                }
                if let Some(st) = ss.streams.get_mut(&fr.stream) {
                    st.buf.extend_from_slice(&fr.data);
                    st.consumed += fr.data.len() as u32;
                    let grant = st.consumed;
                    if grant >= WINDOW / 2 {
                        st.consumed = 0;
                        ss.grant(fr.stream, grant).map_err(io_end)?;
                    }
                }
                let flags = (if fr.fin { FIN } else { 0 }) | (if fr.rst { RST } else { 0 });
                ss.on_stream(fr.stream, flags, sink)?;
                if fr.rst {
                    ss.streams.remove(&fr.stream);
                } else if fr.fin && ss.streams.get(&fr.stream).is_some_and(|s| matches!(s.proto, Proto::Gossip | Proto::Ping | Proto::Negotiating)) {
                    // (a request of ours, or of the peer's, waits for its answer: it was closed by on_stream)
                    ss.streams.remove(&fr.stream);
                }
                if let Some(st) = ss.streams.get_mut(&fr.stream) {
                    spare(&mut st.buf);
                }
                Ok(())
            })();
            if let Err(e) = step {
                return e;
            }
            if let Some(why) = sink.enough() {
                ss.goaway();
                return End::Protocol(why);
            }
            // (here too: what came at once may be some thousand frames that each want an answer, read as slowly as it likes)
            if ss.idle(sink) {
                return End::Idle;
            }
        }
        // our own stream, once what went before is through (so a peer that reads slowly makes nothing pile up here)
        if ss.ours_open && ss.out.is_empty() {
            // what was announced and not seen: asked for
            if !ss.iwant.is_empty() {
                let ids = std::mem::take(&mut ss.iwant);
                if let Err(e) = ss.rpc(&rpc_iwant(&ids)) {
                    return io_end(e);
                }
            }
            if !ss.refused.is_empty() {
                let topics = std::mem::take(&mut ss.refused);
                if let Err(e) = ss.rpc(&rpc_prune(&topics, NOT_NOW)) {
                    return io_end(e);
                }
            }
            // not in its mesh: asked for when that is wanted, and after it took us out once its backoff has passed (sooner would
            // cost us its regard)
            if !ss.meshed && ss.regraft_at.is_none_or(|t| Instant::now() >= t) && sink.mesh() {
                (ss.meshed, ss.regraft_at) = (true, None);
                if let Err(e) = ss.rpc(&rpc_graft(me.topics)) {
                    return io_end(e);
                }
            }
            // what is ours to pass on to it, what it asked for and we hold, and what there is
            let mut out = sink.outbox();
            let mut size: usize = out.iter().map(|m| m.1.len()).sum();
            while size < AT_ONCE {
                let Some(id) = ss.asked.pop_front() else { break };
                if let Some(m) = sink.wanted(&id) {
                    size += m.1.len();
                    out.push(m);
                }
            }
            if !out.is_empty() {
                if let Err(e) = ss.rpc(&rpc_publish(&out)) {
                    return io_end(e);
                }
            }
            let held = sink.announce();
            if !held.is_empty() {
                if let Err(e) = ss.rpc(&rpc_ihave(&held)) {
                    return io_end(e);
                }
            }
        }
        if !ss.out.is_empty() && ss.moved.elapsed() > WRITING {
            ss.goaway();
            return End::Protocol("it does not read what it asked for");
        }
        if ss.idle(sink) {
            return End::Idle;
        }
        match ss.c.fill(Instant::now() + me.tick) {
            Ok(true) => heard = Instant::now(),
            Ok(false) if heard.elapsed() > QUIET => return End::Silent,
            Ok(false) => {}
            Err(e) => return io_end(e),
        }
        // (counted before it is looked at: of a frame that never gets whole nothing else is ever asked)
        sink.came(std::mem::take(&mut ss.c.came));
        if let Some(why) = sink.enough() {
            ss.goaway();
            return End::Protocol(why);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// The other side of a connection, played here: multistream, Noise as the responder, yamux; then `then`.
    fn peer(key: SecretKey, then: impl FnOnce(&mut TcpStream, Cipher, Cipher) + Send + 'static) -> (SocketAddr, PublicKey, std::thread::JoinHandle<()>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let public = PublicKey::from_secret_key(&Secp256k1::new(), &key);
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            assert_eq!(mss_read_plain(&mut s, 2).unwrap(), vec![MSS.to_string(), "/noise".into()]);
            let mut o = Vec::new();
            mss_line(&mut o, MSS);
            mss_line(&mut o, "/noise");
            s.write_all(&o).unwrap();
            let mut hs = Handshake::new();
            hs.read_1(&read_frame(&mut s).unwrap()).unwrap();
            let secp = Secp256k1::new();
            let mut msg = b"noise-libp2p-static-key:".to_vec();
            msg.extend_from_slice(&hs.static_public());
            let digest: [u8; 32] = Sha256::digest(&msg).into();
            let sig = secp.sign_ecdsa(&Message::from_digest(digest), &key).serialize_der().to_vec();
            let payload = noise_payload(&identity_key(&PublicKey::from_secret_key(&secp, &key).serialize()), &sig);
            write_frame(&mut s, &hs.write_2(&payload).unwrap()).unwrap();
            let (theirs, keys) = hs.read_3(&read_frame(&mut s).unwrap()).unwrap();
            assert!(check_identity(&theirs, &keys.remote_static).is_some(), "the listener proves its identity");
            then(&mut s, keys.send, keys.recv);
        });
        (addr, public, t)
    }

    /// The peer's side of the encrypted channel, in a test.
    struct Far<'a> {
        s: &'a mut TcpStream,
        send: Cipher,
        recv: Cipher,
        plain: Vec<u8>,
    }

    impl Far<'_> {
        fn write(&mut self, data: &[u8]) {
            let c = self.send.encrypt(&[], data);
            let mut o = (c.len() as u16).to_be_bytes().to_vec();
            o.extend_from_slice(&c);
            self.s.write_all(&o).unwrap();
        }
        fn more(&mut self) {
            let m = read_frame(self.s).unwrap();
            self.plain.extend(self.recv.decrypt(&[], &m).unwrap());
        }
        fn line(&mut self) -> String {
            loop {
                if let Some(Ok((l, used))) = mss_take(&self.plain) {
                    self.plain.drain(..used);
                    return l;
                }
                self.more();
            }
        }
        fn yframe(&mut self) -> (YHead, Vec<u8>) {
            while self.plain.len() < 12 {
                self.more();
            }
            let h = y_head(self.plain[..12].try_into().unwrap()).unwrap();
            let n = if h.ty == Y_DATA { h.len as usize } else { 0 };
            while self.plain.len() < 12 + n {
                self.more();
            }
            let d = self.plain[12..12 + n].to_vec();
            self.plain.drain(..12 + n);
            (h, d)
        }
        /// Frames until one of `stream` with data.
        fn data_of(&mut self, stream: u32) -> Vec<u8> {
            loop {
                let (h, d) = self.yframe();
                if h.stream == stream && !d.is_empty() {
                    return d;
                }
            }
        }
    }

    #[derive(Default)]
    struct Got {
        msgs: Vec<(Vec<u8>, Vec<u8>)>,
        ids: HashSet<[u8; 20]>,
        ready: bool,
    }

    impl Sink for Got {
        fn seen(&mut self, id: &[u8; 20]) -> bool {
            self.ids.contains(id)
        }
        fn message(&mut self, _id: &[u8; 20], topic: &[u8], data: &[u8]) {
            self.ids.insert(op_id(topic, data, 1 << 20));
            self.msgs.push((topic.to_vec(), data.to_vec()));
        }
        fn ready(&mut self) {
            self.ready = true;
        }
    }

    #[test]
    fn a_session_from_the_handshake_to_the_blocks() {
        let key = SecretKey::from_slice(&[0x11; 32]).unwrap();
        let topic = "/optimism/8453/3/blocks".to_string();
        let block = snap::raw::Encoder::new().compress_vec(b"a block").unwrap();
        let (b2, t2) = (block.clone(), topic.clone());
        let (addr, public, t) = peer(key, move |s, send, recv| {
            let mut far = Far { s, send, recv, plain: Vec::new() };
            assert_eq!((far.line(), far.line()), (MSS.to_string(), "/yamux/1.0.0".to_string()));
            let mut o = Vec::new();
            mss_line(&mut o, MSS);
            mss_line(&mut o, "/yamux/1.0.0");
            far.write(&o);
            // the listener's stream 1 proposes gossipsub: refused once, then taken
            let first = far.data_of(1);
            let (mut a, n) = mss_take(&first).unwrap().unwrap();
            assert_eq!(a, MSS);
            let (b, _) = mss_take(&first[n..]).unwrap().unwrap();
            assert_eq!(b, "/meshsub/1.1.0");
            let mut o = Vec::new();
            mss_line(&mut o, MSS);
            mss_line(&mut o, "na");
            let mut fr = Vec::new();
            y_frame(&mut fr, Y_DATA, ACK, 1, o.len() as u32, &o);
            far.write(&fr);
            (a, _) = mss_take(&far.data_of(1)).unwrap().unwrap();
            assert_eq!(a, "/meshsub/1.0.0");
            let mut o = Vec::new();
            mss_line(&mut o, "/meshsub/1.0.0");
            let mut fr = Vec::new();
            y_frame(&mut fr, Y_DATA, 0, 1, o.len() as u32, &o);
            far.write(&fr);
            // its subscription and its graft
            let sub = far.data_of(1);
            let (len, n) = varint(&sub).unwrap();
            assert_eq!(sub[n..n + len as usize], rpc_subscribe(&[t2.clone()])[..]);
            // the peer opens its own stream 2: asks for identify (answered and closed), then gossipsub on stream 4
            let mut o = Vec::new();
            mss_line(&mut o, MSS);
            mss_line(&mut o, "/ipfs/id/1.0.0");
            let mut fr = Vec::new();
            y_frame(&mut fr, Y_WINDOW, SYN, 2, 0, &[]);
            y_frame(&mut fr, Y_DATA, 0, 2, o.len() as u32, &o);
            far.write(&fr);
            let idd = far.data_of(2);
            assert!(idd.windows(13).any(|w| w == b"/ipfs/id/1.0.0"[..13].as_ref()), "identify answered");
            let mut o = Vec::new();
            mss_line(&mut o, MSS);
            mss_line(&mut o, "/meshsub/1.1.0");
            let mut fr = Vec::new();
            y_frame(&mut fr, Y_DATA, SYN, 4, o.len() as u32, &o);
            far.write(&fr);
            let _ = far.data_of(4); // the header and the protocol, said back
            // an RPC with the block, sent twice; then an announcement of an id not seen (the listener asks for it)
            let mut m = Vec::new();
            put_bytes(&mut m, 2, &b2);
            put_bytes(&mut m, 4, t2.as_bytes());
            let mut rpc = Vec::new();
            put_bytes(&mut rpc, 2, &m);
            let mut ih = Vec::new();
            put_bytes(&mut ih, 1, t2.as_bytes());
            put_bytes(&mut ih, 2, &[7u8; 20]);
            let mut control = Vec::new();
            put_bytes(&mut control, 1, &ih);
            put_bytes(&mut rpc, 3, &control);
            for _ in 0..2 {
                let mut o = Vec::new();
                put_varint(&mut o, rpc.len() as u64);
                o.extend_from_slice(&rpc);
                let mut fr = Vec::new();
                y_frame(&mut fr, Y_DATA, 0, 4, o.len() as u32, &o);
                far.write(&fr);
            }
            let want = far.data_of(1);
            let (len, n) = varint(&want).unwrap();
            assert_eq!(want[n..n + len as usize], rpc_iwant(&[vec![7u8; 20]])[..]);
            // a ping is answered; then goodbye
            let mut fr = Vec::new();
            y_frame(&mut fr, Y_PING, SYN, 0, 77, &[]);
            far.write(&fr);
            loop {
                let (h, _) = far.yframe();
                if h.ty == Y_PING && h.flags & ACK != 0 {
                    assert_eq!(h.len, 77);
                    break;
                }
            }
            let mut fr = Vec::new();
            y_frame(&mut fr, Y_GOAWAY, 0, 0, 0, &[]);
            far.write(&fr);
        });
        let me_key = SecretKey::from_slice(&[0x22; 32]).unwrap();
        let topics = vec![topic.clone()];
        let me = Me::op(&me_key, "a/test", &topics, 1 << 20, Duration::from_secs(30));
        let mut got = Got::default();
        let end = run(addr, Some(&public), &me, None, &mut got);
        t.join().unwrap();
        assert_eq!(end, End::GoAway);
        assert!(got.ready);
        assert_eq!(got.msgs, vec![(topic.into_bytes(), block)], "the block, once");
    }

    #[test]
    fn a_peer_that_is_someone_else_is_left() {
        let (addr, _, t) = peer(SecretKey::from_slice(&[0x33; 32]).unwrap(), |_, _, _| {});
        let other = PublicKey::from_secret_key(&Secp256k1::new(), &SecretKey::from_slice(&[0x44; 32]).unwrap());
        let me_key = SecretKey::from_slice(&[0x22; 32]).unwrap();
        let me = Me::op(&me_key, "a/test", &[], 1 << 20, Duration::from_secs(30));
        let end = run(addr, Some(&other), &me, None, &mut Got::default());
        let _ = t.join();
        assert_eq!(end, End::Refused(ANOTHER.into()));
    }

    /// The peer's side up to yamux, and an answer to our stream's proposal: `take` it, or say nothing at all.
    fn open_yamux(far: &mut Far, take: bool) {
        assert_eq!((far.line(), far.line()), (MSS.to_string(), "/yamux/1.0.0".to_string()));
        let mut o = Vec::new();
        mss_line(&mut o, MSS);
        mss_line(&mut o, "/yamux/1.0.0");
        far.write(&o);
        let _ = far.data_of(1); // the proposal
        if take {
            let mut o = Vec::new();
            mss_line(&mut o, MSS);
            mss_line(&mut o, "/meshsub/1.1.0");
            let mut fr = Vec::new();
            y_frame(&mut fr, Y_DATA, ACK, 1, o.len() as u32, &o);
            far.write(&fr);
            let _ = far.data_of(1); // the subscription and the graft
        }
    }

    /// Answers pings, says nothing else, until the listener goes; how long that took.
    fn only_pings(far: &mut Far) -> Duration {
        let t0 = Instant::now();
        loop {
            let (h, _) = far.yframe();
            if h.ty == Y_PING && h.flags & SYN != 0 {
                let mut fr = Vec::new();
                y_frame(&mut fr, Y_PING, ACK, 0, h.len, &[]);
                far.write(&fr);
            }
            if h.ty == Y_GOAWAY {
                return t0.elapsed();
            }
        }
    }

    #[test]
    fn a_peer_that_answers_pings_and_tells_nothing_is_left() {
        // two of them: one never takes our subscription; one takes it and then sends nothing of the topic
        for take in [false, true] {
            let (addr, public, t) = peer(SecretKey::from_slice(&[0x55; 32]).unwrap(), move |s, send, recv| {
                let mut far = Far { s, send, recv, plain: Vec::new() };
                open_yamux(&mut far, take);
                let mut fr = Vec::new();
                y_frame(&mut fr, Y_PING, SYN, 0, 5, &[]);
                far.write(&fr); // (it is alive)
                let took = only_pings(&mut far);
                assert!(took >= Duration::from_millis(1300) && took < Duration::from_secs(6), "left after {took:?}");
            });
            let me_key = SecretKey::from_slice(&[0x22; 32]).unwrap();
            let topics = vec!["/optimism/8453/3/blocks".to_string()];
            let me = Me::op(&me_key, "a/test", &topics, 1 << 20, Duration::from_millis(1500));
            let mut got = Got::default();
            let end = run(addr, Some(&public), &me, None, &mut got);
            t.join().unwrap();
            assert_eq!((end, got.ready), (End::Idle, take));
        }
    }

    /// How a session ends with a peer that opens a stream of `protocol` and sends these bytes on it, and how soon.
    fn end_after(protocol: &'static str, what: Vec<u8>, frames: usize) -> (End, Duration) {
        let (addr, public, t) = peer(SecretKey::from_slice(&[0x57; 32]).unwrap(), move |s, send, recv| {
            let mut far = Far { s, send, recv, plain: Vec::new() };
            open_yamux(&mut far, true);
            let mut o = Vec::new();
            mss_line(&mut o, MSS);
            mss_line(&mut o, protocol);
            let mut fr = Vec::new();
            y_frame(&mut fr, Y_DATA, SYN, 2, o.len() as u32, &o);
            far.write(&fr);
            let _ = far.data_of(2);
            for _ in 0..frames {
                let mut fr = Vec::new();
                y_frame(&mut fr, Y_DATA, 0, 2, what.len() as u32, &what);
                // (the other side may be gone by now: that is what is looked for)
                let c = far.send.encrypt(&[], &fr);
                let mut o = (c.len() as u16).to_be_bytes().to_vec();
                o.extend_from_slice(&c);
                if far.s.write_all(&o).is_err() {
                    break;
                }
            }
            let mut rest = [0u8; 4096];
            while far.s.read(&mut rest).is_ok_and(|n| n > 0) {}
        });
        let me_key = SecretKey::from_slice(&[0x22; 32]).unwrap();
        let topics = vec!["/optimism/8453/3/blocks".to_string()];
        let me = Me::op(&me_key, "a/test", &topics, 1 << 20, Duration::from_millis(1500));
        let (mut got, t0) = (Got::default(), Instant::now());
        let end = run(addr, Some(&public), &me, None, &mut got);
        t.join().unwrap();
        (end, t0.elapsed())
    }

    #[test]
    fn a_number_that_never_ends_is_the_end_of_its_peer() {
        // (it was waited for once, everything after it kept)
        assert_eq!(end_after("/meshsub/1.1.0", vec![0xff; 4096], 400).0, End::Protocol("a number longer than ten bytes"));
        let mut line = vec![0x80; 10];
        line.push(1);
        assert_eq!(mss_take(&line), Some(Err(())));
        assert_eq!(mss_take(&line[..9]), None);
    }

    #[test]
    fn a_buffer_full_of_empty_messages_costs_no_more_than_its_length() {
        // four megabytes of one-byte RPCs that say nothing: read through, and the peer left for telling nothing
        let (end, took) = end_after("/meshsub/1.1.0", vec![0; 40_000], 100);
        assert_eq!(end, End::Idle);
        assert!(took < Duration::from_secs(4), "{took:?}");
    }

    /// A write is over in its time, however slowly the other side reads; and what is echoed is a ping.
    #[test]
    fn a_peer_that_reads_a_little_now_and_then_does_not_hold_a_write() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut s = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let mut far = l.accept().unwrap().0;
        let t = std::thread::spawn(move || {
            let mut b = vec![0u8; 100_000];
            for _ in 0..40 {
                std::thread::sleep(Duration::from_millis(50));
                if far.read(&mut b).unwrap_or(0) == 0 {
                    return;
                }
            }
        });
        // (more than the two sockets' buffers take, and than the other side reads in its two seconds)
        let much = vec![0; 64 << 20];
        let t0 = Instant::now();
        let e = Until(&mut s, t0 + Duration::from_millis(500)).write_all(&much).unwrap_err();
        let took = t0.elapsed();
        assert!(matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock), "{e:?}");
        assert!((Duration::from_millis(450)..Duration::from_millis(1500)).contains(&took), "{took:?}");
        drop(s);
        t.join().unwrap();
        assert_eq!(end_after("/ipfs/ping/1.0.0", vec![9; 4096], 1).0, End::Protocol("pings by the kilobyte"));
        assert_eq!(end_after("/ipfs/ping/1.0.0", vec![9; 32], 3).0, End::Idle);
    }

    #[test]
    fn a_peer_that_gives_a_byte_at_a_time_is_left_when_the_handshake_should_be_over() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut o = Vec::new();
            mss_line(&mut o, MSS);
            for b in o.iter().chain(&[200; 100]) {
                if s.write_all(&[*b]).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        });
        let me_key = SecretKey::from_slice(&[0x22; 32]).unwrap();
        let topics = vec!["/optimism/8453/3/blocks".to_string()];
        let me = Me::op(&me_key, "a/test", &topics, 1 << 20, Duration::from_secs(60));
        let t0 = Instant::now();
        let end = run(addr, None, &me, None, &mut Got::default());
        assert!(matches!(end, End::Io(_)), "{end:?}");
        assert!(t0.elapsed() < HANDSHAKE + Duration::from_secs(1), "{:?}", t0.elapsed());
        t.join().unwrap();
    }

    #[test]
    fn a_peer_that_announces_what_is_held_is_kept_through_a_prune() {
        let topic = "/optimism/8453/3/blocks".to_string();
        let t2 = topic.clone();
        let (addr, public, t) = peer(SecretKey::from_slice(&[0x66; 32]).unwrap(), move |s, send, recv| {
            let mut far = Far { s, send, recv, plain: Vec::new() };
            open_yamux(&mut far, true);
            let mut o = Vec::new();
            mss_line(&mut o, MSS);
            mss_line(&mut o, "/meshsub/1.1.0");
            let mut fr = Vec::new();
            y_frame(&mut fr, Y_DATA, SYN, 2, o.len() as u32, &o);
            far.write(&fr);
            let _ = far.data_of(2);
            let send_rpc = |far: &mut Far, rpc: &[u8]| {
                let mut o = Vec::new();
                put_varint(&mut o, rpc.len() as u64);
                o.extend_from_slice(rpc);
                let mut fr = Vec::new();
                y_frame(&mut fr, Y_DATA, 0, 2, o.len() as u32, &o);
                far.write(&fr);
            };
            // a PRUNE asking for one second's backoff (the listener waits a minute at the least: the floor holds)
            let mut pr = Vec::new();
            put_bytes(&mut pr, 1, t2.as_bytes());
            put_uint(&mut pr, 3, 1);
            let mut control = Vec::new();
            put_bytes(&mut control, 4, &pr);
            let mut rpc = Vec::new();
            put_bytes(&mut rpc, 3, &control);
            send_rpc(&mut far, &rpc);
            // then, for 2.5 s -- longer than the listener's patience -- announcements of an id it holds (news)
            let mut ih = Vec::new();
            put_bytes(&mut ih, 1, t2.as_bytes());
            put_bytes(&mut ih, 2, &[9u8; 20]);
            let mut control = Vec::new();
            put_bytes(&mut control, 1, &ih);
            let mut rpc = Vec::new();
            put_bytes(&mut rpc, 3, &control);
            for _ in 0..10 {
                send_rpc(&mut far, &rpc);
                std::thread::sleep(Duration::from_millis(250));
            }
            // and then nothing: it is left
            only_pings(&mut far);
        });
        let me_key = SecretKey::from_slice(&[0x22; 32]).unwrap();
        let topics = vec![topic];
        let me = Me::op(&me_key, "a/test", &topics, 1 << 20, Duration::from_millis(1500));
        let mut got = Got::default();
        got.ids.insert([9u8; 20]);
        let t0 = Instant::now();
        let end = run(addr, Some(&public), &me, None, &mut got);
        t.join().unwrap();
        assert_eq!(end, End::Idle);
        assert!(t0.elapsed() >= Duration::from_millis(3500), "kept while it announced what is held: {:?}", t0.elapsed());
    }

    #[test]
    fn a_peer_that_dials_us_is_served_and_both_subscriptions_are_taken() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let topics = vec!["/optimism/8453/3/blocks".to_string()];
        let (sk_server, sk_client) = ([0x77u8; 32], [0x88u8; 32]);
        let t2 = topics.clone();
        let server = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let key = SecretKey::from_slice(&sk_server).unwrap();
            let me = Me::op(&key, "a/server", &t2, 1 << 20, Duration::from_secs(30));
            let (mut got, mut seen) = (Got::default(), None);
            let end = serve(s, &me, Some(Instant::now() + Duration::from_secs(5)), &mut got, &mut |k| {
                seen = Some(*k);
                true
            });
            (end, got.ready, seen)
        });
        let secp = Secp256k1::new();
        let key = SecretKey::from_slice(&sk_client).unwrap();
        let me = Me::op(&key, "a/client", &topics, 1 << 20, Duration::from_secs(30));
        let mut got = Got::default();
        let server_pub = PublicKey::from_secret_key(&secp, &SecretKey::from_slice(&sk_server).unwrap());
        let end = run(addr, Some(&server_pub), &me, Some(Instant::now() + Duration::from_secs(2)), &mut got);
        let (s_end, s_ready, seen) = server.join().unwrap();
        assert_eq!(end, End::Deadline);
        assert!(got.ready && s_ready, "each side's subscription taken by the other");
        assert_eq!(seen, Some(PublicKey::from_secret_key(&secp, &key).serialize()), "the dialler, as it proved itself");
        assert_eq!(s_end, End::GoAway, "the dialler's goodbye");
    }

    #[test]
    fn a_dialler_proposing_another_security_first_is_told_na() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let key = SecretKey::from_slice(&[0x99; 32]).unwrap();
            let me = Me::op(&key, "a/server", &[], 1 << 20, Duration::from_secs(30));
            serve(s, &me, None, &mut Got::default(), &mut |_| true)
        });
        let mut c = TcpStream::connect(addr).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut o = Vec::new();
        mss_line(&mut o, MSS);
        mss_line(&mut o, "/tls/1.0.0");
        c.write_all(&o).unwrap();
        assert_eq!(mss_read_plain(&mut c, 2).unwrap(), vec![MSS.to_string(), "na".into()]);
        let mut o = Vec::new();
        mss_line(&mut o, "/noise");
        c.write_all(&o).unwrap();
        assert_eq!(mss_read_plain(&mut c, 1).unwrap(), vec!["/noise".to_string()]);
        drop(c); // and it goes before its handshake
        assert!(matches!(server.join().unwrap(), End::Io(_)));
    }

    /// multistream-select's own first line, said again and again where an answer or a proposal is due: whoever does that is left as soon as it is
    /// clear, and not when the handshake should be over, or for telling nothing.
    #[test]
    fn whoever_only_ever_greets_is_left_at_once() {
        let greetings = |n: usize| {
            let mut o = Vec::new();
            (0..n).for_each(|_| mss_line(&mut o, MSS));
            o
        };
        let wait = |far: &mut Far| {
            let mut rest = [0u8; 4096];
            while far.s.read(&mut rest).is_ok_and(|n| n > 0) {}
        };
        // one who calls, once his identity is proved: some 60 KB of it in one message
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let key = SecretKey::from_slice(&[0x99; 32]).unwrap();
            let me = Me::op(&key, "a/server", &[], 1 << 20, Duration::from_secs(30));
            let (s, t0) = (l.accept().unwrap().0, Instant::now());
            (serve(s, &me, None, &mut Got::default(), &mut |_| true), t0.elapsed())
        });
        let key = SecretKey::from_slice(&[0x98; 32]).unwrap();
        let me = Me::op(&key, "a/caller", &[], 1 << 20, Duration::from_secs(30));
        let mut s = TcpStream::connect(addr).unwrap();
        let mut o = Vec::new();
        mss_line(&mut o, MSS);
        mss_line(&mut o, "/noise");
        s.write_all(&o).unwrap();
        assert_eq!(mss_read_plain(&mut s, 2).unwrap(), vec![MSS.to_string(), "/noise".into()]);
        let mut hs = Handshake::new();
        write_frame(&mut s, &hs.write_1()).unwrap();
        hs.read_2(&read_frame(&mut s).unwrap()).unwrap();
        let payload = our_payload(&me, &hs).0;
        let (m3, keys) = hs.write_3(&payload).unwrap();
        write_frame(&mut s, &m3).unwrap();
        let mut far = Far { s: &mut s, send: keys.send, recv: keys.recv, plain: Vec::new() };
        far.write(&greetings(3000));
        wait(&mut far);
        let (end, took) = server.join().unwrap();
        assert_eq!(end, End::Protocol("a call that is all greetings"));
        assert!(took < HANDSHAKE / 2, "{took:?}");
        // one that was called, on our gossipsub stream (1) and on that of a request (3)
        struct Asks(Got);
        impl Sink for Asks {
            fn seen(&mut self, id: &[u8; 20]) -> bool {
                self.0.seen(id)
            }
            fn message(&mut self, id: &[u8; 20], topic: &[u8], data: &[u8]) {
                self.0.message(id, topic, data)
            }
            fn hello(&mut self) -> Vec<(String, Vec<u8>)> {
                vec![("/test/echo/1".into(), vec![1])]
            }
        }
        for (stream, why) in [(1, "many words on our stream and no answer"), (3, "many words on a stream of ours and no answer")] {
            let greetings = greetings(20);
            let (addr, public, t) = peer(SecretKey::from_slice(&[0x59; 32]).unwrap(), move |s, send, recv| {
                let mut far = Far { s, send, recv, plain: Vec::new() };
                open_yamux(&mut far, stream == 3);
                let mut fr = Vec::new();
                y_frame(&mut fr, Y_DATA, ACK, stream, greetings.len() as u32, &greetings);
                far.write(&fr);
                wait(&mut far);
            });
            let me = Me::op(&key, "a/test", &[], 1 << 20, Duration::from_millis(1500));
            assert_eq!(run(addr, Some(&public), &me, None, &mut Asks(Got::default())), End::Protocol(why));
            t.join().unwrap();
        }
    }

    /// Numbers for tests: the same each time.
    struct Dice(u64);

    impl Dice {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> usize {
            (self.next() % n) as usize
        }
        fn bytes(&mut self, n: usize) -> Vec<u8> {
            (0..n).map(|_| self.next() as u8).collect()
        }
    }

    /// Whatever a stranger who calls sends before the channel is there -- noise, the words of an honest caller cut or changed,
    /// frames that say more than they bring -- his session ends, soon, and nothing else does.
    #[test]
    fn a_caller_that_says_anything_at_all_ends_its_own_session_and_nothing_else() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        const CALLS: usize = 300;
        let server = std::thread::spawn(move || {
            let key = SecretKey::from_slice(&[0x99; 32]).unwrap();
            let me = Me::op(&key, "a/server", &[], 1 << 20, Duration::from_secs(30));
            (0..CALLS).map(|_| serve(l.accept().unwrap().0, &me, None, &mut Got::default(), &mut |_| true)).collect::<Vec<_>>()
        });
        let mut dice = Dice(7);
        for i in 0..CALLS {
            let mut o = Vec::new();
            mss_line(&mut o, MSS);
            mss_line(&mut o, "/noise");
            let honest = o.len();
            let mut hs = Handshake::new();
            let m1 = hs.write_1();
            o.extend((m1.len() as u16).to_be_bytes());
            o.extend(&m1);
            match i % 6 {
                0 => o = dice.bytes(1 + i),
                1 => o.truncate(dice.below(o.len() as u64)),
                2 => {
                    let at = dice.below(o.len() as u64);
                    o[at] ^= 1 << dice.below(8);
                }
                // the second frame, which should be the handshake's third message: of any length, and noise
                3 => {
                    let n = dice.below(4000);
                    o.extend((n as u16).to_be_bytes());
                    o.extend(dice.bytes(n));
                }
                4 => {
                    o.truncate(honest);
                    o.extend([0xff, 0xff]);
                    o.extend(dice.bytes(500));
                }
                _ => o.extend([0, 0, 0, 0]),
            }
            let mut c = TcpStream::connect(addr).unwrap();
            let _ = c.write_all(&o);
            let _ = c.shutdown(std::net::Shutdown::Write);
        }
        let t0 = Instant::now();
        assert_eq!(server.join().unwrap().len(), CALLS);
        assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
    }

    /// The same inside the channel: frames, streams, lines and RPCs of any kind.
    #[test]
    fn a_peer_that_sends_any_frames_at_all_ends_its_own_session_and_nothing_else() {
        let topics = vec!["/optimism/8453/3/blocks".to_string()];
        let me_key = SecretKey::from_slice(&[0x22; 32]).unwrap();
        let me = Me { serve: &["/test/echo/1"], ..Me::op(&me_key, "a/test", &topics, 1 << 20, Duration::from_secs(5)) };
        for seed in 1..=150u64 {
            let topic = topics[0].clone();
            let (addr, public, t) = peer(SecretKey::from_slice(&[0x58; 32]).unwrap(), move |s, send, recv| {
                let mut dice = Dice(seed * 0x9e37_79b9);
                let mut far = Far { s, send, recv, plain: Vec::new() };
                open_yamux(&mut far, seed % 3 > 0);
                // a gossipsub stream of its own, so that what is an RPC is read as one
                let mut o = Vec::new();
                mss_line(&mut o, MSS);
                mss_line(&mut o, ["/meshsub/1.1.0", "/ipfs/ping/1.0.0", "/test/echo/1"][dice.below(3)]);
                let mut fr = Vec::new();
                y_frame(&mut fr, Y_DATA, SYN, 2, o.len() as u32, &o);
                for _ in 0..40 {
                    let len = dice.below(300);
                    let body = match dice.below(4) {
                        0 => dice.bytes(len),
                        // a control message whose parts say anything of themselves
                        1 => {
                            let (mut part, mut control, mut rpc, mut o) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
                            put_bytes(&mut part, 1 + dice.below(3) as u32, if dice.below(2) == 0 { topic.as_bytes() } else { b"another" });
                            put_uint(&mut part, 3, dice.next());
                            let noise = dice.bytes(len);
                            put_bytes(&mut part, 2, &noise);
                            put_bytes(&mut control, 1 + dice.below(5) as u32, &part);
                            put_bytes(&mut rpc, 1 + dice.below(3) as u32, &control);
                            put_varint(&mut o, rpc.len() as u64 + (dice.below(8) == 0) as u64);
                            o.extend(rpc);
                            o
                        }
                        2 => [&[0xff; 4][..], &dice.bytes(len)].concat(),
                        _ => Vec::new(),
                    };
                    let (ty, flags) = (dice.below(16).min(4) as u8 % 4, dice.next() as u16 & if dice.below(3) == 0 { 15 } else { 0 });
                    let stream = [2, 2, 2, 1, 4, 0, dice.next() as u32][dice.below(7)];
                    // (what a header says of its frame's length is mostly so)
                    let says = if ty == Y_DATA && dice.below(16) > 0 { body.len() as u32 } else { dice.next() as u32 };
                    y_frame(&mut fr, ty, flags, stream, says, if ty == Y_DATA { &body } else { &[] });
                }
                let c = far.send.encrypt(&[], &fr[..fr.len().min(MAX_PLAIN)]);
                let _ = far.s.write_all(&[&(c.len() as u16).to_be_bytes()[..], &c].concat());
                let _ = far.s.shutdown(std::net::Shutdown::Write);
                let mut rest = [0u8; 4096];
                while far.s.read(&mut rest).is_ok_and(|n| n > 0) {}
            });
            let t0 = Instant::now();
            let end = run(addr, Some(&public), &me, None, &mut Got::default());
            t.join().unwrap();
            assert!(t0.elapsed() < Duration::from_secs(7), "{seed}: {end:?} after {:?}", t0.elapsed());
        }
    }

    /// A sink that has a view of the mesh, and more to give than a window holds.
    struct Giver {
        mesh: bool,
        takes: bool,
        give: Vec<(Vec<u8>, Vec<u8>)>,
        told: Vec<(Vec<u8>, Vec<[u8; 20]>)>,
        came: usize,
        most: usize,
        was: Vec<String>,
    }

    impl Sink for Giver {
        fn seen(&mut self, _: &[u8; 20]) -> bool {
            true
        }
        fn message(&mut self, _: &[u8; 20], _: &[u8], _: &[u8]) {}
        fn mesh(&mut self) -> bool {
            self.mesh
        }
        fn grafted(&mut self, topic: &[u8]) -> bool {
            self.was.push(format!("grafted {}", String::from_utf8_lossy(topic)));
            self.takes
        }
        fn pruned(&mut self, topic: &[u8]) {
            self.was.push(format!("pruned {}", String::from_utf8_lossy(topic)));
        }
        fn outbox(&mut self) -> Vec<(Vec<u8>, Vec<u8>)> {
            std::mem::take(&mut self.give)
        }
        fn announce(&mut self) -> Vec<(Vec<u8>, Vec<[u8; 20]>)> {
            std::mem::take(&mut self.told)
        }
        fn came(&mut self, bytes: usize) {
            self.came += bytes;
        }
        fn enough(&self) -> Option<&'static str> {
            (self.came > self.most).then_some("too much of it")
        }
    }

    fn giver() -> Giver {
        Giver { mesh: true, takes: true, give: Vec::new(), told: Vec::new(), came: 0, most: usize::MAX, was: Vec::new() }
    }

    /// The peer's gossipsub stream opened in a test (stream 2), and one RPC on it.
    fn open_gossip(far: &mut Far) {
        let mut o = Vec::new();
        mss_line(&mut o, MSS);
        mss_line(&mut o, "/meshsub/1.1.0");
        let mut fr = Vec::new();
        y_frame(&mut fr, Y_DATA, SYN, 2, o.len() as u32, &o);
        far.write(&fr);
        let _ = far.data_of(2);
    }

    fn say_rpc(far: &mut Far, rpc: &[u8]) {
        let mut o = Vec::new();
        put_varint(&mut o, rpc.len() as u64);
        o.extend_from_slice(rpc);
        let mut fr = Vec::new();
        y_frame(&mut fr, Y_DATA, 0, 2, o.len() as u32, &o);
        far.write(&fr);
    }

    /// Yamux: 256 KB are open on a stream at first, and more when the peer says so. (Whoever sends more is hung up on.)
    #[test]
    fn no_more_is_sent_than_the_peer_has_room_for() {
        let topic = "/optimism/8453/3/blocks".to_string();
        let t2 = topic.clone();
        let much: Vec<u8> = (0..700_000u32).map(|i| (i % 253) as u8).collect();
        let m2 = much.clone();
        let (addr, public, t) = peer(SecretKey::from_slice(&[0x74; 32]).unwrap(), move |s, send, recv| {
            let mut far = Far { s, send, recv, plain: Vec::new() };
            open_yamux(&mut far, true);
            // (what came on stream 1 so far: the proposal and the subscription, some hundred bytes)
            let (mut got, mut room) = (Vec::new(), WINDOW as usize);
            loop {
                let (h, d) = far.yframe();
                if h.ty == Y_DATA && h.stream == 1 {
                    got.extend(d);
                    assert!(got.len() <= room, "{} of {room}", got.len());
                }
                let Some((len, n)) = varint(&got) else { continue };
                if got.len() >= n + len as usize {
                    let r = rpc_read(&got[n..n + len as usize]).unwrap();
                    assert_eq!((r.publish.len(), r.publish[0].0, r.publish[0].1 == m2), (1, t2.as_bytes(), true));
                    // and what comes after it: the announcement
                    let mut rest = got[n + len as usize..].to_vec();
                    if rest.is_empty() {
                        rest = far.data_of(1);
                    }
                    let (len, n) = varint(&rest).unwrap();
                    assert_eq!(rpc_read(&rest[n..n + len as usize]).unwrap().ihave, vec![&[3u8; 20][..]]);
                    break;
                }
                // (all but what the words before took of the window)
                if got.len() + 1000 >= room {
                    std::thread::sleep(Duration::from_millis(100));
                    room += 200_000;
                    let mut fr = Vec::new();
                    y_frame(&mut fr, Y_WINDOW, 0, 1, 200_000, &[]);
                    far.write(&fr);
                }
            }
            let mut fr = Vec::new();
            y_frame(&mut fr, Y_GOAWAY, 0, 0, 0, &[]);
            far.write(&fr);
        });
        let me_key = SecretKey::from_slice(&[0x22; 32]).unwrap();
        let topics = vec![topic.clone()];
        let me = Me { tick: Duration::from_millis(20), ..Me::op(&me_key, "a/test", &topics, 1 << 20, Duration::from_secs(30)) };
        let mut sink = Giver { give: vec![(topic.clone().into_bytes(), much)], told: vec![(topic.into_bytes(), vec![[3; 20]])], ..giver() };
        assert_eq!(run(addr, Some(&public), &me, None, &mut sink), End::GoAway);
        t.join().unwrap();
        // one that never reads on is left, and nothing piles up for it meanwhile
        let (addr, public, t) = peer(SecretKey::from_slice(&[0x75; 32]).unwrap(), move |s, send, recv| {
            let mut far = Far { s, send, recv, plain: Vec::new() };
            open_yamux(&mut far, true);
            only_pings(&mut far);
        });
        let topics = vec!["/optimism/8453/3/blocks".to_string()];
        let me = Me { tick: Duration::from_millis(20), ..Me::op(&me_key, "a/test", &topics, 1 << 20, Duration::from_secs(30)) };
        let mut sink = Giver { give: vec![(b"t".to_vec(), vec![1; 300_000])], ..giver() };
        let t0 = Instant::now();
        assert_eq!(run(addr, Some(&public), &me, None, &mut sink), End::Protocol("it does not read what it asked for"));
        assert!(t0.elapsed() < WRITING + Duration::from_secs(3), "{:?}", t0.elapsed());
        t.join().unwrap();
    }

    /// A session that has no place in the mesh subscribes without asking for one, says no to the peer that asks, and asks for it
    /// once there is one. And a peer is left at the byte its owner bears no more of.
    #[test]
    fn who_is_in_the_mesh_is_the_owners_to_say() {
        let topic = "/optimism/8453/3/blocks".to_string();
        let t2 = topic.clone();
        let (addr, public, t) = peer(SecretKey::from_slice(&[0x76; 32]).unwrap(), move |s, send, recv| {
            let mut far = Far { s, send, recv, plain: Vec::new() };
            open_yamux(&mut far, false);
            let mut o = Vec::new();
            mss_line(&mut o, MSS);
            mss_line(&mut o, "/meshsub/1.1.0");
            let mut fr = Vec::new();
            y_frame(&mut fr, Y_DATA, ACK, 1, o.len() as u32, &o);
            far.write(&fr);
            let rpc = |far: &mut Far| {
                let got = far.data_of(1);
                let (len, n) = varint(&got).unwrap();
                assert_eq!(got.len(), n + len as usize);
                let r = rpc_read(&got[n..]).unwrap();
                (r.subs.len(), r.graft.len(), r.prune.len(), r.backoff)
            };
            assert_eq!(rpc(&mut far), (1, 0, 0, 0), "subscribed, and no graft");
            open_gossip(&mut far);
            say_rpc(&mut far, &rpc_graft(&[t2.clone(), "/another".into()]));
            assert_eq!(rpc(&mut far), (0, 0, 1, 60), "no to the one topic that is known");
            // the peer says so much that it is left
            let mut m = Vec::new();
            put_bytes(&mut m, 9, &vec![0; 60_000]);
            for _ in 0..3 {
                say_rpc(&mut far, &m);
            }
            only_pings(&mut far);
        });
        let me_key = SecretKey::from_slice(&[0x22; 32]).unwrap();
        let topics = vec![topic.clone()];
        let me = Me { tick: Duration::from_millis(20), ..Me::op(&me_key, "a/test", &topics, 1 << 20, Duration::from_secs(30)) };
        let mut sink = Giver { mesh: false, takes: false, most: 150_000, ..giver() };
        assert_eq!(run(addr, Some(&public), &me, None, &mut sink), End::Protocol("too much of it"));
        t.join().unwrap();
        assert_eq!(sink.was, vec![format!("grafted {topic}")]);
        // a place in the mesh that is there later is asked for then; and one that the peer asks for is taken as it is
        struct Later(Giver, Instant);
        impl Sink for Later {
            fn seen(&mut self, id: &[u8; 20]) -> bool {
                self.0.seen(id)
            }
            fn message(&mut self, _: &[u8; 20], _: &[u8], _: &[u8]) {}
            fn mesh(&mut self) -> bool {
                self.1.elapsed() > Duration::from_millis(300)
            }
            fn grafted(&mut self, topic: &[u8]) -> bool {
                self.0.grafted(topic)
            }
        }
        // (but one that asked and was told to wait a minute is not asked itself before that is over)
        for (asks, takes) in [(false, true), (true, true), (true, false)] {
            let t2 = topic.clone();
            let (addr, public, t) = peer(SecretKey::from_slice(&[0x77; 32]).unwrap(), move |s, send, recv| {
                let mut far = Far { s, send, recv, plain: Vec::new() };
                open_yamux(&mut far, true); // (the subscription)
                open_gossip(&mut far);
                if asks {
                    say_rpc(&mut far, &rpc_graft(&[t2.clone()]));
                }
                let t0 = Instant::now();
                far.s.set_read_timeout(Some(Duration::from_millis(1200))).unwrap();
                let mut grafts = 0;
                while let Ok(m) = read_frame(far.s) {
                    far.plain.extend(far.recv.decrypt(&[], &m).unwrap());
                    while far.plain.len() >= 12 {
                        let (h, d) = far.yframe();
                        if h.stream == 1 && !d.is_empty() {
                            let (_, n) = varint(&d).unwrap();
                            let r = rpc_read(&d[n..]).unwrap();
                            grafts += r.graft.len();
                            assert!(r.graft.is_empty() || t0.elapsed() > Duration::from_millis(150));
                            assert_eq!(r.prune.len(), !takes as usize);
                        }
                    }
                }
                assert_eq!(grafts, !asks as usize);
            });
            let mut sink = Later(Giver { takes, ..giver() }, Instant::now());
            assert!(matches!(run(addr, Some(&public), &me, None, &mut sink), End::Io(_)));
            t.join().unwrap();
        }
    }

    /// What nobody here subscribed to is passed over, and some thousand messages go into one RPC: it is asked after each whether that
    /// is enough.
    #[test]
    fn what_one_rpc_holds_is_counted_one_by_one() {
        #[derive(Default)]
        struct Few(Vec<Vec<u8>>);
        impl Sink for Few {
            fn seen(&mut self, _: &[u8; 20]) -> bool {
                false
            }
            fn message(&mut self, _: &[u8; 20], topic: &[u8], _: &[u8]) {
                self.0.push(topic.to_vec());
            }
            fn enough(&self) -> Option<&'static str> {
                (self.0.len() > 3).then_some("enough of it")
            }
        }
        let topic = "/optimism/8453/3/blocks".to_string();
        let t2 = topic.clone();
        let (addr, public, t) = peer(SecretKey::from_slice(&[0x78; 32]).unwrap(), move |s, send, recv| {
            let mut far = Far { s, send, recv, plain: Vec::new() };
            open_yamux(&mut far, true);
            open_gossip(&mut far);
            let mut rpc = Vec::new();
            for i in 0..400u32 {
                let mut m = Vec::new();
                put_bytes(&mut m, 2, &i.to_be_bytes());
                put_bytes(&mut m, 4, if i < 200 { format!("{t2}/{i}") } else { t2.clone() }.as_bytes());
                put_bytes(&mut rpc, 2, &m);
            }
            say_rpc(&mut far, &rpc);
            only_pings(&mut far);
        });
        let me_key = SecretKey::from_slice(&[0x22; 32]).unwrap();
        let topics = vec![topic.clone()];
        let me = Me::op(&me_key, "a/test", &topics, 1 << 20, Duration::from_secs(30));
        let mut sink = Few::default();
        assert_eq!(run(addr, Some(&public), &me, None, &mut sink), End::Protocol("enough of it"));
        t.join().unwrap();
        assert_eq!(sink.0, vec![topic.into_bytes(); 4]);
    }

    /// A question of twelve bytes costs little to send: so the answers to thousands of them go together, and what waits for the
    /// peer's window does not go by the byte however he opens it.
    #[test]
    fn thousands_of_small_questions_are_answered_in_a_few_pieces() {
        let topic = "/optimism/8453/3/blocks".to_string();
        let (addr, public, t) = peer(SecretKey::from_slice(&[0x79; 32]).unwrap(), move |s, send, recv| {
            let mut far = Far { s, send, recv, plain: Vec::new() };
            open_yamux(&mut far, true);
            let mut all = 0;
            while all + PIECE < WINDOW as usize {
                all += far.data_of(1).len();
            }
            let many = |ty: u8, flags: u16, stream: u32| {
                let mut o = Vec::new();
                (0..5000).for_each(|_| y_frame(&mut o, ty, flags, stream, 1, &[]));
                o
            };
            let t0 = Instant::now();
            let (mut pieces, mut left) = (0, 20_000);
            (0..4).for_each(|_| far.write(&many(Y_PING, SYN, 0)));
            while left > 0 {
                while far.plain.len() >= 12 {
                    left -= (far.yframe().0.ty == Y_PING) as usize;
                }
                if left > 0 {
                    far.more();
                    pieces += 1;
                }
            }
            assert!(pieces <= 12, "{pieces} pieces for the answers to four");
            // his window by a byte at a time, two hundred thousand times: three quarters of a megabyte wait
            (0..40).for_each(|_| far.write(&many(Y_WINDOW, 0, 1)));
            let mut got = Vec::new();
            while got.iter().sum::<usize>() + PIECE < 200_000 {
                got.push(far.data_of(1).len());
            }
            assert!(got.len() <= 200_000 / PIECE && t0.elapsed() < Duration::from_secs(4), "{got:?} in {:?}", t0.elapsed());
            let mut fr = Vec::new();
            y_frame(&mut fr, Y_GOAWAY, 0, 0, 0, &[]);
            far.write(&fr);
        });
        let me_key = SecretKey::from_slice(&[0x22; 32]).unwrap();
        let topics = vec![topic.clone()];
        let me = Me { tick: Duration::from_millis(20), ..Me::op(&me_key, "a/test", &topics, 1 << 20, Duration::from_secs(30)) };
        let mut sink = Giver { give: vec![(topic.into_bytes(), vec![7; 1_000_000])], ..giver() };
        assert_eq!(run(addr, Some(&public), &me, None, &mut sink), End::GoAway);
        t.join().unwrap();
    }

    /// Who tells nothing new is left only if his owner says so, and is given as long again if not.
    #[test]
    fn one_that_tells_no_news_may_stay_all_the_same() {
        struct Patient(Vec<Instant>);
        impl Sink for Patient {
            fn seen(&mut self, _: &[u8; 20]) -> bool {
                false
            }
            fn message(&mut self, _: &[u8; 20], _: &[u8], _: &[u8]) {}
            fn idle(&mut self) -> bool {
                self.0.push(Instant::now());
                self.0.len() > 3
            }
        }
        let (addr, public, t) = peer(SecretKey::from_slice(&[0x7a; 32]).unwrap(), move |s, send, recv| {
            let mut far = Far { s, send, recv, plain: Vec::new() };
            open_yamux(&mut far, true);
            only_pings(&mut far);
        });
        let me_key = SecretKey::from_slice(&[0x22; 32]).unwrap();
        let topics = vec!["/optimism/8453/3/blocks".to_string()];
        let me = Me { tick: Duration::from_millis(20), ..Me::op(&me_key, "a/test", &topics, 1 << 20, Duration::from_millis(400)) };
        let mut sink = Patient(Vec::new());
        assert_eq!(run(addr, Some(&public), &me, None, &mut sink), End::Idle);
        t.join().unwrap();
        assert!(sink.0.len() == 4 && sink.0.windows(2).all(|w| w[1] - w[0] >= Duration::from_millis(400)), "{:?}", sink.0);
    }

    /// What a stranger says of himself is printed and counted: a short word of it, and no order to a terminal. And no room is kept for
    /// what he once sent.
    #[test]
    fn a_strangers_words_are_cut_short_and_his_bytes_not_kept() {
        assert_eq!((words("\u{1b}[2Jna \"\u{e4}\"\n"), words(&"ab".repeat(500))), ("?[2Jna \"?\"?".into(), "ab".repeat(20)));
        let mut b = vec![1; 4 << 20];
        spare(&mut b);
        assert_eq!(b.len(), 4 << 20, "nothing of what is there goes");
        b.truncate(1000);
        spare(&mut b);
        assert!(b.len() == 1000 && b.capacity() < ROOM, "{}", b.capacity());
        let mut little = Vec::with_capacity(ROOM);
        little.push(1);
        spare(&mut little);
        assert!(little.capacity() >= ROOM, "and it is not made anew for each small message");
    }

    /// A sink that answers one protocol, asks one request, passes one message on, and records the rest.
    #[derive(Default)]
    struct Both {
        got: Got,
        outbox: Vec<(Vec<u8>, Vec<u8>)>,
        hello: Vec<(String, Vec<u8>)>,
        responses: Vec<(String, Vec<u8>)>,
        subs: Vec<(Vec<u8>, bool)>,
        held: Option<([u8; 20], Vec<u8>, Vec<u8>)>,
    }

    impl Sink for Both {
        fn seen(&mut self, id: &[u8; 20]) -> bool {
            self.got.seen(id)
        }
        fn message(&mut self, id: &[u8; 20], topic: &[u8], data: &[u8]) {
            self.got.ids.insert(*id);
            self.got.msgs.push((topic.to_vec(), data.to_vec()));
        }
        fn ready(&mut self) {
            self.got.ready = true;
        }
        fn subscribed(&mut self, topic: &[u8], on: bool) {
            self.subs.push((topic.to_vec(), on));
        }
        fn outbox(&mut self) -> Vec<(Vec<u8>, Vec<u8>)> {
            std::mem::take(&mut self.outbox)
        }
        fn wanted(&mut self, id: &[u8; 20]) -> Option<(Vec<u8>, Vec<u8>)> {
            self.held.as_ref().filter(|h| h.0 == *id).map(|h| (h.1.clone(), h.2.clone()))
        }
        fn request(&mut self, protocol: &str, req: &[u8]) -> Option<Vec<u8>> {
            (protocol == "/test/echo/1").then(|| [&b"echo:"[..], req].concat())
        }
        fn hello(&mut self) -> Vec<(String, Vec<u8>)> {
            std::mem::take(&mut self.hello)
        }
        fn response(&mut self, protocol: &str, resp: &[u8]) {
            self.responses.push((protocol.to_string(), resp.to_vec()));
        }
    }

    #[test]
    fn requests_both_ways_and_a_message_passed_on() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let topics = vec!["/eth2/00000000/beacon_block/ssz_snappy".to_string()];
        let (sk_server, sk_client) = ([0x71u8; 32], [0x72u8; 32]);
        let t2 = topics.clone();
        let server = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let key = SecretKey::from_slice(&sk_server).unwrap();
            let answered = ["/test/echo/1"];
            let me = Me { serve: &answered, tick: Duration::from_millis(20), ..Me::op(&key, "a/server", &t2, 1 << 20, Duration::from_secs(30)) };
            let mut sink = Both { outbox: vec![(t2[0].as_bytes().to_vec(), b"a block".to_vec())], ..Default::default() };
            let end = serve(s, &me, Some(Instant::now() + Duration::from_secs(5)), &mut sink, &mut |_| true);
            (end, sink.subs)
        });
        let key = SecretKey::from_slice(&sk_client).unwrap();
        let me = Me { tick: Duration::from_millis(20), ..Me::op(&key, "a/client", &topics, 1 << 20, Duration::from_secs(30)) };
        let mut sink = Both { hello: vec![("/test/echo/1".into(), b"abc".to_vec()), ("/test/none/1".into(), b"x".to_vec())], ..Default::default() };
        let server_pub = PublicKey::from_secret_key(&Secp256k1::new(), &SecretKey::from_slice(&sk_server).unwrap());
        let end = run(addr, Some(&server_pub), &me, Some(Instant::now() + Duration::from_secs(2)), &mut sink);
        let (s_end, s_subs) = server.join().unwrap();
        assert_eq!((end, s_end), (End::Deadline, End::GoAway));
        // our request answered; one the peer does not speak, refused (an empty answer)
        let mut r = sink.responses.clone();
        r.sort();
        assert_eq!(r, vec![("/test/echo/1".to_string(), b"echo:abc".to_vec()), ("/test/none/1".to_string(), Vec::new())]);
        // the server's message came, and the server was told of the client's subscription
        assert_eq!(sink.got.msgs, vec![(topics[0].as_bytes().to_vec(), b"a block".to_vec())]);
        assert!(s_subs.contains(&(topics[0].as_bytes().to_vec(), true)));
    }

    #[test]
    fn over_mplex_when_the_peer_speaks_no_yamux() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let topics = vec!["/eth2/00000000/beacon_block/ssz_snappy".to_string()];
        let (sk_server, sk_client) = ([0x74u8; 32], [0x75u8; 32]);
        let t2 = topics.clone();
        // a message over mplex's mebibyte a frame: it travels in two
        let big: Vec<u8> = (0..1_500_000u32).map(|i| (i % 251) as u8).collect();
        let b2 = big.clone();
        let server = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let key = SecretKey::from_slice(&sk_server).unwrap();
            let answered = ["/test/echo/1"];
            let only_mplex = [MPLEX];
            let me = Me { serve: &answered, tick: Duration::from_millis(20), muxers: &only_mplex, ..Me::op(&key, "a/server", &t2, 4 << 20, Duration::from_secs(30)) };
            let mut sink = Both { outbox: vec![(t2[0].as_bytes().to_vec(), b2)], ..Default::default() };
            let end = serve(s, &me, Some(Instant::now() + Duration::from_secs(5)), &mut sink, &mut |_| true);
            (end, sink.subs)
        });
        let key = SecretKey::from_slice(&sk_client).unwrap();
        let me = Me { tick: Duration::from_millis(20), ..Me::op(&key, "a/client", &topics, 4 << 20, Duration::from_secs(30)) };
        let mut sink = Both { hello: vec![("/test/echo/1".into(), b"over mplex".to_vec())], ..Default::default() };
        let server_pub = PublicKey::from_secret_key(&Secp256k1::new(), &SecretKey::from_slice(&sk_server).unwrap());
        let end = run(addr, Some(&server_pub), &me, Some(Instant::now() + Duration::from_secs(2)), &mut sink);
        let (_, s_subs) = server.join().unwrap();
        assert_eq!(end, End::Deadline);
        assert_eq!(sink.responses, vec![("/test/echo/1".to_string(), b"echo:over mplex".to_vec())]);
        assert_eq!(sink.got.msgs.len(), 1);
        assert!(sink.got.msgs[0].1 == big, "the large message whole");
        assert!(s_subs.contains(&(topics[0].as_bytes().to_vec(), true)));
    }

    #[test]
    fn a_message_asked_for_by_its_id_is_sent() {
        let topic = "/optimism/8453/3/blocks".to_string();
        let t2 = topic.clone();
        let (addr, public, t) = peer(SecretKey::from_slice(&[0x73; 32]).unwrap(), move |s, send, recv| {
            let mut far = Far { s, send, recv, plain: Vec::new() };
            open_yamux(&mut far, true);
            let mut o = Vec::new();
            mss_line(&mut o, MSS);
            mss_line(&mut o, "/meshsub/1.1.0");
            let mut fr = Vec::new();
            y_frame(&mut fr, Y_DATA, SYN, 2, o.len() as u32, &o);
            far.write(&fr);
            let _ = far.data_of(2);
            // IWANT [the id of a message the listener holds, and one it does not]
            let mut iw = Vec::new();
            put_bytes(&mut iw, 1, &[5u8; 20]);
            put_bytes(&mut iw, 1, &[6u8; 20]);
            let mut control = Vec::new();
            put_bytes(&mut control, 2, &iw);
            let mut rpc = Vec::new();
            put_bytes(&mut rpc, 3, &control);
            let mut o = Vec::new();
            put_varint(&mut o, rpc.len() as u64);
            o.extend_from_slice(&rpc);
            let mut fr = Vec::new();
            y_frame(&mut fr, Y_DATA, 0, 2, o.len() as u32, &o);
            far.write(&fr);
            // the listener publishes the one it holds, on its own stream
            let got = far.data_of(1);
            let (len, n) = varint(&got).unwrap();
            let r = rpc_read(&got[n..n + len as usize]).unwrap();
            assert_eq!(r.publish, vec![(t2.as_bytes(), &b"held"[..])]);
            let mut fr = Vec::new();
            y_frame(&mut fr, Y_GOAWAY, 0, 0, 0, &[]);
            far.write(&fr);
        });
        let me_key = SecretKey::from_slice(&[0x22; 32]).unwrap();
        let topics = vec![topic.clone()];
        let me = Me { tick: Duration::from_millis(20), ..Me::op(&me_key, "a/test", &topics, 1 << 20, Duration::from_secs(30)) };
        let mut sink = Both { held: Some(([5u8; 20], topic.as_bytes().to_vec(), b"held".to_vec())), ..Default::default() };
        let end = run(addr, Some(&public), &me, None, &mut sink);
        t.join().unwrap();
        assert_eq!(end, End::GoAway);
    }

    #[test]
    fn a_prune_is_answered_by_a_graft_after_its_backoff() {
        assert_eq!(regraft_after(0), Duration::from_secs(61), "none named: gossipsub's minute");
        assert_eq!(regraft_after(1), Duration::from_secs(61), "never sooner than a minute");
        assert_eq!(regraft_after(120), Duration::from_secs(121));
        assert_eq!(regraft_after(u64::MAX), Duration::from_secs(901), "never later than a quarter of an hour");
    }
}
