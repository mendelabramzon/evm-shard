//! A state brought forward by a ring's records: what `replay` checks, and what the node does at a start so that it
//! goes on from exactly the state it last told.
//!
//! A block's SLOT, ACCOUNT, CODE and HELD records come before its BLOCK record, which names the state they start from
//! (`base`). Records are taken a block at a time: a block whose base is the state held is applied, and each contract
//! it changed must then have the storage root (and code) its ACCOUNT record names, each contract HELD the root its
//! HELD record names. A block whose base is another is not ours: before the first applied, passed over; after, the
//! history breaks there. A START record (a writer began) drops what came after the last BLOCK and before it: a block
//! never finished. So does a record of another block's number. The first block that does not hold ends the reading:
//! what follows would be applied to a state that is not the chain's.

use crate::hex::{hex, short};
use shard_base::keccak::keccak256;
use shard_base::rec::shard;
use shard_base::ring::{Poll, Reader};
use shard_state::contract::slot_rlp;
use shard_state::Contract;
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// What a ring did to a state.
#[derive(Debug, Default)]
pub struct Brought {
    /// The block the state is at now, and its hash.
    pub number: u64,
    pub hash: [u8; 32],
    pub blocks: u64,
    pub slots: u64,
    /// Contracts whose root after a block was the record's.
    pub equal: u64,
    /// Records of contracts the state does not hold.
    pub unknown: u64,
    /// Records of blocks never finished, dropped.
    pub dropped: u64,
    /// Contracts said HELD where the records do not bring them: no longer brought forward (a reader asks the door).
    pub forgotten: u64,
    /// Where the history broke (a block that does not hold, or starts from another state), if it did.
    pub broke: Option<String>,
    /// The ring was run over while read: what it said is not whole.
    pub lost: bool,
}

impl Brought {
    /// Whether everything read held.
    pub fn whole(&self) -> bool {
        self.broke.is_none() && !self.lost && self.forgotten == 0
    }
}

/// One block's records, as they came.
#[derive(Default)]
struct Pending {
    number: Option<u64>,
    slots: Vec<shard::Slot>,
    accounts: Vec<shard::Account>,
    codes: Vec<shard::Code>,
    held: Vec<shard::Held>,
}

impl Pending {
    fn len(&self) -> usize {
        self.slots.len() + self.accounts.len() + self.codes.len() + self.held.len()
    }
    /// A record of block `n`: one of another block before it means that block was never finished.
    fn of(&mut self, n: u64, out: &mut Brought) {
        if self.number.is_some_and(|m| m != n) {
            out.dropped += self.len() as u64;
            *self = Pending::default();
        }
        self.number = Some(n);
    }
}

/// Records a block may have before its BLOCK record: more is no block of a node's (which says such a block's
/// contracts as HELD instead).
const MAX_RECORDS: usize = 4_000_000;

/// Brings `held` (the state of block `number`, `hash`, of `chain`) forward by the ring at `path`, from its oldest
/// record to its last whole block. `follow`: then on, as blocks come (until `until` says stop). `say`: each block.
#[allow(clippy::too_many_arguments)]
pub fn bring(held: &mut HashMap<[u8; 20], Contract>, chain: u64, number: u64, hash: [u8; 32], path: &str, follow: bool, until: &dyn Fn() -> bool, say: &mut dyn FnMut(&Brought)) -> std::io::Result<Brought> {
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
                    shard::SLOT => {
                        if let Some(x) = shard::Slot::read(r.data) {
                            p.of(x.number, &mut out);
                            p.slots.push(x);
                        }
                    }
                    shard::ACCOUNT => {
                        if let Some(x) = shard::Account::read(r.data) {
                            p.of(x.number, &mut out);
                            p.accounts.push(x);
                        }
                    }
                    shard::CODE => {
                        if let Some(x) = shard::Code::read(r.data) {
                            p.of(x.number, &mut out);
                            p.codes.push(x);
                        }
                    }
                    shard::HELD => {
                        if let Some(x) = shard::Held::read(r.data) {
                            p.of(x.number, &mut out);
                            p.held.push(x);
                        }
                    }
                    shard::START => {
                        out.dropped += p.len() as u64;
                        p = Pending::default();
                    }
                    shard::BLOCK => {
                        let Some(b) = shard::Block::read(r.data) else {
                            // a block of another format: what came before it is its, not the next block's
                            out.dropped += p.len() as u64;
                            p = Pending::default();
                            continue;
                        };
                        let block = std::mem::take(&mut p);
                        if block.number.is_some_and(|n| n != b.number) {
                            out.dropped += block.len() as u64;
                            if (b.base_number, b.base_hash) == (out.number, out.hash) {
                                // its records were all dropped: it cannot be applied
                                out.broke = Some(format!("block {}: its records are not on the ring", b.number));
                                return Ok(out);
                            }
                            continue;
                        }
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
                        if let Err(why) = apply(held, &block, &b, &mut out) {
                            out.broke = Some(why);
                            return Ok(out);
                        }
                        (out.number, out.hash, out.blocks) = (b.number, b.hash, out.blocks + 1);
                        say(&out);
                    }
                    _ => {}
                }
                if p.len() > MAX_RECORDS {
                    out.broke = Some("a block's records do not end".to_string());
                    return Ok(out);
                }
            }
        }
    }
}

/// A block's records applied, and held to what the block says. Err: the block does not hold (the state is then not
/// any block's: the caller stops).
fn apply(held: &mut HashMap<[u8; 20], Contract>, p: &Pending, b: &shard::Block, out: &mut Brought) -> Result<(), String> {
    if p.accounts.len() as u64 != b.changed as u64 {
        return Err(format!("block {}: it says {} contracts changed, the ring holds {} of their accounts", b.number, b.changed, p.accounts.len()));
    }
    let accounted: HashSet<[u8; 20]> = p.accounts.iter().map(|x| x.address).collect();
    if let Some(x) = p.slots.iter().map(|s| s.address).chain(p.codes.iter().map(|c| c.address)).find(|a| !accounted.contains(a)) {
        return Err(format!("block {}: 0x{} has slots or code and no account", b.number, hex(&x)));
    }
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
        if root != x.storage_root || !code_ok {
            return Err(format!("block {}: 0x{}: the ring brings its storage to {}, the node proved {}{}", b.number, hex(&x.address), short(&root), short(&x.storage_root), if code_ok { "" } else { "; its code is not the code it names" }));
        }
        out.equal += 1;
    }
    // a contract HELD: as the record says, or -- the ring does not bring it there (its changes were too many records)
    // -- no longer held: a reader asks the door for it
    for x in &p.held {
        if let Some(c) = held.get_mut(&x.address) {
            if c.storage.root() != x.storage_root {
                println!("block {}: 0x{} is HELD at {}: the ring does not bring it there; it is left (a reader asks the door)", b.number, hex(&x.address), short(&x.storage_root));
                held.remove(&x.address);
                out.forgotten += 1;
            }
        }
    }
    Ok(())
}

/// The chain of the newest whole block a ring holds (None: no block, or no ring).
pub fn chain_of(path: &str) -> Option<u64> {
    let mut ring = Reader::open(Path::new(path)).ok()?;
    ring.seek_oldest();
    let mut last = None;
    loop {
        match ring.poll() {
            Poll::Rec(r) if r.kind == shard::BLOCK => last = shard::Block::read(r.data).map(|b| b.chain).or(last),
            Poll::Rec(r) if r.kind == shard::START => last = shard::Start::read(r.data).map(|s| s.chain).or(last),
            Poll::Rec(_) | Poll::Lost(_) => {}
            Poll::Empty => return last,
        }
    }
}
