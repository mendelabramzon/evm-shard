//! An OP Stack chain's blocks as its sequencer gossips them to the chain's network (Base, OP Mainnet, Unichain, Ink,
//! World Chain): heard as a listen-only peer of it, each signed by the sequencer's key.
//!
//! What is signed is the whole block: its transactions, its hash, and the root of the state after it. So nothing more
//! is needed to hold a proof to it, whoever gives the proof. And the key itself is on Ethereum: a slot of the chain's
//! `SystemConfig` contract there ([`SIGNER_SLOT`]), which a node that holds a part of Ethereum proves
//! (`evm-shard run --contract SYSTEMCONFIG`): the keys below are those slots' values on 2026-12-22.
//!
//! The network's nodes are found by node discovery v5 from the chain's bootstrap nodes; a few are held at once, and
//! a block is taken from whoever brings it first. Dialled only: nothing has to be opened.

use crate::heads::{Heads, Said};
use shard_opp2p::discv5::{self, Entries};
use shard_opp2p::peer::{self, End, Me, Sink};
use shard_opp2p::{block, wire};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Chain {
    pub id: u64,
    pub name: &'static str,
    /// The key its blocks are signed with, and the contract on Ethereum whose slot says so.
    pub signer: [u8; 20],
    pub config: &'static str,
    pub rpc: &'static str,
    pub send: &'static str,
}

/// Where a `SystemConfig` keeps the signer: Keccak-256 of "systemconfig.unsafeblocksigner".
pub const SIGNER_SLOT: &str = "0x65a7ed542fb37fe237fdfbdd70b31598523fe5b32879e307bae27a0bd9581c08";

pub const CHAINS: [Chain; 5] = [
    Chain {
        id: 8453,
        name: "base",
        signer: [0xaf, 0x6e, 0x19, 0xbe, 0x0f, 0x9c, 0xe7, 0xf8, 0xaf, 0xd4, 0x9a, 0x18, 0x24, 0x85, 0x10, 0x23, 0xa8, 0x24, 0x9e, 0x8a],
        config: "0x73a79Fab69143498Ed3712e519A88a918e1f4072",
        rpc: "https://mainnet.base.org",
        send: "https://mainnet-sequencer.base.org",
    },
    Chain {
        id: 10,
        name: "optimism",
        signer: [0xaa, 0xaa, 0x45, 0xd9, 0x54, 0x9e, 0xda, 0x09, 0xe7, 0x09, 0x37, 0x01, 0x35, 0x20, 0x21, 0x43, 0x82, 0xff, 0xc4, 0xa2],
        config: "0x229047fed2591dbec1eF1118d64F7aF3dB9EB290",
        rpc: "https://mainnet.optimism.io",
        send: "https://mainnet-sequencer.optimism.io",
    },
    Chain {
        id: 130,
        name: "unichain",
        signer: [0xfa, 0xac, 0xa0, 0xa1, 0x0e, 0x4a, 0x23, 0xc5, 0xe0, 0x14, 0x85, 0xde, 0x07, 0x76, 0x75, 0x47, 0xd4, 0xd8, 0x05, 0x6d],
        config: "0xc407398d063f942feBbcC6F80a156b47F3f1BDA6",
        rpc: "https://mainnet.unichain.org",
        send: "https://mainnet-sequencer.unichain.org",
    },
    Chain {
        id: 57073,
        name: "ink",
        signer: [0x7b, 0x32, 0x22, 0x82, 0xdf, 0x45, 0xe5, 0x37, 0xe5, 0xde, 0x76, 0xd6, 0x0e, 0x14, 0x32, 0xdb, 0x3c, 0xf3, 0xf8, 0xe1],
        config: "0x62C0a111929fA32ceC2F76aDba54C16aFb6E8364",
        rpc: "https://rpc-gel.inkonchain.com",
        send: "https://rpc-gel.inkonchain.com",
    },
    Chain {
        id: 480,
        name: "world",
        signer: [0x22, 0x70, 0xd6, 0xec, 0x8e, 0x76, 0x0d, 0xaa, 0x31, 0x7d, 0xd9, 0x78, 0xcf, 0xb9, 0x8c, 0x8f, 0x14, 0x4b, 0x1f, 0x3a],
        config: "0x6ab0777fD0e609CE58F939a7F70Fe41F5Aa6300A",
        rpc: "https://worldchain-mainnet.g.alchemy.com/public",
        send: "https://worldchain-mainnet-sequencer.g.alchemy.com",
    },
];

