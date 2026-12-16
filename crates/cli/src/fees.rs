//! `evm-shard check-fees`: the fees the node's fee counters say, set against the fees the pools' own Swap events
//! imply -- E2's test of what the LP board stands on.
//!
//! A pool's fee counter for a token grows, at each swap paying that token in, by the fee its liquidity is paid over
//! the liquidity in range. So across a block where the liquidity in range stood still -- no tick crossed with
//! liquidity on it, none added or taken (and no flash loan or donation, which pay the counters too) -- the counter's
//! growth times that liquidity is exactly the sum of the block's fees in that token, each the swap's amount in times
//! its fee, less the protocol's part. The node's side is its ring (POOL records: the counters after each block, read
//! from storage proved against the block's state root); the other side is cochain's receipts ring (every receipt of
//! a block, the block's receipts checked against its header). Two roads; the one number.
//!
//! Each such pool-block is compared exactly, up to the rounding a swap's steps leave (a few units of the token a
//! swap); a pool-block where the liquidity moved is counted, not compared. `--rpc` (the door: each pool and its words
//! at the start), `--ring` (the node's), `--receipts` (cochain's), `--minutes` (360), `--say-every` seconds (300).

use crate::args::Args;
use crate::check::bytes_of;
use crate::hex::{hex, unhex};
use crate::lp::{ask_pools, key_of, Info, Last};
use crate::pools::V4_POOL_MANAGER;
use crate::rpc::{elements, member};
use crate::uni::{small, sub, times};
use shard_base::keccak::keccak256;
use shard_base::rec;
use shard_base::rec::shard;
use shard_base::ring::{Poll, Reader};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::{Duration, Instant};

/// What a block's receipts say of a pool, in order.
#[derive(Clone, Debug)]
enum Ev {
    /// amount0, amount1 (v3: the pool's side, in > 0; v4: the swapper's, in < 0), liquidity and tick after, and
    /// v4's fee.
    Swap { a0: i128, a1: i128, liquidity: u128, tick: i32, fee: Option<u32> },
    /// Liquidity added or taken.
    Liquidity,
    /// A flash loan's fee (v3) or a donation (v4): the counters grow with no swap. Or the protocol's fee set anew
    /// (what a swap pays it may change within the block).
    Paid,
}

#[derive(Default)]
struct Counts {
    blocks: u64,
    swaps: u64,
    compared: u64,
    equal: u64,
    differ: u64,
    /// pool-blocks not compared: the liquidity moved (or a flash or a donation, or swaps whose amounts do not read).
    moved: u64,
    paid: u64,
    odd: u64,
    /// swaps of a pool whose words the node did not change that block (a change it did not say), and growth the
    /// node said with no swap to pay it.
    unsaid: u64,
    unpaid: u64,
    not_followed: u64,
    other_block: u64,
    fees_tokens: f64,
}

/// A word as a signed number, where it fits 128 bits (the high half all its low half's sign).
fn signed(w: &[u8]) -> Option<i128> {
    let sign = if w[16] & 0x80 != 0 { 0xff } else { 0 };
    w[..16].iter().all(|b| *b == sign).then(|| i128::from_be_bytes(w[16..32].try_into().unwrap()))
}

/// A tick's place among its pool's spacings (the ticks that may hold liquidity are the spacing's multiples).
fn compressed(tick: i32, spacing: i32) -> i32 {
    tick.div_euclid(spacing)
}

/// A swap's fee in its token in, and the part its liquidity is paid: `amount` in (with the fee), `fee` the swap's
/// fee and `protocol` the protocol's (v3: its `feeProtocol` nibble, a fraction 1/n of the fee; v4: hundredths of a
/// basis point of the amount).
fn lp_fee(amount: u128, fee: u32, protocol: u32, v4: bool) -> Option<u128> {
    let total = amount.checked_mul(fee as u128)?.div_ceil(1_000_000);
    let to_protocol = match (v4, protocol) {
        (_, 0) => 0,
        (false, n) => total / n as u128,
        (true, p) if p == fee => total,
        (true, p) => amount.checked_mul(p as u128)? / 1_000_000,
    };
    Some(total - to_protocol.min(total))
}

