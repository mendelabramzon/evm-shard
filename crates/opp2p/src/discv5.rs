// From cochain at 815eec8 (crates/opp2p/src/discv5.rs): evm-shard's own copy, so that it builds alone. Kept in step by hand.
// Not in cochain's yet (2026-12-24): the signature of every record a node names is checked, of one answer sixteen are taken
// at the most, a crawl brings two records of one address at the most, packets are counted, by their address and all (a node
// whose record names a port is written to by anybody), a node may be of a network with a protocol id of its own
// (`Node::start_in`), and a record's `opel` is read (the fork id of an OP Stack chain's execution node). And: whom something was
// asked is read whatever others send, what is told in a second is bounded, one address is known for two nodes at the most, a
// crawl is no stack that an answer decides (`walk`) and ends after half a minute, and it finds only what may be dialled.
//! Node discovery v5 (discv5.1): a node of the DHT on one UDP socket. It asks -- the records a node knows (FINDNODE),
//! at the distances where most of them are, and the nodes it names in turn -- and it answers, so that it can be found:
//! a packet from a node with no session gets a challenge (WHOAREYOU), a handshake opens a session, and then PING is
//! answered with PONG, FINDNODE with the records it knows at those distances (its own at 0), TALKREQ with an empty
//! TALKRESP. Its own record says where it is and what it is (`Entries`), so that a node of that network that walks
//! the DHT finds it -- and dials it.
//!
//! The wire (the spec's `wire.md`): a packet is a masking IV (16 bytes), the header masked with AES-CTR under the
//! destination's node id, and the message under AES-GCM. A node that has no session answers WHOAREYOU; the other
//! answers with a handshake -- an ephemeral key, the session's keys from ECDH and HKDF over the challenge, its node
//! key's signature over the challenge, its record if the challenger's is older -- carrying the message again.
//!
//! The DHT is shared by many networks: an OP Stack node's record has `opstack` (its chain id and a version, two
//! unsigned varints), an Ethereum node's `eth` (its fork id), so the nodes of one network are the records that name
//! it. Only a node that proved its key in a handshake, at the address its signed record names, is named to others.
//!
//! The six bytes that begin every packet's header say of which DHT it is: `discv5` is everybody's, and Base's execution
//! nodes have one of their own (`basev0`, since Azul): a packet of another is as if it were none.

use aes::cipher::{KeyIvInit, StreamCipher};
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes128Gcm, Nonce};
use crate::random;
use shard_base::keccak::keccak256;
use hmac::{Hmac, Mac};
use secp256k1::{ecdh, Message, PublicKey, Secp256k1, SecretKey};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::{mpsc, Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type Ctr = ctr::Ctr128BE<aes::Aes128>;

/// The DHT that everybody shares.
pub const EVERYBODYS: [u8; 6] = *b"discv5";
const FLAG_MSG: u8 = 0;
const FLAG_WHOAREYOU: u8 = 1;
const FLAG_HANDSHAKE: u8 = 2;
const PING: u8 = 1;
const PONG: u8 = 2;
const FINDNODE: u8 = 3;
const NODES: u8 = 4;
const TALKREQ: u8 = 5;
const TALKRESP: u8 = 6;
/// Records a FINDNODE is answered with, at the most (the spec's bucket size).
const MAX_ANSWER: usize = 16;
/// Nodes known, sessions, challenges and packets awaiting an answer: no more than this many of each.
const MAX_HELD: usize = 4096;
/// Packets read in a second at the most, of one address and of all; what comes beyond is dropped unread. (Whoever asks for
/// records needs a few; a session costs a stranger one handshake, and in it he could ask for as long as his line lasts.)
const OF_ONE: u32 = 50;
const OF_ALL: u32 = 2000;
/// The same of an address that something was asked of just now, beside the others: or whoever sends enough, under whatever address,
/// would see to it that no answer is ever read.
const OF_ASKED: u32 = 2000;
/// So many packets in a second are fetched as fast as they come. Beyond that it is a flood: after each hundred the socket is left alone for a
/// moment, and what nobody fetches the system drops, for less than it costs here. (Twenty thousand a second cost a tenth of a processor,
/// and a line brings ten times as many. Answers to this node are lost with the rest then; but no blocks come this way.)
const FLOOD: u32 = 10_000;
const LULL: Duration = Duration::from_millis(10);
/// Challenges sent to one address in a second; bytes of other nodes' records told in a second, to one address and to all (a question
/// of a hundred bytes may be answered with five thousand).
const CHALLENGES: u32 = 10;
const TOLD: (usize, usize) = (8 << 10, 64 << 10);
/// Handshakes that are wrong, in a second, of one address and of all: after so many no more are read in it. (To check one is to check
/// two signatures, and to send one is nothing: two thousand a second would keep a quarter of a processor busy. By address first, or
/// four of them would see to it that nobody else gets a session.)
const WRONG: (u32, u32) = (10, 500);
/// Nodes known of one address, and sessions with one: keys cost nothing.
const KNOWN_OF_ONE: usize = 2;
const SESSIONS_OF_ONE: usize = 8;
/// Of one answer a crawl takes so many records, of the network's nodes and of others each; of one address so many in all; and so long
/// it goes on.
const OF_ANSWER: usize = 4;
const OF_ADDRESS: usize = 2;
const CRAWL: Duration = Duration::from_secs(30);

/// A node's id: keccak256 of its public key (uncompressed, without the prefix byte).
pub fn node_id(pk: &PublicKey) -> [u8; 32] {
    keccak256(&pk.serialize_uncompressed()[1..])
}

// ---- RLP, as small as these messages need ----

fn rlp_bytes(o: &mut Vec<u8>, b: &[u8]) {
    if b.len() == 1 && b[0] < 0x80 {
        o.push(b[0]);
    } else if b.len() < 56 {
        o.push(0x80 + b.len() as u8);
        o.extend_from_slice(b);
    } else {
        let l = (b.len() as u64).to_be_bytes();
        let l = &l[l.iter().position(|x| *x != 0).unwrap_or(7)..];
        o.push(0xb7 + l.len() as u8);
        o.extend_from_slice(l);
        o.extend_from_slice(b);
    }
}

fn rlp_uint(o: &mut Vec<u8>, v: u64) {
    let b = v.to_be_bytes();
    rlp_bytes(o, &b[b.iter().position(|x| *x != 0).unwrap_or(8)..]);
}

fn rlp_list(o: &mut Vec<u8>, body: &[u8]) {
    if body.len() < 56 {
        o.push(0xc0 + body.len() as u8);
    } else {
        let l = (body.len() as u64).to_be_bytes();
        let l = &l[l.iter().position(|x| *x != 0).unwrap_or(7)..];
        o.push(0xf7 + l.len() as u8);
        o.extend_from_slice(l);
    }
    o.extend_from_slice(body);
}

/// One RLP item at the head of `b`: (is a list, its body, what follows).
fn rlp_item(b: &[u8]) -> Option<(bool, &[u8], &[u8])> {
    let p = *b.first()?;
    let (list, off, len) = match p {
        0..=0x7f => return Some((false, &b[..1], &b[1..])),
        0x80..=0xb7 => (false, 1, (p - 0x80) as usize),
        0xb8..=0xbf => {
            let n = (p - 0xb7) as usize;
            (false, 1 + n, b.get(1..1 + n)?.iter().fold(0usize, |a, x| a << 8 | *x as usize))
        }
        0xc0..=0xf7 => (true, 1, (p - 0xc0) as usize),
        _ => {
            let n = (p - 0xf7) as usize;
            (true, 1 + n, b.get(1..1 + n)?.iter().fold(0usize, |a, x| a << 8 | *x as usize))
        }
    };
    let end = off.checked_add(len)?;
    Some((list, b.get(off..end)?, &b[end..]))
}

fn rlp_items(mut b: &[u8]) -> Option<Vec<(bool, &[u8])>> {
    let mut out = Vec::new();
    while !b.is_empty() {
        let (l, body, rest) = rlp_item(b)?;
        out.push((l, body));
        b = rest;
    }
    Some(out)
}

fn be_u64(b: &[u8]) -> Option<u64> {
    (b.len() <= 8).then(|| b.iter().fold(0u64, |a, x| a << 8 | *x as u64))
}

// ---- node records ----

/// A node record as the DHT gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub key: PublicKey,
    pub ip: Option<Ipv4Addr>,
    pub tcp: Option<u16>,
    pub udp: Option<u16>,
    /// `opstack`: (chain id, version).
    pub opstack: Option<(u64, u64)>,
    /// `eth`: the fork id (EIP-2124): its hash and the next fork's block or time.
    pub eth: Option<([u8; 4], u64)>,
    /// `opel`: the same of an OP Stack chain's execution node (op-reth, Base's nodes).
    pub opel: Option<([u8; 4], u64)>,
    /// `eth2`: a consensus node's `ENRForkID` (fork digest, next fork version, next fork epoch).
    pub eth2: Option<[u8; 16]>,
    /// `cgc`: a consensus node's custody group count.
    pub cgc: Option<u64>,
    pub seq: u64,
}

/// What our own record says besides our key.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entries {
    pub ip: Option<Ipv4Addr>,
    pub tcp: Option<u16>,
    pub udp: Option<u16>,
    pub opstack: Option<(u64, u64)>,
    pub eth: Option<([u8; 4], u64)>,
    /// A consensus node's: `eth2` (ENRForkID), `attnets`, `syncnets`, `cgc`, `nfd`.
    pub eth2: Option<[u8; 16]>,
    pub attnets: Option<[u8; 8]>,
    pub syncnets: Option<u8>,
    pub cgc: Option<u64>,
    pub nfd: Option<[u8; 4]>,
}

