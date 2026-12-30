//! A Nitro chain's blocks as its sequencer says them (Arbitrum One, Robinhood Chain, any Orbit chain with a feed).
//!
//! The sequencer orders every transaction and broadcasts a message a block over a public WebSocket, before any node
//! has run the block and before any batch of it is on Ethereum. A message carries the block's transactions, the hash
//! of the block the sequencer made of them, and the sequencer's signature over all of it. Two things follow for a
//! node of a part: the message is the newest word there is of the chain, and its hash, signed, is what every proof
//! can be held to -- whoever gives the proof.
//!
//! The same messages are said by a second feed, half a second later, and kept for a minute or so in an archive that is
//! asked by their numbers. Both are strangers like the first: each message is signed. So what one connection does not
//! bring another does ([`listen`]).
//!
//! The chain has no network of peers that serves state: what the feed does not say (the state itself) is asked of a
//! JSON-RPC and proved ([`crate::far`]).
//!
//! `FeedMessage` and `signer_of` are cochain's (crates/evm/src/arb.rs at 815eec8), copied so that evm-shard builds
//! alone.

use crate::heads::{By, Heads, Said};
use crate::hex::hex;
use crate::ws::{Msg, Ws};
use shard_base::json::Val;
use shard_base::keccak::keccak256;
use shard_base::{b64, rlp};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A chain with a sequencer feed: where it is heard, the block of its first message, the key that signs.
#[derive(Clone, Debug)]
pub struct Chain {
    pub id: u64,
    pub name: &'static str,
    /// Where it is heard first; and by another way, some half a second later.
    pub feeds: [&'static str; 2],
    /// Where the last messages are kept: `/feed/v1/chunk/N` below it has fifty, from number N on.
    pub archive: &'static str,
    /// The block number of message 0.
    pub genesis: u64,
    pub signer: [u8; 20],
    /// The chain's `SequencerInbox` on Ethereum: whoever signs the feed is one of its batch posters ([`poster_slot`]).
    pub inbox: &'static str,
    pub rpc: &'static str,
    /// Where a transaction is sent: the sequencer's own endpoint.
    pub send: &'static str,
}

/// ArbOS keeps its own state in an account of the chain, at the same places on every chain of it: here what the next
/// block's base fee is (each block takes it from its parent's state), and what Ethereum's part of a transaction costs:
/// wei a unit, a transaction being 16 units a byte once compressed.
pub const ARBOS: [u8; 20] = [0xa4, 0xb0, 0x5f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
pub const NEXT_BASE_FEE: (u8, u8) = (1, 2);
pub const BYTES_PRICE: (u8, u8) = (0, 7);
/// ArbOS's switches (`arbos/features/features.go`): the lowest bit is that of the least price of a transaction's data
/// (EIP-7623). Off on Arbitrum One, on on Robinhood Chain, on 2026-12-22.
pub const FEATURES: (u8, u8) = (9, 0);
/// Whether what a sender offers above the base fee is taken (`arbos/arbosState/arbosstate.go`, `collectTipsOffset`: a word of
/// no part of its own; 0 before ArbOS 60). On on Arbitrum One and Robinhood Chain, off on Nova, on 2026-12-23.
pub const TIPS: u8 = 11;
/// Where Arbitrum's own nodes answer as contracts that are not on the chain: `NodeInterface`, and its twin for debugging.
pub const NODE_INTERFACE: [[u8; 20]; 2] = [[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xc8], [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xc9]];

/// The slot of one of ArbOS's words: (its part of the state, its number there), as `arbos/storage/storage.go` maps it.
pub fn arbos_slot((part, n): (u8, u8)) -> [u8; 32] {
    let space = keccak256(&[part]);
    let mut key = keccak256(&[&space[..], &[0; 31]].concat());
    key[31] = n;
    key
}

/// The slot of a word that is in none of its parts.
pub fn arbos_top(n: u8) -> [u8; 32] {
    let mut key = keccak256(&[0; 31]);
    key[31] = n;
    key
}

/// Where a `SequencerInbox` says that `key` posts the chain's batches: `isBatchPoster[key]`, a mapping at slot 3. One
/// slot of Ethereum's state, which a node that holds a part of Ethereum proves, and with it whose word a feed is.
pub fn poster_slot(key: &[u8; 20]) -> [u8; 32] {
    crate::pools::map_slot(&shard_state::bal::word(key), &shard_state::bal::word(&[3]))
}

/// The feeds known here: each signer is the key every message heard on 2026-12-22 was signed by, and a batch poster
/// on Ethereum that day.
pub const CHAINS: [Chain; 2] = [
    Chain {
        id: 42_161,
        name: "arbitrum",
        feeds: ["wss://arb1.arbitrum.io/feed", "wss://arb1-delayed-feed.arbitrum.io/feed"],
        archive: "https://arb1.arbitrum.io",
        genesis: 22_207_817,
        signer: [0xc1, 0xb6, 0x34, 0x85, 0x3c, 0xb3, 0x33, 0xd3, 0xad, 0x86, 0x63, 0x71, 0x5b, 0x08, 0xf4, 0x1a, 0x3a, 0xec, 0x47, 0xcc],
        inbox: "0x1c479675ad559dc151f6ec7ed3fbf8cee79582b6",
        rpc: "https://arb1.arbitrum.io/rpc",
        send: "https://arb1-sequencer.arbitrum.io/rpc",
    },
    Chain {
        id: 4_663,
        name: "robinhood",
        feeds: ["wss://feed.mainnet.chain.robinhood.com/", "wss://delayed-feed.mainnet.chain.robinhood.com/"],
        archive: "https://rpc.mainnet.chain.robinhood.com",
        genesis: 0,
        signer: [0xda, 0xa5, 0x26, 0x08, 0x67, 0x87, 0xd9, 0xde, 0xbe, 0x1d, 0x7f, 0x3f, 0xfd, 0xb1, 0xfe, 0x50, 0xcf, 0x86, 0x87, 0xf4],
        inbox: "0xbd0d173eeb87d57a09521c24388a12789f33ba96",
        rpc: "https://rpc.mainnet.chain.robinhood.com",
        send: "https://sequencer.mainnet.chain.robinhood.com",
    },
];

const SIGNED: u8 = 4;
const BATCH: u8 = 3;

/// Whose messages the sequencer's own are, by their `sender`: no account has this address.
const SEQUENCER: [u8; 20] = *b"\xa4\xb0\0\0\0\0\0\0\0\0\0sequencer";

/// The signed transactions of `msg` if it is written as the sequencer writes one: a transaction, or a batch of them, each
/// whole and to the last byte.
fn own_txs(msg: &[u8]) -> Option<Vec<Vec<u8>>> {
    let whole = |m: &[u8]| {
        let t = m.strip_prefix(&[SIGNED])?;
        let body = if matches!(t.first()?, 1..=0x7f) { &t[1..] } else { t };
        rlp::item(body).is_some_and(|(x, rest)| x.list && rest.is_empty()).then(|| t.to_vec())
    };
    let Some(mut rest) = msg.strip_prefix(&[BATCH]) else { return Some(vec![whole(msg)?]) };
    let mut all = Vec::new();
    while !rest.is_empty() {
        let n = usize::try_from(u64::from_be_bytes(rest.get(..8)?.try_into().unwrap())).ok()?;
        all.push(whole(rest[8..].get(..n)?)?);
        rest = &rest[8 + n..];
    }
    Some(all)
}

/// A feed message's fields as its signature covers them: Nitro's `BroadcastFeedMessage.SignatureHash`. They are signed one
/// after the other with nothing between them that says how long each is: whoever passes a message on could say the same
/// bytes with other borders, and the signature would fit. The number and the block's hash stand first and cannot be
/// moved. The rest is as it was written where it reads as what is always so of a message ([`FeedMessage::own`],
/// [`FeedMessage::sent_through_ethereum`]).
#[derive(Clone, Copy, Debug, Default)]
pub struct FeedMessage<'a> {
    pub seq: u64,
    pub block_hash: Option<[u8; 32]>,
    pub metadata: &'a [u8],
    pub delayed_read: u64,
    pub kind: u8,
    pub poster: [u8; 20],
    pub l1_block: u64,
    pub timestamp: u64,
    pub request_id: Option<[u8; 32]>,
    /// none and 0 are signed alike: no bytes
    pub l1_base_fee: u128,
    pub l2msg: &'a [u8],
}

const FEED_PREFIX: &[u8] = b"Arbitrum Nitro Feed:";

impl FeedMessage<'_> {
    /// The hash the sequencer signs, on chain `chain`.
    pub fn signature_hash(&self, chain: u64) -> [u8; 32] {
        let mut d = Vec::with_capacity(FEED_PREFIX.len() + 160 + self.metadata.len() + self.l2msg.len());
        d.extend_from_slice(FEED_PREFIX);
        d.extend_from_slice(&chain.to_be_bytes());
        d.extend_from_slice(&self.seq.to_be_bytes());
        if let Some(h) = &self.block_hash {
            d.extend_from_slice(h);
        }
        d.extend_from_slice(self.metadata);
        d.extend_from_slice(&self.delayed_read.to_be_bytes());
        d.push(self.kind);
        d.extend_from_slice(&self.poster);
        d.extend_from_slice(&self.l1_block.to_be_bytes());
        d.extend_from_slice(&self.timestamp.to_be_bytes());
        if let Some(r) = &self.request_id {
            d.extend_from_slice(r);
        }
        let fee = self.l1_base_fee.to_be_bytes();
        d.extend_from_slice(&fee[fee.iter().take_while(|b| **b == 0).count()..]);
        d.extend_from_slice(self.l2msg);
        keccak256(&d)
    }

