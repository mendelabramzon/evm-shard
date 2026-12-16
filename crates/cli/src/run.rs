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
//!   and the snapshot, written every `--snapshot-every` seconds (600) and when it is told to stop.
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
}

/// What a block changed of one held contract: its account after (if that changed) and its slots that changed, each
/// with its value after (zero: cleared).
struct Changed {
    address: [u8; 20],
    account: Option<Account>,
    slots: Vec<([u8; 32], [u8; 32])>,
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

/// The nodes' answer for trie nodes at the places asked, raced: the first answer with any node in it.
fn nodes(crew: &Crew<Peer>, root: [u8; 32], sets: Vec<Vec<Vec<u8>>>) -> Result<(Vec<Vec<u8>>, u64), Miss> {
    crew.race(
        2,
        true,
        Arc::new(move |p: &mut Peer| {
            let before = p.received;
            let got = p.trie_nodes(&root, &sets, WAIT)?;
            Ok((got, p.received - before))
        }),
        &mut |(got, bytes): (Vec<Vec<u8>>, u64)| if got.iter().all(|n| n.is_empty()) { Err(Miss::NoState) } else { Ok((got, bytes)) },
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
        let raws = crew.race(1, false, Arc::new(move |p: &mut Peer| p.headers(Start::Number(next), 192, false, WAIT)), &mut |r: Vec<Vec<u8>>| Ok(r))?;
        let Some(last) = raws.last() else { break };
        let b = chain::read(last).ok_or(Miss::Bad("a header that does not read"))?;
        if b.number <= best.number {
            return Err(Miss::Bad("headers that do not go on"));
        }
        let more = raws.len() >= 192;
        best = b;
        if !more {
            break;
        }
    }
    Ok(best)
}

/// Whether a node knows the block a gossip named, by its hash, saying of it what the gossip said. A block just
/// gossiped may not have reached the nodes yet: asked for a few seconds.
fn known(crew: &Crew<Peer>, b: &Block) -> bool {
    let hash = b.hash;
    for _ in 0..50 {
        let r = crew.race(2, true, Arc::new(move |p: &mut Peer| p.headers(Start::Hash(hash), 1, false, WAIT)), &mut |raws: Vec<Vec<u8>>| match raws.first().and_then(|r| chain::read(r)) {
            Some(h) => Ok(h.hash == b.hash && h.number == b.number && h.state_root == b.state_root && h.parent == b.parent),
            None => Err(Miss::NoState),
        });
        match r {
            Ok(k) => return k,
            Err(_) if STOP.load(Relaxed) => return false,
            Err(_) => std::thread::sleep(Duration::from_millis(80)),
        }
    }
    false
}

/// One contract whole, at `head`, from the crew: its account (raced), every slot of its storage in proved runs (one
/// node at a time, going on from where a failed one stopped), its code (raced).
fn whole(crew: &Crew<Peer>, head: &Block, w: &mut Watched, chunk: u64) -> Result<(), Miss> {
    let (root, key, t0) = (head.state_root, w.c.key, Instant::now());
    let (acct, _) = crew.race(2, true, Arc::new(move |p: &mut Peer| p.account_range(&root, &key, &key, 4096, WAIT)), &mut |run: snap::Run| sync::account_in(&root, &key, &run))?;
    let Some(acct) = acct else {
        println!("  {}: the state has no such account", w.name);
        w.c = Contract::new(w.c.address);
        return Ok(());
    };
    let want = acct.storage_root;
    (w.c.account, w.c.storage) = (acct, Trie::new());
    let (mut cursor, mut requests, mut bytes, mut fails, mut said) = ([0u8; 32], 0u32, 0u64, 0, Instant::now());
    while want != EMPTY_ROOT {
        let from = cursor;
        let got = crew.race(1, false, Arc::new(move |p: &mut Peer| p.storage_range(&root, &key, &from, chunk, WAIT)), &mut |run: snap::Run| {
            if run.items.is_empty() && run.proof.is_empty() {
                return Err(Miss::NoState);
            }
            let leaves: Vec<Leaf> = run.items.iter().map(|(k, v)| Leaf { key: k, value: v }).collect();
            let more = range::verify(&want, &from, &leaves, &run.proof).map_err(|_| Miss::Bad("a run of slots does not hold"))?;
            Ok((run, more))
        });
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
            w.c.storage.insert(k, v);
        }
        if said.elapsed() > Duration::from_secs(10) {
            eprintln!("  {}: {} slots so far", w.name, w.c.storage.len());
            said = Instant::now();
        }
        match (more, run.items.last().and_then(|(k, _)| sync::after(k))) {
            (true, Some(next)) => cursor = next,
            _ => break,
        }
    }
    if w.c.storage.root() != want {
        return Err(Miss::Bad("the slots together are not the storage"));
    }
    let code_hash = w.c.account.code_hash;
    w.c.code = if w.c.account.has_code() {
        crew.race(2, true, Arc::new(move |p: &mut Peer| p.codes(&[code_hash], WAIT)), &mut |codes: Vec<Vec<u8>>| codes.into_iter().find(|c| keccak256(c) == code_hash).ok_or(Miss::NoState)).unwrap_or_default()
    } else {
        Vec::new()
    };
    println!(
        "  {}: {} slots in {} ({requests} requests, {}), storage root {} = the account's; code {}",
        w.name,
        w.c.storage.len(),
        ms(t0.elapsed()),
        size(bytes),
        short(&want),
        if w.c.code.is_empty() && w.c.account.has_code() { "not had".to_string() } else { format!("{} = its hash", size(w.c.code.len() as u64)) }
    );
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
            let b = Block { number: s.number, hash: s.hash, parent: s.parent, state_root: s.state_root, bal_hash: None, time: s.time, gas_used: 0, fields: 0 };
            if s.parent == head.hash {
                if s.number != head.number.saturating_add(1) {
                    return Ok(Vec::new());
                }
            } else if s.number > head.number && s.number - head.number <= 512 {
                // not the child of what is held: blocks between were not heard, or the chain turned. Taken if a node
                // that serves the state knows it too
                if !known(crew, &b) {
                    println!("a gossiped block {} ({}) is not the child of block {} and no node asked knows it: passed over", s.number, short(&s.hash), head.number);
                    return Ok(Vec::new());
                }
            } else {
                return Ok(Vec::new());
            }
            Ok(vec![(b, Some(s.heard_ns))])
        }
        None => {
            let next = head.number.saturating_add(1);
            let blocks = crew.race(2, true, Arc::new(move |p: &mut Peer| p.headers(Start::Number(next), 8, false, WAIT)), &mut |raws: Vec<Vec<u8>>| raws.iter().map(|raw| chain::read(raw).ok_or(Miss::Bad("a header that does not read"))).collect::<Result<Vec<Block>, Miss>>())?;
            if blocks.is_empty() {
                std::thread::sleep(Duration::from_millis(400));
            }
            Ok(blocks.into_iter().map(|b| (b, None)).collect())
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
    let (chain, chunk) = (a.num("--network", 1), a.num("--chunk", 2 << 20));
    let (snapshot, every) = (a.get("--snapshot").map(str::to_string), Duration::from_secs(a.num("--snapshot-every", 600)));
    let status_file = a.get("--status").map(str::to_string);
    let mut ring = a.get("--ring").map(|p| Writer::create(Path::new(p), (a.num("--ring-mb", 64) as usize) << 20).unwrap_or_else(|e| crate::die(&format!("{p}: {e}"))));

    // what is watched: --contract ADDRESS[=name] and --contracts FILE (lines that name a pool inside a contract, as
    // `v4:ID=name`, are for whoever reads the contract: passed over here)
    let mut specs: Vec<String> = a.all("--contract").iter().map(|s| s.to_string()).collect();
    if let Some(file) = a.get("--contracts") {
        let text = std::fs::read_to_string(file).unwrap_or_else(|e| crate::die(&format!("{file}: {e}")));
        specs.extend(text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with("v4:")).map(str::to_string));
    }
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

    // from the file: the contracts it has of those watched
    let mut have: HashSet<[u8; 20]> = HashSet::new();
    if let Some(path) = &snapshot {
        let t0 = Instant::now();
        match store::load(path, chain) {
            Ok(l) => {
                let slots = l.contracts.iter().map(|c| c.storage.len()).sum::<usize>();
                for c in l.contracts {
                    if let Some(w) = watched.iter_mut().find(|w| w.c.address == c.address) {
                        have.insert(c.address);
                        w.c = c;
                    }
                }
                println!("{path}: the state of block {} ({}, state root {}): {} of the {} watched contracts, {slots} slots{} [{}]", l.number, short(&l.hash), short(&l.state_root), have.len(), watched.len(), if l.broken > 0 { format!("; {} whose slots were not their storage, left out", l.broken) } else { String::new() }, ms(t0.elapsed()));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => println!("{path}: {e}: everything is taken from the network"),
        }
    }

    // a first node says what kind of chain this is: do its headers commit to access lists?
    let any = |p: &Peer| p.snap >= 1;
    let Some(mut first) = session(&mut pool, &any) else { return };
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
    let by_lists = head.bal_hash.is_some() && !a.has("--heal");
    let good: Arc<dyn Fn(&Peer) -> bool + Send + Sync> = if by_lists { Arc::new(|p: &Peer| p.snap >= 1 && p.has_access_lists()) } else { Arc::new(|p: &Peer| p.snap == 1) };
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
    if heads.is_some() && by_lists {
        crate::die("--heads reads the consensus layer's blocks as they are before Glamsterdam: not on a chain past it");
    }
    // a chain followed list by list cannot bring an old state forward by a walk (the lists between are not asked for
    // yet): of the file's contracts, those whose account is still what the file says are kept, the rest taken again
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
                    if watched.iter().find(|w| w.c.address == *address).is_some_and(|w| w.c.account != now) {
                        have.remove(address);
                    }
                }
                println!("of the file's {before} contracts {} changed since it was written: those are taken from the network again", before - have.len());
            }
            Err(_) => have.clear(),
        }
    }
    println!("chain {chain}: head {} ({}); {} contracts watched; kept true by {}; blocks from {}", head.number, short(&head.hash), watched.len(), if by_lists { "the blocks' access lists" } else { "trie nodes" }, if heads.is_some() { "the consensus layer's gossip" } else { "the serving node" });

    // every contract the file did not have: whole, from the network. (Contracts taken at different blocks are each
    // their own block's: the first block followed brings all to one.)
    let (t0, mut again) = (Instant::now(), 0);
    let mut i = 0;
    while i < watched.len() && !STOP.load(Relaxed) {
        if have.contains(&watched[i].c.address) {
            i += 1;
            continue;
        }
        match whole(&crew, &head, &mut watched[i], chunk) {
            Ok(()) => {
                (i, again) = (i + 1, 0);
            }
            Err(m) => {
                // the state went out of the nodes' reach (or they failed): again at the newest block
                again += 1;
                eprintln!("run: {}: {m}: again at a newer block", watched[i].name);
                if again > 20 {
                    crate::die(&format!("{}: no node held a state long enough to take it whole", watched[i].name));
                }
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

    let keys: Vec<[u8; 32]> = watched.iter().map(|w| w.c.key).collect();
    let by_address = watched.iter().enumerate().map(|(i, w)| (w.c.address, i)).collect();
    let held = Arc::new(RwLock::new(Held { chain, head: None, contracts: watched, by_address, status: String::new() }));
    if let Some(addr) = a.get("--rpc") {
        crate::rpc::serve(addr, held.clone());
    }

    // block after block
    let (mut ways, started) = (Ways::default(), shard_base::now_ns() / 1_000_000_000);
    let (mut followed, mut between, mut wrong, mut passed, mut first, mut written) = (0u64, 0u64, 0u64, 0u64, true, Instant::now());
    let mut saved_at = 0u64;
    let keys_ = Arc::new(keys.clone());
    'blocks: while !STOP.load(Relaxed) {
        let found = match next_blocks(&mut heads, &crew, &head) {
            Ok(f) => f,
            Err(m) => {
                eprintln!("run: the next blocks: {m}");
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        for (b, heard) in found {
            if STOP.load(Relaxed) {
                break 'blocks;
            }
            if heard.is_none() && b.number != head.number.saturating_add(1) {
                break;
            }
            let (t_block, root) = (Instant::now(), b.state_root);
            let (last_ms, mut last_bytes): (u128, u64) = (0, 0);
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
                    let walked = accounts::walk(&root, &keys, &mut ways, &mut |places| nodes(&crew, root, places.iter().map(|c| vec![c.clone()]).collect()));
                    walked.map(|w| {
                        last_bytes += w.bytes;
                        (ways.accounts.iter().map(|acct| acct.clone().unwrap_or_default()).collect::<Vec<_>>(), None)
                    })
                };
                match had {
                    // the nodes have not run the block yet: asked again in a moment
                    Err(Miss::NoState) if heard.is_some() && asked < 140 => {
                        asked += 1;
                        std::thread::sleep(Duration::from_millis(60));
                    }
                    Err(Miss::NoState) if heard.is_some() => break None,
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
                None => {
                    passed += 1;
                    println!("#{} ({}) was gossiped and no node came to hold its state: passed over", b.number, short(&b.hash));
                    continue;
                }
                Some(Err(m)) => {
                    eprintln!("run: block {}: {m}: the next block is waited for, and walked to", b.number);
                    continue 'blocks;
                }
            };

            // the storage brought to it
            let mut changed: Vec<Changed> = Vec::new();
            let mut whole_again: Vec<usize> = Vec::new();
            if let Some(raw) = &list {
                let Some(bal) = Bal::read(raw) else {
                    eprintln!("run: block {}: the header's access list does not read here: {}", b.number, hex(&raw[..raw.len().min(64)]));
                    continue;
                };
                let mut g = held.write().unwrap();
                g.head = None;
                for (i, (w, acct)) in g.contracts.iter_mut().zip(&proved).enumerate() {
                    let (was, mut slots) = (w.c.account.clone(), Vec::new());
                    if let Some(ch) = bal.of(&w.c.address) {
                        w.c.apply_told(&ch, &mut |key, value| slots.push((key, word(value))));
                    }
                    if w.c.account != *acct {
                        whole_again.push(i);
                    } else if !slots.is_empty() || was != *acct {
                        changed.push(Changed { address: w.c.address, account: (was != *acct).then(|| acct.clone()), slots });
                    }
                }
            } else {
                // found while readers go on reading, done in one short step
                let mut done = false;
                for _ in 0..3 {
                    let plans = {
                        let g = held.read().unwrap();
                        let read: Vec<(&Contract, [u8; 32])> = g.contracts.iter().zip(&proved).map(|(w, acct)| (&w.c, acct.storage_root)).collect();
                        heal::plan_with(&mut |sets| nodes(&crew, root, sets), &read)
                    };
                    let plans = match plans {
                        Ok(p) => p,
                        Err(m) => {
                            eprintln!("run: block {}: the walk: {m}: asked again", b.number);
                            continue;
                        }
                    };
                    last_bytes += plans.iter().map(|(_, h)| h.bytes).sum::<u64>();
                    let mut g = held.write().unwrap();
                    g.head = None;
                    let mut bad = 0;
                    changed.clear();
                    for ((w, acct), (ops, mut h)) in g.contracts.iter_mut().zip(&proved).zip(plans) {
                        let was = w.c.account.clone();
                        match heal::apply(&mut w.c, &ops, acct.storage_root, &mut h) {
                            Ok(slots) => {
                                w.c.account = acct.clone();
                                if !slots.is_empty() || was != *acct {
                                    let slots = slots.into_iter().map(|(key, value)| (key, value.as_deref().and_then(slot_word).unwrap_or([0; 32]))).collect();
                                    changed.push(Changed { address: w.c.address, account: (was != *acct).then(|| acct.clone()), slots });
                                }
                            }
                            Err(_) => bad += 1,
                        }
                    }
                    if bad == 0 {
                        done = true;
                        break;
                    }
                    wrong += bad;
                    eprintln!("run: block {}: {bad} contracts came out of the walk with another root than the chain's: walked again", b.number);
                }
                if !done {
                    continue;
                }
            }
            // contracts a list left unlike the chain's: said, and taken whole again
            for i in whole_again {
                wrong += 1;
                let (address, name) = {
                    let g = held.read().unwrap();
                    (g.contracts[i].c.address, g.contracts[i].name.clone())
                };
                eprintln!("run: block {}: {name} is not the chain's after the block's list: taken whole again", b.number);
                let mut fresh = Watched::new(address, &name);
                if whole(&crew, &b, &mut fresh, chunk).is_err() {
                    continue 'blocks;
                }
                held.write().unwrap().contracts[i] = fresh;
            }

            // told: what the block changed, then the block
            let turned = b.parent != head.hash;
            if turned {
                between += b.number.saturating_sub(head.number + 1);
            }
            let now = shard_base::now_ns();
            let slots_changed: usize = changed.iter().map(|c| c.slots.len()).sum();
            {
                let mut g = held.write().unwrap();
                g.head = Some(b.clone());
                if let Some(ring) = ring.as_mut() {
                    if first {
                        for w in &g.contracts {
                            ring.publish(rec::HELD, 0, now, &[&rec::Held { number: b.number, address: w.c.address, slots: w.c.storage.len() as u64, storage_root: w.c.account.storage_root }.write()]);
                        }
                    }
                    for c in &changed {
                        if let Some(acct) = &c.account {
                            ring.publish(rec::ACCOUNT, 0, now, &[&rec::Account { number: b.number, address: c.address, nonce: acct.nonce, balance: word(&acct.balance), storage_root: acct.storage_root, code_hash: acct.code_hash }.write()]);
                        }
                        for (key, value) in &c.slots {
                            ring.publish(rec::SLOT, 0, now, &[&rec::Slot { number: b.number, address: c.address, key: *key, value: *value }.write()]);
                        }
                    }
                    let flags = if heard.is_some() { rec::FROM_GOSSIP } else { 0 } | if turned && !first { rec::NOT_THE_CHILD } else { 0 };
                    ring.publish(rec::BLOCK, 0, now, &[&rec::Block { chain, number: b.number, time: b.time, hash: b.hash, parent: b.parent, state_root: b.state_root, flags, changed: changed.len() as u32 }.write()]);
                }
                (followed, first) = (followed + 1, false);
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
            let _ = last_ms;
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
                saved_at = save(path, &held, &head);
            }
        }
    }
    // told to stop: the state is written, and where it stood is said
    if let (Some(path), false) = (&snapshot, first) {
        save(path, &held, &head);
    }
    println!("stopped at block {} ({}): {followed} blocks followed, {between} passed between, {passed} gossiped and never held, {wrong} walked again; {}", head.number, short(&head.hash), said.lock().unwrap());
}

/// The state written to its file; the block it is of.
fn save(path: &str, held: &Arc<RwLock<Held>>, head: &Block) -> u64 {
    let (t, g) = (Instant::now(), held.read().unwrap());
    match store::save(path, g.chain, head, g.contracts.iter().map(|w| &w.c), g.contracts.len()) {
        Ok(slots) => {
            println!("{path}: the state of block {} written: {} contracts, {slots} slots [{}]", head.number, g.contracts.len(), ms(t.elapsed()));
            head.number
        }
        Err(e) => {
            eprintln!("run: {path}: {e}");
            0
        }
    }
}
