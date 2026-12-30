//! `evm-shard run`: the node -- the watched contracts held, kept true block after block, for as long as it runs.
//!
//! * **What it holds**: the contracts of `--contracts FILE`, whole. Read from `--snapshot FILE` if there is one (and
//!   brought to the head by a walk of what changed since, however old the file is), else taken from the network.
//! * **How it follows**: as `watch` does -- the blocks from the consensus layer's gossip (`--heads RING`) or from the
//!   serving nodes; the watched accounts by a walk of the account trie, their storage by a walk of what moved; on a
//!   chain with access lists (EIP-7928), by the lists. A walk is planned while readers go on reading what is held;
//!   it is applied, and held to the chain's roots, in one short step.
//! * **On which chain**: Ethereum, or one whose nodes tell each other of blocks themselves (Polygon: `--network 137`): then
//!   the blocks are heard from the peers, and held to that chain's own signatures ([`crate::chains`], [`crate::board`]).
//!   On Ethereum `--attest` does that with the gossip's: one that is not by the validator whose turn it was is not followed
//!   ([`crate::attest`]).
//! * **Whom it asks**: `--sessions N` (3) nodes at once, each on a thread of its own; every question of a block is
//!   raced to the two nearest and the first answer that checks is taken ([`crate::crew`]).
//! * **What it gives**: every change on a ring (`--ring PATH`: `shard_base::rec::shard` says the records), a door
//!   that answers as a node does for what is held (`--rpc ADDR`) and, with `--calls`, runs calls and answers for any
//!   account, what is not held fetched with its proof ([`crate::calls`]), and with `--send` takes signed transactions, gives
//!   them to the nodes and to whoever `--send-to` names, and follows them ([`crate::send`]); its state in a line of JSON
//!   (`--status FILE`),
//!   and the snapshot, written every `--snapshot-every` seconds (600), and when it is told to stop if it keeps no ring
//!   (`--save-at-stop`: even then; a ring holds every block since the snapshot, brought onto it at the next start).
//!
//! It does not end because a node left or none lets it in: it knocks on. It ends when told to (SIGTERM, SIGINT),
//! and says where it stood.

use crate::accounts::{self, Ways};
use crate::args::Args;
use crate::beacon::{Heads, Heard, Seen};
use crate::board::Board;
use crate::calls::Calls;
use crate::chain::{self, Block};
use crate::chains::{self, Heads as KnownBy};
use crate::crew::{wider, widely, Crew};
use crate::guess;
use crate::heal;
use crate::hex::{hex, ms, short, size, unhex};
use crate::peers::head_of;
use crate::pool::Pool;
use crate::send::Sending;
use crate::store;
use crate::sync::{self, Miss, WAIT};
use crate::watch::Watched;
use shard_base::keccak::keccak256;
use shard_base::rec::shard as rec;
use shard_base::ring::Writer;
use shard_net::peer::{Lookout, Start};
use shard_net::{snap, Fail, Peer};
use shard_state::bal::word;
use shard_state::contract::slot_word;
use shard_state::{Account, Bal, Contract};
use shard_trie::{range, Leaf, Trie, EMPTY_ROOT};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

/// Set when the process is told to stop.
pub static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_stop(_: libc::c_int) {
    STOP.store(true, Relaxed);
}

/// SIGTERM and SIGINT ask the process to stop ([`STOP`]).
pub fn stop_on_signals() {
    // SAFETY: the handler only stores to an atomic
    unsafe {
        libc::signal(libc::SIGTERM, on_stop as *const () as usize);
        libc::signal(libc::SIGINT, on_stop as *const () as usize);
    }
}

/// What is held, as whoever reads it sees it: all of one block, or (`head` none) not yet whole.
pub struct Held {
    pub chain: u64,
    pub head: Option<Block>,
    /// Since when there is none, where there is none.
    pub gone: Instant,
    pub contracts: Vec<Watched>,
    pub by_address: HashMap<[u8; 20], usize>,
    /// The line of JSON that says how the node stands.
    pub status: String,
    /// The Uniswap pools of the watch list, and their tokens.
    pub pools: crate::uni::Pools,
    pub tokens: crate::uni::Tokens,
    /// What Ethereum's validators signed of late, as JSON (`--attest`).
    pub attested: Option<crate::attest::Say>,
}

impl Held {
    /// A block is about to be applied: until it is, what is held is of none.
    pub fn let_go(&mut self) -> Option<Block> {
        if self.head.is_some() {
            self.gone = Instant::now();
        }
        self.head.take()
    }
}

/// What a block changed of one held contract: its account after (if that changed) and its slots that changed, each
/// with its value after (zero: cleared).
struct Changed {
    address: [u8; 20],
    account: Option<Account>,
    slots: Vec<([u8; 32], [u8; 32])>,
    /// Its code after, if the code changed.
    code: Option<Vec<u8>>,
}

/// A session, however long it takes to be let in. `widen`: after a round with none, snap/2 is offered beside snap/1
/// (a chain past the fork may have nodes that speak only snap/2; which one is wanted is known once a head is had).
fn session(pool: &mut Pool, good: &dyn Fn(&Peer) -> bool, widen: bool) -> Option<Peer> {
    loop {
        if let Some(p) = pool.session(good) {
            return Some(p);
        }
        if STOP.load(Relaxed) {
            return None;
        }
        if widen {
            pool.snaps(&[1, 2]);
        }
        eprintln!("run: no node lets this side in ({}): the same nodes again in 30 s", pool.said());
        for _ in 0..30 {
            std::thread::sleep(Duration::from_secs(1));
            if STOP.load(Relaxed) {
                return None;
            }
        }
        pool.again();
    }
}

/// The nodes' answer for trie nodes at the places asked, raced among `n` sessions: the first answer whose nodes are among
/// those asked for (by the hashes `want`, in order) -- one with a node nobody asked for lets its session go; one with none at
/// all is "not held".
fn nodes(crew: &Crew<Peer>, n: usize, root: [u8; 32], sets: Vec<Vec<Vec<u8>>>, want: Vec<[u8; 32]>) -> Result<(Vec<Vec<u8>>, u64), Miss> {
    crew.race(
        n,
        true,
        Arc::new(move |p: &mut Peer| {
            let before = p.received;
            let got = p.trie_nodes(&root, &sets, WAIT)?;
            Ok((got, p.received - before))
        }),
        &mut |(got, bytes): (Vec<Vec<u8>>, u64)| {
            let (mut at, mut any) = (0, false);
            for n in got.iter().filter(|n| !n.is_empty()) {
                let h = keccak256(n);
                match (at..want.len()).find(|k| want[*k] == h) {
                    Some(k) => (at, any) = (k + 1, true),
                    None => return Err(Miss::Bad("a trie node that was not asked for")),
                }
            }
            if any {
                Ok((got, bytes))
            } else {
                Err(Miss::NoState)
            }
        },
    )
}

/// The head of whichever node answers first (the head its Status named), by its header.
fn head_now(crew: &Crew<Peer>) -> Result<Block, Miss> {
    crew.race(
        2,
        true,
        Arc::new(|p: &mut Peer| {
            let (hash, _) = p.head().ok_or(Fail::Protocol("a Status that names no head"))?;
            Ok((hash, p.headers(Start::Hash(hash), 1, false, WAIT)?))
        }),
        &mut |(hash, raws): ([u8; 32], Vec<Vec<u8>>)| {
            let b = raws.first().and_then(|h| chain::read(h)).ok_or(Miss::NoState)?;
            if b.hash != hash {
                return Err(Miss::Bad("a header that is not the one asked for"));
            }
            Ok(b)
        },
    )
}

/// The newest block a node has, looked for from `from` on.
fn newest(crew: &Crew<Peer>, from: &Block) -> Result<Block, Miss> {
    let mut best = from.clone();
    for _ in 0..32 {
        let next = best.number.saturating_add(1);
        // an answer is a chain: from the block asked for, each header the child of the one before
        let got = crew.race(2, false, Arc::new(move |p: &mut Peer| p.headers(Start::Number(next), 192, false, WAIT)), &mut |r: Vec<Vec<u8>>| {
            let mut last: Option<Block> = None;
            for raw in &r {
                let h = chain::read(raw).ok_or(Miss::Bad("a header that does not read"))?;
                match &last {
                    None if h.number != next => return Err(Miss::Bad("headers that do not begin where they were asked to")),
                    Some(l) if l.number.checked_add(1) != Some(h.number) || h.parent != l.hash => return Err(Miss::Bad("headers that are not a chain")),
                    _ => {}
                }
                last = Some(h);
            }
            last.map(|b| (b, r.len())).ok_or(Miss::NoState)
        });
        let (b, n) = match got {
            Ok(x) => x,
            Err(Miss::NoState) => break,
            Err(m) => return Err(m),
        };
        let more = n >= 192;
        best = b;
        if !more {
            break;
        }
    }
    Ok(best)
}

/// The header a node has of the block a gossip named: the header whose hash is the gossiped hash (its hash is its
/// bytes' Keccak-256: no node can give another) and which says what the gossip said (`says`). What is followed is
/// that header's word, not the gossip's. A block just gossiped may not have reached the nodes yet: asked again for
/// `wait`, or until it is known that it is no block to be followed (`not`). A node that answers with another header than the one
/// asked for is let go.
fn known(crew: &Crew<Peer>, hash: [u8; 32], wait: Duration, not: &AtomicBool, says: &dyn Fn(&Block) -> bool) -> Option<Block> {
    let until = Instant::now() + wait;
    while Instant::now() < until && !STOP.load(Relaxed) && !not.load(Relaxed) {
        let r = crew.race(2, true, Arc::new(move |p: &mut Peer| p.headers(Start::Hash(hash), 1, false, Duration::from_secs(3))), &mut |raws: Vec<Vec<u8>>| match raws.first().map(|r| chain::read(r)) {
            Some(Some(h)) if h.hash == hash => Ok(h),
            Some(_) => Err(Miss::Bad("a header that is not the one asked for")),
            None => Err(Miss::NoState),
        });
        match r {
            Ok(h) => return says(&h).then_some(h),
            Err(_) => std::thread::sleep(Duration::from_millis(60)),
        }
    }
    None
}

/// How long a gossiped block is asked of the nodes before it is passed over (they run it a fraction of a second, at
/// times a few seconds, after it is gossiped).
const KNOWN_WAIT: Duration = Duration::from_secs(8);
/// The same for a bid (after Glamsterdam): its block is sent by the builder after the beacon block, and run by the
/// nodes after that -- or never, if the builder keeps it back.
const BID_WAIT: Duration = Duration::from_secs(12);
/// A bid heard longer ago than this is of a block long past (the ring is read from its oldest record at the start).
const BID_STALE_NS: u64 = 24_000_000_000;
/// The gossip silent this long (three slots): the serving nodes' headers are followed until it speaks again.
const QUIET: Duration = Duration::from_secs(36);

/// A block found to follow.
pub struct Found {
    pub b: Block,
    /// When the consensus layer's listener heard it, or the first of the peers named it (ns). None: a node named it.
    pub heard: Option<u64>,
    /// Gone on to past blocks the nodes no longer held.
    pub jumped: bool,
    /// Its access list, the one its header commits to: given whole by the consensus layer (an envelope).
    pub list: Option<Vec<u8>>,
}

/// What a gossiped thing gives to follow: a block of before the fork as a node's header of its hash that says what
/// the gossip said; an envelope's block as it is (its header rebuilt and hashed: its list with it); a bid's block as
/// a node's header of its hash whose parent is the bid's -- unless envelopes come, which bring it whole. While the nodes
/// are asked it is looked at whose the block is, if that is open yet and can be known: nothing of one that is not its proposer's.
fn from_gossip(heard: Heard, heads: &mut Heads, crew: &Crew<Peer>, head: &Block) -> Option<Found> {
    match heard {
        Heard::Block(s) => {
            // a child of what is held, or (blocks between not heard, or the chain turned) any block after it
            if s.number <= head.number || (s.parent == head.hash && s.number != head.number + 1) {
                return None;
            }
            // no Ethereum block leaves the state as it was (each writes the beacon roots' contract)
            if s.state_root == head.state_root {
                println!("a gossiped block {} ({}) names the state root of block {}: passed over", s.number, short(&s.hash), head.number);
                return None;
            }
            // what is followed is a node's header of that hash, and only if it says what the gossip said
            match heads.beside(|not| known(crew, s.hash, KNOWN_WAIT, not, &|h| h.number == s.number && h.parent == s.parent && h.state_root == s.state_root))? {
                Some(h) => Some(Found { b: h, heard: Some(s.heard_ns), jumped: false, list: None }),
                None => {
                    println!("a gossiped block {} ({}): no node asked has a header of its hash that says what the gossip said: passed over", s.number, short(&s.hash));
                    None
                }
            }
        }
        Heard::Payload(e, heard_ns) => {
            let b = chain::read(&e.header)?;
            if b.number <= head.number || (b.parent == head.hash && b.number != head.number + 1) {
                return None;
            }
            // followed once a node has it: its header by its hash, saying its number, parent and state root (an
            // envelope says only what its builder made; a node that has the block took it from the chain)
            match heads.beside(|not| known(crew, b.hash, KNOWN_WAIT, not, &|h| h.number == b.number && h.parent == b.parent && h.state_root == b.state_root))? {
                Some(_) => Some(Found { b, heard: Some(heard_ns), jumped: false, list: Some(e.list) }),
                None => {
                    println!("an envelope of block {} ({}): no node asked has a header of its hash that says what it said: passed over", b.number, short(&b.hash));
                    None
                }
            }
        }
        Heard::Bid(bid, heard_ns) => {
            if heads.payloads_come() || bid.block_hash == head.hash || shard_base::now_ns().saturating_sub(heard_ns) > BID_STALE_NS {
                return None;
            }
            match heads.beside(|not| known(crew, bid.block_hash, BID_WAIT, not, &|h| h.parent == bid.parent_block_hash))? {
                Some(h) if h.number > head.number => Some(Found { b: h, heard: Some(heard_ns), jumped: false, list: None }),
                Some(_) => None,
                None => {
                    println!("a bid for block {} (slot {}): no node asked has a header of its hash whose parent is the bid's (its builder may have kept it back): passed over", short(&bid.block_hash), bid.slot);
                    None
                }
            }
        }
    }
}

/// A contract's code, by the hash its account names, raced. None: no node gave it.
fn code_of(crew: &Crew<Peer>, code_hash: [u8; 32]) -> Option<Vec<u8>> {
    for _ in 0..3 {
        let mut ask = |n: usize| crew.race(n, true, Arc::new(move |p: &mut Peer| p.codes(&[code_hash], WAIT)), &mut |codes: Vec<Vec<u8>>| codes.into_iter().find(|c| keccak256(c) == code_hash).ok_or(Miss::NoState));
        if let Ok(code) = wider(2, &mut ask) {
            return Some(code);
        }
    }
    None
}

/// Where a newer block than one is had, for a take that outlives the state it began with (or a better one, if that one is not on the
/// chain).
type Newer<'a> = &'a dyn Fn(&Block) -> Option<Block>;

/// A contract's account in the state under `root`, raced. None: the state has no such account.
fn account_at(crew: &Crew<Peer>, root: [u8; 32], key: [u8; 32]) -> Result<Option<Account>, Miss> {
    let mut ask = |n: usize| crew.race(n, true, Arc::new(move |p: &mut Peer| p.account_range(&root, &key, &key, 4096, WAIT)), &mut |run: snap::Run| sync::account_in(&root, &key, &run));
    wider(2, &mut ask).map(|(acct, _)| acct)
}

