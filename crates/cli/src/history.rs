//! A state brought forward by a ring's records: what `replay` checks, and what the node does at a start so that it
//! goes on from exactly the state it last told.
//!
//! A block's SLOT, ACCOUNT, CODE and HELD records come before its BLOCK record, which names the state they start from
//! (`base`). Records are taken a block at a time: a block whose base is the state held is applied, and each contract
//! it changed must then have the storage root (and code) its ACCOUNT record names, each contract HELD the root its
//! HELD record names. A block whose base is another is not ours: before the first applied, passed over; after, the
//! history breaks there. A START record (a writer began) drops what came after the last BLOCK and before it: a block
//! never finished. So does a record of another block's number. A block is taken only if the record before its first
//! was read (a BLOCK or START): the ring's oldest records may begin inside a block. The first block that does not hold
//! ends the reading: what follows would be applied to a state that is not the chain's. A ring set aside (another is
//! at its path) ends a reading that follows.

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
    /// The last block brought onto the state.
    pub last: Option<shard::Block>,
}

impl Brought {
    /// Whether everything read held.
    pub fn whole(&self) -> bool {
        self.broke.is_none() && !self.lost && self.forgotten == 0
    }

    /// Whether the state brought is a block's (contracts forgotten aside: not held).
    pub fn held(&self) -> bool {
        self.broke.is_none() && !self.lost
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
pub const MAX_RECORDS: usize = 4_000_000;

/// Brings `held` (the state of block `number`, `hash`, of `chain`) forward by the ring at `path`, from its oldest
/// record to its last whole block. `follow`: then on, as blocks come (until `until` says stop). `say`: each block.
#[allow(clippy::too_many_arguments)]
pub fn bring(held: &mut HashMap<[u8; 20], Contract>, chain: u64, number: u64, hash: [u8; 32], path: &str, follow: bool, until: &dyn Fn() -> bool, say: &mut dyn FnMut(&Brought)) -> std::io::Result<Brought> {
    let ino = inode(path);
    let mut ring = Reader::open(Path::new(path))?;
    ring.seek_oldest();
    let mut out = Brought { number, hash, ..Default::default() };
    let (mut p, mut started, mut bounded, mut looked) = (Pending::default(), false, false, std::time::Instant::now());
    // the contracts the last writer to begin holds (its START says), to be held to at the next block applied
    let (mut writer, mut check_writer): (Option<HashSet<[u8; 20]>>, bool) = (None, false);
    loop {
        match ring.poll() {
            Poll::Lost(_) => {
                out.lost = true;
                return Ok(out);
            }
            Poll::Empty if follow && !until() => {
                if looked.elapsed().as_secs() >= 5 {
                    looked = std::time::Instant::now();
                    if inode(path) != ino {
                        out.broke = Some("the ring was set aside: another is at its path".to_string());
                        return Ok(out);
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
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
                        bounded = true;
                        // (a START that names no contracts -- an older writer's -- leaves what it held unknown: the
                        // history after it is not taken)
                        writer = shard::Start::read(r.data).and_then(|s| s.held).map(|h| h.into_iter().collect());
                        check_writer = true;
                    }
                    shard::BLOCK => {
                        let whole_block = std::mem::replace(&mut bounded, true);
                        let Some(b) = shard::Block::read(r.data) else {
                            // a block of another format: what came before it is its, not the next block's
                            out.dropped += p.len() as u64;
                            p = Pending::default();
                            continue;
                        };
                        let block = std::mem::take(&mut p);
                        if !whole_block {
                            // read from inside it: its first records may be gone
                            out.dropped += block.len() as u64;
                            if (b.base_number, b.base_hash) == (out.number, out.hash) {
                                out.broke = Some(format!("block {}: the ring's oldest records begin inside it: not all its records are there", b.number));
                                return Ok(out);
                            }
                            continue;
                        }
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
                        if !started && (b.number, b.hash) == (out.number, out.hash) {
                            out.last = Some(b.clone()); // the state's own block, as the ring told it
                        }
                        if (b.base_number, b.base_hash) != (out.number, out.hash) {
                            if started {
                                out.broke = Some(format!("block {} starts from block {} ({}), not from {} ({}) where the state is", b.number, b.base_number, short(&b.base_hash), out.number, short(&out.hash)));
                                return Ok(out);
                            }
                            continue; // a block of a state before ours
                        }
                        started = true;
                        // a writer that does not hold a contract does not carry it: from its first block on, forgotten
                        if std::mem::take(&mut check_writer) {
                            let Some(w) = &writer else {
                                out.broke = Some(format!("block {}: the writer before it did not say which contracts it held", b.number));
                                return Ok(out);
                            };
                            let gone: Vec<[u8; 20]> = held.keys().filter(|a| !w.contains(*a)).copied().collect();
                            for a in gone {
                                held.remove(&a);
                                out.forgotten += 1;
                            }
                        }
                        if let Err(why) = apply(held, &block, &b, &mut out) {
                            out.broke = Some(why);
                            return Ok(out);
                        }
                        (out.number, out.hash, out.blocks) = (b.number, b.hash, out.blocks + 1);
                        out.last = Some(b);
                        say(&out);
                        if follow && (out.forgotten > 0 || out.unknown > 0) {
                            return Ok(out); // what is followed is no longer all of it
                        }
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
    // a contract HELD: the ring does not carry it at this block (taken fresh, or its changes too many records): no
    // longer held -- a reader asks the door for it
    for x in &p.held {
        if held.remove(&x.address).is_some() {
            out.forgotten += 1;
        } else {
            out.unknown += 1;
        }
    }
    Ok(())
}

/// The file at `path` (its inode: 0, none): a ring set aside leaves another at the path.
pub fn inode(path: &str) -> u64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).map_or(0, |m| m.ino())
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
            Poll::Rec(_) => {}
            Poll::Lost(_) | Poll::Empty => return last,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shard_base::rec::shard as rec;
    use shard_base::ring::Writer;
    use shard_state::account::NO_CODE;

    fn path(name: &str) -> String {
        let p = std::env::temp_dir().join(format!("evm-shard-history-{}-{name}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p.to_string_lossy().into_owned()
    }

    fn put(w: &mut Writer, kind: u16, data: Vec<u8>) {
        w.publish(kind, 0, 1, &[&data]).unwrap();
    }

    /// Block `number` from `base`: slot `key` of `c` set to `v`, its ACCOUNT (unless `no_account`) and SLOT records,
    /// then (unless `unfinished`) its BLOCK. The block's hash.
    fn block(w: &mut Writer, c: &mut Contract, number: u64, base: (u64, [u8; 32]), key: u8, v: u8, no_account: bool, unfinished: bool) -> [u8; 32] {
        let mut value = [0u8; 32];
        value[31] = v;
        c.storage.insert(&[key; 32], &slot_rlp(&value[31..]));
        let hash = [number as u8; 32];
        if !no_account {
            put(w, rec::ACCOUNT, rec::Account { number, address: c.address, nonce: 1, balance: [0; 32], storage_root: c.storage.root(), code_hash: NO_CODE }.write());
        }
        put(w, rec::SLOT, rec::Slot { number, address: c.address, key: [key; 32], value }.write());
        if !unfinished {
            put(w, rec::BLOCK, rec::Block { chain: 1, number, time: 0, hash, parent: base.1, state_root: [0; 32], flags: 0, changed: !no_account as u32, base_number: base.0, base_hash: base.1, base_fee: 0 }.write());
        }
        hash
    }

    fn start(at: (u64, [u8; 32])) -> rec::Start {
        rec::Start { number: at.0, hash: at.1, chain: 1, held: None }
    }

    fn named(at: (u64, [u8; 32]), held: &[[u8; 20]]) -> rec::Start {
        rec::Start { number: at.0, hash: at.1, chain: 1, held: Some(held.to_vec()) }
    }

    #[test]
    fn a_block_a_writer_never_finished_is_dropped_and_the_history_goes_on_past_it() {
        let p = path("unfinished");
        let mut w = Writer::create(Path::new(&p), 1 << 20).unwrap();
        let (address, h100) = ([7u8; 20], [100u8; 32]);
        let mut node = Contract::new(address);
        node.storage.insert(&[1; 32], &slot_rlp(&[1]));
        let snapshot = node.storage.root();
        put(&mut w, rec::START, named((100, h100), &[address]).write());
        let h101 = block(&mut w, &mut node, 101, (100, h100), 2, 2, false, false);
        // the writer stops inside block 102 (its slot 3 never made a block); it begins again from block 101
        block(&mut w, &mut Contract::new(address), 102, (101, h101), 3, 3, false, true);
        put(&mut w, rec::START, named((101, h101), &[address]).write());
        let h102 = block(&mut w, &mut node, 102, (101, h101), 4, 4, false, false);

        let mut c = Contract::new(address);
        c.storage.insert(&[1; 32], &slot_rlp(&[1]));
        assert_eq!(c.storage.root(), snapshot);
        let mut held = HashMap::from([(address, c)]);
        let out = bring(&mut held, 1, 100, h100, &p, false, &|| true, &mut |_| {}).unwrap();
        assert!(out.whole(), "{:?}", out.broke);
        assert_eq!((out.number, out.hash, out.blocks, out.dropped), (102, h102, 2, 2));
        let c = held.get_mut(&address).unwrap();
        assert_eq!(c.storage.root(), node.storage.root());
        assert!(c.storage.get(&[3; 32]).is_none(), "the unfinished block's slot is not applied");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn a_contract_the_writer_did_not_hold_is_forgotten() {
        // the snapshot holds a and b; a writer that holds only a went on from it: b's changes are not on the ring
        let p = path("writer");
        let mut w = Writer::create(Path::new(&p), 1 << 20).unwrap();
        let (a, b, h100) = ([7u8; 20], [8u8; 20], [100u8; 32]);
        put(&mut w, rec::START, rec::Start { number: 100, hash: h100, chain: 1, held: Some(vec![a]) }.write());
        let mut node = Contract::new(a);
        block(&mut w, &mut node, 101, (100, h100), 2, 2, false, false);
        let mut held = HashMap::from([(a, Contract::new(a)), (b, Contract::new(b))]);
        let out = bring(&mut held, 1, 100, h100, &p, false, &|| true, &mut |_| {}).unwrap();
        assert!(out.held(), "{:?}", out.broke);
        assert_eq!((out.number, out.forgotten, held.contains_key(&b), held.contains_key(&a)), (101, 1, false, true));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn a_writer_that_did_not_say_what_it_held_is_not_followed() {
        let p = path("unsaid");
        let mut w = Writer::create(Path::new(&p), 1 << 20).unwrap();
        let (a, h100) = ([7u8; 20], [100u8; 32]);
        put(&mut w, rec::START, start((100, h100)).write());
        block(&mut w, &mut Contract::new(a), 101, (100, h100), 2, 2, false, false);
        let mut held = HashMap::from([(a, Contract::new(a))]);
        let out = bring(&mut held, 1, 100, h100, &p, false, &|| true, &mut |_| {}).unwrap();
        assert!(out.broke.as_deref().is_some_and(|w| w.contains("did not say")), "{:?}", out.broke);
        assert_eq!(out.blocks, 0);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn a_contract_said_held_is_forgotten_and_the_others_go_on() {
        let p = path("held");
        let mut w = Writer::create(Path::new(&p), 1 << 20).unwrap();
        let (a, b, h100) = ([7u8; 20], [8u8; 20], [100u8; 32]);
        put(&mut w, rec::START, named((100, h100), &[a, b]).write());
        let mut node = Contract::new(a);
        // block 101 changes a; b is said HELD (the ring does not carry it there)
        put(&mut w, rec::HELD, rec::Held { number: 101, address: b, slots: 9, storage_root: [9; 32] }.write());
        let h101 = block(&mut w, &mut node, 101, (100, h100), 2, 2, false, false);
        let mut held = HashMap::from([(a, Contract::new(a)), (b, Contract::new(b))]);
        let out = bring(&mut held, 1, 100, h100, &p, false, &|| true, &mut |_| {}).unwrap();
        assert!(out.held() && !out.whole(), "{:?}", out.broke);
        assert_eq!((out.number, out.hash, out.forgotten, held.contains_key(&b)), (101, h101, 1, false));
        assert_eq!(held.get_mut(&a).unwrap().storage.root(), node.storage.root());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn a_block_whose_first_records_may_be_gone_or_whose_slots_have_no_account_breaks_the_history() {
        let (address, h100) = ([7u8; 20], [100u8; 32]);
        // no START or BLOCK before it: the reader may have begun inside it
        let p = path("inside");
        let mut w = Writer::create(Path::new(&p), 1 << 20).unwrap();
        block(&mut w, &mut Contract::new(address), 101, (100, h100), 2, 2, false, false);
        let mut held = HashMap::from([(address, Contract::new(address))]);
        let out = bring(&mut held, 1, 100, h100, &p, false, &|| true, &mut |_| {}).unwrap();
        assert!(out.broke.as_deref().is_some_and(|w| w.contains("inside")), "{:?}", out.broke);
        let _ = std::fs::remove_file(&p);

        let p = path("no-account");
        let mut w = Writer::create(Path::new(&p), 1 << 20).unwrap();
        put(&mut w, rec::START, named((100, h100), &[address]).write());
        block(&mut w, &mut Contract::new(address), 101, (100, h100), 2, 2, true, false);
        let mut held = HashMap::from([(address, Contract::new(address))]);
        let out = bring(&mut held, 1, 100, h100, &p, false, &|| true, &mut |_| {}).unwrap();
        assert!(out.broke.as_deref().is_some_and(|w| w.contains("no account")), "{:?}", out.broke);
        assert_eq!(out.blocks, 0);
        let _ = std::fs::remove_file(&p);

        // a block that starts from another state than the one held, after one was applied
        let p = path("another-base");
        let mut w = Writer::create(Path::new(&p), 1 << 20).unwrap();
        put(&mut w, rec::START, named((100, h100), &[address]).write());
        let mut node = Contract::new(address);
        block(&mut w, &mut node, 101, (100, h100), 2, 2, false, false);
        block(&mut w, &mut node, 103, (102, [102; 32]), 3, 3, false, false);
        let mut held = HashMap::from([(address, Contract::new(address))]);
        let out = bring(&mut held, 1, 100, h100, &p, false, &|| true, &mut |_| {}).unwrap();
        assert_eq!(out.blocks, 1);
        assert!(out.broke.as_deref().is_some_and(|w| w.contains("starts from block 102")), "{:?}", out.broke);
        let _ = std::fs::remove_file(&p);
    }
}