fn uvarint(b: &[u8]) -> Option<(u64, usize)> {
    let mut v = 0u64;
    for (i, &c) in b.iter().enumerate().take(10) {
        v |= ((c & 0x7f) as u64) << (7 * i);
        if c & 0x80 == 0 {
            return Some((v, i + 1));
        }
    }
    None
}

/// A record in its RLP form (`[signature, seq, k, v, ...]`). Its signature is not checked (see `verify_record`).
pub fn read_record(rlp: &[u8]) -> Option<Record> {
    let (list, body, _) = rlp_item(rlp)?;
    if !list {
        return None;
    }
    let items = rlp_items(body)?;
    let seq = be_u64(items.get(1)?.1)?;
    let (mut key, mut ip, mut tcp, mut udp, mut opstack, mut eth, mut opel, mut eth2, mut cgc) = (None, None, None, None, None, None, None, None, None);
    for kv in items.get(2..)?.chunks(2) {
        let [(_, k), (vlist, v)] = kv else { return None };
        match *k {
            b"secp256k1" => key = PublicKey::from_slice(v).ok(),
            b"ip" => ip = <[u8; 4]>::try_from(*v).ok().map(Ipv4Addr::from),
            b"tcp" => tcp = be_u64(v).and_then(|p| u16::try_from(p).ok()),
            b"udp" => udp = be_u64(v).and_then(|p| u16::try_from(p).ok()),
            b"opstack" if !vlist => {
                let (c, n) = uvarint(v)?;
                let (ver, _) = uvarint(&v[n..]).unwrap_or((0, 0));
                opstack = Some((c, ver));
            }
            b"eth2" if !vlist => eth2 = <[u8; 16]>::try_from(*v).ok(),
            b"cgc" if !vlist => cgc = be_u64(v),
            b"eth" if *vlist => eth = fork_id(v),
            b"opel" if *vlist => opel = fork_id(v),
            _ => {}
        }
    }
    Some(Record { key: key?, ip, tcp, udp, opstack, eth, opel, eth2, cgc, seq })
}

/// A fork id as a record has it: `[[fork hash, next], ...]`.
fn fork_id(v: &[u8]) -> Option<([u8; 4], u64)> {
    let (true, id, _) = rlp_item(v)? else { return None };
    let items = rlp_items(id)?;
    let [(false, hash), (false, next), ..] = items[..] else { return None };
    <[u8; 4]>::try_from(hash).ok().zip(be_u64(next))
}

/// A record read and its signature checked (identity scheme v4: over the keccak of the record without it), at the
/// spec's 300 bytes at the most.
pub fn verify_record(raw: &[u8]) -> Option<Record> {
    if raw.len() > 300 {
        return None;
    }
    let r = read_record(raw)?;
    let (true, body, rest) = rlp_item(raw)? else { return None };
    if !rest.is_empty() {
        return None;
    }
    let (false, sig, content) = rlp_item(body)? else { return None };
    let mut to_sign = Vec::new();
    rlp_list(&mut to_sign, content);
    let mut sig = secp256k1::ecdsa::Signature::from_compact(sig).ok()?;
    sig.normalize_s();
    Secp256k1::verification_only().verify_ecdsa(&Message::from_digest(keccak256(&to_sign)), &sig, &r.key).ok()?;
    Some(r)
}

/// Our own record: identity scheme v4, our key, and what `e` says (its keys in their order, as a record must be).
pub fn own_record(sk: &SecretKey, seq: u64, e: &Entries) -> Vec<u8> {
    let secp = Secp256k1::new();
    let pk = PublicKey::from_secret_key(&secp, sk).serialize();
    let mut content = Vec::new();
    rlp_uint(&mut content, seq);
    // (keys in their byte order: attnets cgc eth eth2 id ip nfd opstack secp256k1 syncnets tcp udp)
    if let Some(a) = e.attnets {
        rlp_bytes(&mut content, b"attnets");
        rlp_bytes(&mut content, &a);
    }
    if let Some(c) = e.cgc {
        rlp_bytes(&mut content, b"cgc");
        rlp_uint(&mut content, c);
    }
    if let Some((hash, next)) = e.eth {
        rlp_bytes(&mut content, b"eth");
        let mut id = Vec::new();
        rlp_bytes(&mut id, &hash);
        rlp_uint(&mut id, next);
        let mut fork = Vec::new();
        rlp_list(&mut fork, &id);
        rlp_list(&mut content, &fork);
    }
    if let Some(f) = e.eth2 {
        rlp_bytes(&mut content, b"eth2");
        rlp_bytes(&mut content, &f);
    }
    rlp_bytes(&mut content, b"id");
    rlp_bytes(&mut content, b"v4");
    if let Some(ip) = e.ip {
        rlp_bytes(&mut content, b"ip");
        rlp_bytes(&mut content, &ip.octets());
    }
    if let Some(d) = e.nfd {
        rlp_bytes(&mut content, b"nfd");
        rlp_bytes(&mut content, &d);
    }
    if let Some((chain, version)) = e.opstack {
        rlp_bytes(&mut content, b"opstack");
        let mut v = Vec::new();
        for mut x in [chain, version] {
            while x >= 0x80 {
                v.push(x as u8 | 0x80);
                x >>= 7;
            }
            v.push(x as u8);
        }
        rlp_bytes(&mut content, &v);
    }
    rlp_bytes(&mut content, b"secp256k1");
    rlp_bytes(&mut content, &pk);
    if let Some(s) = e.syncnets {
        rlp_bytes(&mut content, b"syncnets");
        rlp_bytes(&mut content, &[s]);
    }
    for (k, port) in [(&b"tcp"[..], e.tcp), (&b"udp"[..], e.udp)] {
        if let Some(p) = port {
            rlp_bytes(&mut content, k);
            rlp_uint(&mut content, p as u64);
        }
    }
    let mut to_sign = Vec::new();
    rlp_list(&mut to_sign, &content);
    let sig = secp.sign_ecdsa(&Message::from_digest(keccak256(&to_sign)), sk).serialize_compact();
    let mut body = Vec::new();
    rlp_bytes(&mut body, &sig);
    body.extend_from_slice(&content);
    let mut o = Vec::new();
    rlp_list(&mut o, &body);
    o
}

// ---- packets ----

fn mask(dest: &[u8; 32], iv: &[u8; 16], header: &mut [u8]) {
    let mut c = Ctr::new(dest[..16].into(), iv.into());
    c.apply_keystream(header);
}

fn static_header(network: &[u8; 6], flag: u8, nonce: &[u8; 12], authdata_len: u16) -> Vec<u8> {
    let mut h = network.to_vec();
    h.extend_from_slice(&[0, 1, flag]);
    h.extend_from_slice(nonce);
    h.extend_from_slice(&authdata_len.to_be_bytes());
    h
}

/// A packet: masking IV, the masked header, the message (already encrypted, or empty).
fn packet(dest: &[u8; 32], iv: &[u8; 16], header: &[u8], message: &[u8]) -> Vec<u8> {
    let mut masked = header.to_vec();
    mask(dest, iv, &mut masked);
    let mut p = iv.to_vec();
    p.extend(masked);
    p.extend_from_slice(message);
    p
}

/// A packet taken apart, its header unmasked with our id: (iv, flag, nonce, the header as it was, authdata, message).
struct Parsed<'a> {
    iv: [u8; 16],
    flag: u8,
    nonce: [u8; 12],
    header: Vec<u8>,
    authdata: Vec<u8>,
    message: &'a [u8],
}

fn parse<'a>(network: &[u8; 6], our_id: &[u8; 32], p: &'a [u8]) -> Option<Parsed<'a>> {
    if p.len() < 16 + 23 || p.len() > 1280 {
        return None;
    }
    let iv: [u8; 16] = p[..16].try_into().ok()?;
    let mut st = p[16..39].to_vec();
    let mut c = Ctr::new(our_id[..16].into(), (&iv).into());
    c.apply_keystream(&mut st);
    if st[..6] != network[..] || st[6..8] != [0, 1] {
        return None;
    }
    let auth_len = u16::from_be_bytes([st[21], st[22]]) as usize;
    let mut auth = p.get(39..39 + auth_len)?.to_vec();
    c.apply_keystream(&mut auth);
    let mut header = st.clone();
    header.extend_from_slice(&auth);
    Some(Parsed { iv, flag: st[8], nonce: st[9..21].try_into().ok()?, header, authdata: auth, message: &p[39 + auth_len..] })
}

fn hkdf_keys(challenge: &[u8], secret: &[u8], id_a: &[u8; 32], id_b: &[u8; 32]) -> ([u8; 16], [u8; 16]) {
    let prk = {
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(challenge).expect("any key");
        m.update(secret);
        m.finalize().into_bytes()
    };
    let mut info = b"discovery v5 key agreement".to_vec();
    info.extend_from_slice(id_a);
    info.extend_from_slice(id_b);
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(&prk).expect("any key");
    m.update(&info);
    m.update(&[1]);
    let okm = m.finalize().into_bytes();
    (okm[..16].try_into().unwrap(), okm[16..32].try_into().unwrap())
}

/// The ECDH secret as discv5 uses it: the shared point, compressed.
fn ecdh_compressed(pk: &PublicKey, sk: &SecretKey) -> [u8; 33] {
    let xy = ecdh::shared_secret_point(pk, sk);
    let mut out = [0u8; 33];
    out[0] = if xy[63] & 1 == 1 { 3 } else { 2 };
    out[1..].copy_from_slice(&xy[..32]);
    out
}

fn gcm_seal(key: &[u8; 16], nonce: &[u8; 12], pt: &[u8], ad: &[u8]) -> Vec<u8> {
    Aes128Gcm::new(key.into()).encrypt(Nonce::from_slice(nonce), Payload { msg: pt, aad: ad }).expect("AES-GCM seals any message")
}

