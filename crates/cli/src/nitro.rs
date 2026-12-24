//! A Nitro chain's blocks as its sequencer says them (Arbitrum One, Robinhood Chain, any Orbit chain with a feed).
//!
//! The sequencer orders every transaction and broadcasts a message a block over a public WebSocket, before any node
//! has run the block and before any batch of it is on Ethereum. A message carries the block's transactions, the hash
//! of the block the sequencer made of them, and the sequencer's signature over all of it. Two things follow for a
//! node of a part: the message is the newest word there is of the chain, and its hash, signed, is what every proof
//! can be held to -- whoever gives the proof.
//!
//! The chain has no network of peers that serves state: what the feed does not say (the state itself) is asked of a
//! JSON-RPC and proved ([`crate::far`]).
//!
//! `FeedMessage` and `signer_of` are cochain's (crates/evm/src/arb.rs at 815eec8), copied so that evm-shard builds
//! alone.

use crate::heads::{Heads, Said};
use crate::hex::hex;
use crate::ws::{Msg, Ws};
use shard_base::json::Val;
use shard_base::keccak::keccak256;
use shard_base::{b64, rlp};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A chain with a sequencer feed: where it is heard, the block of its first message, the key that signs.
#[derive(Clone, Debug)]
pub struct Chain {
    pub id: u64,
    pub name: &'static str,
    pub feed: &'static str,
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
        feed: "wss://arb1.arbitrum.io/feed",
        genesis: 22_207_817,
        signer: [0xc1, 0xb6, 0x34, 0x85, 0x3c, 0xb3, 0x33, 0xd3, 0xad, 0x86, 0x63, 0x71, 0x5b, 0x08, 0xf4, 0x1a, 0x3a, 0xec, 0x47, 0xcc],
        inbox: "0x1c479675ad559dc151f6ec7ed3fbf8cee79582b6",
        rpc: "https://arb1.arbitrum.io/rpc",
        send: "https://arb1-sequencer.arbitrum.io/rpc",
    },
    Chain {
        id: 4_663,
        name: "robinhood",
        feed: "wss://feed.mainnet.chain.robinhood.com/",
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
        let said = Said { number: seq + chain.genesis, hash: m.block_hash?, parent: None, state_root: None, time: 0, l1_block: 0, heard: now, txs: Vec::new() };
        Some(match m.own() {
            Some(txs) => Heard::Block(Said { time: m.timestamp, l1_block: m.l1_block, txs, ..said }),
            // (its time is when it was sent: long ago. A signed transaction that took this way -- past a sequencer that would
            // not have it -- runs as it is; what else came is made into transactions by the chain, and not told)
            None if m.sent_through_ethereum() => {
                let txs = if m.kind == 3 { own_txs(m.l2msg).unwrap_or_default() } else { Vec::new() };
                Heard::Block(Said { l1_block: m.l1_block, txs, ..said })
            }
            None => Heard::Odd(said),
        })
    })();
    got.unwrap_or(Heard::NotRead)
}

/// A block of the feed said to `heads`; `next`: the message after the last of which anything was taken. After a break the
/// ones that were missed are asked for, and come however old they are.
fn tell(b: Said, genesis: u64, next: &mut u64, heads: &Heads) {
    let seq = b.number - genesis;
    let missed = *next > 0 && seq >= *next;
    if missed {
        heads.tally(|t| t.gaps += seq - *next);
    }
    if heads.signed(b, missed) {
        *next = (*next).max(seq + 1);
    }
}

