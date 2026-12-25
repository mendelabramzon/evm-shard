//! An OP Stack chain's blocks as its sequencer gossips them to the chain's network (Base, OP Mainnet, Unichain, Ink,
//! World Chain): heard as a peer of it, each signed by the sequencer's key.
//!
//! What is signed is the whole block: its transactions, its hash, and the root of the state after it. So nothing more
//! is needed to hold a proof to it, whoever gives the proof. And the key itself is on Ethereum: a slot of the chain's
//! `SystemConfig` contract there ([`SIGNER_SLOT`]), which a node that holds a part of Ethereum proves
//! (`evm-shard run --contract SYSTEMCONFIG`): the keys below are those slots' values on 2026-12-22.
//!
//! The network's nodes are found by node discovery v5 from the chain's bootstrap nodes; a few are held at once, and
//! a block is taken from whoever brings it first. They are dialled, and nothing has to be opened; where a port is
//! (`--listen`), they call as well, and who then brings blocks is a session like the others ([`crate::callers`]).
//!
//! **What is given back.** A peer of a gossip network is owed the blocks it has not. Whoever has us in his mesh by his own
//! asking gets each block as soon as it is checked to be the sequencer's; the others are told once a second which there are
//! that they have not shown to have, and get what they ask for. What is given is bounded, and nothing that is not signed by
//! the sequencer is ever passed on. (Nobody would drop us for giving nothing: neither op-node nor Base's client scores a
//! peer by what it delivers unless its owner says so. But of the few places for peers there are, we hold some.)

use crate::callers::{self, Call, Door};
use crate::heads::{Heads, Said};
use shard_opp2p::block;
use shard_opp2p::discv5::{self, Entries};
use shard_opp2p::peer::{self, End, Me, Sink};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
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
/// The same of one that called; and the largest message taken of him, packed and unpacked (a block of Base is 18 KB in the
/// mean, and none of 240 taken by chance on 2026-12-24 was over 132 KB; one that is larger comes from those we dialled).
const NOT_THEIRS_CALLED: u32 = 3;
const MAX_CALLED: usize = 2 << 20;
/// Bytes a session may cost before it has brought anything, and beyond that for each byte of the blocks there were meanwhile; and
/// how much of that it can save up (or whoever was quiet for a day could send for a day's worth at once).
const FREE: u64 = 4 << 20;
const FOLD: u64 = 3;
const SAVED: u64 = 16 << 20;
/// So many of the last blocks are known as such: more than there can be of the present.
const BLOCKS: usize = 1024;
/// Blocks are kept to be given for so long (gossipsub's six seconds), so many and so many bytes of them; they are pushed to
/// one that asked for that while they are this fresh; and one is told of them once a second.
const GIVEN: Duration = Duration::from_secs(6);
const GIVEN_MOST: usize = 128;
const GIVEN_BYTES: usize = 16 << 20;
const FRESH: Duration = Duration::from_secs(2);
const TELL_EVERY: Duration = Duration::from_secs(1);
/// So often one block is given so much later than the others: whoever has the blocks himself brings that one meanwhile, and who only
/// says again what he was given does not.
const ONE_EVERY: Duration = Duration::from_secs(4);
const LATER: Duration = Duration::from_secs(1);
/// Bytes given in a second at the most, over all peers (twice that at once): eleven whole streams of Base's blocks.
const PURSE: f64 = 1048576.0;
/// Ids remembered of one peer: which it has, which blocks it was given or told of.
const IDS: usize = 256;
/// How often a session looks for what there is to give.
const TICK: Duration = Duration::from_millis(200);
/// A node that was not to be reached, or sent this one away, so many times one after another (within some three hours; within
/// minutes while nobody brings blocks) is forgotten, until it is found again. But not while nobody brings blocks and so few are
/// known: it may be this machine's own line that is down, and all would go with it.
const TRIES: u32 = 8;
const ENOUGH: usize = 200;
/// The same as a number of failures that is beyond all others: at its address sits another.
const GONE: u32 = u32::MAX;
/// Nodes that are known at the most, and of one address (or one that names a thousand keys would leave no room for others).
const MOST: usize = 1000;
const MOST_OF_ONE: usize = 8;
/// Sessions that are too few to rest on; and so many are always of our own choosing, however many call.
const FEW: usize = 3;
/// How soon the same address is dialled again while nobody brings blocks: a tenth of the time since the last block came, and within
/// these. (At first that may be this machine's own line. A chain that stands still for a day has two hundred nodes that need not
/// be called each half a minute for that.)
const HURRY: (Duration, Duration) = (Duration::from_secs(30), Duration::from_secs(900));
/// So many calls in a row that nobody answered at all, and it is this machine's own line that is down. (Of a hundred calls on Base ten
/// or fifteen end like that.) Nobody is troubled by such calls, and nothing says that the chain stands still.
const NOBODY: u32 = 20;
/// How soon a port that another program has is tried again.
const SHUT: Duration = Duration::from_secs(60);
/// A session that lasted longer than this was one.
pub const KEPT: Duration = Duration::from_secs(120);

pub fn chain_of(id_or_name: &str) -> Option<Chain> {
    CHAINS.iter().find(|c| c.name == id_or_name || c.id.to_string() == id_or_name).cloned()
}

/// Messages told once, whichever peer brought them first; and the blocks they were.
#[derive(Default)]
struct Seen {
    /// Each with the hash of its block and when that first came, if it was the sequencer's word for one of the present.
    ids: HashMap<[u8; 20], Option<([u8; 32], Instant)>>,
    order: VecDeque<[u8; 20]>,
    /// The last of these blocks, each with when it first came.
    blocks: VecDeque<([u8; 32], Instant)>,
    /// The last of these as they came, to be given to others; how many there were, their bytes.
    kept: VecDeque<Kept>,
    count: u64,
    bytes: usize,
}

/// A block that was checked to be the sequencer's: its message's id, topic and data, when it came, and its number among them.
struct Kept {
    block: [u8; 32],
    id: [u8; 20],
    topic: Vec<u8>,
    data: Vec<u8>,
    at: Instant,
    n: u64,
}

impl Seen {
    /// This message is the sequencer's word for a block of the present. Whether it is the first of that block: a signature can be
    /// written in four ways, and one block go under several topics, each time with an id of its own. It is one block all the
    /// same, or a stranger could make two dozen of each. `usual`: it is written as the network writes it, and so it is given to
    /// others.
    fn keep(&mut self, id: [u8; 20], block: [u8; 32], topic: &[u8], data: &[u8], usual: bool, now: Instant) -> bool {
        let came = self.blocks.iter().rev().find(|b| b.0 == block).map(|b| b.1);
        if came.is_none() {
            self.blocks.push_back((block, now));
            if self.blocks.len() > BLOCKS {
                self.blocks.pop_front();
            }
        }
        if let Some(of) = self.ids.get_mut(&id) {
            *of = Some((block, came.unwrap_or(now)));
        }
        if usual && !self.kept.iter().any(|k| k.block == block) {
            (self.count, self.bytes) = (self.count + 1, self.bytes + data.len());
            self.kept.push_back(Kept { block, id, topic: topic.to_vec(), data: data.to_vec(), at: came.unwrap_or(now), n: self.count });
        }
        while self.kept.len() > GIVEN_MOST || self.bytes > GIVEN_BYTES || self.kept.front().is_some_and(|k| now.duration_since(k.at) > GIVEN) {
            let Some(k) = self.kept.pop_front() else { break };
            self.bytes -= k.data.len();
        }
        came.is_none()
    }

    /// The block that this message is of, if to be told of that one is news still.
    fn is_news(&self, id: &[u8; 20]) -> Option<[u8; 32]> {
        let (block, came) = (*self.ids.get(id)?)?;
        (came.elapsed() < NO_NEWS).then_some(block)
    }
}

/// The nodes found that no session is with now, and at which addresses there is one.
#[derive(Default)]
pub(crate) struct Nodes {
    known: HashSet<[u8; 33]>,
    /// Each with when it may be dialled again, and how often it did not hold.
    queue: VecDeque<(discv5::Record, Instant, u32)>,
    taken: Vec<Ipv4Addr>,
    /// When each address last had its turn.
    turns: HashMap<Ipv4Addr, Instant>,
    /// This machine's own address, as its system has it and as others see it.
    here: [Option<Ipv4Addr>; 2],
}

impl Nodes {
    /// Those that are new, taken in; how many. (A record is a stranger's word, and what it names is dialled: so nothing of this machine
    /// or its network, and no port below 1024, or whoever writes records would choose whom this machine knocks at. Where there
    /// is no room one that failed goes for a new one: else names that nobody sits behind would keep all others out.)
    pub(crate) fn found(&mut self, all: Vec<discv5::Record>, now: Instant) -> usize {
        let mut new = 0;
        for r in all {
            let Some(ip) = r.ip.filter(|ip| r.tcp.is_some_and(|tcp| discv5::public(&SocketAddrV4::new(*ip, tcp))) && !self.here.contains(&Some(*ip))) else { continue };
            if self.known.contains(&r.key.serialize()) {
                continue;
            }
            let full = self.queue.iter().filter(|q| q.0.ip == Some(ip)).count() + self.at(ip) >= MOST_OF_ONE;
            if full || self.known.len() >= MOST {
                let failed = self.queue.iter().enumerate().filter(|(_, q)| q.2 > 0 && (!full || q.0.ip == Some(ip)));
                let Some(i) = failed.max_by_key(|(_, q)| q.2).map(|x| x.0) else { continue };
                self.queue.remove(i).into_iter().for_each(|q| self.forget(&q.0));
            }
            self.known.insert(r.key.serialize());
            self.queue.push_back((r, now, 0));
            new += 1;
        }
        new
    }

