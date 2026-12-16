//! `evm-shard run`: the node -- the watched contracts held, kept true block after block, for as long as it runs.
//!
//! * **What it holds**: the contracts of `--contracts FILE`, whole. Read from `--snapshot FILE` if there is one (and
//!   brought to the head by a walk of what changed since, however old the file is), else taken from the network.
//! * **How it follows**: as `watch` does -- the blocks from the consensus layer's gossip (`--heads RING`) or from the
//!   serving node; the watched accounts by a walk of the account trie, their storage by a walk of what moved; on a
//!   chain with access lists (EIP-7928), by the lists. A walk is planned while readers go on reading what is held;
//!   it is applied, and held to the chain's roots, in one short step.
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
use crate::heal;
use crate::hex::{hex, ms, short, size, unhex};
use crate::peers::{head_of, newest_of};
use crate::pool::Pool;
use crate::store;
use crate::sync::{self, Miss, WAIT};
use crate::watch::{known_to, whole, with, Watched};
use shard_base::rec::shard as rec;
use shard_base::ring::Writer;
use shard_net::peer::Start;
use shard_net::Peer;
use shard_state::bal::word;
use shard_state::contract::slot_word;
use shard_state::{Account, Bal, Contract};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, RwLock};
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

/// The blocks to follow next, as `watch` finds them: from the gossip (each with when it was heard) or from the node.
/// Empty: none yet (a moment was waited).
fn next_blocks(heads: &mut Option<Heads>, pool: &mut Pool, peer: &mut Peer, good: &dyn Fn(&Peer) -> bool, head: &Block) -> Result<Vec<(Block, Option<u64>)>, Miss> {
    match heads.as_mut() {
        Some(h) => {
            let Some(s) = h.next() else {
                peer.idle(Duration::from_millis(40))?;
                return Ok(Vec::new());
            };
            let b = Block { number: s.number, hash: s.hash, parent: s.parent, state_root: s.state_root, bal_hash: None, time: s.time, gas_used: 0, fields: 0 };
            if s.parent == head.hash {
                if s.number != head.number.saturating_add(1) {
                    return Ok(Vec::new());
                }
            } else if s.number > head.number && s.number - head.number <= 512 {
                // not the child of what is held: blocks between were not heard, or the chain turned. Taken if the node
                // that serves the state knows it too
                if !matches!(with(pool, peer, good, |p| known_to(p, &b)), Ok(true)) {
                    println!("a gossiped block {} ({}) is not the child of block {} and the node asked does not know it: passed over", s.number, short(&s.hash), head.number);
                    return Ok(Vec::new());
                }
            } else {
                return Ok(Vec::new());
            }
            Ok(vec![(b, Some(s.heard_ns))])
        }
        None => {
            let next = head.number.saturating_add(1);
            let blocks = with(pool, peer, good, |p| {
                let raws = p.headers(Start::Number(next), 8, false, WAIT)?;
                raws.iter().map(|raw| chain::read(raw).ok_or(Miss::Bad("a header that does not read"))).collect::<Result<Vec<Block>, Miss>>()
            })?;
            if blocks.is_empty() {
                peer.idle(Duration::from_millis(400))?;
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
    let Some(mut peer) = session(&mut pool, &any) else { return };
    let mut head = loop {
        match with(&mut pool, &mut peer, &any, head_of) {
            Ok(b) => break b,
            Err(m) => {
                eprintln!("run: no head: {m}");
                let Some(p) = session(&mut pool, &any) else { return };
                peer = p;
            }
        }
    };
    let by_lists = head.bal_hash.is_some() && !a.has("--heal");
    let lists = |p: &Peer| p.snap >= 1 && p.has_access_lists();
    let nodes = |p: &Peer| p.snap == 1;
    let good: &dyn Fn(&Peer) -> bool = if by_lists { &lists } else { &nodes };
    if !good(&peer) {
        let Some(p) = session(&mut pool, good) else { return };
        peer = p;
    }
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
        match with(&mut pool, &mut peer, good, |p| sync::block(p, &root, &keys, None)) {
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
        match whole(&mut pool, &mut peer, good, &head, &mut watched[i], chunk) {
            Ok(()) => {
                (i, again) = (i + 1, 0);
            }
            Err(Miss::NoState) if again < 5 => {
                again += 1;
                if let Ok(newer) = with(&mut pool, &mut peer, good, |p| newest_of(p, &head)) {
                    head = newer;
                }
            }
            Err(m) => {
                eprintln!("run: {}: {m}: another node", watched[i].name);
                let Some(p) = session(&mut pool, good) else { return };
                peer = p;
                if let Ok(newer) = with(&mut pool, &mut peer, good, head_of) {
                    head = newer;
                }
                again = 0;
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
    'blocks: while !STOP.load(Relaxed) {
        let found = match next_blocks(&mut heads, &mut pool, &mut peer, good, &head) {
            Ok(f) => f,
            Err(m) => {
                eprintln!("run: {} ({}): {m}: another node is looked for", peer.addr, peer.client.chars().take(32).collect::<String>());
                let Some(p) = session(&mut pool, good) else { break };
                peer = p;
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
            let (t_block, bytes_before, root) = (Instant::now(), peer.received, b.state_root);
            let (last_ms, last_bytes): (u128, u64);
            // the watched accounts in the new state (and, where the chain has them, the block's access list)
            let list_of = if by_lists { b.bal_hash.map(|h| (b.hash, h)) } else { None };
            let mut asked = 1;
            let got = with(&mut pool, &mut peer, good, |p| loop {
                let had = if by_lists {
                    sync::block(p, &root, &keys, list_of).map(|(accounts, list)| (accounts.into_iter().map(|(acct, _)| acct.unwrap_or_default()).collect::<Vec<_>>(), list))
                } else {
                    let walked = accounts::walk(&root, &keys, &mut ways, &mut |places| {
                        let (before, sets) = (p.received, places.iter().map(|c| vec![c.clone()]).collect::<Vec<_>>());
                        let nodes = p.trie_nodes(&root, &sets, WAIT)?;
                        Ok((nodes, p.received - before))
                    });
                    walked.map(|_| (ways.accounts.iter().map(|acct| acct.clone().unwrap_or_default()).collect::<Vec<_>>(), None))
                };
                match had {
                    Err(Miss::NoState) if heard.is_some() => {
                        if asked >= 140 {
                            return Ok(None);
                        }
                        asked += 1;
                        p.idle(Duration::from_millis(60))?;
                    }
                    other => return other.map(Some),
                }
            });
            let (proved, list) = match got {
                Ok(Some(x)) => x,
                Ok(None) => {
                    passed += 1;
                    println!("#{} ({}) was gossiped and no node came to hold its state: passed over", b.number, short(&b.hash));
                    continue;
                }
                Err(m) => {
                    eprintln!("run: block {}: {m}: another node is looked for", b.number);
                    let Some(p) = session(&mut pool, good) else { break 'blocks };
                    peer = p;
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
                    let plans = with(&mut pool, &mut peer, good, |p| {
                        let g = held.read().unwrap();
                        let read: Vec<(&Contract, [u8; 32])> = g.contracts.iter().zip(&proved).map(|(w, acct)| (&w.c, acct.storage_root)).collect();
                        heal::plan_all(p, &root, &read)
                    });
                    let plans = match plans {
                        Ok(p) => p,
                        Err(m) => {
                            eprintln!("run: block {}: {m}: another node is looked for", b.number);
                            let Some(p) = session(&mut pool, good) else { break 'blocks };
                            peer = p;
                            continue 'blocks;
                        }
                    };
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
                if whole(&mut pool, &mut peer, good, &b, &mut fresh, chunk).is_err() {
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
                (last_ms, last_bytes) = (t_block.elapsed().as_millis(), peer.received.saturating_sub(bytes_before));
                let slots: usize = g.contracts.iter().map(|w| w.c.storage.len()).sum();
                g.status = format!(
                    "{{\"chain\":{chain},\"head\":{},\"hash\":\"0x{}\",\"state_root\":\"0x{}\",\"head_time\":{},\"contracts\":{},\"slots\":{slots},\"blocks_followed\":{followed},\"blocks_between\":{between},\"gossiped_never_held\":{passed},\"walked_again\":{wrong},\"last_block_ms\":{last_ms},\"last_block_bytes\":{last_bytes},\"by\":\"{}\",\"heads\":\"{}\",\"node\":\"{} {}\",\"snapshot_block\":{saved_at},\"started\":{started},\"at\":{}}}",
                    b.number,
                    hex(&b.hash),
                    hex(&b.state_root),
                    b.time,
                    g.contracts.len(),
                    if by_lists { "access lists" } else { "trie nodes" },
                    if heads.is_some() { "gossip" } else { "node" },
                    peer.addr,
                    peer.client.chars().filter(|c| c.is_ascii_graphic() && *c != '"' && *c != '\\').take(40).collect::<String>(),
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
                saved_at = save(path, &held, &head);
            }
        }
    }
    // told to stop: the state is written, and where it stood is said
    if let (Some(path), false) = (&snapshot, first) {
        save(path, &held, &head);
    }
    println!("stopped at block {} ({}): {followed} blocks followed, {between} passed between, {passed} gossiped and never held, {wrong} walked again; {}", head.number, short(&head.hash), pool.said());
    peer.leave();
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