    /// The transactions of a message the sequencer wrote itself; None for any other.
    fn own(&self) -> Option<Vec<Vec<u8>>> {
        let is = self.kind == 3 && self.poster == SEQUENCER && self.request_id.is_none() && self.l1_base_fee == 0 && !self.hides_a_header();
        own_txs(self.l2msg).filter(|_| is)
    }

    /// Whether it is one sent on Ethereum: they are numbered from 0, and each block says how many were read up to it.
    fn sent_through_ethereum(&self) -> bool {
        let is = |id: &[u8; 32]| id[..24] == [0; 24] && u64::from_be_bytes(id[24..].try_into().unwrap()).checked_add(1) == Some(self.delayed_read);
        self.request_id.as_ref().is_some_and(is) && !self.hides_a_header()
    }

    /// Whether another message's fields stand in what is said to be the metadata (a byte, and a bit a transaction): then
    /// that is what was signed, and what comes after is of somebody's data.
    fn hides_a_header(&self) -> bool {
        self.metadata.windows(29).any(|w| w[8] == 3 && w[9..] == SEQUENCER)
            || self.metadata.windows(77).any(|w| w[45..69] == [0; 24] && u64::from_be_bytes(w[69..].try_into().unwrap()).checked_add(1) == Some(u64::from_be_bytes(w[..8].try_into().unwrap())))
    }
}

/// The address of the key that made `sig` (r, s, v: 65 bytes) over `hash`.
pub fn signer_of(hash: &[u8; 32], sig: &[u8]) -> Option<[u8; 20]> {
    use secp256k1::ecdsa::{RecoverableSignature, RecoveryId};
    let v = match *sig.get(64).filter(|_| sig.len() == 65)? {
        v @ (0 | 1) => v,
        v @ (27 | 28) => v - 27,
        _ => return None,
    };
    let rs = RecoverableSignature::from_compact(&sig[..64], RecoveryId::from_i32(v as i32).ok()?).ok()?;
    let pk = shard_p2p::ecies::secp().recover_ecdsa(&secp256k1::Message::from_digest(*hash), &rs).ok()?;
    keccak256(&pk.serialize_uncompressed()[1..])[12..].try_into().ok()
}

fn fixed<const N: usize>(v: Option<Val<'_>>) -> Option<[u8; N]> {
    let mut o = Vec::new();
    v?.hex(&mut o).then_some(())?;
    o.try_into().ok()
}

fn base64(v: Option<Val<'_>>) -> Option<Vec<u8>> {
    let mut o = Vec::new();
    match v.and_then(|x| x.str()) {
        Some(s) => b64::decode(s, &mut o).then_some(o),
        None => Some(o),
    }
}

/// What a message of the feed says, once it is known to be the sequencer's.
#[derive(Debug, PartialEq, Eq)]
pub enum Heard {
    Block(Said),
    /// A block, signed; what else its message says does not read as the sequencer writes it, and is not told.
    Odd(Said),
    /// Signed by another key, or not signed.
    NotTheirs,
    /// It does not read, or names no block hash.
    NotRead,
}

/// One item of a feed frame's `messages`. `l2`: a buffer.
pub fn read(fm: &Val<'_>, chain: &Chain, now: u64) -> Heard {
    let got = (|| {
        let seq = fm.get("sequenceNumber")?.u64()?;
        let l1 = fm.get("message")?;
        let msg = l1.get("message")?;
        let h = msg.get("header")?;
        let (meta, l2, sig) = (base64(fm.get("blockMetadata"))?, base64(msg.get("l2Msg"))?, base64(fm.get("signatureV2"))?);
        let m = FeedMessage {
            seq,
            block_hash: fixed(fm.get("blockHash")),
            metadata: &meta,
            delayed_read: l1.get("delayedMessagesRead")?.u64()?,
            kind: u8::try_from(h.get("kind")?.u64()?).ok()?,
            poster: fixed(h.get("sender"))?,
            l1_block: h.get("blockNumber")?.u64()?,
            timestamp: h.get("timestamp")?.u64()?,
            request_id: fixed(h.get("requestId")),
            l1_base_fee: h.get("baseFeeL1").and_then(|x| x.u64()).unwrap_or(0) as u128,
            l2msg: &l2,
        };
        if signer_of(&m.signature_hash(chain.id), &sig) != Some(chain.signer) {
            return Some(Heard::NotTheirs);
        }
        let said = Said { number: seq + chain.genesis, hash: m.block_hash?, parent: None, state_root: None, header: None, time: 0, l1_block: 0, heard: now, txs: Vec::new() };
        Some(match m.own() {
            Some(txs) => Heard::Block(Said { time: m.timestamp, l1_block: m.l1_block, txs, ..said }),
            // (its time is when it was sent: long ago. What is in the block is not told: anybody can send any bytes that way, and the
            // chain makes the block without a transaction that does not run -- one that is in another block already, say. Which did
            // is told by nobody's signature)
            None if m.sent_through_ethereum() => Heard::Block(Said { l1_block: m.l1_block, ..said }),
            None => Heard::Odd(said),
        })
    })();
    got.unwrap_or(Heard::NotRead)
}

