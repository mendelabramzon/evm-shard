// From cochain at 303ee32 (crates/devp2p/src/discv4.rs): evm-shard's own copy, so that it builds alone. Kept in step by hand.
//! discv4, devp2p's node discovery of version 4 (ethereum/devp2p `discv4.md`): a client's walk, and a node that stays
//! ([`Server`]).
//!
//! The networks that kept the execution client's transport find their nodes by it: BSC's and Polygon's bootnodes
//! answer nothing else (their TCP ports are shut), and Nethermind, Besu and Erigon nodes of Ethereum are found by it
//! alone. A walk pings a network's bootnodes from an ephemeral UDP port, answers their pings (a node answers FINDNODE
//! only for one that has answered its own ping: the endpoint proof), asks them for the nodes nearest random targets,
//! and asks the nodes it learns of in turn. It keeps no table and serves nobody; for as long as a walk lasts a ping
//! is answered, as the protocol asks, and nothing else is said.
//!
//! A packet is `hash || signature || type || data`: the hash keccak256 of all that follows it, the signature
//! (secp256k1, recoverable) over keccak256(type || data), at most 1,280 bytes. `data` is an RLP list -- Ping
//! `[4, from, to, expiration, enr-seq?]`, Pong `[to, ping-hash, expiration, enr-seq?]`, FindNode `[target,
//! expiration]`, Neighbors `[[ip, udp, tcp, id]..., expiration]`, an endpoint `[ip, udp, tcp]` -- and whatever
//! follows the list, or follows the items read from it, is not read (EIP-8: tested on its own packets below).

use crate::ecies::{from_pub64, pub64, random, secp};
use crate::nodes::{self, Node};
use shard_base::keccak::keccak256;
use shard_base::rlp;
use secp256k1::ecdsa::{RecoverableSignature, RecoveryId};
use secp256k1::{Message, PublicKey, SecretKey};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const PING: u8 = 1;
pub const PONG: u8 = 2;
pub const FIND_NODE: u8 = 3;
pub const NEIGHBORS: u8 = 4;
/// EIP-868: a node's record asked for, and given.
pub const ENR_REQUEST: u8 = 5;
pub const ENR_RESPONSE: u8 = 6;
/// The largest packet (the specification's bound: what is larger is not read).
pub const MAX_PACKET: usize = 1280;
/// A packet this side sends is good for this long (seconds).
const EXPIRY: u64 = 20;
/// One packet out in this long at the most: a walk asks politely.
const PACE: Duration = Duration::from_millis(15);
/// After a node's pong, FINDNODE waits this long: the node pings back first (to prove our endpoint), and is answered.
const BOND_WAIT: Duration = Duration::from_millis(400);
/// A node is asked FINDNODE at most this many times a walk (the first may come before its proof of us is done),
/// this long apart.
const ASKS: u8 = 2;
const ASK_AGAIN: Duration = Duration::from_millis(1200);

/// A packet whose hash and signature hold: who sent it (the key its signature recovers), its type and its data (the
/// RLP list; what follows the list is not read).
pub struct Packet<'a> {
    pub hash: [u8; 32],
    pub from: PublicKey,
    pub ty: u8,
    pub data: rlp::Item<'a>,
}

/// A packet of `ty` carrying `data` (an RLP list), signed with `key`.
pub fn encode(key: &SecretKey, ty: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 32 + 65];
    out.push(ty);
    out.extend_from_slice(data);
    let (rid, sig) = secp().sign_ecdsa_recoverable(&Message::from_digest(keccak256(&out[97..])), key).serialize_compact();
    out[32..96].copy_from_slice(&sig);
    out[96] = rid.to_i32() as u8;
    let h = keccak256(&out[32..]);
    out[..32].copy_from_slice(&h);
    out
}

/// A packet read: `None` unless its hash and its signature hold and its data is a list.
pub fn decode(p: &[u8]) -> Option<Packet<'_>> {
    if p.len() < 98 || p.len() > MAX_PACKET {
        return None;
    }
    let hash: [u8; 32] = p[..32].try_into().unwrap();
    if keccak256(&p[32..]) != hash {
        return None;
    }
    let rs = RecoverableSignature::from_compact(&p[32..96], RecoveryId::from_i32(p[96] as i32).ok()?).ok()?;
    let from = secp().recover_ecdsa(&Message::from_digest(keccak256(&p[97..])), &rs).ok()?;
    let (data, _) = rlp::item(&p[98..])?;
    data.list.then_some(Packet { hash, from, ty: p[97], data })
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn put_endpoint(ip: &Ipv4Addr, udp: u16, tcp: u16, out: &mut Vec<u8>) {
    let mut e = Vec::new();
    rlp::put_bytes(&ip.octets(), &mut e);
    rlp::put_num(udp as u64, &mut e);
    rlp::put_num(tcp as u64, &mut e);
    rlp::put_list(&e, out);
}

fn list(items: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    rlp::put_list(items, &mut out);
    out
}

/// Ping: version 4, our endpoint (`from`: the port we listen on, no TCP), theirs, an expiration; no record sequence.
pub fn ping(key: &SecretKey, from: &SocketAddrV4, to: &SocketAddrV4, to_tcp: u16, expiration: u64) -> Vec<u8> {
    let mut d = Vec::new();
    rlp::put_num(4, &mut d);
    put_endpoint(from.ip(), from.port(), 0, &mut d);
    put_endpoint(to.ip(), to.port(), to_tcp, &mut d);
    rlp::put_num(expiration, &mut d);
    encode(key, PING, &list(&d))
}