fn gcm_open(key: &[u8; 16], nonce: &[u8; 12], ct: &[u8], ad: &[u8]) -> Option<Vec<u8>> {
    Aes128Gcm::new(key.into()).decrypt(Nonce::from_slice(nonce), Payload { msg: ct, aad: ad }).ok()
}

/// A FINDNODE message: [request-id, [distances]].
fn findnode(req: &[u8; 8], distances: &[u16]) -> Vec<u8> {
    let mut d = Vec::new();
    for x in distances {
        rlp_uint(&mut d, *x as u64);
    }
    let mut body = Vec::new();
    rlp_bytes(&mut body, req);
    rlp_list(&mut body, &d);
    let mut m = vec![FINDNODE];
    rlp_list(&mut m, &body);
    m
}

/// A NODES message's (request-id, how many messages in all, the records).
fn read_nodes(pt: &[u8]) -> Option<(Vec<u8>, u64, Vec<Record>)> {
    if pt.first() != Some(&NODES) {
        return None;
    }
    let (list, body, _) = rlp_item(&pt[1..])?;
    if !list {
        return None;
    }
    let items = rlp_items(body)?;
    let total = be_u64(items.get(1)?.1)?;
    let (rl, records, _) = {
        let enc = &body[..];
        // the third item, the list of records: walk to it
        let (_, _, rest) = rlp_item(enc)?;
        let (_, _, rest) = rlp_item(rest)?;
        rlp_item(rest)?
    };
    if !rl {
        return None;
    }
    let mut out = Vec::new();
    let mut r = records;
    while !r.is_empty() {
        let (_, _, rest) = rlp_item(r)?;
        let whole = &r[..r.len() - rest.len()];
        if let Some(rec) = verify_record(whole) {
            out.push(rec);
        }
        r = rest;
    }
    Some((items.first()?.1.to_vec(), total, out))
}

/// log2 of the XOR distance of two node ids (0: the same id).
fn log_distance(a: &[u8; 32], b: &[u8; 32]) -> u16 {
    for i in 0..32 {
        let x = a[i] ^ b[i];
        if x != 0 {
            return (256 - i * 8 - x.leading_zeros() as usize) as u16;
        }
    }
    0
}

/// An address the DHT may name that is worth a packet: a public IPv4 address (not this machine's networks, not a
/// cloud's metadata address, not a broadcast or a test network) and a port of 1024 or above.
pub fn public(a: &SocketAddrV4) -> bool {
    let ip = a.ip();
    let o = ip.octets();
    let shared = o[0] == 100 && (o[1] & 0xc0) == 64 || o[..3] == [192, 0, 0]; // 100.64/10, 192.0.0/24
    let bench = o[0] == 198 && (o[1] & 0xfe) == 18; // 198.18/15
    a.port() >= 1024 && !(ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_multicast() || ip.is_unspecified() || ip.is_broadcast() || ip.is_documentation() || o[0] == 0 || shared || bench || o[0] >= 240)
}

/// What the node has done since it began.
#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub packets: u64,
    /// Packets not masked for us, or not discv5 at all.
    pub not_ours: u64,
    /// Packets dropped unread, being too many in a second.
    pub dropped: u64,
    pub challenged: u64,
    /// Sessions opened by a node that asked us (it proved its key) and by us.
    pub handshakes_in: u64,
    pub handshakes_out: u64,
    pub pings: u64,
    pub findnodes: u64,
    pub talks: u64,
    /// Nodes known (that proved themselves where their record says) and sessions held.
    pub known: usize,
    pub sessions: usize,
}

struct Sess {
    addr: SocketAddrV4,
    /// Our key to it, its key to us.
    out: [u8; 16],
    inn: [u8; 16],
    at: Instant,
}

/// A packet we sent and an answer may challenge: what it carried, to be carried again in the handshake.
struct Sent {
    to: SocketAddrV4,
    dest: [u8; 32],
    pk: PublicKey,
    msg: Vec<u8>,
    at: Instant,
}

struct Known {
    rec: Record,
    raw: Vec<u8>,
    seen: Instant,
}

struct St {
    sk: SecretKey,
    entries: Entries,
    seq: u64,
    record: Vec<u8>,
    sessions: HashMap<[u8; 32], Sess>,
    /// WHOAREYOU sent: (to where, the challenge's data, when), by the node it challenges.
    challenges: HashMap<[u8; 32], (SocketAddrV4, Vec<u8>, Instant)>,
    sent: HashMap<[u8; 12], Sent>,
    /// Our requests awaiting answers, by request id: whom each was put to.
    pending: HashMap<[u8; 8], (SocketAddrV4, mpsc::SyncSender<Vec<u8>>)>,
    known: HashMap<[u8; 32], Known>,
    stats: Stats,
    /// Bytes of others' records told in the current second.
    budget: (Instant, usize),
    /// The current second, how many packets were read in it, and what there was of each address.
    second: (Instant, u32),
    came: HashMap<Ipv4Addr, OfOne>,
}

/// What one address had in the current second: packets read, and those beside them because it was asked; challenges; bytes of
/// others' records; handshakes that were wrong (and under no address those of all).
#[derive(Default)]
struct OfOne {
    read: u32,
    answers: u32,
    challenges: u32,
    told: usize,
    wrong: u32,
}

impl St {
    /// Whether another packet of this address is read in this second.
    fn reads(&mut self, from: &SocketAddrV4, now: Instant) -> bool {
        if now.duration_since(self.second.0) >= Duration::from_secs(1) {
            (self.second, self.budget) = ((now, 0), (now, 0));
            self.came.clear();
        }
        if self.pending.values().any(|p| p.0 == *from) {
            let n = &mut self.came.entry(*from.ip()).or_default().answers;
            *n += 1;
            return *n <= OF_ASKED;
        }
        if self.second.1 >= OF_ALL {
            return false;
        }
        let n = &mut self.came.entry(*from.ip()).or_default().read;
        let room = *n < OF_ONE;
        (*n, self.second.1) = (*n + room as u32, self.second.1 + room as u32);
        room
    }

    /// Whether another handshake of this address is checked in this second. It counts among the wrong ones until it is [`St::right`].
    fn checks(&mut self, from: &Ipv4Addr) -> bool {
        let of = |st: &St, ip: &Ipv4Addr| st.came.get(ip).map_or(0, |x| x.wrong);
        let may = of(self, from) < WRONG.0 && of(self, &Ipv4Addr::UNSPECIFIED) < WRONG.1;
        for ip in [*from, Ipv4Addr::UNSPECIFIED] {
            self.came.entry(ip).or_default().wrong += may as u32;
        }
        may
    }

    fn right(&mut self, from: &Ipv4Addr) {
        for ip in [*from, Ipv4Addr::UNSPECIFIED] {
            self.came.entry(ip).and_modify(|x| x.wrong = x.wrong.saturating_sub(1));
        }
    }

    /// Whether so many bytes of others' records may be told to this address in this second. (Then they are counted.)
    fn tells(&mut self, to: &Ipv4Addr, bytes: usize) -> bool {
        let one = &mut self.came.entry(*to).or_default().told;
        let may = *one + bytes <= TOLD.0 && self.budget.1 + bytes <= TOLD.1;
        (*one, self.budget.1) = (*one + if may { bytes } else { 0 }, self.budget.1 + if may { bytes } else { 0 });
        may
    }
}

/// The oldest of those that are of one address (`of` says which are), once there are `most` of them.
fn drop_oldest_of<K: Copy + Eq + std::hash::Hash, V>(m: &mut HashMap<K, V>, most: usize, of: impl Fn(&K, &V) -> bool, at: impl Fn(&V) -> Instant) {
    while m.iter().filter(|(k, v)| of(k, v)).count() >= most {
        let Some(k) = m.iter().filter(|(k, v)| of(k, v)).min_by_key(|(_, v)| at(v)).map(|(k, _)| *k) else { return };
        m.remove(&k);
    }
}

/// The oldest of a map, by a time its values carry: what goes when the map is full.
fn drop_oldest<K: Copy + Eq + std::hash::Hash, V>(m: &mut HashMap<K, V>, at: impl Fn(&V) -> Instant) {
    if m.len() >= MAX_HELD {
        if let Some(k) = m.iter().min_by_key(|(_, v)| at(v)).map(|(k, _)| *k) {
            m.remove(&k);
        }
    }
}

/// A node of the DHT: our key, one socket, the sessions it has, the nodes it knows; a thread of its own answers.
pub struct Node {
    sock: UdpSocket,
    /// Of which DHT it is.
    network: [u8; 6],
    id: [u8; 32],
    st: Mutex<St>,
}

impl Node {
    /// A node on `bind` (port 0: any), its record saying `entries`; it answers from a thread of its own for as long as
    /// the node is held.
    pub fn start(sk: SecretKey, bind: SocketAddrV4, entries: Entries) -> std::io::Result<Arc<Node>> {
        Self::start_in(EVERYBODYS, sk, bind, entries)
    }

    /// The same in a DHT of its own, whose packets begin with these six bytes.
    pub fn start_in(network: [u8; 6], sk: SecretKey, bind: SocketAddrV4, entries: Entries) -> std::io::Result<Arc<Node>> {
        let sock = UdpSocket::bind(bind)?;
        sock.set_read_timeout(Some(Duration::from_millis(500)))?;
        let id = node_id(&PublicKey::from_secret_key(&Secp256k1::new(), &sk));
        // a record's number must only grow: the clock's seconds, so that the record after a restart is the newer one
        let seq = SystemTime::now().duration_since(UNIX_EPOCH).map_or(1, |d| d.as_secs());
        let record = own_record(&sk, seq, &entries);
        let st = St { sk, entries, seq, record, sessions: HashMap::new(), challenges: HashMap::new(), sent: HashMap::new(), pending: HashMap::new(), known: HashMap::new(), stats: Stats::default(), budget: (Instant::now(), 0), second: (Instant::now(), 0), came: HashMap::new() };
        let node = Arc::new(Node { sock, network, id, st: Mutex::new(st) });
        let w = Arc::downgrade(&node);
        std::thread::Builder::new().name("discv5".into()).spawn(move || serve(w))?;
        Ok(node)
    }