/// The bootstrap nodes of the OP Stack's own discovery network, which every chain above is found through.
const BOOT: [&str; 5] = [
    "enr:-J24QNz9lbrKbN4iSmmjtnr7SjUMk4zB7f1krHZcTZx-JRKZd0kA2gjufUROD6T3sOWDVDnFJRvqBBo62zuF-hYCohOGAYiOoEyEgmlkgnY0gmlwhAPniryHb3BzdGFja4OFQgCJc2VjcDI1NmsxoQKNVFlCxh_B-716tTs-h1vMzZkSs1FTu_OYTNjgufplG4N0Y3CCJAaDdWRwgiQG",
    "enr:-J24QH-f1wt99sfpHy4c0QJM-NfmsIfmlLAMMcgZCUEgKG_BBYFc6FwYgaMJMQN5dsRBJApIok0jFn-9CS842lGpLmqGAYiOoDRAgmlkgnY0gmlwhLhIgb2Hb3BzdGFja4OFQgCJc2VjcDI1NmsxoQJ9FTIv8B9myn1MWaC_2lJ-sMoeCDkusCsk4BYHjjCq04N0Y3CCJAaDdWRwgiQG",
    "enr:-J24QDXyyxvQYsd0yfsN0cRr1lZ1N11zGTplMNlW4xNEc7LkPXh0NAJ9iSOVdRO95GPYAIc6xmyoCCG6_0JxdL3a0zaGAYiOoAjFgmlkgnY0gmlwhAPckbGHb3BzdGFja4OFQgCJc2VjcDI1NmsxoQJwoS7tzwxqXSyFL7g0JM-KWVbgvjfB8JA__T7yY_cYboN0Y3CCJAaDdWRwgiQG",
    "enr:-J24QHmGyBwUZXIcsGYMaUqGGSl4CFdx9Tozu-vQCn5bHIQbR7On7dZbU61vYvfrJr30t0iahSqhc64J46MnUO2JvQaGAYiOoCKKgmlkgnY0gmlwhAPnCzSHb3BzdGFja4OFQgCJc2VjcDI1NmsxoQINc4fSijfbNIiGhcgvwjsjxVFJHUstK9L1T8OTKUjgloN0Y3CCJAaDdWRwgiQG",
    "enr:-J24QG3ypT4xSu0gjb5PABCmVxZqBjVw9ca7pvsI8jl4KATYAnxBmfkaIuEqy9sKvDHKuNCsy57WwK9wTt2aQgcaDDyGAYiOoGAXgmlkgnY0gmlwhDbGmZaHb3BzdGFja4OFQgCJc2VjcDI1NmsxoQIeAK_--tcLEiu7HvoUlbV52MspE0uCocsx1f_rYvRenIN0Y3CCJAaDdWRwgiQG",
];

const MAX_MSG: usize = 10 << 20;
/// A peer that brings no block of the present for so long holds its place for nothing.
const NO_NEWS: Duration = Duration::from_secs(20);
/// Messages of one peer that are not the sequencer's, at the most; and places of peers at one address (keys cost nothing,
/// addresses do).
const NOT_THEIRS: u32 = 8;
const OF_ONE: usize = 2;
/// A node that was not to be reached, or sent this one away, so many times one after another (within some three hours; within
/// minutes while nobody brings blocks) is forgotten, until it is found again. But not while nobody brings blocks and so few are
/// known: it may be this machine's own line that is down, and all would go with it.
const TRIES: u32 = 8;
const ENOUGH: usize = 200;
/// Nodes that are known at the most, and of one address (or one that names a thousand keys would leave no room for others).
const MOST: usize = 1000;
const MOST_OF_ONE: usize = 8;
/// Sessions that are too few to rest on.
const FEW: usize = 3;
/// How soon the same address is dialled again while nobody brings blocks.
const HURRY: Duration = Duration::from_secs(30);
/// A session that lasted longer than this was one.
const KEPT: Duration = Duration::from_secs(120);