/// Pong: where the ping came from, its hash, an expiration.
pub fn pong(key: &SecretKey, to: &SocketAddrV4, ping_hash: &[u8; 32], expiration: u64) -> Vec<u8> {
    let mut d = Vec::new();
    put_endpoint(to.ip(), to.port(), 0, &mut d);
    rlp::put_bytes(ping_hash, &mut d);
    rlp::put_num(expiration, &mut d);
    encode(key, PONG, &list(&d))
}

/// FindNode: the nodes nearest `target` (a public key's 64 bytes, any 64 bytes) are asked for.
pub fn find_node(key: &SecretKey, target: &[u8; 64], expiration: u64) -> Vec<u8> {
    let mut d = Vec::new();
    rlp::put_bytes(target, &mut d);
    rlp::put_num(expiration, &mut d);
    encode(key, FIND_NODE, &list(&d))
}

/// Ping as a node that stays: our endpoint with the TCP port we take connections on, and our record's number (EIP-868:
/// a node that knows an older one asks for the new).
pub fn ping_as(key: &SecretKey, from: &SocketAddrV4, tcp: u16, to: &SocketAddrV4, to_tcp: u16, expiration: u64, seq: u64) -> Vec<u8> {
    let mut d = Vec::new();
    rlp::put_num(4, &mut d);
    put_endpoint(from.ip(), from.port(), tcp, &mut d);
    put_endpoint(to.ip(), to.port(), to_tcp, &mut d);
    rlp::put_num(expiration, &mut d);
    rlp::put_num(seq, &mut d);
    encode(key, PING, &list(&d))
}

/// Pong with our record's number.
pub fn pong_as(key: &SecretKey, to: &SocketAddrV4, ping_hash: &[u8; 32], expiration: u64, seq: u64) -> Vec<u8> {
    let mut d = Vec::new();
    put_endpoint(to.ip(), to.port(), 0, &mut d);
    rlp::put_bytes(ping_hash, &mut d);
    rlp::put_num(expiration, &mut d);
    rlp::put_num(seq, &mut d);
    encode(key, PONG, &list(&d))
}

/// Neighbors: the nodes named (at most twelve keep the packet under 1,280 bytes), an expiration.
pub fn neighbors(key: &SecretKey, nodes: &[Node], expiration: u64) -> Vec<u8> {
    let mut all = Vec::new();
    for n in nodes {
        let mut e = Vec::new();
        rlp::put_bytes(&n.addr.ip().octets(), &mut e);
        rlp::put_num(n.udp as u64, &mut e);
        rlp::put_num(n.addr.port() as u64, &mut e);
        rlp::put_bytes(&pub64(&n.key), &mut e);
        rlp::put_list(&e, &mut all);
    }
    let mut d = Vec::new();
    rlp::put_list(&all, &mut d);
    rlp::put_num(expiration, &mut d);
    encode(key, NEIGHBORS, &list(&d))
}

/// ENRRequest: an expiration.
pub fn enr_request(key: &SecretKey, expiration: u64) -> Vec<u8> {
    let mut d = Vec::new();
    rlp::put_num(expiration, &mut d);
    encode(key, ENR_REQUEST, &list(&d))
}

/// ENRResponse: the request's hash and our record (its RLP, as it is).
pub fn enr_response(key: &SecretKey, request_hash: &[u8; 32], record: &[u8]) -> Vec<u8> {
    let mut d = Vec::new();
    rlp::put_bytes(request_hash, &mut d);
    d.extend_from_slice(record);
    encode(key, ENR_RESPONSE, &list(&d))
}

/// An ENRRequest's expiration.
pub fn read_enr_request(data: &rlp::Item) -> Option<u64> {
    let mut f = data.body;
    rlp::take(&mut f)?.uint()
}

/// An ENRResponse's request hash and the record's RLP.
pub fn read_enr_response<'a>(data: &rlp::Item<'a>) -> Option<([u8; 32], &'a [u8])> {
    let mut f = data.body;
    let hash = rlp::take(&mut f)?.bytes()?.try_into().ok()?;
    let before = f;
    let rec = rlp::take(&mut f)?;
    rec.list.then_some((hash, &before[..before.len() - f.len()]))
}

/// A Ping's TCP port of its sender (its `from` endpoint's third item) and its expiration.
pub fn read_ping_from(data: &rlp::Item) -> Option<(u16, u64)> {
    let mut f = data.body;
    rlp::take(&mut f)?;
    let from = rlp::take(&mut f)?;
    let mut e = from.body;
    rlp::take(&mut e)?;
    rlp::take(&mut e)?;
    let tcp = rlp::take(&mut e).and_then(|x| x.uint()).and_then(|x| u16::try_from(x).ok()).unwrap_or(0);
    rlp::take(&mut f)?.list.then_some(())?;
    Some((tcp, rlp::take(&mut f)?.uint()?))
}

/// A Ping's expiration (its fourth item).
pub fn read_ping(data: &rlp::Item) -> Option<u64> {
    let mut f = data.body;
    rlp::take(&mut f)?; // the version: any (EIP-8)
    rlp::take(&mut f)?.list.then_some(())?;
    rlp::take(&mut f)?.list.then_some(())?;
    rlp::take(&mut f)?.uint()
}

/// A Pong's ping hash and expiration.
pub fn read_pong(data: &rlp::Item) -> Option<([u8; 32], u64)> {
    let mut f = data.body;
    rlp::take(&mut f)?.list.then_some(())?;
    let hash = rlp::take(&mut f)?.bytes()?.try_into().ok()?;
    Some((hash, rlp::take(&mut f)?.uint()?))
}

/// A FindNode's target and expiration.
pub fn read_find_node(data: &rlp::Item) -> Option<([u8; 64], u64)> {
    let mut f = data.body;
    let target = rlp::take(&mut f)?.bytes()?.try_into().ok()?;
    Some((target, rlp::take(&mut f)?.uint()?))
}