    pub fn id(&self) -> [u8; 32] {
        self.id
    }

    pub fn port(&self) -> u16 {
        self.sock.local_addr().map_or(0, |a| a.port())
    }

    pub fn record(&self) -> Vec<u8> {
        self.st.lock().unwrap().record.clone()
    }

    pub fn entries(&self) -> Entries {
        self.st.lock().unwrap().entries.clone()
    }

    /// Says something else in our record (a newer record, by its number).
    pub fn set_entries(&self, e: Entries) {
        let mut st = self.st.lock().unwrap();
        if st.entries != e {
            st.seq += 1;
            st.record = own_record(&st.sk, st.seq, &e);
            st.entries = e;
        }
    }

    pub fn stats(&self) -> Stats {
        let st = self.st.lock().unwrap();
        Stats { known: st.known.len(), sessions: st.sessions.len(), ..st.stats.clone() }
    }

    /// Asks the node at `to` (its key: `pk`) for the records at `distances` from it; waits `wait` at the most.
    pub fn find(&self, to: SocketAddrV4, pk: &PublicKey, distances: &[u16], wait: Duration) -> Vec<Record> {
        let req = random::<8>();
        let rx = self.request(to, *pk, findnode(&req, distances), req);
        let until = Instant::now() + wait;
        let (mut out, mut total, mut got) = (Vec::new(), 1u64, 0u64);
        while got < total && out.len() < MAX_ANSWER {
            let left = until.saturating_duration_since(Instant::now());
            let Ok(pt) = rx.recv_timeout(left) else { break };
            // (one that does not read is the last: whoever sends such could send them for as long as he is waited for)
            let Some((_, t, recs)) = read_nodes(&pt) else { break };
            total = t.clamp(1, 16);
            got += 1;
            out.extend(recs);
        }
        self.st.lock().unwrap().pending.remove(&req);
        // (one node's word for any number of them would end a crawl)
        out.truncate(MAX_ANSWER);
        out
    }

    /// Pings the node at `to`: the number of its record and the address it saw us at.
    pub fn ping(&self, to: SocketAddrV4, pk: &PublicKey, wait: Duration) -> Option<(u64, SocketAddrV4)> {
        let req = random::<8>();
        let seq = self.st.lock().unwrap().seq;
        let mut b = Vec::new();
        rlp_bytes(&mut b, &req);
        rlp_uint(&mut b, seq);
        let mut m = vec![PING];
        rlp_list(&mut m, &b);
        let rx = self.request(to, *pk, m, req);
        let pt = rx.recv_timeout(wait).ok();
        self.st.lock().unwrap().pending.remove(&req);
        let pt = pt?;
        let (&PONG, rest) = pt.split_first()? else { return None };
        let (true, body, _) = rlp_item(rest)? else { return None };
        let items = rlp_items(body)?;
        let ip = <[u8; 4]>::try_from(items.get(2)?.1).ok()?;
        let port = u16::try_from(be_u64(items.get(3)?.1)?).ok()?;
        Some((be_u64(items.get(1)?.1)?, SocketAddrV4::new(Ipv4Addr::from(ip), port)))
    }

    /// Sends a request: in its session, or -- with none -- as a packet it cannot open, so that it challenges us and the
    /// handshake carries the request. Its answers come on the receiver.
    fn request(&self, to: SocketAddrV4, pk: PublicKey, msg: Vec<u8>, req: [u8; 8]) -> mpsc::Receiver<Vec<u8>> {
        let dest = node_id(&pk);
        // (as many answers as a question can have: what comes beyond is dropped)
        let (tx, rx) = mpsc::sync_channel(MAX_ANSWER);
        let mut st = self.st.lock().unwrap();
        st.pending.insert(req, (to, tx));
        let (iv, nonce) = (random::<16>(), random::<12>());
        let mut header = static_header(&self.network, FLAG_MSG, &nonce, 32);
        header.extend_from_slice(&self.id);
        let mut ad = iv.to_vec();
        ad.extend_from_slice(&header);
        let ct = match st.sessions.get(&dest).filter(|s| s.addr == to) {
            Some(s) => gcm_seal(&s.out, &nonce, &msg, &ad),
            None => random::<20>().to_vec(),
        };
        if self.sock.send_to(&packet(&dest, &iv, &header, &ct), to).is_ok() {
            drop_oldest(&mut st.sent, |s| s.at);
            st.sent.insert(nonce, Sent { to, dest, pk, msg, at: Instant::now() });
        }
        rx
    }

    fn on_packet(&self, pkt: &[u8], from: SocketAddrV4) {
        let mut st = self.st.lock().unwrap();
        st.stats.packets += 1;
        if !st.reads(&from, Instant::now()) {
            st.stats.dropped += 1;
            return;
        }
        let Some(p) = parse(&self.network, &self.id, pkt) else {
            st.stats.not_ours += 1;
            return;
        };
        match p.flag {
            FLAG_WHOAREYOU => self.on_whoareyou(&mut st, &p, from),
            FLAG_MSG => self.on_message(&mut st, &p, from),
            FLAG_HANDSHAKE => self.on_handshake(&mut st, &p, from),
            _ => {}
        }
    }

    /// A challenge to a packet of ours: answered with a handshake that carries what that packet carried.
    fn on_whoareyou(&self, st: &mut St, p: &Parsed, from: SocketAddrV4) {
        if p.authdata.len() != 24 {
            return;
        }
        let Some(s) = st.sent.remove(&p.nonce) else { return };
        if s.to != from {
            return;
        }
        let mut challenge = p.iv.to_vec();
        challenge.extend_from_slice(&p.header);
        let enr_seq = u64::from_be_bytes(p.authdata[16..24].try_into().unwrap());
        let secp = Secp256k1::new();
        let eph = SecretKey::from_slice(&random::<32>()).expect("a 32-byte key");
        let eph_pub = PublicKey::from_secret_key(&secp, &eph).serialize();
        let (ik, rk) = hkdf_keys(&challenge, &ecdh_compressed(&s.pk, &eph), &self.id, &s.dest);
        let mut input = b"discovery v5 identity proof".to_vec();
        input.extend_from_slice(&challenge);
        input.extend_from_slice(&eph_pub);
        input.extend_from_slice(&s.dest);
        let digest: [u8; 32] = Sha256::digest(&input).into();
        let sig = secp.sign_ecdsa(&Message::from_digest(digest), &st.sk).serialize_compact();
        let mut auth = self.id.to_vec();
        auth.extend_from_slice(&[64, 33]);
        auth.extend_from_slice(&sig);
        auth.extend_from_slice(&eph_pub);
        if enr_seq < st.seq {
            auth.extend_from_slice(&st.record);
        }
        let (iv, nonce) = (random::<16>(), random::<12>());
        let mut header = static_header(&self.network, FLAG_HANDSHAKE, &nonce, auth.len() as u16);
        header.extend_from_slice(&auth);
        let mut ad = iv.to_vec();
        ad.extend_from_slice(&header);
        let ct = gcm_seal(&ik, &nonce, &s.msg, &ad);
        if self.sock.send_to(&packet(&s.dest, &iv, &header, &ct), s.to).is_ok() {
            drop_oldest(&mut st.sessions, |x| x.at);
            st.sessions.insert(s.dest, Sess { addr: s.to, out: ik, inn: rk, at: Instant::now() });
            st.stats.handshakes_out += 1;
        }
    }

    fn on_message(&self, st: &mut St, p: &Parsed, from: SocketAddrV4) {
        let Ok(src) = <[u8; 32]>::try_from(&p.authdata[..]) else { return };
        let mut ad = p.iv.to_vec();
        ad.extend_from_slice(&p.header);
        let opened = st.sessions.get(&src).filter(|s| s.addr == from).and_then(|s| gcm_open(&s.inn, &p.nonce, p.message, &ad));
        match opened {
            Some(pt) => {
                if let Some(s) = st.sessions.get_mut(&src) {
                    s.at = Instant::now();
                }
                self.answer(st, src, from, &pt);
            }
            // no session, or one it no longer has: a challenge
            None => self.challenge(st, src, from, &p.nonce),
        }
    }

    fn challenge(&self, st: &mut St, src: [u8; 32], from: SocketAddrV4, nonce: &[u8; 12]) {
        // (by address, and not in all: or one who sends many would have all the challenges, and nobody else a session)
        let n = &mut st.came.entry(*from.ip()).or_default().challenges;
        *n += 1;
        if *n > CHALLENGES {
            return;
        }
        // the number of its record we hold (0: none), so that it sends its record when ours is older
        let seq = st.known.get(&src).map_or(0, |k| k.rec.seq);
        let mut auth = random::<16>().to_vec();
        auth.extend_from_slice(&seq.to_be_bytes());
        let mut header = static_header(&self.network, FLAG_WHOAREYOU, nonce, 24);
        header.extend_from_slice(&auth);
        let iv = random::<16>();
        let mut data = iv.to_vec();
        data.extend_from_slice(&header);
        if self.sock.send_to(&packet(&src, &iv, &header, &[]), from).is_ok() {
            drop_oldest(&mut st.challenges, |c| c.2);
            st.challenges.insert(src, (from, data, Instant::now()));
            st.stats.challenged += 1;
        }
    }

