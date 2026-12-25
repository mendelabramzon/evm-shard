//! One session with one node: the handshake, Hello (`eth` and `snap` offered), the node's Status said back to it,
//! and then requests, each waited for.
//!
//! Blocking, one thread a session, as cochain's listeners are. While an answer is waited for, whatever else the
//! node sends is dealt with as a peer that holds nothing deals with it: a ping gets its pong, a request an empty
//! answer, gossip is dropped.
//!
//! What is not urgent need not be waited for: its requests are laid by ([`Peer::lay_by`]), their answers kept whenever they
//! come, and looked for now and then ([`Peer::laid`]). Meanwhile the session is free for what is urgent.
//!
//! Message ids: the base protocol has 0x00..0x0f; the capabilities both sides have follow in the order of their
//! names, each taking as many ids as its version has messages. `eth` comes first (`eth/68`: 17 ids, `eth/69` and
//! `eth/70`: 18, `eth/71`: 20, `eth/72`: 22), `snap` after it.

use crate::{receipts, snap};
use shard_p2p::ecies::{new_key, pub64, random, secp};
use shard_p2p::frame::Frames;
use shard_p2p::handshake::{make_auth, read_ack, secrets, size_of};
use shard_p2p::nodes::Node;
use shard_p2p::wire;
use shard_base::rlp;
use shard_base::keccak::keccak256;
use secp256k1::{PublicKey, SecretKey};
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Why a session did not begin, or ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fail {
    /// No connection, or it broke: the kind of the error.
    Io(String),
    Handshake(&'static str),
    /// The node said goodbye: its reason (`wire::reason`; 4, "too many peers", is the common one).
    Disconnected(u64),
    Protocol(&'static str),
    /// No version of `eth` in common.
    NoEth,
    /// Its Status names another network.
    OtherNetwork(u64),
    /// No answer in time.
    Timeout,
    /// An answer larger than is taken in this session ([`Peer::holds`]): it was read past, and the session goes on.
    Large,
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fail::Io(e) => write!(f, "{e}"),
            Fail::Handshake(w) | Fail::Protocol(w) => write!(f, "{w}"),
            Fail::Disconnected(r) => write!(f, "it left: {}", wire::reason(*r)),
            Fail::NoEth => write!(f, "no eth in common"),
            Fail::OtherNetwork(n) => write!(f, "of network {n}"),
            Fail::Timeout => write!(f, "no answer in time"),
            Fail::Large => write!(f, "an answer larger than is taken"),
        }
    }
}

fn io(e: std::io::Error) -> Fail {
    Fail::Io(e.kind().to_string())
}

/// So long is waited for the connection; and then for the first word, all of it.
const CONNECT: Duration = Duration::from_secs(4);
/// The handshake, Hello and Status together take no longer.
const GREET: Duration = Duration::from_secs(8);
/// A frame, and a message once inflated, larger than this ends the session (the nodes' own bound is 10 MiB): unless its owner said
/// less ([`Peer::holds`]); and until the greeting is over, in which nothing is large, no more than this is taken.
const MAX_MESSAGE: usize = 16 << 20;
const MAX_GREETING: usize = 1 << 20;
/// What a message costs beside its bytes, as if it had so many more: there may be thousands of a few bytes.
const EACH: usize = 1024;
/// A Status is a couple of hundred bytes. One larger is not a Status, and is not said back.
const MAX_STATUS: usize = 2048;
/// No header is as long as this (of the chains known here the longest are those of BNB Smart Chain that name its validators: 2.3 KB,
/// and with as many as can vote 5 KB). An ear is given none that is, since what it hears it may keep: a message has room for one of
/// 16 MB, which takes a fraction of that on the way.
pub const MAX_HEADER: usize = 16 << 10;
/// An answer may be this much larger than the bytes asked for (a proof's nodes, the one item past the limit).
const SLACK: usize = 256 << 10;
/// An account asked for alone: its proof (a dozen nodes) and the account. A slot asked for alone comes with the proofs of
/// both ends of its run: no more either.
const ACCOUNT_ANSWER: usize = 64 << 10;
/// Codes asked for together, and the most that is taken for them.
const CODES: (u64, usize) = (4 << 20, 8 << 20);
/// What has come is read for no longer than this at a time ([`Peer::laid`]).
const LOOK: Duration = Duration::from_millis(1);
/// One block's receipts (the largest blocks there are have a few of these MiB; an answer is cut by the node before that).
const RECEIPTS_ANSWER: usize = 8 << 20;
/// Answers waited for together are held up to this, all of them.
const MAX_HELD: usize = 128 << 20;
/// Transactions handed over in one answer: no more bytes than this (the nodes' own soft limit).
const MAX_SERVED: usize = 2 << 20;
/// Transactions kept to hand over if asked: no more bytes than this.
const MAX_KEPT: usize = 64 << 20;
/// A node that said nothing for so long is asked whether it is there (they ping each other every 15 s); one that says nothing for as
/// long after that is not.
const SILENCE: Duration = Duration::from_secs(25);

/// The versions of `eth` offered, and how many message ids each takes.
pub const ETH_VERSIONS: [u64; 5] = [68, 69, 70, 71, 72];

fn eth_ids(version: u64) -> u64 {
    match version {
        ..=68 => 17,
        69 | 70 => 18,
        71 => 20,
        _ => 22,
    }
}

/// `eth/71`'s messages (EIP-8159), counted from `eth`'s first id.
const GET_BLOCK_ACCESS_LISTS: u64 = wire::ETH + 0x12;
const BLOCK_ACCESS_LISTS: u64 = wire::ETH + 0x13;
const GET_CELLS: u64 = wire::ETH + 0x14;

/// Hello's data: the base protocol's version 5, who we are, `eth` in the versions of `eths` and `snap` in those of
/// `snaps`, no listening port, our node id.
fn hello(client: &str, eths: &[u64], snaps: &[u64], node: &[u8; 64]) -> Vec<u8> {
    let (mut caps, mut items, mut out) = (Vec::new(), Vec::new(), Vec::new());
    for (name, versions) in [(&b"eth"[..], eths), (&b"snap"[..], snaps)] {
        for v in versions {
            let mut cap = Vec::new();
            rlp::put_bytes(name, &mut cap);
            rlp::put_num(*v, &mut cap);
            rlp::put_list(&cap, &mut caps);
        }
    }
    rlp::put_num(5, &mut items);
    rlp::put_bytes(client.as_bytes(), &mut items);
    rlp::put_list(&caps, &mut items);
    rlp::put_num(0, &mut items);
    rlp::put_bytes(node, &mut items);
    rlp::put_list(&items, &mut out);
    out
}

/// The hashes of a `[request-id, [hash..]]` request (4,096 at the most).
fn asked_hashes(msg: &[u8]) -> Option<Vec<[u8; 32]>> {
    let (outer, _) = rlp::item(msg)?;
    let mut f = outer.list.then_some(outer.body)?;
    rlp::take(&mut f)?.uint()?;
    let list = rlp::take(&mut f)?;
    let (mut h, mut out) = (list.list.then_some(list.body)?, Vec::new());
    while !h.is_empty() && out.len() < 4096 {
        out.push(rlp::take(&mut h)?.bytes()?.try_into().ok()?);
    }
    Some(out)
}

/// The head a Status names: its hash and, since `eth/69`, its number (`eth/68`: `[version, network, difficulty,
/// head, genesis, fork]`; `eth/69` on: `[version, network, genesis, fork, earliest, latest, latest's hash]` -- Polygon's
/// nodes say the difficulty before the genesis there too: the fork, the one list in it, is what the rest is counted from).
pub fn status_head(status: &[u8], eth: u64) -> Option<([u8; 32], Option<u64>)> {
    let (it, _) = rlp::item(status)?;
    let (mut f, mut items) = (it.list.then_some(it.body)?, Vec::new());
    while !f.is_empty() && items.len() < 12 {
        items.push(rlp::take(&mut f)?);
    }
    if eth <= 68 {
        Some((items.get(3)?.bytes()?.try_into().ok()?, None))
    } else {
        let fork = items.iter().position(|x| x.list)?;
        Some((items.get(fork + 3)?.bytes()?.try_into().ok()?, Some(items.get(fork + 2)?.uint()?)))
    }
}

/// Whoever hears the blocks that a node tells of, on the networks whose nodes still tell each other of blocks (Polygon, BSC:
/// the consensus is the client's own). A node tells of each block once: with the whole block, before it has run it, or by its
/// hash, when it has.
pub trait Ear: Send {
    /// The node says that it has these blocks. Returned: those whose headers it is to be asked for ([`Ear::header`] gets them).
    fn named(&mut self, blocks: &[([u8; 32], u64)]) -> Vec<[u8; 32]>;
    /// A block's header, as it came. `sent`: with a whole block that nobody asked for.
    fn header(&mut self, raw: &[u8], sent: bool);
    /// Asked again and again while nothing else is asked of the node: the headers it is to be asked for now, each by where a run
    /// of them begins and how many there are ([`Ear::header`] gets them).
    fn wants(&mut self) -> Vec<(Start, u64)> {
        Vec::new()
    }
    /// Whether the node has nothing more to say that is new: the session ends.
    fn tired(&self) -> bool {
        false
    }
}

/// Headers asked for on an ear's behalf, and not yet come, at the most.
const EAR_ASKED: usize = 64;

/// Where a run of headers begins.
#[derive(Clone, Copy, Debug)]
pub enum Start {
    Hash([u8; 32]),
    Number(u64),
}

/// A request sent whose answer has not been waited for yet.
#[derive(Clone, Copy, Debug)]
pub struct Pending {
    request: u64,
    answer: u64,
    /// The answer is taken up to this size: what was asked for bounds what is held.
    max: usize,
    sent: Instant,
}

/// A request laid by, and its answer once it came.
struct Laid {
    answer: u64,
    max: usize,
    /// It is not kept past this.
    until: Instant,
    came: Option<Vec<u8>>,
}

/// The transactions this side passed on to a node, and what the node made of them. A node asks for a transaction
/// it was told of only if nobody gave it first: what it asks for is what this side brought it before the rest of
/// its peers did.
#[derive(Default)]
pub struct Relay {
    held: HashMap<[u8; 32], Vec<u8>>,
    order: VecDeque<[u8; 32]>,
    /// The bytes of `held`.
    bytes: usize,
    /// Transactions announced to the node; of them, those it asked for, and those handed over.
    pub announced: u64,
    pub asked: u64,
    pub served: u64,
    /// Transactions the node announced to this side (it announces what it believes this side lacks), and of them
    /// those this side had announced to it already.
    pub theirs: u64,
    pub theirs_known: u64,
}

/// Announced transactions are kept, to be handed over when asked for, up to this many.
const RELAY_HELD: usize = 32_768;

/// Transactions sent whole in one message that are looked at for a [`Lookout`]: the nodes send some hundred kilobytes at a time,
/// a thousand transactions or so. Somebody else may put sixteen million of one byte into a message.
const LOOKED_AT: usize = 4096;

/// Transactions that somebody looks out for, in all his sessions at once ([`Peer::look_out`]): a node that tells of one of them
/// -- names it, or sends it whole unasked -- is written down here, with the time. A node does not tell whoever gave it one, so
/// one that was not given a transaction and tells of it has it from the network.
#[derive(Default)]
pub struct Lookout {
    /// How many are looked for. (None: what the nodes send is not even read for it.)
    some: AtomicUsize,
    told: Mutex<HashMap<[u8; 32], Vec<(SocketAddr, Instant)>>>,
}

impl Lookout {
    pub fn look(&self, hash: [u8; 32]) {
        let mut g = self.told.lock().unwrap();
        g.entry(hash).or_default();
        self.some.store(g.len(), Relaxed);
    }

    /// It is looked for no longer, and what was heard of it is forgotten.
    pub fn leave(&self, hash: &[u8; 32]) {
        let mut g = self.told.lock().unwrap();
        g.remove(hash);
        self.some.store(g.len(), Relaxed);
    }

    /// Who told of it, each with the first time it did, in that order.
    pub fn told(&self, hash: &[u8; 32]) -> Vec<(SocketAddr, Instant)> {
        self.told.lock().unwrap().get(hash).cloned().unwrap_or_default()
    }

    /// (Whoever holds what is told here waits for this: so no more hashes come at a time than a message of the nodes' has.)
    fn heard(&self, by: SocketAddr, hashes: impl Iterator<Item = [u8; 32]>) {
        let (mut g, now) = (self.told.lock().unwrap(), Instant::now());
        for h in hashes {
            if let Some(who) = g.get_mut(&h).filter(|who| who.iter().all(|w| w.0 != by)) {
                who.push((by, now));
            }
        }
    }
}

