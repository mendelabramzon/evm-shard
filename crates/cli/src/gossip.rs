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
/// Bytes a session may cost before it has brought anything, and beyond that for each byte of the blocks there were meanwhile.
const FREE: u64 = 4 << 20;
const FOLD: u64 = 3;
/// Blocks are kept to be given for so long (gossipsub's six seconds), so many and so many bytes of them; they are pushed to
/// one that asked for that while they are this fresh; and one is told of them once a second.
const GIVEN: Duration = Duration::from_secs(6);
const GIVEN_MOST: usize = 128;
const GIVEN_BYTES: usize = 16 << 20;
const FRESH: Duration = Duration::from_secs(2);
const TELL_EVERY: Duration = Duration::from_secs(1);
/// Bytes given in a second at the most, over all peers (twice that at once): eleven whole streams of Base's blocks.
const PURSE: f64 = 1048576.0;
/// Ids remembered of one peer: which it has, which it was given.
const IDS: usize = 256;
/// How often a session looks for what there is to give.
const TICK: Duration = Duration::from_millis(200);
/// A node that was not to be reached, or sent this one away, so many times one after another (within some three hours; within
/// minutes while nobody brings blocks) is forgotten, until it is found again. But not while nobody brings blocks and so few are
/// known: it may be this machine's own line that is down, and all would go with it.
const TRIES: u32 = 8;
const ENOUGH: usize = 200;
/// Nodes that are known at the most, and of one address (or one that names a thousand keys would leave no room for others).
const MOST: usize = 1000;
const MOST_OF_ONE: usize = 8;
/// Sessions that are too few to rest on; and so many are always of our own choosing, however many call.
const FEW: usize = 3;
/// How soon the same address is dialled again while nobody brings blocks.
const HURRY: Duration = Duration::from_secs(30);
/// A session that lasted longer than this was one.
pub const KEPT: Duration = Duration::from_secs(120);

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
    /// The last of these as they came, to be given to others; how many there were, their bytes.
    kept: VecDeque<Kept>,
    count: u64,
    bytes: usize,
}

/// A block that was checked to be the sequencer's: its message's id, topic and data, when it came, and its number among them.
struct Kept {
    id: [u8; 20],
    topic: Vec<u8>,
    data: Vec<u8>,
    at: Instant,
    n: u64,
}

impl Seen {
    fn keep(&mut self, id: [u8; 20], topic: &[u8], data: &[u8], now: Instant) {
        self.good.push_back((id, now));
        if self.good.len() > 256 {
            self.good.pop_front();
        }
        (self.count, self.bytes) = (self.count + 1, self.bytes + data.len());
        self.kept.push_back(Kept { id, topic: topic.to_vec(), data: data.to_vec(), at: now, n: self.count });
        while self.kept.len() > GIVEN_MOST || self.bytes > GIVEN_BYTES || self.kept.front().is_some_and(|k| now.duration_since(k.at) > GIVEN) {
            let Some(k) = self.kept.pop_front() else { break };
            self.bytes -= k.data.len();
        }
    }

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
pub(crate) struct Nodes {
    known: HashSet<[u8; 33]>,
    /// Each with when it may be dialled again, and how often it did not hold.
    queue: VecDeque<(discv5::Record, Instant, u32)>,
    taken: Vec<Ipv4Addr>,
    /// When each address last had its turn.
    turns: HashMap<Ipv4Addr, Instant>,
}

impl Nodes {
    /// Those that are new, taken in; how many.
    pub(crate) fn found(&mut self, all: Vec<discv5::Record>, now: Instant) -> usize {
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
    pub(crate) fn next(&mut self, now: Instant, quiet: bool) -> Option<(discv5::Record, u32)> {
        let free = |r: &discv5::Record| r.ip.is_some_and(|ip| self.at(ip) < OF_ONE);
        let last = |r: &discv5::Record| r.ip.and_then(|ip| self.turns.get(&ip)).copied();
        let may = |r: &discv5::Record, t: Instant| t <= now || quiet && last(r).is_none_or(|l| now >= l + HURRY);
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
    /// Where others reach us, as the record says.
    pub at: Option<SocketAddrV4>,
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
    /// Whom there is a session with; and this node itself, whose record may be named to it like any.
    keys: Mutex<HashSet<[u8; 33]>>,
    /// The bytes of all blocks heard, each once: what a session may cost is measured by them.
    weight: AtomicU64,
    /// What may be given now (bytes), and when that was so.
    purse: Mutex<(f64, Instant)>,
    /// How sessions ended.
    ends: Mutex<BTreeMap<String, u32>>,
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
            keys: Mutex::default(),
            weight: AtomicU64::new(0),
            purse: Mutex::new((PURSE, now)),
            ends: Mutex::default(),
            told: Mutex::default(),
        })
    }

    pub fn told(&self) -> Told {
        let open = self.open.load(Relaxed);
        Told { sessions: open, callers: open.saturating_sub(self.own.load(Relaxed)), ..self.told.lock().unwrap().clone() }
    }

