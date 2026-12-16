//! `evm-shard bals`: the access lists (EIP-7928) of a chain's last blocks -- each asked of a peer, its hash set
//! against its block's header -- how large they are, and which contracts they write most.

use crate::args::Args;
use crate::chain;
use crate::hex::{hex, size};
use crate::peers::head_of;
use crate::pool::Pool;
use crate::sync::WAIT;
use cochain_core::keccak::keccak256;
use shard_net::peer::Start;
use shard_net::Peer;
use shard_state::Bal;
use std::collections::HashMap;

pub fn run(a: &Args) {
    let (mut pool, n) = (Pool::new(a), a.num("--blocks", 32));
    let good = |p: &Peer| p.has_access_lists();
    let (mut peer, head) = loop {
        let Some(mut p) = pool.session(&good) else { crate::die(&format!("no node that gives access lists ({})", pool.said())) };
        match head_of(&mut p) {
            Ok(b) => break (p, b),
            Err(m) => eprintln!("bals: {}: {m}", p.addr),
        }
    };
    if head.bal_hash.is_none() {
        crate::die(&format!("this chain's headers commit to no access list (its head, {}, has {} fields)", head.number, head.fields));
    }
    println!("{} ({}) eth/{} snap/{}: head {}", peer.addr, peer.client, peer.eth, peer.snap, head.number);
    let raws = peer.headers(Start::Hash(head.hash), n, true, WAIT).unwrap_or_else(|f| crate::die(&format!("headers: {f}")));
    let blocks: Vec<chain::Block> = raws.iter().filter_map(|r| chain::read(r)).collect();
    let (mut total, mut packed_total, mut had, mut written_by): (u64, u64, u64, HashMap<[u8; 20], (u32, u64)>) = (0, 0, 0, HashMap::new());
    let (mut accounts_total, mut changed_total, mut writes_total, mut reads_total) = (0u64, 0u64, 0u64, 0u64);
    println!("{:>10} {:>11} {:>10} {:>10} {:>8} {:>8} {:>7} {:>7}", "block", "gas used", "list", "snappy", "accounts", "changed", "writes", "reads");
    for group in blocks.chunks(4) {
        let hashes: Vec<[u8; 32]> = group.iter().map(|b| b.hash).collect();
        let lists = match peer.access_lists(&hashes, WAIT) {
            Ok(l) => l,
            Err(f) => {
                eprintln!("bals: {f}");
                break;
            }
        };
        for (b, list) in group.iter().zip(lists) {
            let Some(raw) = list else {
                println!("{:>10} {:>11} the node has no list", b.number, b.gas_used);
                continue;
            };
            if Some(keccak256(&raw)) != b.bal_hash {
                println!("{:>10} {:>11} a list that does not hash to the header's field", b.number, b.gas_used);
                continue;
            }
            let Some(bal) = Bal::read(&raw) else {
                println!("{:>10} {:>11} {:>10} the header's list, and it DOES NOT READ here: {}", b.number, b.gas_used, size(raw.len() as u64), hex(&raw[..raw.len().min(64)]));
                continue;
            };
            let packed = snap::raw::Encoder::new().compress_vec(&raw).map(|v| v.len()).unwrap_or(0) as u64;
            let (mut accounts, mut changed, mut writes, mut reads) = (0u64, 0u64, 0u64, 0u64);
            for c in bal.accounts() {
                let w = c.written() as u64;
                accounts += 1;
                changed += c.changed() as u64;
                writes += w;
                reads += c.reads().count() as u64;
                if w > 0 {
                    let e = written_by.entry(c.address).or_default();
                    (e.0, e.1) = (e.0 + 1, e.1 + w);
                }
            }
            println!("{:>10} {:>11} {:>10} {:>10} {:>8} {:>8} {:>7} {:>7}", b.number, b.gas_used, size(raw.len() as u64), size(packed), accounts, changed, writes, reads);
            (total, packed_total, had) = (total + raw.len() as u64, packed_total + packed, had + 1);
            (accounts_total, changed_total, writes_total, reads_total) = (accounts_total + accounts, changed_total + changed, writes_total + writes, reads_total + reads);
        }
    }
    if had == 0 {
        crate::die("no list was had");
    }
    println!("\n{had} lists, each its header's: {} a block ({} snappy), {} accounts ({} changed), {} slots written, {} read",
        size(total / had), size(packed_total / had), accounts_total / had, changed_total / had, writes_total / had, reads_total / had);
    let mut top: Vec<([u8; 20], (u32, u64))> = written_by.into_iter().collect();
    top.sort_by(|x, y| y.1.cmp(&x.1));
    println!("\nthe contracts written in most of these blocks (blocks, slots written):");
    for (addr, (blocks, slots)) in top.iter().take(a.num("--top", 15) as usize) {
        println!("  0x{}  {blocks:>4}  {slots:>6}", hex(addr));
    }
}
