//! `evm-shard peers`: who lets a stranger in, what each speaks, and what each hands over.
//!
//! For every node that lets this side in: its client, the versions of `eth` and `snap` agreed, its head; then, if it
//! speaks `snap`, one account asked of it at its own head's state root and checked against that root; and, where the
//! head's header commits to an access list, the list asked for and its hash set against the header.

use crate::args::Args;
use crate::chain::{self, Block};
use crate::hex::{ms, short, size, unhex};
use crate::pool::Pool;
use crate::sync::{self, Miss};
use cochain_core::keccak::keccak256;
use shard_net::peer::Start;
use shard_net::Peer;
use shard_state::Bal;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// EIP-4788's contract (the beacon block roots): on every network of Ethereum, written by every block.
pub const BEACON_ROOTS: &str = "000f3df6d732807ef1319fb7b8bb8522d0beac02";

const WAIT: Duration = Duration::from_secs(8);

/// The header of the node's own head.
pub fn head_of(p: &mut Peer) -> Result<Block, Miss> {
    let (hash, _) = p.head().ok_or(Miss::Bad("a Status that names no head"))?;
    let raw = p.headers(Start::Hash(hash), 1, false, WAIT)?;
    let b = raw.first().and_then(|h| chain::read(h)).ok_or(Miss::NoState)?;
    if b.hash != hash {
        return Err(Miss::Bad("a header that is not the one asked for"));
    }
    Ok(b)
}

/// The newest block the node has, looked for from `from` on: a session's Status names the head of the session's
/// first moment only.
pub fn newest_of(p: &mut Peer, from: &Block) -> Result<Block, Miss> {
    let mut best = from.clone();
    for _ in 0..32 {
        let raws = p.headers(Start::Number(best.number.saturating_add(1)), 192, false, WAIT)?;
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

fn family(client: &str) -> String {
    client.split(['/', ' ']).next().unwrap_or("?").to_ascii_lowercase()
}

pub fn run(a: &Args) {
    let (mut pool, want) = (Pool::new(a), a.num("--want", 12));
    let probe: [u8; 20] = unhex(a.get("--probe").unwrap_or(BEACON_ROOTS)).unwrap_or_else(|| crate::die("--probe: an address"));
    let key = keccak256(&probe);
    let (mut clients, mut speaks, mut gives): (BTreeMap<String, u32>, BTreeMap<String, u32>, BTreeMap<&str, u32>) = Default::default();
    let mut sessions = 0;
    while sessions < want {
        let Some(mut p) = pool.session(&|_| true) else { break };
        sessions += 1;
        *clients.entry(family(&p.client)).or_default() += 1;
        *speaks.entry(format!("eth/{} snap/{}", p.eth, p.snap)).or_default() += 1;
        let mut line = format!("{:<21} eth/{} snap/{} {}", p.addr.to_string(), p.eth, p.snap, p.client.chars().take(48).collect::<String>());
        match head_of(&mut p) {
            Err(m) => line += &format!("\n    head: {m}"),
            Ok(b) => {
                let age = (cochain_core::now_ns() / 1_000_000_000) as i64 - b.time.min(i64::MAX as u64) as i64;
                line += &format!("\n    head {} ({}, {age} s old, {} header fields)", b.number, short(&b.hash), b.fields);
                if p.snap > 0 {
                    let t0 = Instant::now();
                    match sync::account(&mut p, &b.state_root, &key) {
                        Ok((Some(acct), bytes)) => {
                            *gives.entry("a proved account").or_default() += 1;
                            line += &format!("\n    account: proved in {} ({} of proof), storage root {}", ms(t0.elapsed()), size(bytes as u64), short(&acct.storage_root));
                        }
                        Ok((None, _)) => line += "\n    account: proved absent",
                        Err(m) => line += &format!("\n    account: {m}"),
                    }
                }
                if let (Some(want), true) = (b.bal_hash, p.has_access_lists()) {
                    let t0 = Instant::now();
                    match p.access_lists(&[b.hash], WAIT) {
                        Ok(l) => match l.first() {
                            Some(Some(raw)) if keccak256(raw) == want => {
                                *gives.entry("the head's access list").or_default() += 1;
                                let said = match Bal::read(raw) {
                                    Some(bal) => format!("{} accounts, {} slots written", bal.accounts().count(), bal.accounts().map(|c| c.written()).sum::<usize>()),
                                    None => format!("DOES NOT READ here: {}", crate::hex::hex(&raw[..raw.len().min(48)])),
                                };
                                line += &format!("\n    access list: {} in {}, its hash the header's; {said}", size(raw.len() as u64), ms(t0.elapsed()));
                            }
                            Some(Some(raw)) => line += &format!("\n    access list: {} that hash to something else than the header's field", size(raw.len() as u64)),
                            _ => line += "\n    access list: the node has none for its head",
                        },
                        Err(f) => line += &format!("\n    access list: {f}"),
                    }
                } else if b.bal_hash.is_some() {
                    line += "\n    access list: the header commits to one; this session cannot ask for it";
                }
            }
        }
        println!("{line}");
        p.leave();
    }
    let said = |m: &BTreeMap<String, u32>| m.iter().map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join(", ");
    println!("\n{}", pool.said());
    println!("sessions {sessions}: {}", said(&clients));
    println!("they speak: {}", said(&speaks));
    println!("they gave: {}", gives.iter().map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join(", "));
}