pub fn chain_of(id_or_name: &str) -> Option<Chain> {
    CHAINS.iter().find(|c| c.name == id_or_name || c.id.to_string() == id_or_name).cloned()
}

/// Messages told once, whichever peer brought them first.
#[derive(Default)]
struct Seen {
    ids: HashSet<[u8; 20]>,
    order: VecDeque<[u8; 20]>,
    /// Those of the last that were the sequencer's and of the present, each with when it first came.
    good: VecDeque<([u8; 20], Instant)>,
}

impl Seen {
    fn is_news(&self, id: &[u8; 20]) -> bool {
        self.good.iter().any(|(g, t)| g == id && t.elapsed() < NO_NEWS)
    }

    /// Whether nobody has brought a block for a while.
    fn quiet(&self) -> bool {
        self.good.back().is_none_or(|(_, t)| t.elapsed() > NO_NEWS)
    }
}

/// The nodes found that no session is with now, and at which addresses there is one.
#[derive(Default)]
struct Nodes {
    known: HashSet<[u8; 33]>,
    /// Each with when it may be dialled again, and how often it did not hold.
    queue: VecDeque<(discv5::Record, Instant, u32)>,
    taken: Vec<Ipv4Addr>,
    /// When each address last had its turn.
    turns: HashMap<Ipv4Addr, Instant>,
}

impl Nodes {
    /// Those that are new, taken in; how many.
    fn found(&mut self, all: Vec<discv5::Record>, now: Instant) -> usize {
        let before = self.known.len();
        for r in all.into_iter().filter(|r| r.ip.is_some() && r.tcp.is_some()) {
            let of_it = self.queue.iter().map(|q| q.0.ip).chain(self.taken.iter().map(|t| Some(*t))).filter(|ip| *ip == r.ip).count();
            let room = self.known.len() < MOST && of_it < MOST_OF_ONE;
            if room && self.known.insert(r.key.serialize()) {
                self.queue.push_back((r, now, 0));
            }
        }
        self.known.len() - before
    }

    /// The next to dial: of those whose time has come, at an address that has not its places yet, one at the address whose
    /// last turn was the longest ago; where there was none, since when it might be dialled. (While nobody brings blocks,
    /// `quiet`, no rest that was given before is longer than `HURRY` from the last turn on. An address in a record is only
    /// said: what is counted is who sits there. By turns: who sits at a few and names a hundred keys has no more of them than
    /// others. And one that failed rests the longer for it: were it also put after those that never did, the silent ones,
    /// which fail at nothing, would have all the turns.)
    fn next(&mut self, now: Instant, quiet: bool) -> Option<(discv5::Record, u32)> {
        let free = |r: &discv5::Record| r.ip.is_some_and(|ip| self.taken.iter().filter(|t| **t == ip).count() < OF_ONE);
        let last = |r: &discv5::Record| r.ip.and_then(|ip| self.turns.get(&ip)).copied();
        let may = |r: &discv5::Record, t: Instant| t <= now || quiet && last(r).is_none_or(|l| now >= l + HURRY);
        let i = self.queue.iter().enumerate().filter(|(_, (r, t, _))| may(r, *t) && free(r)).min_by_key(|(_, (r, t, _))| (last(r).unwrap_or(*t), *t))?.0;
        let (r, _, fails) = self.queue.remove(i)?;
        self.taken.extend(r.ip);
        self.turns.extend(r.ip.map(|ip| (ip, now)));
        Some((r, fails))
    }

