//! What Ethereum's contracts say of a rollup's blocks, read from their slots, their code and their events. Nothing is asked here:
//! what is given was proved before (a slot, a code, a header), or anybody told it and it is held here to a hash that was.
//!
//! **An assertion** (chains of Arbitrum's kind) says: after so many batches the chain's newest block is this one. Its hash covers
//! that block, the assertion before it and the batches; under the hash the rollup's contract keeps a few words, and the rest is told
//! once, in an event. So the event may come from anybody, and whoever has one has the hash of the assertion before it as well.
//!
//! **A game** (the OP Stack) is a contract made for one claim: a hash over the state's root, the withdrawals' root and the hash of a
//! block of the chain, or over those of several chains at one time. The claim stands in the game's code, with the block's number or
//! the time, and the code is proved by its hash. A factory lists the games; a registry names the last one that held.
//!
//! The places are those of `nitro-contracts` (RollupCore) and of Optimism's and Base's contracts, each held to what the contract
//! itself answers on 2026-12-24.

use crate::far::Head;
use crate::hex::unhex;
use crate::part::{Address, Word};
use shard_base::header::Header;
use shard_base::keccak::keccak256;
use shard_state::bal::word;

/// The contracts that speak for a chain on Ethereum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Contracts {
    /// The rollup, which keeps the assertions.
    Rollup(Address),
    /// The factory that lists the games, and the registry that names the last that held. `every`: the seconds between two blocks, for
    /// claims that name a time (0: less than one).
    Games { factory: Address, registry: Address, every: u64 },
}

/// Those of the chains that are known here, as they were on 2026-12-24. (A chain may move to others: then nothing new comes from
/// these, and the rungs' ages say so.)
pub fn of(chain: u64) -> Option<Contracts> {
    let games = |factory, registry, every| Contracts::Games { factory: unhex(factory).unwrap(), registry: unhex(registry).unwrap(), every };
    Some(match chain {
        42_161 => Contracts::Rollup(unhex("0x4dceb440657f21083db8add07665f8ddbe1dcfc0").unwrap()),
        4_663 => Contracts::Rollup(unhex("0x23a19d23e89166adedbdcb432518ab01e4272d94").unwrap()),
        8_453 => games("0x43edb88c4b80fdd2adff2412a7bebf9df42cb40e", "0x909f6cf47ed12f010a796527f562bfc26c7f4e72", 0),
        480 => games("0x069c4c579671f8c120b1327a73217d01ea2ec5ea", "0x90bb48fe3310499db36437dcae642f721e32d094", 2),
        // (one game claims for both)
        10 => games("0xeab7de19b50083c1a7b95e01ff19ace614c83536", "0xc004d3d0ead9d2f9cdf4f59704c869aca139b52e", 2),
        130 => games("0xeab7de19b50083c1a7b95e01ff19ace614c83536", "0xc004d3d0ead9d2f9cdf4f59704c869aca139b52e", 1),
        57_073 => games("0x10d7b35078d3baabb96dd45a9143b94be65b12cd", "0xee018baf058227872540ac60efbd38b023d9dae2", 1),
        _ => return None,
    })
}

/// Where a chain keeps the hashes of its own last blocks (EIP-2935): block n's in the slot n mod so many. On chains of Arbitrum's
/// kind they are 27 hours' (Arbitrum One) and 11 hours' (Robinhood), on the OP Stack's 27 minutes' (Base) to 4.5 hours'.
pub const HISTORY: Address = [0x00, 0x00, 0xf9, 0x08, 0x27, 0xf1, 0xc5, 0x3a, 0x10, 0xcb, 0x7a, 0x02, 0x33, 0x5b, 0x17, 0x53, 0x20, 0x00, 0x29, 0x35];

impl Contracts {
    /// How many blocks back the chain has their hashes.
    pub fn keeps(&self) -> u64 {
        match self {
            Contracts::Rollup(_) => 393_168,
            Contracts::Games { .. } => 8_191,
        }
    }
}