/// A transaction as it stands in a list of them: a typed one as a string, a legacy one as the list it is.
fn put_tx(raw: &[u8], out: &mut Vec<u8>) {
    if raw.first().is_some_and(|b| *b < 0x80) {
        rlp::put_bytes(raw, out);
    } else {
        out.extend_from_slice(raw);
    }
}

/// What a node may send that nobody asked for, in bytes: so many at once, and so many more each second.
struct Purse {
    left: f64,
    at: Instant,
    most: f64,
    each_second: f64,
}

impl Purse {
    fn pays(&mut self, bytes: usize, now: Instant) -> bool {
        let has = (self.left + now.duration_since(self.at).as_secs_f64() * self.each_second).min(self.most);
        (self.left, self.at) = (has - bytes as f64, now);
        self.left >= 0.0
    }
}

pub struct Peer {
    s: TcpStream,
    frames: Frames,
    buf: Vec<u8>,
    /// The size of the frame whose header was read and whose body has not come whole yet.
    frame: Option<(usize, bool)>,
    said_hello: bool,
    request: u64,
    /// The requests whose answers are kept when they come, by their ids.
    laid: HashMap<u64, Laid>,
    /// What is there is read, and nothing waited for.
    looks: bool,
    /// An answer is waited for.
    waits: bool,
    pub addr: SocketAddr,
    /// As the node names itself.
    pub client: String,
    /// The version of `eth` agreed.
    pub eth: u64,
    /// The version of `snap` agreed (0: the node does not speak it).
    pub snap: u64,
    /// The node's Status, as it came.
    pub status: Vec<u8>,
    /// Bytes sent and received (frames as they travel), requests answered, and the time the answers took.
    pub sent: u64,
    pub received: u64,
    /// The bytes of the messages that answered nothing asked, unpacked.
    pub unasked: u64,
    pub answered: u64,
    pub waited: Duration,
    pub relay: Relay,
    ear: Option<Box<dyn Ear>>,
    /// The requests made for it; and those it wanted, with how many headers each was for.
    ear_asked: VecDeque<u64>,
    ear_wanted: VecDeque<(u64, u64)>,
    /// How many bytes had come when that was last looked at, since when it is no more, and when the node was asked whether it is there.
    quiet: (u64, Instant, Option<Instant>),
    silence: Duration,
    /// The largest message that is taken, packed or unpacked; and what may come that nobody asked for (None: whatever does).
    largest: usize,
    purse: Option<Purse>,
    /// Gone when the session is: whoever holds a `Weak` of it knows whether there still is one with this node.
    pub live: std::sync::Arc<()>,
    lookout: Option<Arc<Lookout>>,
}

/// A request for `amount` headers from `from` on, but for its number.
fn get_headers(from: Start, amount: u64, reverse: bool) -> Vec<u8> {
    get_headers_apart(from, amount, 0, reverse)
}

/// The same, so many blocks left out between one and the next.
fn get_headers_apart(from: Start, amount: u64, skip: u64, reverse: bool) -> Vec<u8> {
    let (mut q, mut rest) = (Vec::new(), Vec::new());
    match from {
        Start::Hash(h) => rlp::put_bytes(&h, &mut q),
        Start::Number(n) => rlp::put_num(n, &mut q),
    }
    rlp::put_num(amount, &mut q);
    rlp::put_num(skip, &mut q);
    rlp::put_num(reverse as u64, &mut q);
    rlp::put_list(&q, &mut rest);
    rest
}

/// Bytes of an answer of `amount` headers, at the most.
fn headers_size(amount: u64) -> usize {
    (amount as usize).saturating_mul(2048).saturating_add(SLACK)
}

impl Peer {
    /// A session with `node`: connected, greeted, its Status said back. `snaps`: the versions of `snap` offered.
    /// `network`: a node of another network is left.
    pub fn dial(node: &Node, key: &SecretKey, client: &str, snaps: &[u64], network: Option<u64>) -> Result<Peer, Fail> {
        Self::dial_with(node, key, client, &ETH_VERSIONS, snaps, network)
    }

    /// The same, offering `eth` in the versions of `eths` only.
    pub fn dial_with(node: &Node, key: &SecretKey, client: &str, eths: &[u64], snaps: &[u64], network: Option<u64>) -> Result<Peer, Fail> {
        let addr = SocketAddr::V4(node.addr);
        let mut s = TcpStream::connect_timeout(&addr, CONNECT).map_err(io)?;
        let (soon, until) = (Instant::now() + CONNECT, Instant::now() + GREET);
        let _ = s.set_nodelay(true);
        let _ = s.set_write_timeout(Some(CONNECT));
        // the handshake: auth out, ack back
        let (eph, mut nonce) = (new_key(), [0u8; 32]);
        random(&mut nonce);
        let auth = make_auth(key, &node.key, &eph, &nonce);
        s.write_all(&auth).map_err(io)?;
        let mut ack = vec![0u8; 2];
        read_by(&mut s, &mut ack, soon)?;
        let size = size_of(&[ack[0], ack[1]]);
        if !(shard_p2p::ecies::OVERHEAD..=4096).contains(&size) {
            return Err(Fail::Handshake("an ack of no ack's size"));
        }
        ack.resize(2 + size, 0);
        read_by(&mut s, &mut ack[2..], soon)?;
        let (remote_eph, remote_nonce) = read_ack(key, &ack).ok_or(Fail::Handshake("the ack does not open"))?;
        let frames = Frames::new(secrets(true, &eph, &remote_eph, &nonce, &remote_nonce, &auth, &ack));
        let mut p = Peer {
            s,
            frames,
            buf: Vec::new(),
            frame: None,
            said_hello: false,
            request: 0,
            laid: HashMap::new(),
            looks: false,
            waits: false,
            addr,
            client: String::new(),
            eth: 0,
            snap: 0,
            status: Vec::new(),
            sent: 0,
            received: 0,
            unasked: 0,
            answered: 0,
            waited: Duration::ZERO,
            relay: Relay::default(),
            ear: None,
            ear_asked: VecDeque::new(),
            ear_wanted: VecDeque::new(),
            quiet: (0, Instant::now(), None),
            silence: SILENCE,
            largest: MAX_GREETING,
            purse: None,
            live: Default::default(),
            lookout: None,
        };
        p.greet(key, client, eths, snaps, network, until)?;
        p.largest = MAX_MESSAGE;
        Ok(p)
    }

    /// From now on a message of more than `largest` bytes ends the session, and so does more of what nobody asked for than `saved`
    /// bytes at once and `each_second` beside: for one who asks for little, of nodes that anybody may have put there. (An Ethereum
    /// node tells of every transaction and every block that it hears of, and rightly.)
    ///
    /// A larger one that comes while an answer is waited for is read past, and paid for as if nobody had asked for it ([`Fail::Large`]):
    /// that a block's receipts are so long is nothing against the node that has them.
    pub fn holds(&mut self, largest: usize, saved: u64, each_second: u64) {
        self.largest = largest;
        self.purse = Some(Purse { left: saved as f64, at: Instant::now(), most: saved as f64, each_second: each_second as f64 });
    }

    fn greet(&mut self, key: &SecretKey, client: &str, eths: &[u64], snaps: &[u64], network: Option<u64>, until: Instant) -> Result<(), Fail> {
        let me = pub64(&PublicKey::from_secret_key(secp(), key));
        self.send(wire::HELLO, &hello(client, eths, snaps, &me), false)?;
        loop {
            let (id, msg) = self.recv(until)?.ok_or(Fail::Timeout)?;
            match id {
                wire::DISCONNECT => return Err(Fail::Disconnected(wire::read_disconnect(&msg).unwrap_or(0xff))),
                wire::HELLO if !self.said_hello => {
                    let h = wire::read_hello(&msg).ok_or(Fail::Protocol("Hello does not read"))?;
                    let Some(eth) = wire::shared_eth(eths, &h.caps) else {
                        let _ = self.send(wire::DISCONNECT, &wire::disconnect(0x03), true);
                        return Err(Fail::NoEth);
                    };
                    self.snap = h.caps.iter().filter(|(n, v)| n == "snap" && snaps.contains(v)).map(|(_, v)| *v).max().unwrap_or(0);
                    (self.said_hello, self.eth, self.client) = (true, eth, h.client);
                }
                _ if !self.said_hello => return Err(Fail::Protocol("a message before Hello")),
                wire::PING => self.send(wire::PONG, &[0xc0], true)?,
                // its own Status, said back: the same network, genesis, fork and head -- by construction
                wire::STATUS => {
                    if msg.len() > MAX_STATUS {
                        return Err(Fail::Protocol("a Status too large to be one"));
                    }
                    let net = wire::status_network(&msg).ok_or(Fail::Protocol("a Status does not read"))?;
                    if network.is_some_and(|n| n != net) {
                        let _ = self.send(wire::DISCONNECT, &wire::disconnect(0x03), true);
                        return Err(Fail::OtherNetwork(net));
                    }
                    self.send(wire::STATUS, &msg, true)?;
                    // BSC's nodes wait, in `eth/68`, for one message more ("send this side transactions")
                    if net == 56 && self.eth == 68 {
                        self.send(wire::UPGRADE_STATUS, &wire::upgrade_status(), true)?;
                    }
                    self.status = msg;
                    return Ok(());
                }
                _ => {}
            }
        }
    }

    /// The first id of `snap`'s messages in this session.
    fn snap_base(&self) -> u64 {
        wire::ETH + eth_ids(self.eth)
    }

    /// The head the node named in its Status.
    pub fn head(&self) -> Option<([u8; 32], Option<u64>)> {
        status_head(&self.status, self.eth)
    }

    fn send(&mut self, id: u64, data: &[u8], compress: bool) -> Result<(), Fail> {
        let msg = wire::message(id, data, compress);
        if msg.len() > shard_p2p::frame::MAX_DATA {
            return Err(Fail::Protocol("a message larger than a frame holds"));
        }
        let mut out = Vec::with_capacity(msg.len() + 64);
        self.frames.write(&msg, &mut out);
        self.sent += out.len() as u64;
        self.s.write_all(&out).map_err(io)
    }