/// One contract whole, at `head`, from the crew: its account (raced), every slot of its storage in proved runs (one
/// node at a time, going on from where a failed one stopped), its code (raced). Nothing is kept unless all of it is had.
///
/// `newer`, where blocks come so fast that a state goes while a large contract is taken (with how long one is asked for): the
/// take then goes on at a newer block's state from where it is, and what moved between the two is healed at the end.
fn whole(crew: &Crew<Peer>, head: &Block, w: &mut Watched, chunk: u64, newer: Option<(Newer, Duration)>) -> Result<(), Miss> {
    let (mut root, key, t0) = (head.state_root, w.c.key, Instant::now());
    let Some(acct) = account_at(crew, root, key)? else {
        println!("  {}: the state has no such account", w.name);
        w.c = Contract::new(w.c.address);
        return Ok(());
    };
    let mut want = acct.storage_root;
    let mut c = Contract::new(w.c.address);
    (c.account, c.storage) = (acct, Trie::new());
    let (mut cursor, mut requests, mut bytes, mut fails, mut said) = ([0u8; 32], 0u32, 0u64, 0, Instant::now());
    // on to a newer block's state. False: there is no newer block, or no node has its state yet
    let (mut at, mut since, mut moved, mut lost) = (head.clone(), Instant::now(), 0u32, 0u32);
    let mut on = |root: &mut [u8; 32], want: &mut [u8; 32], c: &mut Contract| -> bool {
        let Some(b) = newer.and_then(|(n, _)| n(&at)) else { return false };
        let Ok(Some(acct)) = account_at(crew, b.state_root, key) else { return false };
        (*root, *want, at) = (b.state_root, acct.storage_root, b);
        c.account = acct;
        true
    };
    while want != EMPTY_ROOT {
        if newer.is_some_and(|(_, long)| since.elapsed() >= long || lost > 0) && on(&mut root, &mut want, &mut c) {
            (since, moved, lost) = (Instant::now(), moved + 1, 0);
            continue;
        }
        let (root, want, from) = (root, want, cursor);
        let mut ask = |n: usize| {
            crew.race(n, false, Arc::new(move |p: &mut Peer| p.storage_range(&root, &key, &from, chunk, WAIT)), &mut |run: snap::Run| {
                if run.items.is_empty() && run.proof.is_empty() {
                    return Err(Miss::NoState);
                }
                let leaves: Vec<Leaf> = run.items.iter().map(|(k, v)| Leaf { key: k, value: v }).collect();
                let more = range::verify(&want, &from, &leaves, &run.proof).map_err(|_| Miss::Bad("a run of slots does not hold"))?;
                Ok((run, more))
            })
        };
        // the nearest node first; what it has not, every node held
        let (run, more) = match wider(1, &mut ask) {
            Ok(x) => x,
            // (what is had is worth waiting for where it can be gone on with: a state gone sooner than was reckoned with, or no
            // node there for a while)
            Err(m) if newer.is_some() && lost < 240 && !STOP.load(Relaxed) => {
                lost += 1;
                if lost == 8 {
                    eprintln!("  {}: {m}: asked again from {}", w.name, short(&cursor));
                }
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }
            Err(Miss::NoState) => return Err(Miss::NoState),
            Err(m) if fails < 8 => {
                fails += 1;
                eprintln!("  {}: {m}: another node goes on from {}", w.name, short(&cursor));
                continue;
            }
            Err(m) => return Err(m),
        };
        (requests, lost) = (requests + 1, 0);
        bytes += run.items.iter().map(|(_, v)| 32 + v.len() as u64).sum::<u64>() + run.proof.iter().map(|p| p.len() as u64).sum::<u64>();
        for (k, v) in &run.items {
            c.storage.insert(k, v);
        }
        if said.elapsed() > Duration::from_secs(10) {
            eprintln!("  {}: {} slots so far", w.name, c.storage.len());
            said = Instant::now();
        }
        match (more, run.items.last().and_then(|(k, _)| sync::after(k))) {
            (true, Some(next)) => cursor = next,
            _ => break,
        }
    }
    // slots of more than one state: what moved between them, by the trie nodes of the last
    let (mut healed, mut tries) = (heal::Healed::default(), 0);
    while moved > 0 && c.storage.root() != want {
        let plan = heal::plan_with(&mut |sets, hashes| nodes(crew, if tries == 0 { 2 } else { usize::MAX }, root, sets, hashes), &[(&c, want)]);
        match plan.and_then(|p| heal::apply(&mut c, &p[0].0, want, &mut healed)) {
            Ok(_) => {}
            Err(m) if tries == 40 || STOP.load(Relaxed) => return Err(m),
            Err(_) => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(250));
                on(&mut root, &mut want, &mut c);
            }
        }
    }
    if moved > 0 {
        println!("  {}: its state went while it was taken: gone on at a newer one ({moved} times), {} slots set and {} cleared at the end", w.name, healed.set, healed.removed);
    }
    if c.storage.root() != want {
        return Err(Miss::Bad("the slots together are not the storage"));
    }
    if c.account.has_code() {
        c.code = code_of(crew, c.account.code_hash).ok_or(Miss::NoState)?;
    }
    println!("  {}: {} slots in {} ({requests} requests, {}), storage root {} = the account's; code {} = its hash", w.name, c.storage.len(), ms(t0.elapsed()), size(bytes), short(&want), size(c.code.len() as u64));
    w.c = c;
    Ok(())
}

/// The blocks to follow next: from the gossip (each with when it was heard) or from the nodes -- from the nodes
/// too while the gossip is silent (`quiet`: whether it was, the last time). Empty: none yet (a moment was waited).
fn next_blocks(heads: &mut Option<Heads>, quiet: &mut bool, crew: &Crew<Peer>, head: &Block) -> Result<Vec<Found>, Miss> {
    if let Some(h) = heads.as_mut() {
        match h.next() {
            Some(heard) => {
                if std::mem::take(quiet) {
                    println!("the gossip speaks again: its blocks are followed");
                }
                return Ok(from_gossip(heard, h, crew, head).into_iter().collect());
            }
            None if h.silent_ns() < QUIET.as_nanos() as u64 => {
                std::thread::sleep(Duration::from_millis(20));
                return Ok(Vec::new());
            }
            None => {
                if !*quiet {
                    *quiet = true;
                    println!("no block gossiped for {} s: the serving nodes' headers are followed until the gossip speaks again", h.silent_ns() / 1_000_000_000);
                }
            }
        }
    }
    let next = head.number.saturating_add(1);
    let got = crew.race(2, true, Arc::new(move |p: &mut Peer| p.headers(Start::Number(next), 8, false, WAIT)), &mut |raws: Vec<Vec<u8>>| {
        if raws.is_empty() {
            return Err(Miss::NoState);
        }
        let blocks = raws.iter().map(|raw| chain::read(raw).ok_or(Miss::Bad("a header that does not read"))).collect::<Result<Vec<Block>, Miss>>()?;
        if blocks[0].number != next {
            return Err(Miss::Bad("headers that do not begin where they were asked to"));
        }
        Ok(blocks)
    });
    match got {
        Ok(blocks) => Ok(blocks.into_iter().map(|b| Found { b, heard: None, jumped: false, list: None }).collect()),
        Err(Miss::NoState) => {
            std::thread::sleep(Duration::from_millis(400));
            Ok(Vec::new())
        }
        Err(m) => Err(m),
    }
}

/// The newest block that the consensus layer gossiped and a node has: where to begin with `--heads`. The head that a node names when
/// it lets this side in is the word of one: a number that the chain never comes to, and nothing would be followed again. `None`: the
/// gossip is silent, and the nodes' word is all there is.
fn gossiped(heads: &mut Heads, crew: &Crew<Peer>) -> Option<Block> {
    let mut last = VecDeque::new();
    while !STOP.load(Relaxed) {
        while let Some(h) = heads.next() {
            last.push_back(h);
            if last.len() > 3 {
                last.pop_front();
            }
        }
        // (the newest first; one that no node comes to have is passed over, and by then there may be a newer one)
        let h = last.pop_back()?;
        let (Heard::Block(Seen { heard_ns: at, .. }) | Heard::Bid(_, at) | Heard::Payload(_, at)) = &h;
        if shard_base::now_ns().saturating_sub(*at) >= QUIET.as_nanos() as u64 {
            return None;
        }
        if let Some(f) = from_gossip(h, heads, crew, &Block::default()) {
            return Some(f.b);
        }
    }
    None
}

/// A snapshot older than so many blocks is not gone on from where blocks come fast: the way from it to the chain's head is longer
/// than its nodes have a state, and its contracts are had whole sooner.
const OLD: u32 = 50_000;

/// How long ago a state was the chain's: by its block's time; where that is not known, by when its file was written.
fn age(path: &str, block: Option<&Block>) -> Duration {
    let written = || std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).unwrap_or_default();
    block.filter(|b| b.time > 0).map_or_else(written, |b| Duration::from_nanos(shard_base::now_ns()).saturating_sub(Duration::from_secs(b.time)))
}

/// Blocks that are so far apart have a line each in the log. Where they come faster (every 0.45 s on BNB Smart Chain: a million lines in
/// five days) one line tells of all the others that came in a [`MINUTE`].
const APART: u64 = 5;
const MINUTE: Duration = Duration::from_secs(60);

/// The blocks that no line has told of yet: how long after its time each was held, what they changed, and what came for them.
#[derive(Default)]
struct Untold {
    since: Option<Instant>,
    held: Vec<f64>,
    slots: usize,
    bytes: u64,
}

impl Untold {
    /// One more, `held` seconds after its time. The line for all of them, if a minute is over.
    fn one(&mut self, number: u64, held: f64, slots: usize, bytes: u64, now: Instant) -> Option<String> {
        let since = *self.since.get_or_insert(now);
        self.held.push(held);
        (self.slots, self.bytes) = (self.slots + slots, self.bytes + bytes);
        let over = now.duration_since(since);
        if over < MINUTE {
            return None;
        }
        let mut all = std::mem::replace(self, Untold { since: Some(now), ..Untold::default() });
        all.held.sort_by(f64::total_cmp);
        let (n, most) = (all.held.len(), all.held.last()?);
        Some(format!("to #{number}: {n} blocks in {:.0} s, held {:.2} s after their time (median; the slowest {most:.2}); {} slots changed; {}", over.as_secs_f64(), all.held[n / 2], all.slots, size(all.bytes)))
    }
}

/// The flags of `run`. Another one does nothing, and is named at the start: somebody counts on it.
const FLAGS: [&str; 37] = [
    "--attest", "--beacon", "--bootnodes", "--calls", "--chunk", "--contract", "--contracts", "--dials", "--eth", "--fork-id",
    "--heads", "--heal", "--heimdall", "--known", "--named", "--network", "--peers", "--proofs", "--remember", "--ring", "--ring-mb",
    "--rpc", "--save-at-stop", "--send", "--send-to", "--sessions", "--snap", "--snapshot", "--snapshot-every", "--status",
    "--tokens", "--tree", "--trust", "--trust-by", "--trust-file", "--verbose", "--walk",
];

