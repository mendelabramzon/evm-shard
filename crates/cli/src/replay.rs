//! `evm-shard replay --snapshot FILE --ring PATH`: a snapshot brought forward by nothing but the ring's records must
//! come out at the chain's roots -- block after block, every contract the ring says changed must have the storage
//! root (and code) the node proved for it. Where it does, the ring is the whole history of what is held: a reader
//! that took the snapshot (or the door's answers) once needs nothing else.
//!
//! The ring is read from its oldest record; the first block taken is the one that starts from the snapshot's block.
//! It is read to its end (`--follow`: and then on).

use crate::args::Args;
use crate::history;
use crate::hex::{ms, short};
use crate::store;
use std::collections::HashMap;
use std::time::Instant;

pub fn run(a: &Args) {
    let (snapshot, ring_path) = (a.get("--snapshot").unwrap_or_else(|| crate::die("--snapshot FILE")), a.get("--ring").unwrap_or_else(|| crate::die("--ring PATH")));
    let (t0, chain) = (Instant::now(), a.num("--network", 1));
    let l = store::load(snapshot, chain).unwrap_or_else(|e| crate::die(&format!("{snapshot}: {e}")));
    if l.broken > 0 {
        println!("{snapshot}: {} contracts whose slots or code are not their account's: left out (their records are not checked)", l.broken);
    }
    let broken = l.broken;
    if broken > 0 && a.has("--follow") {
        crate::die("a snapshot with contracts left out cannot be vouched for");
    }
    let (from, from_hash) = (l.number, l.hash);
    let mut held: HashMap<[u8; 20], shard_state::Contract> = l.contracts.into_iter().map(|c| (c.address, c)).collect();
    println!("{snapshot}: block {from} ({}), {} contracts [{}]", short(&from_hash), held.len(), ms(t0.elapsed()));
    let stop = || crate::run::STOP.load(std::sync::atomic::Ordering::Relaxed);
    let out = history::bring(&mut held, chain, from, from_hash, ring_path, a.has("--follow"), &stop, &mut |b| {
        if b.blocks % 100 == 0 {
            println!("  block {}: {} blocks, {} slots applied, {} roots equal", b.number, b.blocks, b.slots, b.equal);
        }
    })
    .unwrap_or_else(|e| crate::die(&format!("{ring_path}: {e}")));
    if out.blocks == 0 {
        println!("no block on the ring starts from the snapshot's block {from} ({}): nothing to replay", short(&from_hash));
    }
    println!(
        "from block {from}: {} blocks replayed (to block {}), {} slots applied; {} storage roots equal to the node's proved ones{}{}{}{}{} [{}]",
        out.blocks,
        out.number,
        out.slots,
        out.equal,
        if out.unknown > 0 { format!("; {} records of contracts the snapshot does not hold", out.unknown) } else { String::new() },
        if out.dropped > 0 { format!("; {} records of blocks never finished, dropped", out.dropped) } else { String::new() },
        if out.forgotten > 0 { format!("; {} contracts HELD where the records do not bring them: no longer checked", out.forgotten) } else { String::new() },
        out.broke.as_ref().map_or(String::new(), |w| format!("; the history BROKE: {w}")),
        if out.lost { "; the ring was run over while read" } else { "" },
        ms(t0.elapsed())
    );
    // a replay vouches only for what it checked: every record of a contract it held, every contract still held
    if !out.whole() || out.blocks == 0 || out.unknown > 0 || broken > 0 {
        std::process::exit(1);
    }
}