    fn quiet(&self) -> bool {
        self.seen.lock().unwrap().quiet()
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

    fn ended(&self, how: String) {
        let mut g = self.ends.lock().unwrap();
        // (what a peer said may be in it, and he could say something else each time)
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
    /// Bytes that came of him, and what all blocks weighed when he came.
    bytes: u64,
    began: u64,
    /// The last messages he is known to have; those that he asked for and got.
    has: VecDeque<[u8; 20]>,
    got: VecDeque<[u8; 20]>,
    /// Up to which of the blocks kept he was given or told of them, and when he was told.
    upto: u64,
    told: Instant,
}

/// Remembers an id among the last.
fn note(ids: &mut VecDeque<[u8; 20]>, id: &[u8; 20]) {
    if !ids.contains(id) {
        if ids.len() >= IDS {
            ids.pop_front();
        }
        ids.push_back(*id);
    }
}

impl Ear {
    fn new(net: &Arc<Net>, called: bool) -> Ear {
        let (began, upto) = (net.weight.load(Relaxed), net.seen.lock().unwrap().count);
        Ear { net: net.clone(), called, brings: false, meshed: false, pushes: false, others: 0, bytes: 0, began, has: VecDeque::new(), got: VecDeque::new(), upto, told: Instant::now() }
    }

    fn largest(&self) -> usize {
        if self.called { MAX_CALLED } else { MAX_MSG }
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
    let b = block::parse(&plain, block::topic_version(topic)?)?;
    if block::signer(&plain, chain.id) != Some(chain.signer) {
        return Some(None);
    }
    let header = crate::payload::header(&plain, &b).map(Arc::new);
    Some(Some(Said { number: b.number, hash: b.hash, parent: Some(b.parent), state_root: Some(b.state_root), header, time: crate::payload::seconds(&b), l1_block: 0, heard: now, txs: b.txs.iter().map(|t| t.to_vec()).collect() }))
}

impl Sink for Ear {
    fn seen(&mut self, id: &[u8; 20]) -> bool {
        let known = self.net.seen.lock().unwrap().ids.contains(id);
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
            if !g.ids.insert(*id) {
                return;
            }
            g.order.push_back(*id);
            if g.order.len() > 20_000 {
                let old = g.order.pop_front().unwrap();
                g.ids.remove(&old);
            }
        }
        match read(topic, data, &self.net.chain, now, self.largest()) {
            Some(Some(b)) => {
                if self.net.heads.signed(b) {
                    self.net.seen.lock().unwrap().keep(*id, topic, data, Instant::now());
                    self.net.weight.fetch_add(data.len() as u64, Relaxed);
                }
                return;
            }
            Some(None) => self.net.heads.tally(|t| t.not_theirs += 1),
            None => self.net.heads.tally(|t| t.not_read += 1),
        }
        self.others += 1;
    }

    /// (Whoever says old blocks again, or anything of its own, tells nothing.)
    fn news(&mut self, id: &[u8; 20]) -> bool {
        let is = self.net.seen.lock().unwrap().is_news(id);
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
        let blocks = self.net.weight.load(Relaxed) - self.began;
        (self.bytes > FREE + FOLD * blocks).then_some("more bytes than the blocks weigh")
    }

    fn came(&mut self, bytes: usize) {
        self.bytes += bytes as u64;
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
        let g = self.net.seen.lock().unwrap();
        let first = g.kept.partition_point(|k| k.n <= self.upto);
        for k in g.kept.range(first..) {
            if k.at.elapsed() < FRESH && !self.has.contains(&k.id) {
                if !self.net.pays(k.data.len(), false) {
                    break;
                }
                out.push((k.topic.clone(), k.data.clone()));
                note(&mut self.has, &k.id);
            }
            self.upto = k.n;
        }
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
        let g = self.net.seen.lock().unwrap();
        let first = g.kept.partition_point(|k| k.n <= self.upto);
        for k in g.kept.range(first..).filter(|k| k.at.elapsed() < FRESH && !self.has.contains(&k.id)) {
            match out.iter_mut().find(|o| o.0 == k.topic) {
                Some(o) => o.1.push(k.id),
                None => out.push((k.topic.clone(), vec![k.id])),
            }
        }
        self.upto = g.count;
        out
    }

    /// (Once: it comes over a connection that loses nothing.)
    fn wanted(&mut self, id: &[u8; 20]) -> Option<(Vec<u8>, Vec<u8>)> {
        if self.got.contains(id) {
            return None;
        }
        let (topic, data) = self.net.seen.lock().unwrap().kept.iter().find(|k| k.id == *id).map(|k| (k.topic.clone(), k.data.clone()))?;
        self.net.pays(data.len(), true);
        note(&mut self.got, id);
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
        self.unmesh();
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

/// Listens for as long as the process runs, `want` sessions at once, each block said to `heads`; and is called, where it is
/// `open` to that.
pub fn listen(chain: Chain, want: usize, heads: Arc<Heads>, open: Option<Open>, stop: &'static AtomicBool) -> Arc<Net> {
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
    // (the same port for both: a record can say two, but whoever opens one thinks of one)
    let bind = open.map_or(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0), |o| o.bind);
    let says = open.map_or(Entries::default(), |o| entries(chain.id, o.bind.port(), o.ip));
    let dht = discv5::Node::start(key, bind, says).unwrap_or_else(|e| crate::die(&format!("discovery's socket ({bind}, UDP): {e}")));
    let topics: Arc<Vec<String>> = Arc::new((0..=7).map(|v| format!("/optimism/{}/{v}/blocks", chain.id)).collect());
    let id = chain.id;
    let net = Net::new(chain, want, heads);
    net.keys.lock().unwrap().insert(secp256k1::PublicKey::from_secret_key(shard_p2p::ecies::secp(), &key).serialize());
    if let Some(o) = open {
        let l = TcpListener::bind(o.bind).unwrap_or_else(|e| crate::die(&format!("--listen {} (TCP): {e}", o.bind)));
        println!("called at port {} (UDP: the discovery, TCP: the gossip): {} at once at the most", o.bind.port(), callers::PLACES);
        be_called(&net, l, key, topics.clone()).unwrap_or_else(|e| crate::die(&format!("--listen: {e}")));
    }
    {
        let net = net.clone();
        std::thread::spawn(move || {
            let (mut pause, mut ask, mut looked) = (2, boot.clone(), None::<Instant>);
            // where others see us goes into the record before anybody is asked for theirs: each learns ours by that
            let mut look = |ask: &[(SocketAddrV4, secp256k1::PublicKey)]| {
                let Some(o) = open.filter(|o| o.ip.is_none()) else { return };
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
                    }
                    None if first => println!("at which address others see this machine is not known yet (three must say it, and most of them the same): --at IP says it"),
                    None => {}
                }
            };
            net.told.lock().unwrap().at = open.and_then(|o| Some(SocketAddrV4::new(o.ip?, o.bind.port())));
            while !stop.load(Relaxed) {
                look(&ask);
                let t = Instant::now();
                let all = discv5::crawl(&dht, &boot, 4 * want + 16, 400, &|r| r.opstack.is_some_and(|(c, _)| c == id));
                // (some of them are asked beside the bootstrap nodes from now on where they see us)
                ask.truncate(boot.len());
                ask.extend(all.iter().filter_map(|r| Some((SocketAddrV4::new(r.ip?, r.udp?), r.key))).take(8));
                let (fresh, known) = {
                    let mut g = net.nodes.lock().unwrap();
                    (g.found(all, Instant::now()), g.known.len())
                };
                println!("discovery: {fresh} new nodes of chain {id} ({known} known) in {:.1} s", t.elapsed().as_secs_f64());
                let t = Instant::now();
                loop {
                    std::thread::sleep(Duration::from_secs(1));
                    look(&ask);
                    let quiet = net.quiet();
                    if search_after(quiet, net.open.load(Relaxed), want, pause).is_some_and(|s| t.elapsed() >= Duration::from_secs(s)) {
                        pause = if quiet { (2 * pause).min(30) } else { 2 };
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
                net.nodes.lock().unwrap().over(r, Instant::now(), KEPT, fails, quiet);
                continue;
            }
            let me = Me { tick: TICK, ..Me::op(&key, "listener", &topics, MAX_MSG, NO_NEWS) };
            let t = Instant::now();
            let end = peer::run(SocketAddr::V4(SocketAddrV4::new(ip, tcp)), Some(&r.key), &me, None, &mut Ear::new(&net, false));
            net.keys.lock().unwrap().remove(&r.key.serialize());
            net.ended(format!("{end:?}"));
            let quiet = net.quiet();
            let (rest, fails) = again(&end, t.elapsed(), quiet, fails);
            net.nodes.lock().unwrap().over(r, Instant::now(), rest, fails, quiet);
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
        place.call = Call::of(&end, t.elapsed(), ear.brings, net.quiet());
        net.ended(format!("called: {end:?}"));
    })
}

impl Net {
    /// The same as [`Told`], for the status.
    pub fn json(&self) -> String {
        let t = self.told();
        format!(
            "{{\"sessions\":{},\"callers\":{},\"at\":{},\"called\":{},\"turned_away\":{},\"stayed\":{},\"received\":{},\"announced\":{},\"known\":{},\"asked\":{},\"given\":{},\"given_bytes\":{}}}",
            t.sessions,
            t.callers,
            t.at.map_or("null".into(), |a| format!("\"{a}\"")),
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
            tcp: Some(1),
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
        assert!(ear.seen(&id(&old)) && !ear.news(&id(&old)) && ear.net.quiet() && ear.net.heads.newest().is_none());
        assert!(ear.net.seen.lock().unwrap().kept.is_empty(), "and it is given to nobody");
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
        until("the first block", || net.heads.newest().is_some_and(|b| b.0 == 1));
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
