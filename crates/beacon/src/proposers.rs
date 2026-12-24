//! Whose turn it is to make a block, and whether it made this one.
//!
//! A state names the proposers of its epoch and of the next (`proposer_lookahead`), and every validator's key. Both are
//! proved from the state of a block that two thirds of the committee signed, once an epoch; the block that arrives is
//! then checked against its proposer's key at once, with nothing asked of anybody.
//!
//! It says that the rightful proposer made this block and stakes on having made no other. Not that the block is a good
//! one, nor that it will stay: that is what the votes say.

use crate::block::Block;
use crate::proof::Plan;
use crate::ssz::{Kind, Root};
use crate::{key, signed, Net, BY_PROPOSER, EPOCH};
use blst::min_pk::PublicKey;
use std::collections::{BTreeMap, HashMap};

pub struct Proposers {
    net: &'static Net,
    /// Of each epoch the validators whose turns its slots are.
    turns: BTreeMap<u64, [u64; 32]>,
    keys: HashMap<u64, PublicKey>,
}

/// Where a state has the list of proposers (16 chunks of four numbers).
fn lookahead(gloas: bool) -> Vec<u64> {
    let of = if gloas { 2960 } else { 101 };
    (0..16).map(|i| of * 16 + i).collect()
}

/// Where a state has a validator's key (its hash).
fn key_of(gloas: bool, validator: u64) -> u64 {
    if !gloas {
        return ((150 << 40) + validator) * 8;
    }
    // a list that grows: trees four times as wide each, one beside the next
    let (mut at, mut width, mut before) = (716u64, 1, 0);
    while validator >= before + width {
        (at, before, width) = (2 * at + 1, before + width, width * 4);
    }
    (2 * at * width + validator - before) * 8
}

impl Proposers {
    pub fn new(net: &'static Net) -> Proposers {
        Proposers { net, turns: BTreeMap::new(), keys: HashMap::new() }
    }

    pub fn knows(&self, epoch: u64) -> bool {
        self.turns.contains_key(&epoch)
    }

    /// The proof to ask for whose turns the slots of `slot`'s epoch and of the next are.
    pub fn plan_turns(&self, slot: u64) -> Plan {
        Plan::of(&lookahead(self.net.gloas_at(slot)))
    }

    /// The proposers of `slot`'s epoch and the next, by the state after that slot's block.
    pub fn turns(&mut self, slot: u64, state_root: &Root, given: &[Root]) -> bool {
        let Some(got) = self.plan_turns(slot).check(given, state_root) else { return false };
        let all: Vec<u64> = lookahead(self.net.gloas_at(slot)).iter().flat_map(|g| got[g].chunks(8).map(crate::block::number).collect::<Vec<_>>()).collect();
        for (i, turns) in all.chunks(32).enumerate() {
            self.turns.insert(slot / EPOCH + i as u64, turns.try_into().unwrap());
        }
        while self.turns.len() > 4 {
            self.turns.pop_first();
        }
        true
    }

    /// The validators whose turns are known and whose keys are not.
    pub fn unknown(&self) -> Vec<u64> {
        let mut all: Vec<u64> = self.turns.values().flatten().filter(|v| !self.keys.contains_key(v)).copied().collect();
        all.sort();
        all.dedup();
        all
    }

    /// The proof to ask for these validators' keys at a state of `slot`.
    pub fn plan_keys(&self, slot: u64, validators: &[u64]) -> Plan {
        Plan::of(&validators.iter().map(|v| key_of(self.net.gloas_at(slot), *v)).collect::<Vec<_>>())
    }