    /// Reads until `buf` holds `n` bytes. Ok(false): `until` came first (what came stays in `buf`) -- or, for one who only
    /// looks, there is no more yet.
    fn fill(&mut self, n: usize, until: Instant) -> Result<bool, Fail> {
        let mut chunk = [0u8; 64 << 10];
        while self.buf.len() < n {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            let want = (n - self.buf.len()).min(chunk.len());
            let got = if self.looks {
                // (for this one read alone: what is sent is waited for as ever)
                self.s.set_nonblocking(true).map_err(io)?;
                let got = self.s.read(&mut chunk[..want]);
                self.s.set_nonblocking(false).map_err(io)?;
                got
            } else {
                let _ = self.s.set_read_timeout(Some(left.max(Duration::from_millis(1))));
                self.s.read(&mut chunk[..want])
            };
            match got {
                Ok(0) => return Err(Fail::Io("closed".into())),
                Ok(k) => {
                    self.received += k as u64;
                    self.buf.extend_from_slice(&chunk[..k]);
                }
                Err(e) if self.looks && e.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted) => {}
                Err(e) => return Err(io(e)),
            }
        }
        Ok(true)
    }

    /// The next message: its id and data. Ok(None): none came whole before `until`.
    fn recv(&mut self, until: Instant) -> Result<Option<(u64, Vec<u8>)>, Fail> {
        let (size, waited) = match self.frame {
            Some(of) => of,
            None => {
                if !self.fill(32, until)? {
                    return Ok(None);
                }
                let head: [u8; 32] = self.buf[..32].try_into().unwrap();
                let size = self.frames.read_header(&head).ok_or(Fail::Protocol("a frame's header does not authenticate"))?;
                if size > if self.waits { MAX_MESSAGE } else { self.largest } {
                    return Err(Fail::Protocol("a frame larger than is taken"));
                }
                self.buf.drain(..32);
                self.frame = Some((size, self.waits));
                (size, self.waits)
            }
        };
        let total = Frames::body_len(size);
        if !self.fill(total, until)? {
            return Ok(None);
        }
        // (it is all that was read: `fill` reads no further. So it is taken and not copied, and what a large one needed is not kept)
        let mut body = std::mem::take(&mut self.buf);
        self.frame = None;
        let data = self.frames.read_body(&mut body, size).ok_or(Fail::Protocol("a frame does not authenticate"))?;
        // (it is not even unpacked. This counts what came over the line, whatever was made of it)
        if let Some(p) = self.purse.as_mut().filter(|_| waited && (size > self.largest || wire::unpacked(data).is_some_and(|n| n > self.largest))) {
            return Err(if p.pays(size + EACH, Instant::now()) { Fail::Large } else { Fail::Protocol("more that nobody asked for than is taken") });
        }
        let mut parsed = wire::parse_within(data, self.said_hello, self.largest);
        if !self.said_hello {
            // before Hello nothing is compressed -- but a node that is full may say goodbye either way, and a
            // compressed goodbye reads, uncompressed, as a goodbye with another reason: the compressed reading is
            // taken wherever it holds (a goodbye is a few bytes; an uncompressed one does not inflate)
            let packed = wire::parse_within(data, true, 64).filter(|(id, _)| *id == wire::DISCONNECT);
            if packed.is_some() && parsed.as_ref().is_none_or(|(id, _)| *id == wire::DISCONNECT) {
                parsed = packed;
            }
        }
        parsed.map(Some).ok_or(Fail::Protocol("a message does not read"))
    }

    /// A message that is not waited for at this moment: the answer of a request laid by is kept, the rest dealt with.
    fn beside(&mut self, id: u64, msg: Vec<u8>) -> Result<(), Fail> {
        let laid = if self.laid.is_empty() { None } else { wire::request_id(&msg) };
        if let Some(l) = laid.and_then(|r| self.laid.get_mut(&r)).filter(|l| l.answer == id && l.came.is_none()) {
            if msg.len() > l.max {
                return Err(Fail::Protocol("an answer larger than was asked for"));
            }
            l.came = Some(msg);
            return Ok(());
        }
        self.other(id, &msg)
    }

    /// A message that answers nothing asked.
    fn other(&mut self, id: u64, msg: &[u8]) -> Result<(), Fail> {
        self.unasked += msg.len() as u64;
        if self.purse.as_mut().is_some_and(|p| !p.pays(msg.len() + EACH, Instant::now())) {
            return Err(Fail::Protocol("more that nobody asked for than is taken"));
        }
        // whose id it is depends on the version of `eth` agreed: past its last id the ids are `snap`'s
        let base = self.snap_base();
        if id >= base {
            return match (snap::empty_answer(id - base), wire::request_id(msg)) {
                (Some((answer, rest)), Some(r)) if self.snap != 0 => {
                    let (mut items, mut out) = (Vec::new(), Vec::new());
                    rlp::put_num(r, &mut items);
                    items.extend_from_slice(rest);
                    rlp::put_list(&items, &mut out);
                    self.send(base + answer, &out, true)
                }
                _ => Ok(()),
            };
        }
        match id {
            wire::DISCONNECT => Err(Fail::Disconnected(wire::read_disconnect(msg).unwrap_or(0xff))),
            wire::PING => self.send(wire::PONG, &[0xc0], true),
            // transactions this side announced, asked for: handed over (a typed one travels as a string, a legacy one
            // as the list it is)
            wire::GET_POOLED => {
                let (Some(r), Some(hashes)) = (wire::request_id(msg), asked_hashes(msg)) else { return Err(Fail::Protocol("a request does not read")) };
                let (mut txs, mut items, mut out, mut given) = (Vec::new(), Vec::new(), Vec::new(), std::collections::HashSet::new());
                for h in &hashes {
                    self.relay.asked += 1;
                    if !given.insert(*h) {
                        continue;
                    }
                    if let Some(raw) = self.relay.held.get(h).filter(|raw| txs.len() + raw.len() + 9 <= MAX_SERVED) {
                        self.relay.served += 1;
                        put_tx(raw, &mut txs);
                    }
                }
                rlp::put_num(r, &mut items);
                rlp::put_list(&txs, &mut items);
                rlp::put_list(&items, &mut out);
                self.send(wire::POOLED, &out, true)
            }
            // what the node announces: counted (it tells this side what it believes this side lacks)
            wire::NEW_POOLED => {
                let mut told = Vec::new();
                if wire::read_announce(msg, &mut told) {
                    self.relay.theirs += told.len() as u64;
                    self.relay.theirs_known += told.iter().filter(|a| self.relay.held.contains_key(&a.hash)).count() as u64;
                    if let Some(l) = self.lookout.as_ref().filter(|l| l.some.load(Relaxed) > 0) {
                        l.heard(self.addr, told.iter().map(|a| a.hash));
                    }
                }
                Ok(())
            }
            // what it sends whole, unasked: read only for what somebody looks out for
            wire::TRANSACTIONS => {
                if let Some(l) = self.lookout.as_ref().filter(|l| l.some.load(Relaxed) > 0) {
                    let mut hashes = Vec::new();
                    wire::read_txs(msg, false, |raw| {
                        if hashes.len() < LOOKED_AT {
                            hashes.push(keccak256(raw));
                        }
                    });
                    l.heard(self.addr, hashes.into_iter());
                }
                Ok(())
            }
            // the blocks it tells of, where somebody listens
            wire::NEW_BLOCK_HASHES | wire::NEW_BLOCK | wire::BLOCK_HEADERS => match self.ear.take() {
                Some(mut ear) => {
                    let heard = self.hear(&mut *ear, id, msg);
                    self.ear = Some(ear);
                    heard
                }
                None => Ok(()),
            },
            // what else it asks of this side: nothing is held
            wire::GET_BLOCK_HEADERS | wire::GET_BLOCK_BODIES | wire::GET_RECEIPTS | GET_BLOCK_ACCESS_LISTS | GET_CELLS => match wire::request_id(msg) {
                Some(r) => self.send(id + 1, &wire::empty_reply(r), true),
                None => Err(Fail::Protocol("a request does not read")),
            },
            _ => Ok(()),
        }
    }

    /// From now on `ear` hears the blocks that the node tells of.
    pub fn listen(&mut self, ear: Box<dyn Ear>) {
        self.ear = Some(ear);
    }

    /// A block the node tells of, or a header asked for on the ear's behalf.
    fn hear(&mut self, ear: &mut dyn Ear, id: u64, msg: &[u8]) -> Result<(), Fail> {
        match id {
            wire::NEW_BLOCK => {
                // `[[header, transactions, uncles ..], difficulty]`
                let block = rlp::item(msg).filter(|(m, _)| m.list).and_then(|(m, _)| rlp::item(m.body));
                let header = block.filter(|(b, _)| b.list).and_then(|(b, _)| rlp::item(b.body));
                let raw = header.ok_or(Fail::Protocol("a block does not read"))?.0.raw;
                if raw.len() > MAX_HEADER {
                    return Err(Fail::Protocol("a header longer than any is"));
                }
                ear.header(raw, true);
            }
            wire::BLOCK_HEADERS => {
                if let Some(i) = self.ear_wanted.iter().position(|(r, _)| Some(*r) == wire::request_id(msg)) {
                    let (_, amount) = self.ear_wanted.remove(i).unwrap();
                    return headers_for(ear, msg, amount);
                }
                // (an answer that came too late for whoever asked is nobody's)
                let Some(i) = self.ear_asked.iter().position(|r| Some(*r) == wire::request_id(msg)) else { return Ok(()) };
                self.ear_asked.remove(i);
                headers_for(ear, msg, 1)?;
            }
            _ => {
                let blocks = wire::read_block_hashes(msg, EAR_ASKED).ok_or(Fail::Protocol("the blocks it names do not read"))?;
                for hash in ear.named(&blocks) {
                    let asked = self.begin_headers(Start::Hash(hash), 1, false)?;
                    self.ear_asked.push_back(asked.request);
                    if self.ear_asked.len() > EAR_ASKED {
                        self.ear_asked.pop_front();
                    }
                }
            }
        }
        Ok(())
    }

    /// Sends the request `id` (`rest`: its items after the request id) and does not wait: what [`Peer::finish`] is
    /// handed to wait for its answer, the message `answer` bearing its request id.
    fn begin(&mut self, id: u64, rest: &[u8], answer: u64, max: usize) -> Result<Pending, Fail> {
        self.request += 1;
        let (request, mut items, mut msg) = (self.request, Vec::with_capacity(rest.len() + 9), Vec::with_capacity(rest.len() + 18));
        rlp::put_num(request, &mut items);
        items.extend_from_slice(rest);
        rlp::put_list(&items, &mut msg);
        self.send(id, &msg, true)?;
        Ok(Pending { request, answer, max: max.min(MAX_MESSAGE), sent: Instant::now() })
    }

    /// Waits for the answers of requests already sent, all of them, in whatever order they come: each answer where
    /// its request stands in `pending`. Several requests sent and then waited for together cost one round trip.
    pub fn finish(&mut self, pending: &[Pending], wait: Duration) -> Result<Vec<Vec<u8>>, Fail> {
        self.waits = true;
        let got = self.wait_for(pending, wait);
        self.waits = false;
        got
    }

    fn wait_for(&mut self, pending: &[Pending], wait: Duration) -> Result<Vec<Vec<u8>>, Fail> {
        let Some(first) = pending.iter().map(|p| p.sent).min() else { return Ok(Vec::new()) };
        let (until, mut out, mut left, mut held) = (Instant::now() + wait, vec![None; pending.len()], pending.len(), 0usize);
        while left > 0 {
            let (got, m) = self.recv(until)?.ok_or(Fail::Timeout)?;
            let request = wire::request_id(&m);
            match pending.iter().position(|p| p.answer == got && Some(p.request) == request) {
                Some(i) if out[i].is_none() => {
                    held += m.len();
                    if m.len() > pending[i].max || held > MAX_HELD {
                        return Err(Fail::Protocol("an answer larger than was asked for"));
                    }
                    out[i] = Some(m);
                    left -= 1;
                    self.answered += 1;
                }
                _ => self.beside(got, m)?,
            }
        }
        self.waited += first.elapsed();
        Ok(out.into_iter().map(|m| m.unwrap()).collect())
    }

    /// Requests already sent whose answers nobody waits for now: they are kept when they come, whatever is asked meanwhile,
    /// until `until`.
    pub fn lay_by(&mut self, pending: &[Pending], until: Instant) {
        // (those of somebody who gave up are asked for by nobody)
        let now = Instant::now();
        self.laid.retain(|_, l| l.until > now);
        self.laid.extend(pending.iter().map(|p| (p.request, Laid { answer: p.answer, max: p.max, until, came: None })));
    }

    /// The answers of requests laid by, each where its request stands in `pending`, once they are all there: what has come is
    /// read, and nothing waited for. `None`: not all are. Past their time they are let go (`Fail::Timeout`; one that comes
    /// later is nobody's).
    pub fn laid(&mut self, pending: &[Pending]) -> Result<Option<Vec<Vec<u8>>>, Fail> {
        self.looks = true;
        let read = self.idle(LOOK);
        self.looks = false;
        read?;
        if pending.iter().all(|p| self.laid.get(&p.request).is_some_and(|l| l.came.is_some())) {
            self.answered += pending.len() as u64;
            return Ok(Some(pending.iter().filter_map(|p| self.laid.remove(&p.request)?.came).collect()));
        }
        let now = Instant::now();
        if pending.iter().all(|p| self.laid.get(&p.request).is_some_and(|l| l.until > now)) {
            return Ok(None);
        }
        for p in pending {
            self.laid.remove(&p.request);
        }
        Err(Fail::Timeout)
    }

    fn ask(&mut self, id: u64, rest: &[u8], answer: u64, max: usize, wait: Duration) -> Result<Vec<u8>, Fail> {
        let p = self.begin(id, rest, answer, max)?;
        Ok(self.finish(&[p], wait)?.pop().unwrap())
    }

    /// Keeps the session for `time`, asking nothing: pings are answered, the rest dealt with.
    pub fn idle(&mut self, time: Duration) -> Result<(), Fail> {
        let until = Instant::now() + time;
        loop {
            match self.recv(until) {
                Ok(Some((id, msg))) => self.beside(id, msg)?,
                Ok(None) => break,
                // (one that was waited for, and is whole only now)
                Err(Fail::Large) => {}
                Err(e) => return Err(e),
            }
        }
        if self.ear.as_ref().is_some_and(|e| e.tired()) {
            let _ = self.send(wire::DISCONNECT, &wire::disconnect(0x08), true);
            return Err(Fail::Protocol("it tells of no new block"));
        }
        for (from, amount) in self.ear.as_mut().map_or(Vec::new(), |e| e.wants()) {
            let asked = self.begin(wire::GET_BLOCK_HEADERS, &get_headers(from, amount, false), wire::BLOCK_HEADERS, headers_size(amount))?;
            self.ear_wanted.push_back((asked.request, amount));
            if self.ear_wanted.len() > EAR_ASKED {
                self.ear_wanted.pop_front();
            }
        }
        self.there()
    }

    /// The header of block `first` and of every `step`th after it, `amount` of them at the most, each as it came (it is `first`'s,
    /// if it is any).
    pub fn headers_apart(&mut self, first: u64, step: u64, amount: u64, wait: Duration) -> Result<Vec<Vec<u8>>, Fail> {
        // (one that names a chain's validators is longer than others)
        let msg = self.ask(wire::GET_BLOCK_HEADERS, &get_headers_apart(Start::Number(first), amount, step.saturating_sub(1), false), wire::BLOCK_HEADERS, 4 * headers_size(amount), wait)?;
        let items = shard_base::header::first_items(&msg, amount as usize).ok_or(Fail::Protocol("headers do not read"))?;
        Ok(items.into_iter().map(|h| h.to_vec()).collect())
    }

    /// Whether the node is still there. A link that broke somewhere on the way says nothing of it, and as long as this side sends
    /// nothing neither does the kernel: a session with nobody would be kept for ever.
    fn there(&mut self) -> Result<(), Fail> {
        if self.received != self.quiet.0 {
            self.quiet = (self.received, Instant::now(), None);
        }
        match self.quiet {
            (.., Some(asked)) if asked.elapsed() >= self.silence => Err(Fail::Io("not a word from it".into())),
            (_, since, None) if since.elapsed() >= self.silence => {
                self.quiet.2 = Some(Instant::now());
                self.send(wire::PING, &[0xc0], true)
            }
            _ => Ok(()),
        }
    }

    /// Tells the node of transactions (each as it travels: a typed one its type byte and RLP, a legacy one its
    /// RLP) -- their types, sizes and hashes -- and keeps them to hand over if it asks. One already told is not
    /// told again. Blob transactions travel with their blobs and are not passed on here.
    pub fn announce(&mut self, txs: &[&[u8]]) -> Result<usize, Fail> {
        if self.eth >= 72 {
            return Err(Fail::Protocol("an announcement of eth/72 carries more than is written here"));
        }
        let (mut types, mut sizes, mut hashes) = (Vec::new(), Vec::new(), Vec::new());
        for raw in txs {
            let (Some(first), hash) = (raw.first(), keccak256(raw)) else { continue };
            // a blob transaction travels with its blobs; one larger than a node's pool takes is no one's to pass on
            if *first == 3 || raw.len() > 128 << 10 || self.relay.held.contains_key(&hash) {
                continue;
            }
            types.push(if *first < 0x80 { *first } else { 0 });
            rlp::put_num(raw.len() as u64, &mut sizes);
            rlp::put_bytes(&hash, &mut hashes);
            self.relay.held.insert(hash, raw.to_vec());
            self.relay.order.push_back(hash);
            self.relay.bytes += raw.len();
            while self.relay.order.len() > RELAY_HELD || self.relay.bytes > MAX_KEPT {
                let Some(old) = self.relay.order.pop_front() else { break };
                if let Some(gone) = self.relay.held.remove(&old) {
                    self.relay.bytes -= gone.len();
                }
            }
        }
        if types.is_empty() {
            return Ok(0);
        }
        let (mut items, mut msg) = (Vec::new(), Vec::new());
        rlp::put_bytes(&types, &mut items);
        rlp::put_list(&sizes, &mut items);
        rlp::put_list(&hashes, &mut items);
        rlp::put_list(&items, &mut msg);
        self.relay.announced += types.len() as u64;
        self.send(wire::NEW_POOLED, &msg, true)?;
        Ok(types.len())
    }

    /// Gives the node these transactions whole, unasked, each as [`Peer::announce`] takes it. (The same message in every version of
    /// `eth` offered here.) They have to be right, and none in it twice: a node ends the session with whoever gives it one that is
    /// not valid.
    pub fn push(&mut self, txs: &[&[u8]]) -> Result<(), Fail> {
        let (mut items, mut msg) = (Vec::new(), Vec::new());
        txs.iter().for_each(|raw| put_tx(raw, &mut items));
        rlp::put_list(&items, &mut msg);
        self.send(wire::TRANSACTIONS, &msg, true)
    }

    /// From now on what the node tells of the transactions looked for there is written down there.
    pub fn look_out(&mut self, l: Arc<Lookout>) {
        self.lookout = Some(l);
    }

    /// Says goodbye.
    pub fn leave(mut self) {
        let _ = self.send(wire::DISCONNECT, &wire::disconnect(0x08), true);
    }

    /// Up to `amount` headers from `from` on, rising (or, `reverse`, falling), each as it came.
    pub fn headers(&mut self, from: Start, amount: u64, reverse: bool, wait: Duration) -> Result<Vec<Vec<u8>>, Fail> {
        let p = self.begin_headers(from, amount, reverse)?;
        let msg = self.finish(&[p], wait)?.pop().unwrap();
        // (an item may be a byte long: no more are kept than were asked for)
        let items = shard_base::header::first_items(&msg, amount as usize).ok_or(Fail::Protocol("headers do not read"))?;
        Ok(items.into_iter().map(|h| h.to_vec()).collect())
    }

    /// [`Peer::headers`]'s request, sent and not waited for: its answer is read by [`shard_base::header::first_items`].
    pub fn begin_headers(&mut self, from: Start, amount: u64, reverse: bool) -> Result<Pending, Fail> {
        self.begin(wire::GET_BLOCK_HEADERS, &get_headers(from, amount, reverse), wire::BLOCK_HEADERS, headers_size(amount))
    }

    /// The bodies of blocks by their hashes, asked for and not waited for: read by [`shard_base::header::first_items`] (as many as
    /// were asked for), those the node has, in the order asked: `[transactions, uncles, withdrawals]` each.
    pub fn begin_bodies(&mut self, blocks: &[[u8; 32]]) -> Result<Pending, Fail> {
        self.begin(wire::GET_BLOCK_BODIES, &snap::eth_get_access_lists(blocks), wire::BLOCK_BODIES, MAX_MESSAGE)
    }

    /// The receipts of the block of this hash, as they travel: [`receipts::read`] reads them, and nobody has said yet that they
    /// are the block's. None: the node has not that block, or not yet. `most`: the block has so many transactions, and no more
    /// receipts than that. (However many messages they come in, all of them together have the bound of one.)
    pub fn receipts(&mut self, block: &[u8; 32], most: u64, wait: Duration) -> Result<Option<Vec<u8>>, Fail> {
        if self.eth < 69 {
            return Err(Fail::Protocol("receipts of the old form are not read here"));
        }
        let (until, mut all, mut n) = (Instant::now() + wait, Vec::new(), 0);
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let msg = self.ask(wire::GET_RECEIPTS, &receipts::asks(self.eth, n, &[*block]), wire::RECEIPTS, RECEIPTS_ANSWER, left)?;
            let (lists, whole) = receipts::answers(&msg, self.eth, 1).ok_or(Fail::Protocol("receipts do not read"))?;
            let Some(list) = lists.first() else { return Ok(None) };
            let here = receipts::count(list).ok_or(Fail::Protocol("receipts do not read"))?;
            n += here;
            if n > most {
                return Err(Fail::Protocol("more receipts than the block has"));
            }
            if all.len() + list.len() > self.largest {
                return Err(Fail::Large);
            }
            all.extend_from_slice(list);
            if whole {
                return Ok(Some(all));
            }
            // (the rest of a large block's: from the next one on)
            if here == 0 {
                return Err(Fail::Protocol("receipts that are said not to be all, and are none"));
            }
        }
    }

    /// The body of the block of this hash as it came: [`receipts::transactions`] reads it, and nobody has said yet that it is the
    /// block's. None: the node has not that block.
    pub fn body(&mut self, block: &[u8; 32], wait: Duration) -> Result<Option<Vec<u8>>, Fail> {
        let (mut hash, mut rest) = (Vec::new(), Vec::new());
        rlp::put_bytes(block, &mut hash);
        rlp::put_list(&hash, &mut rest);
        let msg = self.ask(wire::GET_BLOCK_BODIES, &rest, wire::BLOCK_BODIES, MAX_MESSAGE, wait)?;
        let bodies = shard_base::header::first_items(&msg, 1).ok_or(Fail::Protocol("bodies do not read"))?;
        Ok(bodies.first().map(|b| b.to_vec()))
    }

    fn snap_ask(&mut self, id: u64, rest: &[u8], max: usize, wait: Duration) -> Result<Vec<u8>, Fail> {
        if self.snap == 0 {
            return Err(Fail::Protocol("the node does not speak snap"));
        }
        let base = self.snap_base();
        self.ask(base + id, rest, base + id + 1, max, wait)
    }

    /// The accounts of the state under `root` from `origin` to `limit` (one at the least, if any follows `origin`),
    /// with the proof of the run. Empty, proofless: the node does not hold that state.
    pub fn account_range(&mut self, root: &[u8; 32], origin: &[u8; 32], limit: &[u8; 32], bytes: u64, wait: Duration) -> Result<snap::Run, Fail> {
        let msg = self.snap_ask(snap::GET_ACCOUNT_RANGE, &snap::get_account_range(root, origin, limit, bytes), (bytes as usize).saturating_add(SLACK), wait)?;
        snap::read_account_range(&msg).ok_or(Fail::Protocol("an account range does not read"))
    }

    /// One account's slots (by its hash) in the state under `root`, from `origin` on, with the run's proof (none
    /// when the run is the whole storage).
    pub fn storage_range(&mut self, root: &[u8; 32], account: &[u8; 32], origin: &[u8; 32], bytes: u64, wait: Duration) -> Result<snap::Run, Fail> {
        // (the nodes go a tenth past the bytes asked, and add the proof)
        let max = (bytes as usize).saturating_mul(2).saturating_add(SLACK);
        let msg = self.snap_ask(snap::GET_STORAGE_RANGES, &snap::get_storage_ranges(root, &[*account], origin, &[0xff; 32], bytes), max, wait)?;
        let (mut runs, proof) = snap::read_storage_ranges(&msg, 1).ok_or(Fail::Protocol("storage ranges do not read"))?;
        Ok(snap::Run { items: runs.pop().unwrap_or_default(), proof })
    }

    /// [`Peer::account_range`]'s request, sent and not waited for: its answer, from [`Peer::finish`], is read by
    /// [`snap::read_account_range`].
    pub fn begin_account_range(&mut self, root: &[u8; 32], origin: &[u8; 32], limit: &[u8; 32], bytes: u64) -> Result<Pending, Fail> {
        if self.snap == 0 {
            return Err(Fail::Protocol("the node does not speak snap"));
        }
        let base = self.snap_base();
        let max = if origin == limit { ACCOUNT_ANSWER } else { (bytes as usize).saturating_add(SLACK) };
        self.begin(base + snap::GET_ACCOUNT_RANGE, &snap::get_account_range(root, origin, limit, bytes), base + snap::ACCOUNT_RANGE, max)
    }

    /// One account's slots (by its hash) in the state under `root` from `origin` to `limit` (one at the least, if any follows
    /// `origin`), with the run's proof: sent and not waited for. Its answer is read by [`snap::read_storage_ranges`].
    pub fn begin_storage_range(&mut self, root: &[u8; 32], account: &[u8; 32], origin: &[u8; 32], limit: &[u8; 32], bytes: u64) -> Result<Pending, Fail> {
        if self.snap == 0 {
            return Err(Fail::Protocol("the node does not speak snap"));
        }
        let base = self.snap_base();
        let max = if origin == limit { ACCOUNT_ANSWER } else { (bytes as usize).saturating_mul(2).saturating_add(SLACK) };
        self.begin(base + snap::GET_STORAGE_RANGES, &snap::get_storage_ranges(root, &[*account], origin, limit, bytes), base + snap::STORAGE_RANGES, max)
    }

    /// [`Peer::codes`]'s request, sent and not waited for: its answer is read by [`snap::read_strings`].
    pub fn begin_codes(&mut self, hashes: &[[u8; 32]]) -> Result<Pending, Fail> {
        if self.snap == 0 {
            return Err(Fail::Protocol("the node does not speak snap"));
        }
        let base = self.snap_base();
        self.begin(base + snap::GET_BYTE_CODES, &snap::get_byte_codes(hashes, CODES.0), base + snap::BYTE_CODES, CODES.1)
    }

    /// [`Peer::access_lists`]'s request, sent and not waited for: its answer is read by [`snap::read_access_lists`].
    pub fn begin_access_lists(&mut self, blocks: &[[u8; 32]]) -> Result<Pending, Fail> {
        if self.eth >= 71 {
            self.begin(GET_BLOCK_ACCESS_LISTS, &snap::eth_get_access_lists(blocks), BLOCK_ACCESS_LISTS, MAX_MESSAGE)
        } else if self.snap >= 2 {
            let base = self.snap_base();
            self.begin(base + snap::GET_ACCESS_LISTS, &snap::get_access_lists(blocks, 2 << 20), base + snap::ACCESS_LISTS, MAX_MESSAGE)
        } else {
            Err(Fail::Protocol("the node gives no access lists"))
        }
    }

    /// Contract codes by their hashes: those the node has, in the order asked.
    pub fn codes(&mut self, hashes: &[[u8; 32]], wait: Duration) -> Result<Vec<Vec<u8>>, Fail> {
        let p = self.begin_codes(hashes)?;
        let msg = self.finish(&[p], wait)?.pop().unwrap();
        snap::read_strings(&msg, hashes.len()).ok_or(Fail::Protocol("codes do not read"))
    }

    /// Trie nodes by their places (`snap/1`): those the node has, in the order asked.
    pub fn trie_nodes(&mut self, root: &[u8; 32], paths: &[Vec<Vec<u8>>], wait: Duration) -> Result<Vec<Vec<u8>>, Fail> {
        if self.snap != 1 {
            return Err(Fail::Protocol("trie nodes are snap/1's"));
        }
        let msg = self.snap_ask(snap::GET_TRIE_NODES, &snap::get_trie_nodes(root, paths, 2 << 20), 4 << 20, wait)?;
        // (a place alone is a node of the accounts' trie; one with others before it says whose storage theirs are)
        let asked = paths.iter().map(|set| set.len().saturating_sub(1).max(1)).sum();
        snap::read_strings(&msg, asked).ok_or(Fail::Protocol("trie nodes do not read"))
    }

    /// Whether the node can be asked for block access lists (`eth/71` on, or `snap/2`).
    pub fn has_access_lists(&self) -> bool {
        self.eth >= 71 || self.snap >= 2
    }

    /// The access lists of blocks (EIP-7928) by the blocks' hashes, in the order asked: each as it is hashed, `None`
    /// where the node has none. Fewer than asked: the answer was cut.
    pub fn access_lists(&mut self, blocks: &[[u8; 32]], wait: Duration) -> Result<Vec<Option<Vec<u8>>>, Fail> {
        let msg = if self.eth >= 71 {
            self.ask(GET_BLOCK_ACCESS_LISTS, &snap::eth_get_access_lists(blocks), BLOCK_ACCESS_LISTS, MAX_MESSAGE, wait)?
        } else if self.snap >= 2 {
            self.snap_ask(snap::GET_ACCESS_LISTS, &snap::get_access_lists(blocks, 2 << 20), MAX_MESSAGE, wait)?
        } else {
            return Err(Fail::Protocol("the node gives no access lists"));
        };
        snap::read_access_lists(&msg, blocks.len()).ok_or(Fail::Protocol("access lists do not read"))
    }
}

