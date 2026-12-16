//! A state brought forward by a ring's records: what `replay` checks, and what the node does at a start so that it
//! goes on from exactly the state it last told.
//!
//! A block's SLOT, ACCOUNT and CODE records come before its BLOCK record, which names the state they start from
//! (`base`). Records are taken a block at a time: a block whose base is the state held is applied, and each contract
//! it changed must then have the storage root (and code) its ACCOUNT record names; a block whose base is another is
//! not ours to apply -- before the first applied, passed over; after, the history breaks there.

use crate::hex::{hex, short};
use shard_base::keccak::keccak256;
use shard_base::rec::shard;
use shard_base::ring::{Poll, Reader};
use shard_state::contract::slot_rlp;
use shard_state::Contract;
use std::collections::HashMap;
use std::path::Path;

/// What a ring did to a state.
#[derive(Debug, Default)]
pub struct Brought {
    /// The block the state is at now, and its hash.
    pub number: u64,
    pub hash: [u8; 32],
    pub blocks: u64,
    pub slots: u64,
    /// Contracts whose root after a block was the ACCOUNT record's, and those whose was not.
    pub equal: u64,
    pub differ: u64,
    /// Blocks whose ACCOUNT records were fewer than the contracts they said they changed.
    pub short: u64,
    /// Records of contracts the state does not hold.
    pub unknown: u64,
    /// Where the history broke (a block whose base is not the state held), if it did.
    pub broke: Option<String>,
    /// The ring was run over while read: what it said is not whole.
    pub lost: bool,
}

/// One block's records, as they came.
#[derive(Default)]
struct Pending {
    slots: Vec<shard::Slot>,
    accounts: Vec<shard::Account>,
    codes: Vec<shard::Code>,
}

/// Records a block may have before its BLOCK record: more is no block of a node's.
const MAX_RECORDS: usize = 4_000_000;

/// Brings `held` (the state of block `number`, `hash`, of `chain`) forward by the ring at `path`, from its oldest
/// record to its last whole block. `follow`: then on, as blocks come (until `until` says stop). `say`: each block.
pub fn bring(held: &mut HashMap<[u8; 20], Contract>, chain: u64, number: u64, hash: [u8; 32], path: &str, follow: bool, until: &dyn Fn() -> bool, say: &mut dyn FnMut(&Brought, bool)) -> std::io::Result<Brought> {
    let mut ring = Reader::open(Path::new(path))?;
    ring.seek_oldest();
    let mut out = Brought { number, hash, ..Default::default() };
    let (mut p, mut started) = (Pending::default(), false);
    loop {
        match ring.poll() {
            Poll::Lost(_) => {
                out.lost = true;
                return Ok(out);
            }
            Poll::Empty if follow && !until() => std::thread::sleep(std::time::Duration::from_millis(50)),
            Poll::Empty => return Ok(out),
            Poll::Rec(r) => {
                match r.kind {
                    shard::SLOT => p.slots.extend(shard::Slot::read(r.data)),
                    shard::ACCOUNT => p.accounts.extend(shard::Account::read(r.data)),
                    shard::CODE => p.codes.extend(shard::Code::read(r.data)),
                    shard::BLOCK => {
                        let Some(b) = shard::Block::read(r.data) else { continue };
                        let block = std::mem::take(&mut p);
                        if b.chain != chain {
                            out.broke = Some(format!("block {} is of chain {}, not {chain}", b.number, b.chain));
                            return Ok(out);
                        }
                        if (b.base_number, b.base_hash) != (out.number, out.hash) {
                            if started {
                                out.broke = Some(format!("block {} starts from block {} ({}), not from {} ({}) where the state is", b.number, b.base_number, short(&b.base_hash), out.number, short(&out.hash)));
                                return Ok(out);
                            }
                            continue; // a block of a state before ours
                        }
                        started = true;
                        apply(held, &block, &b, &mut out);
                        (out.number, out.hash, out.blocks) = (b.number, b.hash, out.blocks + 1);
                        say(&out, true);
                    }
                    _ => {}
                }
                if p.slots.len() + p.accounts.len() + p.codes.len() > MAX_RECORDS {
                    out.broke = Some("a block's records do not end".to_string());
                    return Ok(out);
                }
            }
        }
    }
}

fn apply(held: &mut HashMap<[u8; 20], Contract>, p: &Pending, b: &shard::Block, out: &mut Brought) {
    for s in &p.slots {
        let Some(c) = held.get_mut(&s.address) else {
            out.unknown += 1;
            continue;
        };
        let skip = s.value.iter().take_while(|x| **x == 0).count();
        if skip == 32 {
            c.storage.remove(&s.key);
        } else {
            c.storage.insert(&s.key, &slot_rlp(&s.value[skip..]));
        }
        out.slots += 1;
    }
    for x in &p.codes {
        match held.get_mut(&x.address) {
            Some(c) => c.code = x.code.clone(),
            None => out.unknown += 1,
        }
    }
    if p.accounts.len() as u64 != b.changed as u64 {
        out.short += 1;
        println!("SHORT block {}: it says {} contracts changed, the ring holds {} of their accounts", b.number, b.changed, p.accounts.len());
    }
    for x in &p.accounts {
        let Some(c) = held.get_mut(&x.address) else {
            out.unknown += 1;
            continue;
        };
        c.account.nonce = x.nonce;
        let skip = x.balance.iter().take_while(|v| **v == 0).count();
        c.account.balance = x.balance[skip..].to_vec();
        (c.account.storage_root, c.account.code_hash) = (x.storage_root, x.code_hash);
        let root = c.storage.root();
        let code_ok = if c.code.is_empty() { x.code_hash == shard_state::account::NO_CODE } else { keccak256(&c.code) == x.code_hash };
        if root == x.storage_root && code_ok {
            out.equal += 1;
        } else {
            out.differ += 1;
            println!("DIFFERS block {}: 0x{}: the ring brings its storage to {}, the node proved {}{}", b.number, hex(&x.address), short(&root), short(&x.storage_root), if code_ok { "" } else { "; its code is not the code it names" });
        }
    }
}
