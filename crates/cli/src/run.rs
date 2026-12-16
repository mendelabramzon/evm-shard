//! `evm-shard run`: the node -- the watched contracts held, kept true block after block, for as long as it runs.
//!
//! * **What it holds**: the contracts of `--contracts FILE`, whole. Read from `--snapshot FILE` if there is one (and
//!   brought to the head by a walk of what changed since, however old the file is), else taken from the network.
//! * **How it follows**: as `watch` does -- the blocks from the consensus layer's gossip (`--heads RING`) or from the
//!   serving nodes; the watched accounts by a walk of the account trie, their storage by a walk of what moved; on a
//!   chain with access lists (EIP-7928), by the lists. A walk is planned while readers go on reading what is held;
//!   it is applied, and held to the chain's roots, in one short step.
//! * **Whom it asks**: `--sessions N` (3) nodes at once, each on a thread of its own; every question of a block is
//!   raced to the two nearest and the first answer that checks is taken ([`crate::crew`]).
//! * **What it gives**: every change on a ring (`--ring PATH`: `shard_base::rec::shard` says the records), a door
//!   that answers as a node does for what is held (`--rpc ADDR`), its state in a line of JSON (`--status FILE`),
//!   and the snapshot, written every `--snapshot-every` seconds (600), and when it is told to stop if it keeps no ring
//!   (`--save-at-stop`: even then; a ring holds every block since the snapshot, brought onto it at the next start).
//!
//! It does not end because a node left or none lets it in: it knocks on. It ends when told to (SIGTERM, SIGINT),
//! and says where it stood.

use crate::accounts::{self, Ways};
use crate::args::Args;
use crate::beacon::Heads;
use crate::chain::{self, Block};
use crate::crew::Crew;
use crate::heal;
use crate::hex::{hex, ms, short, size, unhex};
use crate::peers::head_of;
use crate::pool::Pool;
use crate::store;
use crate::sync::{self, Miss, WAIT};
use crate::watch::Watched;
use shard_base::keccak::keccak256;
use shard_base::rec::shard as rec;
use shard_base::ring::Writer;
use shard_net::peer::Start;
use shard_net::{snap, Fail, Peer};
use shard_state::bal::word;
use shard_state::contract::slot_word;
use shard_state::{Account, Bal, Contract};
use shard_trie::{range, Leaf, Trie, EMPTY_ROOT};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

/// Set when the process is told to stop.
pub static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_stop(_: libc::c_int) {
    STOP.store(true, Relaxed);
}

