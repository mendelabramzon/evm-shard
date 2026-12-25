//! Whose turn it is to make a block, and whether it made this one.
//!
//! A state names the proposers of its epoch and of the next (`proposer_lookahead`), and every validator's key. Both are
//! proved from the state of a block that two thirds of the committee signed, once an epoch; the block that arrives is
//! then checked against its proposer's key at once, with nothing asked of anybody.
//!
//! It says that the rightful proposer made this block and stakes on having made no other. Not that the block is a good
//! one, nor that it will stay: that is what the votes say.
//!
//! Whose turns an epoch's slots are is settled when the epoch before it begins, by the blocks until then. A chain that
//! turns back over such a border may settle it otherwise: what was proved from a state it left is then let go
//! ([`Proposers::forget`]).

use crate::block::{self, Block};
use crate::proof::Plan;
use crate::ssz::{Kind, Root};
use crate::{key, signed, Net, BY_PROPOSER, EPOCH};
use blst::min_pk::PublicKey;
use std::collections::{BTreeMap, HashMap};

/// How many slots after its own a block may be heard and count as one of the newest.
const LATE: u64 = 4;

/// (A copy is some thousand bytes: whoever has to know at once is given one, and waits for nobody.)
#[derive(Clone)]
pub struct Proposers {
    net: &'static Net,
    /// Of each epoch the validators whose turns its slots are.
    turns: BTreeMap<u64, [u64; 32]>,
    /// Of those validators, and of no other.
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
        let all: Vec<u64> = lookahead(self.net.gloas_at(slot)).iter().flat_map(|g| got[g].chunks(8).map(block::number).collect::<Vec<_>>()).collect();
        for (i, turns) in all.chunks(32).enumerate() {
            self.turns.insert(slot / EPOCH + i as u64, turns.try_into().unwrap());
        }
        while self.turns.len() > 4 {
            self.turns.pop_first();
        }
        // (whoever had a turn has the next one in months: a key that is kept for that long is kept for nothing)
        let turns = &self.turns;
        self.keys.retain(|v, _| turns.values().flatten().any(|t| t == v));
        true
    }

    /// Whose turn a slot is.
    pub fn whose(&self, slot: u64) -> Option<u64> {
        self.turns.get(&(slot / EPOCH)).map(|t| t[(slot % EPOCH) as usize])
    }

    /// What is held of the turns from this epoch on, let go: the chain left the state that it was proved from.
    pub fn forget(&mut self, epoch: u64) {
        self.turns.retain(|e, _| *e < epoch);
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
        let whose = self.whose(b.header.slot)?;
        if whose != b.header.proposer {
            return Some(false);
        }
        let k = self.keys.get(&whose).filter(|_| may())?;
        Some(signed(&[k], &self.net.message(BY_PROPOSER, b.header.slot, &b.root), &b.signature))
    }

    /// The same of a signed block as the network carries it, heard at this time (ns), which is read and hashed only where that can
    /// tell something. Bytes that are a block by neither fork's layout have no root, and nobody signed them.
    ///
    /// The slot is the block's own word, so it is held to the time first. One of another time is nobody's: whose turn a slot far ahead
    /// is nobody knows, and whoever named one would be let by without a key; and a validator whose turn is yet to come could have his
    /// block taken for the newest now.
    pub fn made_of(&self, ssz: &[u8], heard: u64) -> Option<bool> {
        // (the message begins at byte 100, with its slot and its proposer)
        let at = |i: usize| ssz.get(i..i + 8).map(block::number);
        let (slot, proposer) = (at(100)?, at(108)?);
        if ssz[..4] != 100u32.to_le_bytes() {
            return None;
        }
        if !self.net.in_time(slot, heard, LATE) {
            return Some(false);
        }
        let whose = self.whose(slot)?;
        if whose != proposer {
            return Some(false);
        }
        let k = self.keys.get(&whose)?;
        // (by the slot's fork; and by the other, should the network have gone over to it sooner or later than is written here: nobody
        // else can sign under that name either)
        let by = |gloas: bool| block::read(ssz, gloas).map(|b| signed(&[k], &self.net.message_as(gloas, BY_PROPOSER, &b.root), &b.signature));
        let now = self.net.gloas_at(slot);
        Some(by(now).or_else(|| by(!now)).unwrap_or(false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blst::min_pk::SecretKey;

    fn roots(b: &[u8]) -> Vec<Root> {
        b.chunks(32).map(|c| c.try_into().unwrap()).collect()
    }

    /// A state's proof as a public node cut it, and a block: state root (32), the state's slot (8), the validator (8), its key (48),
    /// the proofs' lengths (2 x 2), the proof of the turns, that of the key; the block.
    struct Cut {
        root: Root,
        slot: u64,
        who: u64,
        key: [u8; 48],
        turns: Vec<Root>,
        of_key: Vec<Root>,
        block: Vec<u8>,
    }

    fn cut(d: &[u8]) -> Cut {
        let n = |at: usize| u16::from_le_bytes([d[at], d[at + 1]]) as usize * 32;
        let (turns, rest) = d[100..].split_at(n(96));
        let (of_key, block) = rest.split_at(n(98));
        Cut { root: d[..32].try_into().unwrap(), slot: block::number(&d[32..40]), who: block::number(&d[40..48]), key: d[48..96].try_into().unwrap(), turns: roots(turns), of_key: roots(of_key), block: block.to_vec() }
    }

    /// Mainnet's by today's rules (2026-12-22), and Hoodi's of after Glamsterdam (2026-12-24).
    fn cuts() -> [(&'static Net, bool, Cut); 2] {
        let of = |chain: u64, gloas: bool, d: &[u8]| (Net::of(chain).unwrap(), gloas, cut(d));
        [of(1, false, include_bytes!("../tests/data/mainnet-proposer.raw")), of(560_048, true, include_bytes!("../tests/data/hoodi-proposer.raw"))]
    }

    fn signs(k: &SecretKey, message: &Root) -> [u8; 96] {
        k.sign(message, b"BLS_SIG_BLS12381G2_XMD:SHA-256_SSWU_RO_POP_", &[]).to_bytes()
    }

    /// Where Gloas keeps a validator's key, by the report's own numbers (`docs/research/2026-12-22/heads.md`): the first
    /// is alone in the first tree, the next four share the second.
    #[test]
    fn keys_lie_where_the_states_layout_says() {
        assert_eq!(key_of(false, 3), ((150u64 << 40) + 3) * 8);
        assert_eq!((key_of(true, 0), key_of(true, 1), key_of(true, 4), key_of(true, 5)), (716 * 2 * 8, 1433 * 8 * 8, (1433 * 8 + 3) * 8, 2867 * 32 * 8));
    }

    /// The proposers of an epoch and one's key, cut from the chain's state by a public node, and a block of that epoch.
    #[test]
    fn a_block_is_its_proposers_by_keys_proved_from_a_state() {
        for (net, gloas, Cut { root, slot, who, key: k, turns: a, of_key: b, block }) in cuts() {
            assert_eq!(net.gloas_at(slot), gloas);
            let block = block::read(&block, gloas).unwrap();
            let mut p = Proposers::new(net);
            assert!(!p.turns(slot, &[1; 32], &a) && !p.turns(slot, &root, &a[1..]) && p.made(&block, || true).is_none());
            assert!(p.turns(slot, &root, &a) && p.knows(slot / 32) && p.knows(slot / 32 + 1));
            assert!(p.unknown().contains(&who) && p.made(&block, || true).is_none());
            assert!(!p.keys(slot, &root, &[who], &[[7; 48]], &b) && !p.keys(slot, &root, &[who + 1], &[k], &b));
            assert!(p.keys(slot, &root, &[who], &[k], &b) && !p.unknown().contains(&who));
            assert_eq!(p.made(&block, || true), Some(true));
            // one that is not its proposer's, or not signed
            let other = block::Block { root: [3; 32], ..block.clone() };
            let header = block::Header { proposer: who + 1, ..block.header };
            assert_eq!((p.made(&other, || true), p.made(&block::Block { header, ..block.clone() }, || true)), (Some(false), Some(false)));
            let next = block::Header { slot: block.header.slot + 64, ..block.header };
            assert_eq!(p.made(&block::Block { header: next, ..block }, || true), None);
        }
    }

    /// The same by a block's bytes alone, as they are gossiped: nothing is said of what is not known, and nothing that is false is let by.
    #[test]
    fn a_gossiped_block_is_told_from_one_that_its_proposer_did_not_sign() {
        for (net, _, c) in cuts() {
            let slot = block::number(&c.block[100..108]);
            let heard = net.begins(slot) + 2_000_000_000;
            let mut p = Proposers::new(net);
            assert_eq!(p.made_of(&c.block, heard), None, "whose turn it was is not known");
            assert!(p.turns(c.slot, &c.root, &c.turns));
            assert_eq!(p.made_of(&c.block, heard), None, "nor is the key");
            let with = |at: usize, to: &[u8]| {
                let mut b = c.block.clone();
                b[at..at + to.len()].copy_from_slice(to);
                b
            };
            let another = with(108, &(c.who + 1).to_le_bytes());
            assert_eq!(p.made_of(&another, heard), Some(false), "one that names another validator needs no key to be told");
            assert!(p.keys(c.slot, &c.root, &[c.who], &[c.key], &c.of_key));
            assert_eq!(p.made_of(&c.block, heard), Some(true));
            // the parent, the state, two bytes of the body (its randao, its graffiti), the signature: another block, or not signed
            for at in [116, 148, 184, 360, 4, 99] {
                assert_eq!(p.made_of(&with(at, &[c.block[at] ^ 1]), heard), Some(false), "byte {at}");
            }
            assert_eq!(p.made_of(&another, heard), Some(false));
            // what cannot be read has no root that anybody could have signed
            assert_eq!((p.made_of(&c.block[..c.block.len() / 2], heard), p.made_of(&with(180, &[85]), heard)), (Some(false), Some(false)));
            // nothing is known of what names no slot and no proposer
            for b in [&c.block[..110], &c.block[..60], &[], &with(0, &[96])[..]] {
                assert_eq!(p.made_of(b, heard), None);
            }
            // the turns let go: nothing is known of that epoch any more, nor of those after it
            let mut q = p.clone();
            q.forget(slot / EPOCH);
            assert!(q.made_of(&c.block, heard).is_none() && q.made_of(&another, heard).is_none() && !q.knows(c.slot / EPOCH + 1) && p.made_of(&c.block, heard) == Some(true));
        }
    }

    /// A slot is what a block says of itself. Whose turn one far ahead or long ago is nobody knows here, so a copy that names such a one was
    /// let by, without any key: it is held to the time the block was heard, whether the turns are known or not. And the turn of an hour
    /// from now is not a turn now, however rightly signed.
    #[test]
    fn a_block_of_another_time_than_the_one_it_was_heard_at_is_nobodys() {
        for (net, _, c) in cuts() {
            let slot = block::number(&c.block[100..108]);
            let (begins, second) = (net.begins(slot), 1_000_000_000);
            let of = |slot: u64| [&c.block[..100], &slot.to_le_bytes(), &c.block[108..]].concat();
            let (none, mut p) = (Proposers::new(net), Proposers::new(net));
            assert!(p.turns(c.slot, &c.root, &c.turns) && p.keys(c.slot, &c.root, &[c.who], &[c.key], &c.of_key));
            for far in [slot + 1, slot + 64, slot + 7200, u64::MAX, slot - LATE - 1, slot - 1000, 0] {
                assert_eq!((none.made_of(&of(far), begins + 2 * second), p.made_of(&of(far), begins + 2 * second)), (Some(false), Some(false)), "slot {far} in slot {slot}");
            }
            // the proposer's own: from half a second before its slot on, and for some slots; and by the time it was heard, however long ago that
            // is (a listener's ring has the blocks of the last hour when it is opened)
            let at = |ns: u64| p.made_of(&c.block, ns);
            assert_eq!([at(begins - second), at(begins - second / 2), at(begins), at(begins + (12 * LATE + 11) * second), at(begins + 12 * (LATE + 1) * second)], [Some(false), Some(true), Some(true), Some(true), Some(false)]);
            assert_eq!((at(begins - 32 * 12 * second), at(0), at(u64::MAX)), (Some(false), Some(false), Some(false)));
        }
    }

    /// Whose turns the first slots after the fork are says the last state before it, and the first blocks after it are signed as the
    /// new fork's: known in time, and checked by the new layout and the new fork's name.
    #[test]
    fn the_first_blocks_after_the_fork_are_known_by_a_state_from_before_it() {
        for net in &crate::NETS {
            let (first, k, who) = (net.gloas_epoch * EPOCH, SecretKey::key_gen(&[7; 32], &[]).unwrap(), 1_234_567u64);
            let key = k.sk_to_pk().to_bytes();
            let four = |a: [u64; 4]| -> Root { a.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<u8>>().try_into().unwrap() };
            // (the 33rd of the 64: the first slot of the next epoch; the 34th is somebody else's)
            let list = |of: u64| move |g: u64| if g == of * 16 + 8 { four([who, 5, who, who]) } else { [0; 32] };
            for (state, of) in [(first - 20, 101), (first + 12, 2960)] {
                let (mut p, next) = (Proposers::new(net), (state / EPOCH + 1) * EPOCH);
                let (given, root) = p.plan_turns(state).made_up(list(of));
                assert!(p.turns(state, &root, &given) && p.unknown() == [0, 5, who]);
                let hash = Kind::Bytes(48).root(&key).unwrap();
                let (given, root) = p.plan_keys(state, &[who]).made_up(|_| hash);
                assert!(p.keys(state, &root, &[who], &[key], &given));
                // a block of the test network's, made that slot's and that validator's, and signed anew
                let made_of = |b: &[u8]| p.made_of(b, net.begins(block::number(&b[100..108])) + 1_500_000_000);
                let block = |slot: u64, by: u64, signed_as_of: u64| {
                    let mut b = include_bytes!("../tests/data/hoodi-4647462.ssz").to_vec();
                    b[100..108].copy_from_slice(&slot.to_le_bytes());
                    b[108..116].copy_from_slice(&by.to_le_bytes());
                    let root = block::read(&b, true).unwrap().root;
                    b[4..100].copy_from_slice(&signs(&k, &net.message(BY_PROPOSER, signed_as_of, &root)));
                    b
                };
                assert_eq!(made_of(&block(next, who, next)), Some(true));
                assert_eq!(made_of(&block(next, who, first - 1)), Some(false), "signed under the name of the fork before");
                assert_eq!((made_of(&block(next + 1, who, next)), made_of(&block(next + 2, who, next))), (Some(false), Some(true)), "a turn of another's, and one of its own");
            }
            // the network goes over sooner than is written here, or later: a block of the other fork, signed under that one's name
            let (new, old) = (&include_bytes!("../tests/data/hoodi-4647462.ssz")[..], &include_bytes!("../tests/data/mainnet-15929917.ssz")[..]);
            for (state, of, whole, gloas) in [(first - 40, 101, new, true), (first - 20, 101, old, false)] {
                let mut p = Proposers::new(net);
                let (given, root) = p.plan_turns(state).made_up(list(of));
                assert!(p.turns(state, &root, &given));
                p.keys.insert(who, k.sk_to_pk());
                let (mut b, slot) = (whole.to_vec(), (state / EPOCH + 1) * EPOCH);
                b[100..108].copy_from_slice(&slot.to_le_bytes());
                b[108..116].copy_from_slice(&who.to_le_bytes());
                assert_eq!(p.made_of(&b, net.begins(slot)), Some(false));
                let root = block::read(&b, gloas).unwrap().root;
                b[4..100].copy_from_slice(&signs(&k, &net.message_as(gloas, BY_PROPOSER, &root)));
                assert_eq!(p.made_of(&b, net.begins(slot)), Some(true));
            }
        }
    }

    /// Months of epochs: the keys held are those of the turns that are known.
    #[test]
    fn keys_whose_turns_are_over_are_let_go() {
        let net = Net::of(1).unwrap();
        let (mut p, k) = (Proposers::new(net), SecretKey::key_gen(&[7; 32], &[]).unwrap().sk_to_pk());
        for epoch in 497_000..497_040u64 {
            let slot = epoch * EPOCH + 3;
            // (every slot another validator's)
            let four = |g: u64| -> Root { (0..4).flat_map(|i| ((epoch << 20) + (g - 1616) * 4 + i).to_le_bytes()).collect::<Vec<u8>>().try_into().unwrap() };
            let (given, root) = p.plan_turns(slot).made_up(|g| if g >= 1616 && g < 1632 { four(g) } else { [0; 32] });
            assert!(p.turns(slot, &root, &given));
            for v in p.unknown() {
                p.keys.insert(v, k);
            }
        }
        assert_eq!((p.turns.len(), p.keys.len()), (4, 4 * 32));
    }
}
