//! `evm-shard watch`: contracts taken whole from the network, then kept true block after block.
//!
//! First every watched contract is downloaded at one head: its account (proved against the head's state root), every
//! slot of its storage (in runs, each proved against the account's storage root), its code (by its hash). From then
//! on, for every new block:
//!
//! * the account is asked for again and proved against the NEW state root -- so the chain's own word for the
//!   contract's storage after the block is in hand;
//! * the copy is brought to it: on a chain whose headers commit to access lists (EIP-7928), by the block's list --
//!   asked of a peer, its hash set against the header, the contract's part applied; elsewhere by trie nodes
//!   ([`crate::heal`]);
//! * the root of the copy is set against the account's storage root. Equal: every slot held is the chain's.
//!
//! What is printed is what each of these cost: bytes, round trips, time.

use crate::args::Args;
use crate::chain::{self, Block};
use crate::heal;
use crate::hex::{hex, ms, short, size, unhex};
use crate::peers::{head_of, newest_of};
use crate::pool::Pool;
use crate::sync::{self, Miss, WAIT};
use shard_net::peer::Start;
use shard_net::Peer;
use shard_state::bal::word;
use shard_state::{Bal, Contract};
use std::time::{Duration, Instant};

pub(crate) struct Watched {
    pub(crate) c: Contract,
    pub(crate) name: String,
    /// Blocks that changed its storage, slots set and cleared in them, and the trie nodes and round trips of its walks.
    changed: u32,
    slots: u64,
    rounds: u64,
    nodes: u64,
    /// Blocks after which the copy was not the chain's (and was taken whole again).
    wrong: u32,
}

impl Watched {
    pub(crate) fn new(address: [u8; 20], name: &str) -> Watched {
        Watched { c: Contract::new(address), name: name.to_string(), changed: 0, slots: 0, rounds: 0, nodes: 0, wrong: 0 }
    }
}

/// A v4 pool watched inside the PoolManager: its id, its name, and its first word (price and tick) as last seen.
struct V4 {
    id: [u8; 32],
    name: String,
    word0: [u8; 32],
}

/// Runs `f` on the session; a session that fails is left for the next node for which `good` holds, and `f` runs
/// again there -- on six nodes at the most.
pub(crate) fn with<T>(pool: &mut Pool, peer: &mut Peer, good: &dyn Fn(&Peer) -> bool, mut f: impl FnMut(&mut Peer) -> Result<T, Miss>) -> Result<T, Miss> {
    let mut last = Miss::NoState;
    for _ in 0..6 {
        match f(peer) {
            Ok(x) => return Ok(x),
            Err(m) => {
                eprintln!("watch: {} ({}): {m}", peer.addr, peer.client.chars().take(32).collect::<String>());
                last = m;
                match pool.session(good) {
                    Some(p) => *peer = p,
                    None => return Err(last),
                }
            }
        }
    }
    Err(last)
}

/// Whether the node knows a header of the hash a gossiped block names, saying of it what the gossip said (its
/// number, its state root). A block just gossiped may not have reached the node yet: asked for a few seconds.
pub(crate) fn known_to(p: &mut Peer, b: &Block) -> Result<bool, Miss> {
    for _ in 0..50 {
        let raws = p.headers(Start::Hash(b.hash), 1, false, WAIT)?;
        if let Some(h) = raws.first().and_then(|raw| chain::read(raw)) {
            return Ok(h.hash == b.hash && h.number == b.number && h.state_root == b.state_root && h.parent == b.parent);
        }
        p.idle(Duration::from_millis(80))?;
    }
    Ok(false)
}

/// A Uniswap v3 pool's price as its storage says it: slot 0 packs sqrtPriceX96 (160 bits) and the tick (24 bits,
/// signed) from the low end; slot 4 is the liquidity in range.
fn v3(c: &Contract) -> String {
    price(&c.slot(&word(&[0])), &c.slot(&word(&[4])))
}