/// How a feed goes: what it said, how much of that before any other did, and whether it is connected.
#[derive(Default)]
pub struct Line {
    pub url: String,
    pub told: AtomicU64,
    pub first: AtomicU64,
    pub up: AtomicBool,
    /// How long after whoever said it first each of its last messages came (ms; 0: it said it first itself), and when the last of them came.
    after: Mutex<(VecDeque<u32>, Option<Instant>)>,
}

/// So many of a feed's last messages tell how far behind it is: they take half a minute on Robinhood, a minute on Arbitrum One.
const LATELY: usize = if cfg!(test) { 50 } else { 200 };

impl Line {
    fn came(&self, after_ms: u64) {
        let mut a = self.after.lock().unwrap();
        a.1 = Some(Instant::now());
        a.0.push_back(after_ms.min(u32::MAX as u64) as u32);
        if a.0.len() > LATELY {
            a.0.pop_front();
        }
    }

    /// How long after whoever is first it says a message (ms, the median of the last). None: it said too few yet since that is counted.
    pub fn behind(&self) -> Option<u32> {
        let mut all: Vec<u32> = self.after.lock().unwrap().0.iter().copied().collect();
        all.sort_unstable();
        (all.len() >= LATELY).then(|| all[all.len() / 2])
    }

    /// The same, of one that says something: a feed that has been silent for two seconds may be gone, and what it said before is no measure.
    fn behind_now(&self) -> Option<u32> {
        let last = self.after.lock().unwrap().1;
        last.filter(|t| t.elapsed() < Duration::from_secs(2)).and_then(|_| self.behind())
    }

    fn count_anew(&self) {
        *self.after.lock().unwrap() = Default::default();
    }
}

/// A chain's second feed is meant to be behind its first: 460 ms on Robinhood, 740 on Arbitrum One (2026-12-30). Where it is behind by
/// less than this, the connection to the first is late.
const MEANT: u32 = 150;
/// For so long without a break it has to be late: what was missed in a break of both, or while this process stood still, comes over both at
/// once, and says nothing of either.
const SURE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 60 });
/// For so long after one was given up no other is, late or not; and for twice as long each time that none since was ahead, up to the most.
const KEPT: Duration = Duration::from_secs(600);
const KEPT_MOST: Duration = Duration::from_secs(3600);

/// When a connection to a chain's first feed is given up because it is late.
#[derive(Default)]
struct Late {
    /// When the last one was, and for how long none is after it.
    last: Option<(Instant, Duration)>,
    /// Whether the first feed was ahead of the second since then.
    ahead: bool,
    /// Since when it is late without a break.
    since: Option<Instant>,
}

impl Late {
    /// The second feed is `behind` the first by so many ms: whether to give the first one's connection up now.
    fn is(&mut self, behind: u32, now: Instant) -> bool {
        if behind >= MEANT {
            (self.ahead, self.since) = (true, None);
            return false;
        }
        let since = *self.since.get_or_insert(now);
        if now.duration_since(since) < SURE || self.last.is_some_and(|(at, kept)| now.duration_since(at) < kept) {
            return false;
        }
        let kept = self.last.filter(|_| !self.ahead).map_or(KEPT, |(_, kept)| (2 * kept).min(KEPT_MOST));
        *self = Late { last: Some((now, kept)), ahead: false, since: None };
        true
    }
}

/// All that messages of the feed say, whoever passed them on (as JSON: `messages`), said to `heads`: how many there were, and how
/// many of them nobody had said before. `came` is told of each how long before it was said first (ms; 0: just now).
fn take(text: &[u8], chain: &Chain, heads: &Heads, by: By, came: impl Fn(u64)) -> (u64, u64) {
    let now = shard_base::now_ns();
    let Some((v, _)) = Val::parse(text) else {
        heads.tally(|t| t.not_read += 1);
        return (0, 0);
    };
    let (mut told, mut first) = (0, 0);
    for fm in v.get("messages").map(|m| m.items()).into_iter().flatten() {
        told += 1;
        // (what is known already, by its number and its block's hash, is not looked at again)
        let number = fm.get("sequenceNumber").and_then(|s| s.u64()).and_then(|s| s.checked_add(chain.genesis));
        let theirs = number.is_some_and(|n| heads.knows(n, fixed(fm.get("blockHash")), by)) || match read(&fm, chain, now) {
            Heard::Block(b) => {
                first += heads.fed(b, by, true) as u64;
                true
            }
            Heard::Odd(b) => {
                heads.tally(|t| t.odd += 1);
                first += heads.fed(b, by, false) as u64;
                true
            }
            Heard::NotTheirs => {
                heads.tally(|t| t.not_theirs += 1);
                false
            }
            Heard::NotRead => {
                heads.tally(|t| t.not_read += 1);
                false
            }
        };
        if let Some(heard) = number.filter(|_| theirs).and_then(|n| heads.heard(n)) {
            came(now.saturating_sub(heard) / 1_000_000);
        }
    }
    (told, first)
}

/// Listens to the chain's feeds for as long as the process runs, to each on a thread of its own, every block said to `heads`:
/// what one does not say another does, or the `archive` has. Returns how each goes.
pub fn listen(chain: &Chain, urls: &[String], archive: Option<String>, heads: &Arc<Heads>, stop: &'static AtomicBool) -> Vec<Arc<Line>> {
    if let Some(from) = archive {
        let (chain, heads) = (chain.clone(), heads.clone());
        std::thread::spawn(move || fill(&chain, &from, &heads, stop));
    }
    let lines: Vec<Arc<Line>> = urls.iter().map(|u| Arc::new(Line { url: u.clone(), ..Line::default() })).collect();
    for line in &lines {
        // (of the chain's own two it is known which is meant to be behind; of others it is not)
        let second = lines.iter().find(|l| l.url == chain.feeds[1] && line.url == chain.feeds[0]).cloned();
        let (chain, line, heads) = (chain.clone(), line.clone(), heads.clone());
        std::thread::spawn(move || hear(&chain, &line, second.as_deref(), &heads, stop));
    }
    lines
}