    /// The next to dial: of those whose time has come, at an address that has not its places yet, one at the address whose
    /// last turn was the longest ago; where there was none, since when it might be dialled. (While nobody brings blocks no rest
    /// that was given before is longer than `quiet` from the last turn on. An address in a record is only said: what is counted
    /// is who sits there. By turns: who sits at a few and names a hundred keys has no more of them than others. And one that
    /// failed rests the longer for it: were it also put after those that never did, the silent ones, which fail at nothing,
    /// would have all the turns.)
    pub(crate) fn next(&mut self, now: Instant, quiet: Option<Duration>) -> Option<(discv5::Record, u32)> {
        let free = |r: &discv5::Record| r.ip.is_some_and(|ip| self.at(ip) < OF_ONE);
        let last = |r: &discv5::Record| r.ip.and_then(|ip| self.turns.get(&ip)).copied();
        let may = |r: &discv5::Record, t: Instant| t <= now || quiet.is_some_and(|soon| last(r).is_none_or(|l| now >= l + soon));
        let i = self.queue.iter().enumerate().filter(|(_, (r, t, _))| may(r, *t) && free(r)).min_by_key(|(_, (r, t, _))| (last(r).unwrap_or(*t), *t))?.0;
        let (r, _, fails) = self.queue.remove(i)?;
        self.taken.extend(r.ip);
        self.turns.extend(r.ip.map(|ip| (ip, now)));
        Some((r, fails))
    }

    /// How many are known.
    pub(crate) fn count(&self) -> usize {
        self.known.len()
    }

    /// How many sessions are with peers at this address.
    fn at(&self, ip: Ipv4Addr) -> usize {
        self.taken.iter().filter(|t| **t == ip).count()
    }

    /// One session less at this address.
    fn left(&mut self, ip: Option<Ipv4Addr>) {
        if let Some(i) = self.taken.iter().position(|t| Some(*t) == ip) {
            self.taken.swap_remove(i);
        }
    }

    /// Its session is over: it may be dialled again after `rest`, or is forgotten.
    pub(crate) fn over(&mut self, r: discv5::Record, now: Instant, rest: Duration, fails: u32, quiet: bool) {
        self.left(r.ip);
        if fails < TRIES || quiet && fails < GONE && self.known.len() <= ENOUGH {
            self.queue.push_back((r, now + rest, fails));
        } else {
            self.forget(&r);
        }
    }

    /// One that is in the queue no more is not known any more; nor is its address, if no other is there.
    fn forget(&mut self, r: &discv5::Record) {
        self.known.remove(&r.key.serialize());
        if let Some(ip) = r.ip.filter(|ip| !self.queue.iter().any(|q| q.0.ip == Some(*ip))) {
            self.turns.remove(&ip);
        }
    }
}

/// When a node may be dialled again whose session ended so, after so long, and how often it has not held then; `quiet`: nobody
/// brings blocks, and so long an address rests at the most.
fn again(end: &End, lasted: Duration, quiet: Option<Duration>, fails: u32) -> (Duration, u32) {
    let held = lasted > KEPT;
    // (one that is full is there, whatever it was before: it rests, and is not forgotten)
    let fails = if matches!(end, End::GoAway) { fails.min(TRIES / 2) } else { fails };
    match (end, quiet) {
        // (who sits there now is found by a record of his own)
        (End::Refused(why), _) if why == peer::ANOTHER => (Duration::ZERO, GONE),
        // (where nobody brings blocks, that this one brought none is not held against it)
        (End::Idle, Some(soon)) => (soon, if held { 0 } else { fails }),
        // (nor that it was full: the next place there may be the one. And one that was not to be reached is tried again soon: it
        // may be this machine's own line that was down)
        (End::GoAway, Some(soon)) if !held => (soon, 0),
        (End::Io(_) | End::Silent, Some(soon)) if !held => (soon, fails.saturating_add(1)),
        (End::Idle, _) => (Duration::from_secs(60 << fails.min(6)), fails + 1),
        _ if held => (Duration::from_secs(10), 0),
        _ => (Duration::from_secs(60 << fails.min(6)), fails + 1),
    }
}

/// What is told of the network: how it is heard, what it costs, what is given back.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Told {
    /// Sessions whose peers bring blocks now, and those of them that called.
    pub sessions: usize,
    pub callers: usize,
    /// Calls let in since the start, those turned away, and callers that brought blocks.
    pub called: u64,
    pub turned: u64,
    pub stayed: u64,
    /// Where others reach us, as the record says; and why nobody can, if the port was not to be had.
    pub at: Option<SocketAddrV4>,
    pub shut: Option<String>,
    /// Bytes that came; ids that peers said they have, how many of them were known, and how many were asked for.
    pub bytes: u64,
    pub announced: u64,
    pub known: u64,
    pub asked: u64,
    /// Blocks given to peers, and their bytes.
    pub given: u64,
    pub given_bytes: u64,
}

/// What all sessions share.
pub struct Net {
    chain: Chain,
    heads: Arc<Heads>,
    /// Sessions wanted: so many are won by dialling. In the mesh, whose peers send every block whole, each of them, we are with
    /// callers only while there are fewer than that.
    want: usize,
    seen: Mutex<Seen>,
    nodes: Mutex<Nodes>,
    door: Mutex<Door>,
    /// Sessions whose peers bring blocks, those of them that we dialled, and those in the mesh.
    open: AtomicUsize,
    own: AtomicUsize,
    mesh: AtomicUsize,
    /// Those that stay though nobody brings blocks; and since when any could.
    stay: AtomicUsize,
    began: Instant,
    /// Whom there is a session with; and this node itself, whose record may be named to it like any.
    keys: Mutex<HashSet<[u8; 33]>>,
    /// The bytes of all blocks heard, each once: what a session may cost is measured by them.
    weight: AtomicU64,
    /// The same of blocks that are of another time by this machine's clock, while none of the present come: whom we dialled is measured
    /// by these too, or who stays for them would be left for their bytes. And the highest number among them.
    astray: (AtomicU64, AtomicU64),
    /// What may be given now (bytes), and when that was so.
    purse: Mutex<(f64, Instant)>,
    /// How sessions ended.
    ends: Mutex<BTreeMap<String, u32>>,
    /// How many calls in a row nobody answered; and until when they were so many, if they ever were ([`NOBODY`]).
    line: Mutex<(u32, Option<Instant>)>,
    told: Mutex<Told>,
}

impl Net {
    fn new(chain: Chain, want: usize, heads: Arc<Heads>) -> Arc<Net> {
        let now = Instant::now();
        Arc::new(Net {
            chain,
            heads,
            want,
            seen: Mutex::default(),
            nodes: Mutex::default(),
            door: Mutex::new(Door::new(now)),
            open: AtomicUsize::new(0),
            own: AtomicUsize::new(0),
            mesh: AtomicUsize::new(0),
            stay: AtomicUsize::new(0),
            began: now,
            keys: Mutex::default(),
            weight: AtomicU64::new(0),
            astray: Default::default(),
            purse: Mutex::new((PURSE, now)),
            ends: Mutex::default(),
            line: Mutex::default(),
            told: Mutex::default(),
        })
    }

    pub fn told(&self) -> Told {
        let open = self.open.load(Relaxed);
        Told { sessions: open, callers: open.saturating_sub(self.own.load(Relaxed)), ..self.told.lock().unwrap().clone() }
    }

    /// While nobody has brought a block for a while: how soon the same address is dialled again. (The time in which this machine's own
    /// line was down does not count: when it is back the nodes are called as soon as if the last block had come just now.)
    fn quiet(&self) -> Option<Duration> {
        let last = self.seen.lock().unwrap().blocks.back().map(|b| b.1);
        let since = last.unwrap_or(self.began);
        let still = self.line.lock().unwrap().1.map_or(since, |back| since.max(back));
        (last.is_none() || since.elapsed() > NO_NEWS).then(|| (still.elapsed() / 10).clamp(HURRY.0, HURRY.1))
    }

    /// One that this node called is gone: whether anybody was there at all.
    fn called(&self, end: &End) {
        let mut g = self.line.lock().unwrap();
        g.0 = if matches!(end, End::Io(_) | End::Silent) { g.0.saturating_add(1) } else { 0 };
        if g.0 >= NOBODY {
            g.1 = Some(Instant::now());
        }
    }

    /// What the blocks weighed until now by which a session is measured.
    fn weighs(&self, called: bool) -> u64 {
        self.weight.load(Relaxed) + if called { 0 } else { self.astray.0.load(Relaxed) }
    }

    /// Whether nobody more has to be dialled: there are the sessions wanted, and a few of them are of our own choosing. (Those
    /// who call are not: all of them could be one, who then says when we hear a block.)
    fn enough(&self) -> bool {
        self.open.load(Relaxed) >= self.want && self.own.load(Relaxed) >= FEW.min(self.want)
    }

    /// Whether so many bytes may be given now. What is owed (`owed`: a peer asked for what it was told of) is given anyway, and
    /// counted.
    fn pays(&self, bytes: usize, owed: bool) -> bool {
        let (mut g, now) = (self.purse.lock().unwrap(), Instant::now());
        let has = (g.0 + now.duration_since(g.1).as_secs_f64() * PURSE).min(2.0 * PURSE);
        let pays = owed || has >= bytes as f64;
        *g = (if pays { has - bytes as f64 } else { has }, now);
        pays
    }

    /// How a session ended is counted by name. (What a peer said may be in it, in brackets, and he could say something else each
    /// time: of who called that is left out, and of the others too where there is so much of it already.)
    fn ended(&self, end: &End, called: bool) {
        let mut g = self.ends.lock().unwrap();
        let mut how = format!("{}{end:?}", if called { "called: " } else { "" });
        if called || g.len() >= 32 && !g.contains_key(&how) {
            how = how.split_once(" (").map_or(how.clone(), |x| format!("{}\")", x.0));
        }
        let how = if g.len() < 64 || g.contains_key(&how) { how } else { "something else".into() };
        *g.entry(how).or_default() += 1;
    }