/// Listens to the feed for as long as the process runs, each block said to `heads`. After a break it asks for the
/// messages from the one after the last it has: the relay keeps some.
pub fn listen(chain: Chain, url: String, heads: Arc<Heads>, stop: &'static std::sync::atomic::AtomicBool) {
    std::thread::spawn(move || {
        // (`not`: the one of the server's addresses that brought nothing the last time: the next try begins with another)
        let (mut next, mut wait, mut not) = (0u64, 1u64, None);
        while !stop.load(Relaxed) {
            let from = next.to_string();
            let mut headers = vec![("Arbitrum-Feed-Client-Version", "2")];
            if next > 0 {
                headers.push(("Arbitrum-Requested-Sequence-Number", from.as_str()));
            }
            let why = match Ws::connect_deflate(&url, &headers, Duration::from_secs(10), &mut not) {
                Err(e) => format!("no connection: {e}"),
                Ok(mut ws) => {
                    heads.tally(|t| t.connects += 1);
                    let (mut last, mut any) = (Instant::now(), false);
                    let why = loop {
                        if stop.load(Relaxed) {
                            return ws.close();
                        }
                        match ws.recv(Duration::from_secs(1)) {
                            Err(e) => break e.to_string(),
                            Ok(None) if last.elapsed() > Duration::from_secs(20) => break "silent for 20 s".to_string(),
                            Ok(None) | Ok(Some(Msg::Binary(_))) => {}
                            Ok(Some(Msg::Text(text))) => {
                                (last, wait, any) = (Instant::now(), 1, true);
                                let now = shard_base::now_ns();
                                let Some((v, _)) = Val::parse(&text) else {
                                    heads.tally(|t| t.not_read += 1);
                                    continue;
                                };
                                for fm in v.get("messages").map(|m| m.items()).into_iter().flatten() {
                                    let got = read(&fm, &chain, now);
                                    heads.tally(|t| t.odd += matches!(got, Heard::Odd(_)) as u64);
                                    match got {
                                        Heard::Block(b) | Heard::Odd(b) => tell(b, chain.genesis, &mut next, &heads),
                                        Heard::NotTheirs => heads.tally(|t| t.not_theirs += 1),
                                        Heard::NotRead => heads.tally(|t| t.not_read += 1),
                                    }
                                }
                            }
                        }
                    };
                    if !any {
                        not = Some(ws.to());
                    }
                    why
                }
            };
            eprintln!("part: the feed {}: {why}: again in {wait} s", crate::web::shown(&url));
            for _ in 0..wait * 10 {
                if stop.load(Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            wait = (wait * 2).min(10);
        }
    });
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
        let said = |seq: u64, ago: u64| Said { number: 1000 + seq, hash: [seq as u8; 32], parent: None, state_root: None, time: now - ago, l1_block: 0, heard: shard_base::now_ns(), txs: vec![vec![0xc0, seq as u8]] };
        let mut next = 0;
        let mut hear = |seq: u64, ago: u64| {
            tell(said(seq, ago), 1000, &mut next, &heads);
            next
        };
        let newest = || heads.newest().map(|n| n.0);
        // (a relay that begins with old ones: none of them is taken, nor what follows them)
        assert_eq!([hear(50, 900), hear(51, 899), hear(60, 1)], [0, 0, 61]);
        assert_eq!((hear(61, 300), newest()), (62, Some(1060)), "the first after the break");
        assert_eq!([hear(62, 299), hear(64, 298)], [63, 65]);
        assert_eq!((newest(), hear(65, 0), newest()), (Some(1060), 66, Some(1065)));
        assert_eq!(hear(55, 600), 66);
        let t = heads.told();
        assert_eq!((t.gaps, t.untimely, t.turned, t.blocks), (1, 6, 0, 2));
        assert_eq!(heads.since(1050).iter().map(|b| b.number).collect::<Vec<_>>(), [1060, 1065]);
        let block_of = |seq: u8| heads.wait_for(&keccak256(&[0xc0, seq]), Instant::now()).map(|p| p.block);
        assert_eq!([60, 61, 62, 64, 65].map(block_of), [1060, 1061, 1062, 1064, 1065].map(Some));
        assert_eq!([50, 51, 55].map(block_of), [None; 3]);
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
        let bare = Said { number: 9 + chain.genesis, hash: [0xab; 32], parent: None, state_root: None, time: 0, l1_block: 0, heard: 7, txs: vec![] };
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
        // one sent through Ethereum: a block, whose transactions and time are not told
        let id = shard_state::bal::word(&899u64.to_be_bytes());
        let m = FeedMessage { kind: 9, poster: [7; 20], timestamp: now - 900, request_id: Some(id), l1_base_fee: 1 << 30, seq: 9, block_hash: Some([0xab; 32]), metadata: &[0, 0], delayed_read: 900, l1_block: 70, l2msg: &inner };
        assert_eq!(hear(&m, &sign(&m)), Heard::Block(Said { l1_block: 70, ..bare.clone() }));
        // a signed transaction sent that way is told; one that is not signed (its kind: 1) is not
        let (signed, not) = ([&[SIGNED][..], &own].concat(), [&[1][..], &own].concat());
        for (l2msg, txs) in [(&signed, vec![own.clone()]), (&not, vec![])] {
            let m = FeedMessage { kind: 3, l2msg, ..m };
            assert_eq!(hear(&m, &sign(&m)), Heard::Block(Said { l1_block: 70, txs, ..bare.clone() }));
        }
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