    /// A handshake to our challenge: its key proved (the record it sends, or one we know), the session's keys, the
    /// message it carries answered.
    fn on_handshake(&self, st: &mut St, p: &Parsed, from: SocketAddrV4) {
        let a = &p.authdata;
        if a.len() < 34 {
            return;
        }
        let src: [u8; 32] = a[..32].try_into().unwrap();
        let (ss, es) = (a[32] as usize, a[33] as usize);
        if ss != 64 || es != 33 || a.len() < 34 + ss + es {
            return;
        }
        let (sig, eph, rec_raw) = (&a[34..34 + ss], &a[34 + ss..34 + ss + es], &a[34 + ss + es..]);
        let Some((caddr, cdata, _)) = st.challenges.get(&src).cloned() else { return };
        if caddr != from || !st.checks(from.ip()) {
            return;
        }
        let rec = if rec_raw.is_empty() { None } else { verify_record(rec_raw) };
        let Some(pk) = rec.as_ref().map(|r| r.key).or_else(|| st.known.get(&src).map(|k| k.rec.key)) else { return };
        if node_id(&pk) != src {
            return;
        }
        let mut input = b"discovery v5 identity proof".to_vec();
        input.extend_from_slice(&cdata);
        input.extend_from_slice(eph);
        input.extend_from_slice(&self.id);
        let digest: [u8; 32] = Sha256::digest(&input).into();
        let Ok(mut sig) = secp256k1::ecdsa::Signature::from_compact(sig) else { return };
        sig.normalize_s();
        if Secp256k1::verification_only().verify_ecdsa(&Message::from_digest(digest), &sig, &pk).is_err() {
            return;
        }
        let Ok(eph_pk) = PublicKey::from_slice(eph) else { return };
        let (ik, rk) = hkdf_keys(&cdata, &ecdh_compressed(&eph_pk, &st.sk), &src, &self.id);
        let mut ad = p.iv.to_vec();
        ad.extend_from_slice(&p.header);
        let Some(pt) = gcm_open(&ik, &p.nonce, p.message, &ad) else { return };
        st.right(from.ip());
        st.challenges.remove(&src);
        drop_oldest_of(&mut st.sessions, SESSIONS_OF_ONE, |id, x| *id != src && x.addr.ip() == from.ip(), |x| x.at);
        drop_oldest(&mut st.sessions, |x| x.at);
        st.sessions.insert(src, Sess { addr: from, out: rk, inn: ik, at: Instant::now() });
        st.stats.handshakes_in += 1;
        // a record that says where it is, and is there: kept, to be named to others
        if let Some(r) = rec {
            if r.ip == Some(*from.ip()) && r.udp == Some(from.port()) {
                drop_oldest_of(&mut st.known, KNOWN_OF_ONE, |id, k| *id != src && k.rec.ip == r.ip, |k| k.seen);
                drop_oldest(&mut st.known, |k| k.seen);
                st.known.insert(src, Known { rec: r, raw: rec_raw.to_vec(), seen: Instant::now() });
            }
        }
        self.answer(st, src, from, &pt);
    }

    /// A message in a session: a request answered, an answer handed to whoever waits for it.
    fn answer(&self, st: &mut St, src: [u8; 32], from: SocketAddrV4, pt: &[u8]) {
        let Some((&kind, body)) = pt.split_first() else { return };
        let Some((true, list, _)) = rlp_item(body) else { return };
        let Some(items) = rlp_items(list) else { return };
        let Some(&(false, rid)) = items.first() else { return };
        if rid.len() > 8 {
            return;
        }
        if let Some(k) = st.known.get_mut(&src) {
            k.seen = Instant::now();
        }
        match kind {
            PING => {
                st.stats.pings += 1;
                let mut b = Vec::new();
                rlp_bytes(&mut b, rid);
                rlp_uint(&mut b, st.seq);
                rlp_bytes(&mut b, &from.ip().octets());
                rlp_uint(&mut b, from.port() as u64);
                let mut m = vec![PONG];
                rlp_list(&mut m, &b);
                self.reply(st, src, from, &m);
            }
            FINDNODE => {
                st.stats.findnodes += 1;
                // (each distance once: who names one eight times is not told eight times)
                let ds: BTreeSet<u16> = match items.get(1) {
                    Some(&(true, d)) => rlp_items(d).unwrap_or_default().iter().filter_map(|&(l, v)| if l { None } else { be_u64(v) }).filter(|d| *d <= 256).take(8).map(|d| d as u16).collect(),
                    _ => BTreeSet::new(),
                };
                let mut recs: Vec<Vec<u8>> = Vec::new();
                for d in ds {
                    if d == 0 {
                        recs.push(st.record.clone());
                        continue;
                    }
                    for (id, k) in &st.known {
                        if recs.len() >= MAX_ANSWER {
                            break;
                        }
                        if *id != src && log_distance(&self.id, id) == d {
                            recs.push(k.raw.clone());
                        }
                    }
                }
                recs.truncate(MAX_ANSWER);
                if !st.tells(from.ip(), recs.iter().map(|r| r.len()).sum()) {
                    recs.retain(|r| *r == st.record);
                }
                // as many messages as it takes, each of them a packet's size
                let mut groups: Vec<Vec<u8>> = vec![Vec::new()];
                for r in &recs {
                    if groups.last().unwrap().len() + r.len() > 1000 {
                        groups.push(Vec::new());
                    }
                    groups.last_mut().unwrap().extend_from_slice(r);
                }
                let total = groups.len() as u64;
                for g in groups {
                    let mut b = Vec::new();
                    rlp_bytes(&mut b, rid);
                    rlp_uint(&mut b, total);
                    rlp_list(&mut b, &g);
                    let mut m = vec![NODES];
                    rlp_list(&mut m, &b);
                    self.reply(st, src, from, &m);
                }
            }
            TALKREQ => {
                st.stats.talks += 1;
                let mut b = Vec::new();
                rlp_bytes(&mut b, rid);
                rlp_bytes(&mut b, &[]);
                let mut m = vec![TALKRESP];
                rlp_list(&mut m, &b);
                self.reply(st, src, from, &m);
            }
            PONG | NODES | TALKRESP => {
                if let Some((_, tx)) = <[u8; 8]>::try_from(rid).ok().and_then(|r| st.pending.get(&r)).filter(|p| p.0 == from) {
                    let _ = tx.try_send(pt.to_vec());
                }
            }
            _ => {}
        }
    }

    fn reply(&self, st: &St, src: [u8; 32], to: SocketAddrV4, m: &[u8]) {
        let Some(s) = st.sessions.get(&src) else { return };
        let (iv, nonce) = (random::<16>(), random::<12>());
        let mut header = static_header(&self.network, FLAG_MSG, &nonce, 32);
        header.extend_from_slice(&self.id);
        let mut ad = iv.to_vec();
        ad.extend_from_slice(&header);
        let ct = gcm_seal(&s.out, &nonce, m, &ad);
        let _ = self.sock.send_to(&packet(&src, &iv, &header, &ct), to);
    }

    fn prune(&self) {
        let mut st = self.st.lock().unwrap();
        let now = Instant::now();
        let ago = |t: Instant, s: u64| now.duration_since(t) < Duration::from_secs(s);
        st.sent.retain(|_, s| ago(s.at, 30));
        st.challenges.retain(|_, c| ago(c.2, 30));
        st.sessions.retain(|_, s| ago(s.at, 6 * 3600));
        st.known.retain(|_, k| ago(k.seen, 3 * 3600));
    }
}

/// Whether the socket is to be left alone for a moment after this packet. `many`: the current second, and how many came in it.
fn floods(many: &mut (Instant, u32), now: Instant) -> bool {
    if now.duration_since(many.0) >= Duration::from_secs(1) {
        *many = (now, 0);
    }
    many.1 += 1;
    many.1 > FLOOD && many.1 % 100 == 0
}