    /// One who calls from this address: his place, if he gets one.
    fn lets_in(self: &Arc<Net>, ip: Ipv4Addr) -> Option<Caller> {
        let may = {
            let mut nodes = self.nodes.lock().unwrap();
            let may = self.door.lock().unwrap().lets_in(ip, nodes.at(ip) < OF_ONE, Instant::now());
            nodes.taken.extend(may.then_some(ip));
            may
        };
        let mut told = self.told.lock().unwrap();
        (told.called, told.turned) = (told.called + may as u64, told.turned + !may as u64);
        may.then(|| Caller { net: self.clone(), ip, key: None, call: Call::Nothing })
    }
}

/// The place of one who called, for as long as he is there.
struct Caller {
    net: Arc<Net>,
    ip: Ipv4Addr,
    key: Option<[u8; 33]>,
    call: Call,
}

impl Caller {
    /// He has proved who he is: whether he may stay. (Not one there is a session with already, and not this node itself.)
    fn is(&mut self, key: &[u8; 33]) -> bool {
        let new = self.net.keys.lock().unwrap().insert(*key);
        self.key = new.then_some(*key);
        new
    }
}

impl Drop for Caller {
    fn drop(&mut self) {
        if let Some(k) = &self.key {
            self.net.keys.lock().unwrap().remove(k);
        }
        self.net.nodes.lock().unwrap().left(Some(self.ip));
        self.net.door.lock().unwrap().gone(self.ip, self.call, Instant::now());
    }
}

/// One session, as it hears.
struct Ear {
    net: Arc<Net>,
    /// The peer called: he chose us, and less is borne of him.
    called: bool,
    /// Whether he has brought a block of the present: then he counts as a session.
    brings: bool,
    /// Whether we are in the mesh with him; and whether that was his asking: then what is new goes to him at once, else he is
    /// told of it.
    meshed: bool,
    pushes: bool,
    /// Messages of this peer that are not the sequencer's.
    others: u32,
    /// How many bytes more he may cost (less than none: he is left), and what all blocks weighed when that was counted.
    left: i64,
    weighed: u64,
    /// The last messages he is known to have; and the last blocks that he was given, and told of: to say these again is no news.
    has: VecDeque<[u8; 20]>,
    gave: VecDeque<[u8; 32]>,
    named: VecDeque<[u8; 32]>,
    /// Up to which of the blocks kept he was given or told of them, and when he was told; which one he is given later, and since when.
    upto: u64,
    told: Instant,
    later: Option<u64>,
    since: Instant,
    /// He brought something that the sequencer signed, of whatever time; and he stays though nobody brings blocks.
    signs: bool,
    stays: bool,
}

/// Remembers an id among the last.
fn note<const N: usize>(ids: &mut VecDeque<[u8; N]>, id: &[u8; N]) {
    if !ids.contains(id) {
        if ids.len() >= IDS {
            ids.pop_front();
        }
        ids.push_back(*id);
    }
}

impl Ear {
    fn new(net: &Arc<Net>, called: bool) -> Ear {
        let (weighed, upto) = (net.weighs(called), net.seen.lock().unwrap().count);
        let now = Instant::now();
        Ear { net: net.clone(), called, brings: false, meshed: false, pushes: false, others: 0, left: FREE as i64, weighed, has: VecDeque::new(), gave: VecDeque::new(), named: VecDeque::new(), upto, told: now, later: None, since: now - ONE_EVERY, signs: false, stays: false }
    }

    /// How many bytes more he cost than the blocks that there were allow.
    fn cost(&self) -> u64 {
        (FREE as i64 - self.left).max(0) as u64
    }

    fn largest(&self) -> usize {
        if self.called { MAX_CALLED } else { MAX_MSG }
    }

    /// What there is for him: the blocks that came since he was last given or told of any, are fresh still, and that he has not shown
    /// to have. (But now and then one of them a second later: [`ONE_EVERY`].)
    fn due<'a>(&mut self, g: &'a Seen) -> Vec<&'a Kept> {
        let back = self.later.and_then(|n| g.kept.iter().find(|k| k.n == n));
        let ripe = back.filter(|k| k.at.elapsed() >= LATER);
        self.later = self.later.filter(|_| back.is_some() && ripe.is_none());
        let mut all: Vec<&Kept> = ripe.into_iter().collect();
        for k in g.kept.range(g.kept.partition_point(|k| k.n <= self.upto)..) {
            if self.later.is_none() && self.since.elapsed() >= ONE_EVERY && k.at.elapsed() < LATER {
                (self.later, self.since) = (Some(k.n), Instant::now());
            } else if self.later != Some(k.n) && k.at.elapsed() < FRESH {
                all.push(k);
            }
        }
        all.retain(|k| !self.has.contains(&k.id));
        all
    }

    /// The place in the mesh is another's.
    fn unmesh(&mut self) {
        self.net.mesh.fetch_sub(std::mem::take(&mut self.meshed) as usize, Relaxed);
        self.pushes = false;
    }
}

/// What a gossiped message says, once it is known to be the sequencer's. None: it does not read. Some(None): signed
/// by another.
pub fn read(topic: &[u8], data: &[u8], chain: &Chain, now: u64, largest: usize) -> Option<Option<Said>> {
    let n = snap::raw::decompress_len(data).ok().filter(|n| *n <= largest)?;
    let mut plain = vec![0; n];
    snap::raw::Decoder::new().decompress(data, &mut plain).ok()?;
    // (whose it is before what it says: a stranger's ten megabytes would be laid out as two million transactions)
    let version = block::topic_version(topic)?;
    if block::signer(&plain, chain.id)? != chain.signer {
        return Some(None);
    }
    let b = block::parse(&plain, version)?;
    let header = crate::payload::header(&plain, &b).map(Arc::new);
    Some(Some(Said { number: b.number, hash: b.hash, parent: Some(b.parent), state_root: Some(b.state_root), header, time: crate::payload::seconds(&b), l1_block: 0, heard: now, txs: b.txs.iter().map(|t| t.to_vec()).collect() }))
}

/// Whether a message that reads is packed and written as the network's own nodes do it, so that they take it of whoever passes it on.
fn usual(topic: &[u8], data: &[u8]) -> bool {
    let plain = snap::raw::Decoder::new().decompress_vec(data).unwrap_or_default();
    data.len() <= snap::raw::max_compress_len(plain.len()) && block::topic_version(topic).is_some_and(|v| block::usual(&plain, v))
}

impl Sink for Ear {
    fn seen(&mut self, id: &[u8; 20]) -> bool {
        let known = self.net.seen.lock().unwrap().ids.contains_key(id);
        if known {
            note(&mut self.has, id);
        }
        known
    }

    fn announced(&mut self, id: &[u8; 20]) -> bool {
        let known = self.seen(id);
        let mut g = self.net.told.lock().unwrap();
        (g.announced, g.known) = (g.announced + 1, g.known + known as u64);
        known
    }

    fn ask(&mut self, id: &[u8; 20]) -> bool {
        note(&mut self.has, id);
        self.net.told.lock().unwrap().asked += 1;
        true
    }

    fn message(&mut self, id: &[u8; 20], topic: &[u8], data: &[u8]) {
        let now = shard_base::now_ns();
        note(&mut self.has, id);
        {
            let mut g = self.net.seen.lock().unwrap();
            if g.ids.contains_key(id) {
                return;
            }
            g.ids.insert(*id, None);
            g.order.push_back(*id);
            if g.order.len() > 20_000 {
                let old = g.order.pop_front().unwrap();
                g.ids.remove(&old);
            }
        }
        match read(topic, data, &self.net.chain, now, self.largest()) {
            Some(Some(b)) => {
                let (block, number) = (b.hash, b.number);
                self.signs = true;
                if self.net.heads.signed(b) {
                    let usual = usual(topic, data);
                    // (each block weighs once; and no more than what is in it, for it can be packed so that it grows)
                    if self.net.seen.lock().unwrap().keep(*id, block, topic, data, usual, Instant::now()) {
                        let plain = snap::raw::decompress_len(data).unwrap_or(0);
                        self.net.weight.fetch_add(data.len().min(plain) as u64, Relaxed);
                    }
                } else if self.net.quiet().is_some() && self.net.heads.newest().is_none_or(|h| number > h.0) && self.net.astray.1.fetch_max(number, Relaxed) < number {
                    // (each number once, and none that was passed: who says old ones again adds nothing)
                    self.net.astray.0.fetch_add(data.len() as u64, Relaxed);
                }
                return;
            }
            Some(None) => self.net.heads.tally(|t| t.not_theirs += 1),
            None => self.net.heads.tally(|t| t.not_read += 1),
        }
        self.others += 1;
    }

    /// (Whoever says old blocks again, or anything of its own, tells nothing. Nor does he who says again what he was given here; nor
    /// one who called and says he has what he was told of: the block itself he would have to have from elsewhere. One of our own
    /// choosing that has us in no mesh says only now and then what he has, and mostly he was told of it first.)
    fn news(&mut self, id: &[u8; 20], whole: bool) -> bool {
        let block = self.net.seen.lock().unwrap().is_news(id);
        let is = block.is_some_and(|b| !self.gave.contains(&b) && (whole || !self.called || !self.named.contains(&b)));
        if is && !self.brings {
            self.brings = true;
            self.net.open.fetch_add(1, Relaxed);
            self.net.own.fetch_add(!self.called as usize, Relaxed);
            self.net.told.lock().unwrap().stayed += self.called as u64;
        }
        is
    }

