//! `evm-shard check-swaps`: what the node holds of its pools, set against what another path says of them.
//!
//! Every Swap a watched pool logged is read from cochain's receipts ring, where each block's receipts were checked
//! against the receipts root its header commits to. A swap's event says the pool's price and tick after it, and its
//! liquidity in range. After the block the node's slots must say the same: the price and tick of the block's last
//! swap, and its liquidity -- unless liquidity was added or taken after that swap in the same block. Logs and storage
//! are two roads to one truth; where they agree block after block, the node's copy is the chain's.
//!
//! The node is read as any user reads it: its door (`--rpc`) for the slots at the start, its ring (`--ring`) for
//! every change after. `--contracts FILE`: the pools (a line an address, and `v4:ID` lines for pools inside the v4
//! PoolManager). `--receipts RING`: cochain's. Runs `--minutes` (360), saying where it stands every `--say-every`
//! seconds (300).

use crate::args::Args;
use crate::hex::{hex, short, unhex};
use crate::pools::{after, v4_state, V4_POOL_MANAGER};
use crate::rpc::{call, elements, member};
use shard_base::keccak::keccak256;
use shard_base::rec;
use shard_base::rec::shard;
use shard_base::ring::{Poll, Reader};
use std::collections::{HashSet, BTreeMap, HashMap, VecDeque};
use std::path::Path;
use std::time::{Duration, Instant};

/// A pool: a v3 pool (its own contract) or a v4 pool (an id inside the PoolManager), and where its two slots lie.
struct Pool {
    name: String,
    /// The contract that holds its slots, and their keys as the chain keys them (keccak of the slot's number).
    holder: [u8; 20],
    slot0: [u8; 32],
    liquidity: [u8; 32],
}

/// What a block's logs said of a pool: its last swap (price, tick, liquidity after it), and whether liquidity was
/// added or taken after that swap.
#[derive(Clone, Copy, Default)]
struct Said {
    swap: Option<([u8; 20], i32, u128)>,
    order: (u64, u64),
    liquidity_after: bool,
}

#[derive(Default)]
struct Counts {
    blocks: u64,
    /// Pools that swapped in a block compared (the last swap of each), and the swaps themselves.
    pools: u64,
    swaps: u64,
    too_old: u64,
    price_equal: u64,
    tick_equal: u64,
    liquidity_compared: u64,
    liquidity_equal: u64,
    differ: u64,
    not_followed: u64,
    other_block: u64,
    missing: u64,
    before_start: u64,
}

fn word_of(s: &str) -> Option<[u8; 32]> {
    let h = s.trim_matches('"').strip_prefix("0x")?;
    unhex(&format!("{h:0>64}"))
}

pub(crate) fn bytes_of(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    shard_base::put::unhex(s.trim_matches('"').as_bytes(), &mut out).then_some(out)
}

fn tick_of(w: &[u8]) -> i32 {
    // the low three bytes, signed
    (i32::from_be_bytes([0, w[w.len() - 3], w[w.len() - 2], w[w.len() - 1]]) << 8) >> 8
}

/// The value of `key` held after `block`: the last change at or before it, else what the door said at the start.
fn value_at(history: &VecDeque<(u64, [u8; 32])>, start: &[u8; 32], block: u64) -> [u8; 32] {
    history.iter().rev().find(|(n, _)| *n <= block).map_or(*start, |(_, v)| *v)
}

pub fn run(a: &Args) {
    let t0 = Instant::now();
    let mut c = Counts::default();
    // a node's ring run over: begun again from the door, the counts and the time going on
    while check(a, t0, &mut c) {}
    say(&c, t0.elapsed());
}