    /// Its session is over: it may be dialled again after `rest`, or is forgotten.
    fn over(&mut self, r: discv5::Record, now: Instant, rest: Duration, fails: u32, quiet: bool) {
        if let Some(i) = self.taken.iter().position(|t| Some(*t) == r.ip) {
            self.taken.swap_remove(i);
        }
        if fails < TRIES || quiet && self.known.len() <= ENOUGH {
            self.queue.push_back((r, now + rest, fails));
        } else {
            self.known.remove(&r.key.serialize());
            if let Some(ip) = r.ip.filter(|ip| !self.queue.iter().any(|q| q.0.ip == Some(*ip))) {
                self.turns.remove(&ip);
            }
        }
    }
}

/// When a node may be dialled again whose session ended so, after so long, and how often it has not held then.
fn again(end: &End, lasted: Duration, quiet: bool, fails: u32) -> (Duration, u32) {
    let held = lasted > KEPT;
    // (one that is full is there, whatever it was before: it rests, and is not forgotten)
    let fails = if matches!(end, End::GoAway) { fails.min(TRIES / 2) } else { fails };
    match end {
        // (where nobody brings blocks, that this one brought none is not held against it)
        End::Idle if quiet => (Duration::from_secs(10), if held { 0 } else { fails }),
        // (nor that it was full: the next place there may be the one. And one that was not to be reached is tried again soon: it
        // may be this machine's own line that was down)
        End::GoAway if quiet && !held => (HURRY, 0),
        End::Io(_) | End::Silent if quiet && !held => (HURRY, fails.saturating_add(1)),
        End::Idle => (Duration::from_secs(60 << fails.min(6)), fails + 1),
        _ if held => (Duration::from_secs(10), 0),
        _ => (Duration::from_secs(60 << fails.min(6)), fails + 1),
    }
}

struct Ear {
    chain: Chain,
    seen: Arc<Mutex<Seen>>,
    heads: Arc<Heads>,
    /// Sessions whose peers took the subscription; whether this one's did.
    open: Arc<AtomicUsize>,
    is_open: bool,
    /// Messages of this peer that are not the sequencer's.
    others: u32,
}

/// What a gossiped message says, once it is known to be the sequencer's. None: it does not read. Some(None): signed
/// by another.
pub fn read(topic: &[u8], data: &[u8], chain: &Chain, now: u64) -> Option<Option<Said>> {
    let n = snap::raw::decompress_len(data).ok().filter(|n| *n <= MAX_MSG)?;
    let mut plain = vec![0; n];
    snap::raw::Decoder::new().decompress(data, &mut plain).ok()?;
    let b = block::parse(&plain, block::topic_version(topic)?)?;
    if block::signer(&plain, chain.id) != Some(chain.signer) {
        return Some(None);
    }
    // (whole seconds, or, on Base since Denim, milliseconds)
    let time = if b.timestamp > 100_000_000_000 { b.timestamp / 1000 } else { b.timestamp };
    Some(Some(Said { number: b.number, hash: b.hash, parent: Some(b.parent), state_root: Some(b.state_root), time, l1_block: 0, heard: now, txs: b.txs.iter().map(|t| t.to_vec()).collect() }))
}

impl Sink for Ear {
    fn seen(&mut self, id: &[u8; 20]) -> bool {
        self.seen.lock().unwrap().ids.contains(id)
    }

    fn message(&mut self, _: &[u8; 20], topic: &[u8], data: &[u8]) {
        let now = shard_base::now_ns();
        let id = wire::op_msg_id(data, MAX_MSG);
        {
            let mut g = self.seen.lock().unwrap();
            if !g.ids.insert(id) {
                return;
            }
            g.order.push_back(id);
            if g.order.len() > 20_000 {
                let old = g.order.pop_front().unwrap();
                g.ids.remove(&old);
            }
        }
        match read(topic, data, &self.chain, now) {
            Some(Some(b)) => {
                if self.heads.signed(b, false) {
                    let mut g = self.seen.lock().unwrap();
                    g.good.push_back((id, Instant::now()));
                    if g.good.len() > 256 {
                        g.good.pop_front();
                    }
                }
                return;
            }
            Some(None) => self.heads.tally(|t| t.not_theirs += 1),
            None => self.heads.tally(|t| t.not_read += 1),
        }
        self.others += 1;
    }