    fn enough(&self) -> Option<&'static str> {
        if self.others > if self.called { NOT_THEIRS_CALLED } else { NOT_THEIRS } {
            return Some("messages that are not the network's");
        }
        (self.left < 0).then_some("more bytes than the blocks weigh")
    }

    /// (While nobody brings blocks some of those that did stay, and of those whose blocks are only of another time by this machine's
    /// clock: they will be the first to tell when the chain goes on, or the clock is right. Not all of them: it may be they that
    /// have lost it, and others are looked for in the places of the rest.)
    fn idle(&mut self) -> bool {
        if self.called || !(self.brings || self.signs) || self.net.quiet().is_none() {
            return true;
        }
        let most = self.net.want / 2;
        self.stays = self.stays || self.net.stay.try_update(Relaxed, Relaxed, |n| (n < most).then_some(n + 1)).is_ok();
        !self.stays
    }

    fn came(&mut self, bytes: usize) {
        let weight = self.net.weighs(self.called);
        let more = FOLD * (weight - std::mem::replace(&mut self.weighed, weight));
        self.left = (self.left + more as i64).min(SAVED as i64) - bytes as i64;
        self.net.told.lock().unwrap().bytes += bytes as u64;
    }

    fn ready(&mut self) {
        self.net.heads.tally(|t| t.connects += 1);
    }

    /// (With those of our own choosing we always are: callers could take all the places, and it would be they who say when a block
    /// is heard.)
    fn mesh(&mut self) -> bool {
        let most = if self.called { self.net.want } else { usize::MAX };
        self.meshed = self.meshed || self.net.mesh.try_update(Relaxed, Relaxed, |n| (n < most).then_some(n + 1)).is_ok();
        self.meshed
    }

    fn grafted(&mut self, _: &[u8]) -> bool {
        self.pushes = self.mesh();
        self.pushes
    }

    /// (A chain has a topic for each version of its blocks, and one of them is spoken: that we are out of another's mesh says
    /// nothing.)
    fn pruned(&mut self, topic: &[u8]) {
        if self.net.seen.lock().unwrap().kept.back().is_none_or(|k| k.topic == topic) {
            self.unmesh();
        }
    }

    fn outbox(&mut self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut out = Vec::new();
        if !self.pushes {
            return out;
        }
        let net = self.net.clone();
        let g = net.seen.lock().unwrap();
        let mut upto = g.count;
        for k in self.due(&g) {
            // (the rest, once there is something in the purse again)
            if !net.pays(k.data.len(), false) {
                upto = k.n - 1;
                break;
            }
            out.push((k.topic.clone(), k.data.clone()));
            note(&mut self.has, &k.id);
            note(&mut self.gave, &k.block);
        }
        self.upto = self.upto.max(upto);
        drop(g);
        let mut told = self.net.told.lock().unwrap();
        (told.given, told.given_bytes) = (told.given + out.len() as u64, told.given_bytes + out.iter().map(|m| m.1.len() as u64).sum::<u64>());
        out
    }

    /// (Nothing is told of that could not be given now: a promise that is not kept counts against us.)
    fn announce(&mut self) -> Vec<(Vec<u8>, Vec<[u8; 20]>)> {
        let mut out: Vec<(Vec<u8>, Vec<[u8; 20]>)> = Vec::new();
        if self.pushes || self.told.elapsed() < TELL_EVERY || !self.net.pays(0, false) {
            return out;
        }
        self.told = Instant::now();
        let net = self.net.clone();
        let g = net.seen.lock().unwrap();
        for k in self.due(&g) {
            note(&mut self.named, &k.block);
            match out.iter_mut().find(|o| o.0 == k.topic) {
                Some(o) => o.1.push(k.id),
                None => out.push((k.topic.clone(), vec![k.id])),
            }
        }
        self.upto = g.count;
        out
    }

    /// (Once: it comes over a connection that loses nothing. And what he was not told of is not owed: he has it if the purse does.)
    fn wanted(&mut self, id: &[u8; 20]) -> Option<(Vec<u8>, Vec<u8>)> {
        let of = |k: &Kept| (k.block, k.topic.clone(), k.data.clone());
        let (block, topic, data) = self.net.seen.lock().unwrap().kept.iter().find(|k| k.id == *id && !self.gave.contains(&k.block)).map(of)?;
        if !self.net.pays(data.len(), self.named.contains(&block)) {
            return None;
        }
        note(&mut self.gave, &block);
        note(&mut self.has, id);
        let mut told = self.net.told.lock().unwrap();
        (told.given, told.given_bytes) = (told.given + 1, told.given_bytes + data.len() as u64);
        Some((topic, data))
    }
}

impl Drop for Ear {
    fn drop(&mut self) {
        self.net.open.fetch_sub(self.brings as usize, Relaxed);
        self.net.own.fetch_sub((self.brings && !self.called) as usize, Relaxed);
        self.net.stay.fetch_sub(self.stays as usize, Relaxed);
        self.unmesh();
    }
}

/// After how many seconds nodes are looked for again: at once, and then less and less soon (`pause`), while nobody brings
/// blocks (four of five nodes are full, and of the others some have nothing to tell: who does is mostly met late); soon while
/// the sessions are so few that the loss of one or two ends the hearing; in a while as long as they are short. (However many
/// call: as long as too few are of our `own` choosing it is by these that is gone.)
fn search_after(quiet: bool, open: usize, own: usize, want: usize, pause: u64) -> Option<u64> {
    match if own < FEW.min(want) { own } else { open } {
        _ if quiet => Some(pause),
        n @ 0..FEW if n < want => Some(30),
        n => (n < want).then_some(300),
    }
}

/// Where this node is called, if it is: the address and port it listens on, and the one others reach it at, if that is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Open {
    pub bind: SocketAddrV4,
    pub ip: Option<Ipv4Addr>,
}

/// How often it is asked at which address others see us: while it is not known, and then.
const LOOK: [Duration; 2] = [Duration::from_secs(30), Duration::from_secs(600)];

/// What our record says, once others are to find us by it.
fn entries(chain: u64, port: u16, ip: Option<Ipv4Addr>) -> Entries {
    Entries { ip, tcp: Some(port), udp: Some(port), opstack: Some((chain, 0)), ..Entries::default() }
}

/// The discovery's node, and, where this node is called, the gossip's port beside it: the same one. (A record can say two, but whoever
/// opens one thinks of one.)
fn doors(key: secp256k1::SecretKey, chain: u64, open: Option<Open>) -> Result<(Arc<discv5::Node>, Option<TcpListener>), String> {
    let bind = open.map_or(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0), |o| o.bind);
    let says = open.map_or(Entries::default(), |o| entries(chain, o.bind.port(), o.ip));
    let l = open.map(|o| TcpListener::bind(o.bind)).transpose().map_err(|e| format!("{bind} (TCP): {e}"))?;
    let dht = discv5::Node::start(key, bind, says).map_err(|e| format!("{bind} (UDP): {e}"))?;
    Ok((dht, l))
}

/// This machine's address as its own system has it: from where it would write to that one. (Nothing is sent.)
fn here(to: &SocketAddrV4) -> Option<Ipv4Addr> {
    let s = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect(to).ok()?;
    match s.local_addr().ok()? {
        SocketAddr::V4(a) => Some(*a.ip()),
        _ => None,
    }
}

/// Large blocks of memory go back to the system as soon as they are let go of. (Left to itself the allocator stops doing that once it
/// has seen some of them, and keeps for each of its arenas, which are as many as there were ever threads at once, what the worst
/// session in it needed. Strangers make threads, and send large messages: under six minutes of the worst that a program of our own
/// could think of it kept 165 MB, of which a third was in use, and went on rising.)
fn give_back() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    for what in [libc::M_MMAP_THRESHOLD, libc::M_TRIM_THRESHOLD] {
        unsafe { libc::mallopt(what, 128 << 10) };
    }
}