/// What one step of a pool's price on its Q64.96 grid costs in the token paid in (raw units, rounded up): a swap
/// paying in less than a step leaves the rest in its fee, so a fee read from the amount alone is off by up to it.
fn step(sqrt: &[u8; 20], liquidity: u128, zero_for_one: bool) -> u128 {
    let root = crate::uni::root_price(sqrt) * 2f64.powi(96);
    let l = liquidity as f64;
    // token1 in: L / 2^96 a step; token0 in: L * 2^96 / sqrtP^2
    let cost = if zero_for_one { if root > 0.0 { l * 2f64.powi(96) / (root * root) } else { f64::INFINITY } } else { l / 2f64.powi(96) };
    if cost.is_finite() && cost < 1e30 { cost.ceil() as u128 } else { u128::MAX / 4 }
}

/// The fees a block's swaps of one pool paid its liquidity, token0's and token1's, the swaps, and how far each sum may
/// lie from the counters for rounding alone (None: a swap that does not read).
fn expected(evs: &[Ev], info: &Info, before: &Last) -> Option<(u128, u128, u64, u128, u128)> {
    let (mut f0, mut f1, mut n, mut tol0, mut tol1) = (0u128, 0u128, 0u64, 0u128, 0u128);
    for e in evs {
        let Ev::Swap { a0, a1, fee, .. } = e else { continue };
        n += 1;
        // which token went in, and how much (v3 says the pool's side, v4 the swapper's)
        // (one side in, the other out or nothing: a swap whose input all went in fees gives nothing out)
        let (zero_for_one, amount) = if info.v4 {
            match (*a0, *a1) {
                (x, y) if x < 0 && y >= 0 => (true, x.unsigned_abs()),
                (x, y) if y < 0 && x >= 0 => (false, y.unsigned_abs()),
                _ => return None,
            }
        } else {
            match (*a0, *a1) {
                (x, y) if x > 0 && y <= 0 => (true, x.unsigned_abs()),
                (x, y) if y > 0 && x <= 0 => (false, y.unsigned_abs()),
                _ => return None,
            }
        };
        let (rate, protocol) = if info.v4 {
            let p = if zero_for_one { before.protocol_fee & 0xfff } else { before.protocol_fee >> 12 };
            ((*fee)?, p)
        } else {
            let p = if zero_for_one { before.protocol_fee % 16 } else { before.protocol_fee >> 4 };
            (info.fee, p)
        };
        let lp = lp_fee(amount, rate, protocol, info.v4)?;
        // a few units of rounding a swap (its fee rounded up, the protocol's part and the counter down), and the
        // price's last step on its grid
        let slack = 4u128.saturating_add(step(&before.sqrt, before.liquidity, zero_for_one));
        if zero_for_one {
            f0 = f0.checked_add(lp)?;
            tol0 = tol0.saturating_add(slack);
        } else {
            f1 = f1.checked_add(lp)?;
            tol1 = tol1.saturating_add(slack);
        }
    }
    Some((f0, f1, n, tol0, tol1))
}