/// The same of a v4 pool, whose state begins at `at` in the PoolManager: its first word packs price and tick as a
/// v3 pool's slot 0 does, the liquidity is three words on.
fn v4(c: &Contract, id: &[u8; 32], pools_at: u8) -> String {
    let at = crate::pools::v4_state(id, pools_at);
    price(&c.slot(&at), &c.slot(&crate::pools::after(&at, 3)))
}

fn price(s0: &[u8; 32], s4: &[u8; 32]) -> String {
    let sqrt = s0[12..32].iter().fold(0f64, |v, b| v * 256.0 + *b as f64) / 2f64.powi(96);
    let tick = (i32::from_be_bytes([0, s0[9], s0[10], s0[11]]) << 8) >> 8;
    let liquidity = u128::from_be_bytes(s4[16..32].try_into().unwrap());
    format!("tick {tick}, token1/token0 {:.6e}, liquidity {liquidity}", sqrt * sqrt)
}

/// One contract whole, at `head`: its account, its storage, its code.
pub(crate) fn whole(pool: &mut Pool, peer: &mut Peer, good: &dyn Fn(&Peer) -> bool, head: &Block, w: &mut Watched, chunk: u64) -> Result<(), Miss> {
    let (root, key, t0) = (head.state_root, w.c.key, Instant::now());
    let (acct, _) = with(pool, peer, good, |p| sync::account(p, &root, &key))?;
    let Some(acct) = acct else {
        println!("  {}: the state has no such account", w.name);
        w.c = Contract::new(w.c.address);
        return Ok(());
    };
    w.c.account = acct;
    let (mut cursor, mut said, mut requests, mut bytes) = ([0u8; 32], Instant::now(), 0, 0);
    let (c, name) = (&mut w.c, &w.name);
    with(pool, peer, good, |p| {
        let got = sync::storage(p, &root, c, &mut cursor, chunk, &mut |n| {
            if said.elapsed() > Duration::from_secs(10) {
                eprintln!("  {name}: {n} slots so far");
                said = Instant::now();
            }
        });
        if let Ok(f) = &got {
            (requests, bytes) = (requests + f.requests, bytes + f.bytes);
        }
        got
    })?;
    let coded = with(pool, peer, good, |p| sync::code(p, c));
    println!(
        "  {}: {} slots in {} ({} requests, {}), {} trie nodes rebuilt, storage root {} = the account's; code {}",
        w.name,
        c.storage.len(),
        ms(t0.elapsed()),
        requests,
        size(bytes),
        c.storage.nodes(),
        short(&c.account.storage_root),
        match coded {
            Ok(()) => format!("{} = its hash", size(c.code.len() as u64)),
            Err(m) => format!("not had ({m})"),
        }
    );
    Ok(())
}