/// Fills `to` before `until`. (The time of one read says nothing of all of them: a node that gives a byte every few seconds would hold
/// whoever dialled it for hours.)
fn read_by(s: &mut TcpStream, mut to: &mut [u8], until: Instant) -> Result<(), Fail> {
    while !to.is_empty() {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Fail::Timeout);
        }
        s.set_read_timeout(Some(left.max(Duration::from_millis(1)))).map_err(io)?;
        match s.read(to) {
            Ok(0) => return Err(io(std::io::ErrorKind::UnexpectedEof.into())),
            Ok(n) => to = &mut to[n..],
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted) => {}
            Err(e) => return Err(io(e)),
        }
    }
    Ok(())
}

/// An answer of headers that were asked for on an ear's behalf, `amount` of them at the most.
fn headers_for(ear: &mut dyn Ear, msg: &[u8], amount: u64) -> Result<(), Fail> {
    // (looked at before they are counted: of items of one byte a message has room for sixteen million)
    if msg.len() > 4 * headers_size(amount) {
        return Err(Fail::Protocol("an answer larger than was asked for"));
    }
    for h in shard_base::header::first_items(msg, amount as usize).ok_or(Fail::Protocol("headers do not read"))? {
        if h.len() > MAX_HEADER {
            return Err(Fail::Protocol("a header longer than any is"));
        }
        ear.header(h, false);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use shard_p2p::handshake::{make_ack, read_auth};
    use std::net::TcpListener;

    /// The other end, as a node would be.
    struct Node_ {
        s: TcpStream,
        frames: Frames,
        hello: bool,
    }

    impl Node_ {
        fn accept(l: TcpListener, key: SecretKey) -> Node_ {
            let (mut s, _) = l.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let mut auth = vec![0u8; 2];
            s.read_exact(&mut auth).unwrap();
            let n = size_of(&[auth[0], auth[1]]);
            auth.resize(2 + n, 0);
            s.read_exact(&mut auth[2..]).unwrap();
            let (who, eph, nonce) = read_auth(&key, &auth).unwrap();
            let (my_eph, mut my_nonce) = (new_key(), [0u8; 32]);
            random(&mut my_nonce);
            let ack = make_ack(&who, &my_eph, &my_nonce);
            s.write_all(&ack).unwrap();
            Node_ { s, frames: Frames::new(secrets(false, &my_eph, &eph, &nonce, &my_nonce, &auth, &ack)), hello: false }
        }

        fn send(&mut self, id: u64, data: &[u8]) {
            let mut out = Vec::new();
            self.frames.write(&wire::message(id, data, self.hello), &mut out);
            self.s.write_all(&out).unwrap();
        }

        fn recv(&mut self) -> (u64, Vec<u8>) {
            let mut head = [0u8; 32];
            self.s.read_exact(&mut head).unwrap();
            let size = self.frames.read_header(&head).unwrap();
            let mut body = vec![0u8; Frames::body_len(size)];
            self.s.read_exact(&mut body).unwrap();
            let data = self.frames.read_body(&mut body, size).unwrap().to_vec();
            wire::parse(&data, self.hello).unwrap()
        }
    }

    fn list(items: &[u8]) -> Vec<u8> {
        let mut o = Vec::new();
        rlp::put_list(items, &mut o);
        o
    }

    fn caps_hello(caps: &[(&str, u64)]) -> Vec<u8> {
        let (mut cs, mut items) = (Vec::new(), Vec::new());
        for (n, v) in caps {
            let mut cap = Vec::new();
            rlp::put_bytes(n.as_bytes(), &mut cap);
            rlp::put_num(*v, &mut cap);
            rlp::put_list(&cap, &mut cs);
        }
        rlp::put_num(5, &mut items);
        rlp::put_bytes(b"node/v1", &mut items);
        rlp::put_list(&cs, &mut items);
        rlp::put_num(0, &mut items);
        rlp::put_bytes(&[3u8; 64], &mut items);
        list(&items)
    }

    /// eth/69's Status: version, network, genesis, fork id, earliest, latest, latest's hash.
    fn status69(network: u64, latest: u64, hash: [u8; 32]) -> Vec<u8> {
        let (mut b, mut fork) = (Vec::new(), Vec::new());
        rlp::put_num(69, &mut b);
        rlp::put_num(network, &mut b);
        rlp::put_bytes(&[0x25; 32], &mut b);
        rlp::put_bytes(&[1, 2, 3, 4], &mut fork);
        rlp::put_num(0, &mut fork);
        rlp::put_list(&fork, &mut b);
        rlp::put_num(0, &mut b);
        rlp::put_num(latest, &mut b);
        rlp::put_bytes(&hash, &mut b);
        list(&b)
    }

    #[test]
    fn a_session_asks_and_is_answered_while_the_node_goes_on_talking() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let std::net::SocketAddr::V4(addr) = l.local_addr().unwrap() else { panic!() };
        let (node_key, my_key) = (new_key(), new_key());
        let node = Node { key: PublicKey::from_secret_key(secp(), &node_key), addr, udp: addr.port() };
        let (root, account) = ([0x11u8; 32], [0x22u8; 32]);
        let t = std::thread::spawn(move || {
            let mut p = Node_::accept(l, node_key);
            let (id, hello) = p.recv();
            let theirs = wire::read_hello(&hello).unwrap();
            assert_eq!((id, theirs.client.as_str()), (wire::HELLO, "evm-shard/test"));
            assert!(theirs.caps.contains(&("snap".to_string(), 1)) && theirs.caps.contains(&("eth".to_string(), 71)));
            // eth/69 and snap/1 in common (and a capability this side did not offer): snap's ids begin at 0x10 + 18
            p.send(wire::HELLO, &caps_hello(&[("bsc", 2), ("eth", 68), ("eth", 69), ("snap", 1)]));
            p.hello = true;
            let status = status69(1, 21_000_000, [0x77; 32]);
            p.send(wire::STATUS, &status);
            assert_eq!(p.recv(), (wire::STATUS, status));
            // a request for headers: gossip, a ping and a request of its own come before the answer
            let (id, q) = p.recv();
            assert_eq!(id, wire::GET_BLOCK_HEADERS);
            let r = wire::request_id(&q).unwrap();
            p.send(wire::NEW_POOLED, &list(&[0x80, 0xc0, 0xc0]));
            p.send(wire::PING, &[0xc0]);
            p.send(wire::GET_BLOCK_HEADERS, &wire::get_header(900, &[5u8; 32]));
            p.send(0x22 + snap::GET_ACCOUNT_RANGE, &wire::get_pooled(901, &[]));
            assert_eq!(p.recv(), (wire::PONG, vec![0xc0]));
            assert_eq!(p.recv(), (wire::BLOCK_HEADERS, wire::empty_reply(900)));
            let (id, a) = p.recv();
            assert_eq!((id, wire::request_id(&a), rlp::item(&a).unwrap().0.count()), (0x22 + snap::ACCOUNT_RANGE, Some(901), Some(3)));
            // an answer to another request id is not the answer; then the answer
            p.send(wire::BLOCK_HEADERS, &wire::reply_items(r + 50, &[vec![0xc1, 0x01]]));
            p.send(wire::BLOCK_HEADERS, &wire::reply_items(r, &[vec![0xc1, 0x07], vec![0xc1, 0x08]]));
            // an account range: asked at snap's first id
            let (id, q) = p.recv();
            assert_eq!(id, 0x22 + snap::GET_ACCOUNT_RANGE);
            let r = wire::request_id(&q).unwrap();
            let mut want = Vec::new();
            rlp::put_num(r, &mut want);
            want.extend_from_slice(&snap::get_account_range(&root, &account, &account, 4096));
            assert_eq!(q, list(&want));
            let mut a = Vec::new();
            rlp::put_num(r, &mut a);
            a.extend_from_slice(&[0xc0, 0xc0]);
            p.send(0x22 + snap::ACCOUNT_RANGE, &list(&a));
            // two requests sent together, the later answered first: each answer finds its own request
            let ((id1, q1), (id2, q2)) = (p.recv(), p.recv());
            assert_eq!((id1, id2), (0x22 + snap::GET_ACCOUNT_RANGE, 0x22 + snap::GET_ACCOUNT_RANGE));
            for (q, proof) in [(q2, &[0xc1u8, 0x01][..]), (q1, &[0xc0][..])] {
                let mut a = Vec::new();
                rlp::put_num(wire::request_id(&q).unwrap(), &mut a);
                a.push(0xc0);
                a.extend_from_slice(proof);
                p.send(0x22 + snap::ACCOUNT_RANGE, &list(&a));
            }
            // then it stops answering, and at last says goodbye
            let (id, _) = p.recv();
            assert_eq!(id, 0x22 + snap::GET_BYTE_CODES);
            let (id, _) = p.recv();
            assert_eq!(id, 0x22 + snap::GET_STORAGE_RANGES);
            p.send(wire::DISCONNECT, &wire::disconnect(4));
        });
        let mut p = Peer::dial(&node, &my_key, "evm-shard/test", &[1, 2], Some(1)).unwrap();
        assert_eq!((p.client.as_str(), p.eth, p.snap), ("node/v1", 69, 1));
        assert_eq!(p.head(), Some(([0x77; 32], Some(21_000_000))));
        assert!(!p.has_access_lists());
        let wait = Duration::from_secs(5);
        assert_eq!(p.headers(Start::Number(5), 2, false, wait), Ok(vec![vec![0xc1, 0x07], vec![0xc1, 0x08]]));
        assert_eq!(p.account_range(&root, &account, &account, 4096, wait), Ok(snap::Run::default()));
        let first = p.begin_account_range(&root, &account, &account, 4096).unwrap();
        let second = p.begin_account_range(&root, &[0x33; 32], &[0x33; 32], 4096).unwrap();
        let got = p.finish(&[first, second], wait).unwrap();
        assert_eq!(snap::read_account_range(&got[0]).unwrap().proof, Vec::<Vec<u8>>::new());
        assert_eq!(snap::read_account_range(&got[1]).unwrap().proof, [vec![0x01]]);
        assert_eq!(p.finish(&[], wait), Ok(vec![]));
        // a request it does not answer: given up when its time is over, and the session goes on
        assert_eq!(p.codes(&[root], Duration::from_millis(200)), Err(Fail::Timeout));
        assert_eq!(p.storage_range(&root, &account, &[0u8; 32], 1 << 20, wait).map(|_| ()), Err(Fail::Disconnected(4)));
        assert_eq!((p.answered, p.sent > 0, p.received > 0), (4, true, true));
        t.join().unwrap();
    }

    /// What an ear heard, for whoever looks after it.
    #[derive(Clone, Default)]
    struct Heard(std::sync::Arc<std::sync::Mutex<Vec<(Vec<u8>, bool)>>>, std::sync::Arc<std::sync::atomic::AtomicBool>, std::sync::Arc<std::sync::Mutex<Vec<(Start, u64)>>>);

    impl Ear for Heard {
        fn named(&mut self, blocks: &[([u8; 32], u64)]) -> Vec<[u8; 32]> {
            // of two blocks named, the header of the newer is wanted
            blocks.iter().max_by_key(|b| b.1).map(|b| b.0).into_iter().collect()
        }
        fn header(&mut self, raw: &[u8], sent: bool) {
            self.0.lock().unwrap().push((raw.to_vec(), sent));
        }
        fn wants(&mut self) -> Vec<(Start, u64)> {
            std::mem::take(&mut *self.2.lock().unwrap())
        }
        fn tired(&self) -> bool {
            self.1.load(std::sync::atomic::Ordering::Relaxed)
        }
    }

    #[test]
    fn the_blocks_a_node_tells_of_are_heard_and_their_headers_asked_for_beside_everything_else() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let std::net::SocketAddr::V4(addr) = l.local_addr().unwrap() else { panic!() };
        let (node_key, my_key) = (new_key(), new_key());
        let node = Node { key: PublicKey::from_secret_key(secp(), &node_key), addr, udp: addr.port() };
        let named = |blocks: &[([u8; 32], u64)]| {
            let mut all = Vec::new();
            for (h, n) in blocks {
                let mut b = Vec::new();
                rlp::put_bytes(h, &mut b);
                rlp::put_num(*n, &mut b);
                rlp::put_list(&b, &mut all);
            }
            list(&all)
        };
        let t = std::thread::spawn(move || {
            let mut p = Node_::accept(l, node_key);
            p.recv();
            p.send(wire::HELLO, &caps_hello(&[("eth", 69), ("snap", 1)]));
            p.hello = true;
            p.send(wire::STATUS, &status69(137, 9, [7; 32]));
            p.recv();
            // a question of the session's own is waited for: two blocks are named meanwhile, and one is sent whole
            let (_, own) = p.recv();
            p.send(wire::NEW_BLOCK_HASHES, &named(&[([1; 32], 11), ([2; 32], 12)]));
            let (id, asked) = p.recv();
            assert_eq!((id, wire::read_get_headers(&asked).unwrap().1), (wire::GET_BLOCK_HEADERS, wire::Origin::Hash([2; 32])));
            let block = list(&[list(&[vec![0xc1, 0x0d], vec![0xc0], vec![0xc0]].concat()), vec![0x05]].concat());
            p.send(wire::NEW_BLOCK, &block);
            p.send(wire::BLOCK_HEADERS, &wire::reply_items(wire::request_id(&asked).unwrap(), &[vec![0xc1, 0x0c]]));
            p.send(wire::BLOCK_HEADERS, &wire::reply_items(wire::request_id(&own).unwrap(), &[vec![0xc1, 0x0a]]));
            // the same answer again, and one to nobody's question
            p.send(wire::BLOCK_HEADERS, &wire::reply_items(wire::request_id(&asked).unwrap(), &[vec![0xc1, 0x0e]]));
            p.send(wire::BLOCK_HEADERS, &wire::reply_items(777, &[vec![0xc1, 0x0f]]));
            p.send(wire::PING, &[0xc0]);
            assert_eq!(p.recv().0, wire::PONG);
            // a run of two that the ear wants: no more of the answer is taken than was asked for
            let (id, asked) = p.recv();
            assert_eq!((id, wire::read_get_headers(&asked).unwrap().1), (wire::GET_BLOCK_HEADERS, wire::Origin::Number(20)));
            p.send(wire::BLOCK_HEADERS, &wire::reply_items(wire::request_id(&asked).unwrap(), &[vec![0xc1, 0x14], vec![0xc1, 0x15], vec![0xc1, 0x16]]));
            assert_eq!(p.recv().0, wire::DISCONNECT);
        });
        let mut p = Peer::dial(&node, &my_key, "x", &[1], Some(137)).unwrap();
        let heard = Heard::default();
        p.listen(Box::new(heard.clone()));
        assert_eq!(p.headers(Start::Number(10), 1, false, Duration::from_secs(5)), Ok(vec![vec![0xc1, 0x0a]]));
        p.idle(Duration::from_millis(200)).unwrap();
        assert_eq!(*heard.0.lock().unwrap(), [(vec![0xc1, 0x0d], true), (vec![0xc1, 0x0c], false)]);
        heard.0.lock().unwrap().clear();
        heard.2.lock().unwrap().push((Start::Number(20), 2));
        (0..2).for_each(|_| p.idle(Duration::from_millis(100)).unwrap());
        assert_eq!(*heard.0.lock().unwrap(), [(vec![0xc1, 0x14], false), (vec![0xc1, 0x15], false)]);
        // an ear that has heard nothing new for long ends the session
        heard.1.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(p.idle(Duration::from_millis(1)), Err(Fail::Protocol("it tells of no new block")));
        t.join().unwrap();
    }

    /// Requests laid by: their answers are kept whenever they come -- while something else is waited for, or nothing is -- and
    /// had once all of them are there. Past their time they are nobody's, and the session goes on.
    #[test]
    fn what_is_laid_by_comes_while_something_else_is_asked() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let std::net::SocketAddr::V4(addr) = l.local_addr().unwrap() else { panic!() };
        let node_key = new_key();
        let node = Node { key: PublicKey::from_secret_key(secp(), &node_key), addr, udp: addr.port() };
        let (go, on) = std::sync::mpsc::channel::<()>();
        let answer = |q: &[u8], proof: u8| {
            let mut a = Vec::new();
            rlp::put_num(wire::request_id(q).unwrap(), &mut a);
            a.extend_from_slice(&[0xc0, 0xc1, proof]);
            list(&a)
        };
        let t = std::thread::spawn(move || {
            let mut p = Node_::accept(l, node_key);
            p.recv();
            p.send(wire::HELLO, &caps_hello(&[("eth", 69), ("snap", 1)]));
            p.hello = true;
            let status = status69(1, 5, [7; 32]);
            p.send(wire::STATUS, &status);
            p.recv();
            // two laid by, then headers asked for: the second of the two is answered, then the headers, then the first
            let (one, two, q) = (p.recv().1, p.recv().1, p.recv().1);
            p.send(0x22 + snap::ACCOUNT_RANGE, &answer(&two, 2));
            p.send(wire::BLOCK_HEADERS, &wire::reply_items(wire::request_id(&q).unwrap(), &[vec![0xc1, 0x07]]));
            on.recv().unwrap();
            p.send(0x22 + snap::ACCOUNT_RANGE, &answer(&one, 1));
            // the third comes too late, and once more what is asked after it is answered
            let late = p.recv().1;
            let q = p.recv().1;
            p.send(0x22 + snap::ACCOUNT_RANGE, &answer(&late, 3));
            p.send(wire::BLOCK_HEADERS, &wire::reply_items(wire::request_id(&q).unwrap(), &[]));
            // an answer of a size that was not asked for ends the session, laid by or not
            let big = p.recv().1;
            let (mut a, mut proof) = (Vec::new(), Vec::new());
            rlp::put_num(wire::request_id(&big).unwrap(), &mut a);
            a.push(0xc0);
            rlp::put_bytes(&vec![0x11; 80 << 10], &mut proof);
            rlp::put_list(&proof, &mut a);
            p.send(0x22 + snap::ACCOUNT_RANGE, &list(&a));
        });
        let mut p = Peer::dial(&node, &new_key(), "evm-shard/test", &[1], Some(1)).unwrap();
        let (wait, later) = (Duration::from_secs(5), Instant::now() + Duration::from_secs(20));
        let both = [2u8, 3].map(|k| p.begin_account_range(&[1; 32], &[k; 32], &[k; 32], 4096).unwrap());
        p.lay_by(&both, later);
        assert_eq!(p.laid(&both), Ok(None));
        assert_eq!(p.headers(Start::Number(5), 1, false, wait), Ok(vec![vec![0xc1, 0x07]]));
        assert_eq!(p.laid(&both), Ok(None), "one of the two");
        go.send(()).unwrap();
        let got = loop {
            if let Some(got) = p.laid(&both).unwrap() {
                break got;
            }
        };
        let proofs: Vec<Vec<Vec<u8>>> = got.iter().map(|m| snap::read_account_range(m).unwrap().proof).collect();
        assert_eq!(proofs, [[vec![0x01]], [vec![0x02]]], "each where its request stands");
        let late = [p.begin_account_range(&[1; 32], &[4; 32], &[4; 32], 4096).unwrap()];
        p.lay_by(&late, Instant::now() + Duration::from_millis(20));
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(p.laid(&late), Err(Fail::Timeout));
        assert_eq!(p.headers(Start::Number(6), 1, false, wait), Ok(vec![]));
        let big = [p.begin_account_range(&[1; 32], &[5; 32], &[5; 32], 4096).unwrap()];
        p.lay_by(&big, later);
        assert_eq!(p.laid.len(), 1);
        let end = loop {
            if let Err(e) = p.laid(&big) {
                break e;
            }
        };
        assert_eq!(end, Fail::Protocol("an answer larger than was asked for"));
        t.join().unwrap();
    }

    #[test]
    fn a_header_longer_than_any_reaches_no_ear_and_ends_the_session() {
        // (the longest that is taken, and one a little longer)
        let (most, long) = (list(&[0x01; MAX_HEADER - 3]), list(&[0x01; MAX_HEADER]));
        // sent as a new block's; as the answer for a block that was named; in a run that was wanted; and a run that is of too many
        for (what, why) in [(0, "a header longer than any is"), (1, "a header longer than any is"), (2, "a header longer than any is"), (3, "an answer larger than was asked for")] {
            let (most, long) = (most.clone(), long.clone());
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let std::net::SocketAddr::V4(addr) = l.local_addr().unwrap() else { panic!() };
            let (node_key, my_key) = (new_key(), new_key());
            let node = Node { key: PublicKey::from_secret_key(secp(), &node_key), addr, udp: addr.port() };
            let t = std::thread::spawn(move || {
                let mut p = Node_::accept(l, node_key);
                p.recv();
                p.send(wire::HELLO, &caps_hello(&[("eth", 69), ("snap", 1)]));
                p.hello = true;
                p.send(wire::STATUS, &status69(56, 9, [7; 32]));
                p.recv();
                if what == 0 {
                    for header in [most, long] {
                        p.send(wire::NEW_BLOCK, &list(&[list(&[header, vec![0xc0], vec![0xc0]].concat()), vec![0x05]].concat()));
                    }
                    return p;
                }
                if what == 1 {
                    let mut b = Vec::new();
                    rlp::put_bytes(&[1; 32], &mut b);
                    rlp::put_num(11, &mut b);
                    p.send(wire::NEW_BLOCK_HASHES, &list(&list(&b)));
                }
                let (id, asked) = p.recv();
                assert_eq!(id, wire::GET_BLOCK_HEADERS);
                let answer = [vec![long.clone()], vec![most, long], vec![vec![0x01; 1_200_000]]][what - 1].clone();
                p.send(wire::BLOCK_HEADERS, &wire::reply_items(wire::request_id(&asked).unwrap(), &answer));
                p
            });
            let mut p = Peer::dial(&node, &my_key, "x", &[1], Some(56)).unwrap();
            let heard = Heard::default();
            p.listen(Box::new(heard.clone()));
            if what > 1 {
                heard.2.lock().unwrap().push((Start::Number(20), 2));
            }
            let (t0, mut last) = (Instant::now(), Ok(()));
            while last.is_ok() && t0.elapsed() < Duration::from_secs(5) {
                last = p.idle(Duration::from_millis(20));
            }
            assert_eq!(last, Err(Fail::Protocol(why)), "{what}");
            assert_eq!(heard.0.lock().unwrap().iter().map(|(h, _)| h.len()).collect::<Vec<_>>(), [vec![MAX_HEADER], vec![], vec![MAX_HEADER], vec![]][what]);
            t.join().unwrap();
        }
    }

    #[test]
    fn a_node_that_says_nothing_is_asked_whether_it_is_there_and_let_go_if_it_does_not_answer_that() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let std::net::SocketAddr::V4(addr) = l.local_addr().unwrap() else { panic!() };
        let (node_key, my_key) = (new_key(), new_key());
        let node = Node { key: PublicKey::from_secret_key(secp(), &node_key), addr, udp: addr.port() };
        let t = std::thread::spawn(move || {
            let mut p = Node_::accept(l, node_key);
            p.recv();
            p.send(wire::HELLO, &caps_hello(&[("eth", 69), ("snap", 1)]));
            p.hello = true;
            p.send(wire::STATUS, &status69(137, 9, [7; 32]));
            p.recv();
            // the first time it answers; then it is there no more, though the connection is
            assert_eq!(p.recv(), (wire::PING, vec![0xc0]));
            p.send(wire::PONG, &[0xc0]);
            assert_eq!(p.recv(), (wire::PING, vec![0xc0]));
            p
        });
        let mut p = Peer::dial(&node, &my_key, "x", &[1], Some(137)).unwrap();
        p.silence = Duration::from_millis(200);
        let (t0, mut last) = (Instant::now(), Ok(()));
        while last.is_ok() && t0.elapsed() < Duration::from_secs(5) {
            last = p.idle(Duration::from_millis(1));
        }
        assert_eq!(last, Err(Fail::Io("not a word from it".into())));
        // two silences and their questions, and the last one was given its time
        assert!(t0.elapsed() >= Duration::from_millis(600), "{:?}", t0.elapsed());
        t.join().unwrap();
    }

    /// Transactions passed on: told of by type, size and hash; handed over when asked for; and what the node tells
    /// this side is counted against what this side told it.
    #[test]
    fn transactions_are_announced_and_handed_over_when_asked_for() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let std::net::SocketAddr::V4(addr) = l.local_addr().unwrap() else { panic!() };
        let (node_key, my_key) = (new_key(), new_key());
        let node = Node { key: PublicKey::from_secret_key(secp(), &node_key), addr, udp: addr.port() };
        let (typed, legacy, blob) = (vec![0x02u8, 0xc3, 0x01, 0x02, 0x03], vec![0xc4u8, 0x01, 0x02, 0x03, 0x04], vec![0x03u8, 0xc1, 0x01]);
        let (t2, l2) = (typed.clone(), legacy.clone());
        let t = std::thread::spawn(move || {
            let mut p = Node_::accept(l, node_key);
            let (_, hello) = p.recv();
            // eth is offered up to 71 only: an announcement of 72 is another message
            assert!(!wire::read_hello(&hello).unwrap().caps.contains(&("eth".to_string(), 72)));
            p.send(wire::HELLO, &caps_hello(&[("eth", 70), ("eth", 71), ("eth", 72)]));
            p.hello = true;
            let status = status69(1, 9, [7; 32]);
            p.send(wire::STATUS, &status);
            p.recv();
            // the announcement: two transactions (the blob one is not passed on), their types, sizes, hashes
            let (id, ann) = p.recv();
            assert_eq!(id, wire::NEW_POOLED);
            let mut told = Vec::new();
            assert!(wire::read_announce(&ann, &mut told));
            assert_eq!(told.iter().map(|a| (a.ty, a.size, a.hash)).collect::<Vec<_>>(), [(2, 5, keccak256(&t2)), (0, 5, keccak256(&l2))]);
            // the node tells of one of them and of one this side never told it; then asks for both of ours and a stranger
            let (mut sizes, mut hs, mut items) = (Vec::new(), Vec::new(), Vec::new());
            for h in [keccak256(&t2), [0x99; 32]] {
                rlp::put_num(100, &mut sizes);
                rlp::put_bytes(&h, &mut hs);
            }
            rlp::put_bytes(&[2, 2], &mut items);
            rlp::put_list(&sizes, &mut items);
            rlp::put_list(&hs, &mut items);
            p.send(wire::NEW_POOLED, &list(&items));
            p.send(wire::GET_POOLED, &wire::get_pooled(41, &[keccak256(&l2), [0x55; 32], keccak256(&t2)]));
            let (id, got) = p.recv();
            assert_eq!(id, wire::POOLED);
            let mut txs = Vec::new();
            assert_eq!(wire::read_txs(&got, true, |raw| txs.push(raw.to_vec())), Some((41, 2)));
            assert_eq!(txs, [l2.clone(), t2.clone()]);
            p.send(wire::DISCONNECT, &wire::disconnect(8));
        });
        let mut p = Peer::dial_with(&node, &my_key, "evm-shard/test", &[68, 69, 70, 71], &[], Some(1)).unwrap();
        assert_eq!(p.eth, 71);
        assert_eq!(p.announce(&[&typed, &legacy, &blob]), Ok(2));
        assert_eq!(p.announce(&[&typed]), Ok(0), "told once");
        assert_eq!(p.idle(Duration::from_secs(5)), Err(Fail::Disconnected(8)));
        assert_eq!((p.relay.announced, p.relay.asked, p.relay.served, p.relay.theirs, p.relay.theirs_known), (2, 3, 2, 2, 1));
        t.join().unwrap();
    }

    /// Transactions given whole; and one that is looked for, told of by nodes in either way: written down once a node.
    #[test]
    fn a_transaction_is_given_whole_and_heard_of_when_a_node_tells_of_it() {
        let (typed, legacy) = (vec![0x02u8, 0xc3, 0x01, 0x02, 0x03], vec![0xc4u8, 0x01, 0x02, 0x03, 0x04]);
        let (ours, other) = (keccak256(&typed), [0x99; 32]);
        for eth in ETH_VERSIONS {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let std::net::SocketAddr::V4(addr) = l.local_addr().unwrap() else { panic!() };
            let node_key = new_key();
            let node = Node { key: PublicKey::from_secret_key(secp(), &node_key), addr, udp: addr.port() };
            let (t2, l2) = (typed.clone(), legacy.clone());
            let t = std::thread::spawn(move || {
                let mut p = Node_::accept(l, node_key);
                p.recv();
                p.send(wire::HELLO, &caps_hello(&[("eth", eth), ("snap", 1)]));
                p.hello = true;
                p.send(wire::STATUS, &status69(1, 9, [7; 32]));
                p.recv();
                let (id, given) = p.recv();
                assert_eq!(id, wire::TRANSACTIONS);
                let mut txs = Vec::new();
                assert_eq!(wire::read_txs(&given, false, |raw| txs.push(raw.to_vec())), Some((0, 2)));
                assert_eq!(txs, [t2.clone(), l2.clone()]);
                // the bodies of two blocks are asked for: it has the second
                let (id, q) = p.recv();
                assert_eq!((id, &q), (wire::GET_BLOCK_BODIES, &wire::get_bodies(wire::request_id(&q).unwrap(), &[[1; 32], [2; 32]])));
                // it names two that are looked for or not, and sends one of them whole after that; then the body
                let (mut sizes, mut hs, mut items) = (Vec::new(), Vec::new(), Vec::new());
                for h in [keccak256(&l2), [0x99; 32]] {
                    rlp::put_num(100, &mut sizes);
                    rlp::put_bytes(&h, &mut hs);
                }
                rlp::put_bytes(&[0, 2], &mut items);
                rlp::put_list(&sizes, &mut items);
                rlp::put_list(&hs, &mut items);
                if eth == 72 {
                    items.push(0x80); // (and the cells it has of blobs: none)
                }
                p.send(wire::NEW_POOLED, &list(&items));
                let mut whole = Vec::new();
                rlp::put_bytes(&t2, &mut whole);
                p.send(wire::TRANSACTIONS, &list(&[&whole[..], &l2].concat()));
                // (a message of more than the nodes send at a time is looked at as far as that: here each is one byte)
                p.send(wire::TRANSACTIONS, &list(&[&[3; LOOKED_AT - 1][..], &[4, 5]].concat()));
                p.send(wire::BLOCK_BODIES, &wire::reply_items(wire::request_id(&q).unwrap(), &[vec![0xc3, 0xc0, 0xc0, 0xc0]]));
            });
            let (mut p, looked) = (Peer::dial(&node, &new_key(), "evm-shard/test", &[1], Some(1)).unwrap(), Arc::new(Lookout::default()));
            assert_eq!(p.eth, eth);
            p.look_out(looked.clone());
            let (last, past) = (keccak256(&[4]), keccak256(&[5]));
            [ours, keccak256(&legacy), last, past].into_iter().for_each(|h| looked.look(h));
            p.push(&[&typed, &legacy]).unwrap();
            let asked = p.begin_bodies(&[[1; 32], [2; 32]]).unwrap();
            let got = p.finish(&[asked], Duration::from_secs(5)).unwrap().pop().unwrap();
            assert_eq!(shard_base::header::answer_items(&got).unwrap(), [&[0xc3, 0xc0, 0xc0, 0xc0]]);
            // each once, by the first way it was told; and what nobody looks for is not kept
            for h in [ours, keccak256(&legacy), last] {
                assert_eq!(looked.told(&h).iter().map(|x| x.0).collect::<Vec<_>>(), [SocketAddr::V4(addr)], "eth/{eth}");
            }
            assert!(looked.told(&keccak256(&legacy))[0].1 <= looked.told(&ours)[0].1 && looked.told(&other).is_empty() && looked.told(&past).is_empty());
            looked.leave(&ours);
            assert!(looked.told(&ours).is_empty() && looked.some.load(Relaxed) == 3);
            t.join().unwrap();
        }
    }

    /// A block's receipts come in as many answers as the node makes of them, each asked for from where the last one ended; of a
    /// block that it has not, nothing comes.
    #[test]
    fn a_blocks_receipts_are_asked_for_until_all_are_here_and_its_transactions_come_as_they_are_hashed() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let std::net::SocketAddr::V4(addr) = l.local_addr().unwrap() else { panic!() };
        let (node_key, my_key) = (new_key(), new_key());
        let node = Node { key: PublicKey::from_secret_key(secp(), &node_key), addr, udp: addr.port() };
        // (a receipt without logs: its type, its status, the gas so far)
        let receipt = |gas: u64| {
            let mut f = vec![2, 1];
            rlp::put_num(gas, &mut f);
            f.push(0xc0);
            list(&f)
        };
        let all = [receipt(21_000), receipt(42_000), receipt(63_000)];
        let mine = all.clone();
        let t = std::thread::spawn(move || {
            let mut p = Node_::accept(l, node_key);
            p.recv();
            p.send(wire::HELLO, &caps_hello(&[("eth", 70)]));
            p.hello = true;
            p.send(wire::STATUS, &status69(8453, 9, [7; 32]));
            p.recv();
            let mut asked = |block: [u8; 32], first: u64, answer: &dyn Fn(u64) -> Vec<u8>| {
                let (id, q) = p.recv();
                let r = wire::request_id(&q).unwrap();
                let mut want = Vec::new();
                rlp::put_num(r, &mut want);
                want.extend_from_slice(&receipts::asks(70, first, &[block]));
                assert_eq!((id, q), (wire::GET_RECEIPTS, list(&want)));
                p.send(wire::RECEIPTS, &answer(r));
            };
            let answer = |r: u64, cut: bool, lists: &[Vec<u8>]| {
                let mut a = Vec::new();
                rlp::put_num(r, &mut a);
                rlp::put_num(cut as u64, &mut a);
                a.extend(list(&lists.concat()));
                list(&a)
            };
            asked([1; 32], 0, &|r| answer(r, true, &[list(&mine[..2].concat())]));
            asked([1; 32], 2, &|r| answer(r, false, &[list(&mine[2])]));
            // a block it has not; one without receipts; one of which it says that more is to come, and gives nothing
            asked([2; 32], 0, &|r| answer(r, false, &[]));
            asked([3; 32], 0, &|r| answer(r, false, &[vec![0xc0]]));
            asked([4; 32], 0, &|r| answer(r, true, &[vec![0xc0]]));
            // and more of them than the block has transactions, at once and in two answers
            asked([5; 32], 0, &|r| answer(r, false, &[list(&mine.concat())]));
            asked([5; 32], 0, &|r| answer(r, true, &[list(&mine[..2].concat())]));
            asked([5; 32], 2, &|r| answer(r, false, &[list(&mine[..2].concat())]));
            // a body: one transaction of the old form, one of a new one; and of a block that it has not
            let mut txs = vec![0xc2, 1, 2];
            rlp::put_bytes(&[2, 0xc1, 7], &mut txs);
            for bodies in [vec![list(&[list(&txs), vec![0xc0]].concat())], vec![]] {
                let (id, q) = p.recv();
                assert_eq!(id, wire::GET_BLOCK_BODIES);
                p.send(wire::BLOCK_BODIES, &wire::reply_items(wire::request_id(&q).unwrap(), &bodies));
            }
        });
        let mut p = Peer::dial_with(&node, &my_key, "evm-shard/test", &[69, 70, 71], &[], Some(8453)).unwrap();
        let wait = Duration::from_secs(5);
        assert_eq!(p.receipts(&[1; 32], 3, wait), Ok(Some(all.concat())));
        assert_eq!(p.receipts(&[2; 32], 3, wait), Ok(None));
        assert_eq!(p.receipts(&[3; 32], 0, wait), Ok(Some(vec![])));
        assert!(matches!(p.receipts(&[4; 32], 3, wait), Err(Fail::Protocol(_))));
        for most in [2, 3] {
            assert_eq!(p.receipts(&[5; 32], most, wait), Err(Fail::Protocol("more receipts than the block has")));
        }
        let body = p.body(&[1; 32], wait).unwrap().unwrap();
        assert_eq!(receipts::transactions(&body), Some(vec![&[0xc2, 1, 2][..], &[2, 0xc1, 7]]));
        assert_eq!(p.body(&[2; 32], wait), Ok(None));
        t.join().unwrap();
    }

    /// What a node sends that nobody asked for is bounded where the session's owner said so, and what was asked for does not count; nor is
    /// one message larger than he said, packed or unpacked. Where he said nothing it may send what it likes.
    #[test]
    fn of_what_nobody_asked_for_no_more_is_taken_than_was_said() {
        let mut noise = vec![0; 60_000];
        random(&mut noise);
        let (one, dull) = (list(&[1; 3000]), list(&[1; 60_000]));
        let ends = [(vec![one.clone(); 2], "more that nobody asked for than is taken"), (vec![dull], "a message does not read"), (vec![noise], "a frame larger than is taken")];
        for (bound, (then, why)) in ends.into_iter().map(|e| (true, e)).chain([(false, (vec![one.clone(); 50], ""))]) {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let std::net::SocketAddr::V4(addr) = l.local_addr().unwrap() else { panic!() };
            let node_key = new_key();
            let node = Node { key: PublicKey::from_secret_key(secp(), &node_key), addr, udp: addr.port() };
            let one = one.clone();
            let t = std::thread::spawn(move || {
                let mut p = Node_::accept(l, node_key);
                p.recv();
                p.send(wire::HELLO, &caps_hello(&[("eth", 69)]));
                p.hello = true;
                p.send(wire::STATUS, &status69(8453, 9, [7; 32]));
                p.recv();
                // three that nobody asked for, and an answer that is larger than all of them
                let (_, q) = p.recv();
                (0..3).for_each(|_| p.send(wire::TRANSACTIONS, &one));
                p.send(wire::BLOCK_HEADERS, &wire::reply_items(wire::request_id(&q).unwrap(), &[list(&[1; 40_000])]));
                then.iter().for_each(|m| p.send(wire::TRANSACTIONS, m));
                p
            });
            let mut p = Peer::dial_with(&node, &new_key(), "evm-shard/test", &[69], &[], Some(8453)).unwrap();
            if bound {
                // (enough for four of them)
                p.holds(50_000, 4 * (3003 + EACH as u64), 0);
            }
            assert_eq!(p.headers(Start::Number(5), 1, false, Duration::from_secs(5)).map(|h| h[0].len()), Ok(40_003));
            assert_eq!(p.unasked, 3 * 3003);
            let (t0, mut last) = (Instant::now(), Ok(()));
            while last.is_ok() && t0.elapsed() < Duration::from_secs(if bound { 5 } else { 1 }) {
                last = p.idle(Duration::from_millis(20));
            }
            assert_eq!(last, if bound { Err(Fail::Protocol(why)) } else { Ok(()) });
            assert!(bound || p.unasked == 53 * 3003, "{}", p.unasked);
            t.join().unwrap();
        }
        // and as time goes on something more may come
        let mut p = Purse { left: 10.0, at: Instant::now(), most: 10.0, each_second: 2.0 };
        let at = |p: &Purse, s: u64| p.at + Duration::from_secs(s);
        assert!(p.pays(10, p.at) && p.pays(4, at(&p, 2)) && !p.pays(1, p.at) && p.pays(10, at(&p, 100)) && !p.pays(1, p.at));
    }

    /// (Found by a review: whoever pays for the gas makes a block log more than is taken, and each node that had it was left for that.) An answer
    /// that is larger than is taken is read past, whether it is as long on the line or only once it is unpacked, or comes in several messages;
    /// and the session goes on. What it was on the line is paid for as if nobody had asked for it.
    #[test]
    fn an_answer_that_is_larger_than_is_taken_does_not_end_the_session() {
        let mut noise = vec![0; 60_000];
        random(&mut noise);
        let receipt = |data: &[u8]| {
            let mut log = Vec::new();
            rlp::put_bytes(&[0x33; 20], &mut log);
            log.push(0xc0);
            rlp::put_bytes(data, &mut log);
            list(&[&[2, 1, 5][..], &list(&list(&log))].concat())
        };
        let [dull, loud, half, short] = [&[0; 60_000][..], &noise, &[1; 30_000], &[1; 10]].map(receipt);
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let std::net::SocketAddr::V4(addr) = l.local_addr().unwrap() else { panic!() };
        let node_key = new_key();
        let node = Node { key: PublicKey::from_secret_key(secp(), &node_key), addr, udp: addr.port() };
        let gives = [(0, dull), (0, short.clone()), (0, loud.clone()), (1, half.clone()), (0, half), (0, short.clone()), (0, loud)];
        let t = std::thread::spawn(move || {
            let mut p = Node_::accept(l, node_key);
            p.recv();
            p.send(wire::HELLO, &caps_hello(&[("eth", 70)]));
            p.hello = true;
            p.send(wire::STATUS, &status69(8453, 9, [7; 32]));
            p.recv();
            for (more, receipt) in gives {
                let (id, q) = p.recv();
                assert_eq!(id, wire::GET_RECEIPTS);
                let mut a = Vec::new();
                rlp::put_num(wire::request_id(&q).unwrap(), &mut a);
                rlp::put_num(more, &mut a);
                a.extend(list(&list(&receipt)));
                p.send(wire::RECEIPTS, &list(&a));
            }
            p
        });
        let mut p = Peer::dial_with(&node, &new_key(), "evm-shard/test", &[70], &[], Some(8453)).unwrap();
        // (enough for one of the loud ones, and not for two)
        p.holds(50_000, 90_000, 0);
        let mut ask = || p.receipts(&[1; 32], 2, Duration::from_secs(5));
        assert_eq!([ask(), ask(), ask(), ask(), ask()], [Err(Fail::Large), Ok(Some(short.clone())), Err(Fail::Large), Err(Fail::Large), Ok(Some(short))]);
        assert_eq!(ask(), Err(Fail::Protocol("more that nobody asked for than is taken")));
        assert_eq!(p.unasked, 0);
        t.join().unwrap();
    }

    /// The first word has to be here within its time, all of it: not each byte.
    #[test]
    fn a_node_that_gives_its_first_word_byte_by_byte_holds_nobody() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let std::net::SocketAddr::V4(addr) = l.local_addr().unwrap() else { panic!() };
        let node_key = new_key();
        let node = Node { key: PublicKey::from_secret_key(secp(), &node_key), addr, udp: addr.port() };
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            // (its size, which is right; then a byte of it every now and then for as long as somebody listens)
            let (t0, _) = (Instant::now(), s.write_all(&[1, 200]));
            while t0.elapsed() < Duration::from_secs(20) && s.write_all(&[7]).is_ok() {
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let t0 = Instant::now();
        assert_eq!(Peer::dial(&node, &new_key(), "x", &[1], None).err(), Some(Fail::Timeout));
        assert!((CONNECT..CONNECT * 2).contains(&t0.elapsed()), "{:?}", t0.elapsed());
        t.join().unwrap();
    }

    #[test]
    fn a_node_that_is_full_or_of_another_network_or_without_eth() {
        // full: the goodbye comes right after the handshake, before any Hello
        let serve = |script: fn(&mut Node_)| {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let std::net::SocketAddr::V4(addr) = l.local_addr().unwrap() else { panic!() };
            let key = new_key();
            let node = Node { key: PublicKey::from_secret_key(secp(), &key), addr, udp: addr.port() };
            let t = std::thread::spawn(move || {
                let mut p = Node_::accept(l, key);
                script(&mut p);
            });
            (node, t)
        };
        let me = new_key();
        let (node, t) = serve(|p| p.send(wire::DISCONNECT, &wire::disconnect(4)));
        assert_eq!(Peer::dial(&node, &me, "x", &[1], None).err(), Some(Fail::Disconnected(4)));
        t.join().unwrap();
        let (node, t) = serve(|p| {
            p.recv();
            p.send(wire::HELLO, &caps_hello(&[("eth", 69), ("snap", 1)]));
            p.hello = true;
            p.send(wire::STATUS, &status69(56, 1, [0; 32]));
            assert_eq!(p.recv(), (wire::DISCONNECT, wire::disconnect(3)));
        });
        assert_eq!(Peer::dial(&node, &me, "x", &[1], Some(1)).err(), Some(Fail::OtherNetwork(56)));
        t.join().unwrap();
        let (node, t) = serve(|p| {
            p.recv();
            p.send(wire::HELLO, &caps_hello(&[("les", 4), ("snap", 1)]));
            p.hello = true;
            assert_eq!(p.recv(), (wire::DISCONNECT, wire::disconnect(3)));
        });
        assert_eq!(Peer::dial(&node, &me, "x", &[1], None).err(), Some(Fail::NoEth));
        t.join().unwrap();
        // a Status no Status is as large as: not said back (said back, it would not fit a frame)
        let (node, t) = serve(|p| {
            p.recv();
            p.send(wire::HELLO, &caps_hello(&[("eth", 69), ("snap", 1)]));
            p.hello = true;
            let (mut b, mut st) = (Vec::new(), Vec::new());
            rlp::put_num(69, &mut b);
            rlp::put_num(1, &mut b);
            rlp::put_bytes(&vec![0x5a; 3000], &mut b);
            rlp::put_list(&b, &mut st);
            p.send(wire::STATUS, &st);
        });
        assert_eq!(Peer::dial(&node, &me, "x", &[1], Some(1)).err(), Some(Fail::Protocol("a Status too large to be one")));
        t.join().unwrap();
        // full, and its goodbye compressed although no Hello was said: the reason is still read
        let (node, t) = serve(|p| {
            p.hello = true;
            p.send(wire::DISCONNECT, &wire::disconnect(4));
        });
        assert_eq!(Peer::dial(&node, &me, "x", &[1], None).err(), Some(Fail::Disconnected(4)));
        t.join().unwrap();
        // an answer far larger than what was asked for is not held
        let (node, t) = serve(|p| {
            p.recv();
            p.send(wire::HELLO, &caps_hello(&[("eth", 69), ("snap", 1)]));
            p.hello = true;
            let status = status69(1, 5, [7; 32]);
            p.send(wire::STATUS, &status);
            p.recv();
            let (id, q) = p.recv();
            assert_eq!(id, 0x22 + snap::GET_ACCOUNT_RANGE);
            let (mut a, mut proof) = (Vec::new(), Vec::new());
            rlp::put_num(wire::request_id(&q).unwrap(), &mut a);
            a.push(0xc0);
            rlp::put_bytes(&vec![0x11; 600 << 10], &mut proof);
            rlp::put_list(&proof, &mut a);
            p.send(0x22 + snap::ACCOUNT_RANGE, &list(&a));
        });
        let mut p = Peer::dial(&node, &me, "x", &[1], Some(1)).unwrap();
        assert_eq!(p.account_range(&[1; 32], &[2; 32], &[2; 32], 4096, Duration::from_secs(5)), Err(Fail::Protocol("an answer larger than was asked for")));
        t.join().unwrap();
        // the Status of eth/68 names its head without a number
        let mut b = Vec::new();
        rlp::put_num(68, &mut b);
        rlp::put_num(1, &mut b);
        rlp::put_bytes(&[0x0c, 0x70], &mut b);
        rlp::put_bytes(&[0x11; 32], &mut b);
        rlp::put_bytes(&[0x22; 32], &mut b);
        assert_eq!(status_head(&list(&b), 68), Some(([0x11; 32], None)));
        assert_eq!(status_head(&list(&b), 69), None);
        // that of eth/69 is counted from its fork id: as Ethereum's nodes write it, and as Polygon's (the difficulty still in it)
        for bor in [false, true] {
            let mut b = Vec::new();
            rlp::put_num(69, &mut b);
            rlp::put_num(137, &mut b);
            if bor {
                rlp::put_num(99_000_000, &mut b);
            }
            rlp::put_bytes(&[0x22; 32], &mut b);
            b.extend(list(&[0x84, 0xf9, 0x7d, 0xd2, 0x3d, 0x80]));
            rlp::put_num(5, &mut b);
            rlp::put_num(99_599_573, &mut b);
            rlp::put_bytes(&[0x33; 32], &mut b);
            assert_eq!(status_head(&list(&b), 69), Some(([0x33; 32], Some(99_599_573))), "{bor}");
            assert_eq!(wire::status_fork(&list(&b)), Some((137, [0xf9, 0x7d, 0xd2, 0x3d], 0)), "{bor}");
        }
        assert_eq!((eth_ids(68), eth_ids(69), eth_ids(70), eth_ids(71), eth_ids(72)), (17, 18, 18, 20, 22));
    }
}