/// The nodes a Neighbors packet names (those at IPv4 addresses whose key is a point of the curve: the others are not
/// dialled here), and its expiration.
pub fn read_neighbors(data: &rlp::Item) -> Option<(Vec<Node>, u64)> {
    let mut f = data.body;
    let all = rlp::take(&mut f)?;
    let expiration = rlp::take(&mut f)?.uint()?;
    if !all.list {
        return None;
    }
    let (mut r, mut out) = (all.body, Vec::new());
    while !r.is_empty() {
        let n = rlp::take(&mut r)?;
        if !n.list {
            return None;
        }
        let mut g = n.body;
        let ip = rlp::take(&mut g)?.bytes()?;
        let (udp, tcp) = (rlp::take(&mut g)?.uint()?, rlp::take(&mut g)?.uint()?);
        let id = rlp::take(&mut g)?.bytes()?;
        let (Ok(ip4), Ok(udp), Ok(tcp)) = (<[u8; 4]>::try_from(ip), u16::try_from(udp), u16::try_from(tcp)) else { continue };
        if let Some(key) = from_pub64(id) {
            out.push(Node { key, addr: SocketAddrV4::new(Ipv4Addr::from(ip4), tcp), udp });
        }
    }
    Some((out, expiration))
}

/// What a walk did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Walk {
    /// Pings sent, and pongs that answered them.
    pub pinged: u32,
    pub answered: u32,
    /// FindNode sent, and Neighbors packets that came back.
    pub asked: u32,
    pub neighbors: u32,
    /// Nodes named in them that were new to the caller, and pings of others that this side answered.
    pub found: u32,
    pub pings_answered: u32,
}

struct Peer {
    addr: SocketAddrV4,
    ping: [u8; 32],
    ponged: bool,
    asks: u8,
    next_ask: Option<Instant>,
    last_ask: Option<Instant>,
}

/// A walk of a network from `boot`, for `secs` seconds at the most: every node a Neighbors packet names is handed to
/// `each` (true: it was new to the caller, and counts), until `max` were; up to `ask` of the new ones are asked in turn.
/// The bootnodes' own addresses are taken as given; a learned node is pinged only at an address that is `dialable`.
pub fn walk(key: &SecretKey, boot: &[Node], secs: u64, max: usize, ask: usize, each: &mut dyn FnMut(&Node) -> bool) -> std::io::Result<Walk> {
    let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))?;
    walk_on(&sock, key, boot, Duration::from_secs(secs), max, ask, each)
}

