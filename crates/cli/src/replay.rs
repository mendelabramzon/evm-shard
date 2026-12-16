//! `evm-shard replay --snapshot FILE --ring PATH`: a snapshot brought forward by nothing but the ring's records must
//! come out at the chain's roots -- block after block, every contract the ring says changed must have the storage
//! root the node proved for it. Where it does, the ring is the whole history of what is held: a reader that took the
//! snapshot (or the door's answers) once needs nothing else.
//!
//! The ring must reach back to the block after the snapshot's. It is read to its end (`--follow`: and then on).

use crate::args::Args;
use crate::hex::{hex, ms, short};
use crate::store;
use shard_base::rec::shard;
use shard_base::ring::{Poll, Reader};
use shard_state::contract::slot_rlp;
use shard_state::Contract;
use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

pub fn run(a: &Args) {
    let (snapshot, ring_path) = (a.get("--snapshot").unwrap_or_else(|| crate::die("--snapshot FILE")), a.get("--ring").unwrap_or_else(|| crate::die("--ring PATH")));
    let t0 = Instant::now();
    let l = store::load(snapshot, a.num("--network", 1)).unwrap_or_else(|e| crate::die(&format!("{snapshot}: {e}")));
    let from = l.number;
    let mut held: HashMap<[u8; 20], Contract> = l.contracts.into_iter().map(|c| (c.address, c)).collect();
    println!("{snapshot}: block {from} ({}), {} contracts [{}]", short(&l.hash), held.len(), ms(t0.elapsed()));
    let mut ring = Reader::open(Path::new(ring_path)).unwrap_or_else(|e| crate::die(&format!("{ring_path}: {e}")));
    ring.seek_oldest();
    let (mut first_block, mut blocks, mut equal, mut differ, mut slots, mut unknown) = (None::<u64>, 0u64, 0u64, 0u64, 0u64, 0u64);
    let mut pending: Vec<shard::Account> = Vec::new();
    loop {
        match ring.poll() {
            Poll::Lost(n) => crate::die(&format!("the ring ran over {n} records while it was read: run again on a larger ring, or sooner")),
            Poll::Empty if a.has("--follow") => std::thread::sleep(Duration::from_millis(50)),
            Poll::Empty => break,
            Poll::Rec(r) => match r.kind {
                shard::SLOT => {
                    let Some(s) = shard::Slot::read(r.data) else { continue };
                    if s.number <= from {
                        continue;
                    }
                    let Some(c) = held.get_mut(&s.address) else {
                        unknown += 1;
                        continue;
                    };
                    let skip = s.value.iter().take_while(|b| **b == 0).count();
                    if skip == 32 {
                        c.storage.remove(&s.key);
                    } else {
                        c.storage.insert(&s.key, &slot_rlp(&s.value[skip..]));
                    }
                    slots += 1;
                }
                shard::ACCOUNT => {
                    if let Some(x) = shard::Account::read(r.data) {
                        if x.number > from {
                            pending.push(x);
                        }
                    }
                }
                shard::BLOCK => {
                    let Some(b) = shard::Block::read(r.data) else { continue };
                    if b.number <= from {
                        continue;
                    }
                    if first_block.is_none() {
                        first_block = Some(b.number);
                        if b.number > from + 1 {
                            crate::die(&format!("the ring's first block after the snapshot is {}, not {}: what changed between is not on it", b.number, from + 1));
                        }
                    }
                    blocks += 1;
                    for x in pending.drain(..) {
                        let Some(c) = held.get_mut(&x.address) else { continue };
                        let root = c.storage.root();
                        if root == x.storage_root {
                            equal += 1;
                        } else {
                            differ += 1;
                            println!("DIFFERS block {}: 0x{}: the ring brings its storage to {}, the node proved {}", b.number, hex(&x.address), short(&root), short(&x.storage_root));
                        }
                    }
                    if blocks % 100 == 0 {
                        println!("  block {}: {blocks} blocks, {slots} slots applied, {equal} roots equal, {differ} differ", b.number);
                    }
                }
                _ => {}
            },
        }
    }
    println!(
        "from block {from}: {blocks} blocks replayed (the first {}), {slots} slots applied; {equal} storage roots equal to the node's proved ones, {differ} differ{} [{}]",
        first_block.map_or("none".to_string(), |b| b.to_string()),
        if unknown > 0 { format!("; {unknown} changes of contracts the snapshot does not hold") } else { String::new() },
        ms(t0.elapsed())
    );
}