fn number(w: &[u8]) -> Option<u64> {
    let (high, low) = w.split_at_checked(w.len().checked_sub(8)?)?;
    high.iter().all(|b| *b == 0).then(|| u64::from_be_bytes(low.try_into().unwrap()))
}

fn part<const N: usize>(b: &[u8], from: usize) -> Option<[u8; N]> {
    b.get(from..from + N)?.try_into().ok()
}

/// A word's last eight bytes.
pub fn low(w: &Word) -> u64 {
    u64::from_be_bytes(part(w, 24).unwrap())
}

// ---- assertions

/// The slot that names the last confirmed assertion, and the map of what is kept of each.
pub const CONFIRMED: u8 = 116;
const ASSERTIONS: u8 = 117;

/// `AssertionCreated`: beside its name it is found by the assertion's hash and by its parent's.
pub const CREATED: Word = [0x90, 0x1c, 0x3a, 0xee, 0x23, 0xcf, 0x44, 0x78, 0x82, 0x54, 0x62, 0xca, 0xaa, 0xb3, 0x75, 0xc6, 0x06, 0xab, 0x83, 0x51, 0x60, 0x60, 0x38, 0x83, 0x44, 0xf0, 0x65, 0x03, 0x40, 0x75, 0x36, 0x30];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assertion {
    pub hash: Word,
    /// The one it stands on.
    pub parent: Word,
    /// The chain's newest block after it, and the root of all that was sent out of the chain up to that block.
    pub block: Word,
    pub sent: Word,
}

/// An assertion by the event of its making, if all that is read of it hashes to the assertion. (The words of the data: 13 to 18 are
/// the state that it says -- the block, the root of what was sent, the batch, the place in it, how the machine ended, a root of its
/// steps -- and 19 is the hash of the batches.)
pub fn assertion(topics: &[Word], data: &[u8]) -> Option<Assertion> {
    let &[name, hash, parent] = topics else { return None };
    let w = |i: usize| part::<32>(data, 32 * i);
    let said = keccak256(&[parent, keccak256(data.get(32 * 13..32 * 19)?), w(19)?].concat());
    // (a machine that ended otherwise than by being done says no block)
    let done = w(17)? == word(&[1]);
    (name == CREATED && said == hash && done).then_some(Assertion { hash, parent, block: w(13)?, sent: w(14)? })
}

/// Where the rollup keeps an assertion's first word.
pub fn place(assertion: &Word) -> Word {
    crate::pools::map_slot(assertion, &word(&[ASSERTIONS]))
}

/// That word: in which of Ethereum's blocks the first and the second assertion were made that stand on this one (0: there is none),
/// and it itself. Two that stand on one contradict each other: somebody disputes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kept {
    pub first: u64,
    pub second: u64,
    pub made: u64,
}

/// None: the rollup has no such assertion.
pub fn kept(w: &Word) -> Option<Kept> {
    let n = |i: usize| u64::from_be_bytes(part(w, i).unwrap());
    // (1: it waits for its time to be over, 2: confirmed)
    matches!(w[6], 1 | 2).then(|| Kept { first: n(24), second: n(16), made: n(8) })
}

/// The root of all that was sent out of a chain of Arbitrum's kind up to a block, as its header says it.
pub fn sent(head: &Head) -> Option<Word> {
    Header::read(&head.raw)?.word(12)
}

// ---- games

/// The factory's list: how long it is; and its line i.
pub const LIST: u8 = 104;

pub fn line_slot(i: u64) -> Word {
    let mut at = keccak256(&word(&[LIST]));
    let mut more = i;
    for b in at.iter_mut().rev() {
        let sum = *b as u64 + (more & 0xff);
        *b = sum as u8;
        more = (more >> 8) + (sum >> 8);
    }
    at
}