pub fn run(a: &Args) {
    for f in a.names().filter(|f| !FLAGS.contains(f)) {
        eprintln!("run: {}: not a flag of run's: it does nothing", crate::web::shown(f));
    }
    stop_on_signals();
    crate::crew::SAY.store(a.has("--verbose"), Relaxed);
    let mut pool = Pool::new(a);
    pool.unbounded();
    pool.stop_on(&STOP);
    // snap/1 until the chain's blocks carry access lists: a walk asks for trie nodes, snap/1's -- a node that agrees on
    // snap/2 gives none. From the first block with a list (the fork) snap/2 is offered too: its account ranges are
    // snap/1's, and its lists (or eth/71's) are what the chain is followed by
    pool.offer(a, &shard_net::peer::ETH_VERSIONS, &[1]);
    let snap_given = a.has("--snap");
    // how this chain's blocks are known: by its own nodes' gossip, held to its own rule, where they have one -- a node is of
    // use then only if it is at the head, and is listened to from its first moment on
    let of = chains::of(a.num("--network", 1));
    let board: Option<Arc<Board>> = match &of.heads {
        KnownBy::Peers(_) if a.has("--heads") || a.has("--attest") => crate::die(&format!("--heads, --attest: {}'s blocks are heard from its nodes, not from a ring", of.name)),
        KnownBy::Peers(rule) => Some(Board::new(a, of, rule(a).unwrap_or_else(|e| crate::die(&e)))),
        KnownBy::Ring => None,
    };
    if let Some(b) = board.clone() {
        pool.greet_by(Arc::new(move |p, n| b.greet(p, n)));
    }
    // the first session looked for while the state is read from disk (and the list walked meanwhile): the sooner the
    // nodes are knocked at, the likelier the room this node's last run left is still free
    pool.walk_ahead();
    let t_dial = Instant::now();
    let early = std::thread::Builder::new()
        .name("first".into())
        .spawn(move || {
            let s = session(&mut pool, &|p: &Peer| p.snap >= 1, !snap_given);
            (pool, s)
        })
        .unwrap_or_else(|_| crate::die("no thread to look for the first session on"));
    let (chain, chunk) = (a.num("--network", 1), a.num("--chunk", 2 << 20));
    let (snapshot, every) = (a.get("--snapshot").map(str::to_string), Duration::from_secs(a.num("--snapshot-every", 600)));
    let status_file = a.get("--status").map(str::to_string);
    // the ring by its real path (a link to it is the same ring, and the same lock)
    let ring_path = a.get("--ring").map(real_path);
    if a.get("--heads").is_none() && board.is_none() {
        eprintln!("run: no --heads: the blocks, and so the roots every answer is checked against, are the serving nodes' word");
    }

    // what is watched: --contract ADDRESS[=name] and --contracts FILE (lines that name a pool inside a contract, as
    // `v4:ID=name`, are for whoever reads the contract: passed over here)
    let mut specs: Vec<String> = a.all("--contract").iter().map(|s| s.to_string()).collect();
    // (the pools among them are read from the same lines, the file's v4 lines too)
    let mut list_text = specs.join("\n") + "\n";
    if let Some(file) = a.get("--contracts") {
        let text = std::fs::read_to_string(file).unwrap_or_else(|e| crate::die(&format!("{file}: {e}")));
        list_text.push_str(&text);
        specs.extend(text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with("v4:")).map(str::to_string));
    }
    // the pools' tokens (`symbol address decimals peg`): what the door says of a pool's price in whole tokens
    let tokens = a.get("--tokens").map(|f| crate::uni::Tokens::read(f).unwrap_or_else(|e| crate::die(&e))).unwrap_or_default();
    let mut watched: Vec<Watched> = Vec::new();
    for s in &specs {
        let (addr, name) = s.split_once('=').unwrap_or((s, s));
        let address: [u8; 20] = unhex(addr).unwrap_or_else(|| crate::die(&format!("{addr}: an address (0x.. of 20 bytes), then =name if it has one")));
        if !watched.iter().any(|w| w.c.address == address) {
            watched.push(Watched::new(address, name));
        }
    }
    if watched.is_empty() {
        crate::die("--contract 0xADDRESS[=name] once or more, or --contracts FILE");
    }
    if a.has("--calls") && a.get("--rpc").is_none() {
        crate::die("--calls: with --rpc ADDR: they are asked at the door");
    }
    if a.has("--send") && a.get("--rpc").is_none() {
        crate::die("--send: with --rpc ADDR: transactions are taken at the door");
    }
    // (a transaction is held to what the next block's gas costs, reckoned as Ethereum does: these reckon otherwise)
    if a.has("--send") && matches!(chain, 56 | 137) {
        crate::die("--send: not on this chain: what the next block's gas costs is not reckoned as on Ethereum");
    }
    // (a call is run by Ethereum's rules: these have others, and say other things of a block to a contract that asks)
    if a.has("--calls") && matches!(chain, 56 | 137) {
        crate::die("--calls: not on this chain: a call would be run by Ethereum's rules, and it has others");
    }
    if a.valued("--send") {
        crate::die("--send takes no value: a builder or a relay is named with --send-to URL");
    }
    let send_to: Vec<String> = a.all("--send-to").iter().map(|s| s.to_string()).collect();
    if !send_to.is_empty() && !a.has("--send") {
        crate::die("--send-to: with --send: the transactions taken at the door go there too");
    }
    for url in &send_to {
        crate::web::parse(url).unwrap_or_else(|e| crate::die(&format!("--send-to {e}")));
    }

    // the ring, taken for writing first (one writer: no other process can add to it while its history is read) -- one
    // of another chain, or of another size, set aside
    let ring_mb = a.num("--ring-mb", 64) as usize;
    let _ring_lock = ring_path.as_ref().map(|p| lock(&format!("{p}.lock")));
    let mut ring: Option<Writer> = ring_path.as_ref().map(|p| {
        if crate::history::chain_of(p).is_some_and(|c| c != chain) {
            set_aside(p, "it is another chain's");
        }
        Writer::create(Path::new(p), ring_mb << 20).unwrap_or_else(|e| {
            if e.kind() == std::io::ErrorKind::WouldBlock {
                crate::die(&format!("{p}: {e}"));
            }
            set_aside(p, &e.to_string());
            Writer::create(Path::new(p), ring_mb << 20).unwrap_or_else(|e| crate::die(&format!("{p}: {e}")))
        })
    });
    if ring.as_ref().is_some_and(|r| r.max_payload() < 128 << 10) {
        crate::die("--ring-mb: a ring this small cannot carry a contract's code: 1 or more");
    }
    if ring.as_ref().is_some_and(|r| (watched.len() as u64) * 128 > r.capacity() / 8) {
        crate::die(&format!("--ring-mb: {} contracts' HELD records would pass an eighth of the ring", watched.len()));
    }

    // from the file: the contracts it has of those watched. The block the ring brought them to (if it did) is the door's
    // until the first block followed, when every contract is the file's
    let (mut have, mut loaded, mut file_block): (HashSet<[u8; 20]>, Option<(u64, [u8; 32])>, u64) = (HashSet::new(), None, 0);
    let mut loaded_block: Option<Block> = None;
    // the state root of that block (a chain followed by lists fills in the blocks from it to the head by their lists)
    let mut loaded_root = [0u8; 32];
    if let Some(path) = &snapshot {
        let t0 = Instant::now();
        match store::load(path, chain) {
            Ok(l) => {
                let slots = l.contracts.iter().map(|c| c.storage.len()).sum::<usize>();
                let (mut number, mut hash, broken) = (l.number, l.hash, l.broken);
                (file_block, loaded_root) = (l.number, l.state_root);
                println!("{path}: the state of block {} ({}, state root {}): {} contracts, {slots} slots{} [{}]", l.number, short(&l.hash), short(&l.state_root), l.contracts.len(), if broken > 0 { format!("; {broken} whose slots or code were not their account's, left out") } else { String::new() }, ms(t0.elapsed()));
                let mut contracts: HashMap<[u8; 20], Contract> = l.contracts.into_iter().map(|c| (c.address, c)).collect();
                // what the ring told after the file was written: brought onto it, so that the node goes on from the
                // state it last told. A ring whose history does not hold is set aside, and the file's state is taken
                // again: the new ring begins with it
                if let Some(rp) = ring_path.as_ref() {
                    match crate::history::bring(&mut contracts, chain, number, hash, rp, false, &|| true, &mut |_| {}) {
                        Ok(b) if b.held() && b.blocks == 0 && b.forgotten == 0 => {
                            loaded_block = b.last.as_ref().filter(|x| (x.number, x.hash) == (number, hash)).map(|x| Block { number: x.number, hash: x.hash, parent: x.parent, state_root: x.state_root, bal_hash: None, time: x.time, gas_used: 0, base_fee: 0, fields: 0, raw: Default::default() });
                        }
                        Ok(b) if b.held() => {
                            println!("{rp}: {} blocks after the file's brought onto it: the state is block {}'s ({}), as the ring last told it{}", b.blocks, b.number, short(&b.hash), if b.forgotten > 0 { format!("; {} contracts it said HELD are taken from the network again", b.forgotten) } else { String::new() });
                            (number, hash) = (b.number, b.hash);
                            loaded_block = b.last.as_ref().map(|x| Block { number: x.number, hash: x.hash, parent: x.parent, state_root: x.state_root, bal_hash: None, time: x.time, gas_used: 0, base_fee: 0, fields: 0, raw: Default::default() });
                            loaded_root = loaded_block.as_ref().map_or([0; 32], |x| x.state_root);
                        }
                        other => {
                            let why = match &other {
                                Ok(b) => format!("what it told after the file does not hold ({})", b.broke.clone().unwrap_or_else(|| "it was run over while read".to_string())),
                                Err(e) => e.to_string(),
                            };
                            drop(ring.take());
                            set_aside(rp, &why);
                            ring = Some(Writer::create(Path::new(rp), ring_mb << 20).unwrap_or_else(|e| crate::die(&format!("{rp}: {e}"))));
                            // the file's state again, as it was (what was brought onto it let go first)
                            drop(contracts);
                            contracts = match store::load(path, chain) {
                                Ok(l) if (l.number, l.hash) == (number, hash) => l.contracts.into_iter().map(|c| (c.address, c)).collect(),
                                _ => {
                                    println!("{path}: not read again as it was: everything is taken from the network");
                                    file_block = 0;
                                    HashMap::new()
                                }
                            };
                        }
                    }
                }
                let old = board.is_some() && age(path, loaded_block.as_ref()) > of.block * OLD;
                if old {
                    println!("{path}: its state is {} hours old: everything is taken from the network", age(path, loaded_block.as_ref()).as_secs() / 3600);
                    contracts.clear();
                }
                for (_, c) in contracts {
                    if let Some(w) = watched.iter_mut().find(|w| w.c.address == c.address) {
                        have.insert(c.address);
                        w.c = c;
                    }
                }
                loaded = (!old).then_some((number, hash));
                println!("held from the file: {} of the {} watched contracts", have.len(), watched.len());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => println!("{path}: {e}: everything is taken from the network"),
        }
    }
    // a writer began: what came after the ring's last block is of no block; the state is the one just taken
    if let Some(r) = ring.as_mut() {
        let (number, hash) = loaded.unwrap_or((0, [0; 32]));
        let held_now = Some(watched.iter().map(|w| w.c.address).collect());
        if r.publish(rec::START, 0, shard_base::now_ns(), &[&rec::Start { number, hash, chain, held: held_now }.write()]).is_none() {
            crate::die("the ring took no record");
        }
    }

    // a first node says what kind of chain this is: do its headers commit to access lists? (With --heads the blocks
    // come as the consensus layer had them before the fork: no lists.)
    let any = |p: &Peer| p.snap >= 1;
    let (mut pool, got) = early.join().unwrap_or_else(|_| crate::die("the first session's thread failed"));
    let Some(mut first) = got else { return };
    println!("the first session: {} {} -- {} after the first knock ({}); the first dials: {}", first.addr, first.client, ms(t_dial.elapsed()), pool.said(), pool.first_ends.join(", "));
    let mut head = loop {
        match head_of(&mut first) {
            Ok(b) => break b,
            Err(m) => {
                eprintln!("run: no head: {m}");
                let Some(p) = session(&mut pool, &any, !snap_given) else { return };
                first = p;
            }
        }
    };
    // what keeps the copy true: a block's access list wherever its header commits to one (from the fork on), else a
    // walk of the trie nodes that moved (--heal: the walk always). The sessions wanted change with it, at the fork
    let heal = a.has("--heal");
    let lists_on = Arc::new(AtomicBool::new(head.bal_hash.is_some() && !heal && board.is_none()));
    // (where the chain's nodes tell each other of blocks, what several say and its rule lets stand: that is waited for below)
    if board.is_some() {
        head = Block::default();
    }
    // the state the file and the ring brought may be newer than the first node's head (a node behind): followed on
    // from it, ring or no ring (a gossiped block below it is not taken; a list applied over a newer state would leave
    // it a mix of two blocks)
    let loaded_head: Option<Block> = loaded.map(|(n, h)| loaded_block.clone().filter(|b| b.hash == h).unwrap_or(Block { number: n, hash: h, parent: [0; 32], state_root: loaded_root, bal_hash: None, time: 0, gas_used: 0, base_fee: 0, fields: 0, raw: Default::default() }));
    if let Some(lb) = loaded_head.as_ref().filter(|lb| !have.is_empty() && lb.number > head.number) {
        head = lb.clone();
    }
    if !snap_given {
        pool.snaps(if lists_on.load(Relaxed) { &[1, 2] } else { &[1] });
    }
    // a walk asks for trie nodes: snap/1's (a node offered both agrees on snap/2 and gives none). Lists come by eth/71
    // or snap/2, account ranges by either snap
    let good: Arc<dyn Fn(&Peer) -> bool + Send + Sync> = {
        let on = lists_on.clone();
        Arc::new(move |p: &Peer| if on.load(Relaxed) { p.snap >= 1 && p.has_access_lists() } else { p.snap == 1 })
    };
    // (the transactions sent from here: what the nodes tell of them is written down there)
    let looked = a.has("--send").then(|| Arc::new(Lookout::default()));
    let first = if good(&first) {
        if let Some(l) = &looked {
            first.look_out(l.clone());
        }
        Some(first)
    } else {
        first.leave();
        None
    };
    // the crew: the nodes asked, kept by a thread of its own that dials as the pool lets it
    let said = Arc::new(Mutex::new(String::new()));
    let (said_, good_, on_, looked_) = (said.clone(), good.clone(), lists_on.clone(), looked.clone());
    let mut offered = lists_on.load(Relaxed);
    let crew: Arc<Crew<Peer>> = Arc::new(Crew::new(
        a.num("--sessions", of.sessions) as usize,
        first,
        Box::new(move |stop: &AtomicBool| loop {
            if stop.load(Relaxed) {
                return None;
            }
            // the chain went over to lists (the fork): snap/2 offered from now on
            let on = on_.load(Relaxed);
            if on != offered {
                if !snap_given {
                    pool.snaps(if on { &[1, 2] } else { &[1] });
                }
                offered = on;
            }
            let got = pool.session(&*good_);
            *said_.lock().unwrap() = pool.said();
            if let Some(mut p) = got {
                if let Some(l) = &looked_ {
                    p.look_out(l.clone());
                }
                return Some(p);
            }
            eprintln!("run: no node lets this side in ({}): the same nodes again in 30 s", pool.said());
            for _ in 0..30 {
                if stop.load(Relaxed) {
                    return None;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
            pool.again();
        }),
        &STOP,
    ));
    let mut heads = a.get("--heads").map(|path| Heads::open(path, Some(chain)).unwrap_or_else(|e| crate::die(&format!("{path}: {e}"))));
    // where the consensus layer is heard it says where to begin (or the file does, if that is newer)
    if let Some(b) = heads.as_mut().and_then(|h| gossiped(h, &crew)) {
        lists_on.store(b.bal_hash.is_some() && !heal, Relaxed);
        head = loaded_head.clone().filter(|lb| !have.is_empty() && lb.number > b.number).unwrap_or(b);
    }
    println!(
        "chain {chain}: {}; {} contracts watched; kept true by {}; blocks from {}",
        if head.number == 0 { "no block yet".to_string() } else { format!("head {} ({})", head.number, short(&head.hash)) },
        watched.len(),
        if lists_on.load(Relaxed) { "the blocks' access lists" } else { "trie nodes (the blocks' access lists from the first block that has one)" },
        if board.is_some() { "the nodes' own gossip, held to the chain's signatures" } else if heads.is_some() { "the consensus layer's gossip" } else { "the serving node" }
    );

    // every contract the file did not have: whole, from the network. (Contracts taken at different blocks are each
    // their own block's: the first block followed brings all to one.) The node does not give up: a state out of reach
    // is asked again at a newer block, a while later
    let (t0, mut again) = (Instant::now(), 0u32);
    let (mut i, mut downloaded) = (0, 0);
    while i < watched.len() && !STOP.load(Relaxed) {
        if have.contains(&watched[i].c.address) {
            i += 1;
            continue;
        }
        // (three quarters of the time that its nodes have a state: then the take goes on at a newer one)
        let newer = board.as_ref().map(|b| -> Box<dyn Fn(&Block) -> Option<Block>> { Box::new(|than| b.newest(than)) });
        match newer.as_ref().map(|n| n(&head)) {
            Some(Some(b)) => head = b,
            // (none stands yet, or none that is newer than the file's)
            Some(None) if downloaded == 0 => {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            _ => {}
        }
        match whole(&crew, &head, &mut watched[i], chunk, newer.as_deref().map(|n| (n, of.window() * 3 / 4))) {
            Ok(()) => {
                (i, again, downloaded) = (i + 1, 0, downloaded + 1);
            }
            Err(m) => {
                again += 1;
                eprintln!("run: {}: {m}: again at a newer block", watched[i].name);
                std::thread::sleep(Duration::from_secs((again as u64).min(30)));
                let newer = match &board {
                    Some(b) => b.newest(&head),
                    None => heads.as_mut().and_then(|h| gossiped(h, &crew)).or_else(|| newest(&crew, &head).or_else(|_| head_now(&crew)).ok()),
                };
                if let Some(newer) = newer {
                    // (a node behind does not take the head back below what is held; a board gives a lower one only where that one
                    // is not on the chain)
                    if board.is_some() || newer.number > head.number {
                        head = newer;
                    }
                }
            }
        }
    }
    if STOP.load(Relaxed) {
        return;
    }
    let total: usize = watched.iter().map(|w| w.c.storage.len()).sum();
    println!("held: {} contracts, {total} slots ({} from the file) -- {} from the first request", watched.len(), have.len(), ms(t0.elapsed()));
    // the Uniswap pools among them: a v3 pool's tokens proved by its code, a v4 pool's by its id
    let manager: [u8; 20] = unhex(of.pool_manager).unwrap();
    let pools = crate::uni::Pools::of_list(&list_text, manager, &tokens, &|address| watched.iter().find(|w| w.c.address == *address).map(|w| w.c.code.clone()));
    // every pool is said with the first block: that listing has to fit a block's share of the ring with room to spare
    if ring.as_ref().is_some_and(|r| (pools.defs.len() as u64) * 256 > r.capacity() / 16) {
        crate::die(&format!("{} pools are too many for a ring of {ring_mb} MB: their listing would pass a sixteenth of it", pools.defs.len()));
    }
    let unknown: Vec<&str> = pools.defs.iter().filter(|d| d.token1.is_none()).map(|d| d.name.as_str()).take(8).collect();
    println!("{}{}", pools.said(), if unknown.is_empty() { String::new() } else { format!(" ({} ..)", unknown.join(", ")) });

    // contracts taken whole from the network with nothing of them on the ring: said HELD with the first block (a
    // reader asks the door for them). The rest go on from the state the ring last told, by the first block's records
    let fresh: HashSet<[u8; 20]> = watched.iter().map(|w| w.c.address).filter(|a| !have.contains(a)).collect();
    let keys: Vec<[u8; 32]> = watched.iter().map(|w| w.c.key).collect();
    let by_address = watched.iter().enumerate().map(|(i, w)| (w.c.address, i)).collect();
    let publish = |ring: &mut Writer, kind: u16, now: u64, data: &[u8]| {
        if ring.publish(kind, 0, now, &[data]).is_none() {
            crate::die("the ring took no record: what it says would not be whole");
        }
    };
    // who of its validators signed the newest blocks: followed beside, on the same ring, and waited for by nothing here. What it knows
    // by then of whose turn a slot is holds for the blocks that are followed: one that is proved to be another's is not
    let rungs = board.clone().map(|b| -> crate::attest::Say { Box::new(move || b.say()) });
    let attested = rungs.or_else(|| {
        let ring = a.has("--attest").then(|| a.get("--heads").unwrap_or_else(|| crate::die("--attest: with --heads RING: the votes are read there")))?;
        let (say, judge) = crate::attest::follow(a, chain, ring);
        if let Some(h) = heads.as_mut() {
            h.judge = Some(judge);
        }
        Some(say)
    });
    // every contract the file's, brought by the ring to one block: the door answers for that block from now
    let start_head = loaded_block.filter(|_| have.len() == watched.len());
    let held = Arc::new(RwLock::new(Held { chain, head: start_head.clone(), gone: Instant::now(), contracts: watched, by_address, status: String::new(), pools, tokens, attested }));
    // the door; and what is not held, for whoever asks there and for whoever sends (what a block needs of the sessions goes before it)
    let calls = (a.has("--calls") || looked.is_some()).then(|| Calls::new(held.clone(), crew.clone()));
    let answers: Arc<dyn crate::rpc::Answers> = match &calls {
        Some(c) if a.has("--calls") => c.clone(),
        _ => held.clone(),
    };
    let sending = looked.zip(calls.as_ref()).map(|(l, c)| Sending::new(chain, c.clone(), crew.clone(), answers.clone(), send_to, l));
    match (a.get("--rpc"), &sending) {
        (Some(addr), Some(s)) => crate::rpc::serve(addr, s.clone()),
        (Some(addr), None) => crate::rpc::serve(addr, answers),
        (None, _) => {}
    }

    // block after block
    let (mut ways, started) = (Ways::default(), shard_base::now_ns() / 1_000_000_000);
    let mut moves = guess::Moves::new(keys.len());
    let (mut followed, mut between, mut wrong, mut passed, mut first, mut written) = (0u64, 0u64, 0u64, 0u64, true, Instant::now());
    let mut saved_at = file_block;
    let _ = downloaded;
    // the state the ring's next block starts from: the file's block (brought forward by the ring), or none (0)
    let mut base: (u64, [u8; 32]) = loaded.unwrap_or((0, [0; 32]));
    let mut jump: Option<Block> = None;
    // a chain followed by lists, its state from the file at an older block: the first block followed is the head the
    // nodes have now, and the blocks between are filled in by their lists. (A contract taken whole meanwhile, at a
    // block between, comes out the same: a list says each slot's value after the block, not by how much it moved.)
    // (A file's block the chain left -- one at the head's height but another -- is a stretch that does not meet the
    // head's chain: every contract is proved at the head, those unlike it taken whole.)
    if lists_on.load(Relaxed) && !have.is_empty() {
        if let Some(lb) = loaded_head.filter(|lb| lb.hash != head.hash && lb.number <= head.number) {
            jump = Some(std::mem::replace(&mut head, lb));
        }
    }
    // the last blocks followed by their lists, what each changed and what it replaced: blocks the chain leaves are
    // taken back by them
    let mut recent: VecDeque<Done> = VecDeque::new();
    let (mut filled, mut taken_back, mut from_payloads, mut quiet) = (0u64, 0u64, 0u64, false);
    let mut untold = Untold::default();
    // what is held may be of several blocks until the first block applied (the file's, the ring's, the contracts
    // taken whole at heads that moved meanwhile): that block proves every contract, by a walk or by lists
    let mut all_due = true;
    // a block's records, at the most: an eighth of the ring (and no more than a reader takes of one block), so that a
    // block is whole on the ring long after it is written. Past it, its largest contracts are said as HELD
    let max_block_bytes = ((ring_mb << 20) / 8).min(crate::history::MAX_RECORDS / 2 * 128);
    // blocks in a row not applied (`counted`): past three (following the nodes' headers), on to the newest block they have
    let mut blocks_failed = 0u32;
    // where the ring's tail was at the last snapshot written by this run: the ring holds every block since, while
    // less than half of it was written over
    let mut tail_at_save: Option<u64> = None;
    // a contract said HELD since then: the ring does not carry it, and the state is written at stop
    let mut held_since_save = false;
    // the state on its way to the disk
    let mut saving: Option<Saving> = None;
    'blocks: while !STOP.load(Relaxed) {
        if let Some(s) = saving.take_if(|s| s.job.is_finished()) {
            if s.job.join().unwrap_or(false) {
                (saved_at, tail_at_save, held_since_save) = (s.block, s.tail, s.held);
            }
        }
        let found: Vec<Found> = match jump.take() {
            Some(j) => vec![Found { b: j, heard: None, jumped: true, list: None }],
            None if board.is_some() => board.as_ref().and_then(|b| b.next(&head, Duration::from_millis(200))).into_iter().collect(),
            None => match next_blocks(&mut heads, &mut quiet, &crew, &head) {
                Ok(f) => f,
                Err(m) => {
                    eprintln!("run: the next blocks: {m}");
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                }
            },
        };
        for Found { b, heard, jumped, list: given } in found {
            if STOP.load(Relaxed) {
                break 'blocks;
            }
            if heard.is_none() && !jumped && b.number != head.number.saturating_add(1) {
                break;
            }
            // no Ethereum block leaves the state as it was (each writes the beacon roots' contract): a block that names
            // the head's state root is not taken, from wherever it came
            if of.always_changes && b.state_root == head.state_root {
                println!("#{} ({}) names the state root of block {}: passed over", b.number, short(&b.hash), head.number);
                if heard.is_none() {
                    std::thread::sleep(Duration::from_millis(400));
                }
                continue;
            }
            let (t_block, root) = (Instant::now(), b.state_root);
            let (mut last_bytes, mut trips) = (0u64, 0);
            // a block whose header commits to an access list is followed by it (from the fork on): the sessions
            // wanted change with it
            let by_list = b.bal_hash.is_some() && !heal;
            if by_list != lists_on.load(Relaxed) {
                lists_on.store(by_list, Relaxed);
                println!("#{}: {}", b.number, if by_list { "the first block whose header commits to an access list: the chain is followed by its blocks' lists from now on" } else { "a block without an access list: followed by trie nodes again" });
            }
            let from_payload = given.is_some();
            // applied by its list (and those of the blocks between), or by a walk, or every contract proved
            let (mut listed, mut lists) = (false, None);
            let mut changed: Vec<Changed> = if by_list {
                match follow_list(&held, &crew, &mut recent, &mut all_due, &head, &b, given, heard.is_some(), chunk, &mut last_bytes, &mut wrong) {
                    Listed::Applied { changed, filled: f, undone, by_list: l, lists: all } => {
                        (filled, taken_back, listed, lists) = (filled + f, taken_back + undone, l, all);
                        if undone > 0 || f > 0 {
                            println!("#{} ({}): {undone} blocks taken back, {f} filled in by their lists", b.number, short(&b.hash));
                        }
                        changed
                    }
                    miss => {
                        // put back as it was (follow_list did): the head is again the last block whole
                        held.write().unwrap().head = if first { start_head.clone() } else { Some(head.clone()) };
                        match miss {
                            Listed::NotHeld if heard.is_some() => {
                                passed += 1;
                                println!("#{} ({}) was gossiped and no node came to hold its list or its state: passed over", b.number, short(&b.hash));
                                continue;
                            }
                            Listed::NotHeld => match newest(&crew, &b) {
                                Ok(n) if n.number > b.number => {
                                    println!("#{} ({}): no node holds its list or its state any more: on to block {}", b.number, short(&b.hash), n.number);
                                    jump = Some(n);
                                }
                                _ => std::thread::sleep(Duration::from_secs(1)),
                            },
                            Listed::Failed(m) => {
                                eprintln!("run: block {}: {m}: not applied; the state stays block {}'s", b.number, head.number);
                                blocks_failed += 1;
                                if blocks_failed >= 3 && heard.is_none() {
                                    if let Ok(n) = newest(&crew, &b) {
                                        if n.number > b.number {
                                            jump = Some(n);
                                        }
                                    }
                                }
                            }
                            Listed::Applied { .. } => unreachable!(),
                        }
                        continue 'blocks;
                    }
                }
            } else if board.is_some() && blocks_failed >= 3 {
                // three in a row that could not be walked to while their nodes had the state: what is held is too far away from it (the
                // file's, or this side was cut off for a day), and what changed since is taken whole
                println!("#{} ({}): the way to it is too long: the contracts that changed are taken whole", b.number, short(&b.hash));
                match prove_all(&held, &crew, &mut recent, &mut all_due, &b, heard.is_some(), chunk, &mut last_bytes, &mut wrong) {
                    Listed::Applied { changed, .. } => changed,
                    _ => {
                        held.write().unwrap().head = if first { start_head.clone() } else { Some(head.clone()) };
                        eprintln!("run: block {}: not had whole; the state stays block {}'s", b.number, head.number);
                        // (walked to again: it may have been the nodes, or the link)
                        blocks_failed = 0;
                        continue 'blocks;
                    }
                }
            } else {
                // a block without a list (before the fork): the watched accounts by a walk of the account trie, their
                // storage by a walk of the trie nodes that moved
                let (mut asked, mut failed) = (1, 0);
                let mut ahead = of.guess.then(|| guess::Ahead::new(&ways, &keys));
                // (where blocks come fast, for as long as two of them: there is a newer one by then)
                let patient = |asked: i32| if board.is_some() { t_block.elapsed() < 2 * of.block } else { asked < if heard.is_some() { 140 } else { 20 } };
                let got = loop {
                    let walked = accounts::walk(&root, &keys, &mut ways, &mut |places, hashes| match ahead.as_mut() {
                        Some(x) => {
                            let had = x.had.clone();
                            x.accounts(places, hashes, &|i| slots_ahead(&held, &moves, i), &mut |sets, want| guess::ask(&crew, root, sets, want, &had))
                        }
                        None => nodes(&crew, widely(asked), root, places.iter().map(|c| vec![c.clone()]).collect(), hashes.to_vec()),
                    });
                    let had = walked.map(|w| {
                        last_bytes += w.bytes;
                        ways.accounts.iter().map(|acct| acct.clone().unwrap_or_default()).collect::<Vec<_>>()
                    });
                    match had {
                    // the nodes have not run the block yet: asked again in a moment
                    Err(Miss::NoState) if patient(asked) => {
                        asked += 1;
                        std::thread::sleep(Duration::from_millis(if heard.is_some() { 60 } else { 200 }));
                    }
                    Err(Miss::NoState) => break None,
                    // a session failed, or gave what does not check (it is let go): the next race asks others
                    Err(m) if failed < 6 && !STOP.load(Relaxed) => {
                        failed += 1;
                        eprintln!("run: block {}: {m}: asked again", b.number);
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    other => break Some(other),
                }
            };
                let proved = match got {
                Some(Ok(x)) => x,
                None if heard.is_some() => {
                    passed += 1;
                    println!("#{} ({}) was gossiped and no node came to hold its state: passed over", b.number, short(&b.hash));
                    continue;
                }
                None => {
                    // a block named by the nodes whose state they no longer hold: on to the newest they have
                    match newest(&crew, &b) {
                        Ok(n) if n.number > b.number => {
                            println!("#{} ({}): no node holds its state any more: on to block {}", b.number, short(&b.hash), n.number);
                            jump = Some(n);
                        }
                        _ => std::thread::sleep(Duration::from_secs(1)),
                    }
                    continue 'blocks;
                }
                Some(Err(m)) => {
                    eprintln!("run: block {}: {m}: the next block is waited for, and walked to", b.number);
                    blocks_failed += counted(&m, board.is_some());
                    if blocks_failed >= 3 && heard.is_none() {
                        if let Ok(n) = newest(&crew, &b) {
                            if n.number > b.number {
                                jump = Some(n);
                            }
                        }
                    }
                    continue 'blocks;
                }
            };

            // the block, applied as one change: every contract's storage remembers what it changes and is put back as
            // it was if any part fails (the state stays the last block's, whole)
            let (mut changed, mut code_due, mut undo): (Vec<Changed>, Vec<usize>, Undo) = (Vec::new(), Vec::new(), Undo::default());
            if let Err(m) = apply_walk(&held, &crew, &b, &proved, &mut changed, &mut wrong, &mut last_bytes, &mut code_due, &mut undo, ahead.as_mut()) {
                // put back as it was: the head is again the last block whole
                {
                    let mut g = held.write().unwrap();
                    undo.restore(&mut g);
                    g.head = if first { start_head.clone() } else { Some(head.clone()) };
                }
                eprintln!("run: block {}: not applied; the state stays block {}'s", b.number, head.number);
                blocks_failed += counted(&m, board.is_some());
                if blocks_failed >= 3 && heard.is_none() {
                    if let Ok(n) = newest(&crew, &b) {
                        if n.number > b.number {
                            jump = Some(n);
                        }
                    }
                }
                continue 'blocks;
            }
            // contracts whose code changed: their new code, by its hash -- a block is not applied without it (asked
            // again with the next block: the nodes that have not run the block yet have not the code either)
            let mut coded = true;
            for i in code_due {
                let (hash, has, was_code) = {
                    let g = held.read().unwrap();
                    (g.contracts[i].c.account.code_hash, g.contracts[i].c.account.has_code(), g.contracts[i].c.code.clone())
                };
                let Some(code) = (if has { code_of(&crew, hash) } else { Some(Vec::new()) }) else {
                    coded = false;
                    break;
                };
                let mut g = held.write().unwrap();
                let w = &mut g.contracts[i];
                undo.codes.push((i, was_code));
                w.c.code = code.clone();
                match changed.iter_mut().find(|c| c.address == w.c.address) {
                    Some(c) => c.code = Some(code),
                    None => changed.push(Changed { address: w.c.address, account: Some(w.c.account.clone()), slots: Vec::new(), code: Some(code) }),
                }
            }
            if !coded {
                {
                    let mut g = held.write().unwrap();
                    undo.restore(&mut g);
                    g.head = if first { start_head.clone() } else { Some(head.clone()) };
                }
                eprintln!("run: block {}: a contract's new code was not had: not applied; the state stays block {}'s", b.number, head.number);
                // (the nodes had not run the block, or did not answer: the way to it is no shorter by taking it whole)
                blocks_failed += counted(&Miss::Peer(Fail::Timeout), board.is_some());
                // following the nodes' headers, a later block may not need it (with the gossip, the next gossiped
                // block is tried as it comes: only the consensus layer's blocks are followed)
                if blocks_failed >= 3 && heard.is_none() {
                    if let Ok(n) = newest(&crew, &b) {
                        if n.number > b.number {
                            jump = Some(n);
                        }
                    }
                }
                continue 'blocks;
            }
            // every contract walked to the block's roots: one block's state, and nothing kept to take it back by
            trips = ahead.map_or(0, |x| x.trips);
            recent.clear();
            all_due = false;
            for c in changed.iter().filter(|_| of.guess) {
                moves.note(held.read().unwrap().by_address[&c.address], c.slots.iter().map(|(k, _)| *k));
            }
            changed
            };
            blocks_failed = 0;
            if let Some(x) = &board {
                x.held(&b);
            }
            if from_payload {
                from_payloads += 1;
            }

            // told: what the block changed, then the block; and the change is kept
            let turned = b.parent != base.1;
            if turned && !first {
                between += b.number.saturating_sub(head.number.saturating_add(1));
            }
            let now = shard_base::now_ns();
            let slots_changed: usize = changed.iter().map(|c| c.slots.len()).sum();
            {
                let mut g = held.write().unwrap();
                for w in g.contracts.iter_mut() {
                    w.c.storage.commit();
                }
                if let Some(c) = &calls {
                    c.applied(&head.hash, &b, lists.take());
                }
                g.head = Some(b.clone());
                if let Some(ring) = ring.as_mut() {
                    // HELD: the ring does not carry the contract at this block (a reader forgets it and asks the door) --
                    // a contract taken fresh, with the first block; and a block whose records would be too many for the
                    // ring (a long stretch walked at once): its largest contracts, nothing else of them
                    // the pools whose own words the block changed (every pool with the first block): said after the
                    // slots, from the state as it now is -- whatever of their contracts the ring carries
                    let mut touched: HashMap<usize, u32> = if first { (0..g.pools.defs.len()).map(|i| (i, rec::POOL_ALL)).collect() } else { HashMap::new() };
                    for c in &changed {
                        g.pools.touched(&c.address, &mut c.slots.iter().map(|(k, _)| *k), &mut touched);
                    }
                    let bytes = |c: &Changed| c.slots.len() * 128 + c.code.as_ref().map_or(0, |x| x.len()) + 192;
                    let mut held_now: HashSet<[u8; 20]> = if first { fresh.clone() } else { HashSet::new() };
                    let mut total: usize = changed.iter().filter(|c| !held_now.contains(&c.address)).map(bytes).sum();
                    if total > max_block_bytes {
                        let mut by_size: Vec<&Changed> = changed.iter().filter(|c| !held_now.contains(&c.address)).collect();
                        by_size.sort_by_key(|c| std::cmp::Reverse(bytes(c)));
                        for c in by_size {
                            if total <= max_block_bytes {
                                break;
                            }
                            total -= bytes(c);
                            held_now.insert(c.address);
                        }
                    }
                    for w in g.contracts.iter().filter(|w| held_now.contains(&w.c.address)) {
                        publish(ring, rec::HELD, now, &rec::Held { number: b.number, address: w.c.address, slots: w.c.storage.len() as u64, storage_root: w.c.account.storage_root }.write());
                        held_since_save = true;
                        if let Some(s) = &mut saving {
                            s.held = true;
                        }
                    }
                    changed.retain(|c| !held_now.contains(&c.address));
                    for c in &changed {
                        if let Some(acct) = &c.account {
                            publish(ring, rec::ACCOUNT, now, &rec::Account { number: b.number, address: c.address, nonce: acct.nonce, balance: word(&acct.balance), storage_root: acct.storage_root, code_hash: acct.code_hash }.write());
                        }
                        if let Some(code) = &c.code {
                            publish(ring, rec::CODE, now, &rec::Code { number: b.number, address: c.address, code: code.clone() }.write());
                        }
                        for (key, value) in &c.slots {
                            publish(ring, rec::SLOT, now, &rec::Slot { number: b.number, address: c.address, key: *key, value: *value }.write());
                        }
                    }
                    let mut touched: Vec<(usize, u32)> = touched.into_iter().collect();
                    touched.sort_unstable();
                    for (i, flags) in touched {
                        let d = &g.pools.defs[i];
                        let Some(at) = g.by_address.get(&d.holder) else { continue };
                        let s = d.state(&g.contracts[*at].c);
                        let p = rec::Pool { number: b.number, holder: d.holder, id: d.id, flags, sqrt_price: s.sqrt_price, tick: s.tick, liquidity: s.liquidity, fee_growth0: s.fee_growth0, fee_growth1: s.fee_growth1, lp_fee: s.lp_fee, protocol_fee: s.protocol_fee };
                        publish(ring, rec::POOL, now, &p.write());
                    }
                    let flags = if heard.is_some() { rec::FROM_GOSSIP } else { 0 } | if turned { rec::NOT_THE_CHILD } else { 0 } | if listed { rec::BY_LIST } else { 0 } | if from_payload { rec::FROM_PAYLOAD } else { 0 };
                    publish(ring, rec::BLOCK, now, &rec::Block { chain, number: b.number, time: b.time, hash: b.hash, parent: b.parent, state_root: b.state_root, flags, changed: changed.len() as u32, base_number: base.0, base_hash: base.1, base_fee: b.base_fee }.write());
                }
                (followed, first, base) = (followed + 1, false, (b.number, b.hash));
                let last_ms = t_block.elapsed().as_millis();
                let slots: usize = g.contracts.iter().map(|w| w.c.storage.len()).sum();
                let clean = |s: &str| s.chars().filter(|c| c.is_ascii_graphic() && *c != '"' && *c != '\\').take(40).collect::<String>();
                let sessions: Vec<String> = crew
                    .seen()
                    .iter()
                    .map(|x| format!("{{\"node\":\"{}\",\"client\":\"{}\",\"eth\":{},\"snap\":{},\"lists\":{},\"rtt_ms\":{},\"wins\":{},\"secs\":{}}}", x.tag.addr, clean(&x.tag.client), x.tag.eth, x.tag.snap, x.tag.lists, x.rtt_ms.map_or("null".to_string(), |r| format!("{r:.0}")), x.wins, x.secs))
                    .collect();
                let (joined, culled) = crew.counts();
                g.status = format!(
                    "{{\"chain\":{chain},\"head\":{},\"hash\":\"0x{}\",\"state_root\":\"0x{}\",\"head_time\":{},\"contracts\":{},\"slots\":{slots},\"blocks_followed\":{followed},\"blocks_between\":{between},\"blocks_filled\":{filled},\"blocks_taken_back\":{taken_back},\"from_payloads\":{from_payloads},\"gossiped_never_held\":{passed},\"walked_again\":{wrong},\"last_block_ms\":{last_ms},\"last_block_bytes\":{last_bytes},\"by\":\"{}\",\"heads\":\"{}\",\"sessions\":[{}],\"sessions_taken\":{joined},\"sessions_let_go\":{culled},\"snapshot_block\":{saved_at},\"build\":\"{}\",\"started\":{started},\"at\":{}{}{}{}{}}}",
                    b.number,
                    hex(&b.hash),
                    hex(&b.state_root),
                    b.time,
                    g.contracts.len(),
                    if listed { "access lists" } else if by_list { "access lists (every contract proved)" } else { "trie nodes" },
                    match (heads.is_some(), quiet) {
                        _ if board.is_some() => "peers",
                        (true, false) => "gossip",
                        (true, true) => "node (the gossip silent)",
                        _ => "node",
                    },
                    sessions.join(","),
                    crate::BUILD,
                    now / 1_000_000_000,
                    calls.as_ref().filter(|_| a.has("--calls")).map_or(String::new(), |c| format!(",\"calls\":{}", c.say())),
                    board.as_ref().map_or(String::new(), |b| format!(",\"attested\":{}", b.say())),
                    sending.as_ref().map_or(String::new(), |s| format!(",\"sending\":{}", s.say())),
                    heads.as_ref().filter(|h| h.judge.is_some()).map_or(String::new(), |h| format!(",\"proposers\":{}", h.judged.say()))
                );
                if let Some(path) = &status_file {
                    let tmp = format!("{path}.tmp");
                    let _ = std::fs::write(&tmp, &g.status).and_then(|_| std::fs::rename(&tmp, path));
                }
            }
            if let Some(c) = &calls {
                c.wake();
            }
            if let Some(s) = &sending {
                s.wake();
            }
            // (a header's own time is whole seconds; some chains say it finer elsewhere)
            let time = board.as_ref().map_or(b.time as f64, |x| x.time(&b));
            let after = |ns: u64| ns as f64 / 1e9 - time;
            // a line of its own: where blocks come slowly, and wherever one is not simply the next
            let own = turned || followed == 1 || b.time.saturating_sub(head.time) >= APART || a.has("--verbose");
            if !own {
                if let Some(line) = untold.one(b.number, after(now), slots_changed, last_bytes, Instant::now()) {
                    println!("{line}");
                }
            } else {
                println!(
                    "#{} ({}) {} {:.2} s after its time{}: {} contracts changed, {slots_changed} slots; {} in {}{}",
                    b.number,
                    short(&b.hash),
                    if from_payload { "its payload gossiped" } else if heard.is_some() { "gossiped" } else { "seen" },
                    after(heard.unwrap_or(now)),
                    if turned && followed > 1 { " -- not the child of the block before" } else { "" },
                    changed.len(),
                    size(last_bytes),
                    ms(t_block.elapsed()),
                    if trips > 0 { format!(" ({trips} round trips)") } else { String::new() }
                );
            }
            head = b;

            // the state on disk, now and then
            if let (Some(path), true, true) = (&snapshot, saving.is_none(), written.elapsed() >= every) {
                written = Instant::now();
                saving = save(path, &held, &head).map(|job| Saving { block: head.number, tail: ring.as_ref().map(|r| r.tail()), held: false, job });
            }
        }
    }
    // told to stop: the state (the last block applied whole) is written -- unless a ring holds every block since this
    // run last wrote it (less than half the ring written since): the next run brings the file onto them, so the
    // sessions are let go at once, and the room they leave is still free when the next run knocks
    if let Some(s) = saving {
        if s.job.join().unwrap_or(false) {
            (tail_at_save, held_since_save) = (s.tail, s.held);
        }
    }
    let covered = match (ring.as_ref(), tail_at_save) {
        (Some(r), Some(t)) => r.tail().saturating_sub(t) <= r.capacity() / 2 && !held_since_save,
        _ => false,
    };
    if let (Some(path), false, false) = (&snapshot, first, covered && !a.has("--save-at-stop")) {
        let _ = save(path, &held, &head).map(|job| job.join());
    }
    println!("stopped at block {} ({}): {followed} blocks followed, {between} passed between ({filled} of them filled in by their lists), {taken_back} taken back, {passed} gossiped and never held, {wrong} walked again; {}", head.number, short(&head.hash), said.lock().unwrap());
    if let Some(h) = heads.as_ref().filter(|h| h.judge.is_some()) {
        println!("of the gossiped blocks {} were signed by the validators whose turns they were, {} were not and were not followed; of {} it was not known", h.judged.signed, h.judged.refused, h.judged.unknown);
    }
}

/// What a block changed of the held contracts besides their storage (which each trie remembers itself), to put back
/// if the block cannot be applied whole.
#[derive(Default)]
struct Undo {
    accounts: Vec<(usize, Account)>,
    codes: Vec<(usize, Vec<u8>)>,
    /// Contracts taken whole again at the block: the one they replaced, as the ring last told it.
    replaced: Vec<(usize, Contract)>,
}

impl Undo {
    /// Everything put back as it was before the block.
    fn restore(self, g: &mut Held) {
        for w in g.contracts.iter_mut() {
            w.c.storage.rollback();
        }
        for (i, c) in self.replaced.into_iter().rev() {
            g.contracts[i].c = c;
        }
        for (i, a) in self.accounts.into_iter().rev() {
            g.contracts[i].c.account = a;
        }
        for (i, code) in self.codes.into_iter().rev() {
            g.contracts[i].c.code = code;
        }
    }
}

/// A path as the file it names: links followed (a link to nothing too: the file it will make), the folder made
/// absolute.
fn real_path(p: &str) -> String {
    let mut path = std::path::PathBuf::from(p);
    for _ in 0..16 {
        match std::fs::read_link(&path) {
            Ok(to) if to.is_absolute() => path = to,
            Ok(to) => path = path.parent().unwrap_or(Path::new(".")).join(to),
            Err(_) => break,
        }
    }
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|e| crate::die(&format!("{}: {e}", dir.display())));
    dir.join(path.file_name().unwrap_or_default()).to_string_lossy().into_owned()
}

/// `path` locked for this process (`flock`, let go when it ends): one node per ring, before the ring is looked at.
pub(crate) fn lock(path: &str) -> std::fs::File {
    lock_for(path, "another node writes this ring")
}

/// A lock file held for the life of the process (`why`: what is said if another holds it).
pub(crate) fn lock_for(path: &str, why: &str) -> std::fs::File {
    use std::os::unix::io::AsRawFd;
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path).unwrap_or_else(|e| crate::die(&format!("{path}: {e}")));
    // SAFETY: flock on a descriptor we own
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        crate::die(&format!("{path}: {why}"));
    }
    f
}