    /// (Whoever says old blocks again, or anything of its own, tells nothing.)
    fn news(&mut self, id: &[u8; 20]) -> bool {
        self.seen.lock().unwrap().is_news(id)
    }

    fn enough(&self) -> bool {
        self.others > NOT_THEIRS
    }

    fn ready(&mut self) {
        self.heads.tally(|t| t.connects += 1);
        self.open.fetch_add(1, Relaxed);
        self.is_open = true;
    }
}

impl Drop for Ear {
    fn drop(&mut self) {
        self.open.fetch_sub(self.is_open as usize, Relaxed);
    }
}

/// After how many seconds nodes are looked for again: at once, and then less and less soon (`pause`), while nobody brings
/// blocks (four of five nodes are full, and of the others some have nothing to tell: who does is mostly met late); soon while
/// the sessions are so few that the loss of one or two ends the hearing; in a while as long as they are short.
fn search_after(quiet: bool, open: usize, want: usize, pause: u64) -> Option<u64> {
    match open {
        _ if quiet => Some(pause),
        0..FEW if open < want => Some(30),
        _ => (open < want).then_some(300),
    }
}

/// Listens for as long as the process runs, `want` sessions at once, each block said to `heads`.
pub fn listen(chain: Chain, want: usize, heads: Arc<Heads>, stop: &'static AtomicBool) {
    let boot: Vec<(SocketAddrV4, secp256k1::PublicKey)> = BOOT
        .iter()
        .filter_map(|e| {
            let mut raw = Vec::new();
            shard_base::b64::decode(&e.as_bytes()[4..], &mut raw).then_some(())?;
            let r = discv5::read_record(&raw)?;
            Some((SocketAddrV4::new(r.ip?, r.udp?), r.key))
        })
        .collect();
    let key = shard_p2p::ecies::new_key();
    let dht = discv5::Node::start(key, SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0), Entries::default()).unwrap_or_else(|e| crate::die(&format!("discovery's socket: {e}")));
    let topics: Vec<String> = (0..=7).map(|v| format!("/optimism/{}/{v}/blocks", chain.id)).collect();
    let nodes: Arc<Mutex<Nodes>> = Arc::default();
    let live = Arc::new(AtomicUsize::new(0));
    let seen: Arc<Mutex<Seen>> = Arc::default();
    {
        let (nodes, live, seen, id) = (nodes.clone(), live.clone(), seen.clone(), chain.id);
        std::thread::spawn(move || {
            let mut pause = 2;
            while !stop.load(Relaxed) {
                let t = Instant::now();
                let all = discv5::crawl(&dht, &boot, 4 * want + 16, 400, &|r| r.opstack.is_some_and(|(c, _)| c == id));
                let (fresh, known) = {
                    let mut g = nodes.lock().unwrap();
                    (g.found(all, Instant::now()), g.known.len())
                };
                println!("discovery: {fresh} new nodes of chain {id} ({known} known) in {:.1} s", t.elapsed().as_secs_f64());
                let t = Instant::now();
                loop {
                    std::thread::sleep(Duration::from_secs(1));
                    let quiet = seen.lock().unwrap().quiet();
                    if search_after(quiet, live.load(Relaxed), want, pause).is_some_and(|s| t.elapsed() >= Duration::from_secs(s)) {
                        pause = if quiet { (2 * pause).min(30) } else { 2 };
                        break;
                    }
                }
            }
        });
    }
    let ends: Arc<Mutex<BTreeMap<String, u32>>> = Arc::default();
    {
        // how sessions ended, now and then: most nodes are full and say so by hanging up
        let (ends, live) = (ends.clone(), live.clone());
        std::thread::spawn(move || {
            while !stop.load(Relaxed) {
                std::thread::sleep(Duration::from_secs(30));
                let all: Vec<String> = ends.lock().unwrap().iter().map(|(w, n)| format!("{w} {n}")).collect();
                println!("gossip: {} sessions open; ended so far: {}", live.load(Relaxed), all.join(", "));
            }
        });
    }
    for _ in 0..want {
        let (chain, seen, heads, nodes, live, topics, ends) = (chain.clone(), seen.clone(), heads.clone(), nodes.clone(), live.clone(), topics.clone(), ends.clone());
        std::thread::spawn(move || loop {
            let quiet = seen.lock().unwrap().quiet();
            let next = nodes.lock().unwrap().next(Instant::now(), quiet);
            let Some((r, fails)) = next else {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            };
            let (Some(ip), Some(tcp)) = (r.ip, r.tcp) else { continue };
            let me = Me::op(&key, "listener", &topics, MAX_MSG, NO_NEWS);
            let mut ear = Ear { chain: chain.clone(), seen: seen.clone(), heads: heads.clone(), open: live.clone(), is_open: false, others: 0 };
            let t = Instant::now();
            let end = peer::run(SocketAddr::V4(SocketAddrV4::new(ip, tcp)), Some(&r.key), &me, None, &mut ear);
            drop(ear);
            *ends.lock().unwrap().entry(format!("{end:?}")).or_default() += 1;
            let quiet = seen.lock().unwrap().quiet();
            let (rest, fails) = again(&end, t.elapsed(), quiet, fails);
            nodes.lock().unwrap().over(r, Instant::now(), rest, fails, quiet);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use secp256k1::{Message, Secp256k1, SecretKey};
    use shard_base::keccak::keccak256;

    /// Keys cost nothing and an address in a record is only said: who names an address first does not keep others from it,
    /// and what is counted is who sits there.
    #[test]
    fn an_address_has_two_places_and_any_number_of_records() {
        let record = |key: u8, ip: u8| discv5::Record {
            key: secp256k1::PublicKey::from_secret_key(&Secp256k1::new(), &SecretKey::from_slice(&[key; 32]).unwrap()),
            ip: Some(Ipv4Addr::new(9, 9, 9, ip)),
            tcp: Some(1),
            udp: Some(1),
            opstack: None,
            eth: None,
            eth2: None,
            cgc: None,
            seq: 1,
        };
        let (mut n, t) = (Nodes::default(), Instant::now());
        assert_eq!(n.found(vec![record(1, 1), record(2, 1), record(3, 1), record(4, 2), record(1, 1)], t), 4);
        let next = |n: &mut Nodes, s: u64| n.next(t + Duration::from_secs(s), false);
        let of = |r: &Option<(discv5::Record, u32)>| r.as_ref().map(|r| (r.0.key.serialize(), r.1));
        let key = |k: u8, fails: u32| Some((record(k, 1).key.serialize(), fails));
        let (a, b, c) = (next(&mut n, 0), next(&mut n, 0), next(&mut n, 0));
        assert_eq!((of(&a), of(&b), of(&c), of(&next(&mut n, 0))), (key(1, 0), key(2, 0), key(4, 0), None), "the third of one address waits");
        // one of the two ends: the third, which has waited longer, is dialled before it
        n.over(a.unwrap().0, t, Duration::ZERO, 1, false);
        let third = next(&mut n, 1);
        assert_eq!((of(&third), of(&next(&mut n, 1))), (key(3, 0), None));
        n.over(b.unwrap().0, t, Duration::from_secs(60), 1, false);
        assert_eq!((of(&next(&mut n, 1)), of(&next(&mut n, 90))), (key(1, 1), None));
        // one that failed too often is forgotten, and taken in when it is found again
        n.over(third.unwrap().0, t, Duration::ZERO, TRIES, false);
        assert_eq!((n.found(vec![record(3, 1), record(4, 2)], t), n.known.len()), (1, 4));
        // those that take the session and say nothing (no fault of theirs while nobody brings blocks) do not keep one that
        // was full once from its turn, however many keys they name at their few addresses
        let mut n = Nodes::default();
        n.found(vec![record(1, 1)], t);
        let full = next(&mut n, 0).unwrap().0;
        n.over(full, t, Duration::from_secs(60), 1, false);
        let mut turns = Vec::new();
        for s in 1..=120u64 {
            // two addresses, each with a new key every other second
            n.found(vec![record(10 + s as u8, 2 + (s % 2) as u8)], t + Duration::from_secs(s));
            let (r, fails) = next(&mut n, s).unwrap();
            turns.push(r.ip.unwrap().octets()[3]);
            let rest = if r.ip == Some(Ipv4Addr::new(9, 9, 9, 1)) { 20 } else { 10 };
            n.over(r, t + Duration::from_secs(s), Duration::from_secs(rest), fails, false);
        }
        assert!(turns[..59].iter().all(|x| *x != 1) && turns[59..].iter().filter(|x| **x == 1).count() >= 3, "{turns:?}");
        // after a break of this machine's own line everybody may be at rest for long: while nobody brings blocks each has its
        // turn again half a minute after the last
        let mut n = Nodes::default();
        n.found(vec![record(1, 1), record(2, 2)], t);
        for _ in 0..2 {
            let r = next(&mut n, 0).unwrap().0;
            n.over(r, t, Duration::from_secs(3600), 6, false);
        }
        assert_eq!([(29, true), (30, false)].map(|(s, quiet)| n.next(t + Duration::from_secs(s), quiet).is_some()), [false, false]);
        let turns: Vec<_> = (0..3).map(|_| n.next(t + HURRY, true).map(|r| (r.0.ip.unwrap().octets()[3], r.1))).collect();
        assert_eq!(turns, [Some((1, 6)), Some((2, 6)), None]);
        // (an address of which nobody is known any more is forgotten)
        let mut n = Nodes::default();
        n.found(vec![record(1, 1), record(2, 1)], t);
        for left in [1, 0] {
            let r = next(&mut n, 0).unwrap().0;
            n.over(r, t, Duration::ZERO, TRIES, false);
            assert_eq!(n.turns.len(), left);
        }
        // while nobody brings blocks the few that are known stay; of many those go that never answer; and there is an end to it
        let mut n = Nodes::default();
        let many = |from: u32, to: u32| (from..to).map(|i| discv5::Record { key: secp256k1::PublicKey::from_secret_key(&Secp256k1::new(), &SecretKey::from_slice(&[&[1; 28][..], &(i + 1).to_be_bytes()].concat()).unwrap()), ip: Some(Ipv4Addr::from(0x0b00_0000 + i)), ..record(1, 1) }).collect::<Vec<_>>();
        n.found(many(0, 200), t);
        let fail = |n: &mut Nodes, quiet: bool| {
            let r = n.next(t, false).unwrap().0;
            n.over(r, t, Duration::from_secs(30), TRIES, quiet);
            n.known.len()
        };
        assert_eq!([fail(&mut n, true), fail(&mut n, false)], [200, 199]);
        assert_eq!((n.found(many(200, 1500), t), n.known.len(), fail(&mut n, true)), (801, MOST, 999));
        // (whoever names many keys at one address is known by some of them)
        let mut n = Nodes::default();
        let at_one: Vec<_> = many(0, 100).into_iter().map(|r| discv5::Record { ip: Some(Ipv4Addr::new(7, 7, 7, 7)), ..r }).collect();
        assert_eq!((n.found(at_one, t), n.found(many(100, 110), t)), (MOST_OF_ONE, 10));
    }

    #[test]
    fn nodes_are_looked_for_the_sooner_the_fewer_there_are() {
        assert_eq!([0, 1, 2, 3, 7, 8].map(|open| search_after(false, open, 8, 2)), [Some(30), Some(30), Some(30), Some(300), Some(300), None]);
        assert_eq!([(0, 2), (8, 16)].map(|(open, pause)| search_after(true, open, 8, pause)), [Some(2), Some(16)], "nothing is heard");
        assert_eq!([0, 1].map(|open| search_after(false, open, 1, 2)), [Some(30), None], "one is all that is wanted");
    }

    /// A node that was full, had nothing to tell or was not to be reached is asked again soon only while nobody brings blocks.
    #[test]
    fn a_full_node_is_asked_again_soon_only_while_nothing_is_heard() {
        let secs = |end: End, lasted: u64, quiet: bool, fails: u32| {
            let (rest, fails) = again(&end, Duration::from_secs(lasted), quiet, fails);
            (rest.as_secs(), fails)
        };
        assert_eq!([0, 1, 2, 9].map(|f| secs(End::GoAway, 1, false, f)), [(60, 1), (120, 2), (240, 3), (960, 5)]);
        assert_eq!([0, 5].map(|f| secs(End::GoAway, 1, true, f)), [(30, 0), (30, 0)]);
        assert_eq!((secs(End::Idle, 20, true, 3), secs(End::Idle, 600, true, 3), secs(End::Idle, 600, false, 3)), ((10, 3), (10, 0), (480, 4)));
        let io = || End::Io("timed out".into());
        assert_eq!((secs(io(), 5, true, 2), secs(io(), 5, false, 2), secs(io(), 600, false, 4)), ((30, 3), (240, 3), (10, 0)));
        assert_eq!(secs(End::Refused("another identity".into()), 1, true, 2), (240, 3), "that does not pass");
        assert_eq!(secs(End::GoAway, 600, true, 4), (10, 0), "it held");
    }

    /// A block signed here, gossiped, read back: with its state root; another key's, or one byte changed, is not taken.
    #[test]
    fn a_block_is_taken_only_as_the_sequencer_signed_it() {
        let key = SecretKey::from_slice(&[0x21; 32]).unwrap();
        let chain = Chain { signer: crate::keep::address_of(&key), ..chain_of("base").unwrap() };
        let mut p = vec![0u8; 560];
        p[52..84].copy_from_slice(&[0xaa; 32]);
        p[404..412].copy_from_slice(&77u64.to_le_bytes());
        p[428..436].copy_from_slice(&1_797_900_000_200u64.to_le_bytes());
        for (at, v) in [(436, 560u32), (504, 560), (508, 560 + 4 + 3)] {
            p[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        p[472..504].copy_from_slice(&[0xbb; 32]);
        p.extend(4u32.to_le_bytes());
        p.extend([0xc0, 1, 2]);
        let body = [&[5u8; 32][..], &p].concat();
        let mut m = [0u8; 96];
        m[56..64].copy_from_slice(&chain.id.to_be_bytes());
        m[64..].copy_from_slice(&keccak256(&body));
        let (rec, sig) = Secp256k1::signing_only().sign_ecdsa_recoverable(&Message::from_digest(keccak256(&m)), &key).serialize_compact();
        let plain = [&sig[..], &[rec.to_i32() as u8], &body].concat();
        let pack = |b: &[u8]| snap::raw::Encoder::new().compress_vec(b).unwrap();
        let topic = b"/optimism/8453/3/blocks";
        let s = read(topic, &pack(&plain), &chain, 9).unwrap().unwrap();
        assert_eq!((s.number, s.hash, s.state_root, s.time, s.heard, s.txs), (77, [0xbb; 32], Some([0xaa; 32]), 1_797_900_000, 9, vec![vec![0xc0, 1, 2]]));
        assert_eq!(read(topic, &pack(&plain), &chain_of("base").unwrap(), 9), Some(None), "of the chain's own key: not this");
        // a peer keeps its place for blocks of the present alone: this one is old
        let mut ear = Ear { chain: chain.clone(), seen: Arc::default(), heads: Arc::default(), open: Arc::default(), is_open: false, others: 0 };
        let id = |data: &[u8]| wire::op_msg_id(data, MAX_MSG);
        let old = pack(&plain);
        ear.message(&id(&old), topic, &old);
        assert!(ear.seen(&id(&old)) && !ear.news(&id(&old)) && ear.seen.lock().unwrap().quiet() && ear.heads.newest().is_none());
        for i in 0..=NOT_THEIRS {
            assert!(!ear.enough());
            ear.message(&id(&[i as u8]), topic, &[i as u8]);
        }
        assert!(ear.enough() && ear.heads.told().untimely == 1);
        let mut other = plain.clone();
        other[65 + 32 + 60] ^= 1; // (a byte of the state root)
        assert_eq!(read(topic, &pack(&other), &chain, 9), Some(None));
        assert_eq!((read(topic, &plain, &chain, 9), read(b"/x", &pack(&plain), &chain, 9)), (None, None));
    }
}