/// One feed. After a break it is asked for the messages from the first that did not come: a relay keeps some.
///
/// `second`: the feed that is meant to be behind this one. A connection can come to be as late as that one is, and stay so (the service's
/// to Robinhood's were, for days up to 2026-12-30, while new ones were on time). It brings nothing then that the second does not, so it
/// is given up for a new one.
fn hear(chain: &Chain, line: &Line, second: Option<&Line>, heads: &Heads, stop: &AtomicBool) {
    // (`not`: the one of the server's addresses that brought nothing the last time, or all of it late: the next try begins with another)
    let (mut wait, mut not, mut late) = (1u64, None, Late::default());
    while !stop.load(Relaxed) {
        let (missing, high) = heads.missing();
        let from = missing.first().map_or(high + 1, |n| *n).saturating_sub(chain.genesis).to_string();
        let mut headers = vec![("Arbitrum-Feed-Client-Version", "2")];
        if high > 0 {
            headers.push(("Arbitrum-Requested-Sequence-Number", from.as_str()));
        }
        let why = match Ws::connect_deflate(&line.url, &headers, Duration::from_secs(10), &mut not) {
            Err(e) => format!("no connection: {e}"),
            Ok(mut ws) => {
                heads.tally(|t| t.connects += 1);
                line.up.store(true, Relaxed);
                // (while this one was away the second was the first with everything)
                [Some(line), second].into_iter().flatten().for_each(Line::count_anew);
                late.since = None;
                let (mut last, mut any, mut is_late) = (Instant::now(), false, false);
                let why = loop {
                    if stop.load(Relaxed) {
                        return ws.close();
                    }
                    match second.filter(|s| s.up.load(Relaxed)).and_then(Line::behind_now) {
                        Some(ms) if late.is(ms, Instant::now()) => {
                            is_late = true;
                            break format!("it is late: the second feed is meant to be half a second behind it, and is {ms} ms behind");
                        }
                        Some(_) => {}
                        // (nobody can tell now: the minute begins again)
                        None => late.since = None,
                    }
                    match ws.recv(Duration::from_secs(1)) {
                        Err(e) => break e.to_string(),
                        Ok(None) if last.elapsed() > Duration::from_secs(20) => break "silent for 20 s".to_string(),
                        Ok(None) | Ok(Some(Msg::Binary(_))) => {}
                        Ok(Some(Msg::Text(text))) => {
                            (last, wait, any) = (Instant::now(), 1, true);
                            let (told, first) = take(&text, chain, heads, By::Feed, |ms| line.came(ms));
                            line.told.fetch_add(told, Relaxed);
                            line.first.fetch_add(first, Relaxed);
                        }
                    }
                };
                line.up.store(false, Relaxed);
                line.count_anew();
                if !any || is_late {
                    not = Some(ws.to());
                }
                if is_late {
                    ws.close();
                }
                why
            }
        };
        eprintln!("part: the feed {}: {why}: again in {wait} s", crate::web::shown(&line.url));
        for _ in 0..wait * 10 {
            if stop.load(Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        wait = (wait * 2).min(10);
    }
}

/// Messages in one piece of the archive. A piece is there once all of it is said, and until it is as old as what the archive
/// keeps (on 2026-12-24 more than the last 800 messages and less than 1,600, at Arbitrum One and at Robinhood).
const PIECE: u64 = 50;
/// How long what did not come is left to the feeds: one may be behind the other. And how often a piece is asked for that is not
/// given.
const GRACE: Duration = Duration::from_secs(2);
const TRIES: u32 = 6;

/// Which piece of the archive to ask for: the newest that may be there and has one of the `missing` (what is older may be gone,
/// and then all before it is). `due`: when each is to be asked for (again), and how often it was in vain. Numbers as the feed has
/// them; `high`: the newest message said.
fn next_piece(missing: &[u64], high: u64, due: &mut BTreeMap<u64, (Instant, u32)>, now: Instant) -> Option<u64> {
    let of = |n: &u64| n / PIECE * PIECE;
    due.retain(|p, _| missing.iter().any(|n| of(n) == *p));
    for n in missing {
        due.entry(of(n)).or_insert((now + GRACE, 0));
    }
    due.iter().rev().find(|(p, (t, _))| **p + PIECE <= high + 1 && *t <= now).map(|(p, _)| *p)
}

/// Fetches what no feed brought from the archive of what they said, for as long as that has it: the chain's state needs none of it
/// (the next block is proved by itself), whoever asks where a transaction went does.
fn fill(chain: &Chain, archive: &str, heads: &Heads, stop: &AtomicBool) {
    let mut due = BTreeMap::new();
    while !stop.load(Relaxed) {
        std::thread::sleep(Duration::from_millis(250));
        let (missing, high) = heads.missing();
        let missing: Vec<u64> = missing.iter().map(|n| n - chain.genesis).collect();
        let Some(p) = next_piece(&missing, high.saturating_sub(chain.genesis), &mut due, Instant::now()) else { continue };
        let up_to = |end: u64| heads.give_up(missing.iter().filter(|n| **n < end).map(|n| n + chain.genesis));
        let got = crate::web::get(archive, &format!("/feed/v1/chunk/{p}"), "application/json", Duration::from_secs(10), 64 << 20);
        let why = match got {
            // (what is not in a whole piece never will be)
            Ok((200, text)) if take(&text, chain, heads, By::Archive, |_| ()).0 == PIECE => {
                heads.give_up(missing.iter().filter(|n| (p..p + PIECE).contains(n)).map(|n| n + chain.genesis));
                continue;
            }
            Ok((410, _)) => {
                up_to(p + PIECE);
                continue;
            }
            Ok((status, _)) => format!("{}: {status}{}", crate::web::shown(archive), if status == 200 { ", and not all of the piece" } else { "" }),
            Err(e) => e,
        };
        let (at, tries) = due.get_mut(&p).expect("one of those that are due");
        (*at, *tries) = (Instant::now() + GRACE * (1 << (*tries).min(5)), *tries + 1);
        if *tries >= TRIES {
            eprintln!("part: the feed's messages {p} to {}: not to be had: {why}", p + PIECE - 1);
            up_to(p + PIECE);
        }
    }
}

/// The L1 block number a Nitro header carries (what the chain's `NUMBER` answers): in its mix digest, after the count
/// of messages sent to Ethereum. With it the ArbOS version.
pub fn l1_block_of(mix: &[u8; 32]) -> (u64, u64) {
    (u64::from_be_bytes(mix[8..16].try_into().unwrap()), u64::from_be_bytes(mix[16..24].try_into().unwrap()))
}

pub fn chain_of(id_or_name: &str) -> Option<Chain> {
    CHAINS.iter().find(|c| c.name == id_or_name || c.id.to_string() == id_or_name).cloned()
}

/// A word of hex, for a line.
pub fn signer_text(c: &Chain) -> String {
    format!("0x{}", hex(&c.signer))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_file() -> Vec<(u64, String)> {
        // cochain's fixture: messages of both chains as their feeds sent them on 2026-12-11
        include_str!("../tests/fixtures/arb-feed.txt")
            .lines()
            .map(|l| {
                let (v, _) = Val::parse(l.as_bytes()).unwrap();
                (v.get("chain").unwrap().u64().unwrap(), String::from_utf8(v.get("message").unwrap().0.to_vec()).unwrap())
            })
            .collect()
    }

    #[test]
    fn a_message_is_taken_only_as_the_sequencer_signed_it() {
        let (mut n, mut with_txs, mut unnamed) = (0, 0, 0);
        for (chain, text) in feed_file() {
            let c = chain_of(&chain.to_string()).unwrap();
            let (fm, _) = Val::parse(text.as_bytes()).unwrap();
            match read(&fm, &c, 7) {
                Heard::Block(b) => {
                    assert_eq!(b.number, fm.get("sequenceNumber").unwrap().u64().unwrap() + c.genesis);
                    assert_eq!((b.heard, b.state_root), (7, None));
                    assert!(b.txs.iter().all(|t| t[0] >= 0xc0 || t[0] <= 4), "canonical transactions");
                    with_txs += !b.txs.is_empty() as u32;
                    n += 1;
                    // the other chain's key, another number, another hash: not the sequencer's word
                    let other = CHAINS.iter().find(|o| o.id != c.id).unwrap();
                    assert_eq!(read(&fm, &Chain { signer: other.signer, ..c.clone() }, 7), Heard::NotTheirs);
                    let seq = fm.get("sequenceNumber").unwrap().u64().unwrap();
                    let forged = text.replacen(&seq.to_string(), &(seq + 1).to_string(), 1);
                    assert_ne!(forged, text);
                    assert_eq!(read(&Val::parse(forged.as_bytes()).unwrap().0, &c, 7), Heard::NotTheirs);
                    let h = hex(&b.hash);
                    let forged = text.replace(&h, &format!("{}{}", if h.starts_with('0') { '1' } else { '0' }, &h[1..]));
                    assert_ne!(forged, text);
                    assert_eq!(read(&Val::parse(forged.as_bytes()).unwrap().0, &c, 7), Heard::NotTheirs);
                }
                // (a message without a block hash names no block to hold a proof to)
                Heard::NotRead => unnamed += 1,
                Heard::Odd(b) => panic!("{b:?}: not as its messages are written"),
                Heard::NotTheirs => panic!("a message of the fixture not signed by {}", signer_text(&c)),
            }
        }
        assert_eq!(n + unnamed, 9);
        assert!(n >= 7 && with_txs >= 1, "{n} {with_txs} {unnamed}");
        assert_eq!(read(&Val::parse(b"{\"sequenceNumber\":1}").unwrap().0, &CHAINS[0], 0), Heard::NotRead);
    }

    /// What a break kept from us is told when it comes, however old it is by then: a transaction in it is in the chain. But
    /// only a block of the present is a head: a relay that is minutes behind with all it says is not followed. And nothing
    /// is taken of an old one where it is the first that is heard, or one said again.
    #[test]
    fn after_a_break_of_minutes_nothing_that_was_missed_is_passed_over() {
        let (heads, now) = (Heads::default(), shard_base::now_ns() / 1_000_000_000);
        // (signed at the second `time`, heard at the second `at`)
        let said = |seq: u64, time: i64, at: u64| Said { number: 1000 + seq, hash: [seq as u8; 32], parent: None, state_root: None, header: None, time: (now as i64 + time) as u64, l1_block: 0, heard: (now + at) * 1_000_000_000, txs: vec![vec![0xc0, seq as u8]] };
        // the newest that anything was taken of
        let hear = |seq: u64, time: i64, at: u64| {
            heads.fed(said(seq, time, at), By::Feed, true);
            heads.missing().1
        };
        let newest = || heads.newest().map(|n| n.0);
        // (a relay that begins with old ones: none of them is taken, nor what follows them)
        assert_eq!([hear(50, -900, 0), hear(51, -899, 0), hear(60, -1, 0)], [0, 0, 1060]);
        assert_eq!((hear(61, 0, 300), newest()), (1061, Some(1060)), "the first after the break");
        assert_eq!([hear(62, 1, 300), hear(64, 2, 300)], [1062, 1064]);
        assert_eq!((newest(), hear(65, 300, 300), newest()), (Some(1060), 1065, Some(1065)));
        // (one from before all that was heard: nothing is off for that)
        assert_eq!(hear(55, -600, 300), 1065);
        let t = heads.told();
        assert_eq!((t.gaps, t.late, t.untimely, t.turned, t.blocks), (1, 0, 5, 0, 2));
        assert_eq!(heads.since(1050).iter().map(|b| b.number).collect::<Vec<_>>(), [1060, 1065]);
        let block_of = |seq: u8| heads.wait_for(&keccak256(&[0xc0, seq]), Instant::now()).map(|p| p.block);
        assert_eq!([60, 61, 62, 64, 65].map(block_of), [1060, 1061, 1062, 1064, 1065].map(Some));
        assert_eq!([50, 51, 55, 63].map(block_of), [None; 4]);
        // the one that did not come is said by another feed, or fetched: however old it is; and once
        assert_eq!((heads.missing(), hear(63, 1, 301), heads.missing()), ((vec![1063], 1065), 1065, (vec![], 1065)));
        assert_eq!((block_of(63), heads.told().gaps, heads.told().late), (Some(1063), 0, 1));
        assert!(!heads.fed(said(63, 1, 301), By::Feed, true) && newest() == Some(1065));
        // nobody has it: it is looked for no more, and counted
        assert_eq!((hear(68, 301, 301), heads.missing().0), (1068, vec![1066, 1067]));
        heads.give_up([1066].into_iter());
        assert_eq!((heads.missing().0, heads.told().gaps), (vec![1067], 2));
    }

    /// Which piece of the archive is asked for, and when: not before the other feed had its time, not before all of it is said, the
    /// newest first; one that was not given again a while later.
    #[test]
    fn what_no_feed_said_is_looked_for_in_the_archive_by_whole_pieces() {
        let (t, mut due) = (Instant::now(), BTreeMap::new());
        let s = Duration::from_secs;
        assert_eq!((next_piece(&[], 700, &mut due, t), due.len()), (None, 0));
        let missing = [212, 213, 288, 301, 349, 402];
        assert_eq!((next_piece(&missing, 420, &mut due, t), next_piece(&missing, 420, &mut due, t + s(1))), (None, None));
        assert_eq!(next_piece(&missing, 420, &mut due, t + s(2)), Some(300), "400 .. 449 is not whole yet");
        assert_eq!((next_piece(&missing, 448, &mut due, t + s(2)), next_piece(&missing, 449, &mut due, t + s(2))), (Some(300), Some(400)));
        due.get_mut(&400).unwrap().0 = t + s(9);
        assert_eq!((next_piece(&missing, 470, &mut due, t + s(3)), next_piece(&missing, 470, &mut due, t + s(9))), (Some(300), Some(400)));
        // (what came meanwhile is not asked for)
        assert_eq!((next_piece(&missing[..3], 470, &mut due, t + s(9)), due.keys().copied().collect::<Vec<_>>()), (Some(250), vec![200, 250]));
    }

    /// A feed that says half of the messages, another that is behind it, and an archive that has pieces of fifty for a while: all
    /// that can be had is told, each once, and what is gone is given up.
    #[test]
    fn what_one_feed_does_not_say_comes_from_the_archive() {
        use secp256k1::{Message, Secp256k1, SecretKey};
        use std::io::{Read, Write};
        let key = SecretKey::from_slice(&[0x33; 32]).unwrap();
        let chain = Chain { signer: crate::keep::address_of(&key), genesis: 1000, ..CHAINS[0].clone() };
        let now = shard_base::now_ns() / 1_000_000_000;
        let message = |seq: u64, tag: u8| {
            let l2 = [&[SIGNED][..], &[0xc1, tag % 100]].concat();
            let m = FeedMessage { seq, block_hash: Some([tag; 32]), metadata: &[], delayed_read: 900, kind: 3, poster: SEQUENCER, l1_block: 77, timestamp: now, request_id: None, l1_base_fee: 0, l2msg: &l2 };
            let (rec, sig) = Secp256k1::signing_only().sign_ecdsa_recoverable(&Message::from_digest(m.signature_hash(chain.id)), &key).serialize_compact();
            written(&m, &[&sig[..], &[rec.to_i32() as u8]].concat())
        };
        let say = |all: &[u64]| format!("{{\"version\":1,\"messages\":[{}]}}", all.iter().map(|s| message(*s, *s as u8)).collect::<Vec<_>>().join(","));
        // the archive: 100 .. 149 is gone, 150 .. 199 is there, the second time it is asked for; what it was asked for
        let whole = say(&(150..200).collect::<Vec<_>>());
        let door = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", door.local_addr().unwrap());
        let asked: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let told = asked.clone();
        std::thread::spawn(move || {
            for mut s in door.incoming().flatten() {
                let (mut buf, mut n) = ([0u8; 4096], 0);
                while !buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                    n += s.read(&mut buf[n..]).unwrap();
                }
                let path = String::from_utf8_lossy(&buf[..n]).split(' ').nth(1).unwrap().to_string();
                let mut told = told.lock().unwrap();
                let (status, body) = match path.ends_with("/150") {
                    true if told.contains(&path) => ("200 OK", whole.as_str()),
                    true => ("200 OK", "{\"version\":1,\"messages\":[]}"),
                    false => ("410 Gone", ""),
                };
                told.push(path);
                let _ = s.write_all(format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\n\r\n{body}", body.len()).as_bytes());
            }
        });
        let heads = Arc::new(Heads::default());
        assert_eq!(take(say(&[120, 121, 160, 162, 200]).as_bytes(), &chain, &heads, By::Feed, |ms| assert_eq!(ms, 0)), (5, 5));
        assert_eq!((heads.told().gaps, heads.missing().1), (76, 1200));
        // the feed that is behind: what is known is not taken again
        assert_eq!(take(say(&[160, 161, 162]).as_bytes(), &chain, &heads, By::Feed, |_| ()), (3, 1));
        // the sequencer signs another at the newest number: the archive has the one before
        assert_eq!(take(format!("{{\"messages\":[{},{}]}}", message(199, 7), message(200, 8)).as_bytes(), &chain, &heads, By::Feed, |_| ()), (2, 2));
        static STOP: AtomicBool = AtomicBool::new(false);
        let (c, h) = (chain.clone(), heads.clone());
        let filler = std::thread::spawn(move || fill(&c, &at, &h, &STOP));
        let until = Instant::now() + Duration::from_secs(20);
        while !heads.missing().0.is_empty() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        STOP.store(true, Relaxed);
        filler.join().unwrap();
        assert_eq!(*asked.lock().unwrap(), ["/feed/v1/chunk/150", "/feed/v1/chunk/100", "/feed/v1/chunk/150"]);
        let t = heads.told();
        assert_eq!((t.gaps, t.late, t.not_theirs, t.not_read, t.turned), (28, 48, 0, 0, 1), "122 .. 149 are gone");
        assert!((1150..1199).all(|n| heads.hash_of(n) == Some([(n - 1000) as u8; 32])) && heads.hash_of(1140).is_none());
        assert_eq!([1199, 1200].map(|n| heads.hash_of(n)), [Some([7; 32]), Some([8; 32])]);
    }

    /// A feed is as far behind as half of its last messages say; nothing is said while they are too few, nor after they are counted anew.
    #[test]
    fn a_feed_is_as_far_behind_as_half_of_its_last_messages_say() {
        let l = Line::default();
        (1..LATELY).for_each(|_| l.came(460));
        assert_eq!(l.behind(), None);
        l.came(460);
        assert_eq!(l.behind(), Some(460));
        l.after.lock().unwrap().1 = Instant::now().checked_sub(Duration::from_secs(3));
        assert_eq!((l.behind(), l.behind_now()), (Some(460), None), "it has been silent for three seconds");
        (0..LATELY / 2 + 1).for_each(|_| l.came(0));
        assert_eq!(l.behind(), Some(0));
        l.count_anew();
        assert_eq!(l.behind(), None);
    }

    /// A connection that was late for a while is given up, the next one after ten minutes, and then each time after twice as long, up to an
    /// hour. Where one was ahead meanwhile, the next is kept for ten minutes again (the time that runs already goes on to its end).
    #[test]
    fn a_late_connection_is_given_up_less_often_where_the_next_is_no_better() {
        let (t, min, mut late) = (Instant::now(), |n: u64| Duration::from_secs(60 * n), Late::default());
        assert!(!late.is(460, t) && !late.is(MEANT, t + min(1)), "the second is as far behind as it is meant to be");
        // (looked at every minute for ten hours, late all the while)
        let gone: Vec<u64> = (2..602).filter(|m| late.is(12, t + min(*m))).collect();
        assert_eq!(gone, [3, 13, 33, 73, 133, 193, 253, 313, 373, 433, 493, 553]);
        assert!(!late.is(400, t + min(603)) && !late.is(0, t + min(611)));
        assert_eq!((612..640).filter(|m| late.is(0, t + min(*m))).collect::<Vec<_>>(), [613, 623], "one was ahead: ten minutes again");
        // (what comes over both at once after a break is late for a moment)
        let mut late = Late::default();
        assert!(!(0..100).any(|i| late.is(if i % 10 < 9 { 20 } else { 460 }, t + SURE / 10 * i)));
    }

    /// Two feeds of a chain, one meant to be 0.4 s behind the other. The first connection to the first is as late as the second: it is given up
    /// for another, which asks for what it has not heard. That one is ahead, and is kept; and no block was missed.
    #[test]
    fn a_connection_that_is_as_late_as_the_second_feed_is_given_up_for_a_new_one() {
        use secp256k1::{Message, Secp256k1, SecretKey};
        use std::io::{Read, Write};
        let key = SecretKey::from_slice(&[0x44; 32]).unwrap();
        let signer = crate::keep::address_of(&key);
        // (its time is when it is passed on: a block of a minute ago is no head, and this may take longer on a busy machine)
        let message = move |seq: u64| {
            let l2 = [&[SIGNED][..], &[0xc3, 1, (seq % 100) as u8, (seq / 100 % 100) as u8]].concat();
            let m = FeedMessage { seq, block_hash: Some(keccak256(&seq.to_be_bytes())), metadata: &[], delayed_read: 900, kind: 3, poster: SEQUENCER, l1_block: 77, timestamp: shard_base::now_ns() / 1_000_000_000, request_id: None, l1_base_fee: 0, l2msg: &l2 };
            let (rec, sig) = Secp256k1::signing_only().sign_ecdsa_recoverable(&Message::from_digest(m.signature_hash(CHAINS[1].id)), &key).serialize_compact();
            format!("{{\"version\":1,\"messages\":[{}]}}", written(&m, &[&sig[..], &[rec.to_i32() as u8]].concat()))
        };
        // a message every 20 ms, the first of them two seconds from now (both feeds are listened to by then); each connection is so much
        // behind that as `delay` says of it, by its number
        let (begin, every) = (Instant::now() + Duration::from_secs(2), Duration::from_millis(20));
        let feed = |delay: fn(usize) -> u64| {
            let door = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("ws://{}/", door.local_addr().unwrap());
            let asked: Arc<Mutex<Vec<Option<u64>>>> = Arc::default();
            let told = asked.clone();
            std::thread::spawn(move || {
                for (i, mut s) in door.incoming().flatten().enumerate() {
                    let (mut head, mut b) = (Vec::new(), [0u8; 1]);
                    while !head.ends_with(b"\r\n\r\n") {
                        s.read_exact(&mut b).unwrap();
                        head.push(b[0]);
                    }
                    let head = String::from_utf8(head).unwrap();
                    let field = |name: &str| head.lines().find_map(|l| l.strip_prefix(name)).map(|v| v.trim().to_string());
                    let from: Option<u64> = field("Arbitrum-Requested-Sequence-Number:").map(|n| n.parse().unwrap());
                    told.lock().unwrap().push(from);
                    let yes = crate::ws::accept_of(&field("Sec-WebSocket-Key:").unwrap());
                    s.write_all(format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {yes}\r\n\r\n").as_bytes()).unwrap();
                    let delay = Duration::from_millis(delay(i));
                    std::thread::spawn(move || {
                        let now = (begin.elapsed().saturating_sub(delay).as_millis() / every.as_millis()) as u64 + 1;
                        for seq in from.map_or(now, |f| f.min(now)).. {
                            std::thread::sleep((begin + every * seq as u32 + delay).saturating_duration_since(Instant::now()));
                            let m = message(seq);
                            let long = [&[0x81, 126][..], &(m.len() as u16).to_be_bytes()].concat();
                            if s.write_all(&[&long[..], m.as_bytes()].concat()).is_err() {
                                return;
                            }
                        }
                    });
                }
            });
            (url, asked)
        };
        let ((first, asked), (second, asked_second)) = (feed(|i| if i == 0 { 400 } else { 0 }), feed(|_| 400));
        let leak = |s: &str| -> &'static str { Box::leak(s.to_string().into_boxed_str()) };
        let chain = Chain { signer, feeds: [leak(&first), leak(&second)], ..CHAINS[1].clone() };
        static STOP: AtomicBool = AtomicBool::new(false);
        let heads = Arc::new(Heads::default());
        let lines = listen(&chain, &[first, second], None, &heads, &STOP);
        let within = |s: u64, what: &str, is: &dyn Fn() -> bool| {
            let until = Instant::now() + Duration::from_secs(s);
            while !is() {
                if Instant::now() > until {
                    STOP.store(true, Relaxed);
                    panic!("{what}: {:?}, {:?}", asked.lock().unwrap(), lines.iter().map(|l| l.behind()).collect::<Vec<_>>());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        within(60, "another connection", &|| asked.lock().unwrap().len() == 2);
        let from = asked.lock().unwrap().clone();
        assert!(from[1].is_some_and(|n| n > LATELY as u64), "it asks for what it did not hear: {from:?}");
        within(60, "ahead", &|| lines[1].behind().is_some_and(|ms| ms >= MEANT) && lines[0].behind().is_some_and(|ms| ms < MEANT));
        // (as many messages again: it is kept)
        let told = lines[1].told.load(Relaxed);
        within(60, "as many again", &|| lines[1].told.load(Relaxed) > told + LATELY as u64);
        STOP.store(true, Relaxed);
        assert_eq!((asked.lock().unwrap().len(), asked_second.lock().unwrap().len(), heads.told().gaps), (2, 1, 0));
    }

    /// A message as JSON, signed by `key` (v: 27, 28), with the borders between its fields as `m` has them.
    fn written(m: &FeedMessage, sig: &[u8]) -> String {
        let b64 = |b: &[u8]| {
            let mut s = String::new();
            b64::encode(b, &mut s);
            s
        };
        let id = m.request_id.map_or("null".to_string(), |r| format!("\"0x{}\"", hex(&r)));
        format!(
            "{{\"sequenceNumber\":{},\"message\":{{\"message\":{{\"header\":{{\"kind\":{},\"sender\":\"0x{}\",\"blockNumber\":{},\"timestamp\":{},\"requestId\":{id},\"baseFeeL1\":{}}},\"l2Msg\":\"{}\"}},\"delayedMessagesRead\":{}}},\"blockHash\":\"0x{}\",\"signatureV2\":\"{}\",\"blockMetadata\":\"{}\"}}",
            m.seq, m.kind, hex(&m.poster), m.l1_block, m.timestamp, m.l1_base_fee, b64(m.l2msg), m.delayed_read, hex(&m.block_hash.unwrap()), b64(sig), b64(m.metadata)
        )
    }

    /// The signature covers a message's bytes and not where its fields part: the same bytes said with other borders keep
    /// the block's number and hash, and tell nothing else.
    #[test]
    fn a_message_said_with_other_borders_tells_only_its_block() {
        use secp256k1::{Message, Secp256k1, SecretKey};
        let key = SecretKey::from_slice(&[0x33; 32]).unwrap();
        let chain = Chain { signer: crate::keep::address_of(&key), ..CHAINS[0].clone() };
        let now = 1_797_900_000u64;
        let tx = |data: &[u8]| {
            let (mut f, mut t) = (Vec::new(), vec![0x02]);
            (0..7).for_each(|_| rlp::put_num(5, &mut f));
            rlp::put_bytes(data, &mut f);
            rlp::put_list(&f, &mut t);
            t
        };
        // the attacker's data: a whole message's fields, with a transaction nobody ever sent
        let false_tx = tx(&[b'x'; 60]);
        let inner = [&900u64.to_be_bytes()[..], &[3], &SEQUENCER, &70u64.to_be_bytes(), &(now + 3).to_be_bytes(), &[SIGNED], &false_tx].concat();
        let own = tx(&inner);
        let l2 = [&[BATCH][..], &((own.len() + 1) as u64).to_be_bytes(), &[SIGNED], &own].concat();
        let m = FeedMessage { seq: 9, block_hash: Some([0xab; 32]), metadata: &[0, 0], delayed_read: 900, kind: 3, poster: SEQUENCER, l1_block: 77, timestamp: now, request_id: None, l1_base_fee: 0, l2msg: &l2 };
        let sign = |m: &FeedMessage| {
            let (rec, sig) = Secp256k1::signing_only().sign_ecdsa_recoverable(&Message::from_digest(m.signature_hash(chain.id)), &key).serialize_compact();
            [&sig[..], &[rec.to_i32() as u8]].concat()
        };
        let sig = sign(&m);
        let hear = |m: &FeedMessage, sig: &[u8]| read(&Val::parse(written(m, sig).as_bytes()).unwrap().0, &chain, 7);
        let bare = Said { number: 9 + chain.genesis, hash: [0xab; 32], parent: None, state_root: None, header: None, time: 0, l1_block: 0, heard: 7, txs: vec![] };
        assert_eq!(hear(&m, &sig), Heard::Block(Said { time: now, l1_block: 77, txs: vec![own.clone()], ..bare.clone() }));
        // everything that was signed after the hash, cut anew from each byte on: with as much of it called metadata
        let signed = [&m.metadata[..], &900u64.to_be_bytes(), &[3], &SEQUENCER, &77u64.to_be_bytes(), &now.to_be_bytes(), &l2].concat();
        let u64_at = |i: usize| u64::from_be_bytes(signed[i..i + 8].try_into().unwrap());
        let mut as_cut = 0;
        for i in (0..signed.len() - 80).filter(|i| *i != m.metadata.len()) {
            let cut = |id: usize, fee: usize| FeedMessage {
                metadata: &signed[..i],
                delayed_read: u64_at(i),
                kind: signed[i + 8],
                poster: signed[i + 9..i + 29].try_into().unwrap(),
                l1_block: u64_at(i + 29),
                timestamp: u64_at(i + 37),
                request_id: (id > 0).then(|| signed[i + 45..i + 77].try_into().unwrap()),
                l1_base_fee: signed[i + 45 + id..][..fee].iter().fold(0, |n, b| n << 8 | *b as u128),
                l2msg: &signed[i + 45 + id + fee..],
                ..FeedMessage { seq: m.seq, block_hash: m.block_hash, ..Default::default() }
            };
            for c in [cut(0, 0), cut(0, 3), cut(32, 0), cut(32, 3)] {
                match hear(&c, &sig) {
                    Heard::Odd(b) => assert_eq!(b, bare, "cut at {i}"),
                    // (a fee that begins with zeros is another message)
                    Heard::NotTheirs => assert!(c.l1_base_fee < 1 << 16, "cut at {i}"),
                    x => panic!("cut at {i}: {x:?}"),
                }
                as_cut += (c.signature_hash(chain.id) == m.signature_hash(chain.id) && c.kind == 3 && own_txs(c.l2msg) == Some(vec![false_tx.clone()])) as u32;
            }
        }
        assert_eq!(as_cut, 1, "one of the cuts is the attacker's");
        // and with the true borders but the last: a byte of the message called the fee
        let c = FeedMessage { l1_base_fee: 3, l2msg: &l2[1..], ..m };
        assert_eq!(hear(&c, &sig), Heard::Odd(bare.clone()));
        // one sent through Ethereum: a block, whose transactions and time are not told. (Nor is a signed transaction that anybody sent
        // that way: whether it ran is not signed by anybody, and it may be in a block already)
        let id = shard_state::bal::word(&899u64.to_be_bytes());
        let m = FeedMessage { kind: 9, poster: [7; 20], timestamp: now - 900, request_id: Some(id), l1_base_fee: 1 << 30, seq: 9, block_hash: Some([0xab; 32]), metadata: &[0, 0], delayed_read: 900, l1_block: 70, l2msg: &inner };
        assert_eq!(hear(&m, &sign(&m)), Heard::Block(Said { l1_block: 70, ..bare.clone() }));
        let l2msg = &[&[SIGNED][..], &own].concat();
        let signed = FeedMessage { kind: 3, l2msg, ..m };
        assert_eq!(hear(&signed, &sign(&signed)), Heard::Block(Said { l1_block: 70, ..bare.clone() }));
        let m = FeedMessage { delayed_read: 901, ..m };
        assert!(matches!(hear(&m, &sign(&m)), Heard::Odd(_)));
    }

    #[test]
    fn arboss_words_are_where_its_state_has_them() {
        // (each slot read on both chains on 2026-12-22, the first equal to the next header's base fee in 20 blocks of 20)
        assert_eq!(hex(&arbos_slot(NEXT_BASE_FEE)), "e54de2a4cdacc0a0059d2b6e16348103df8c4aff409c31e40ec73d11926c8202");
        assert_eq!(hex(&arbos_slot(BYTES_PRICE)), "a9f6f085d78d1d37c5819e5c16c9e03198bd14e08cd1f6f8191bc6207b9e9707");
        assert_eq!(hex(&arbos_slot(FEATURES)), "efc8dd7022cc6868c21a903d9f02794bd02dbc621457d359f75e9f68bc7b1100");
        assert_eq!(hex(&arbos_top(TIPS)), "15fed0451499512d95f3ec5a41c878b9de55f21878b5b4e190d4667ec709b40b");
    }

    #[test]
    fn a_signers_slot_on_ethereum_is_where_its_state_has_it() {
        // (both read as 1 from Ethereum's state on 2026-12-22)
        let at = |name: &str| hex(&poster_slot(&chain_of(name).unwrap().signer));
        assert_eq!(at("arbitrum"), "a10aa54071443520884ed767b0684edf43acec528b7da83ab38ce60126562660");
        assert_eq!(at("robinhood"), "d89986db8de948a4d23da9fd6fa217aa05166251f666d5d2bb345eefd323354b");
    }

    #[test]
    fn a_batch_is_read_to_its_last_byte_or_not_at_all() {
        let seg = |m: &[u8]| [&(m.len() as u64).to_be_bytes()[..], m].concat();
        let (one, two) = (seg(&[SIGNED, 0xc2, 1, 2]), seg(&[SIGNED, 0x02, 0xc1, 3]));
        let all = [&[BATCH][..], &one, &two].concat();
        assert_eq!(own_txs(&all), Some(vec![vec![0xc2, 1, 2], vec![0x02, 0xc1, 3]]));
        assert_eq!((own_txs(&[BATCH]), own_txs(&[SIGNED, 0xc0])), (Some(vec![]), Some(vec![vec![0xc0]])));
        // a byte short, a byte more, a message in a message, a thing of another kind, a transaction cut or with a tail
        let bad: [Vec<u8>; 7] = [all[..all.len() - 1].to_vec(), [&all[..], &[0]].concat(), [&[BATCH][..], &seg(&all)].concat(), [&[BATCH][..], &seg(&[6])].concat(), vec![SIGNED, 0xc2, 1], vec![SIGNED, 0xc0, 0], vec![]];
        for b in bad {
            assert_eq!(own_txs(&b), None, "{b:?}");
        }
        let mut mix = [0u8; 32];
        mix[8..16].copy_from_slice(&26_688_700u64.to_be_bytes());
        mix[16..24].copy_from_slice(&61u64.to_be_bytes());
        assert_eq!(l1_block_of(&mix), (26_688_700, 61));
    }
}