/// A ring that cannot be gone on with (another chain's, another size, a history that does not hold) moved aside, so
/// that a new one begins at its place (one set aside before is let go).
fn set_aside(path: &str, why: &str) {
    let aside = format!("{path}.set-aside");
    match std::fs::rename(path, &aside) {
        Ok(()) => println!("{path}: set aside as {aside}: {why}"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => crate::die(&format!("{path}: {why}, and it could not be set aside: {e}")),
    }
}

/// What a contract's storage differs by between `old` and `new`, as the ring says it: a slot's key and its value
/// after (zero: nothing there).
fn differences(old: &mut Contract, new: &mut Contract) -> Vec<([u8; 32], [u8; 32])> {
    old.storage.diff(&mut new.storage).into_iter().filter_map(|(k, v)| Some((k[..].try_into().ok()?, v.as_deref().and_then(slot_word).unwrap_or([0; 32])))).collect()
}

/// What following a block by its access list came to.
enum Listed {
    /// Applied: what it changed (to tell), the blocks between filled in by their lists, the blocks taken back, and
    /// whether by lists (or, `prove_all`, by proving every contract and taking those that changed whole). `lists`: those
    /// that led from the state before to this one, the oldest first, if nothing was taken back.
    Applied { changed: Vec<Changed>, filled: u64, undone: u64, by_list: bool, lists: Option<Vec<Vec<u8>>> },
    /// What it needs (its list, the accounts' proofs) the nodes do not hold: not yet, or no more. Nothing changed.
    NotHeld,
    /// It could not be applied: a session failed, an answer did not check, a contract could not be had whole.
    /// Nothing changed.
    Failed(Miss),
}

/// The last blocks followed by their lists that are kept, to be taken back if the chain leaves them.
const KEEP_DONE: usize = 64;
/// The most blocks filled in by their lists at once (~3.4 hours of mainnet): past it every contract is proved
/// instead, and those that changed taken whole.
const MAX_GAP: usize = 1024;
/// Lists asked of a node at once (a mainnet list is ~100 KB; a node holds an answer to ~2 MB).
const LISTS_AT_ONCE: usize = 16;
/// Contracts whose proofs are asked with a block's list: those the last two blocks changed, at the most this many.
const HOT_MAX: usize = 32;

/// What one block followed by its list did to the held contracts: each slot it wrote with what the slot held before
/// (its key as the trie keys it; None: nothing), the accounts and code it changed as they were before it.
#[derive(Clone, Default)]
struct Done {
    number: u64,
    hash: [u8; 32],
    parent: [u8; 32],
    slots: Vec<(usize, [u8; 32], Option<Box<[u8]>>)>,
    accounts: Vec<(usize, Account)>,
    codes: Vec<(usize, Vec<u8>)>,
}

/// Everything one step changed, in order, with what it replaced: put back whole if the step fails; what it differs
/// by from the state before it is what the ring is told.
#[derive(Default)]
struct Step {
    slots: Vec<(usize, [u8; 32], Option<Box<[u8]>>)>,
    accounts: Vec<(usize, Account)>,
    codes: Vec<(usize, Vec<u8>)>,
    /// Contracts taken whole in the step, and the contract each replaced (as it was before the step).
    replaced: Vec<(usize, Contract)>,
}

/// A slot of `c` set back to what it held (`None`: nothing).
fn put_back(c: &mut Contract, key: &[u8; 32], v: &Option<Box<[u8]>>) {
    match v {
        Some(v) => {
            c.storage.insert(key, v);
        }
        None => {
            c.storage.remove(key);
        }
    }
}

impl Step {
    /// Everything put back as it was before the step.
    fn rollback(self, g: &mut Held) {
        for (i, c) in self.replaced.into_iter().rev() {
            g.contracts[i].c = c;
        }
        for (i, key, old) in self.slots.into_iter().rev() {
            put_back(&mut g.contracts[i].c, &key, &old);
        }
        for (i, a) in self.accounts.into_iter().rev() {
            g.contracts[i].c.account = a;
        }
        for (i, code) in self.codes.into_iter().rev() {
            g.contracts[i].c.code = code;
        }
    }

    /// One contract put back as it was before the step, and its part taken out of the step.
    fn rollback_one(&mut self, g: &mut Held, i: usize) {
        let c = &mut g.contracts[i].c;
        for (_, key, old) in self.slots.iter().rev().filter(|(j, _, _)| *j == i) {
            put_back(c, key, old);
        }
        if let Some((_, a)) = self.accounts.iter().find(|(j, _)| *j == i) {
            c.account = a.clone();
        }
        if let Some((_, code)) = self.codes.iter().find(|(j, _)| *j == i) {
            c.code = code.clone();
        }
        self.slots.retain(|(j, _, _)| *j != i);
        self.accounts.retain(|(j, _)| *j != i);
        self.codes.retain(|(j, _)| *j != i);
    }

    /// What the step changed, as the ring is told it: for each contract it touched, the slots whose value is not what
    /// it was before the step (their values after; zero: cleared), and its account and code if they are not.
    fn told(&self, g: &Held) -> Vec<Changed> {
        let mut before: HashMap<(usize, [u8; 32]), Option<&[u8]>> = HashMap::new();
        let mut keys_of: std::collections::BTreeMap<usize, Vec<[u8; 32]>> = std::collections::BTreeMap::new();
        for (i, key, old) in &self.slots {
            if let std::collections::hash_map::Entry::Vacant(e) = before.entry((*i, *key)) {
                e.insert(old.as_deref());
                keys_of.entry(*i).or_default().push(*key);
            }
        }
        let mut accounts: HashMap<usize, &Account> = HashMap::new();
        for (i, a) in &self.accounts {
            accounts.entry(*i).or_insert(a);
        }
        let mut codes: HashMap<usize, &Vec<u8>> = HashMap::new();
        for (i, c) in &self.codes {
            codes.entry(*i).or_insert(c);
        }
        let all: BTreeSet<usize> = keys_of.keys().chain(accounts.keys()).chain(codes.keys()).copied().collect();
        let mut out = Vec::new();
        for i in all {
            let c = &g.contracts[i].c;
            let slots: Vec<([u8; 32], [u8; 32])> = keys_of
                .get(&i)
                .map(|ks| ks.iter().filter(|k| c.storage.get(&k[..]) != before[&(i, **k)]).map(|k| (*k, c.storage.get(&k[..]).and_then(slot_word).unwrap_or([0; 32]))).collect())
                .unwrap_or_default();
            let account = accounts.get(&i).filter(|a| ***a != c.account).map(|_| c.account.clone());
            let code = codes.get(&i).filter(|x| ***x != c.code).map(|_| c.code.clone());
            if !slots.is_empty() || account.is_some() || code.is_some() {
                out.push(Changed { address: c.address, account, slots, code });
            }
        }
        out
    }
}

/// A block's list applied to the held contracts it changes, each change noted in the block's `Done` and in the step.
fn apply_bal(g: &mut Held, bal: &Bal, d: &mut Done, step: &mut Step) {
    for ch in bal.accounts() {
        let Some(&i) = g.by_address.get(&ch.address) else { continue };
        if !ch.changed() {
            continue;
        }
        let c = &mut g.contracts[i].c;
        d.accounts.push((i, c.account.clone()));
        step.accounts.push((i, c.account.clone()));
        if ch.code().is_some() {
            d.codes.push((i, c.code.clone()));
            step.codes.push((i, c.code.clone()));
        }
        for (slot, _) in ch.writes() {
            let key = keccak256(&slot);
            let old: Option<Box<[u8]>> = c.storage.get(&key).map(Box::from);
            d.slots.push((i, key, old.clone()));
            step.slots.push((i, key, old));
        }
        c.apply(&ch);
    }
}

/// A block taken back: what it changed put back as it was, its last change first, each noted in the step.
fn undo_done(g: &mut Held, d: Done, step: &mut Step) {
    for (i, key, old) in d.slots.into_iter().rev() {
        let c = &mut g.contracts[i].c;
        step.slots.push((i, key, c.storage.get(&key).map(Box::from)));
        put_back(c, &key, &old);
    }
    for (i, a) in d.accounts.into_iter().rev() {
        step.accounts.push((i, std::mem::replace(&mut g.contracts[i].c.account, a)));
    }
    for (i, code) in d.codes.into_iter().rev() {
        step.codes.push((i, std::mem::replace(&mut g.contracts[i].c.code, code)));
    }
}

/// The contracts the last two blocks followed changed (`HOT_MAX` at the most): their proofs are asked with the next
/// block's list, since a block mostly changes the same few.
fn hot_of(recent: &VecDeque<Done>) -> Vec<usize> {
    let s: BTreeSet<usize> = recent.iter().rev().take(2).flat_map(|d| d.accounts.iter().map(|(i, _)| *i)).collect();
    s.into_iter().take(HOT_MAX).collect()
}

/// `f` asked again while the nodes do not hold what it asks (`tries` times, `pause` apart), and after a failed session
/// or an answer that did not check (six times: the next race asks others).
fn retry<T>(tries: u32, pause: Duration, f: &mut dyn FnMut() -> Result<T, Miss>) -> Result<T, Miss> {
    let (mut asked, mut failed) = (1, 0);
    loop {
        match f() {
            Err(Miss::NoState) if asked < tries && !STOP.load(Relaxed) => {
                asked += 1;
                std::thread::sleep(pause);
            }
            Err(m @ (Miss::Peer(_) | Miss::Bad(_))) if failed < 6 && !STOP.load(Relaxed) => {
                failed += 1;
                eprintln!("run: {m}: asked again");
                std::thread::sleep(Duration::from_millis(100));
            }
            other => return other,
        }
    }
}

/// The accounts at `keys` in the state under `root`, each proved (no account: the empty one), and with them (`list`:
/// a block's hash and its header's list hash) that block's list -- one round trip, raced. With the bytes it took.
#[allow(clippy::type_complexity)]
fn accounts_at(crew: &Crew<Peer>, root: [u8; 32], keys: &Arc<Vec<[u8; 32]>>, list: Option<([u8; 32], [u8; 32])>) -> Result<(Vec<Account>, Option<Vec<u8>>, u64), Miss> {
    let k = keys.clone();
    crew.race(2, true, Arc::new(move |p: &mut Peer| sync::ask_block(p, &root, &k, list.map(|(h, _)| h))), &mut |answers: Vec<Vec<u8>>| {
        let n: u64 = answers.iter().map(|x| x.len() as u64).sum();
        let (accounts, l) = sync::read_block(&root, keys, list, answers)?;
        Ok((accounts.into_iter().map(|(a, _)| a.unwrap_or_default()).collect(), l, n))
    })
}

/// The blocks from the state held to `b`: the nodes' headers from `b`'s parent back, until one whose parent is a
/// state the held one can be brought back to -- the head, or the parent of one of the last blocks followed by their
/// lists -- each header one below the one before and the anchor at its height. Returns how many of those to take back
/// and the blocks to fill in, oldest first. `None`: none within `MAX_GAP` blocks, or a header on the way without a list
/// (a stretch from before the fork).
fn ancestry(crew: &Crew<Peer>, b: &Block, head: &Block, recent: &VecDeque<Done>) -> Result<Option<(usize, Vec<Block>)>, Miss> {
    // each state that can be had back: its height, and how many of the last blocks to take back for it
    let mut anchors: HashMap<[u8; 32], (u64, usize)> = HashMap::from([(head.hash, (head.number, 0))]);
    let mut lowest = head.number;
    if recent.back().is_some_and(|d| d.hash == head.hash) {
        for (k, d) in recent.iter().rev().enumerate() {
            let n = d.number.saturating_sub(1);
            anchors.entry(d.parent).or_insert((n, k + 1));
            lowest = lowest.min(n);
        }
    }
    let at = |hash: &[u8; 32], number: u64| anchors.get(hash).filter(|(n, _)| *n == number).map(|(_, k)| *k);
    let Some(parent_number) = b.number.checked_sub(1) else { return Ok(None) };
    if let Some(k) = at(&b.parent, parent_number) {
        return Ok(Some((k, Vec::new())));
    }
    // a parent at or below the lowest state that can be had back, and not one of them: nothing further back can be
    if parent_number <= lowest {
        return Ok(None);
    }
    let (mut gap, mut next, mut next_number): (Vec<Block>, [u8; 32], u64) = (Vec::new(), b.parent, parent_number);
    while gap.len() < MAX_GAP && !STOP.load(Relaxed) {
        let (ask, ask_number) = (next, next_number);
        let got = crew.race(2, false, Arc::new(move |p: &mut Peer| p.headers(Start::Hash(ask), 192, true, WAIT)), &mut |raws: Vec<Vec<u8>>| {
            let mut out: Vec<Block> = Vec::with_capacity(raws.len());
            for raw in &raws {
                let h = chain::read(raw).ok_or(Miss::Bad("a header that does not read"))?;
                let want = match out.last() {
                    None => Some((ask, ask_number)),
                    Some(l) => l.number.checked_sub(1).map(|n| (l.parent, n)),
                };
                if want != Some((h.hash, h.number)) {
                    return Err(Miss::Bad("headers that are not a chain back from the one asked for"));
                }
                out.push(h);
            }
            if out.is_empty() {
                Err(Miss::NoState)
            } else {
                Ok(out)
            }
        })?;
        for h in got {
            if h.bal_hash.is_none() {
                return Ok(None);
            }
            let (parent, number) = (h.parent, h.number);
            gap.push(h);
            let Some(pn) = number.checked_sub(1) else { return Ok(None) };
            if let Some(k) = at(&parent, pn) {
                gap.reverse();
                return Ok(Some((k, gap)));
            }
            if pn <= lowest || gap.len() >= MAX_GAP {
                return Ok(None);
            }
            (next, next_number) = (parent, pn);
        }
    }
    Ok(None)
}

/// The lists of `blocks`, each the one its header commits to: asked `LISTS_AT_ONCE` at a time and raced. A node may
/// give fewer than asked (from the end): the rest are asked again.
fn lists_of(crew: &Crew<Peer>, blocks: &[Block], bytes: &mut u64) -> Result<Vec<Vec<u8>>, Miss> {
    let mut out: Vec<Vec<u8>> = Vec::with_capacity(blocks.len());
    let mut dry = 0;
    while out.len() < blocks.len() && !STOP.load(Relaxed) {
        let batch = &blocks[out.len()..(out.len() + LISTS_AT_ONCE).min(blocks.len())];
        let hashes: Vec<[u8; 32]> = batch.iter().map(|b| b.hash).collect();
        let wants: Vec<Option<[u8; 32]>> = batch.iter().map(|b| b.bal_hash).collect();
        let got = crew.race(2, false, Arc::new(move |p: &mut Peer| p.access_lists(&hashes, WAIT)), &mut |lists: Vec<Option<Vec<u8>>>| {
            if lists.len() > wants.len() {
                return Err(Miss::Bad("more access lists than were asked for"));
            }
            let mut ok = Vec::new();
            for (l, want) in lists.into_iter().zip(&wants) {
                match l {
                    Some(raw) if Some(keccak256(&raw)) == *want => ok.push(raw),
                    Some(_) => return Err(Miss::Bad("an access list that is not its header's")),
                    None => break,
                }
            }
            if ok.is_empty() {
                Err(Miss::NoState)
            } else {
                Ok(ok)
            }
        });
        match got {
            Ok(l) => {
                *bytes += l.iter().map(|x| x.len() as u64).sum::<u64>();
                out.extend(l);
                dry = 0;
            }
            Err(Miss::NoState) if dry < 3 => {
                dry += 1;
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(m) => return Err(m),
        }
    }
    if out.len() < blocks.len() {
        return Err(Miss::NoState);
    }
    Ok(out)
}

/// Contracts `again` taken whole at `b` in place of what is held: what each differs by from the state before the
/// step is told (`out`). False: one could not be had (the caller puts the step back).
#[allow(clippy::too_many_arguments)]
fn take_again(held: &Arc<RwLock<Held>>, crew: &Crew<Peer>, b: &Block, again: &[usize], step: &mut Step, out: &mut Vec<Changed>, chunk: u64, wrong: &mut u64, why: &str) -> bool {
    for &i in again {
        *wrong += 1;
        let (address, name) = {
            let g = held.read().unwrap();
            (g.contracts[i].c.address, g.contracts[i].name.clone())
        };
        eprintln!("run: block {}: {name} {why}: taken whole again", b.number);
        let mut fresh = Watched::new(address, &name);
        if whole(crew, b, &mut fresh, chunk, None).is_err() {
            return false;
        }
        let mut g = held.write().unwrap();
        // what it differs by from the state last told: the step's part of it undone first; told only where it differs
        step.rollback_one(&mut g, i);
        let w = &mut g.contracts[i];
        let slots = differences(&mut w.c, &mut fresh.c);
        let account = (fresh.c.account != w.c.account).then(|| fresh.c.account.clone());
        let code = (fresh.c.code != w.c.code).then(|| fresh.c.code.clone());
        if !slots.is_empty() || account.is_some() || code.is_some() {
            out.push(Changed { address, account, slots, code });
        }
        step.replaced.push((i, std::mem::replace(&mut w.c, fresh.c)));
    }
    true
}

/// The held state brought to `b` without the lists between: every contract's account proved against `b`'s state
/// root, and each that is not the chain's taken whole there.
#[allow(clippy::too_many_arguments)]
fn prove_all(held: &Arc<RwLock<Held>>, crew: &Crew<Peer>, recent: &mut VecDeque<Done>, all_due: &mut bool, b: &Block, heard: bool, chunk: u64, bytes: &mut u64, wrong: &mut u64) -> Listed {
    let (tries, pause) = if heard { (140, Duration::from_millis(60)) } else { (20, Duration::from_millis(200)) };
    let keys: Arc<Vec<[u8; 32]>> = Arc::new(held.read().unwrap().contracts.iter().map(|w| w.c.key).collect());
    let accounts = match retry(tries, pause, &mut || accounts_at(crew, b.state_root, &keys, None)) {
        Ok((a, _, n)) => {
            *bytes += n;
            a
        }
        Err(Miss::NoState) => return Listed::NotHeld,
        Err(m) => return Listed::Failed(m),
    };
    let again: Vec<usize> = {
        let mut g = held.write().unwrap();
        g.let_go();
        accounts.iter().enumerate().filter(|(i, a)| g.contracts[*i].c.account != **a).map(|(i, _)| i).collect()
    };
    let (mut step, mut changed) = (Step::default(), Vec::new());
    if !take_again(held, crew, b, &again, &mut step, &mut changed, chunk, wrong, "changed in the blocks not followed by their lists") {
        step.rollback(&mut held.write().unwrap());
        return Listed::Failed(Miss::Bad("a contract that changed could not be had whole"));
    }
    // what was kept of the blocks before does not lead to this state: none kept
    recent.clear();
    *all_due = false;
    Listed::Applied { changed, filled: 0, undone: 0, by_list: false, lists: None }
}

/// A block followed by its access list -- the consensus layer's (`given`, from an envelope) or a node's -- with the
/// blocks between filled in by theirs and the blocks the chain left taken back, all as one step; then every contract
/// the step changed set against its account proved from the block's state root (a contract unlike it is taken whole
/// again). Only the contracts the lists name are proved -- a list says everything its block touched -- but at least
/// one always is (a node holds the block's state: the block is the chain's), and every one when `all_due` (the first
/// block after a start: what is held may be of several blocks). On anything but `Applied` the state is as it was, and
/// so is `recent`.
#[allow(clippy::too_many_arguments)]
fn follow_list(held: &Arc<RwLock<Held>>, crew: &Crew<Peer>, recent: &mut VecDeque<Done>, all_due: &mut bool, head: &Block, b: &Block, given: Option<Vec<u8>>, heard: bool, chunk: u64, bytes: &mut u64, wrong: &mut u64) -> Listed {
    let (tries, pause) = if heard { (140, Duration::from_millis(60)) } else { (20, Duration::from_millis(200)) };
    let Some(want) = b.bal_hash else { return Listed::Failed(Miss::Bad("a block without an access list")) };
    let root = b.state_root;
    // a child: the head its parent, and its number the next
    let child = b.parent == head.hash && head.number.checked_add(1) == Some(b.number);
    let keys_of = |is: &[usize]| -> Arc<Vec<[u8; 32]>> {
        let g = held.read().unwrap();
        Arc::new(is.iter().map(|i| g.contracts[*i].c.key).collect())
    };
    // 1. the block's list: the consensus layer's, or a node's -- with the accounts of the contracts the last blocks
    //    changed, in the same round trip (a guess: a node that gives the list and not those is asked the list alone)
    let mut proved: HashMap<usize, Account> = HashMap::new();
    let raw = match given {
        Some(l) => l,
        None => {
            let hot = if child && !*all_due { hot_of(recent) } else { Vec::new() };
            let (keys, none) = (keys_of(&hot), Arc::new(Vec::new()));
            let mut with_hot = !hot.is_empty();
            let got = retry(tries, pause, &mut || {
                let r = accounts_at(crew, root, if with_hot { &keys } else { &none }, Some((b.hash, want)));
                if matches!(r, Err(Miss::NoState)) {
                    with_hot = false;
                }
                r
            });
            match got {
                Ok((accounts, Some(l), n)) => {
                    *bytes += n;
                    if accounts.len() == hot.len() {
                        proved.extend(hot.iter().copied().zip(accounts));
                    }
                    l
                }
                Ok((_, None, _)) => return Listed::Failed(Miss::Bad("no access list in the answer")),
                // no node gives its list: every contract proved at it instead (the nodes may hold its state)
                Err(Miss::NoState) => {
                    println!("#{} ({}): no node gives its access list: every contract proved at it", b.number, short(&b.hash));
                    return prove_all(held, crew, recent, all_due, b, heard, chunk, bytes, wrong);
                }
                Err(m) => return Listed::Failed(m),
            }
        }
    };
    let Some(bal) = Bal::read(&raw) else { return Listed::Failed(Miss::Bad("an access list that does not read here")) };
    // 2. the stretch from the state held: blocks to take back, blocks to fill in
    let (undo_n, gap) = if child {
        (0, Vec::new())
    } else {
        match ancestry(crew, b, head, recent) {
            Ok(Some(x)) => x,
            Ok(None) => {
                println!("#{} ({}): its chain does not meet what is held within the blocks kept, or not by lists: every contract proved at it", b.number, short(&b.hash));
                return prove_all(held, crew, recent, all_due, b, heard, chunk, bytes, wrong);
            }
            Err(Miss::NoState) => return Listed::NotHeld,
            Err(m) => return Listed::Failed(m),
        }
    };
    let lists = match lists_of(crew, &gap, bytes) {
        Ok(l) => l,
        Err(Miss::NoState) => {
            println!("#{} ({}): the lists of the {} blocks before it are not given: every contract proved at it", b.number, short(&b.hash), gap.len());
            return prove_all(held, crew, recent, all_due, b, heard, chunk, bytes, wrong);
        }
        Err(m) => return Listed::Failed(m),
    };
    let Some(bals) = lists.iter().map(|r| Bal::read(r)).collect::<Option<Vec<Bal>>>() else { return Listed::Failed(Miss::Bad("an access list that does not read here")) };
    // 3. the contracts the stretch changes (every one, the first time): their accounts after it, proved -- one at
    //    least, whatever the lists say
    let touched: BTreeSet<usize> = {
        let g = held.read().unwrap();
        if *all_due {
            (0..g.contracts.len()).collect()
        } else {
            let mut t: BTreeSet<usize> = recent.iter().rev().take(undo_n).flat_map(|d| d.accounts.iter().map(|(i, _)| *i)).collect();
            for x in bals.iter().chain(std::iter::once(&bal)) {
                t.extend(x.accounts().filter(|ch| ch.changed()).filter_map(|ch| g.by_address.get(&ch.address).copied()));
            }
            t
        }
    };
    let mut ask: Vec<usize> = touched.iter().filter(|i| !proved.contains_key(i)).copied().collect();
    if ask.is_empty() && proved.is_empty() {
        ask.push(0);
    }
    if !ask.is_empty() {
        let keys = keys_of(&ask);
        match retry(tries, pause, &mut || accounts_at(crew, root, &keys, None)) {
            Ok((accounts, _, n)) => {
                *bytes += n;
                proved.extend(ask.iter().copied().zip(accounts));
            }
            Err(Miss::NoState) => return Listed::NotHeld,
            Err(m) => return Listed::Failed(m),
        }
    }
    // 4. one step: the blocks left taken back (from copies: `recent` is changed only once the step holds), then the
    //    blocks between and the block applied by their lists; each contract proved set against what the step left
    let (mut step, mut dones, mut again) = (Step::default(), Vec::new(), Vec::new());
    {
        let undone: Vec<Done> = recent.iter().rev().take(undo_n).cloned().collect();
        let mut g = held.write().unwrap();
        g.let_go();
        for d in undone {
            undo_done(&mut g, d, &mut step);
        }
        for (h, x) in gap.iter().zip(&bals).chain(std::iter::once((b, &bal))) {
            let mut d = Done { number: h.number, hash: h.hash, parent: h.parent, ..Default::default() };
            apply_bal(&mut g, x, &mut d, &mut step);
            dones.push(d);
        }
        again.extend(proved.iter().filter(|(i, acct)| g.contracts[**i].c.account != **acct).map(|(i, _)| *i));
        again.sort_unstable();
    }
    // 5. a contract the step left unlike the chain's: taken whole at the block, what it differs by told
    let mut whole_ones = Vec::new();
    if !again.is_empty() && !take_again(held, crew, b, &again, &mut step, &mut whole_ones, chunk, wrong, "is not the chain's after the block's list") {
        step.rollback(&mut held.write().unwrap());
        return Listed::Failed(Miss::Bad("a contract unlike the chain's could not be had whole"));
    }
    let mut changed = step.told(&held.read().unwrap());
    changed.extend(whole_ones);
    // kept, to take these blocks back if the chain leaves them -- unless a contract was taken whole, or the state
    // before was not one block's (the first time): then what they replaced is not known, and none are kept
    for _ in 0..undo_n {
        recent.pop_back();
    }
    if again.is_empty() && !*all_due {
        recent.extend(dones);
        while recent.len() > KEEP_DONE {
            recent.pop_front();
        }
    } else {
        recent.clear();
    }
    *all_due = false;
    let mut all = lists;
    all.push(raw);
    Listed::Applied { changed, filled: gap.len() as u64, undone: undo_n as u64, by_list: true, lists: (undo_n == 0).then_some(all) }
}

/// What a block that was not applied counts for among those in a row. Where the nodes tell each other of blocks (`board`) three mean
/// that what is held is too far away to walk from: a question that nobody answered says nothing of that, since one block is
/// tried again and again while the link is down.
fn counted(m: &Miss, board: bool) -> u32 {
    !(board && matches!(m, Miss::Peer(_))) as u32
}

/// The places of the `i`th contract's storage that move when it changes, as far as can be told.
fn slots_ahead(held: &RwLock<Held>, moves: &guess::Moves, i: usize) -> Vec<Vec<u8>> {
    let g = held.read().unwrap();
    moves.places(i, &g.contracts[i].c, &g.pools)
}

/// A block applied by walking each contract's storage trie from what is held to the root the proved account names:
/// planned while readers read, applied in one short step. An error: the block could not be applied, and why the last time (the
/// caller puts every contract back as it was). Contracts whose code hash changed are named in `code_due`.
#[allow(clippy::too_many_arguments)]
fn apply_walk(held: &Arc<RwLock<Held>>, crew: &Crew<Peer>, b: &Block, proved: &[Account], changed: &mut Vec<Changed>, wrong: &mut u64, bytes: &mut u64, code_due: &mut Vec<usize>, undo: &mut Undo, mut ahead: Option<&mut guess::Ahead>) -> Result<(), Miss> {
    let (root, mut why) = (b.state_root, Miss::NoState);
    for _ in 0..3 {
        let plans = {
            let g = held.read().unwrap();
            let read: Vec<(&Contract, [u8; 32])> = g.contracts.iter().zip(proved).map(|(w, acct)| (&w.c, acct.storage_root)).collect();
            heal::plan_with(
                &mut |sets, hashes| match ahead.as_mut() {
                    Some(x) => {
                        let had = x.had.clone();
                        x.storage(sets, hashes, &read, &mut |sets, want| guess::ask(crew, root, sets, want, &had))
                    }
                    // (the accounts were had: some node has the state, and one that has it not is behind)
                    None => wider(2, &mut |n| nodes(crew, n, root, sets.clone(), hashes.clone())),
                },
                &read,
            )
        };
        let plans = match plans {
            Ok(p) => p,
            Err(m) => {
                eprintln!("run: block {}: the walk: {m}: asked again", b.number);
                why = m;
                continue;
            }
        };
        *bytes += plans.iter().map(|(_, h)| h.bytes).sum::<u64>();
        let mut g = held.write().unwrap();
        g.let_go();
        let mut bad = 0;
        changed.clear();
        code_due.clear();
        for (i, ((w, acct), (ops, mut h))) in g.contracts.iter_mut().zip(proved).zip(plans).enumerate() {
            w.c.storage.begin();
            let was = w.c.account.clone();
            match heal::apply(&mut w.c, &ops, acct.storage_root, &mut h) {
                Ok(slots) => {
                    if was != *acct {
                        if acct.code_hash != was.code_hash {
                            code_due.push(i);
                        }
                        undo.accounts.push((i, was.clone()));
                        w.c.account = acct.clone();
                    }
                    if !slots.is_empty() || was != *acct {
                        let slots = slots.into_iter().map(|(key, value)| (key, value.as_deref().and_then(slot_word).unwrap_or([0; 32]))).collect();
                        changed.push(Changed { address: w.c.address, account: (was != *acct).then(|| acct.clone()), slots, code: None });
                    }
                }
                Err(_) => bad += 1,
            }
        }
        if bad == 0 {
            return Ok(());
        }
        // one contract came out unlike the chain's: every one is put back, and the walk is done again
        *wrong += bad;
        std::mem::take(undo).restore(&mut g);
        eprintln!("run: block {}: {bad} contracts came out of the walk with another root than the chain's: walked again", b.number);
        why = Miss::Bad("contracts that came out of the walk with another root than the chain's");
    }
    Err(why)
}

/// A state on its way to its file ([`save`]).
struct Saving {
    block: u64,
    /// Where the ring's tail was when it was copied; whether a contract was said HELD on the ring since.
    tail: Option<u64>,
    held: bool,
    /// Whether it was written.
    job: std::thread::JoinHandle<bool>,
}

/// The state copied out, and written to its file by a thread: where blocks come every second, some would be over while the disk is
/// waited for. Only a whole block's state is written.
fn save(path: &str, held: &Arc<RwLock<Held>>, head: &Block) -> Option<std::thread::JoinHandle<bool>> {
    let (t, g) = (Instant::now(), held.read().unwrap());
    if g.head.as_ref().map(|h| h.hash) != Some(head.hash) {
        eprintln!("run: {path}: not written: no block is held whole at this moment");
        return None;
    }
    let (state, slots) = store::copy(g.chain, head, g.contracts.iter().map(|w| &w.c), g.contracts.len());
    let (path, number, count, copied) = (path.to_string(), head.number, g.contracts.len(), t.elapsed());
    drop(g);
    let job = std::thread::Builder::new().name("state".into()).spawn(move || match store::write(&path, &state) {
        Ok(()) => {
            println!("{path}: the state of block {number} written: {count} contracts, {slots} slots [{}, {} of them to copy it]", ms(t.elapsed()), ms(copied));
            true
        }
        Err(e) => {
            eprintln!("run: {path}: {e}");
            false
        }
    });
    job.map_err(|e| eprintln!("run: no thread to write the state: {e}")).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use shard_state::bal::write;

    #[test]
    fn a_block_that_nobody_answered_for_is_no_sign_that_what_is_held_is_too_far_away_from_it() {
        let misses = [Miss::Peer(Fail::Timeout), Miss::Peer(Fail::Io("no session".into())), Miss::NoState, Miss::Bad("contracts that came out of the walk with another root")];
        assert_eq!(misses.each_ref().map(|m| counted(m, true)), [0, 0, 1, 1]);
        // where the nodes' own headers are followed three of any kind are a reason to go on to the newest
        assert_eq!(misses.each_ref().map(|m| counted(m, false)), [1; 4]);
    }

    #[test]
    fn every_flag_that_is_read_is_known_so_that_only_one_that_does_nothing_is_named() {
        let files = [include_str!("run.rs"), include_str!("pool.rs"), include_str!("board.rs"), include_str!("polygon.rs"), include_str!("bsc.rs"), include_str!("chains.rs"), include_str!("attest.rs")];
        // (`--seconds` is `attest`'s alone)
        let read: HashSet<&str> = files.into_iter().flat_map(crate::args::read_in).filter(|f| *f != "--seconds").collect();
        assert!(read.len() > 30 && read.contains("--attest"), "{read:?}");
        read.iter().for_each(|f| assert!(FLAGS.contains(f), "{f}"));
        FLAGS.iter().for_each(|f| assert!(read.contains(f), "{f} is read nowhere"));
        // and the services' are all of them
        for service in [include_str!("../../../deploy/eth.args"), include_str!("../../../deploy/peers-polygon.args"), include_str!("../../../deploy/peers-bsc.args")] {
            let words = Args::words(service);
            let theirs: Vec<&String> = words.iter().filter(|w| w.starts_with("--")).collect();
            assert!(theirs.len() > 5 && theirs.iter().all(|w| FLAGS.contains(&w.as_str())), "{theirs:?}");
        }
    }

    #[test]
    fn where_blocks_come_fast_a_minute_has_one_line_for_all_of_them() {
        let (mut untold, t) = (Untold::default(), Instant::now());
        // 400 blocks, one every 0.45 s: three minutes less half a second
        let lines: Vec<String> = (0..400).filter_map(|i| untold.one(1000 + i, if i % 10 == 0 { 0.9 } else { 0.25 }, 3, 1000, t + Duration::from_millis(450 * i))).collect();
        assert_eq!(lines, [
            "to #1134: 135 blocks in 60 s, held 0.25 s after their time (median; the slowest 0.90); 405 slots changed; 135.0 KB",
            "to #1268: 134 blocks in 60 s, held 0.25 s after their time (median; the slowest 0.90); 402 slots changed; 134.0 KB",
        ]);
        assert_eq!((untold.held.len(), untold.slots), (131, 393), "the rest is told of with the next");
    }

    fn held(n: u8) -> Held {
        let contracts: Vec<Watched> = (0..n).map(|i| Watched::new([0x10 + i; 20], &format!("c{i}"))).collect();
        let by_address = contracts.iter().enumerate().map(|(i, w)| (w.c.address, i)).collect();
        Held { chain: 1, head: None, gone: Instant::now(), contracts, by_address, status: String::new(), pools: Default::default(), tokens: Default::default(), attested: None }
    }

    #[test]
    fn the_file_has_the_state_as_it_was_copied_whatever_is_applied_while_it_is_written() {
        let path = std::env::temp_dir().join(format!("evm-shard-saving-test-{}", std::process::id())).to_string_lossy().into_owned();
        let b = |n: u8| Block { number: n as u64, hash: [n; 32], ..Block::default() };
        let mut h = held(2);
        h.contracts[1].c.set_slot(&[1; 32], &[7]);
        h.contracts[1].c.account.storage_root = h.contracts[1].c.root();
        h.head = Some(b(5));
        let held = Arc::new(RwLock::new(h));
        let job = save(&path, &held, &b(5)).unwrap();
        // the next block, half applied
        let mut g = held.write().unwrap();
        g.contracts[1].c.set_slot(&[1; 32], &[8]);
        g.let_go();
        drop(g);
        assert!(save(&path, &held, &b(5)).is_none() && save(&path, &held, &b(6)).is_none());
        assert!(job.join().unwrap());
        let got = store::load(&path, 1).unwrap();
        assert_eq!((got.number, got.hash, got.contracts.len(), got.broken, got.contracts[1].slot(&[1; 32])), (5, [5; 32], 2, 0, word(&[7])));
        // a place that is not there: said, and not taken for written
        held.write().unwrap().head = Some(b(6));
        assert!(!save(&format!("{path}/no/such"), &held, &b(6)).unwrap().join().unwrap());
        std::fs::remove_file(&path).unwrap();
    }

    fn w(n: u8) -> [u8; 32] {
        shard_state::bal::word(&[n])
    }

    /// The state as roots, balances and codes: what must come back.
    fn state(g: &mut Held) -> Vec<([u8; 32], Account, Vec<u8>)> {
        g.contracts.iter_mut().map(|x| (x.c.storage.root(), x.c.account.clone(), x.c.code.clone())).collect()
    }

    #[test]
    fn blocks_taken_back_by_what_they_replaced_and_a_step_told_by_what_it_left_changed() {
        let mut g = held(3);
        for (i, k, v) in [(0usize, 1u8, 0x11u8), (0, 2, 0x22), (1, 1, 0x33)] {
            g.contracts[i].c.set_slot(&w(k), &[v]);
        }
        for x in g.contracts.iter_mut() {
            x.c.account.storage_root = x.c.storage.root();
        }
        let a0 = |x: u8| [0x10 + x; 20];
        let s0 = state(&mut g);
        // block 1: c0's slot 1 rewritten, slot 9 new; c1's balance; an account not held
        let l1 = write::list(&[
            write::Account { address: a0(0), writes: vec![(w(1), vec![(1, vec![0x44])]), (w(9), vec![(2, vec![0x99])])], ..Default::default() },
            write::Account { address: a0(1), balances: vec![(3, vec![0x05])], ..Default::default() },
            write::Account { address: [0x77; 20], writes: vec![(w(1), vec![(1, vec![0x01])])], ..Default::default() },
        ]);
        // block 2: c0's slot 1 cleared, slot 2 written as it was; c2's code set
        let l2 = write::list(&[
            write::Account { address: a0(0), writes: vec![(w(1), vec![(1, vec![])]), (w(2), vec![(4, vec![0x22])])], ..Default::default() },
            write::Account { address: a0(2), codes: vec![(1, vec![0x60, 0x00])], nonces: vec![(1, vec![1])], ..Default::default() },
        ]);
        let (b1, b2) = (Bal::read(&l1).unwrap(), Bal::read(&l2).unwrap());
        let (mut d1, mut d2, mut step) = (Done::default(), Done::default(), Step::default());
        apply_bal(&mut g, &b1, &mut d1, &mut step);
        let s1 = state(&mut g);
        apply_bal(&mut g, &b2, &mut d2, &mut step);
        let s2 = state(&mut g);
        assert_ne!(s1, s0);
        assert_ne!(s2, s1);
        assert_eq!(g.contracts[0].c.slot(&w(1)), [0; 32]);
        assert_eq!(g.contracts[2].c.code, vec![0x60, 0x00]);
        // what the two blocks changed, as told: c0's slot 1 (cleared) and 9; c1's account; c2's account and code --
        // not c0's slot 2 (written as it was)
        let told = step.told(&g);
        assert_eq!(told.len(), 3);
        let c0 = told.iter().find(|c| c.address == a0(0)).unwrap();
        let mut keys: Vec<([u8; 32], [u8; 32])> = c0.slots.clone();
        keys.sort();
        let mut want = vec![(keccak256(&w(1)), [0u8; 32]), (keccak256(&w(9)), w(0x99))];
        want.sort();
        assert_eq!(keys, want);
        assert!(c0.account.is_some(), "its storage root moved");
        assert!(told.iter().any(|c| c.address == a0(1) && c.account.is_some() && c.slots.is_empty() && c.code.is_none()));
        assert!(told.iter().any(|c| c.address == a0(2) && c.code == Some(vec![0x60, 0x00])));
        // a step put back: the state before it
        step.rollback(&mut g);
        assert_eq!(state(&mut g), s0);
        // again, then the blocks taken back one by one: block 2's state, then block 1's
        let (mut d1, mut d2, mut step) = (Done::default(), Done::default(), Step::default());
        apply_bal(&mut g, &b1, &mut d1, &mut step);
        apply_bal(&mut g, &b2, &mut d2, &mut step);
        let mut back = Step::default();
        undo_done(&mut g, d2, &mut back);
        assert_eq!(state(&mut g), s1);
        // block 2 taken back and another block 2 applied in one step: told what differs from block 2's state
        let l2b = write::list(&[write::Account { address: a0(0), writes: vec![(w(2), vec![(1, vec![0x23])])], ..Default::default() }]);
        let mut d2b = Done::default();
        apply_bal(&mut g, &Bal::read(&l2b).unwrap(), &mut d2b, &mut back);
        let told = back.told(&g);
        let c0 = told.iter().find(|c| c.address == a0(0)).unwrap();
        let mut keys = c0.slots.clone();
        keys.sort();
        // slot 1 is back to 0x44 (block 1's), slot 2 is 0x23: both differ from block 2's state
        let mut want = vec![(keccak256(&w(1)), w(0x44)), (keccak256(&w(2)), w(0x23))];
        want.sort();
        assert_eq!(keys, want);
        // c2's code and nonce are back to none (block 2 taken back): told
        assert!(told.iter().any(|c| c.address == a0(2) && c.code == Some(Vec::new())));
        // the whole step put back: block 2's state again
        back.rollback(&mut g);
        assert_eq!(state(&mut g), s2);
        // block 1 taken back (block 2's undone first): the state before both
        let mut back = Step::default();
        let mut d2 = Done::default();
        let mut scratch = Step::default();
        // (block 2's Done again, from a fresh apply over block 1's state)
        undo_done(&mut g, std::mem::take(&mut d2), &mut scratch);
        let _ = scratch;
        let (mut d1b, mut d2c, mut s) = (Done::default(), Done::default(), Step::default());
        step.rollback(&mut g);
        assert_eq!(state(&mut g), s0);
        apply_bal(&mut g, &b1, &mut d1b, &mut s);
        apply_bal(&mut g, &b2, &mut d2c, &mut s);
        undo_done(&mut g, d2c, &mut back);
        undo_done(&mut g, d1b, &mut back);
        assert_eq!(state(&mut g), s0);
        assert!(back.told(&g).iter().all(|c| c.slots.iter().all(|(k, _)| *k != keccak256(&w(7)))));
    }

    /// The lists that lead from the state before to the block's are handed on, all of them and in order, for whoever holds
    /// something else of the same state; none where they do not lead there alone.
    #[test]
    fn a_block_followed_by_its_list_hands_on_every_list_on_the_way() {
        use crate::far::testing::World;
        use crate::madeup::{crew_of, Chain, Node};
        let pool = [0x10u8; 20];
        let world = |v: u8| World { contracts: [(pool, (Account { nonce: 1, ..Account::default() }, [(w(1), w(v))].into(), vec![0x60]))].into(), ..World::default() };
        let list = |v: u8| write::list(&[write::Account { address: pool, writes: vec![(w(1), vec![(1, vec![v])])], ..Default::default() }]);
        let mut chain = Chain::default();
        let head = chain.add(&world(5), None);
        let held = chain.held(&[pool]);
        let next: Vec<Block> = (6..9).map(|v| chain.add(&world(v), Some(&list(v)))).collect();
        let (crew, stop) = crew_of(&[Node::of(&Arc::new(Mutex::new(chain)), 71)]);
        let (mut recent, mut all_due, mut bytes, mut wrong) = (VecDeque::new(), false, 0, 0);
        let mut follow = |head: &Block, b: &Block, given: Option<Vec<u8>>| {
            let got = follow_list(&held, &crew, &mut recent, &mut all_due, head, b, given, false, 1 << 20, &mut bytes, &mut wrong);
            let Listed::Applied { changed, filled, undone, lists, .. } = got else { panic!("block {} was not applied", b.number) };
            assert_eq!((changed.len(), held.read().unwrap().contracts[0].c.slot(&w(1))), (1, w((b.number - 995) as u8)));
            (filled, undone, lists)
        };
        // its own, had from the consensus layer; then a block whose parent was not followed: the parent's list and its own
        assert_eq!(follow(&head, &next[0], Some(list(6))), (0, 0, Some(vec![list(6)])));
        assert_eq!(follow(&next[0], &next[2], None), (1, 0, Some(vec![list(7), list(8)])));
        // two blocks taken back and the first of them applied again
        assert_eq!(follow(&next[2], &next[1], None), (0, 2, None));
        stop.store(true, Relaxed);
    }

    /// What the service is started with (`deploy/eth.args`): `run` passes over a flag it does not know, so a word misspelt there would be
    /// a switch that is off.
    #[test]
    fn the_services_flags_are_flags_that_are_read() {
        let a = Args::of(["run".to_string()].into_iter().chain(Args::words(include_str!("../../../deploy/eth.args"))));
        let read: Vec<&str> = [include_str!("run.rs"), include_str!("pool.rs"), include_str!("attest.rs")].into_iter().flat_map(crate::args::read_in).collect();
        a.names().for_each(|n| assert!(read.contains(&n), "{n}"));
        assert!(["--attest", "--calls", "--send"].iter().all(|n| a.has(n) && !a.valued(n)));
        let to = a.all("--send-to");
        assert!(to.len() == 3 && to.iter().all(|url| crate::web::parse(url).is_ok()));
    }

    /// The first false one is given up as soon as it is known for that, though the nodes would be given eight seconds to come to have
    /// it; after it no node is asked for one. The true one, heard behind them, is followed at once.
    #[test]
    fn a_gossiped_block_that_is_not_its_proposers_holds_up_nothing() {
        use crate::beacon::testing::block_of;
        use crate::far::testing::World;
        use crate::madeup::{crew_of, Chain, Node};
        use shard_base::rec::{gossip_head, ENC_PLAIN, GOSSIP};
        let world = |n: u64| World { contracts: [([0x10; 20], (Account { nonce: n, ..Account::default() }, Default::default(), vec![0x60]))].into(), ..World::default() };
        let mut chain = Chain::default();
        let (head, next) = (chain.add(&world(1), None), chain.add(&world(2), None));
        let node = Node::new(&Arc::new(Mutex::new(chain)));
        let (crew, stop) = crew_of(&[node.clone()]);
        let file = std::env::temp_dir().join(format!("evm-shard-false-{}", std::process::id()));
        let mut ring = Writer::create(&file, 1 << 20).unwrap();
        let mut heads = Some(Heads::open(&file.to_string_lossy(), Some(1)).unwrap());
        std::fs::remove_file(&file).unwrap();
        // (whose a block is says its signature's first byte, here)
        heads.as_mut().unwrap().judge = Some(Box::new(|ssz, _| Some(ssz[4] == 1)));
        let mut say = |b: &Block, signature: u8| {
            let s = Seen { slot: b.number, number: b.number, hash: b.hash, parent: b.parent, state_root: b.state_root, time: b.time, heard_ns: 0 };
            ring.publish(GOSSIP, 0, shard_base::now_ns(), &[&gossip_head(1, 1, ENC_PLAIN, 0), &block_of(&s, signature)]).unwrap();
        };
        let mut quiet = false;
        node.told();
        let t = Instant::now();
        // the chain's own with somebody else's signature: a node has it, and it is not followed all the same
        say(&next, 0);
        assert!(next_blocks(&mut heads, &mut quiet, &crew, &head).unwrap().is_empty());
        assert_eq!((heads.as_ref().unwrap().judged.refused, node.told().len()), (1, 1));
        // (an hour without another one)
        heads.as_mut().unwrap().judged = Default::default();
        // one that nobody has
        say(&Block { hash: [7; 32], state_root: [8; 32], ..next.clone() }, 0);
        assert!(next_blocks(&mut heads, &mut quiet, &crew, &head).unwrap().is_empty());
        assert!(node.told().len() <= 4 && t.elapsed() < KNOWN_WAIT / 2, "{:?}", t.elapsed());
        // and from then on they are asked of nobody
        say(&Block { hash: [6; 32], ..next.clone() }, 0);
        say(&next, 0);
        assert!(next_blocks(&mut heads, &mut quiet, &crew, &head).unwrap().is_empty() && node.told().is_empty());
        say(&Block { hash: [5; 32], ..next.clone() }, 0);
        say(&next, 1);
        let got = next_blocks(&mut heads, &mut quiet, &crew, &head).unwrap();
        assert!(got.len() == 1 && got[0].b.hash == next.hash && got[0].heard.is_some() && t.elapsed() < KNOWN_WAIT, "{:?}", t.elapsed());
        assert_eq!((node.told().len(), heads.unwrap().judged.refused), (1, 4));
        stop.store(true, Relaxed);
    }

    #[test]
    fn one_contract_put_back_alone() {
        let mut g = held(2);
        g.contracts[0].c.set_slot(&w(1), &[0x11]);
        let s0 = state(&mut g);
        let l = write::list(&[
            write::Account { address: [0x10; 20], writes: vec![(w(1), vec![(1, vec![0x12])])], ..Default::default() },
            write::Account { address: [0x11; 20], writes: vec![(w(3), vec![(1, vec![0x13])])], ..Default::default() },
        ]);
        let (mut d, mut step) = (Done::default(), Step::default());
        apply_bal(&mut g, &Bal::read(&l).unwrap(), &mut d, &mut step);
        step.rollback_one(&mut g, 0);
        let now = state(&mut g);
        assert_eq!(now[0], s0[0], "the first contract as it was");
        assert_ne!(now[1], s0[1], "the second as the block left it");
        assert!(step.told(&g).iter().all(|c| c.address != [0x10; 20]));
        step.rollback(&mut g);
        assert_eq!(state(&mut g), s0);
    }
}