pub fn run(a: &Args) {
    let door = a.get("--rpc").unwrap_or("127.0.0.1:8547").to_string();
    let ring_path = a.get("--ring").unwrap_or_else(|| crate::die("--ring PATH: the node's ring"));
    let receipts_path = a.get("--receipts").unwrap_or_else(|| crate::die("--receipts RING: cochain's receipts ring"));
    let (minutes, say_every) = (a.num("--minutes", 360), Duration::from_secs(a.num("--say-every", 300).clamp(1, 86_400)));
    let limit = Duration::from_secs(minutes.saturating_mul(60));
    let manager: [u8; 20] = unhex(V4_POOL_MANAGER).unwrap();
    let t0 = Instant::now();

    let mut ring = Reader::open(Path::new(ring_path)).unwrap_or_else(|e| crate::die(&format!("{ring_path}: {e}")));
    let mut receipts = Reader::open(Path::new(receipts_path)).unwrap_or_else(|e| crate::die(&format!("{receipts_path}: {e}")));
    // (the rings at their tails first: what is compared is what both say after the door's block)
    let (start_block, start_hash, _, pools) = loop {
        match ask_pools(&door) {
            Ok(x) if !x.3.is_empty() => break x,
            _ if t0.elapsed() > Duration::from_secs(180) => crate::die("the door did not say the pools for three minutes"),
            _ => std::thread::sleep(Duration::from_secs(3)),
        }
    };
    let (mut infos, mut state): (HashMap<String, Info>, HashMap<String, Last>) = (HashMap::new(), HashMap::new());
    let (mut v3, mut v4): (HashMap<[u8; 20], String>, HashMap<[u8; 32], String>) = (HashMap::new(), HashMap::new());
    for (i, l) in pools {
        if i.v4 {
            v4.insert(i.id, i.key.clone());
        } else {
            v3.insert(i.holder, i.key.clone());
        }
        state.insert(i.key.clone(), l);
        infos.insert(i.key.clone(), i);
    }
    println!("{} pools ({} v3, {} v4) at block {start_block}", infos.len(), v3.len(), v4.len());

    let sig = |s: &str| keccak256(s.as_bytes());
    let (v3_swap, v4_swap) = (sig("Swap(address,address,int256,int256,uint160,uint128,int24)"), sig("Swap(bytes32,address,int128,int128,uint160,uint128,int24,uint24)"));
    let (v3_mint, v3_burn, v4_modify) = (sig("Mint(address,address,int24,int24,uint128,uint256,uint256)"), sig("Burn(address,int24,int24,uint128,uint256,uint256)"), sig("ModifyLiquidity(bytes32,address,int24,int24,int256,bytes32)"));
    let (v3_flash, v4_donate) = (sig("Flash(address,address,uint256,uint256,uint256,uint256)"), sig("Donate(bytes32,address,uint256,uint256)"));
    let (v3_set_protocol, v4_set_protocol) = (sig("SetFeeProtocol(uint8,uint8,uint8,uint8)"), sig("ProtocolFeeUpdated(bytes32,uint24)"));

    // the node's blocks: by number and hash, each pool it changed with its words before and after
    let mut node: BTreeMap<(u64, [u8; 32]), HashMap<String, (Last, Last)>> = BTreeMap::new();
    // the block the words held here are at (its hash unknown when the door said them)
    // (the door's block and hash: the next block compared must start from exactly it)
    let (mut pending, mut node_head, mut start_block, mut last_block): (Vec<shard::Pool>, u64, u64, (u64, [u8; 32])) = (Vec::new(), start_block, start_block, (start_block, start_hash));
    // receipts read of each block (a block is whole when it has as many as its transactions)
    let mut receipts_of: BTreeMap<(u64, [u8; 32]), u64> = BTreeMap::new();
    let mut said: BTreeMap<(u64, [u8; 32]), HashMap<String, Vec<Ev>>> = BTreeMap::new();
    let mut done: BTreeMap<(u64, [u8; 32]), bool> = BTreeMap::new();
    // blocks whose receipts may not all have been read (the first the ring was entered in, those under way when it
    // ran over) are not compared: up to this one
    let (mut distrust_upto, mut receipts_seen): (Option<u64>, u64) = (None, 0);
    let mut c = Counts::default();
    // the words of every pool asked of the door again: after records were missed, or a block that does not follow
    let again = |state: &mut HashMap<String, Last>, why: &str| -> Option<(u64, [u8; 32])> {
        println!("-- {why}: the pools' words are asked of the door again");
        while t0.elapsed() < limit {
            if let Ok((block, hash, _, pools)) = ask_pools(&door) {
                for (i, l) in pools {
                    state.insert(i.key, l);
                }
                return Some((block, hash));
            }
            std::thread::sleep(Duration::from_secs(3));
        }
        None
    };
    let (mut spoke, mut told) = (Instant::now(), 0u32);
    while t0.elapsed() < limit {
        let mut busy = false;
        loop {
            match ring.poll() {
                Poll::Rec(r) => {
                    busy = true;
                    match r.kind {
                        shard::POOL => {
                            if let Some(p) = shard::Pool::read(r.data) {
                                if pending.first().is_some_and(|q| q.number != p.number) {
                                    pending.clear();
                                }
                                pending.push(p);
                            }
                        }
                        shard::START => pending.clear(),
                        shard::BLOCK => {
                            let Some(b) = shard::Block::read(r.data) else { continue };
                            let mine: Vec<shard::Pool> = std::mem::take(&mut pending).into_iter().filter(|p| p.number == b.number).collect();
                            if b.number <= start_block {
                                continue;
                            }
                            // a block that does not follow the one the words here are at (the chain turned, blocks
                            // passed): the door is asked again, and the blocks before its answer are not compared
                            if (b.base_number, b.base_hash) != last_block {
                                let Some(at) = again(&mut state, &format!("the node's block {} does not follow block {}", b.number, last_block.0)) else { break };
                                (start_block, last_block, node_head) = (at.0, at, node_head.max(at.0));
                                node.clear();
                                continue;
                            }
                            // a block whose base is the block before it, and its child: its records are that one block's
                            // (a block after blocks passed says them all at once: a new baseline, not compared)
                            let one = b.number == b.base_number + 1 && b.flags & shard::NOT_THE_CHILD == 0;
                            let mut changed = HashMap::new();
                            for p in mine {
                                let key = key_of(&p.holder, &p.id);
                                let after = Last { block: b.number, time: b.time, sqrt: p.sqrt_price, tick: p.tick, liquidity: p.liquidity, fg0: p.fee_growth0, fg1: p.fee_growth1, lp_fee: p.lp_fee, protocol_fee: p.protocol_fee };
                                if let Some(before) = state.insert(key.clone(), after.clone()) {
                                    changed.insert(key, (before, after));
                                }
                            }
                            if one {
                                node.insert((b.number, b.hash), changed);
                            }
                            last_block = (b.number, b.hash);
                            node_head = node_head.max(b.number);
                        }
                        _ => {}
                    }
                }
                Poll::Lost(n) => {
                    // the node's records of some blocks are gone: what the pools hold is asked again
                    pending.clear();
                    let Some(at) = again(&mut state, &format!("the node's ring ran over {n} records before they were read")) else { break };
                    (start_block, last_block, node_head) = (at.0, at, node_head.max(at.0));
                    node.clear();
                    break;
                }
                Poll::Empty => break,
            }
        }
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
                    if distrust_upto.is_none() {
                        distrust_upto = Some(block); // the block the ring was entered in: its first receipts may be gone
                    }
                    match kind.trim_matches('"') {
                        "receipt" => {
                            let Some(logs) = member(line, "logs") else { continue };
                            let block_hash = member(line, "block_hash").and_then(|h| unhex::<32>(h.trim_matches('"'))).unwrap_or([0; 32]);
                            *receipts_of.entry((block, block_hash)).or_default() += 1;
                            for log in elements(logs) {
                                let (Some(addr), Some(topics), Some(data)) = (member(log, "address").and_then(|x| unhex::<20>(x.trim_matches('"'))), member(log, "topics"), member(log, "data").and_then(bytes_of)) else { continue };
                                let topics: Vec<[u8; 32]> = elements(topics).into_iter().filter_map(|t| unhex::<32>(t.trim_matches('"'))).collect();
                                let Some(t) = topics.first() else { continue };
                                let key = if addr == manager { topics.get(1).and_then(|id| v4.get(id)) } else { v3.get(&addr) };
                                let Some(key) = key else { continue };
                                let ev = if (*t == v3_swap && addr != manager && data.len() >= 160) || (*t == v4_swap && addr == manager && data.len() >= 192) {
                                    let fee = (addr == manager).then(|| u32::from_be_bytes(data[160 + 28..192].try_into().unwrap()));
                                    let tick = (i32::from_be_bytes(data[128 + 28..160].try_into().unwrap()) << 8) >> 8;
                                    match (signed(&data[..32]), signed(&data[32..64])) {
                                        (Some(a0), Some(a1)) => Ev::Swap { a0, a1, liquidity: u128::from_be_bytes(data[96 + 16..128].try_into().unwrap()), tick, fee },
                                        _ => Ev::Paid,
                                    }
                                } else if (addr != manager && (*t == v3_mint || *t == v3_burn)) || (addr == manager && *t == v4_modify) {
                                    Ev::Liquidity
                                } else if (addr != manager && (*t == v3_flash || *t == v3_set_protocol)) || (addr == manager && (*t == v4_donate || *t == v4_set_protocol)) {
                                    Ev::Paid
                                } else {
                                    continue;
                                };
                                said.entry((block, block_hash)).or_default().entry(key.clone()).or_default().push(ev);
                            }
                        }
                        "receipts" => {
                            // verified against the header, and every transaction's receipt read here
                            let hash = member(line, "hash").and_then(|h| unhex::<32>(h.trim_matches('"'))).unwrap_or([0; 32]);
                            let txs = member(line, "txs").and_then(|x| x.parse::<u64>().ok());
                            let read = receipts_of.remove(&(block, hash)).unwrap_or(0);
                            done.insert((block, hash), member(line, "verified") == Some("true") && txs == Some(read));
                        }
                        "receipts_missing" => {
                            let hash = member(line, "hash").and_then(|h| unhex::<32>(h.trim_matches('"'))).unwrap_or([0; 32]);
                            said.remove(&(block, hash));
                            done.remove(&(block, hash));
                        }
                        _ => {}
                    }
                }
                Poll::Lost(n) => {
                    println!("-- the receipts ring ran over {n} records before they were read: the blocks under way are not compared");
                    said.clear();
                    done.clear();
                    distrust_upto = Some(receipts_seen + 1);
                    break;
                }
                Poll::Empty => break,
            }
        }

        // every block both rings have whole: compared
        let ready: Vec<(u64, [u8; 32])> = done.keys().copied().filter(|(b, _)| *b <= node_head).collect();
        for (b, hash) in ready {
            let verified = done.remove(&(b, hash)).unwrap_or(false);
            let logs = said.remove(&(b, hash)).unwrap_or_default();
            if b <= start_block || distrust_upto.is_none_or(|d| b <= d) {
                continue;
            }
            let Some(changed) = node.remove(&(b, hash)) else {
                if node.keys().any(|(n, _)| *n == b) {
                    c.other_block += 1;
                } else {
                    c.not_followed += 1;
                }
                continue;
            };
            if !verified {
                c.other_block += 1;
                continue;
            }
            c.blocks += 1;
            // growth the node said with nothing in the receipts to pay it
            for (key, (x, y)) in &changed {
                if (x.fg0 != y.fg0 || x.fg1 != y.fg1) && !logs.contains_key(key) {
                    c.unpaid += 1;
                    if told < 40 {
                        told += 1;
                        println!("UNPAID block {b} {}: its fee counters grew with no swap, flash or donation in the receipts", infos.get(key).map_or(key.as_str(), |i| i.name.as_str()));
                    }
                }
            }
            for (key, evs) in logs {
                let Some(info) = infos.get(&key) else { continue };
                let swaps = evs.iter().filter(|e| matches!(e, Ev::Swap { .. })).count() as u64;
                c.swaps += swaps;
                if swaps == 0 {
                    continue;
                }
                let Some((x, y)) = changed.get(&key).cloned() else {
                    // swaps that the node did not see change the pool: a swap that paid its liquidity a fee moves its
                    // counter (one of a pool whose fee is nothing need not)
                    let paid = state.get(&key).and_then(|x| expected(&evs, info, x)).is_some_and(|(e0, e1, ..)| e0 > 0 || e1 > 0);
                    if paid {
                        c.unsaid += 1;
                        if told < 40 {
                            told += 1;
                            println!("UNSAID block {b} {}: {swaps} swaps in the receipts, and the node said no change of the pool", info.name);
                        }
                    }
                    continue;
                };
                if evs.iter().any(|e| matches!(e, Ev::Paid)) {
                    c.paid += 1;
                    continue;
                }
                // the liquidity in range stood still: none added or taken, the same before, after and at every swap,
                // and no swap passed a multiple of the spacing (where a position may begin or end: one wholly inside
                // a swap's path would leave the liquidity the same at its ends and not in between)
                let mut at = x.tick;
                let crossed = evs.iter().any(|e| match (e, info.spacing) {
                    (Ev::Swap { tick, .. }, Some(sp)) if sp >= 1 => {
                        let moved = compressed(*tick, sp) != compressed(at, sp);
                        at = *tick;
                        moved
                    }
                    _ => true,
                });
                let still = !crossed && !evs.iter().any(|e| matches!(e, Ev::Liquidity)) && x.liquidity == y.liquidity && evs.iter().all(|e| !matches!(e, Ev::Swap { liquidity, .. } if *liquidity != x.liquidity));
                if !still {
                    c.moved += 1;
                    continue;
                }
                let Some((e0, e1, n, tol0, tol1)) = expected(&evs, info, &x) else {
                    c.odd += 1;
                    continue;
                };
                let (Some(g0), Some(g1)) = (small(&times(&sub(&y.fg0, &x.fg0), x.liquidity)), small(&times(&sub(&y.fg1, &x.fg1), x.liquidity))) else {
                    c.odd += 1;
                    continue;
                };
                c.compared += 1;
                // each swap's rounding (its fee up, the protocol's part and the counter down, the price's last step
                // on its grid), no more
                if g0.abs_diff(e0) <= tol0 + 2 && g1.abs_diff(e1) <= tol1 + 2 {
                    c.equal += 1;
                    // (in whole tokens where their decimals are known)
                    for (fee, t) in [(e0, &info.t0), (e1, &info.t1)] {
                        if let Some(t) = t {
                            c.fees_tokens += fee as f64 / 10f64.powi(t.decimals);
                        }
                    }
                } else {
                    c.differ += 1;
                    if told < 40 {
                        told += 1;
                        println!("DIFFERS block {b} {}: {n} swaps; the counters say fees {g0} (token0) {g1} (token1); the swaps say {e0} {e1}; liquidity {}, fee {} protocol {:#x}", info.name, x.liquidity, info.fee, x.protocol_fee);
                    }
                }
            }
        }
        // what will not be compared is let go
        while node.len() > 3000 {
            node.pop_first();
        }
        while said.len() > 4000 {
            said.pop_first();
        }
        while done.len() > 4000 {
            done.pop_first();
        }
        while receipts_of.len() > 4000 {
            receipts_of.pop_first();
        }
        if spoke.elapsed() >= say_every {
            spoke = Instant::now();
            say(&c, t0.elapsed());
        }
        if !busy {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    say(&c, t0.elapsed());
    let _ = hex(&[0u8; 1]);
}