fn walk_on(sock: &UdpSocket, key: &SecretKey, boot: &[Node], secs: Duration, max: usize, ask: usize, each: &mut dyn FnMut(&Node) -> bool) -> std::io::Result<Walk> {
    sock.set_read_timeout(Some(Duration::from_millis(5)))?;
    let me = match sock.local_addr()? {
        SocketAddr::V4(a) => SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, a.port()),
        SocketAddr::V6(a) => SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, a.port()),
    };
    let mut peers: HashMap<[u8; 64], Peer> = HashMap::new();
    let mut to_ping: VecDeque<Node> = boot.iter().cloned().collect();
    let mut queued: HashSet<[u8; 64]> = boot.iter().map(|n| pub64(&n.key)).collect();
    let (deadline, mut w, mut next_send, mut buf) = (Instant::now() + secs, Walk::default(), Instant::now(), [0u8; MAX_PACKET]);
    while Instant::now() < deadline && (w.found as usize) < max {
        match sock.recv_from(&mut buf) {
            Ok((n, SocketAddr::V4(src))) => {
                let Some(p) = decode(&buf[..n]) else { continue };
                let now = now_secs();
                let id = pub64(&p.from);
                match p.ty {
                    // answered whoever it is: a node checks our endpoint before it answers us
                    PING => {
                        if read_ping(&p.data).is_some_and(|e| e >= now) {
                            sock.send_to(&pong(key, &src, &p.hash, now + EXPIRY), src)?;
                            w.pings_answered += 1;
                        }
                    }
                    PONG => {
                        let Some(peer) = peers.get_mut(&id) else { continue };
                        if !peer.ponged && read_pong(&p.data).is_some_and(|(h, e)| h == peer.ping && e >= now) && peer.addr.ip() == src.ip() {
                            peer.ponged = true;
                            peer.next_ask = Some(Instant::now() + BOND_WAIT);
                            w.answered += 1;
                        }
                    }
                    NEIGHBORS => {
                        // only from a node asked within the last few seconds
                        let Some(peer) = peers.get(&id) else { continue };
                        if peer.last_ask.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) || peer.addr.ip() != src.ip() {
                            continue;
                        }
                        let Some((found, e)) = read_neighbors(&p.data) else { continue };
                        if e < now {
                            continue;
                        }
                        w.neighbors += 1;
                        for node in found {
                            if node.addr.port() == 0 || !nodes::dialable(&node.addr) || !nodes::dialable(&SocketAddrV4::new(*node.addr.ip(), node.udp)) {
                                continue;
                            }
                            if each(&node) {
                                w.found += 1;
                                if queued.len() < boot.len() + ask && queued.insert(pub64(&node.key)) {
                                    to_ping.push_back(node);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            // an ICMP "port unreachable" from an earlier send comes back as an error of this read: not the walk's end
            Err(e) if matches!(e.kind(), ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset) => {}
            Err(e) => return Err(e),
        }
        let now = Instant::now();
        if now < next_send {
            continue;
        }
        next_send = now + PACE;
        // a node that answered and is due to be asked, else the next to ping
        if let Some((_, p)) = peers.iter_mut().find(|(_, p)| p.ponged && p.asks < ASKS && p.next_ask.is_some_and(|t| t <= now)) {
            let mut target = [0u8; 64];
            random(&mut target);
            p.asks += 1;
            p.last_ask = Some(now);
            p.next_ask = Some(now + ASK_AGAIN);
            let _ = sock.send_to(&find_node(key, &target, now_secs() + EXPIRY), p.addr);
            w.asked += 1;
        } else if let Some(n) = to_ping.pop_front() {
            let to = SocketAddrV4::new(*n.addr.ip(), n.udp);
            let packet = ping(key, &me, &to, n.addr.port(), now_secs() + EXPIRY);
            let hash: [u8; 32] = packet[..32].try_into().unwrap();
            if sock.send_to(&packet, to).is_ok() {
                w.pinged += 1;
                peers.insert(pub64(&n.key), Peer { addr: to, ping: hash, ponged: false, asks: 0, next_ask: None, last_ask: None });
            }
        }
    }
    Ok(w)
}

/// How long a node's pong to our ping proves its endpoint (geth's bond: a day).
const BOND_FOR: Duration = Duration::from_secs(24 * 3600);
/// Nodes kept to name in our Neighbors answers: the newest.
const KEEP_KNOWN: usize = 4096;
/// Nodes in one Neighbors packet, and in an answer.
const PER_PACKET: usize = 12;
const PER_ANSWER: usize = 16;

/// What a node that stays did since it began.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Served {
    /// Pings of others answered, and those pinged back (no bond of ours with them yet).
    pub pings_answered: u64,
    pub pinged_back: u64,
    /// FindNode and ENRRequest packets answered (only for a node whose pong proved its endpoint).
    pub find_nodes_answered: u64,
    pub records_given: u64,
    /// Our walks: pings sent, pongs that bonded, FindNode sent, Neighbors packets, nodes new to the caller.
    pub pinged: u64,
    pub bonded: u64,
    pub asked: u64,
    pub neighbors: u64,
    pub found: u64,
    pub walks: u64,
}

/// discv4 as a node that stays, on the port our record names. Whoever pings is answered with our record's number
/// and, if we have no bond with it, pinged back (so the node may add us to its table, as geth does: the TCP port our
/// ping names is the one it will dial); a node whose pong proved its endpoint is answered FindNode (the nodes we
/// know nearest its target) and ENRRequest (our record: what a client reads before it dials -- geth's dialer takes a
/// node only if its record's `eth` names a fork of its own chain). And we walk the network from the bootnodes again
/// and again from the same socket, so every node we ping learns where we are and where we listen.
pub struct Server {
    sock: UdpSocket,
    key: SecretKey,
    /// our address and UDP port, and the TCP port we take connections on
    me: SocketAddrV4,
    tcp: u16,
    record: std::sync::Mutex<(u64, Vec<u8>)>,
    served: std::sync::Mutex<Served>,
}

struct Walker {
    at: SocketAddrV4,
    asks: u8,
    next_ask: Option<Instant>,
    last_ask: Option<Instant>,
}

impl Server {
    /// The socket on `port` (UDP) of `ip`; `tcp`: the port our pings name for connections.
    pub fn bind(key: SecretKey, ip: Ipv4Addr, port: u16, tcp: u16) -> std::io::Result<std::sync::Arc<Server>> {
        let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port))?;
        let port = sock.local_addr()?.port();
        sock.set_read_timeout(Some(Duration::from_millis(5)))?;
        Ok(std::sync::Arc::new(Server { sock, key, me: SocketAddrV4::new(ip, port), tcp, record: std::sync::Mutex::new((0, Vec::new())), served: std::sync::Mutex::new(Served::default()) }))
    }

    pub fn port(&self) -> u16 {
        self.me.port()
    }

    /// Our record (its RLP) and its number: what an ENRRequest is given, and what our pings and pongs say.
    pub fn set_record(&self, seq: u64, record: Vec<u8>) {
        *self.record.lock().unwrap() = (seq, record);
    }

    pub fn served(&self) -> Served {
        *self.served.lock().unwrap()
    }

    /// Answers and walks until `stop`: a walk from `boot` every `every` (each node a Neighbors packet names goes to
    /// `each` -- true: new to the caller; up to `ask` of the new are pinged and asked in turn), `known` the nodes to
    /// name to others from the start.
    pub fn run(&self, boot: &[Node], known: &[Node], every: Duration, ask: usize, each: &mut dyn FnMut(&Node) -> bool, stop: &std::sync::atomic::AtomicBool) {
        let key = &self.key;
        let mut bonded: HashMap<[u8; 64], Instant> = HashMap::new();
        let mut pings: HashMap<[u8; 64], ([u8; 32], SocketAddrV4, Instant)> = HashMap::new();
        let mut walkers: HashMap<[u8; 64], Walker> = HashMap::new();
        let (mut to_ping, mut queued): (VecDeque<Node>, HashSet<[u8; 64]>) = (VecDeque::new(), HashSet::new());
        let mut kept: VecDeque<Node> = known.iter().filter(|n| nodes::dialable(&n.addr)).cloned().collect();
        let mut kept_ids: HashSet<[u8; 64]> = kept.iter().map(|n| pub64(&n.key)).collect();
        let (mut next_walk, mut next_send, mut next_prune) = (Instant::now(), Instant::now(), Instant::now());
        let mut buf = [0u8; MAX_PACKET];
        let keep = |n: &Node, kept: &mut VecDeque<Node>, kept_ids: &mut HashSet<[u8; 64]>| {
            if n.addr.port() != 0 && nodes::dialable(&n.addr) && kept_ids.insert(pub64(&n.key)) {
                kept.push_back(n.clone());
                while kept.len() > KEEP_KNOWN {
                    if let Some(o) = kept.pop_front() {
                        kept_ids.remove(&pub64(&o.key));
                    }
                }
            }
        };
        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
            let seq = self.record.lock().unwrap().0;
            match self.sock.recv_from(&mut buf) {
                Ok((n, SocketAddr::V4(src))) => {
                    let Some(p) = decode(&buf[..n]) else { continue };
                    let (now, id) = (now_secs(), pub64(&p.from));
                    let is_bonded = bonded.get(&id).is_some_and(|t| t.elapsed() < BOND_FOR);
                    match p.ty {
                        PING => {
                            let Some((tcp, e)) = read_ping_from(&p.data) else { continue };
                            if e < now {
                                continue;
                            }
                            let _ = self.sock.send_to(&pong_as(key, &src, &p.hash, now + EXPIRY, seq), src);
                            self.served.lock().unwrap().pings_answered += 1;
                            if !is_bonded && !pings.contains_key(&id) {
                                let packet = ping_as(key, &self.me, self.tcp, &src, tcp, now + EXPIRY, seq);
                                if self.sock.send_to(&packet, src).is_ok() {
                                    pings.insert(id, (packet[..32].try_into().unwrap(), src, Instant::now()));
                                    self.served.lock().unwrap().pinged_back += 1;
                                }
                            }
                            // a node that pings us may dial us, or be dialled: its TCP port is the one its ping names
                            if tcp != 0 {
                                let node = Node { key: p.from, addr: SocketAddrV4::new(*src.ip(), tcp), udp: src.port() };
                                if nodes::dialable(&node.addr) && each(&node) {
                                    self.served.lock().unwrap().found += 1;
                                }
                                keep(&node, &mut kept, &mut kept_ids);
                            }
                        }
                        PONG => {
                            let Some((h, e)) = read_pong(&p.data) else { continue };
                            let Some((want, at, _)) = pings.get(&id) else { continue };
                            if h != *want || e < now || at.ip() != src.ip() {
                                continue;
                            }
                            pings.remove(&id);
                            bonded.insert(id, Instant::now());
                            self.served.lock().unwrap().bonded += 1;
                            if let Some(w) = walkers.get_mut(&id) {
                                w.next_ask = Some(Instant::now() + BOND_WAIT);
                            }
                        }
                        FIND_NODE if is_bonded => {
                            let Some((target, e)) = read_find_node(&p.data) else { continue };
                            if e < now {
                                continue;
                            }
                            let t = keccak256(&target);
                            let mut near: Vec<(&Node, [u8; 32])> = kept
                                .iter()
                                .map(|n| {
                                    let k = keccak256(&pub64(&n.key));
                                    let mut d = [0u8; 32];
                                    for i in 0..32 {
                                        d[i] = k[i] ^ t[i];
                                    }
                                    (n, d)
                                })
                                .collect();
                            near.sort_by(|a, b| a.1.cmp(&b.1));
                            let near: Vec<Node> = near.into_iter().take(PER_ANSWER).map(|x| x.0.clone()).collect();
                            for chunk in near.chunks(PER_PACKET) {
                                let _ = self.sock.send_to(&neighbors(key, chunk, now + EXPIRY), src);
                            }
                            if near.is_empty() {
                                let _ = self.sock.send_to(&neighbors(key, &[], now + EXPIRY), src);
                            }
                            self.served.lock().unwrap().find_nodes_answered += 1;
                        }
                        ENR_REQUEST if is_bonded => {
                            if read_enr_request(&p.data).is_none_or(|e| e < now) {
                                continue;
                            }
                            let rec = self.record.lock().unwrap().1.clone();
                            if !rec.is_empty() {
                                let _ = self.sock.send_to(&enr_response(key, &p.hash, &rec), src);
                                self.served.lock().unwrap().records_given += 1;
                            }
                        }
                        NEIGHBORS => {
                            let Some(w) = walkers.get(&id) else { continue };
                            if w.last_ask.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) || !is_bonded || w.at.ip() != src.ip() {
                                continue;
                            }
                            let Some((found, e)) = read_neighbors(&p.data) else { continue };
                            if e < now {
                                continue;
                            }
                            self.served.lock().unwrap().neighbors += 1;
                            for node in found {
                                if node.addr.port() == 0 || !nodes::dialable(&node.addr) || !nodes::dialable(&SocketAddrV4::new(*node.addr.ip(), node.udp)) {
                                    continue;
                                }
                                keep(&node, &mut kept, &mut kept_ids);
                                if each(&node) {
                                    self.served.lock().unwrap().found += 1;
                                    if queued.len() < boot.len() + ask && queued.insert(pub64(&node.key)) {
                                        to_ping.push_back(node);
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Ok(_) => {}
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset) => {}
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
            let now = Instant::now();
            if now >= next_prune {
                next_prune = now + Duration::from_secs(10);
                pings.retain(|_, x| x.2.elapsed() < Duration::from_secs(20));
                bonded.retain(|_, t| t.elapsed() < BOND_FOR);
                walkers.retain(|_, w| w.asks < ASKS || w.last_ask.is_some_and(|t| t.elapsed() < Duration::from_secs(10)));
            }
            if now >= next_walk && to_ping.is_empty() {
                next_walk = now + every;
                queued = boot.iter().map(|n| pub64(&n.key)).collect();
                to_ping = boot.iter().cloned().collect();
                self.served.lock().unwrap().walks += 1;
            }
            if now < next_send {
                continue;
            }
            next_send = now + PACE;
            // a node that answered and is due to be asked, else the next to ping
            if let Some((_, w)) = walkers.iter_mut().find(|(id, w)| w.asks < ASKS && w.next_ask.is_some_and(|t| t <= now) && bonded.contains_key(*id)) {
                let mut target = [0u8; 64];
                random(&mut target);
                w.asks += 1;
                w.last_ask = Some(now);
                w.next_ask = Some(now + ASK_AGAIN);
                let _ = self.sock.send_to(&find_node(key, &target, now_secs() + EXPIRY), w.at);
                self.served.lock().unwrap().asked += 1;
            } else if let Some(n) = to_ping.pop_front() {
                let to = SocketAddrV4::new(*n.addr.ip(), n.udp);
                let id = pub64(&n.key);
                let packet = ping_as(key, &self.me, self.tcp, &to, n.addr.port(), now_secs() + EXPIRY, seq);
                if self.sock.send_to(&packet, to).is_ok() {
                    pings.insert(id, (packet[..32].try_into().unwrap(), to, now));
                    walkers.insert(id, Walker { at: to, asks: 0, next_ask: None, last_ask: None });
                    self.served.lock().unwrap().pinged += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        let s: String = s.split_whitespace().collect();
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    /// EIP-8's packets, "signed using the secp256k1 node key b71c71a6..f291": every one is read, whatever it carries
    /// past what version 4 says (more list items, a later version, random bytes after the list).
    #[test]
    fn the_packets_of_eip8_are_read() {
        let key = SecretKey::from_slice(&unhex("b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291")).unwrap();
        let signer = PublicKey::from_secret_key(secp(), &key);
        let ping4 = unhex(
            "e9614ccfd9fc3e74360018522d30e1419a143407ffcce748de3e22116b7e8dc92ff74788c0b6663a
             aa3d67d641936511c8f8d6ad8698b820a7cf9e1be7155e9a241f556658c55428ec0563514365799a
             4be2be5a685a80971ddcfa80cb422cdd0101ec04cb847f000001820cfa8215a8d790000000000000
             000000000000000000018208ae820d058443b9a3550102",
        );
        let ping555 = unhex(
            "577be4349c4dd26768081f58de4c6f375a7a22f3f7adda654d1428637412c3d7fe917cadc56d4e5e
             7ffae1dbe3efffb9849feb71b262de37977e7c7a44e677295680e9e38ab26bee2fcbae207fba3ff3
             d74069a50b902a82c9903ed37cc993c50001f83e82022bd79020010db83c4d001500000000abcdef
             12820cfa8215a8d79020010db885a308d313198a2e037073488208ae82823a8443b9a355c5010203
             040531b9019afde696e582a78fa8d95ea13ce3297d4afb8ba6433e4154caa5ac6431af1b80ba7602
             3fa4090c408f6b4bc3701562c031041d4702971d102c9ab7fa5eed4cd6bab8f7af956f7d565ee191
             7084a95398b6a21eac920fe3dd1345ec0a7ef39367ee69ddf092cbfe5b93e5e568ebc491983c09c7
             6d922dc3",
        );
        let pong_ = unhex(
            "09b2428d83348d27cdf7064ad9024f526cebc19e4958f0fdad87c15eb598dd61d08423e0bf66b206
             9869e1724125f820d851c136684082774f870e614d95a2855d000f05d1648b2d5945470bc187c2d2
             216fbe870f43ed0909009882e176a46b0102f846d79020010db885a308d313198a2e037073488208
             ae82823aa0fbc914b16819237dcd8801d7e53f69e9719adecb3cc0e790c57e91ca4461c9548443b9
             a355c6010203c2040506a0c969a58f6f9095004c0177a6b47f451530cab38966a25cca5cb58f0555
             42124e",
        );
        let find = unhex(
            "c7c44041b9f7c7e41934417ebac9a8e1a4c6298f74553f2fcfdcae6ed6fe53163eb3d2b52e39fe91
             831b8a927bf4fc222c3902202027e5e9eb812195f95d20061ef5cd31d502e47ecb61183f74a504fe
             04c51e73df81f25c4d506b26db4517490103f84eb840ca634cae0d49acb401d8a4c6b6fe8c55b70d
             115bf400769cc1400f3258cd31387574077f301b421bc84df7266c44e9e6d569fc56be0081290476
             7bf5ccd1fc7f8443b9a35582999983999999280dc62cc8255c73471e0a61da0c89acdc0e035e260a
             dd7fc0c04ad9ebf3919644c91cb247affc82b69bd2ca235c71eab8e49737c937a2c396",
        );
        let neighbors = unhex(
            "c679fc8fe0b8b12f06577f2e802d34f6fa257e6137a995f6f4cbfc9ee50ed3710faf6e66f932c4c8
             d81d64343f429651328758b47d3dbc02c4042f0fff6946a50f4a49037a72bb550f3a7872363a83e1
             b9ee6469856c24eb4ef80b7535bcf99c0004f9015bf90150f84d846321163782115c82115db84031
             55e1427f85f10a5c9a7755877748041af1bcd8d474ec065eb33df57a97babf54bfd2103575fa8291
             15d224c523596b401065a97f74010610fce76382c0bf32f84984010203040101b840312c55512422
             cf9b8a4097e9a6ad79402e87a15ae909a4bfefa22398f03d20951933beea1e4dfa6f968212385e82
             9f04c2d314fc2d4e255e0d3bc08792b069dbf8599020010db83c4d001500000000abcdef12820d05
             820d05b84038643200b172dcfef857492156971f0e6aa2c538d8b74010f8e140811d53b98c765dd2
             d96126051913f44582e8c199ad7c6d6819e9a56483f637feaac9448aacf8599020010db885a308d3
             13198a2e037073488203e78203e8b8408dcab8618c3253b558d459da53bd8fa68935a719aff8b811
             197101a4b2b47dd2d47295286fc00cc081bb542d760717d1bdd6bec2c37cd72eca367d6dd3b9df73
             8443b9a355010203b525a138aa34383fec3d2719a0",
        );
        // (their expiration is 2006's: read, as a walk would not take it)
        for (p, ty) in [(&ping4, PING), (&ping555, PING), (&pong_, PONG), (&find, FIND_NODE), (&neighbors, NEIGHBORS)] {
            let d = decode(p).unwrap_or_else(|| panic!("type {ty} does not read"));
            assert_eq!((d.ty, d.from), (ty, signer));
        }
        assert_eq!(read_ping(&decode(&ping4).unwrap().data), Some(0x43b9a355));
        assert_eq!(read_ping(&decode(&ping555).unwrap().data), Some(0x43b9a355));
        let (h, e) = read_pong(&decode(&pong_).unwrap().data).unwrap();
        assert_eq!((h[..4].to_vec(), e), (vec![0xfb, 0xc9, 0x14, 0xb1], 0x43b9a355));
        let (target, e) = read_find_node(&decode(&find).unwrap().data).unwrap();
        assert_eq!((target[..4].to_vec(), e), (vec![0xca, 0x63, 0x4c, 0xae], 0x43b9a355));
        // two nodes at IPv4 addresses, two at IPv6 (not dialled here)
        let (found, e) = read_neighbors(&decode(&neighbors).unwrap().data).unwrap();
        assert_eq!(e, 0x43b9a355);
        assert_eq!(found.iter().map(|n| (n.addr.to_string(), n.udp)).collect::<Vec<_>>(), vec![("99.33.22.55:4445".to_string(), 4444), ("1.2.3.4:1".to_string(), 1)]);
        // a byte changed anywhere: the hash, or (the hash made again) the signature, no longer holds
        let mut bad = ping4.clone();
        bad[60] ^= 1;
        assert!(decode(&bad).is_none());
        let h = keccak256(&bad[32..]);
        bad[..32].copy_from_slice(&h);
        assert!(decode(&bad).is_none_or(|d| d.from != signer));
        assert!(decode(&ping4[..97]).is_none() && decode(&vec![0u8; MAX_PACKET + 1]).is_none());
    }

    #[test]
    fn what_this_side_sends_reads_back() {
        let key = crate::ecies::new_key();
        let me = PublicKey::from_secret_key(secp(), &key);
        let (from, to) = ("0.0.0.0:30311".parse().unwrap(), "52.69.102.73:30311".parse().unwrap());
        let p = ping(&key, &from, &to, 30311, 1_900_000_000);
        let d = decode(&p).unwrap();
        assert_eq!((d.ty, d.from, read_ping(&d.data)), (PING, me, Some(1_900_000_000)));
        let q = pong(&key, &to, &d.hash, 1_900_000_001);
        assert_eq!(read_pong(&decode(&q).unwrap().data), Some((d.hash, 1_900_000_001)));
        let f = find_node(&key, &[7u8; 64], 5);
        assert_eq!(read_find_node(&decode(&f).unwrap().data), Some(([7u8; 64], 5)));
        assert!(p.len() <= MAX_PACKET);
    }

    /// Two nodes that stay, on this machine: A walks from B -- B answers A's ping and pings back, A answers, B names
    /// the nodes it knows nearest A's target, and A's record number is in its pings; a third side that has bonded with
    /// B asks for B's record and is given it, and one that has not is given nothing.
    #[test]
    fn a_node_that_stays_answers_and_walks() {
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        let (ka, kb) = (crate::ecies::new_key(), crate::ecies::new_key());
        let lo = Ipv4Addr::LOCALHOST;
        let (a, b) = (Server::bind(ka, lo, 0, 30401).unwrap(), Server::bind(kb, lo, 0, 30402).unwrap());
        b.set_record(7, vec![0xc3, 0x01, 0x02, 0x03]);
        a.set_record(9, vec![0xc1, 0x05]);
        let told: Vec<Node> = (0..20).map(|i| Node { key: PublicKey::from_secret_key(secp(), &crate::ecies::new_key()), addr: format!("{}.4.5.6:30311", 20 + i).parse().unwrap(), udp: 30311 }).collect();
        let stop = Arc::new(AtomicBool::new(false));
        let (b2, s2, told2) = (b.clone(), stop.clone(), told.clone());
        let tb = std::thread::spawn(move || b2.run(&[], &told2, Duration::from_secs(3600), 0, &mut |_| false, &s2));
        let b_node = Node { key: PublicKey::from_secret_key(secp(), &kb), addr: SocketAddrV4::new(lo, 30402), udp: b.port() };
        let (a2, s3) = (a.clone(), stop.clone());
        let found = Arc::new(std::sync::Mutex::new(HashSet::new()));
        let f2 = found.clone();
        let ta = std::thread::spawn(move || a2.run(&[b_node], &[], Duration::from_secs(3600), 0, &mut |n| f2.lock().unwrap().insert(n.addr), &s3));
        let t0 = Instant::now();
        while found.lock().unwrap().len() < 16 && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        // a third side: unbonded, its ENRRequest is not answered; bonded (its pong to B's ping-back), it is
        let kc = crate::ecies::new_key();
        let c = UdpSocket::bind("127.0.0.1:0").unwrap();
        c.set_read_timeout(Some(Duration::from_millis(400))).unwrap();
        let to_b = SocketAddrV4::new(lo, b.port());
        let mut buf = [0u8; MAX_PACKET];
        c.send_to(&enr_request(&kc, now_secs() + 20), to_b).unwrap();
        assert!(c.recv_from(&mut buf).is_err(), "an unbonded node is given no record");
        let me_c = match c.local_addr().unwrap() { SocketAddr::V4(x) => x, _ => unreachable!() };
        c.send_to(&ping_as(&kc, &me_c, 30403, &to_b, 30402, now_secs() + 20, 1), to_b).unwrap();
        let (mut ponged, mut pinged_back) = (None, false);
        let t1 = Instant::now();
        while (ponged.is_none() || !pinged_back) && t1.elapsed() < Duration::from_secs(3) {
            let Ok((n, _)) = c.recv_from(&mut buf) else { continue };
            let p = decode(&buf[..n]).unwrap();
            match p.ty {
                PONG => ponged = Some(p.data.body.to_vec()),
                PING => {
                    pinged_back = true;
                    c.send_to(&pong_as(&kc, &to_b, &p.hash, now_secs() + 20, 1), to_b).unwrap();
                }
                _ => {}
            }
        }
        assert!(ponged.is_some() && pinged_back);
        std::thread::sleep(Duration::from_millis(50));
        let req = enr_request(&kc, now_secs() + 20);
        c.send_to(&req, to_b).unwrap();
        let (n, _) = c.recv_from(&mut buf).unwrap();
        let p = decode(&buf[..n]).unwrap();
        assert_eq!(p.ty, ENR_RESPONSE);
        let (h, rec) = read_enr_response(&p.data).unwrap();
        assert_eq!((h, rec), (req[..32].try_into().unwrap(), &[0xc3, 0x01, 0x02, 0x03][..]));
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        ta.join().unwrap();
        tb.join().unwrap();
        // A was told B's sixteen nearest of the twenty (none pinged: `ask` 0 keeps the test on this machine); B
        // answered A's ping and pinged it back, and A's walk bonded
        let (sa, sb) = (a.served(), b.served());
        assert_eq!(found.lock().unwrap().len(), 16, "{sa:?} {sb:?}");
        assert!(sa.pinged >= 1 && sa.bonded >= 1 && sa.asked >= 1 && sa.neighbors >= 1 && sa.pings_answered >= 1, "{sa:?}");
        assert!(sb.pings_answered >= 2 && sb.pinged_back >= 2 && sb.find_nodes_answered >= 1 && sb.records_given == 1, "{sb:?}");
    }

    /// A node played on this machine: it answers a ping with a pong and a ping of its own, and FINDNODE -- only once
    /// its own ping was answered -- with a Neighbors packet naming three nodes (one of them twice, one at an address no
    /// listener dials).
    #[test]
    fn a_walk_proves_its_endpoint_and_is_told_nodes() {
        let node_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let (node_key, walker_key) = (crate::ecies::new_key(), crate::ecies::new_key());
        let node = Node { key: PublicKey::from_secret_key(secp(), &node_key), addr: "127.0.0.1:30311".parse().unwrap(), udp: node_sock.local_addr().unwrap().port() };
        let named: Vec<Node> = (0..3).map(|i| Node { key: PublicKey::from_secret_key(secp(), &crate::ecies::new_key()), addr: format!("{}.4.5.6:30311", 20 + i).parse().unwrap(), udp: 30311 }).collect();
        let mut private = named[0].clone();
        private.addr = "10.0.0.1:30311".parse().unwrap();
        let private_addr = private.addr;
        let t = std::thread::spawn(move || {
            node_sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let (mut buf, mut proven, mut answered) = ([0u8; MAX_PACKET], false, 0);
            let mut my_ping = [0u8; 32];
            while answered < 1 {
                let (n, src) = node_sock.recv_from(&mut buf).unwrap();
                let SocketAddr::V4(src) = src else { panic!() };
                let p = decode(&buf[..n]).unwrap();
                let exp = now_secs() + 20;
                match p.ty {
                    PING => {
                        node_sock.send_to(&pong(&node_key, &src, &p.hash, exp), src).unwrap();
                        let mine = ping(&node_key, &"0.0.0.0:0".parse().unwrap(), &src, 0, exp);
                        my_ping.copy_from_slice(&mine[..32]);
                        node_sock.send_to(&mine, src).unwrap();
                    }
                    PONG => proven |= read_pong(&p.data).unwrap().0 == my_ping,
                    FIND_NODE if proven => {
                        let mut all = Vec::new();
                        for n in [&named[0], &named[1], &named[1], &private, &named[2]] {
                            let mut e = Vec::new();
                            rlp::put_bytes(&n.addr.ip().octets(), &mut e);
                            rlp::put_num(n.udp as u64, &mut e);
                            rlp::put_num(n.addr.port() as u64, &mut e);
                            rlp::put_bytes(&pub64(&n.key), &mut e);
                            rlp::put_list(&e, &mut all);
                        }
                        let mut d = Vec::new();
                        rlp::put_list(&all, &mut d);
                        rlp::put_num(exp, &mut d);
                        node_sock.send_to(&encode(&node_key, NEIGHBORS, &list(&d)), src).unwrap();
                        answered += 1;
                    }
                    _ => {}
                }
            }
        });
        let mut seen = HashSet::new();
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let w = walk_on(&sock, &walker_key, &[node], Duration::from_secs(5), 3, 0, &mut |n| seen.insert(n.addr)).unwrap();
        t.join().unwrap();
        assert_eq!((w.pinged, w.answered, w.pings_answered, w.neighbors, w.found), (1, 1, 1, 1, 3), "{w:?}");
        assert_eq!(seen.len(), 3);
        assert!(!seen.contains(&private_addr));
    }
}