/// A game as the factory lists it: its type, when it was made (seconds), where it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Listed {
    pub kind: u32,
    pub made: u64,
    pub game: Address,
}

pub fn listed(w: &Word) -> Listed {
    Listed { kind: u32::from_be_bytes(part(w, 0).unwrap()), made: u64::from_be_bytes(part(w, 4).unwrap()), game: part(w, 12).unwrap() }
}

/// The registry's words 1, 2 and 6: whose games it is about; the last that held (all zeros: none yet); which type counts, and that
/// none counts that was made up to this time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Registry {
    pub factory: Address,
    pub held: Address,
    pub kind: u32,
    pub after: u64,
}

pub const REGISTRY: [u8; 3] = [1, 2, 6];

pub fn registry(w: &[Word]) -> Option<Registry> {
    let [factory, held, rule] = w else { return None };
    Some(Registry { factory: part(factory, 12)?, held: part(held, 12)?, kind: u32::from_be_bytes(part(rule, 28)?), after: u64::from_be_bytes(part(rule, 20)?) })
}

/// Where the registry says that its guardian struck this game off (all zeros: he did not): it counts no more, however it ends.
pub fn struck(game: &Address) -> Word {
    crate::pools::map_slot(&word(game), &word(&[5]))
}

/// The types of games that are read here: Cannon with its proposers named (World), the one over several chains (OP Mainnet,
/// Unichain, Ink), Base's own (a claim that comes with a proof).
const CANNON: u32 = 1;
const SUPER: u32 = 9;
const BASES: u32 = 621;
pub const KINDS: [u32; 3] = [CANNON, SUPER, BASES];

/// The slots of a game that say how it stands: 0 ([`settled`]), and those of what was done against its claim.
pub fn stand(kind: u32) -> Option<&'static [u8]> {
    match kind {
        CANNON => Some(&[0, 2]),
        SUPER => Some(&[0, 1]),
        BASES => Some(&[0, 5, 7]),
        _ => None,
    }
}

/// Whether anybody moved against the claim, by these slots. The first two types list the moves, the claim itself the first of them.
/// Of Base's the one is not zero once somebody showed the claim to be wrong, and the other counts the proofs that stand behind it (its
/// 24th byte; before the time when it could be settled): whoever shows that the program which checked one is at fault takes that
/// away, and moves nothing else. A claim with none left does not hold.
pub fn moved(kind: u32, w: &[Word]) -> bool {
    match w {
        [_, countered, proofs] if kind == BASES => *countered != [0; 32] || proofs[23] == 0,
        [_, moves] => *moves != word(&[1]),
        _ => true,
    }
}

/// How a game stands, by its slot 0: when it was settled (0: it is not yet), and whether against the claim.
pub fn settled(w: &Word) -> (u64, bool) {
    (u64::from_be_bytes(part(w, 16).unwrap()), w[15] == 1)
}

/// What names the block that a claim is about: its number; or a time, of which it is the last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    Block(u64),
    Time(u64),
}

/// A claim for the chain: the output root of its block, and which that is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Claim {
    pub root: Word,
    pub of: Which,
}

/// What a game of this type claims for a chain, by its code: 98 bytes that lead to the contract that does the work, then what it was
/// made with, then the length of that. None: it does not read, or claims nothing for this chain.
///
/// It was made with: who made it (20 bytes), the claim (32), Ethereum's block at that time (32); then Base's have the block's number,
/// the others their type (4 bytes) before it. Where the claim is for several chains it is the hash of a list: a one, the time (8 bytes),
/// and for each chain its number and its output root. The list stands in the code instead of a number.
pub fn claim(code: &[u8], kind: u32, chain: u64) -> Option<Claim> {
    let args = code.get(98..)?;
    let length = u16::from_be_bytes(part(args, args.len().checked_sub(2)?)?);
    let (root, typed) = (part::<32>(args, 20)?, part(args, 84)? == kind.to_be_bytes());
    if length as usize != args.len() {
        return None;
    }
    let block = |at: usize| Some(Claim { root, of: Which::Block(number(args.get(at..at + 32)?)?) });
    match kind {
        BASES => block(84),
        CANNON if typed => block(88),
        SUPER if typed => {
            let list = &args[88..args.len() - 2];
            let whole = (1..=(list.len().checked_sub(9)?) / 64).map(|n| &list[..9 + 64 * n]).find(|l| l[0] == 1 && keccak256(l) == root)?;
            let own = whole[9..].chunks(64).find(|c| number(&c[..32]) == Some(chain))?;
            Some(Claim { root: part(own, 32)?, of: Which::Time(number(&whole[1..9])?) })
        }
        _ => None,
    }
}