fn say(c: &Counts, took: Duration) {
    println!(
        "{} min: {} blocks compared, {} swaps of watched pools; {} pool-blocks whose liquidity stood still compared: EQUAL {}, DIFFER {} ({:.2} tokens of fees agreed); not compared: {} the liquidity moved, {} a flash or a donation, {} amounts that do not read; swaps the node did not see change the pool {}, growth with no swap {}; blocks the node did not follow {}, another block at the height or unverified {}",
        took.as_secs() / 60,
        c.blocks,
        c.swaps,
        c.compared,
        c.equal,
        c.differ,
        c.fees_tokens,
        c.moved,
        c.paid,
        c.odd,
        c.unsaid,
        c.unpaid,
        c.not_followed,
        c.other_block
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(v4: bool, fee: u32) -> Info {
        Info { key: "k".into(), name: "p".into(), v4, holder: [1; 20], id: [0; 32], fee, spacing: Some(1), t0: None, t1: None, proved: true }
    }

    fn last(protocol_fee: u32) -> Last {
        Last { block: 1, time: 1, sqrt: [0; 20], tick: 0, liquidity: 1, fg0: [0; 32], fg1: [0; 32], lp_fee: 0, protocol_fee }
    }

    #[test]
    fn a_swaps_fee_is_its_amount_in_times_its_fee_less_the_protocols() {
        // 1,000,000 in at 0.05%: 500, rounded up
        assert_eq!(lp_fee(1_000_000, 500, 0, false), Some(500));
        assert_eq!(lp_fee(1_000_001, 500, 0, false), Some(501));
        // v3, the protocol a quarter (feeProtocol 4): 500 - 125
        assert_eq!(lp_fee(1_000_000, 500, 4, false), Some(375));
        // v4, the protocol 0.01% of the amount: 500 - 100
        assert_eq!(lp_fee(1_000_000, 500, 100, true), Some(400));
        assert_eq!(lp_fee(1_000_000, 100, 100, true), Some(0));
        // v3 says the pool's side (in > 0), v4 the swapper's (in < 0); token0 in grows counter 0
        let x = last(0x40); // v3's feeProtocol: token1's part a quarter (the high nibble), token0's none
        let ev = |a0: i128, a1: i128| Ev::Swap { a0, a1, liquidity: 1, tick: 0, fee: Some(500) };
        let fees = |evs: &[Ev], i: &Info, l: &Last| expected(evs, i, l).map(|(a, b, n, _, _)| (a, b, n));
        assert_eq!(fees(&[ev(1_000_000, -990_000)], &info(false, 500), &last(0)), Some((500, 0, 1)));
        assert_eq!(fees(&[ev(-990_000, 1_000_000)], &info(false, 500), &x), Some((0, 375, 1)));
        assert_eq!(fees(&[ev(-1_000_000, 990_000), ev(1_990_000, -2_000_000)], &info(true, 500), &last(0)), Some((500, 1000, 2)));
        // both sides in, or both out: not a swap that reads; an input all of which went in fees: one that does
        assert_eq!(fees(&[ev(5, 5)], &info(false, 500), &last(0)), None);
        assert_eq!(fees(&[ev(-1, 0)], &info(true, 500), &last(0)), Some((1, 0, 1)));
        // the price's last step: at root 1 and liquidity 2^100, a step of token1 costs 2^4 = 16 units
        let mut l = last(0);
        (l.sqrt, l.liquidity) = ({ let mut s = [0u8; 20]; s[7] = 1; s }, 1u128 << 100);
        assert_eq!(step(&l.sqrt, l.liquidity, false), 16);
        assert_eq!(expected(&[ev(0, 31)], &info(false, 500), &l).map(|(_, _, _, t0, t1)| (t0, t1)), Some((0, 20)));
        // signed words
        let mut w = [0xffu8; 32];
        w[31] = 0xfe;
        assert_eq!(signed(&w), Some(-2));
        let mut w = [0u8; 32];
        w[0] = 1;
        assert_eq!(signed(&w), None);
        // 2^127 is no i128
        let mut w = [0u8; 32];
        w[16] = 0x80;
        assert_eq!(signed(&w), None);
        assert_eq!((compressed(-1, 10), compressed(0, 10), compressed(9, 10), compressed(-10, 10), compressed(-11, 10)), (-1, 0, 0, -1, -2));
    }
}