pub fn run(a: &Args) {
    let (mut pool, chunk, blocks) = (Pool::new(a), a.num("--chunk", 1 << 20), a.num("--blocks", 20));
    // what is watched: --contract ADDRESS[=name], and --contracts FILE (a line each; `v4:ID=name` names a pool of the
    // v4 PoolManager, which is then one of the contracts)
    let mut specs: Vec<String> = a.all("--contract").iter().map(|s| s.to_string()).collect();
    if let Some(file) = a.get("--contracts") {
        let text = std::fs::read_to_string(file).unwrap_or_else(|e| crate::die(&format!("{file}: {e}")));
        specs.extend(text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_string));
    }
    let (mut watched, mut v4s): (Vec<Watched>, Vec<V4>) = (Vec::new(), Vec::new());
    for s in &specs {
        let (what, name) = s.split_once('=').unwrap_or((s, s));
        if let Some(id) = what.strip_prefix("v4:") {
            let id: [u8; 32] = unhex(id).unwrap_or_else(|| crate::die(&format!("{what}: a v4 pool's id is 32 bytes")));
            v4s.push(V4 { id, name: name.to_string(), word0: [0; 32] });
        } else {
            let address: [u8; 20] = unhex(what).unwrap_or_else(|| crate::die(&format!("{what}: an address (0x.. of 20 bytes), then =name if it has one")));
            watched.push(Watched::new(address, name));
        }
    }
    if watched.is_empty() {
        crate::die("--contract 0xADDRESS[=name] once or more, or --contracts FILE");
    }
    let manager: [u8; 20] = unhex(crate::pools::V4_POOL_MANAGER).unwrap();
    let pools_at = a.num("--v4-slot", 6) as u8;
    if !v4s.is_empty() && !watched.iter().any(|w| w.c.address == manager) {
        crate::die("a v4 pool is watched inside the PoolManager: it must be one of the contracts");
    }
    // the first node let in says what kind of chain this is: do its headers commit to access lists?
    let any = |p: &Peer| p.snap >= 1;
    let Some(mut peer) = pool.session(&any) else { crate::die(&format!("no node that speaks snap ({})", pool.said())) };
    let mut head = with(&mut pool, &mut peer, &any, head_of).unwrap_or_else(|m| crate::die(&format!("no head: {m}")));
    let by_lists = head.bal_hash.is_some() && !a.has("--heal");
    let lists = |p: &Peer| p.snap >= 1 && p.has_access_lists();
    let nodes = |p: &Peer| p.snap == 1;
    let good: &dyn Fn(&Peer) -> bool = if by_lists { &lists } else { &nodes };
    if !good(&peer) {
        peer = pool.session(good).unwrap_or_else(|| crate::die(&format!("no node that gives {} ({})", if by_lists { "access lists and state" } else { "trie nodes (snap/1: try --snap 1)" }, pool.said())));
        head = with(&mut pool, &mut peer, good, head_of).unwrap_or_else(|m| crate::die(&format!("no head: {m}")));
    }
    println!("head {} ({}), a header of {} fields: kept true by {}", head.number, short(&head.hash), head.fields, if by_lists { "the blocks' access lists (EIP-7928)" } else { "trie nodes (snap/1)" });
    // --heads RING: the blocks to follow come from the consensus layer's gossip (cochain's beacon ring), opened now
    // so that what is gossiped while the contracts are downloaded is not missed
    let mut heads = a.get("--heads").map(|path| crate::beacon::Heads::open(path, a.get("--network").map(|_| a.num("--network", 0))).unwrap_or_else(|e| crate::die(&format!("{path}: {e}"))));
    if heads.is_some() && by_lists {
        crate::die("--heads reads the consensus layer's blocks as they are before Glamsterdam: not on a chain past it");
    }

    // every contract whole, at one head
    let (t0, mut again) = (Instant::now(), 0);
    'whole: loop {
        for w in watched.iter_mut() {
            match whole(&mut pool, &mut peer, good, &head, w, chunk) {
                Ok(()) => {}
                Err(Miss::NoState) => {
                    // (the session's Status names the head of its first moment: the newest is asked for)
                    again += 1;
                    let newer = with(&mut pool, &mut peer, good, |p| newest_of(p, &head)).unwrap_or_else(|m| crate::die(&format!("no head: {m}")));
                    if again > 5 || newer.number == head.number {
                        crate::die(&format!("{}: no node reached holds a state for as long as its download takes ({})", w.name, pool.said()));
                    }
                    eprintln!("watch: block {} went out of the nodes' reach during the download: again, at block {}", head.number, newer.number);
                    head = newer;
                    continue 'whole;
                }
                Err(m) => crate::die(&format!("{}: {m} ({})", w.name, pool.said())),
            }
            if a.has("--v3") && w.c.address != manager {
                println!("    {}", v3(&w.c));
            }
        }
        break;
    }
    if let Some(m) = watched.iter().find(|w| w.c.address == manager) {
        for p in v4s.iter_mut() {
            p.word0 = m.c.slot(&crate::pools::v4_state(&p.id, pools_at));
            if a.has("--v3") {
                println!("    {}: {}", p.name, if p.word0 == [0; 32] { "no such pool".to_string() } else { v4(&m.c, &p.id, pools_at) });
            }
        }
    }
    let held: usize = watched.iter().map(|w| w.c.storage.len()).sum();
    println!("held: {} contracts, {held} slots, all of block {} -- {} from the first request\n", watched.len(), head.number, ms(t0.elapsed()));

    // block after block
    let keys: Vec<[u8; 32]> = watched.iter().map(|w| w.c.key).collect();
    let (mut ways, by_proofs) = (crate::accounts::Ways::default(), a.has("--proofs"));
    let (mut done, mut total_bytes, mut total_time, mut total_trips) = (0u64, 0u64, Duration::ZERO, 0u64);
    while done < blocks {
        // the next blocks: as the consensus layer gossips them (--heads: with the time each was heard), or as the
        // node that serves the state names them
        let found: Vec<(Block, Option<u64>)> = match heads.as_mut() {
            Some(h) => {
                let Some(heard) = h.next() else {
                    if let Err(f) = peer.idle(Duration::from_millis(40)) {
                        eprintln!("watch: {} ({}): {f}: another node is looked for", peer.addr, peer.client.chars().take(32).collect::<String>());
                        peer = pool.session(good).unwrap_or_else(|| crate::die(&format!("no node left ({})", pool.said())));
                    }
                    continue;
                };
                // a block of before the fork, or an envelope after it (a bid alone names no state root: passed over)
                let Some(s) = heard.seen() else { continue };
                // what the gossip says is not yet checked by a signature: a block is taken as the next only where
                // it fits what is held, or where the node that serves the state knows it too
                let b = Block { number: s.number, hash: s.hash, parent: s.parent, state_root: s.state_root, bal_hash: None, time: s.time, gas_used: 0, base_fee: 0, fields: 0, raw: Default::default() };
                if s.parent == head.hash {
                    if s.number != head.number.saturating_add(1) {
                        println!("a gossiped block ({}) names block {} as its parent and itself number {}: passed over", short(&s.hash), head.number, s.number);
                        continue;
                    }
                } else if s.number == head.number && s.hash != head.hash {
                    println!("#{} ({}) was gossiped too: a second block at this height -- which of the two the chain keeps, the next block says", s.number, short(&s.hash));
                    continue;
                } else if s.number > head.number && s.number - head.number <= 512 {
                    // not the child of what is held: blocks between were not heard, or the chain turned
                    let known = with(&mut pool, &mut peer, good, |p| known_to(p, &b));
                    if !matches!(known, Ok(true)) {
                        println!("a gossiped block {} ({}) is not the child of block {} and the node asked does not know it: passed over", s.number, short(&s.hash), head.number);
                        continue;
                    }
                } else {
                    continue;
                }
                vec![(b, Some(s.heard_ns))]
            }
            None => {
                let next = head.number.saturating_add(1);
                let read = with(&mut pool, &mut peer, good, |p| {
                    let raws = p.headers(Start::Number(next), 8, false, WAIT)?;
                    raws.iter().map(|raw| chain::read(raw).ok_or(Miss::Bad("a header that does not read"))).collect::<Result<Vec<Block>, Miss>>()
                });
                let blocks_read = match read {
                    Ok(r) => r,
                    Err(m) => crate::die(&format!("headers: {m} ({})", pool.said())),
                };
                if blocks_read.is_empty() {
                    if let Err(f) = peer.idle(Duration::from_millis(400)) {
                        eprintln!("watch: {} ({}): {f}: another node is looked for", peer.addr, peer.client.chars().take(32).collect::<String>());
                        peer = pool.session(good).unwrap_or_else(|| crate::die(&format!("no node left ({})", pool.said())));
                    }
                    continue;
                }
                blocks_read.into_iter().map(|b| (b, None)).collect()
            }
        };
        for (b, heard) in found {
            if heard.is_none() && b.number != head.number.saturating_add(1) {
                break;
            }
            let lag = heard.unwrap_or_else(shard_base::now_ns) as f64 / 1e9 - b.time as f64;
            let (t_block, bytes_before, trips_before, root) = (Instant::now(), peer.received, peer.answered, b.state_root);
            let mut line = format!("#{} ({}) {} {lag:.2} s after its time", b.number, short(&b.hash), if heard.is_some() { "gossiped" } else { "seen" });
            if b.parent != head.hash {
                line += if b.number == head.number.saturating_add(1) { " -- NOT the child of the block before: the chain turned" } else { " -- blocks between were not heard" };
            }
            // one round trip: every watched account proved against the new state root, and with them -- where the
            // chain has them -- the block's access list, its hash the header's. A block just gossiped is not yet in the
            // node asked: it says so, and is asked again
            let list_of = if by_lists { b.bal_hash.map(|h| (b.hash, h)) } else { None };
            let mut asked = 1;
            let got = with(&mut pool, &mut peer, good, |p| loop {
                // the watched accounts in the new state: on a chain without access lists, by a walk of the account
                // trie that asks only for the nodes that moved (--proofs: by a proof of each, as with lists)
                let had = if by_lists || by_proofs {
                    sync::block(p, &root, &keys, list_of).map(|(accounts, list)| {
                        let bytes: u64 = accounts.iter().map(|(_, n)| *n as u64).sum();
                        (accounts.into_iter().map(|(acct, _)| acct.unwrap_or_default()).collect::<Vec<_>>(), list, format!("{} accounts proved ({} of proofs)", keys.len(), size(bytes)))
                    })
                } else {
                    let walked = crate::accounts::walk(&root, &keys, &mut ways, &mut |places, _| {
                        let (before, sets) = (p.received, places.iter().map(|c| vec![c.clone()]).collect::<Vec<_>>());
                        let nodes = p.trie_nodes(&root, &sets, WAIT)?;
                        Ok((nodes, p.received - before))
                    });
                    walked.map(|w| {
                        let said = format!("{} accounts: {} nodes of the account trie ({}) in {} round trips, the ways of {} walked to their end", keys.len(), w.nodes, size(w.bytes), w.rounds, w.reached);
                        (ways.accounts.iter().map(|acct| acct.clone().unwrap_or_default()).collect::<Vec<_>>(), None, said)
                    })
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
            })
            .unwrap_or_else(|m| crate::die(&format!("block {}: {m} ({})", b.number, pool.said())));
            let Some((proved, list, said)) = got else {
                // gossiped, and no node came to hold its state: not a block of the chain (or not yet): what is held stays
                println!("{line}; the node asked {asked} times never had its state: passed over");
                continue;
            };
            if let Some(ns) = heard {
                line += &format!("; the node had it at the {asked}. ask, {:.0} ms after it was gossiped", shard_base::now_ns().saturating_sub(ns) as f64 / 1e6);
            }
            let was: Vec<[u8; 32]> = watched.iter().map(|w| w.c.account.storage_root).collect();
            line += &format!("; {said}");
            let bal = list.as_deref().map(|raw| Bal::read(raw).unwrap_or_else(|| crate::die(&format!("block {}: the header's access list does not read here: {}", b.number, hex(&raw[..raw.len().min(64)])))));
            if let (Some(bal), Some(raw)) = (&bal, &list) {
                line += &format!(" and the access list ({}: {} accounts, {} slots written)", size(raw.len() as u64), bal.accounts().count(), bal.accounts().map(|c| c.written()).sum::<usize>());
            }
            println!("{line}, in {}", ms(t_block.elapsed()));
            if let Some(bal) = &bal {
                for (w, proved) in watched.iter_mut().zip(&proved) {
                    let mut said = format!("  {}: ", w.name);
                    match bal.of(&w.c.address) {
                        Some(ch) => {
                            let ap = w.c.apply(&ch);
                            said += &format!("the list sets {} slots, clears {}, writes {} as they were", ap.set, ap.cleared, ap.same);
                            w.slots += (ap.set + ap.cleared) as u64;
                        }
                        None => said += "not in the list",
                    }
                    if w.c.account == *proved {
                        println!("{said}; its account after = the chain's");
                        continue;
                    }
                    // the copy is not the chain's: said loudly, and the contract taken whole again
                    w.wrong += 1;
                    println!(
                        "{said}; WRONG: held nonce {} balance 0x{} storage {} code {}, the chain's nonce {} balance 0x{} storage {} code {} -- taken whole again",
                        w.c.account.nonce, hex(&w.c.account.balance), short(&w.c.account.storage_root), short(&w.c.account.code_hash),
                        proved.nonce, hex(&proved.balance), short(&proved.storage_root), short(&proved.code_hash)
                    );
                    whole(&mut pool, &mut peer, good, &b, w, chunk).unwrap_or_else(|m| crate::die(&format!("{}: {m}", w.name)));
                }
            } else {
                // the contracts whose storage root moved, walked together down to what changed
                let t = Instant::now();
                let healed = with(&mut pool, &mut peer, good, |p| heal::heal_all(p, &root, watched.iter_mut().zip(&proved).map(|(w, proved)| (&mut w.c, proved.storage_root)).collect()))
                    .unwrap_or_else(|m| crate::die(&format!("block {}: {m} ({})", b.number, pool.said())));
                for ((w, proved), h) in watched.iter_mut().zip(proved).zip(&healed) {
                    w.c.account = proved;
                    if h.nodes > 0 || h.removed > 0 {
                        println!("  {}: {} slots set, {} gone, by {} trie nodes ({}) in {} round trips; its storage root after = the chain's", w.name, h.set, h.removed, h.nodes, size(h.bytes), h.rounds);
                        (w.slots, w.rounds, w.nodes) = (w.slots + (h.set + h.removed) as u64, w.rounds + h.rounds as u64, w.nodes + h.nodes as u64);
                    }
                }
                let same = healed.iter().filter(|h| h.nodes == 0 && h.removed == 0).count();
                if same < healed.len() {
                    println!("  ({same} of {} as before; the walks took {})", healed.len(), ms(t.elapsed()));
                } else {
                    println!("  all {same} as before = the chain's");
                }
            }
            for (w, was) in watched.iter_mut().zip(&was) {
                if w.c.account.storage_root != *was {
                    w.changed += 1;
                    if w.c.address == manager {
                        // the v4 pools whose price moved
                        for p in v4s.iter_mut() {
                            let now = w.c.slot(&crate::pools::v4_state(&p.id, pools_at));
                            if now != p.word0 {
                                p.word0 = now;
                                println!("    {}: {}", p.name, v4(&w.c, &p.id, pools_at));
                            }
                        }
                    } else if a.has("--v3") {
                        println!("    {}: {}", w.name, v3(&w.c));
                    }
                }
            }
            let (took, bytes, trips) = (t_block.elapsed(), peer.received.saturating_sub(bytes_before), peer.answered.saturating_sub(trips_before));
            println!("  = block {} held and proved {} after its header came: {} received, {trips} answers", b.number, ms(took), size(bytes));
            (total_bytes, total_time, total_trips, done) = (total_bytes + bytes, total_time + took, total_trips + trips, done + 1);
            head = b;
            if done >= blocks {
                break;
            }
        }
    }
    let n = done.max(1);
    println!("\n{done} blocks followed: {} and {} a block ({:.1} answers), all contracts together", size(total_bytes / n), ms(total_time / n as u32), total_trips as f64 / n as f64);
    for w in &watched {
        println!(
            "  {}: {} slots held; its storage changed in {} of {done} blocks ({} slots){}{}",
            w.name,
            w.c.storage.len(),
            w.changed,
            w.slots,
            if w.nodes > 0 { format!("; {} trie nodes in {} round trips", w.nodes, w.rounds) } else { String::new() },
            if w.wrong > 0 { format!("; WRONG {} times", w.wrong) } else { String::new() }
        );
    }
    println!("{}", pool.said());
    peer.leave();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pools_price_is_read_from_its_slots() {
        let mut c = Contract::new([1; 20]);
        // slot 0: sqrtPriceX96 = 2^96 (a price of one), tick -5 above it, other fields above the tick
        let mut s0 = [0u8; 32];
        s0[19] = 1;
        s0[9..12].copy_from_slice(&[0xff, 0xff, 0xfb]);
        s0[8] = 0x07;
        c.set_slot(&word(&[0]), &s0);
        c.set_slot(&word(&[4]), &[0x01, 0x00]);
        assert_eq!(v3(&c), "tick -5, token1/token0 1.000000e0, liquidity 256");
    }
}