/// What is held, as whoever reads it sees it: all of one block, or (`head` none) not yet whole.
pub struct Held {
    pub chain: u64,
    pub head: Option<Block>,
    pub contracts: Vec<Watched>,
    pub by_address: HashMap<[u8; 20], usize>,
    /// The line of JSON that says how the node stands.
    pub status: String,
    /// The Uniswap pools of the watch list, and their tokens.
    pub pools: crate::uni::Pools,
    pub tokens: crate::uni::Tokens,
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

/// A session, however long it takes to be let in.
fn session(pool: &mut Pool, good: &dyn Fn(&Peer) -> bool) -> Option<Peer> {
    loop {
        if let Some(p) = pool.session(good) {
            return Some(p);
        }
        if STOP.load(Relaxed) {
            return None;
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

/// The nodes' answer for trie nodes at the places asked, raced: the first answer whose nodes are among those asked
/// for (by the hashes `want`, in order) -- one with a node nobody asked for lets its session go; one with none at all
/// is "not held".
fn nodes(crew: &Crew<Peer>, root: [u8; 32], sets: Vec<Vec<Vec<u8>>>, want: Vec<[u8; 32]>) -> Result<(Vec<Vec<u8>>, u64), Miss> {
    crew.race(
        2,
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
/// bytes' Keccak-256: no node can give another) and which says what the gossip said (number, parent, state root).
/// What is followed is that header's word, not the gossip's. A block just gossiped may not have reached the nodes
/// yet: asked again for `KNOWN_WAIT`. A node that answers with another header than the one asked for is let go.
fn known(crew: &Crew<Peer>, b: &Block) -> Option<Block> {
    let (hash, until) = (b.hash, Instant::now() + KNOWN_WAIT);
    while Instant::now() < until && !STOP.load(Relaxed) {
        let r = crew.race(2, true, Arc::new(move |p: &mut Peer| p.headers(Start::Hash(hash), 1, false, Duration::from_secs(3))), &mut |raws: Vec<Vec<u8>>| match raws.first().map(|r| chain::read(r)) {
            Some(Some(h)) if h.hash == hash => Ok(h),
            Some(_) => Err(Miss::Bad("a header that is not the one asked for")),
            None => Err(Miss::NoState),
        });
        match r {
            Ok(h) => return (h.number == b.number && h.parent == b.parent && h.state_root == b.state_root).then_some(h),
            Err(_) => std::thread::sleep(Duration::from_millis(60)),
        }
    }
    None
}


/// How long a gossiped block is asked of the nodes before it is passed over (they run it a fraction of a second, at
/// times a few seconds, after it is gossiped).
const KNOWN_WAIT: Duration = Duration::from_secs(8);

/// A contract's code, by the hash its account names, raced. None: no node gave it.
fn code_of(crew: &Crew<Peer>, code_hash: [u8; 32]) -> Option<Vec<u8>> {
    for _ in 0..3 {
        let got = crew.race(2, true, Arc::new(move |p: &mut Peer| p.codes(&[code_hash], WAIT)), &mut |codes: Vec<Vec<u8>>| codes.into_iter().find(|c| keccak256(c) == code_hash).ok_or(Miss::NoState));
        if let Ok(code) = got {
            return Some(code);
        }
    }
    None
}

/// One contract whole, at `head`, from the crew: its account (raced), every slot of its storage in proved runs (one
/// node at a time, going on from where a failed one stopped), its code (raced). Nothing is kept unless all of it is had.
fn whole(crew: &Crew<Peer>, head: &Block, w: &mut Watched, chunk: u64) -> Result<(), Miss> {
    let (root, key, t0) = (head.state_root, w.c.key, Instant::now());
    let (acct, _) = crew.race(2, true, Arc::new(move |p: &mut Peer| p.account_range(&root, &key, &key, 4096, WAIT)), &mut |run: snap::Run| sync::account_in(&root, &key, &run))?;
    let Some(acct) = acct else {
        println!("  {}: the state has no such account", w.name);
        w.c = Contract::new(w.c.address);
        return Ok(());
    };
    let want = acct.storage_root;
    let mut c = Contract::new(w.c.address);
    (c.account, c.storage) = (acct, Trie::new());
    let (mut cursor, mut requests, mut bytes, mut fails, mut said) = ([0u8; 32], 0u32, 0u64, 0, Instant::now());
    while want != EMPTY_ROOT {
        let from = cursor;
        let ask = |n: usize| {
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
        let got = match ask(1) {
            Err(Miss::NoState) => ask(usize::MAX),
            other => other,
        };
        let (run, more) = match got {
            Ok(x) => x,
            Err(Miss::NoState) => return Err(Miss::NoState),
            Err(m) if fails < 8 => {
                fails += 1;
                eprintln!("  {}: {m}: another node goes on from {}", w.name, short(&cursor));
                continue;
            }
            Err(m) => return Err(m),
        };
        requests += 1;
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

/// The blocks to follow next: from the gossip (each with when it was heard) or from the nodes. Empty: none yet (a
/// moment was waited).
fn next_blocks(heads: &mut Option<Heads>, crew: &Crew<Peer>, head: &Block) -> Result<Vec<(Block, Option<u64>)>, Miss> {
    match heads.as_mut() {
        Some(h) => {
            let Some(s) = h.next() else {
                std::thread::sleep(Duration::from_millis(20));
                return Ok(Vec::new());
            };
            let b = Block { number: s.number, hash: s.hash, parent: s.parent, state_root: s.state_root, bal_hash: None, time: s.time, gas_used: 0, base_fee: 0, fields: 0 };
            // a child of what is held, or (blocks between not heard, or the chain turned) any block after it
            if s.number <= head.number || (s.parent == head.hash && s.number != head.number + 1) {
                return Ok(Vec::new());
            }
            // no Ethereum block leaves the state as it was (each writes the beacon roots' contract)
            if s.state_root == head.state_root {
                println!("a gossiped block {} ({}) names the state root of block {}: passed over", s.number, short(&s.hash), head.number);
                return Ok(Vec::new());
            }
            // what is followed is a node's header of that hash, and only if it says what the gossip said
            match known(crew, &b) {
                Some(h) => Ok(vec![(h, Some(s.heard_ns))]),
                None => {
                    println!("a gossiped block {} ({}): no node asked has a header of its hash that says what the gossip said: passed over", s.number, short(&s.hash));
                    Ok(Vec::new())
                }
            }
        }
        None => {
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
                Ok(blocks) => Ok(blocks.into_iter().map(|b| (b, None)).collect()),
                Err(Miss::NoState) => {
                    std::thread::sleep(Duration::from_millis(400));
                    Ok(Vec::new())
                }
                Err(m) => Err(m),
            }
        }
    }
}

pub fn run(a: &Args) {
    // SAFETY: the handler only stores to an atomic
    unsafe {
        libc::signal(libc::SIGTERM, on_stop as *const () as usize);
        libc::signal(libc::SIGINT, on_stop as *const () as usize);
    }
    let mut pool = Pool::new(a);
    pool.unbounded();
    pool.stop_on(&STOP);
    // --heads (the consensus layer as it is before the fork): a walk asks for trie nodes, snap/1's -- a node that agrees
    // on snap/2 gives none. Without: both offered, and the chain's first head says which is wanted
    pool.offer(a, &shard_net::peer::ETH_VERSIONS, if a.get("--heads").is_some() { &[1] } else { &[1, 2] });
    if a.get("--heads").is_some() {
        pool.snaps(&[1]); // followed by trie nodes: snap/1's, whatever --snap said
    }
    // the first session looked for while the state is read from disk (and the list walked meanwhile): the sooner the
    // nodes are knocked at, the likelier the room this node's last run left is still free
    pool.walk_ahead();
    let t_dial = Instant::now();
    let early = std::thread::Builder::new()
        .name("first".into())
        .spawn(move || {
            let s = session(&mut pool, &|p: &Peer| p.snap >= 1);
            (pool, s)
        })
        .unwrap_or_else(|_| crate::die("no thread to look for the first session on"));
    let (chain, chunk) = (a.num("--network", 1), a.num("--chunk", 2 << 20));
    let (snapshot, every) = (a.get("--snapshot").map(str::to_string), Duration::from_secs(a.num("--snapshot-every", 600)));
    let status_file = a.get("--status").map(str::to_string);
    // the ring by its real path (a link to it is the same ring, and the same lock)
    let ring_path = a.get("--ring").map(real_path);
    if a.get("--heads").is_none() {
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
    if let Some(path) = &snapshot {
        let t0 = Instant::now();
        match store::load(path, chain) {
            Ok(l) => {
                let slots = l.contracts.iter().map(|c| c.storage.len()).sum::<usize>();
                let (mut number, mut hash, broken) = (l.number, l.hash, l.broken);
                file_block = l.number;
                println!("{path}: the state of block {} ({}, state root {}): {} contracts, {slots} slots{} [{}]", l.number, short(&l.hash), short(&l.state_root), l.contracts.len(), if broken > 0 { format!("; {broken} whose slots or code were not their account's, left out") } else { String::new() }, ms(t0.elapsed()));
                let mut contracts: HashMap<[u8; 20], Contract> = l.contracts.into_iter().map(|c| (c.address, c)).collect();
                // what the ring told after the file was written: brought onto it, so that the node goes on from the
                // state it last told. A ring whose history does not hold is set aside, and the file's state is taken
                // again: the new ring begins with it
                if let Some(rp) = ring_path.as_ref() {
                    match crate::history::bring(&mut contracts, chain, number, hash, rp, false, &|| true, &mut |_| {}) {
                        Ok(b) if b.held() && b.blocks == 0 && b.forgotten == 0 => {
                            loaded_block = b.last.as_ref().filter(|x| (x.number, x.hash) == (number, hash)).map(|x| Block { number: x.number, hash: x.hash, parent: x.parent, state_root: x.state_root, bal_hash: None, time: x.time, gas_used: 0, base_fee: 0, fields: 0 });
                        }
                        Ok(b) if b.held() => {
                            println!("{rp}: {} blocks after the file's brought onto it: the state is block {}'s ({}), as the ring last told it{}", b.blocks, b.number, short(&b.hash), if b.forgotten > 0 { format!("; {} contracts it said HELD are taken from the network again", b.forgotten) } else { String::new() });
                            (number, hash) = (b.number, b.hash);
                            loaded_block = b.last.as_ref().map(|x| Block { number: x.number, hash: x.hash, parent: x.parent, state_root: x.state_root, bal_hash: None, time: x.time, gas_used: 0, base_fee: 0, fields: 0 });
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
                for (_, c) in contracts {
                    if let Some(w) = watched.iter_mut().find(|w| w.c.address == c.address) {
                        have.insert(c.address);
                        w.c = c;
                    }
                }
                loaded = Some((number, hash));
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
                let Some(p) = session(&mut pool, &any) else { return };
                first = p;
            }
        }
    };
    let by_lists = head.bal_hash.is_some() && !a.has("--heal") && a.get("--heads").is_none();
    // the state the file and the ring brought may be newer than the first node's head: followed on from it (a
    // gossiped block below it is not taken)
    if let Some(lb) = loaded_block.as_ref().filter(|lb| lb.number > head.number) {
        head = lb.clone();
    }
    if head.bal_hash.is_some() && a.get("--heads").is_some() {
        eprintln!("run: the first node's head commits to an access list, and --heads reads the consensus layer as it was before the fork: followed by trie nodes");
    }
    let good: Arc<dyn Fn(&Peer) -> bool + Send + Sync> = if by_lists { Arc::new(|p: &Peer| p.snap >= 1 && p.has_access_lists()) } else { Arc::new(|p: &Peer| p.snap == 1) };
    if !by_lists {
        // a walk needs trie nodes: snap/1's (a node offered both agrees on snap/2 and gives none)
        pool.snaps(&[1]);
    }
    let first = if good(&first) {
        Some(first)
    } else {
        first.leave();
        None
    };
    // the crew: the nodes asked, kept by a thread of its own that dials as the pool lets it
    let said = Arc::new(Mutex::new(String::new()));
    let (said_, good_) = (said.clone(), good.clone());
    let crew: Crew<Peer> = Crew::new(
        a.num("--sessions", 3) as usize,
        first,
        Box::new(move |stop: &AtomicBool| loop {
            if stop.load(Relaxed) {
                return None;
            }
            let got = pool.session(&*good_);
            *said_.lock().unwrap() = pool.said();
            if got.is_some() {
                return got;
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
    );
    let mut heads = a.get("--heads").map(|path| Heads::open(path, Some(chain)).unwrap_or_else(|e| crate::die(&format!("{path}: {e}"))));
    // a chain followed list by list cannot bring an old state forward by a walk (the lists between are not asked for
    // yet): of the file's contracts, those whose account is still what the file says are kept, the rest taken again --
    // and what they differ by is said on the ring with the first block, so that the file and the ring still make the
    // state
    let mut from_file_old: HashMap<[u8; 20], Contract> = HashMap::new();
    if by_lists && !have.is_empty() {
        let from_file: Vec<([u8; 20], [u8; 32])> = watched.iter().filter(|w| have.contains(&w.c.address)).map(|w| (w.c.address, w.c.key)).collect();
        let keys: Vec<[u8; 32]> = from_file.iter().map(|(_, k)| *k).collect();
        let root = head.state_root;
        let asked = keys.clone();
        match crew.race(2, false, Arc::new(move |p: &mut Peer| sync::ask_block(p, &root, &asked, None)), &mut |answers| sync::read_block(&root, &keys, None, answers)) {
            Ok((accounts, _)) => {
                let before = have.len();
                for ((address, _), (acct, _)) in from_file.iter().zip(accounts) {
                    let now = acct.unwrap_or_default();
                    if let Some(w) = watched.iter_mut().find(|w| w.c.address == *address) {
                        if w.c.account != now {
                            have.remove(address);
                            from_file_old.insert(*address, std::mem::replace(&mut w.c, Contract::new(*address)));
                        }
                    }
                }
                println!("of the file's {before} contracts {} changed since it was written: those are taken from the network again", before - have.len());
            }
            Err(_) => {
                for w in watched.iter_mut().filter(|w| have.contains(&w.c.address)) {
                    let address = w.c.address;
                    from_file_old.insert(address, std::mem::replace(&mut w.c, Contract::new(address)));
                }
                have.clear();
            }
        }
    }
    println!("chain {chain}: head {} ({}); {} contracts watched; kept true by {}; blocks from {}", head.number, short(&head.hash), watched.len(), if by_lists { "the blocks' access lists" } else { "trie nodes" }, if heads.is_some() { "the consensus layer's gossip" } else { "the serving node" });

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
        match whole(&crew, &head, &mut watched[i], chunk) {
            Ok(()) => {
                (i, again, downloaded) = (i + 1, 0, downloaded + 1);
            }
            Err(m) => {
                again += 1;
                eprintln!("run: {}: {m}: again at a newer block", watched[i].name);
                std::thread::sleep(Duration::from_secs((again as u64).min(30)));
                if let Ok(newer) = newest(&crew, &head).or_else(|_| head_now(&crew)) {
                    head = newer;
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
    let manager: [u8; 20] = unhex(crate::pools::V4_POOL_MANAGER).unwrap();
    let pools = crate::uni::Pools::of_list(&list_text, manager, &tokens, &|address| watched.iter().find(|w| w.c.address == *address).map(|w| w.c.code.clone()));
    // every pool is said with the first block: that listing has to fit a block's share of the ring with room to spare
    if ring.as_ref().is_some_and(|r| (pools.defs.len() as u64) * 256 > r.capacity() / 16) {
        crate::die(&format!("{} pools are too many for a ring of {ring_mb} MB: their listing would pass a sixteenth of it", pools.defs.len()));
    }
    let unknown: Vec<&str> = pools.defs.iter().filter(|d| d.token1.is_none()).map(|d| d.name.as_str()).take(8).collect();
    println!("{}{}", pools.said(), if unknown.is_empty() { String::new() } else { format!(" ({} ..)", unknown.join(", ")) });
    // what the contracts taken again differ by from the file's: told with the first block
    let mut first_diffs: HashMap<[u8; 20], Vec<([u8; 32], [u8; 32])>> = HashMap::new();
    for w in watched.iter_mut() {
        if let Some(mut old) = from_file_old.remove(&w.c.address) {
            first_diffs.insert(w.c.address, differences(&mut old, &mut w.c));
        }
    }

    // contracts taken whole from the network with nothing of them on the ring: said HELD with the first block (a
    // reader asks the door for them). The rest go on from the state the ring last told, by the first block's records
    let fresh: HashSet<[u8; 20]> = watched.iter().map(|w| w.c.address).filter(|a| !have.contains(a) && !first_diffs.contains_key(a)).collect();
    let keys: Vec<[u8; 32]> = watched.iter().map(|w| w.c.key).collect();
    let by_address = watched.iter().enumerate().map(|(i, w)| (w.c.address, i)).collect();
    let publish = |ring: &mut Writer, kind: u16, now: u64, data: &[u8]| {
        if ring.publish(kind, 0, now, &[data]).is_none() {
            crate::die("the ring took no record: what it says would not be whole");
        }
    };
    // every contract the file's, brought by the ring to one block: the door answers for that block from now
    let start_head = loaded_block.filter(|_| have.len() == watched.len());
    let held = Arc::new(RwLock::new(Held { chain, head: start_head.clone(), contracts: watched, by_address, status: String::new(), pools, tokens }));
    if let Some(addr) = a.get("--rpc") {
        crate::rpc::serve(addr, held.clone());
    }

    // block after block
    let (mut ways, started) = (Ways::default(), shard_base::now_ns() / 1_000_000_000);
    let (mut followed, mut between, mut wrong, mut passed, mut first, mut written) = (0u64, 0u64, 0u64, 0u64, true, Instant::now());
    let mut saved_at = file_block;
    let _ = downloaded;
    // the state the ring's next block starts from: the file's block (brought forward by the ring), or none (0)
    let mut base: (u64, [u8; 32]) = loaded.unwrap_or((0, [0; 32]));
    let mut jump: Option<Block> = None;
    // a block's records, at the most: an eighth of the ring (and no more than a reader takes of one block), so that a
    // block is whole on the ring long after it is written. Past it, its largest contracts are said as HELD
    let max_block_bytes = ((ring_mb << 20) / 8).min(crate::history::MAX_RECORDS / 2 * 128);
    // blocks in a row not applied: past three (following the nodes' headers), on to the newest block they have
    let mut blocks_failed = 0u32;
    // where the ring's tail was at the last snapshot written by this run: the ring holds every block since, while
    // less than half of it was written over
    let mut tail_at_save: Option<u64> = None;
    // a contract said HELD since then: the ring does not carry it, and the state is written at stop
    let mut held_since_save = false;
    let keys_ = Arc::new(keys.clone());
    'blocks: while !STOP.load(Relaxed) {
        let found: Vec<(Block, Option<u64>, bool)> = match jump.take() {
            Some(j) => vec![(j, None, true)],
            None => match next_blocks(&mut heads, &crew, &head) {
                Ok(f) => f.into_iter().map(|(b, h)| (b, h, false)).collect(),
                Err(m) => {
                    eprintln!("run: the next blocks: {m}");
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                }
            },
        };
        for (b, heard, jumped) in found {
            if STOP.load(Relaxed) {
                break 'blocks;
            }
            if heard.is_none() && !jumped && b.number != head.number.saturating_add(1) {
                break;
            }
            let (t_block, root) = (Instant::now(), b.state_root);
            let mut last_bytes = 0u64;
            // the watched accounts in the new state (and, where the chain has them, the block's access list)
            let list_of = if by_lists { b.bal_hash.map(|h| (b.hash, h)) } else { None };
            let (mut asked, mut failed) = (1, 0);
            let got = loop {
                let had = if by_lists {
                    let k = keys_.clone();
                    crew.race(2, true, Arc::new(move |p: &mut Peer| sync::ask_block(p, &root, &k, list_of.map(|(h, _)| h))), &mut |answers: Vec<Vec<u8>>| {
                        let n: u64 = answers.iter().map(|x| x.len() as u64).sum();
                        sync::read_block(&root, &keys, list_of, answers).map(|r| (r, n))
                    })
                    .map(|((accounts, list), n)| {
                        last_bytes += n;
                        (accounts.into_iter().map(|(acct, _)| acct.unwrap_or_default()).collect::<Vec<_>>(), list)
                    })
                } else {
                    let walked = accounts::walk(&root, &keys, &mut ways, &mut |places, hashes| nodes(&crew, root, places.iter().map(|c| vec![c.clone()]).collect(), hashes.to_vec()));
                    walked.map(|w| {
                        last_bytes += w.bytes;
                        (ways.accounts.iter().map(|acct| acct.clone().unwrap_or_default()).collect::<Vec<_>>(), None)
                    })
                };
                match had {
                    // the nodes have not run the block yet: asked again in a moment
                    Err(Miss::NoState) if asked < if heard.is_some() { 140 } else { 20 } => {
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
            let (proved, list) = match got {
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
                    blocks_failed += 1;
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
            let done = if let Some(raw) = &list {
                let Some(bal) = Bal::read(raw) else {
                    eprintln!("run: block {}: the header's access list does not read here: {}", b.number, hex(&raw[..raw.len().min(64)]));
                    continue;
                };
                apply_list(&held, &crew, &b, &bal, &proved, chunk, &mut changed, &mut wrong, &mut undo)
            } else {
                apply_walk(&held, &crew, &b, &proved, &mut changed, &mut wrong, &mut last_bytes, &mut code_due, &mut undo)
            };
            if !done {
                // put back as it was: the head is again the last block whole
                {
                    let mut g = held.write().unwrap();
                    undo.restore(&mut g);
                    g.head = if first { start_head.clone() } else { Some(head.clone()) };
                }
                eprintln!("run: block {}: not applied; the state stays block {}'s", b.number, head.number);
                blocks_failed += 1;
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
                blocks_failed += 1;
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
            blocks_failed = 0;
            // a contract taken again at the start: what it differs by from the file, with this first block
            if first {
                let g = held.read().unwrap();
                for c in changed.iter_mut() {
                    if let Some(d) = first_diffs.remove(&c.address) {
                        let have_: HashSet<[u8; 32]> = c.slots.iter().map(|(k, _)| *k).collect();
                        c.slots.extend(d.into_iter().filter(|(k, _)| !have_.contains(k)));
                        if let Some(w) = g.contracts.iter().find(|w| w.c.address == c.address) {
                            (c.account, c.code) = (Some(w.c.account.clone()), Some(w.c.code.clone()));
                        }
                    }
                }
                for (address, d) in first_diffs.drain() {
                    if let Some(w) = g.contracts.iter().find(|w| w.c.address == address) {
                        changed.push(Changed { address, account: Some(w.c.account.clone()), slots: d, code: Some(w.c.code.clone()) });
                    }
                }
            }

            // told: what the block changed, then the block; and the change is kept
            let turned = b.parent != base.1;
            if turned && !first {
                between += b.number.saturating_sub(head.number + 1);
            }
            let now = shard_base::now_ns();
            let slots_changed: usize = changed.iter().map(|c| c.slots.len()).sum();
            {
                let mut g = held.write().unwrap();
                for w in g.contracts.iter_mut() {
                    w.c.storage.commit();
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
                    let flags = if heard.is_some() { rec::FROM_GOSSIP } else { 0 } | if turned { rec::NOT_THE_CHILD } else { 0 };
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
                    "{{\"chain\":{chain},\"head\":{},\"hash\":\"0x{}\",\"state_root\":\"0x{}\",\"head_time\":{},\"contracts\":{},\"slots\":{slots},\"blocks_followed\":{followed},\"blocks_between\":{between},\"gossiped_never_held\":{passed},\"walked_again\":{wrong},\"last_block_ms\":{last_ms},\"last_block_bytes\":{last_bytes},\"by\":\"{}\",\"heads\":\"{}\",\"sessions\":[{}],\"sessions_taken\":{joined},\"sessions_let_go\":{culled},\"snapshot_block\":{saved_at},\"build\":\"{}\",\"started\":{started},\"at\":{}}}",
                    b.number,
                    hex(&b.hash),
                    hex(&b.state_root),
                    b.time,
                    g.contracts.len(),
                    if by_lists { "access lists" } else { "trie nodes" },
                    if heads.is_some() { "gossip" } else { "node" },
                    sessions.join(","),
                    crate::BUILD,
                    now / 1_000_000_000
                );
                if let Some(path) = &status_file {
                    let tmp = format!("{path}.tmp");
                    let _ = std::fs::write(&tmp, &g.status).and_then(|_| std::fs::rename(&tmp, path));
                }
            }
            let lag = heard.unwrap_or(now) as f64 / 1e9 - b.time as f64;
            println!(
                "#{} ({}) {} {lag:.2} s after its time{}: {} contracts changed, {slots_changed} slots; {} in {}",
                b.number,
                short(&b.hash),
                if heard.is_some() { "gossiped" } else { "seen" },
                if turned && followed > 1 { " -- not the child of the block before" } else { "" },
                changed.len(),
                size(last_bytes),
                ms(t_block.elapsed())
            );
            head = b;

            // the state on disk, now and then
            if let (Some(path), true) = (&snapshot, written.elapsed() >= every) {
                written = Instant::now();
                if let Some(n) = save(path, &held, &head) {
                    (saved_at, tail_at_save, held_since_save) = (n, ring.as_ref().map(|r| r.tail()), false);
                }
            }
        }
    }
    // told to stop: the state (the last block applied whole) is written -- unless a ring holds every block since this
    // run last wrote it (less than half the ring written since): the next run brings the file onto them, so the
    // sessions are let go at once, and the room they leave is still free when the next run knocks
    let covered = match (ring.as_ref(), tail_at_save) {
        (Some(r), Some(t)) => r.tail().saturating_sub(t) <= r.capacity() / 2 && !held_since_save,
        _ => false,
    };
    if let (Some(path), false, false) = (&snapshot, first, covered && !a.has("--save-at-stop")) {
        save(path, &held, &head);
    }
    println!("stopped at block {} ({}): {followed} blocks followed, {between} passed between, {passed} gossiped and never held, {wrong} walked again; {}", head.number, short(&head.hash), said.lock().unwrap());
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

/// A block applied by its access list: each held contract's part of the list, and then its account set against the
/// one proved. A contract the list leaves unlike the chain's is taken whole again at the block, and what it differs by
/// is told. False: the block could not be applied (the caller puts every contract back as it was).
#[allow(clippy::too_many_arguments)]
fn apply_list(held: &Arc<RwLock<Held>>, crew: &Crew<Peer>, b: &Block, bal: &Bal, proved: &[Account], chunk: u64, changed: &mut Vec<Changed>, wrong: &mut u64, undo: &mut Undo) -> bool {
    let mut again: Vec<usize> = Vec::new();
    {
        let mut g = held.write().unwrap();
        g.head = None;
        for (i, (w, acct)) in g.contracts.iter_mut().zip(proved).enumerate() {
            w.c.storage.begin();
            let (was, code_was, mut slots) = (w.c.account.clone(), w.c.account.code_hash, Vec::new());
            if let Some(ch) = bal.of(&w.c.address) {
                undo.accounts.push((i, was.clone()));
                if ch.code().is_some() {
                    undo.codes.push((i, w.c.code.clone()));
                }
                w.c.apply_told(&ch, &mut |key, value| slots.push((key, word(value))));
            }
            if w.c.account != *acct {
                again.push(i);
            } else if !slots.is_empty() || was != *acct {
                let code = (acct.code_hash != code_was).then(|| w.c.code.clone());
                changed.push(Changed { address: w.c.address, account: (was != *acct).then(|| acct.clone()), slots, code });
            }
        }
    }
    for i in again {
        *wrong += 1;
        let (address, name) = {
            let g = held.read().unwrap();
            (g.contracts[i].c.address, g.contracts[i].name.clone())
        };
        eprintln!("run: block {}: {name} is not the chain's after the block's list: taken whole again", b.number);
        let mut fresh = Watched::new(address, &name);
        if whole(crew, b, &mut fresh, chunk).is_err() {
            return false;
        }
        // what it differs by from the state last told (the list's part undone: its storage, account and code as they
        // were), then it takes the contract's place
        let mut g = held.write().unwrap();
        let (acct_was, code_was) = (undo.accounts.iter().rev().find(|(j, _)| *j == i).map(|(_, a)| a.clone()), undo.codes.iter().rev().find(|(j, _)| *j == i).map(|(_, c)| c.clone()));
        let w = &mut g.contracts[i];
        w.c.storage.rollback();
        if let Some(a) = acct_was {
            w.c.account = a;
        }
        if let Some(c) = code_was {
            w.c.code = c;
        }
        let slots = differences(&mut w.c, &mut fresh.c);
        changed.retain(|c| c.address != address);
        changed.push(Changed { address, account: Some(fresh.c.account.clone()), slots, code: Some(fresh.c.code.clone()) });
        fresh.c.storage.begin();
        undo.replaced.push((i, std::mem::replace(&mut w.c, fresh.c)));
    }
    true
}

/// A block applied by walking each contract's storage trie from what is held to the root the proved account names:
/// planned while readers read, applied in one short step. False: the block could not be applied (the caller puts every
/// contract back as it was). Contracts whose code hash changed are named in `code_due`.
#[allow(clippy::too_many_arguments)]
fn apply_walk(held: &Arc<RwLock<Held>>, crew: &Crew<Peer>, b: &Block, proved: &[Account], changed: &mut Vec<Changed>, wrong: &mut u64, bytes: &mut u64, code_due: &mut Vec<usize>, undo: &mut Undo) -> bool {
    let root = b.state_root;
    for _ in 0..3 {
        let plans = {
            let g = held.read().unwrap();
            let read: Vec<(&Contract, [u8; 32])> = g.contracts.iter().zip(proved).map(|(w, acct)| (&w.c, acct.storage_root)).collect();
            heal::plan_with(&mut |sets, hashes| nodes(crew, root, sets, hashes), &read)
        };
        let plans = match plans {
            Ok(p) => p,
            Err(m) => {
                eprintln!("run: block {}: the walk: {m}: asked again", b.number);
                continue;
            }
        };
        *bytes += plans.iter().map(|(_, h)| h.bytes).sum::<u64>();
        let mut g = held.write().unwrap();
        g.head = None;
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
            return true;
        }
        // one contract came out unlike the chain's: every one is put back, and the walk is done again
        *wrong += bad;
        std::mem::take(undo).restore(&mut g);
        eprintln!("run: block {}: {bad} contracts came out of the walk with another root than the chain's: walked again", b.number);
    }
    false
}

/// The state written to its file; the block it is of. Only a whole block's state is written.
fn save(path: &str, held: &Arc<RwLock<Held>>, head: &Block) -> Option<u64> {
    let (t, g) = (Instant::now(), held.read().unwrap());
    if g.head.as_ref().map(|h| h.hash) != Some(head.hash) {
        eprintln!("run: {path}: not written: no block is held whole at this moment");
        return None;
    }
    match store::save(path, g.chain, head, g.contracts.iter().map(|w| &w.c), g.contracts.len()) {
        Ok(slots) => {
            println!("{path}: the state of block {} written: {} contracts, {slots} slots [{}]", head.number, g.contracts.len(), ms(t.elapsed()));
            Some(head.number)
        }
        Err(e) => {
            eprintln!("run: {path}: {e}");
            None
        }
    }
}