/// Listens for as long as the process runs, `want` sessions at once, each block said to `heads`; and is called, where it is
/// `open` to that.
pub fn listen(chain: Chain, want: usize, heads: Arc<Heads>, open: Option<Open>, stop: &'static AtomicBool) -> Arc<Net> {
    give_back();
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
    // (that another program has the port is no reason to hear nothing: this node is not called before it is free again)
    let (dht, door, shut) = match doors(key, chain.id, open) {
        Ok((dht, door)) => (dht, door, None),
        Err(e) if open.is_some() => {
            eprintln!("NOT CALLED BY ANYBODY: --listen {e}. The blocks are heard all the same, and it is tried again each minute");
            let (dht, _) = doors(key, chain.id, None).unwrap_or_else(|e| crate::die(&format!("discovery's socket: {e}")));
            (dht, None, Some(e))
        }
        Err(e) => crate::die(&format!("discovery's socket: {e}")),
    };
    let topics: Arc<Vec<String>> = Arc::new((0..=7).map(|v| format!("/optimism/{}/{v}/blocks", chain.id)).collect());
    let id = chain.id;
    let net = Net::new(chain, want, heads);
    net.keys.lock().unwrap().insert(secp256k1::PublicKey::from_secret_key(shard_p2p::ecies::secp(), &key).serialize());
    net.nodes.lock().unwrap().here = [boot.first().and_then(|b| here(&b.0)), open.and_then(|o| o.ip)];
    let opened = move |net: &Arc<Net>, l: TcpListener, topics: &Arc<Vec<String>>| {
        println!("called at port {} (UDP: the discovery, TCP: the gossip): {} at once at the most", open.map_or(0, |o| o.bind.port()), callers::PLACES);
        net.told.lock().unwrap().at = open.and_then(|o| Some(SocketAddrV4::new(o.ip?, o.bind.port())));
        be_called(net, l, key, topics.clone())
    };
    if let Some(l) = door {
        opened(&net, l, &topics).unwrap_or_else(|e| crate::die(&format!("--listen: {e}")));
    }
    net.told.lock().unwrap().shut = shut;
    {
        let (net, topics) = (net.clone(), topics.clone());
        std::thread::spawn(move || {
            let (mut pause, mut ask, mut looked, mut tried) = (2, boot.clone(), None::<Instant>, Instant::now());
            // (another one, when the port is to be had after all)
            let dht = RefCell::new(dht);
            // where others see us goes into the record before anybody is asked for theirs: each learns ours by that
            let mut look = |ask: &[(SocketAddrV4, secp256k1::PublicKey)]| {
                let Some(o) = open.filter(|o| o.ip.is_none() && net.told.lock().unwrap().shut.is_none()) else { return };
                let dht = dht.borrow();
                let was = dht.entries().ip;
                if looked.is_some_and(|t| t.elapsed() < LOOK[was.is_some() as usize]) {
                    return;
                }
                let first = looked.replace(Instant::now()).is_none();
                match callers::seen_at(&dht, ask) {
                    Some((ip, _)) if Some(ip) == was => {}
                    Some((ip, other)) => {
                        println!("others see this machine at {ip}: so says its record from now on{}", other.map_or(String::new(), |p| format!(" (and its packets come from port {p}: something translates between; what is sent to port {} there must reach this node)", o.bind.port())));
                        dht.set_entries(entries(id, o.bind.port(), Some(ip)));
                        net.told.lock().unwrap().at = Some(SocketAddrV4::new(ip, o.bind.port()));
                        net.nodes.lock().unwrap().here[1] = Some(ip);
                    }
                    None if first => println!("at which address others see this machine is not known yet (three must say it, and most of them the same): --at IP says it"),
                    None => {}
                }
            };
            while !stop.load(Relaxed) {
                look(&ask);
                let (t, mut fresh) = (Instant::now(), 0);
                // (some of them are asked beside the bootstrap nodes from now on where they see us)
                ask.truncate(boot.len());
                discv5::crawl_to(&dht.borrow(), &boot, 4 * want + 16, 400, &|r| r.opstack.is_some_and(|(c, _)| c == id), &mut |r| {
                    if let (Some(ip), Some(udp), true) = (r.ip, r.udp, ask.len() < boot.len() + 8) {
                        ask.push((SocketAddrV4::new(ip, udp), r.key));
                    }
                    // (each as soon as it is found: whoever dials need not wait for the last)
                    fresh += net.nodes.lock().unwrap().found(vec![r], Instant::now());
                });
                let known = net.nodes.lock().unwrap().known.len();
                println!("discovery: {fresh} new nodes of chain {id} ({known} known) in {:.1} s", t.elapsed().as_secs_f64());
                let t = Instant::now();
                loop {
                    std::thread::sleep(Duration::from_secs(1));
                    if net.told.lock().unwrap().shut.is_some() && tried.elapsed() >= SHUT {
                        tried = Instant::now();
                        if let Ok((new, Some(l))) = doors(key, id, open) {
                            if opened(&net, l, &topics).is_ok() {
                                dht.replace(new);
                                net.told.lock().unwrap().shut = None;
                            }
                        }
                    }
                    look(&ask);
                    let quiet = net.quiet();
                    if search_after(quiet.is_some(), net.open.load(Relaxed), net.own.load(Relaxed), want, pause).is_some_and(|s| t.elapsed() >= Duration::from_secs(s)) {
                        pause = quiet.map_or(2, |soon| (2 * pause).min(soon.as_secs()));
                        break;
                    }
                }
            }
        });
    }
    {
        // how sessions ended, now and then: most nodes are full and say so by hanging up
        let net = net.clone();
        std::thread::spawn(move || {
            while !stop.load(Relaxed) {
                std::thread::sleep(Duration::from_secs(30));
                println!("gossip: {}", net.line(open.is_some()));
            }
        });
    }
    for _ in 0..want {
        let (net, topics) = (net.clone(), topics.clone());
        std::thread::spawn(move || loop {
            let quiet = net.quiet();
            let next = if net.enough() { None } else { net.nodes.lock().unwrap().next(Instant::now(), quiet) };
            let Some((r, fails)) = next else {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            };
            let (Some(ip), Some(tcp)) = (r.ip, r.tcp) else { continue };
            // (one that called is there already)
            if !net.keys.lock().unwrap().insert(r.key.serialize()) {
                net.nodes.lock().unwrap().over(r, Instant::now(), KEPT, fails, quiet.is_some());
                continue;
            }
            let me = Me { tick: TICK, ..Me::op(&key, "listener", &topics, MAX_MSG, NO_NEWS) };
            let t = Instant::now();
            let end = peer::run(SocketAddr::V4(SocketAddrV4::new(ip, tcp)), Some(&r.key), &me, None, &mut Ear::new(&net, false));
            net.keys.lock().unwrap().remove(&r.key.serialize());
            net.ended(&end, false);
            net.called(&end);
            let quiet = net.quiet();
            let (rest, fails) = again(&end, t.elapsed(), quiet, fails);
            net.nodes.lock().unwrap().over(r, Instant::now(), rest, fails, quiet.is_some());
        });
    }
    net
}

/// Whoever calls on `l` from now on, and is let in, is a session.
fn be_called(net: &Arc<Net>, l: TcpListener, key: secp256k1::SecretKey, topics: Arc<Vec<String>>) -> std::io::Result<()> {
    let (door, net) = (net.clone(), net.clone());
    callers::answer(l, move |ip| door.lets_in(ip), move |s, mut place: Caller| {
        let me = Me { tick: TICK, ..Me::op(&key, "listener", &topics, MAX_CALLED, NO_NEWS) };
        let (t, mut ear) = (Instant::now(), Ear::new(&net, true));
        let end = peer::serve(s, &me, None, &mut ear, &mut |k| place.is(k));
        place.call = Call::of(&end, t.elapsed(), ear.cost(), ear.brings, net.quiet().is_some());
        net.ended(&end, true);
    })
}

impl Net {
    /// The same as [`Told`], for the status.
    pub fn json(&self) -> String {
        let t = self.told();
        format!(
            "{{\"sessions\":{},\"callers\":{},\"at\":{},{}\"called\":{},\"turned_away\":{},\"stayed\":{},\"received\":{},\"announced\":{},\"known\":{},\"asked\":{},\"given\":{},\"given_bytes\":{}}}",
            t.sessions,
            t.callers,
            t.at.map_or("null".into(), |a| format!("\"{a}\"")),
            t.shut.map_or(String::new(), |why| format!("\"shut\":\"{}\",", why.replace(['"', '\\'], "'"))),
            t.called,
            t.turned,
            t.stayed,
            t.bytes,
            t.announced,
            t.known,
            t.asked,
            t.given,
            t.given_bytes
        )
    }