/// What a claim names a block by.
pub fn output_root(head: &Head) -> Option<Word> {
    Some(keccak256(&[[0; 32], head.block.state_root, Header::read(&head.raw)?.word(16)?, head.block.hash].concat()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::far::Proved;
    use shard_state::Account;
    use shard_trie::part::Nodes;

    /// What was captured under this name on 2026-12-24.
    fn real(name: &str) -> Vec<Vec<u8>> {
        let line = include_str!("../tests/fixtures/ladder.txt").lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(' ')).unwrap();
        let bytes = |x: &str| {
            let mut b = Vec::new();
            shard_base::put::unhex(x.as_bytes(), &mut b).then_some(b).unwrap()
        };
        line.split(' ').map(bytes).collect()
    }

    fn words(name: &str) -> Vec<Word> {
        real(name).into_iter().map(|w| w.try_into().unwrap()).collect()
    }

    fn head(name: &str) -> Head {
        let raw = real(name).remove(0);
        Head { block: crate::chain::read(&raw).unwrap(), raw }
    }

    /// A contract as these nodes prove it after a block: its code's hash, and what is in these slots.
    fn proved(of: &Head, nodes: &[Vec<u8>], a: &Address, slots: &[Word]) -> Option<(Word, Vec<Word>)> {
        let account = Account::read(&shard_trie::proof::get(&of.block.state_root, &keccak256(a), nodes).ok()??)?;
        let mut all = Nodes::default();
        nodes.iter().for_each(|n| all.add(n.clone()));
        Some((account.code_hash, Proved { account, nodes: all }.words(slots).ok()?))
    }

    /// The same with one byte of one node wrong, for each node: it is proved as it was (that node was not on the way) or not at all.
    /// Returns how many of them matter.
    fn one_wrong(of: &Head, nodes: &[Vec<u8>], a: &Address, slots: &[Word]) -> usize {
        let right = proved(of, nodes, a, slots);
        let mut matter = 0;
        for i in 0..nodes.len() {
            for at in [0, nodes[i].len() / 3, nodes[i].len() - 1] {
                let mut wrong = nodes.to_vec();
                wrong[i][at] ^= 1;
                let got = proved(of, &wrong, a, slots);
                assert!(got.is_none() || got == right);
                matter += (at == 0 && got.is_none()) as usize;
            }
        }
        matter
    }

    #[test]
    fn an_assertion_is_read_from_its_event_and_from_what_the_rollup_keeps_of_it() {
        let (topics, data, block) = (words("arbitrum.topics"), real("arbitrum.data").remove(0), head("arbitrum.block"));
        let a = assertion(&topics, &data).unwrap();
        assert_eq!((a.hash, a.parent, a.block, Some(a.sent)), (topics[1], topics[2], block.block.hash, sent(&block)));
        // one wrong byte in what it says, or in what it is found by, and it is none; nor is one that is cut
        let wrong = |b: &[u8], at: usize| {
            let mut b = b.to_vec();
            b[at] ^= 0x10;
            b
        };
        assert!((32 * 13..32 * 20).all(|at| assertion(&topics, &wrong(&data, at)).is_none()) && assertion(&topics, &data[..32 * 20 - 1]).is_none());
        for (i, at) in (0..3).flat_map(|i| (0..32).map(move |at| (i, at))) {
            let mut t = topics.clone();
            t[i] = wrong(&t[i], at).try_into().unwrap();
            assert!(assertion(&t, &data).is_none());
        }
        assert!(assertion(&topics[..2], &data).is_none());
        // the rollup's own words, proved: the last confirmed one is another; this one has nothing on it yet, and the one before it
        // has this one, made in the same block of Ethereum's
        let (ethereum, nodes, Some(Contracts::Rollup(rollup))) = (head("ethereum"), real("nodes"), of(42_161)) else { panic!() };
        let slots = [word(&[CONFIRMED]), place(&a.hash), place(&a.parent)];
        let got = proved(&ethereum, &nodes, &rollup, &slots).unwrap().1;
        assert_eq!(got, words("arbitrum.kept"));
        assert!(![[0; 32], a.hash, a.parent].contains(&got[0]));
        let (own, before) = (kept(&got[1]).unwrap(), kept(&got[2]).unwrap());
        assert_eq!((own, before.first, before.second), (Kept { first: 0, second: 0, made: 26_700_748 }, 26_700_748, 0));
        assert!(before.made < own.made && own.made <= ethereum.block.number && kept(&[0; 32]).is_none());
        assert!(one_wrong(&ethereum, &nodes, &rollup, &slots) >= 12);
    }

    #[test]
    fn the_chains_own_memory_says_which_block_stood_at_a_number() {
        let (block, later, nodes) = (head("arbitrum.block"), head("arbitrum.later"), real("arbitrum.nodes"));
        let slot = [word(&(block.block.number % of(42_161).unwrap().keeps()).to_be_bytes())];
        assert_eq!(proved(&later, &nodes, &HISTORY, &slot).unwrap().1, [block.block.hash]);
        assert!(one_wrong(&later, &nodes, &HISTORY, &slot) == nodes.len());
        // (it is no word of another block's)
        assert!(proved(&block, &nodes, &HISTORY, &slot).is_none());
    }

    #[test]
    fn a_game_says_its_claim_in_its_code_and_the_claim_names_the_chains_block() {
        let (ethereum, nodes, Some(Contracts::Games { factory, .. })) = (head("ethereum"), real("nodes"), of(8453)) else { panic!() };
        let (list, code, block) = (words("base.list"), real("base.code").remove(0), head("base.block"));
        let slots = [word(&[LIST]), line_slot(low(&list[0]) - 1)];
        assert_eq!(proved(&ethereum, &nodes, &factory, &slots).unwrap().1, list);
        let line = listed(&list[1]);
        assert_eq!((line.kind, line.made), (621, 1_798_120_979));
        // its code is proved by its account; nobody has settled it, and nobody moved against it
        let (hash, own) = proved(&ethereum, &nodes, &line.game, &[[0; 32], word(&[5])]).unwrap();
        assert_eq!((hash, low(&own[0]), settled(&own[0]), own[1]), (keccak256(&code), line.made, (0, false), [0; 32]));
        let c = claim(&code, line.kind, 8453).unwrap();
        assert_eq!((c.of, Some(c.root)), (Which::Block(block.block.number), output_root(&block)));
        assert!(one_wrong(&ethereum, &nodes, &line.game, &[[0; 32]]) >= 5);
        // a game over two chains names a time: of each chain the last block up to it
        let (line, code) = (listed(&words("op.line")[0]), real("op.code").remove(0));
        for (chain, name) in [(10, "op.block"), (130, "unichain.block")] {
            let (c, block, Some(Contracts::Games { every, .. })) = (claim(&code, line.kind, chain).unwrap(), head(name), of(chain)) else { panic!() };
            let Which::Time(t) = c.of else { panic!() };
            assert!(Some(c.root) == output_root(&block) && block.block.time <= t && t < block.block.time + every);
        }
        // nothing for another chain, nothing by another type's reading, and nothing where one byte of the list is wrong or missing
        assert!(claim(&code, 9, 57_073).is_none() && claim(&code, 1, 10).is_none() && claim(&code, 621, 10).is_none() && claim(&code, 0, 10).is_none());
        for at in (98 + 20..98 + 52).chain(98 + 84..98 + 88 + 9 + 2 * 64) {
            let mut wrong = code.clone();
            wrong[at] ^= 1;
            assert!(claim(&wrong, 9, 10).is_none(), "{at}");
        }
        assert!((0..code.len()).all(|n| claim(&code[..n], 9, 10).is_none()));
    }

    /// (Base's three words as its newest game had them on 2026-12-24, and as its contract leaves them when a proof is taken away: no
    /// time at which the claim could be settled, and nobody who countered it.)
    #[test]
    fn what_was_done_against_a_claim_is_read_by_its_type() {
        let w = |x: &str| unhex::<32>(&format!("{x:0>64}")).unwrap();
        let (made, proved, none) = (w("101000000000000000000000000006b2d7113"), w("1000000006b340893"), w("ffffffffffffffff"));
        assert_eq!([(0, proved), (3, proved), (0, none)].map(|(by, proofs)| moved(BASES, &[made, word(&[by]), proofs])), [false, true, true]);
        assert_eq!([0, 1, 2].map(|moves| [CANNON, SUPER].map(|kind| moved(kind, &[made, word(&[moves])]))), [[true; 2], [false; 2], [true; 2]]);
        // (what was asked for is what is judged)
        assert!(KINDS.iter().all(|k| stand(*k).is_some_and(|s| s[0] == 0 && s.len() == if *k == BASES { 3 } else { 2 })) && stand(77).is_none());
        // the map of what was struck off is the registry's slot 5
        let game = unhex("0x7dab484f9d54c2aaa46be203acab9345483f27aa").unwrap();
        assert_eq!(struck(&game), keccak256(&[word(&game), word(&[5])].concat()));
    }

    #[test]
    fn the_registry_names_the_last_game_that_held_and_which_count() {
        // (Base's words 1, 2 and 6 on 2026-12-24)
        let w = |x: &str| unhex::<32>(&format!("{x:0>64}")).unwrap();
        let r = registry(&[w("43edb88c4b80fdd2adff2412a7bebf9df42cb40e"), w("c80995fab5f03d5aad9c998208520d77e7bedfeb"), w("6a15fbbf0000026d")]).unwrap();
        let Some(Contracts::Games { factory, .. }) = of(8453) else { panic!() };
        assert_eq!(r, Registry { factory, held: unhex("0xc80995fab5f03d5aad9c998208520d77e7bedfeb").unwrap(), kind: 621, after: 0x6a15_fbbf });
        assert!(registry(&[[0; 32]; 2]).is_none());
        // a game that held, and one that did not: by the slot 0 of World's, and the same with the other end
        let held = w("102000000006b287d9f000000006b23e00b");
        assert_eq!((settled(&held), settled(&w("101000000006b287d9f000000006b23e00b"))), ((0x6b28_7d9f, false), (0x6b28_7d9f, true)));
        // the list's lines follow the slot's hash, and the sum goes over from byte to byte
        let first = keccak256(&word(&[LIST]));
        let next = line_slot(0x1_0000);
        assert!(line_slot(0) == first && next[31] == first[31] && next[30] == first[30] && next[29] == first[29].wrapping_add(1));
        // every chain that is known by its name has its contracts
        let all = crate::nitro::CHAINS.iter().map(|c| c.id).chain(crate::gossip::CHAINS.iter().map(|c| c.id));
        assert!(all.clone().count() == 7 && all.into_iter().all(|c| of(c).is_some()) && of(1).is_none());
    }
}
