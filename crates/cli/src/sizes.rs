//! `evm-shard size`: how large a contract's storage is -- every slot asked for and proved, counted, and not kept.
//!
//! A large contract (a token with millions of holders, a singleton that holds every pool of an exchange) may take
//! longer to hand over than a node keeps one state; the count then goes on from where it stood at a newer state, each
//! run still proved against the storage root of the state it was asked at.

use crate::args::Args;
use crate::hex::{ms, short, size, unhex};
use crate::peers::head_of;
use crate::pool::Pool;
use crate::sync::{self, after, Miss, WAIT};
use cochain_core::keccak::keccak256;
use shard_net::Peer;
use shard_trie::{range, Leaf};
use std::time::Instant;

pub fn run(a: &Args) {
    let (mut pool, chunk) = (Pool::new(a), a.num("--chunk", 2 << 20));
    let good = |p: &Peer| p.snap >= 1;
    let next = |pool: &mut Pool| pool.session(&good).unwrap_or_else(|| crate::die(&format!("no node left ({})", pool.said())));
    let mut peer = next(&mut pool);
    for spec in a.all("--contract") {
        let (addr, name) = spec.split_once('=').unwrap_or((spec, spec));
        let address: [u8; 20] = unhex(addr).unwrap_or_else(|| crate::die(&format!("--contract {addr}: an address")));
        let (key, t0, mut cursor) = (keccak256(&address), Instant::now(), [0u8; 32]);
        let (mut slots, mut data, mut wire, mut requests, mut states, mut said) = (0u64, 0u64, 0u64, 0u32, 0u32, Instant::now());
        'state: loop {
            // a state the node holds, and the account in it
            let at = head_of(&mut peer).and_then(|head| sync::account(&mut peer, &head.state_root, &key).map(|(acct, _)| (head, acct)));
            let (head, acct) = match at {
                Ok((head, Some(acct))) => (head, acct),
                Ok((_, None)) => {
                    println!("{name}: the state has no such account");
                    break;
                }
                Err(m) => {
                    eprintln!("size: {} ({}): {m}", peer.addr, peer.client.chars().take(32).collect::<String>());
                    peer = next(&mut pool);
                    continue;
                }
            };
            states += 1;
            loop {
                let before = peer.received;
                let run = match peer.storage_range(&head.state_root, &key, &cursor, chunk, WAIT) {
                    Ok(run) if run.items.is_empty() && run.proof.is_empty() => continue 'state, // that state is out of the node's reach now
                    Ok(run) => run,
                    Err(f) => {
                        eprintln!("size: {} ({}): {}", peer.addr, peer.client.chars().take(32).collect::<String>(), Miss::Peer(f));
                        peer = next(&mut pool);
                        continue 'state;
                    }
                };
                let leaves: Vec<Leaf> = run.items.iter().map(|(k, v)| Leaf { key: k, value: v }).collect();
                let Ok(more) = range::verify(&acct.storage_root, &cursor, &leaves, &run.proof) else {
                    eprintln!("size: {}: a run of slots that does not hold", peer.addr);
                    peer = next(&mut pool);
                    continue 'state;
                };
                (slots, requests, wire) = (slots + run.items.len() as u64, requests + 1, wire + peer.received - before);
                data += run.items.iter().map(|(_, v)| 32 + v.len() as u64).sum::<u64>();
                if said.elapsed().as_secs() >= 20 {
                    eprintln!("  {name}: {slots} slots so far ({} of the key space), {}", short(&cursor), size(wire));
                    said = Instant::now();
                }
                match (more, run.items.last().and_then(|(k, _)| after(k))) {
                    (true, Some(n)) => cursor = n,
                    _ => break 'state,
                }
            }
        }
        if slots > 0 {
            println!(
                "{name}: {slots} slots, every run proved: {} of keys and values, {} over the wire in {requests} requests, {} (asked at {states} states)",
                size(data),
                size(wire),
                ms(t0.elapsed())
            );
        }
    }
    println!("{}", pool.said());
    peer.leave();
}