fn serve(w: Weak<Node>) {
    let mut buf = [0u8; 1500];
    let mut pruned = Instant::now();
    let mut many = (Instant::now(), 0);
    loop {
        let Some(n) = w.upgrade() else { return };
        match n.sock.recv_from(&mut buf) {
            Ok((len, SocketAddr::V4(from))) => n.on_packet(&buf[..len], from),
            Ok(_) => {}
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
        if floods(&mut many, Instant::now()) {
            std::thread::sleep(LULL);
        }
        if pruned.elapsed() >= Duration::from_secs(10) {
            pruned = Instant::now();
            n.prune();
        }
    }
}

/// The records of one network the DHT knows (`keep` says which), found from `boot`: each node asked once for the
/// records at the three largest distances, the nodes it names asked in turn (those of the network first), until
/// `want` of them with a TCP port that may be dialled (two of one address at the most: keys cost nothing), `queries` questions, or
/// half a minute. Every node asked learns our record in the handshake.
pub fn crawl(node: &Node, boot: &[(SocketAddrV4, PublicKey)], want: usize, queries: usize, keep: &dyn Fn(&Record) -> bool) -> Vec<Record> {
    let mut all = Vec::new();
    crawl_to(node, boot, want, queries, keep, &mut |r| all.push(r));
    all
}

/// The same, each record given to `found` as soon as it is.
pub fn crawl_to(node: &Node, boot: &[(SocketAddrV4, PublicKey)], want: usize, queries: usize, keep: &dyn Fn(&Record) -> bool, found: &mut dyn FnMut(Record)) {
    let (until, own) = (Instant::now() + CRAWL, node.entries().ip);
    let mut ask = |to: SocketAddrV4, pk: &PublicKey| {
        let left = until.saturating_duration_since(Instant::now());
        let mut all = if left.is_zero() { return None } else { node.find(to, pk, &[256, 255, 254], left.min(Duration::from_millis(1500))) };
        // (this node itself is named to it like any)
        all.retain(|r| node_id(&r.key) != node.id && (own.is_none() || r.ip != own));
        Some(all)
    };
    walk(boot, want, queries, keep, &mut ask, &mut |n| u64::from_le_bytes(random::<8>()) as usize % n, found);
}

/// Whom a crawl asks, and what it finds. What a node answers is its own word, and one that lies names nodes of its own that name more
/// of them. So of one answer few records are taken, and of one address; and who of all that were named is asked next is drawn by `lot`
/// (a number below the one it is given), those of the network before others: their neighbours are more likely to be of it too.
/// `ask` says nothing when the time is over.
fn walk(boot: &[(SocketAddrV4, PublicKey)], want: usize, queries: usize, keep: &dyn Fn(&Record) -> bool, ask: &mut dyn FnMut(SocketAddrV4, &PublicKey) -> Option<Vec<Record>>, lot: &mut dyn FnMut(usize) -> usize, found: &mut dyn FnMut(Record)) {
    let (mut first, mut todo) = (boot.iter().copied(), [Vec::new(), Vec::new()]);
    let mut named: HashSet<SocketAddrV4> = boot.iter().map(|b| b.0).collect();
    let (mut of_address, mut n) = (HashMap::<Ipv4Addr, usize>::new(), 0);
    for _ in 0..queries {
        let next = first.next().or_else(|| todo.iter_mut().find(|q| !q.is_empty()).map(|q| q.swap_remove(lot(q.len()))));
        let Some(all) = next.filter(|_| n < want).and_then(|(to, pk)| ask(to, &pk)) else { return };
        let mut taken = [0; 2];
        for r in all {
            let (Some(ip), Some(udp)) = (r.ip, r.udp) else { continue };
            let (at, kind) = (SocketAddrV4::new(ip, udp), !keep(&r) as usize);
            let of_it = of_address.entry(ip).or_default();
            if taken[kind] >= OF_ANSWER || *of_it >= OF_ADDRESS || !public(&at) || !named.insert(at) {
                continue;
            }
            (taken[kind], *of_it) = (taken[kind] + 1, *of_it + 1);
            todo[kind].push((at, r.key));
            if kind == 0 && r.tcp.is_some_and(|tcp| public(&SocketAddrV4::new(ip, tcp))) {
                n += 1;
                found(r);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_specs_own_vectors() {
        // discv5.1 wire test vectors: the node ids of the two keys, the ECDH secret, the session keys, the signature
        let a = SecretKey::from_slice(&hex("eef77acb6c6a6eebc5b363a475ac583ec7eccdb42b6481424c60f59aa326547f")).unwrap();
        let b = SecretKey::from_slice(&hex("66fb62bfbd66b9177a138c1e5cddbe4f7c30c343e94e68df8769459cb1cde628")).unwrap();
        let secp = Secp256k1::new();
        let (pa, pb) = (PublicKey::from_secret_key(&secp, &a), PublicKey::from_secret_key(&secp, &b));
        assert_eq!(hexs(&node_id(&pa)), "aaaa8419e9f49d0083561b48287df592939a8d19947d8c0ef88f2a4856a69fbb");
        assert_eq!(hexs(&node_id(&pb)), "bbbb9d047f0488c0b5a93c1c3f2d8bafc7c8ff337024a55434a0d0555de64db9");
        // ECDH: the spec's "ecdh" vector (public key 039961e4.., secret fb75..)
        let pub_k = PublicKey::from_slice(&hex("039961e4c2356d61bedb83052c115d311acb3a96f5777296dcf297351130266231")).unwrap();
        let sec_k = SecretKey::from_slice(&hex("fb757dc581730490a1d7a00deea65e9b1936924caaea8f44d476014856b68736")).unwrap();
        assert_eq!(hexs(&ecdh_compressed(&pub_k, &sec_k)), "033b11a2a1f214567e1537ce5e509ffd9b21373247f2a3ff6841f4976f53165e7e");
        // key derivation: the spec's "key derivation" vector
        let eph = SecretKey::from_slice(&hex("fb757dc581730490a1d7a00deea65e9b1936924caaea8f44d476014856b68736")).unwrap();
        let dest_pub = PublicKey::from_slice(&hex("0317931e6e0840220642f230037d285d122bc59063221ef3226b1f403ddc69ca91")).unwrap();
        let challenge = hex("000000000000000000000000000000006469736376350001010102030405060708090a0b0c00180102030405060708090a0b0c0d0e0f100000000000000000");
        let (ik, rk) = hkdf_keys(&challenge, &ecdh_compressed(&dest_pub, &eph), &hex32("aaaa8419e9f49d0083561b48287df592939a8d19947d8c0ef88f2a4856a69fbb"), &hex32("bbbb9d047f0488c0b5a93c1c3f2d8bafc7c8ff337024a55434a0d0555de64db9"));
        assert_eq!((hexs(&ik), hexs(&rk)), ("dccc82d81bd610f4f76d3ebe97a40571".into(), "ac74bb8773749920b0d3a8881c173ec5".into()));
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }
    fn hex32(s: &str) -> [u8; 32] {
        hex(s).try_into().unwrap()
    }
    fn hexs(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn a_record_is_made_and_read_back() {
        let sk = SecretKey::from_slice(&[7u8; 32]).unwrap();
        let r = verify_record(&own_record(&sk, 3, &Entries::default())).unwrap();
        assert_eq!((r.seq, r.ip, r.tcp, r.opstack, r.eth), (3, None, None, None, None));
        assert_eq!(r.key, PublicKey::from_secret_key(&Secp256k1::new(), &sk));
        // one that says everything it can, read back as written, its signature good; touched, it is not
        let e = Entries { ip: Some(Ipv4Addr::new(45, 77, 110, 149)), tcp: Some(9222), udp: Some(9222), opstack: Some((8453, 0)), eth: Some(([0xc3, 0x76, 0xcf, 0x8b], 0)), ..Default::default() };
        let raw = own_record(&sk, 9, &e);
        let r = verify_record(&raw).unwrap();
        assert_eq!((r.seq, r.ip, r.tcp, r.udp, r.opstack, r.eth), (9, e.ip, e.tcp, e.udp, e.opstack, e.eth));
        // a consensus node's record: every entry it may carry, keys in order, signature good
        let c = Entries { eth2: Some([7; 16]), attnets: Some([0; 8]), syncnets: Some(0), cgc: Some(4), nfd: Some([0; 4]), ..Default::default() };
        let r = verify_record(&own_record(&sk, 3, &c)).unwrap();
        assert_eq!((r.eth2, r.cgc), (Some([7; 16]), Some(4)));
        let mut bad = raw.clone();
        let n = bad.len();
        bad[n - 1] ^= 1;
        assert!(read_record(&bad).is_some() && verify_record(&bad).is_none(), "a record changed after it was signed");
        // a chain id over 127 takes two bytes of its varint, as op-node writes it
        let r = read_record(&own_record(&sk, 1, &Entries { opstack: Some((8453, 0)), ..Default::default() })).unwrap();
        assert_eq!(r.opstack, Some((8453, 0)));
        // a Base bootnode's record (base/node .env.mainnet): its address, ports and opstack entry
        let enr = "enr:-J24QNz9lbrKbN4iSmmjtnr7SjUMk4zB7f1krHZcTZx-JRKZd0kA2gjufUROD6T3sOWDVDnFJRvqBBo62zuF-hYCohOGAYiOoEyEgmlkgnY0gmlwhAPniryHb3BzdGFja4OFQgCJc2VjcDI1NmsxoQKNVFlCxh_B-716tTs-h1vMzZkSs1FTu_OYTNjgufplG4N0Y3CCJAaDdWRwgiQG";
        let mut raw = Vec::new();
        assert!(shard_base::b64::decode(&enr.as_bytes()[4..], &mut raw));
        let r = verify_record(&raw).unwrap();
        assert_eq!((r.ip, r.tcp, r.udp, r.opstack), (Some(Ipv4Addr::new(3, 231, 138, 188)), Some(9222), Some(9222), Some((8453, 0))));
        // an `eth` entry as geth writes it, [[fork hash, next]] (the values are the test's own)
        let mut e = Vec::new();
        rlp_bytes(&mut e, &[0x5e, 0x65, 0x2c, 0x8e]);
        rlp_uint(&mut e, 1_765_290_071);
        let mut fork = Vec::new();
        rlp_list(&mut fork, &e);
        let mut v = Vec::new();
        rlp_list(&mut v, &fork);
        let r = read_record(&own_record(&sk, 2, &Entries { eth: Some(([0x5e, 0x65, 0x2c, 0x8e], 1_765_290_071)), ..Default::default() })).unwrap();
        assert_eq!(r.eth, Some(([0x5e, 0x65, 0x2c, 0x8e], 1_765_290_071)));
        assert!(own_record(&sk, 2, &Entries { eth: r.eth, ..Default::default() }).windows(v.len()).any(|w| w == &v[..]), "eth = [[hash, next]]");
        // an OP Stack chain's execution node says the same under a name of its own; what is no fork id there is none
        let opel = |v: &[u8]| {
            let mut b = Vec::new();
            rlp_bytes(&mut b, &[0; 64]);
            rlp_uint(&mut b, 4);
            rlp_bytes(&mut b, b"opel");
            b.extend_from_slice(v);
            rlp_bytes(&mut b, b"secp256k1");
            rlp_bytes(&mut b, &PublicKey::from_secret_key(&Secp256k1::new(), &sk).serialize());
            let mut o = Vec::new();
            rlp_list(&mut o, &b);
            read_record(&o).map(|r| (r.opel, r.eth, r.seq))
        };
        assert_eq!(opel(&v), Some((Some(([0x5e, 0x65, 0x2c, 0x8e], 1_765_290_071)), None, 4)));
        assert_eq!((opel(&[0xc0]), opel(&[0x83, 1, 2, 3])), (Some((None, None, 4)), Some((None, None, 4))));
    }

    #[test]
    fn distances_and_addresses() {
        let a = [0u8; 32];
        let mut b = [0u8; 32];
        assert_eq!(log_distance(&a, &b), 0);
        b[31] = 1;
        assert_eq!(log_distance(&a, &b), 1);
        b[0] = 0x80;
        assert_eq!(log_distance(&a, &b), 256);
        b[0] = 0x01;
        assert_eq!(log_distance(&a, &b), 249);
        for (addr, ok) in [("1.1.1.1:9222", true), ("3.231.138.188:30303", true), ("10.0.0.1:30303", false), ("127.0.0.1:30303", false), ("169.254.169.254:30303", false), ("100.64.1.1:30303", false), ("1.1.1.1:22", false), ("0.1.2.3:30303", false), ("255.255.255.255:30303", false), ("192.0.0.8:30303", false), ("192.0.3.8:30303", true)] {
            assert_eq!(public(&addr.parse().unwrap()), ok, "{addr}");
        }
    }

    fn local(sk: [u8; 32], tcp: Option<u16>) -> Arc<Node> {
        let sk = SecretKey::from_slice(&sk).unwrap();
        let n = Node::start(sk, "127.0.0.1:0".parse().unwrap(), Entries::default()).unwrap();
        n.set_entries(Entries { ip: Some(Ipv4Addr::LOCALHOST), udp: Some(n.port()), tcp, opstack: Some((8453, 0)), ..Default::default() });
        n
    }

    fn pk_of(sk: [u8; 32]) -> PublicKey {
        PublicKey::from_secret_key(&Secp256k1::new(), &SecretKey::from_slice(&sk).unwrap())
    }

    #[test]
    fn two_nodes_find_each_other_and_a_third_finds_the_first_through_the_second() {
        let (ka, kb, kc) = ([0x0a; 32], [0x0b; 32], [0x0c; 32]);
        let (a, b, c) = (local(ka, Some(9222)), local(kb, Some(9223)), local(kc, None));
        let at = |n: &Node| SocketAddrV4::new(Ipv4Addr::LOCALHOST, n.port());
        // a asks b for b's own record (distance 0): the challenge, the handshake, the answer -- b's record as it is
        let got = a.find(at(&b), &pk_of(kb), &[0], Duration::from_secs(2));
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].key, got[0].tcp, got[0].opstack), (pk_of(kb), Some(9223), Some((8453, 0))));
        assert_eq!((a.stats().handshakes_out, b.stats().handshakes_in), (1, 1));
        // b now knows a (a proved its key, at the address its record names): c, asking b, is told of a
        assert_eq!(b.stats().known, 1);
        let d = log_distance(&b.id(), &a.id());
        let got = c.find(at(&b), &pk_of(kb), &[d], Duration::from_secs(2));
        assert_eq!(got.iter().map(|r| r.key).collect::<Vec<_>>(), vec![pk_of(ka)]);
        assert_eq!(got[0].tcp, Some(9222), "a's record as a signed it");
        // and not at another distance
        assert!(c.find(at(&b), &pk_of(kb), &[if d == 256 { 255 } else { 256 }], Duration::from_secs(2)).is_empty());
        // a second question goes in the session: no second handshake
        let _ = a.find(at(&b), &pk_of(kb), &[0], Duration::from_secs(2));
        assert_eq!(b.stats().handshakes_in, 2, "a's and c's");
        // a ping: the record's number, and where it saw us
        let (seq, seen) = a.ping(at(&b), &pk_of(kb), Duration::from_secs(2)).unwrap();
        assert_eq!((seq, seen), (verify_record(&b.record()).unwrap().seq, at(&a)));
        assert_eq!(b.stats().pings, 1);
        // a TALKREQ of a protocol it does not speak: an empty answer
        let req = [9u8; 8];
        let mut body = Vec::new();
        rlp_bytes(&mut body, &req);
        rlp_bytes(&mut body, b"portal");
        rlp_bytes(&mut body, b"hello");
        let mut m = vec![TALKREQ];
        rlp_list(&mut m, &body);
        let rx = a.request(at(&b), pk_of(kb), m, req);
        let pt = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(pt[0], TALKRESP);
        let (_, body, _) = rlp_item(&pt[1..]).unwrap();
        assert_eq!(rlp_items(body).unwrap(), vec![(false, &req[..]), (false, &b""[..])]);
    }

    #[test]
    fn a_network_with_a_dht_of_its_own_hears_nobody_elses_and_is_not_heard_there() {
        let start = |network: [u8; 6], sk: [u8; 32]| {
            let n = Node::start_in(network, SecretKey::from_slice(&sk).unwrap(), "127.0.0.1:0".parse().unwrap(), Entries::default()).unwrap();
            n.set_entries(Entries { ip: Some(Ipv4Addr::LOCALHOST), udp: Some(n.port()), ..Default::default() });
            n
        };
        let (a, b, c) = (start(*b"basev0", [0x2a; 32]), start(*b"basev0", [0x2b; 32]), start(EVERYBODYS, [0x2c; 32]));
        let to_b = SocketAddrV4::new(Ipv4Addr::LOCALHOST, b.port());
        assert_eq!(a.find(to_b, &pk_of([0x2b; 32]), &[0], Duration::from_secs(2)).len(), 1);
        assert!(c.find(to_b, &pk_of([0x2b; 32]), &[0], Duration::from_millis(500)).is_empty());
        assert_eq!((b.stats().handshakes_in, b.stats().not_ours), (1, 1));
    }

    #[test]
    fn a_node_that_lies_about_its_address_is_not_named_and_one_that_lost_our_session_is_shaken_hands_with_again() {
        let (ka, kb) = ([0x1a; 32], [0x1b; 32]);
        let a = Node::start(SecretKey::from_slice(&ka).unwrap(), "127.0.0.1:0".parse().unwrap(), Entries::default()).unwrap();
        // its record says another port than the one it speaks from
        a.set_entries(Entries { ip: Some(Ipv4Addr::LOCALHOST), udp: Some(1), ..Default::default() });
        let b = local(kb, None);
        let to_b = SocketAddrV4::new(Ipv4Addr::LOCALHOST, b.port());
        assert_eq!(a.find(to_b, &pk_of(kb), &[0], Duration::from_secs(2)).len(), 1);
        assert_eq!((b.stats().handshakes_in, b.stats().known), (1, 0), "a session, and not named to others");
        // b forgets its sessions (a restart): a's next question is challenged, and the handshake is made again
        b.st.lock().unwrap().sessions.clear();
        assert_eq!(a.find(to_b, &pk_of(kb), &[0], Duration::from_secs(2)).len(), 1);
        assert_eq!((a.stats().handshakes_out, b.stats().handshakes_in), (2, 2));
        // a packet that is not discv5, or not masked for b: counted, nothing answered
        let s = UdpSocket::bind("127.0.0.1:0").unwrap();
        s.send_to(&[0u8; 80], to_b).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(b.stats().not_ours, 1);
    }

    /// A crawl in a made-up network: of whom each node is, and what it names.
    fn crawled(boot: u32, want: usize, queries: usize, seed: u64, names: &mut dyn FnMut(u32) -> Vec<u32>, of: &dyn Fn(u32) -> (Ipv4Addr, Option<u16>, bool)) -> (Vec<u32>, Vec<u32>) {
        let key = |i: u32| PublicKey::from_secret_key(&Secp256k1::new(), &SecretKey::from_slice(&[&[1u8; 28][..], &(i + 1).to_be_bytes()].concat()).unwrap());
        let at = |i: u32| SocketAddrV4::new(of(i).0, 9000 + (i % 1000) as u16);
        let record = |i: u32| Record { key: key(i), ip: Some(of(i).0), tcp: of(i).1, udp: Some(at(i).port()), opstack: of(i).2.then_some((8453, 0)), ..read_record(&own_record(&SecretKey::from_slice(&[1; 32]).unwrap(), u64::from(i), &Entries::default())).unwrap() };
        let (mut asked, mut found, mut state, mut who) = (Vec::new(), Vec::new(), seed, HashMap::new());
        let boot: Vec<_> = (0..boot).map(|i| (at(i), key(i))).collect();
        who.extend(boot.iter().zip(0u32..).map(|(b, i)| (b.1, i)));
        let mut ask = |_: SocketAddrV4, pk: &PublicKey| {
            asked.push(who[pk]);
            Some(names(who[pk]).into_iter().map(record).inspect(|r| who.extend([(r.key, r.seq as u32)])).collect())
        };
        let mut lot = |n: usize| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as usize % n
        };
        walk(&boot, want, queries, &|r| r.opstack.is_some(), &mut ask, &mut lot, &mut |r| found.push(r.seq as u32));
        (asked, found)
    }

    /// One node of a network lies: whoever asks it is told of nodes at a thousand addresses, all its own, and each of these names more
    /// of them. The honest ones are found all the same, and nobody has to be asked four hundred times for that.
    #[test]
    fn a_node_that_names_only_its_own_does_not_decide_what_a_crawl_finds() {
        // (0..4 are the bootstrap nodes, 4..300 honest, one in three of them of the network; from 1000 on they are the liar's, who is 6)
        let of = |i: u32| (Ipv4Addr::from(if i < 1000 { 0x0b00_0000 } else { 0x1700_0000 } + i * 300), Some(9222), i >= 1000 || i % 3 == 0);
        let (mut honest, mut asked) = (Vec::new(), Vec::new());
        for seed in 0..40 {
            let (mut k, mut liars) = (seed * 77, 1000);
            let mut names = |i: u32| {
                if i == 6 || i >= 1000 {
                    liars += 16;
                    return (liars - 16..liars).collect();
                }
                // (each honest one knows some at random, and every tenth of them the liar)
                let mut some: Vec<u32> = (0..16).map(|_| { k = k * 1103 % 1_000_003 + 7; (4 + k % 296) as u32 }).collect();
                some[0] = if k % 10 == 0 { 6 } else { some[0] };
                some
            };
            let (a, found) = crawled(4, 48, 400, seed, &mut names, &of);
            honest.push(found.iter().filter(|i| **i < 1000).count());
            asked.push(a.len());
        }
        honest.sort();
        asked.sort();
        println!("honest ones found: {honest:?}; asked: {asked:?}");
        assert!(honest[4] >= 12 && asked[36] < 100, "{honest:?} {asked:?}");
    }

    /// Whoever names a thousand nodes at one address, or a port that no node of the network has, sends nobody there.
    #[test]
    fn a_crawl_finds_few_of_one_address_and_nothing_that_is_not_to_be_dialled() {
        let at = |ip: [u8; 4], tcp: u16| (Ipv4Addr::from(ip), Some(tcp), true);
        let of = |i: u32| match i {
            0 => at([9, 9, 9, 9], 9222),
            1..=9 => at([8, 8, 8, i as u8], 22),
            10..=19 => at([10, 0, 0, i as u8], 9222),
            20..=29 => at([8, 8, 9, i as u8], 9222),
            _ => at([7, 7, 7, 7], 9222),
        };
        let mut n = 0;
        let mut names = |i: u32| {
            n += 1;
            match i {
                0 if n == 1 => vec![10, 11, 1, 12, 2, 13, 3, 14, 4, 5],
                1..=9 => (20..24).chain(30..42).collect(),
                _ => (30 * n..30 * n + 16).collect(),
            }
        };
        let (asked, found) = crawled(1, 1000, 400, 5, &mut names, &of);
        assert!(asked.len() <= 12 && found.iter().filter(|i| **i >= 30).count() == OF_ADDRESS, "{asked:?} {found:?}");
        assert!(found.iter().all(|i| *i >= 20), "{found:?}");
        // and it ends when enough are found, or enough were asked
        let of = |i: u32| (Ipv4Addr::from(0x0b00_0000 + i * 300), Some(9222), true);
        let many = |want, queries| {
            let mut k = 0;
            let (asked, found) = crawled(1, want, queries, 1, &mut |_| { k += 16; (k..k + 16).collect() }, &of);
            (asked.len(), found.len())
        };
        assert_eq!((many(48, 400), many(1000, 30)), ((12, 48), (30, 120)));
    }

    /// Somebody sends as many packets as he can, under whatever addresses: what was asked is answered all the same, and who comes with
    /// a question of his own finds his challenge.
    #[test]
    fn a_flood_keeps_no_answer_from_whoever_asked() {
        let mut st = St { sk: SecretKey::from_slice(&[1; 32]).unwrap(), entries: Entries::default(), seq: 1, record: Vec::new(), sessions: HashMap::new(), challenges: HashMap::new(), sent: HashMap::new(), pending: HashMap::new(), known: HashMap::new(), stats: Stats::default(), budget: (Instant::now(), 0), second: (Instant::now(), 0), came: HashMap::new() };
        let (now, asked) = (st.second.0, SocketAddrV4::new(Ipv4Addr::new(9, 9, 9, 9), 9222));
        // (his own address among them)
        assert_eq!((0..100).filter(|_| st.reads(&asked, now)).count(), OF_ONE as usize);
        let read = (0..5000u32).filter(|i| st.reads(&SocketAddrV4::new(Ipv4Addr::from(0x0b00_0000 + i % 300), 9222), now)).count();
        assert_eq!((read, st.came.len()), ((OF_ALL - OF_ONE) as usize, 301));
        assert!(!st.reads(&asked, now));
        let (tx, _rx) = mpsc::sync_channel(1);
        st.pending.insert([1; 8], (asked, tx));
        assert_eq!((0..5000).filter(|_| st.reads(&asked, now)).count(), OF_ASKED as usize);
        assert!(!st.reads(&SocketAddrV4::new(*asked.ip(), 1), now), "and nobody else at that address");
        assert!(st.reads(&SocketAddrV4::new(*asked.ip(), 1), now + Duration::from_secs(1)));
        // handshakes that are wrong keep nobody else from his: only fifty addresses with ten each do, for a second
        let checked = |st: &mut St, ip: u32| (0..100).filter(|_| st.checks(&Ipv4Addr::from(ip))).count();
        assert_eq!((1..=4).map(|ip| checked(&mut st, ip)).collect::<Vec<_>>(), [WRONG.0 as usize; 4]);
        assert!((0..50).all(|_| st.checks(asked.ip()) && { st.right(asked.ip()); true }), "and those that are right do not count");
        assert_eq!((5..200).map(|ip| checked(&mut st, ip)).sum::<usize>(), (WRONG.1 - 4 * WRONG.0) as usize);
        assert!(!st.checks(asked.ip()));
        // of others' records so much is told, to one and to all
        let told = |st: &mut St, ip: u32| (0..100).filter(|_| st.tells(&Ipv4Addr::from(ip), 1000)).count();
        assert_eq!((told(&mut st, 1), (2..100).map(|ip| told(&mut st, ip)).sum::<usize>()), (8, 57));
    }

    /// Nodes at one address with keys enough: two of them are known, and named to others; and one that asks more than is told in a second
    /// is told of the node itself still.
    #[test]
    fn of_one_address_two_nodes_are_known() {
        let b = local([0x2b; 32], None);
        let to_b = SocketAddrV4::new(Ipv4Addr::LOCALHOST, b.port());
        // (as many as are challenged in a second)
        let all: Vec<Arc<Node>> = (0..CHALLENGES as u8).map(|i| local([0x30 + i; 32], Some(9222))).collect();
        for a in &all {
            assert_eq!(a.find(to_b, &pk_of([0x2b; 32]), &[0], Duration::from_secs(2)).len(), 1);
        }
        let s = b.stats();
        assert_eq!((s.handshakes_in, s.known, s.sessions), (10, KNOWN_OF_ONE, SESSIONS_OF_ONE));
        let known: HashSet<[u8; 32]> = b.st.lock().unwrap().known.keys().copied().collect();
        assert_eq!(known, all[8..].iter().map(|a| a.id()).collect(), "the last that came");
        let d = log_distance(&b.id(), &all[8].id());
        let ask = |ds: &[u16]| all[9].find(to_b, &pk_of([0x2b; 32]), ds, Duration::from_secs(2)).len();
        assert_eq!((ask(&[d]), ask(&[0])), (1, 1));
        assert_eq!(ask(&[d, 0]), 2);
        let mut st = b.st.lock().unwrap();
        // (in a second that does not end so soon)
        st.second = (Instant::now() + Duration::from_secs(60), 0);
        st.came.entry(Ipv4Addr::LOCALHOST).or_default().told = TOLD.0;
        drop(st);
        assert_eq!(ask(&[d, 0, 0, 0, 0]), 1, "and once, however often he asks for it");
    }

    /// Five addresses, forged or not, that send as many wrong handshakes as are read of them keep nobody else from a session.
    #[test]
    fn a_few_addresses_that_shake_hands_wrongly_keep_nobody_out() {
        let b = local([0x2c; 32], None);
        // (in a second that does not end so soon)
        b.st.lock().unwrap().second = (Instant::now() + Duration::from_secs(60), 0);
        for who in 1..=5u8 {
            let from = SocketAddrV4::new(Ipv4Addr::new(127, 9, 9, who), 9222);
            let mut header = static_header(&EVERYBODYS, FLAG_MSG, &[who; 12], 32);
            header.extend_from_slice(&[who; 32]);
            b.on_packet(&packet(&b.id(), &[who; 16], &header, &[0; 20]), from);
            let mut header = static_header(&EVERYBODYS, FLAG_HANDSHAKE, &[who; 12], 131);
            header.extend_from_slice(&[&[who; 32][..], &[64, 33], &[0; 97]].concat());
            let wrong = packet(&b.id(), &[who; 16], &header, &[0; 20]);
            (0..60).for_each(|_| b.on_packet(&wrong, from));
        }
        let a = local([0x2d; 32], None);
        let to_b = SocketAddrV4::new(Ipv4Addr::LOCALHOST, b.port());
        assert_eq!(a.find(to_b, &pk_of([0x2c; 32]), &[0], Duration::from_secs(2)).len(), 1);
    }

    /// Packets that come one after another without a pause are not all looked at; and below ten thousand a second none waits.
    #[test]
    fn a_flood_is_mostly_left_to_the_system() {
        let t0 = Instant::now();
        let (mut many, mut now, mut read) = ((t0, 0), t0, 0);
        while now < t0 + Duration::from_secs(10) {
            (read, now) = (read + 1, now + Duration::from_micros(5));
            now += if floods(&mut many, now) { LULL } else { Duration::ZERO };
        }
        assert!((100_000..200_000).contains(&read), "{read} of two million");
        let mut many = (t0, 0);
        assert!(!(0..50_000).any(|i| floods(&mut many, t0 + Duration::from_micros(110) * i)));
    }

    #[test]
    fn a_packet_is_masked_and_unmasked() {
        let dest = [0xbbu8; 32];
        let (iv, nonce) = ([1u8; 16], [2u8; 12]);
        let mut header = static_header(&EVERYBODYS, FLAG_MSG, &nonce, 32);
        header.extend_from_slice(&[0xaa; 32]);
        let p = packet(&dest, &iv, &header, b"message");
        let got = parse(&EVERYBODYS, &dest, &p).unwrap();
        assert_eq!((got.flag, got.nonce, got.authdata, got.message, got.header), (FLAG_MSG, nonce, vec![0xaa; 32], &b"message"[..], header));
        assert!(parse(&EVERYBODYS, &[0u8; 32], &p).is_none(), "masked for another node");
        assert!(parse(b"basev0", &dest, &p).is_none(), "of another network's DHT");
        // a FINDNODE reads back as RLP
        let m = findnode(&[1; 8], &[256, 255]);
        assert_eq!(m[0], FINDNODE);
        let (l, body, rest) = rlp_item(&m[1..]).unwrap();
        assert!(l && rest.is_empty() && rlp_items(body).unwrap().len() == 2);
    }
}