/// One stretch of the check, from the door's answers on. True: the node's ring was run over (begin again).
fn check(a: &Args, t0: Instant, c: &mut Counts) -> bool {
    let door = a.get("--rpc").unwrap_or("127.0.0.1:8547").to_string();
    let (ring_path, receipts_path) = (a.get("--ring").unwrap_or_else(|| crate::die("--ring PATH: the node's ring")), a.get("--receipts").unwrap_or_else(|| crate::die("--receipts RING: cochain's receipts ring")));
    let file = a.get("--contracts").unwrap_or_else(|| crate::die("--contracts FILE: the pools"));
    let (minutes, say_every) = (a.num("--minutes", 360), Duration::from_secs(a.num("--say-every", 300)));
    let manager: [u8; 20] = unhex(V4_POOL_MANAGER).unwrap();

    // the pools
    let text = std::fs::read_to_string(file).unwrap_or_else(|e| crate::die(&format!("{file}: {e}")));
    let (mut pools, mut v3_index, mut v4_index) = (Vec::new(), HashMap::new(), HashMap::new());
    for l in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let (what, name) = l.split_once('=').unwrap_or((l, l));
        if let Some(id) = what.strip_prefix("v4:") {
            let Some(id) = unhex::<32>(id) else { continue };
            if v4_index.contains_key(&id) {
                continue;
            }
            let s = v4_state(&id, 6);
            v4_index.insert(id, pools.len());
            pools.push(Pool { name: name.to_string(), holder: manager, slot0: s, liquidity: after(&s, 3) });
        } else if let Some(addr) = unhex::<20>(what) {
            if addr != manager && !v3_index.contains_key(&addr) {
                v3_index.insert(addr, pools.len());
                pools.push(Pool { name: name.to_string(), holder: addr, slot0: shard_state::bal::word(&[0]), liquidity: shard_state::bal::word(&[4]) });
            }
        }
    }
    println!("{} pools: {} v3, {} v4", pools.len(), v3_index.len(), v4_index.len());

    // the rings at their tails, then the slots as the door has them at one block
    let ring_ino = crate::history::inode(ring_path);
    let mut ring = Reader::open(Path::new(ring_path)).unwrap_or_else(|e| crate::die(&format!("{ring_path}: {e}")));
    let mut receipts = Reader::open(Path::new(receipts_path)).unwrap_or_else(|e| crate::die(&format!("{receipts_path}: {e}")));
    let number = |r: Result<String, String>| -> u64 { r.ok().and_then(|x| word_of(&x)).map_or(0, |w| u64::from_be_bytes(w[24..].try_into().unwrap())) };
    let ask = |holder: &[u8; 20], slot: &[u8; 32]| -> Option<[u8; 32]> { call(&door, "eth_getStorageAt", &[format!("\"0x{}\"", hex(holder)), format!("\"0x{}\"", hex(slot))]).ok().and_then(|r| word_of(&r)) };
    let head_hash = || call(&door, "eth_getBlockByNumber", &["\"latest\"".to_string(), "false".to_string()]).ok().and_then(|b| member(&b, "hash").and_then(|h| unhex::<32>(h.trim_matches('"'))));
    let (mut start, mut start_block, mut start_hash) = (HashMap::new(), 0u64, [0u8; 32]);
    // (a node just started opens its door when it has a session: waited for, three minutes at the most)
    for attempt in 0..60 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(3));
        }
        let before = number(call(&door, "eth_blockNumber", &[]));
        if before == 0 {
            if attempt == 59 {
                crate::die("the door did not answer for three minutes");
            }
            continue; // no head yet (or no door): nothing else is asked
        }
        let hash_before = head_hash();
        let mut got = HashMap::new();
        for p in &pools {
            for slot in [p.slot0, p.liquidity] {
                if let Some(v) = ask(&p.holder, &slot) {
                    got.insert((p.holder, keccak256(&slot)), v);
                }
            }
        }
        let after_ = number(call(&door, "eth_blockNumber", &[]));
        if let (true, Some(h)) = (before != 0 && before == after_ && got.len() == pools.len() * 2 && hash_before == head_hash(), hash_before) {
            (start, start_block, start_hash) = (got, before, h);
            break;
        }
        if attempt == 59 {
            crate::die("the door did not answer for one block's slots for three minutes");
        }
    }
    println!("the door at block {start_block}: {} slots", start.len());

    // the event signatures
    let sig = |s: &str| keccak256(s.as_bytes());
    let (v3_swap, v4_swap) = (sig("Swap(address,address,int256,int256,uint160,uint128,int24)"), sig("Swap(bytes32,address,int128,int128,uint160,uint128,int24,uint24)"));
    let (v3_mint, v3_burn, v4_modify) = (sig("Mint(address,address,int24,int24,uint128,uint256,uint256)"), sig("Burn(address,int24,int24,uint128,uint256,uint256)"), sig("ModifyLiquidity(bytes32,address,int24,int24,int256,bytes32)"));

    let mut history: HashMap<([u8; 20], [u8; 32]), VecDeque<(u64, [u8; 32])>> = HashMap::new();
    // a key whose oldest changes were forgotten: its value is known only from this block on
    let mut known_from: HashMap<([u8; 20], [u8; 32]), u64> = HashMap::new();
    let mut followed: BTreeMap<u64, [u8; 32]> = BTreeMap::new();
    // what the logs said, by block and by the block's hash (two blocks of one height are two blocks)
    let mut said: BTreeMap<(u64, [u8; 32]), HashMap<usize, Said>> = BTreeMap::new();
    // blocks whose receipts are whole: by number and hash, whether verified
    let mut done: BTreeMap<(u64, [u8; 32]), bool> = BTreeMap::new();
    let mut restart = false;
    let (mut spoke, mut node_head) = (Instant::now(), start_block);
    // the node's state as the checker follows it, and the changes of the block under way (its BLOCK not yet read)
    let (mut state, mut pending): ((u64, [u8; 32]), Vec<shard::Slot>) = ((start_block, start_hash), Vec::new());
    // after a run of receipts lost: blocks up to this one are not compared (their logs may be half read)
    let (mut distrust_upto, mut receipts_seen) = (0u64, 0u64);
    // the block under way said a watched pool's contract HELD: its changes are not on the ring (the door again)
    let holders: HashSet<[u8; 20]> = pools.iter().map(|p| p.holder).collect();
    let (mut held_said, mut looked) = (false, Instant::now());
    let limit = Duration::from_secs(60 * minutes);
    while t0.elapsed() < Duration::from_secs(60 * minutes) && !restart {
        let mut busy = false;
        // the node's ring: every change of a tracked slot, and the blocks followed
        loop {
            match ring.poll() {
                Poll::Rec(r) => {
                    busy = true;
                    match r.kind {
                        shard::SLOT => {
                            if let Some(s) = shard::Slot::read(r.data) {
                                if pending.first().is_some_and(|p| p.number != s.number) {
                                    pending.clear(); // a block never finished
                                }
                                if start.contains_key(&(s.address, s.key)) {
                                    pending.push(s);
                                }
                            }
                        }
                        shard::HELD => {
                            if shard::Held::read(r.data).is_some_and(|h| holders.contains(&h.address)) {
                                held_said = true;
                            }
                        }
                        shard::START => {
                            pending.clear();
                            held_said = false;
                        }
                        shard::BLOCK => {
                            let Some(b) = shard::Block::read(r.data) else { continue };
                            if (b.base_number, b.base_hash) != state {
                                if b.number <= state.0 && state == (start_block, start_hash) {
                                    pending.clear(); // a block before the door's
                                    continue;
                                }
                                println!("-- the node's block {} starts from block {}, not from {} where the checker is: what it holds is asked of the door again", b.number, b.base_number, state.0);
                                restart = true;
                                break;
                            }
                            if std::mem::take(&mut held_said) {
                                println!("-- the node's block {} says a watched contract HELD (its changes are not on the ring): what it holds is asked of the door again", b.number);
                                restart = true;
                                break;
                            }
                            for s in pending.drain(..).filter(|s| s.number == b.number) {
                                let h = history.entry((s.address, s.key)).or_default();
                                h.push_back((s.number, s.value));
                                if h.len() > 400 {
                                    h.pop_front();
                                    // what held before the oldest change kept is no longer known
                                    known_from.insert((s.address, s.key), h.front().map_or(u64::MAX, |(n, _)| *n));
                                }
                            }
                            state = (b.number, b.hash);
                            followed.insert(b.number, b.hash);
                            node_head = node_head.max(b.number);
                            while followed.len() > 3000 {
                                let first = *followed.keys().next().unwrap();
                                followed.remove(&first);
                            }
                        }
                        _ => {}
                    }
                    if t0.elapsed() >= limit {
                        break;
                    }
                }
                // what was run over is not known: every value from here on is asked of the door again
                Poll::Lost(n) => {
                    println!("-- the node's ring ran over {n} records before they were read: what it holds is asked of the door again");
                    restart = true;
                    break;
                }
                Poll::Empty => {
                    if looked.elapsed() >= Duration::from_secs(5) {
                        looked = Instant::now();
                        if crate::history::inode(ring_path) != ring_ino {
                            println!("-- the node's ring was set aside (another is at its path): what it holds is asked of the door again");
                            restart = true;
                        }
                    }
                    break;
                }
            }
        }
        // cochain's receipts: the watched pools' swaps and liquidity changes, block by block
        loop {
            match receipts.poll() {
                Poll::Rec(r) => {
                    busy = true;
                    if r.kind != rec::EVENT_LINE {
                        continue;
                    }
                    let Ok(line) = std::str::from_utf8(r.data) else { continue };
                    let (Some(kind), Some(block)) = (member(line, "kind"), member(line, "block").and_then(|b| b.parse::<u64>().ok())) else { continue };
                    receipts_seen = receipts_seen.max(block);
                    match kind.trim_matches('"') {
                        "receipt" => {
                            let (i, Some(logs)) = (member(line, "i").and_then(|x| x.parse::<u64>().ok()).unwrap_or(0), member(line, "logs")) else { continue };
                            let block_hash = member(line, "block_hash").and_then(|h| unhex::<32>(h.trim_matches('"'))).unwrap_or([0; 32]);
                            for (j, log) in elements(logs).into_iter().enumerate() {
                                let (Some(addr), Some(topics), Some(data)) = (member(log, "address").and_then(|x| unhex::<20>(x.trim_matches('"'))), member(log, "topics"), member(log, "data").and_then(bytes_of)) else { continue };
                                let topics: Vec<[u8; 32]> = elements(topics).into_iter().filter_map(|t| unhex::<32>(t.trim_matches('"'))).collect();
                                let Some(t0_) = topics.first() else { continue };
                                // which watched pool, and what happened
                                let pool = if addr == manager { topics.get(1).and_then(|id| v4_index.get(id)).copied() } else { v3_index.get(&addr).copied() };
                                let Some(p) = pool else { continue };
                                let is_swap = (*t0_ == v3_swap && addr != manager) || (*t0_ == v4_swap && addr == manager);
                                let is_liquidity = (addr != manager && (*t0_ == v3_mint || *t0_ == v3_burn)) || (addr == manager && *t0_ == v4_modify);
                                let e = said.entry((block, block_hash)).or_default().entry(p).or_default();
                                if is_swap && data.len() >= 160 {
                                    c.swaps += 1;
                                    let price: [u8; 20] = data[64 + 12..96].try_into().unwrap();
                                    let liquidity = u128::from_be_bytes(data[96 + 16..128].try_into().unwrap());
                                    let tick = tick_of(&data[128..160]);
                                    if (i, j as u64) >= e.order {
                                        (e.swap, e.order, e.liquidity_after) = (Some((price, tick, liquidity)), (i, j as u64), false);
                                    }
                                } else if is_liquidity && e.swap.is_some() && (i, j as u64) > e.order {
                                    e.liquidity_after = true;
                                }
                            }
                        }
                        "receipts" => {
                            let hash = member(line, "hash").and_then(|h| unhex::<32>(h.trim_matches('"'))).unwrap_or([0; 32]);
                            if block > distrust_upto {
                                done.insert((block, hash), member(line, "verified") == Some("true"));
                            } else {
                                said.remove(&(block, hash));
                            }
                        }
                        "receipts_missing" => {
                            c.missing += 1;
                            let hash = member(line, "hash").and_then(|h| unhex::<32>(h.trim_matches('"'))).unwrap_or([0; 32]);
                            said.remove(&(block, hash));
                            done.remove(&(block, hash));
                        }
                        _ => {}
                    }
                    if t0.elapsed() >= limit {
                        break;
                    }
                    // kept small while the receipts come faster than they are compared
                    while said.len() > 4000 {
                        let first = *said.keys().next().unwrap();
                        said.remove(&first);
                    }
                    while done.len() > 4000 {
                        let first = *done.keys().next().unwrap();
                        done.remove(&first);
                    }
                }
                // a block whose receipts were half read is not compared: none up to the next after those seen
                Poll::Lost(n) => {
                    println!("-- the receipts ring ran over {n} records before they were read: the blocks under way are not compared");
                    said.clear();
                    done.clear();
                    distrust_upto = receipts_seen + 1;
                }
                Poll::Empty => break,
            }
        }
        if restart {
            break;
        }
        // every block whose receipts are whole and that the node has passed: compared
        let ready: Vec<(u64, [u8; 32])> = done.keys().copied().filter(|(b, _)| *b <= node_head).collect();
        for (b, hash) in ready {
            let verified = done.remove(&(b, hash)).unwrap();
            let logs = said.remove(&(b, hash)).unwrap_or_default();
            if b <= start_block {
                c.before_start += 1;
                continue;
            }
            match followed.get(&b) {
                None => {
                    c.not_followed += 1;
                    continue;
                }
                Some(h) if *h != hash || !verified => {
                    // (another block at this height: the node followed the one whose hash it gave)
                    c.other_block += 1;
                    continue;
                }
                _ => {}
            }
            c.blocks += 1;
            for (p, s) in logs {
                let Some((price, tick, liquidity)) = s.swap else { continue };
                let pool = &pools[p];
                let key0 = (pool.holder, keccak256(&pool.slot0));
                let key1 = (pool.holder, keccak256(&pool.liquidity));
                if known_from.get(&key0).is_some_and(|n| b < *n) || known_from.get(&key1).is_some_and(|n| b < *n) {
                    c.too_old += 1;
                    continue;
                }
                let empty = VecDeque::new();
                let s0 = value_at(history.get(&key0).unwrap_or(&empty), &start[&key0], b);
                let held_liquidity = u128::from_be_bytes(value_at(history.get(&key1).unwrap_or(&empty), &start[&key1], b)[16..].try_into().unwrap());
                let (held_price, held_tick): ([u8; 20], i32) = (s0[12..].try_into().unwrap(), tick_of(&s0[..12]));
                c.pools += 1;
                let mut same = true;
                if held_price == price {
                    c.price_equal += 1;
                } else {
                    same = false;
                }
                if held_tick == tick {
                    c.tick_equal += 1;
                } else {
                    same = false;
                }
                if !s.liquidity_after {
                    c.liquidity_compared += 1;
                    if held_liquidity == liquidity {
                        c.liquidity_equal += 1;
                    } else {
                        same = false;
                    }
                }
                if !same {
                    c.differ += 1;
                    println!(
                        "DIFFERS block {b} {}: the swap says price 0x{} tick {tick} liquidity {liquidity}{}; held: price 0x{} tick {held_tick} liquidity {held_liquidity}",
                        pool.name,
                        hex(&price),
                        if s.liquidity_after { " (liquidity changed after it)" } else { "" },
                        hex(&held_price)
                    );
                }
            }
        }
        // what is no longer needed is forgotten, whichever side stopped
        while followed.len() > 2000 {
            let first = *followed.keys().next().unwrap();
            followed.remove(&first);
        }
        while done.len() > 2000 {
            let first = *done.keys().next().unwrap();
            done.remove(&first);
        }
        while said.len() > 2000 {
            let first = *said.keys().next().unwrap();
            said.remove(&first);
        }
        if spoke.elapsed() >= say_every {
            spoke = Instant::now();
            say(c, t0.elapsed());
        }
        if !busy {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let _ = short(&[0u8; 4]);
    restart
}

fn say(c: &Counts, took: Duration) {
    println!(
        "{} min: {} blocks compared; {} swaps of watched pools, the last of each pool in its block compared ({}): price equal {}, tick equal {}, liquidity equal {} of {} compared (the rest changed after the swap); DIFFER {}; not compared: {} blocks not followed by the node, {} another block at that height or unverified, {} receipts missing, {} before the start, {} pools whose slots' history was forgotten",
        took.as_secs() / 60,
        c.blocks,
        c.swaps,
        c.pools,
        c.price_equal,
        c.tick_equal,
        c.liquidity_equal,
        c.liquidity_compared,
        c.differ,
        c.not_followed,
        c.other_block,
        c.missing,
        c.before_start,
        c.too_old
    );
}