    /// How it goes, in a line; with a word of the callers where there can be any.
    fn line(&self, open: bool) -> String {
        let t = self.told();
        let ends: Vec<String> = self.ends.lock().unwrap().iter().map(|(w, n)| format!("{w} {n}")).collect();
        let calls = if open { format!(" ({} of them called; {} calls in all, {} brought blocks, {} turned away)", t.callers, t.called, t.stayed, t.turned) } else { String::new() };
        let ids = format!("{} ids announced, {} of them known, {} asked for", t.announced, t.known, t.asked);
        format!("{} sessions open{calls}; {} MB came, {ids}; {} blocks given ({} MB); ended so far: {}", t.sessions, t.bytes >> 20, t.given, t.given_bytes >> 20, ends.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use secp256k1::{Message, Secp256k1, SecretKey};
    use shard_base::keccak::keccak256;
    use shard_opp2p::wire;

    /// Keys cost nothing and an address in a record is only said: who names an address first does not keep others from it,
    /// and what is counted is who sits there.
    #[test]
    fn an_address_has_two_places_and_any_number_of_records() {
        let record = |key: u8, ip: u8| discv5::Record {
            key: secp256k1::PublicKey::from_secret_key(&Secp256k1::new(), &SecretKey::from_slice(&[key; 32]).unwrap()),
            ip: Some(Ipv4Addr::new(9, 9, 9, ip)),
            tcp: Some(9222),
            udp: Some(1),
            opstack: None,
            eth: None,
            opel: None,
            eth2: None,
            cgc: None,
            seq: 1,
        };
        let (mut n, t) = (Nodes::default(), Instant::now());
        assert_eq!(n.found(vec![record(1, 1), record(2, 1), record(3, 1), record(4, 2), record(1, 1)], t), 4);
        let next = |n: &mut Nodes, s: u64| n.next(t + Duration::from_secs(s), None);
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
        assert_eq!([(29, true), (30, false)].map(|(s, quiet)| n.next(t + Duration::from_secs(s), quiet.then_some(HURRY.0)).is_some()), [false, false]);
        let turns: Vec<_> = (0..3).map(|_| n.next(t + HURRY.0, Some(HURRY.0)).map(|r| (r.0.ip.unwrap().octets()[3], r.1))).collect();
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
            let r = n.next(t, None).unwrap().0;
            n.over(r, t, Duration::from_secs(30), TRIES, quiet);
            n.known.len()
        };
        assert_eq!([fail(&mut n, true), fail(&mut n, false)], [200, 199]);
        // (the one that failed made room for a new one)
        assert_eq!((n.found(many(200, 1500), t), n.known.len(), fail(&mut n, true)), (802, MOST, 999));
        // one at whose address sits another is forgotten at once, whatever else is known
        let mut n = Nodes::default();
        n.found(many(0, 3), t);
        let r = n.next(t, None).unwrap().0;
        n.over(r, t, Duration::ZERO, GONE, true);
        assert_eq!((n.known.len(), n.queue.len(), n.turns.len()), (2, 2, 0));
        // (whoever names many keys at one address is known by some of them)
        let mut n = Nodes::default();
        let at_one: Vec<_> = many(0, 100).into_iter().map(|r| discv5::Record { ip: Some(Ipv4Addr::new(7, 7, 7, 7)), ..r }).collect();
        assert_eq!((n.found(at_one.clone(), t), n.found(many(100, 110), t)), (MOST_OF_ONE, 10));
        // (those of them that failed make room for others there, and for nobody else)
        for _ in 0..3 {
            let i = n.queue.iter().position(|q| q.0.ip == at_one[0].ip && q.2 == 0).unwrap();
            n.queue[i].2 = 1;
        }
        assert_eq!((n.found(at_one[50..].to_vec(), t), n.known.len()), (3, MOST_OF_ONE + 10));
    }

    /// A record is anybody's word: what it names is dialled only if it may be a node of the network, and never this machine itself.
    #[test]
    fn nobody_is_dialled_where_no_node_can_be() {
        let mut n = Nodes { here: [Some(Ipv4Addr::new(9, 9, 9, 9)), None], ..Nodes::default() };
        let of = |i: u8, at: &str| {
            let at: SocketAddrV4 = at.parse().unwrap();
            let key = secp256k1::PublicKey::from_secret_key(&Secp256k1::new(), &SecretKey::from_slice(&[i; 32]).unwrap());
            discv5::Record { key, ip: Some(*at.ip()), tcp: Some(at.port()), udp: Some(9222), opstack: Some((8453, 0)), eth: None, opel: None, eth2: None, cgc: None, seq: 1 }
        };
        let bad = ["8.8.8.8:22", "8.8.8.8:443", "127.0.0.1:9222", "10.0.0.7:9222", "192.168.1.1:9222", "169.254.169.254:9222", "192.0.0.1:9222", "9.9.9.9:9222"];
        assert_eq!(n.found((1..).zip(bad).map(|(i, at)| of(i, at)).collect(), Instant::now()), 0);
        assert_eq!(n.found(vec![of(20, "8.8.8.8:9222")], Instant::now()), 1);
    }

    /// The port that this node is to be called at may be another program's: that is said, and it is tried again.
    #[test]
    fn a_port_that_another_has_is_had_when_he_leaves_it() {
        let (key, tcp) = (SecretKey::from_slice(&[0x51; 32]).unwrap(), TcpListener::bind("127.0.0.1:0").unwrap());
        let SocketAddr::V4(bind) = tcp.local_addr().unwrap() else { unreachable!() };
        let doors = || doors(key, 8453, Some(Open { bind, ip: None })).map(|(dht, l)| (dht.port(), l.unwrap().local_addr().unwrap().port()));
        let why = doors().unwrap_err();
        assert!(why.starts_with(&format!("{bind} (TCP): ")), "{why}");
        drop(tcp);
        let udp = std::net::UdpSocket::bind(bind).unwrap();
        let why = doors().unwrap_err();
        assert!(why.starts_with(&format!("{bind} (UDP): ")), "{why}");
        drop(udp);
        assert_eq!(doors(), Ok((bind.port(), bind.port())));
        // (and why nobody calls stands in the status, in its own words)
        let net = Net::new(chain_of("base").unwrap(), 8, Arc::default());
        assert!(!net.json().contains("shut"));
        net.told.lock().unwrap().shut = Some("a \"port\"".into());
        assert!(net.json().contains("\"at\":null,\"shut\":\"a 'port'\",\"called\":0,"), "{}", net.json());
    }

    #[test]
    fn nodes_are_looked_for_the_sooner_the_fewer_there_are() {
        assert_eq!([0, 1, 2, 3, 7, 8].map(|open| search_after(false, open, open, 8, 2)), [Some(30), Some(30), Some(30), Some(300), Some(300), None]);
        assert_eq!([(0, 2), (8, 16)].map(|(open, pause)| search_after(true, open, open, 8, pause)), [Some(2), Some(16)], "nothing is heard");
        assert_eq!([0, 1].map(|open| search_after(false, open, open, 1, 2)), [Some(30), None], "one is all that is wanted");
        assert_eq!([0, 2, 3].map(|own| search_after(false, 16, own, 8, 2)), [Some(30), Some(30), None], "all the others called");
    }

    /// A node that was full, had nothing to tell or was not to be reached is asked again soon only while nobody brings blocks.
    #[test]
    fn a_full_node_is_asked_again_soon_only_while_nothing_is_heard() {
        let secs = |end: End, lasted: u64, quiet: bool, fails: u32| {
            let (rest, fails) = again(&end, Duration::from_secs(lasted), quiet.then_some(HURRY.0), fails);
            (rest.as_secs(), fails)
        };
        assert_eq!([0, 1, 2, 9].map(|f| secs(End::GoAway, 1, false, f)), [(60, 1), (120, 2), (240, 3), (960, 5)]);
        assert_eq!([0, 5].map(|f| secs(End::GoAway, 1, true, f)), [(30, 0), (30, 0)]);
        assert_eq!((secs(End::Idle, 20, true, 3), secs(End::Idle, 600, true, 3), secs(End::Idle, 600, false, 3)), ((30, 3), (30, 0), (480, 4)));
        let io = || End::Io("timed out".into());
        assert_eq!((secs(io(), 5, true, 2), secs(io(), 5, false, 2), secs(io(), 600, false, 4)), ((30, 3), (240, 3), (10, 0)));
        assert_eq!(secs(End::Refused("another identity".into()), 1, true, 2), (240, 3), "that does not pass");
        assert_eq!(secs(End::GoAway, 600, true, 4), (10, 0), "it held");
        assert_eq!(secs(End::Refused(peer::ANOTHER.into()), 1, true, 0), (0, GONE), "whoever sits there has another record");
        assert_eq!(again(&End::GoAway, Duration::ZERO, Some(HURRY.1), 3), (HURRY.1, 0), "and the longer nothing is heard the later");
    }

    /// While a chain stands still each address is dialled the more seldom the longer that is so, and some of the sessions stay.
    #[test]
    fn while_nobody_brings_blocks_some_stay_and_the_others_are_asked_less_and_less() {
        let net = Net::new(chain_of("base").unwrap(), 5, Arc::default());
        let last = |ago: u64| {
            net.seen.lock().unwrap().blocks = [([1; 32], Instant::now() - Duration::from_secs(ago))].into();
            net.quiet().map(|q| q.as_secs())
        };
        assert_eq!([1, 19, 21, 300, 3000, 90_000].map(last), [None, None, Some(30), Some(30), Some(300), Some(900)]);
        let mut all: Vec<Ear> = [false, false, true, false, false].map(|called| Ear::new(&net, called)).into();
        all.iter_mut().skip(1).for_each(|e| e.brings = true);
        net.open.store(4, Relaxed);
        net.own.store(3, Relaxed);
        // (the first never brought any, the third called: of the others half of those wanted stay)
        assert_eq!(all.iter_mut().map(|e| e.idle()).collect::<Vec<_>>(), [true, false, true, false, true]);
        assert!(!all[1].idle() && !net.enough(), "again and again; and others are looked for beside them");
        drop(all.remove(1));
        assert!(!all[3].idle(), "the place of one that left");
        last(1);
        assert!(all.iter_mut().all(|e| e.idle()), "now that others bring some, who brings none is left");
    }

    /// Where nobody at all answers for a while it is this machine's own line that is down: the nodes are called as soon as at first
    /// then, and when it is back. But where one says now and then that it is full, it is the chain that stands still.
    #[test]
    fn the_time_in_which_the_own_line_was_down_is_no_silence_of_the_chain() {
        let net = Net::new(chain_of("base").unwrap(), 5, Arc::default());
        let ago = |s: u64| Instant::now() - Duration::from_secs(s);
        net.seen.lock().unwrap().blocks = [([1; 32], ago(3600))].into();
        let quiet = || net.quiet().map(|q| q.as_secs());
        assert_eq!(quiet(), Some(360));
        for _ in 0..3 {
            (1..NOBODY).for_each(|_| net.called(&End::Io("timed out".into())));
            net.called(&End::GoAway);
        }
        assert_eq!(quiet(), Some(360));
        (0..NOBODY).for_each(|_| net.called(&End::Silent));
        assert_eq!(quiet(), Some(30));
        net.called(&End::GoAway);
        net.line.lock().unwrap().1 = Some(ago(1000));
        assert_eq!(quiet(), Some(100), "from when it was back on it counts again");
        net.seen.lock().unwrap().blocks.push_back(([2; 32], Instant::now()));
        assert_eq!(quiet(), None);
    }

    const TOPIC: &[u8] = b"/optimism/8453/3/blocks";

    /// A block signed by `key` as a message's data is before it is packed: its hash and its state root are its number, the one
    /// before it is its parent, and it has one transaction.
    fn signed(key: &SecretKey, chain: u64, number: u64, time: u64, tx: &[u8]) -> Vec<u8> {
        let mut p = vec![0u8; 560];
        p[..32].copy_from_slice(&[(number - 1) as u8; 32]);
        p[52..84].copy_from_slice(&[0xaa; 32]);
        p[404..412].copy_from_slice(&number.to_le_bytes());
        p[428..436].copy_from_slice(&time.to_le_bytes());
        for (at, v) in [(436, 560u32), (504, 560), (508, 560 + 4 + tx.len() as u32)] {
            p[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        p[472..504].copy_from_slice(&[number as u8; 32]);
        p.extend(4u32.to_le_bytes());
        p.extend(tx);
        let body = [&[5u8; 32][..], &p].concat();
        let mut m = [0u8; 96];
        m[56..64].copy_from_slice(&chain.to_be_bytes());
        m[64..].copy_from_slice(&keccak256(&body));
        let (rec, sig) = Secp256k1::signing_only().sign_ecdsa_recoverable(&Message::from_digest(keccak256(&m)), key).serialize_compact();
        [&sig[..], &[rec.to_i32() as u8], &body].concat()
    }

    fn pack(b: &[u8]) -> Vec<u8> {
        snap::raw::Encoder::new().compress_vec(b).unwrap()
    }

    /// A block signed here, gossiped, read back: with its state root; another key's, or one byte changed, is not taken.
    #[test]
    fn a_block_is_taken_only_as_the_sequencer_signed_it() {
        let key = SecretKey::from_slice(&[0x21; 32]).unwrap();
        let chain = Chain { signer: crate::keep::address_of(&key), ..chain_of("base").unwrap() };
        let plain = signed(&key, chain.id, 77, 1_797_900_000_200, &[0xc0, 1, 2]);
        let topic = TOPIC;
        let s = read(topic, &pack(&plain), &chain, 9, MAX_MSG).unwrap().unwrap();
        assert_eq!((s.number, s.hash, s.state_root, s.time, s.heard, s.txs), (77, [77; 32], Some([0xaa; 32]), 1_797_900_000, 9, vec![vec![0xc0, 1, 2]]));
        assert_eq!(s.header, None, "what it says does not hash to the hash it says");
        assert_eq!(read(topic, &pack(&plain), &chain_of("base").unwrap(), 9, MAX_MSG), Some(None), "of the chain's own key: not this");
        assert_eq!(read(topic, &pack(&plain), &chain, 9, 500), None, "larger than what is taken of this one");
        // a peer keeps its place for blocks of the present alone: this one is old
        let mut ear = Ear::new(&Net::new(chain.clone(), 8, Arc::default()), false);
        let id = |data: &[u8]| wire::op_id(topic, data, MAX_MSG);
        let old = pack(&plain);
        ear.message(&id(&old), topic, &old);
        assert!(ear.seen(&id(&old)) && !ear.news(&id(&old), true) && ear.net.quiet().is_some() && ear.net.heads.newest().is_none());
        assert!(ear.net.seen.lock().unwrap().kept.is_empty(), "and it is given to nobody");
        assert!(!ear.idle() && Ear::new(&ear.net, false).idle(), "but it may be this machine's clock: he stays while nobody else brings any");
        for i in 0..=NOT_THEIRS {
            assert!(ear.enough().is_none());
            ear.message(&id(&[i as u8]), topic, &[i as u8]);
        }
        assert!(ear.enough().is_some() && ear.net.heads.told().untimely == 1);
        let mut other = plain.clone();
        other[65 + 32 + 60] ^= 1; // (a byte of the state root)
        assert_eq!(read(topic, &pack(&other), &chain, 9, MAX_MSG), Some(None));
        assert_eq!((read(topic, &plain, &chain, 9, MAX_MSG), read(b"/x", &pack(&plain), &chain, 9, MAX_MSG)), (None, None));
    }

    /// The same signed block under each topic that reads it, its signature in each of the ways it can be written: every message has an
    /// id of its own, and all are one block. It weighs once, and is given to others once, as the network writes it, whatever came
    /// first; to bring any of them is news. And packed so that it grows it weighs no more than it is, and is given to nobody.
    #[test]
    fn a_block_is_one_in_whatever_form_it_comes() {
        let key = SecretKey::from_slice(&[0x21; 32]).unwrap();
        let net = Net::new(Chain { signer: crate::keep::address_of(&key), ..chain_of("base").unwrap() }, 8, Arc::default());
        let mut ear = Ear::new(&net, true);
        let plain = signed(&key, 8453, 7, now_ms(), &[1; 3000]);
        let mut high = plain.clone();
        high[32..64].copy_from_slice(&SecretKey::from_slice(&plain[32..64]).unwrap().negate().secret_bytes());
        high[64] ^= 1;
        let other = |m: &[u8]| [&m[..64], &[m[64] + 27], &m[65..]].concat();
        let mut ids = Vec::new();
        for form in [other(&high), other(&plain), high.clone(), plain.clone()] {
            for v in (2..8).rev() {
                let (topic, data) = (format!("/optimism/8453/{v}/blocks"), pack(&form));
                let id = wire::op_id(topic.as_bytes(), &data, MAX_CALLED);
                assert!(!ear.seen(&id));
                ear.message(&id, topic.as_bytes(), &data);
                ids.push(id);
            }
        }
        assert!(ids.iter().all(|id| ear.news(id, true)) && ear.enough().is_none() && ids.iter().collect::<HashSet<_>>().len() == 24);
        let g = net.seen.lock().unwrap();
        assert_eq!((g.blocks.len(), g.kept.len(), g.count, g.kept[0].topic == TOPIC, g.kept[0].data == pack(&plain)), (1, 1, 1, true, true));
        drop(g);
        let weighs = net.weight.load(Relaxed);
        assert!(weighs > 0 && weighs <= pack(&high).len().max(pack(&other(&high)).len()) as u64, "{weighs}");
        let plain = signed(&key, 8453, 8, now_ms(), &[1; 3000]);
        let mut grown = Vec::new();
        wire::put_varint(&mut grown, plain.len() as u64);
        plain.iter().for_each(|b| grown.extend([0xfc, 0, 0, 0, 0, *b]));
        let id = wire::op_id(TOPIC, &grown, MAX_CALLED);
        ear.message(&id, TOPIC, &grown);
        assert!(ear.news(&id, true) && net.weight.load(Relaxed) == weighs + plain.len() as u64 && net.seen.lock().unwrap().kept.len() == 1);
        assert_eq!(net.heads.newest().map(|b| b.0), Some(8));
    }

    /// Where this machine's clock is wrong those of our own choosing stay for the blocks that it takes for old ones, however many bytes
    /// these are, and whoever of them brings each first. Who called is measured by blocks of the present alone; and blocks that were
    /// passed already weigh nothing.
    #[test]
    fn who_stays_for_blocks_of_another_time_is_not_left_for_their_bytes() {
        let key = SecretKey::from_slice(&[0x21; 32]).unwrap();
        let net = Net::new(Chain { signer: crate::keep::address_of(&key), ..chain_of("base").unwrap() }, 8, Arc::default());
        let [mut first, mut second, mut called] = [false, false, true].map(|called| Ear::new(&net, called));
        let much: Vec<u8> = (0..3000u32).flat_map(|i| keccak256(&i.to_be_bytes())).collect();
        let block = |n: u64, ms: u64| pack(&signed(&key, 8453, n, ms, &much));
        for n in 100..200u64 {
            let data = block(n, 1_797_900_000_200);
            [&mut first, &mut second, &mut called].into_iter().for_each(|e| e.came(data.len()));
            first.message(&wire::op_id(TOPIC, &data, MAX_MSG), TOPIC, &data);
            assert!(first.enough().is_none() && second.enough().is_none(), "{n}");
        }
        assert!(called.enough().is_some() && net.weight.load(Relaxed) == 0 && net.heads.newest().is_none());
        let bring = |ear: &mut Ear, n: u64, ms: u64| {
            let (was, data) = (net.astray.0.load(Relaxed), block(n, ms));
            ear.message(&wire::op_id(TOPIC, &data, MAX_MSG), TOPIC, &data);
            net.astray.0.load(Relaxed) - was
        };
        assert_eq!([bring(&mut second, 99, 1_797_900_000_400), bring(&mut second, 199, 1_797_900_000_400)], [0, 0]);
        assert!(bring(&mut second, 200, 1_797_900_000_400) > 0);
        // (a block of the present: what comes from another time after that is old)
        assert_eq!((bring(&mut first, 300, now_ms()), bring(&mut second, 301, 1_797_900_000_400)), (0, 0));
        assert!(net.weight.load(Relaxed) > 0);
    }

    /// Who has blocks of us alone brings none, however often he says them again: not what he was given, nor the ids that he was told.
    /// Now and then one is kept back for a second, and whoever has that one has them from elsewhere.
    #[test]
    fn who_only_says_again_what_he_was_given_brings_nothing() {
        let key = SecretKey::from_slice(&[0x21; 32]).unwrap();
        let net = Net::new(Chain { signer: crate::keep::address_of(&key), ..chain_of("base").unwrap() }, 8, Arc::default());
        let [mut brings, mut echo, mut slow, mut told] = [(); 4].map(|_| Ear::new(&net, true));
        let mut own = Ear::new(&net, false);
        assert!(echo.grafted(TOPIC) && slow.grafted(TOPIC));
        let ids: Vec<[u8; 20]> = (1..=10u64).map(|n| {
            let data = pack(&signed(&key, 8453, n, now_ms(), &[n as u8; 300]));
            let id = wire::op_id(TOPIC, &data, MAX_CALLED);
            brings.message(&id, TOPIC, &data);
            assert!(brings.news(&id, true));
            id
        }).collect();
        assert_eq!((echo.outbox().len(), slow.outbox().len()), (9, 9));
        assert!(ids.iter().enumerate().all(|(i, id)| echo.seen(id) && [true, false].map(|whole| echo.news(id, whole)) == [i == 0; 2]), "all but the first");
        assert_eq!((echo.outbox().len(), slow.outbox().len(), net.told().stayed), (0, 0, 2));
        // one that is told of them: to have the ids is nothing, the block itself is something, but not if it was given to him
        told.told = Instant::now() - TELL_EVERY;
        assert_eq!(told.announce().iter().map(|n| n.1.len()).sum::<usize>(), 9);
        assert!(ids[1..].iter().all(|id| !told.news(id, false)));
        assert!(told.wanted(&ids[3]).is_some() && told.wanted(&ids[3]).is_none() && !told.news(&ids[3], true));
        assert!(told.news(&ids[4], true) && told.brings);
        // (one of our own choosing keeps his place by it: he did not ask for one)
        own.told = Instant::now() - TELL_EVERY;
        assert_eq!(own.announce().iter().map(|n| n.1.len()).sum::<usize>(), 9);
        assert!(ids[1..].iter().all(|id| own.news(id, false)) && own.brings);
        // the one kept back is given in its time, but not to whom has shown to have it
        std::thread::sleep(LATER);
        told.told = Instant::now() - TELL_EVERY;
        assert_eq!((slow.outbox().len(), echo.outbox().len(), slow.outbox().len(), told.announce().len()), (1, 0, 0, 1));
        assert!(!slow.news(&ids[0], true) && !slow.brings);
        let mut late = Ear::new(&net, true);
        assert!(late.grafted(TOPIC) && late.outbox().is_empty(), "who comes later is given what is new from then on");
        // what he was not told of he is given as long as the purse has something, and what he was told of anyway
        let mut asks = Ear::new(&net, true);
        assert!(asks.wanted(&ids[0]).is_some());
        net.pays(3 << 20, true);
        assert!(asks.wanted(&ids[1]).is_none() && told.wanted(&ids[5]).is_some());
    }

    /// What a session may cost is saved up only so far, however long it was quiet.
    #[test]
    fn nobody_saves_up_a_days_bytes() {
        let net = Net::new(chain_of("base").unwrap(), 8, Arc::default());
        let (mut a, mut b) = (Ear::new(&net, true), Ear::new(&net, true));
        net.weight.fetch_add(1 << 30, Relaxed);
        a.came(SAVED as usize - 1);
        b.came(FREE as usize);
        assert!(a.enough().is_none() && a.cost() == FREE - 1 && b.enough().is_none() && b.cost() == 0);
        a.came(2);
        assert!(a.enough().is_some());
        // (and it is given back as blocks come)
        b.came((SAVED - FREE) as usize);
        net.weight.fetch_add(1 << 20, Relaxed);
        b.came(FOLD as usize * (1 << 20));
        assert!(b.enough().is_none());
        b.came(1);
        assert!(b.enough().is_some());
    }

    /// How sessions ended is told by a few names, whatever words those who call find for it.
    #[test]
    fn what_a_caller_says_when_he_goes_is_not_repeated() {
        let net = Net::new(chain_of("base").unwrap(), 8, Arc::default());
        for i in 0..500 {
            net.ended(&End::Refused(format!("gossipsub ({i})")), true);
            net.ended(&End::Refused(format!("noise ({i})")), false);
        }
        net.ended(&End::GoAway, false);
        let g = net.ends.lock().unwrap();
        assert_eq!((g["called: Refused(\"gossipsub\")"], g["Refused(\"noise\")"], g["GoAway"], g.len()), (500, 469, 1, 34));
    }

    /// A node of the network in a test: what it has to say, and what it heard.
    #[derive(Default, Clone)]
    struct Other {
        says: Arc<Mutex<Vec<Vec<u8>>>>,
        heard: Arc<Mutex<Vec<Vec<u8>>>>,
        ids: HashSet<[u8; 20]>,
    }

    impl Sink for Other {
        fn seen(&mut self, id: &[u8; 20]) -> bool {
            self.ids.contains(id)
        }
        fn message(&mut self, id: &[u8; 20], _: &[u8], data: &[u8]) {
            self.ids.insert(*id);
            self.heard.lock().unwrap().push(data.to_vec());
        }
        /// (One at a time: several that go together may be more than is taken in one piece.)
        fn outbox(&mut self) -> Vec<(Vec<u8>, Vec<u8>)> {
            let mut g = self.says.lock().unwrap();
            let n = g.len().min(1);
            g.drain(..n).map(|d| (TOPIC.to_vec(), d)).collect()
        }
    }

    impl Other {
        /// Calls, and stays for so long if it is let.
        fn call(&self, key: u8, at: SocketAddr, stays: Duration) -> std::thread::JoinHandle<End> {
            let mut other = self.clone();
            std::thread::spawn(move || {
                let (key, topics) = (SecretKey::from_slice(&[key; 32]).unwrap(), vec![String::from_utf8(TOPIC.to_vec()).unwrap()]);
                let me = Me { tick: Duration::from_millis(20), ..Me::op(&key, "another", &topics, MAX_MSG, Duration::from_secs(60)) };
                peer::run(at, None, &me, Some(Instant::now() + stays), &mut other)
            })
        }
        fn say(&self, data: Vec<u8>) {
            self.says.lock().unwrap().push(data);
        }
    }

    /// A door in a test: to a network of `want` places in the mesh, whose blocks this key signs.
    fn door(key: &SecretKey, want: usize) -> (Arc<Net>, SocketAddr) {
        let net = Net::new(Chain { signer: crate::keep::address_of(key), ..chain_of("base").unwrap() }, want, Arc::default());
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap();
        be_called(&net, l, SecretKey::from_slice(&[0x31; 32]).unwrap(), Arc::new(vec![String::from_utf8(TOPIC.to_vec()).unwrap()])).unwrap();
        (net, at)
    }

    fn until(what: &str, mut is: impl FnMut() -> bool) {
        let t = Instant::now();
        while !is() {
            assert!(t.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn now_ms() -> u64 {
        shard_base::now_ns() / 1_000_000
    }

    /// Who calls and brings signed blocks is a session as good as any; another that brings none is told which there are, and is
    /// given those that he asks for, each once; a third of the same address is hung up on.
    #[test]
    fn who_calls_and_brings_blocks_is_a_session_and_others_are_given_them() {
        let key = SecretKey::from_slice(&[0x21; 32]).unwrap();
        let (net, at) = door(&key, 1);
        let (a, b) = (Other::default(), Other::default());
        let stay = Duration::from_secs(12);
        let block = |n: u64| pack(&signed(&key, 8453, n, now_ms(), &[n as u8; 3000]));
        let first = a.call(0x41, at, stay);
        a.say(block(1));
        // (he is counted a moment after his block is told)
        until("the first block", || net.heads.newest().is_some_and(|b| b.0 == 1) && net.told().stayed == 1);
        assert!(matches!(net.told(), Told { sessions: 1, callers: 1, called: 1, stayed: 1, .. }), "{:?}", net.told());
        // (the only place in the mesh is taken: the second is told no when he asks for one)
        let second = b.call(0x42, at, stay);
        until("the second", || net.mesh.load(Relaxed) == 1 && net.nodes.lock().unwrap().taken.len() == 2 && net.heads.told().connects == 2);
        let mut c = std::net::TcpStream::connect(at).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        assert!(std::io::Read::read(&mut c, &mut [0; 1]).map_or(true, |n| n == 0), "two of one address, and no more");
        let blocks: Vec<Vec<u8>> = (2..=9).map(block).collect();
        for d in &blocks {
            a.say(d.clone());
            std::thread::sleep(Duration::from_millis(50));
        }
        until("what the first said, by the second", || b.heard.lock().unwrap().len() >= blocks.len());
        let mut heard = b.heard.lock().unwrap().clone();
        heard.sort();
        let mut all = blocks.clone();
        all.sort();
        assert!(heard == all, "each once, and as the sequencer packed it");
        let t = net.told();
        assert_eq!((t.sessions, t.callers, t.called, t.turned, t.stayed, t.given), (1, 1, 2, 1, 1, 8), "{t:?}");
        assert!(a.heard.lock().unwrap().is_empty(), "nothing goes back to whom it came from");
        assert!(!net.enough() && net.json().contains("\"callers\":1"), "one who called is not of our own choosing");
        drop((first, second));
    }

    /// Lies, repetitions and noise: whoever brings no more than that is left for it, and his address rests.
    #[test]
    fn who_calls_and_brings_nothing_of_the_networks_is_left() {
        let (key, other) = (SecretKey::from_slice(&[0x21; 32]).unwrap(), SecretKey::from_slice(&[0x22; 32]).unwrap());
        // blocks that another key signed
        let (net, at) = door(&key, 8);
        let liar = Other::default();
        (0..=NOT_THEIRS_CALLED as u64).for_each(|n| liar.say(pack(&signed(&other, 8453, n + 1, now_ms(), &[1]))));
        assert_eq!(liar.call(0x43, at, Duration::from_secs(9)).join().unwrap(), End::GoAway);
        until("he is gone", || net.nodes.lock().unwrap().taken.is_empty());
        assert_eq!((net.heads.told().not_theirs, net.told().stayed, net.heads.newest()), (NOT_THEIRS_CALLED as u64 + 1, 0, None));
        assert!(net.lets_in(Ipv4Addr::LOCALHOST).is_none(), "his address rests");
        assert!(net.lets_in(Ipv4Addr::new(127, 0, 0, 2)).is_some());
        // the same large message again and again: he is left at the byte that is one too many
        let (net, at) = door(&key, 8);
        let again = Other::default();
        let noise: Vec<u8> = (0..1u32 << 20).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        (0..12).for_each(|_| again.say(noise.clone()));
        assert!(matches!(again.call(0x44, at, Duration::from_secs(9)).join().unwrap(), End::GoAway | End::Io(_)));
        until("he is gone", || net.nodes.lock().unwrap().taken.is_empty());
        let t = net.told();
        assert!((FREE..FREE + (3 << 20)).contains(&t.bytes) && net.heads.told().not_read == 1, "{t:?}");
        until("why", || net.line(true).contains("more bytes than the blocks weigh"));
    }

    /// One who is there already is not taken twice, by whatever way he comes; nor is this node itself.
    #[test]
    fn there_is_one_session_with_each() {
        let key = SecretKey::from_slice(&[0x21; 32]).unwrap();
        let (net, at) = door(&key, 8);
        let mine = |k: u8| secp256k1::PublicKey::from_secret_key(&Secp256k1::new(), &SecretKey::from_slice(&[k; 32]).unwrap()).serialize();
        net.keys.lock().unwrap().insert(mine(0x45));
        let end = Other::default().call(0x45, at, Duration::from_secs(9)).join().unwrap();
        assert!(matches!(end, End::Io(_)), "{end:?}");
        until("he is gone", || net.nodes.lock().unwrap().taken.is_empty());
        assert!(net.keys.lock().unwrap().contains(&mine(0x45)), "and the session that there is stays known");
    }

    /// Those who call do not keep us from choosing some ourselves; and with those we won nothing changes.
    #[test]
    fn some_sessions_are_always_of_our_own_choosing() {
        let net = Net::new(chain_of("base").unwrap(), 8, Arc::default());
        let is = |open: usize, own: usize| {
            net.open.store(open, Relaxed);
            net.own.store(own, Relaxed);
            net.enough()
        };
        assert_eq!([is(16, 0), is(16, 2), is(16, 3), is(8, 8), is(7, 7), is(7, 3)], [false, false, true, true, false, false]);
        // where the blocks come from at once, too: callers have taken all the places there, and one we won is there all the same
        let net = Net::new(chain_of("base").unwrap(), 2, Arc::default());
        let mut callers: Vec<Ear> = (0..3).map(|_| Ear::new(&net, true)).collect();
        let mut own = Ear::new(&net, false);
        assert_eq!((callers.iter_mut().map(|e| e.grafted(b"")).collect::<Vec<_>>(), own.mesh()), (vec![true, true, false], true));
        drop(callers.remove(0));
        assert!(!callers[1].grafted(b""), "two are there still");
        drop(own);
        assert!(callers[1].grafted(b"") && net.mesh.load(Relaxed) == 2);
    }

    /// What is given is bounded over all peers, a second's worth and another at once; but what was promised is given.
    #[test]
    fn no_more_is_given_than_the_purse_has() {
        let net = Net::new(chain_of("base").unwrap(), 8, Arc::default());
        let half = PURSE as usize / 2;
        let paid = (0..10).filter(|_| net.pays(half, false)).count();
        assert!((2..=3).contains(&paid), "{paid}");
        assert!(net.pays(2 * half, true) && !net.pays(0, false), "owed: given, and then nothing is told of");
    }
}