    /// The keys of `validators`, as anybody says them, once the state of `slot` is proved to have their hashes.
    pub fn keys(&mut self, slot: u64, state_root: &Root, validators: &[u64], keys: &[[u8; 48]], given: &[Root]) -> bool {
        let gloas = self.net.gloas_at(slot);
        let Some(got) = self.plan_keys(slot, validators).check(given, state_root) else { return false };
        if keys.len() != validators.len() || validators.iter().zip(keys).any(|(v, k)| got.get(&key_of(gloas, *v)) != Kind::Bytes(48).root(k).as_ref()) {
            return false;
        }
        validators.iter().zip(keys).all(|(v, k)| key(k).map(|k| self.keys.insert(*v, k)).is_some())
    }

    /// Whether the block is signed by the one whose turn its slot was. `None`: that one, or its key, is not known here; or
    /// it `may` not be checked now (that is work, and anybody can ask for it).
    pub fn made(&self, b: &Block, may: impl FnOnce() -> bool) -> Option<bool> {
        let whose = self.turns.get(&(b.header.slot / EPOCH))?[(b.header.slot % EPOCH) as usize];
        if whose != b.header.proposer {
            return Some(false);
        }
        let k = self.keys.get(&whose).filter(|_| may())?;
        Some(signed(&[k], &self.net.message(BY_PROPOSER, b.header.slot, &b.root), &b.signature))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block;

    fn roots(b: &[u8]) -> Vec<Root> {
        b.chunks(32).map(|c| c.try_into().unwrap()).collect()
    }

    /// Where Gloas keeps a validator's key, by the report's own numbers (`docs/research/2026-12-22/heads.md`): the first
    /// is alone in the first tree, the next four share the second.
    #[test]
    fn keys_lie_where_the_states_layout_says() {
        assert_eq!(key_of(false, 3), ((150u64 << 40) + 3) * 8);
        assert_eq!((key_of(true, 0), key_of(true, 1), key_of(true, 4), key_of(true, 5)), (716 * 2 * 8, 1433 * 8 * 8, (1433 * 8 + 3) * 8, 2867 * 32 * 8));
    }

    /// The proposers of an epoch and one's key, cut from mainnet's state by a public node, and a block of that epoch.
    #[test]
    fn a_block_is_its_proposers_by_keys_proved_from_a_state() {
        let d = include_bytes!("../tests/data/mainnet-proposer.raw");
        // state root (32), the state's slot (8), the validator (8), its key (48), the proofs' lengths (2 x 2), the proofs; the block
        let (root, slot, who): (Root, u64, u64) = (d[..32].try_into().unwrap(), block::number(&d[32..40]), block::number(&d[40..48]));
        let k: [u8; 48] = d[48..96].try_into().unwrap();
        let n = |at: usize| u16::from_le_bytes([d[at], d[at + 1]]) as usize * 32;
        let (a, rest) = d[100..].split_at(n(96));
        let (b, signed) = rest.split_at(n(98));
        let block = block::read(signed, false).unwrap();
        let mut p = Proposers::new(Net::of(1).unwrap());
        assert!(!p.turns(slot, &[1; 32], &roots(a)) && !p.turns(slot, &root, &roots(a)[1..]) && p.made(&block, || true).is_none());
        assert!(p.turns(slot, &root, &roots(a)) && p.knows(slot / 32) && p.knows(slot / 32 + 1));
        assert!(p.unknown().contains(&who) && p.made(&block, || true).is_none());
        assert!(!p.keys(slot, &root, &[who], &[[7; 48]], &roots(b)) && !p.keys(slot, &root, &[who + 1], &[k], &roots(b)));
        assert!(p.keys(slot, &root, &[who], &[k], &roots(b)) && !p.unknown().contains(&who));
        assert_eq!(p.made(&block, || true), Some(true));
        // one that is not its proposer's, or not signed
        let other = block::Block { root: [3; 32], ..block.clone() };
        let header = block::Header { proposer: who + 1, ..block.header };
        assert_eq!((p.made(&other, || true), p.made(&block::Block { header, ..block.clone() }, || true)), (Some(false), Some(false)));
        let next = block::Header { slot: block.header.slot + 64, ..block.header };
        assert_eq!(p.made(&block::Block { header: next, ..block }, || true), None);
    }
}
