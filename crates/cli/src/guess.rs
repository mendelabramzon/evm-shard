//! A block's walk in one to four round trips, where a level of the tries each would be a dozen: for chains whose blocks come
//! faster than that.
//!
//! The walks ([`crate::accounts`], [`crate::heal`]) learn from each level which nodes of the next have moved, and ask for those.
//! But most of the places can be told beforehand. The first levels of the state move with nearly every block, whoever is
//! changed: they are asked for with the root. Where a node further down has moved it is, as good as always, because the watched
//! account below it was changed: the rest of the way to it is asked for at once, and with it the places in its storage that
//! move when it changes -- the ways to a Uniswap v3 pool's own words and to where its oracle writes next, and to the slots that
//! change most often. (Ten minutes of Polygon, 2026-12-24: all that a block changed of a v3 pool was so foretold in 72 of 79 cases;
//! of v4's PoolManager, which holds thousands of pools, in 35 of 89.)
//!
//! What is not foretold is looked for from the storage's second level down, two levels or more with each question: with a node
//! that is needed those held below it are asked for ([`below`]), since one of them has moved with it. From nodes 200 ms away
//! that is what counts: a level at a time it was seven to nine questions, and a second and a half.
//!
//! What comes is kept by its hash, and a level that is all there is not asked for. Every question goes to two sessions, and what
//! the slower one brings is kept as well: a node that answers soon and with next to nothing costs no more than the way to the
//! second nearest. If the two nearest have nothing at all of a block, every question about it goes to all sessions from then on:
//! they may be some seconds behind the chain, and stay so, while others have it. Nothing else is different: the walks take a node
//! only by the hash that its parent has for it, so a wrong guess costs its bytes and nothing more.

use crate::accounts::Ways;
use crate::crew::{wider, Crew};
use crate::sync::Miss;
use crate::uni::Pools;
use shard_base::keccak::keccak256;
use shard_net::Peer;
use shard_state::Contract;
use shard_trie::nibbles::{compact, from_compact, span, starts_with};
use shard_trie::Link;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// The levels of the state that move with nearly every block (a few hundred accounts change in one: of the 256 nodes of the
/// third level most, of the 4,096 of the next hardly any).
const SHARED: usize = 3;
/// Slots remembered of each contract with how often they changed, a change of long ago counting for less: half after so many
/// changes of the contract. Guessed are the first so many of them, if they count for this much: more than one change.
const KEPT: usize = 64;
const HALF: f32 = 20.0;
const LIKELY: usize = 16;
const OFTEN: f32 = 1.5;
/// Places guessed in one request, at the most (a node looks up 1,024 for one).
const MOST: usize = 600;
/// Places asked for below one that is needed, at the most: of a full level its sixteen children, of a small tree all of it.
const BELOW: usize = 16;
/// No node of a contract's storage stands deeper than so many nibbles, as good as always; and no account's, of a thousand million.
const DEEP: usize = 20;
const ACCOUNT: usize = 10;
/// An answer is waited for no longer than this: there is a newer block by then, and other nodes to ask.
const WAIT: Duration = Duration::from_secs(2);

/// What is asked for: a set for each account's place, or for places in an account's storage (its hash before them).
type Sets = Vec<Vec<Vec<u8>>>;
type Nodes = (Vec<Vec<u8>>, u64);
/// Asks for the places of `Sets` until a node of the hashes has come; how many bytes came. (What came is in [`Had`].)
pub type Ask<'a> = &'a mut dyn FnMut(Sets, Vec<[u8; 32]>) -> Result<u64, Miss>;

/// The nodes that came for one block, by their hashes: whoever gave them, and whether they were still waited for or not.
#[derive(Clone, Default)]
pub struct Had {
    nodes: Arc<Mutex<HashMap<[u8; 32], Vec<u8>>>>,
    /// The nearest sessions had nothing of this block when they were asked.
    dry: Arc<AtomicBool>,
}

impl Had {
    /// Takes in an answer: whether any node that is wanted was in it.
    fn put(&self, nodes: Vec<Vec<u8>>, want: &[[u8; 32]]) -> bool {
        let nodes: Vec<([u8; 32], Vec<u8>)> = nodes.into_iter().filter(|n| !n.is_empty()).map(|n| (keccak256(&n), n)).collect();
        let any = nodes.iter().any(|(h, _)| want.contains(h));
        self.all().extend(nodes);
        any
    }

    fn all(&self) -> MutexGuard<'_, HashMap<[u8; 32], Vec<u8>>> {
        self.nodes.lock().unwrap()
    }

    /// One question by `race`, told of how many sessions: of the two nearest -- until these had nothing, whatever the question was:
    /// then of all, this one and the next ones.
    fn wider(&self, race: &mut dyn FnMut(usize) -> Result<u64, Miss>) -> Result<u64, Miss> {
        if self.dry.load(Relaxed) {
            return race(usize::MAX);
        }
        wider(2, &mut |n| {
            self.dry.store(n > 2, Relaxed);
            race(n)
        })
    }

    /// Those of some hashes that there are, in their order.
    fn of(&self, hashes: &[[u8; 32]]) -> Vec<Vec<u8>> {
        let all = self.all();
        hashes.iter().filter_map(|h| all.get(h).cloned()).collect()
    }
}

/// The slots of each contract that change, by their keys, those that do so most often first.
pub struct Moves(Vec<Vec<([u8; 32], f32)>>);

impl Moves {
    pub fn new(contracts: usize) -> Moves {
        Moves(vec![Vec::new(); contracts])
    }

    /// The slots that a block changed of the `i`th contract.
    pub fn note(&mut self, i: usize, keys: impl Iterator<Item = [u8; 32]>) {
        let r = &mut self.0[i];
        let fade = 0.5f32.powf(1.0 / HALF);
        r.iter_mut().for_each(|(_, n)| *n *= fade);
        for k in keys.take(KEPT) {
            match r.iter_mut().find(|(x, _)| *x == k) {
                Some((_, n)) => *n += 1.0,
                None => r.push((k, 1.0)),
            }
        }
        r.sort_by(|a, b| b.1.total_cmp(&a.1));
        r.truncate(KEPT);
    }

    /// The places in the `i`th contract's storage that move when it changes, as far as can be told: the ways, from the root
    /// down, to its pool's words and next observation, and to the slots that change most often; and, whatever changed, the root
    /// and the first level whole.
    pub fn places(&self, i: usize, c: &Contract, pools: &Pools) -> Vec<Vec<u8>> {
        // (a v4 pool is one of thousands in its contract: which of them changes is what the slots that changed say)
        let own = pools.defs.iter().filter(|d| d.holder == c.address && !d.v4).flat_map(|d| d.swapped(c));
        let mut all: BTreeSet<Vec<u8>> = below(c, &[]).into_iter().collect();
        if !all.is_empty() {
            all.insert(Vec::new());
        }
        for key in own.chain(self.0[i].iter().filter(|(_, n)| *n >= OFTEN).map(|(k, _)| *k).take(LIKELY)) {
            all.extend((0..=DEEP).map(|d| span(&key, 0, d)).filter(|at| matches!(c.storage.link_at_ro(at), Link::Hash(_))));
        }
        all.into_iter().map(|at| compact(&at, false)).collect()
    }
}

/// The places below `at` where a node of the contract's storage stands, as it is held: the nearest first.
fn below(c: &Contract, at: &[u8]) -> Vec<Vec<u8>> {
    let (mut all, mut from, mut n) = (Vec::<Vec<u8>>::new(), at.to_vec(), 0);
    loop {
        all.extend((0..16).map(|x| [&from[..], &[x]].concat()).filter(|p| matches!(c.storage.link_at_ro(p), Link::Hash(_))));
        if all.len() >= BELOW || n == all.len() {
            all.truncate(BELOW);
            return all;
        }
        (from, n) = (all[n].clone(), n + 1);
    }
}

/// The questions of one block.
pub struct Ahead<'a> {
    keys: &'a [[u8; 32]],
    /// The places on the way to each watched account, as they were a block ago; at the first block all that may be on it.
    ways: Vec<Vec<Vec<u8>>>,
    pub had: Had,
    /// The accounts' places guessed already, and the contracts whose storage's are.
    guessed: HashSet<Vec<u8>>,
    opened: HashSet<usize>,
    /// Requests made.
    pub trips: u32,
}

impl<'a> Ahead<'a> {
    pub fn new(ways: &Ways, keys: &'a [[u8; 32]]) -> Ahead<'a> {
        let way = |k: &[u8; 32]| Some(ways.way(k)).filter(|w| !w.is_empty()).unwrap_or_else(|| (0..=ACCOUNT).map(|d| span(k, 0, d)).collect());
        Ahead { keys, ways: keys.iter().map(way).collect(), had: Had::default(), guessed: HashSet::new(), opened: HashSet::new(), trips: 0 }
    }

    /// The nodes of the account trie at `places` whose hashes are `hashes`, for the walk of the accounts. `slots` says which
    /// places of a contract's storage move with it ([`Moves::places`]).
    pub fn accounts(&mut self, places: &[Vec<u8>], hashes: &[[u8; 32]], slots: &dyn Fn(usize) -> Vec<Vec<u8>>, ask: Ask) -> Result<Nodes, Miss> {
        let (mut sets, mut below, mut want, mut room) = (Sets::new(), Sets::new(), Vec::new(), MOST);
        let missing: Vec<bool> = {
            let had = self.had.all();
            hashes.iter().map(|h| !had.contains_key(h)).collect()
        };
        for ((place, hash), _) in places.iter().zip(hashes).zip(missing).filter(|(_, m)| *m) {
            sets.push(vec![place.clone()]);
            want.push(*hash);
            let Some((at, _)) = from_compact(place) else { continue };
            let whole = at.len() >= SHARED;
            for (i, way) in self.ways.iter().enumerate().filter(|(i, _)| starts_with(&self.keys[*i], 0, &at)) {
                for p in way.iter().filter(|p| p.len() > at.len() && (whole || p.len() < SHARED)) {
                    if room > 0 && self.guessed.insert(p.clone()) {
                        below.push(vec![compact(p, false)]);
                        room -= 1;
                    }
                }
                if whole && self.opened.insert(i) {
                    let mut set = vec![self.keys[i].to_vec()];
                    set.extend(slots(i).into_iter().take(room));
                    room -= set.len() - 1;
                    if set.len() > 1 {
                        below.push(set);
                    }
                }
            }
        }
        // (what is needed first: a node that stops short has given that)
        sets.append(&mut below);
        let bytes = self.fetch(sets, want, ask)?;
        Ok((self.had.of(hashes), bytes))
    }

    /// The same for the walk of the contracts' storage: `sets` as it asks for them, `hashes` of all their places in order, `held`
    /// the contracts as they are.
    pub fn storage(&mut self, sets: Sets, hashes: Vec<[u8; 32]>, held: &[(&Contract, [u8; 32])], ask: Ask) -> Result<Nodes, Miss> {
        let (mut left, mut want, mut n) = (Sets::new(), Vec::new(), 0);
        {
            let had = self.had.all();
            for s in &sets {
                let mut set = vec![s[0].clone()];
                for place in &s[1..] {
                    if !had.contains_key(&hashes[n]) {
                        set.push(place.clone());
                        want.push(hashes[n]);
                    }
                    n += 1;
                }
                if set.len() > 1 {
                    left.push(set);
                }
            }
        }
        // (after all that is needed: a node that stops short has given that)
        let mut room = MOST.saturating_sub(want.len());
        for i in 0..left.len() {
            let Some((c, _)) = held.iter().find(|(c, _)| c.key[..] == left[i][0][..]) else { continue };
            let mut more = vec![left[i][0].clone()];
            for place in &left[i][1..] {
                let under = from_compact(place).filter(|_| room > 0).map_or(Vec::new(), |(at, _)| below(c, &at));
                more.extend(under.iter().take(room).map(|p| compact(p, false)));
                room -= under.len().min(room);
            }
            if more.len() > 1 {
                left.push(more);
            }
        }
        let bytes = self.fetch(left, want, ask)?;
        Ok((self.had.of(&hashes), bytes))
    }

    fn fetch(&mut self, sets: Sets, want: Vec<[u8; 32]>, ask: Ask) -> Result<u64, Miss> {
        if want.is_empty() {
            return Ok(0);
        }
        self.trips += 1;
        ask(sets, want).inspect_err(|_| {
            // (nothing came of it: guessed again with the next)
            self.guessed.clear();
            self.opened.clear();
        })
    }
}

/// One request to the crew, raced: until the first answer that has a node wanted; the others' go into `had` when they come. (What
/// else is in them is of no consequence: it is looked for by its hash, or never.)
pub fn ask(crew: &Crew<Peer>, root: [u8; 32], sets: Sets, want: Vec<[u8; 32]>, had: &Had) -> Result<u64, Miss> {
    let (sets, want) = (Arc::new(sets), Arc::new(want));
    had.wider(&mut |n| {
        let (had, sets, want) = (had.clone(), sets.clone(), want.clone());
        crew.race_by(
            n,
            Arc::new(|(any, _): &(bool, u64)| *any),
            Arc::new(move |p: &mut Peer| {
                let before = p.received;
                let got = p.trie_nodes(&root, &sets, WAIT)?;
                Ok((had.put(got, &want), p.received - before))
            }),
            &mut |(any, bytes): (bool, u64)| if any { Ok(bytes) } else { Err(Miss::NoState) },
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts;
    use crate::heal;
    use shard_state::{Account, Contract};
    use shard_trie::Trie;

    fn key(n: u64) -> [u8; 32] {
        keccak256(&n.to_be_bytes())
    }

    /// A state of many accounts, ten of them contracts with storage of their own.
    struct State {
        accounts: Trie,
        contracts: Vec<Contract>,
    }

    impl State {
        fn new() -> State {
            let mut s = State { accounts: Trie::new(), contracts: Vec::new() };
            for n in 0..20_000 {
                s.accounts.insert(&key(n), &Account { nonce: n, balance: vec![1], storage_root: key(1), code_hash: key(2) }.rlp());
            }
            for i in 0..10u8 {
                let mut c = Contract::new([i + 1; 20]);
                for n in 0..3000 {
                    c.storage.insert(&key(n), &[1 + i]);
                }
                s.contracts.push(c);
                s.put(i as usize);
            }
            s
        }

        fn put(&mut self, i: usize) {
            let root = self.contracts[i].storage.root();
            self.accounts.insert(&self.contracts[i].key.clone(), &Account { nonce: 1, balance: vec![], storage_root: root, code_hash: key(2) }.rlp());
        }

        /// A block: accounts nobody watches changed, and these slots of these contracts.
        fn block(&mut self, n: u64, slots: &[(usize, u64)]) {
            for k in 0..300 {
                self.accounts.insert(&key((n * 7919 + k * 61) % 20_000), &Account { nonce: n + k, balance: vec![2], storage_root: key(1), code_hash: key(2) }.rlp());
            }
            for (i, slot) in slots {
                self.contracts[*i].storage.insert(&key(*slot), &[100 + n as u8]);
                self.put(*i);
            }
        }

        /// A node of the network: what stands at the places asked, an empty one where nothing does.
        fn serve(&mut self, sets: &Sets) -> Vec<Vec<u8>> {
            let place = |c: &[u8]| from_compact(c).unwrap().0;
            let mut out = Vec::new();
            for s in sets {
                if s.len() == 1 {
                    out.push(self.accounts.node_at(&place(&s[0])).unwrap_or_default());
                } else {
                    let c = self.contracts.iter_mut().find(|c| c.key[..] == s[0][..]).unwrap();
                    out.extend(s[1..].iter().map(|p| c.storage.node_at(&place(p)).unwrap_or_default()));
                }
            }
            out
        }
    }

    /// How the nearest node answers.
    #[derive(Clone, Copy, PartialEq)]
    enum As {
        Honest,
        /// Everything but what is wanted is rubbish.
        Rubbish,
        /// One node that is wanted and no more, and the other's answer comes before the next question is asked, or never.
        Scraps(bool),
    }

    /// The watched contracts brought to the state: how many requests it took, and how many bytes.
    fn follow(s: &mut State, held: &mut [Contract], keys: &[[u8; 32]], ways: &mut Ways, moves: &mut Moves, how: As) -> (u32, u64) {
        let (root, mut ahead, mut bytes) = (s.accounts.root(), Ahead::new(ways, keys), 0);
        let had = ahead.had.clone();
        let mut ask = |sets: Sets, want: Vec<[u8; 32]>| {
            let mut got = s.serve(&sets);
            assert!(got.len() <= 1024);
            let bytes = |got: &[Vec<u8>]| got.iter().map(|n| n.len() as u64).sum();
            match how {
                As::Honest => {}
                As::Rubbish => got.iter_mut().filter(|n| !want.contains(&keccak256(n))).for_each(|n| *n = vec![0xc0; 40]),
                As::Scraps(late) => {
                    let one = vec![got.iter().find(|n| want.contains(&keccak256(n))).unwrap().clone()];
                    let n = bytes(&one);
                    assert!(had.put(one, &want));
                    if late {
                        had.put(got, &want);
                    }
                    return Ok(n);
                }
            }
            let n = bytes(&got);
            if had.put(got, &want) { Ok(n) } else { Err(Miss::NoState) }
        };
        let pools = Pools::default();
        bytes += accounts::walk(&root, keys, ways, &mut |places, hashes| ahead.accounts(places, hashes, &|i| moves.places(i, &held[i], &pools), &mut ask)).unwrap().bytes;
        let read: Vec<(&Contract, [u8; 32])> = held.iter().zip(&ways.accounts).map(|(c, a)| (c, a.as_ref().unwrap().storage_root)).collect();
        let roots: Vec<[u8; 32]> = read.iter().map(|r| r.1).collect();
        let plans = heal::plan_with(&mut |sets, hashes| ahead.storage(sets, hashes, &read, &mut ask), &read).unwrap();
        for (i, ((ops, mut h), want)) in plans.into_iter().zip(roots).enumerate() {
            bytes += h.bytes;
            let changed = heal::apply(&mut held[i], &ops, want, &mut h).unwrap();
            moves.note(i, changed.into_iter().map(|c| c.0));
        }
        (ahead.trips, bytes)
    }

    #[test]
    fn a_block_is_walked_in_a_few_round_trips_and_comes_out_as_it_does_level_by_level() {
        let mut s = State::new();
        let keys: Vec<[u8; 32]> = s.contracts.iter().map(|c| c.key).collect();
        let mut held: Vec<Contract> = s.contracts.iter().map(|c| Contract::new(c.address)).collect();
        let (mut ways, mut moves) = (Ways::default(), Moves::new(keys.len()));
        let (first, _) = follow(&mut s, &mut held, &keys, &mut ways, &mut moves, As::Honest);
        let same = |s: &mut State, held: &mut Vec<Contract>| (0..10).all(|i| s.contracts[i].storage.root() == held[i].storage.root());
        assert!(same(&mut s, &mut held) && first > 6, "of the storage nothing is held yet: {first}");
        // begun again with what was held: the ways to the accounts are not known, but the places they can lead by are
        ways = Ways::default();
        s.block(9, &[(4, 17)]);
        let (again, _) = follow(&mut s, &mut held, &keys, &mut ways, &mut moves, As::Honest);
        assert!(same(&mut s, &mut held) && again <= 4, "{again}");
        // a block that changes no contract: what moved with it are the first levels, all asked for at once
        s.block(1, &[]);
        let (quiet, few) = follow(&mut s, &mut held, &keys, &mut ways, &mut moves, As::Honest);
        assert!(quiet <= 2, "{quiet}");
        // slots that changed once are found on the way down; once they did it again they are asked for beforehand
        // (all of them changed when the contracts were taken: once for each that is remembered)
        let mut trips = Vec::new();
        let mut bytes = 0;
        for n in 2..5 {
            s.block(n, &[(3, 17), (3, 18)]);
            let (t, b) = follow(&mut s, &mut held, &keys, &mut ways, &mut moves, As::Honest);
            trips.push(t);
            bytes = b;
        }
        let (new, known) = (trips[0], trips[2]);
        assert!((3..=4).contains(&new) && known == 2, "{trips:?}");
        assert!(bytes < few + 50_000, "{few}, {bytes}");
        assert!(same(&mut s, &mut held));
        // a node that gives rubbish where nothing was needed: nothing comes of it but round trips
        s.block(5, &[(3, 17), (5, 40)]);
        let (lied_to, _) = follow(&mut s, &mut held, &keys, &mut ways, &mut moves, As::Rubbish);
        assert!(same(&mut s, &mut held) && lied_to > known, "{lied_to}");
        // one that gives a single node each time, and gives it first: with what the second nearest brings a moment later it is
        // done as soon as by that one alone
        let mut scraps = |n: u64, how: As| {
            s.block(n, &[(3, 17), (3, 18), (6, 40 + n)]);
            let (trips, _) = follow(&mut s, &mut held, &keys, &mut ways, &mut moves, how);
            assert!(same(&mut s, &mut held));
            trips
        };
        let (honest, scrap, alone) = (scraps(6, As::Honest), scraps(7, As::Scraps(true)), scraps(8, As::Scraps(false)));
        assert!(scrap <= honest + 1 && alone > 5 * honest, "{honest}, {scrap}, {alone}");
    }

    #[test]
    fn once_the_two_nearest_have_nothing_of_a_block_all_are_asked_whatever_else_is_asked_of_it() {
        // who has the block is the third nearest
        let (had, mut asked) = (Had::default(), Vec::new());
        let mut race = |n: usize| {
            asked.push(n);
            if n > 2 { Ok(1) } else { Err(Miss::NoState) }
        };
        assert_eq!((had.wider(&mut race), had.clone().wider(&mut race)), (Ok(1), Ok(1)));
        assert_eq!(asked, [2, usize::MAX, usize::MAX]);
        // of the next block it is the nearest that are asked first
        let mut asked = Vec::new();
        let next = Had::default();
        (0..2).for_each(|_| {
            next.wider(&mut |n| {
                asked.push(n);
                Ok(1)
            })
            .unwrap();
        });
        assert_eq!(asked, [2, 2]);
    }

    #[test]
    fn the_slots_guessed_are_those_that_change_most_often_and_more_than_once() {
        let mut m = Moves::new(2);
        m.note(1, (0..4).map(key));
        m.note(1, (2..6).map(key));
        let said = |m: &Moves| m.0[1].iter().map(|(k, _)| (0..200).find(|x| key(*x) == *k).unwrap()).collect::<Vec<_>>();
        assert_eq!((m.0[0].len(), said(&m)), (0, vec![2, 3, 4, 5, 0, 1]));
        // many that change once do not crowd out those that do so again and again; one that does so no more is let go
        m.note(1, (100..100 + KEPT as u64).map(key));
        assert_eq!((m.0[1].len(), &said(&m)[..2]), (KEPT, &[2, 3][..]));
        assert!(m.0[1][0].1 >= OFTEN);
        (0..KEPT).for_each(|_| m.note(1, [key(3)].into_iter()));
        assert!(said(&m)[0] == 3 && m.0[1].iter().filter(|(_, n)| *n >= OFTEN).count() == 1);
        // and it counts for no more than what changes now, however long it did
        assert!(m.0[1][0].1 < 2.0 * HALF, "{}", m.0[1][0].1);
        // the ways to them are what is asked for: nothing of a slot that changed once
        let mut m = Moves::new(2);
        m.note(1, (0..6).map(key));
        let (mut c, pools) = (Contract::new([1; 20]), Pools::default());
        (0..500).for_each(|n| {
            c.storage.insert(&key(n), &[1]);
        });
        c.storage.root();
        // (the root and the first level are asked for whatever changed)
        let first: Vec<Vec<u8>> = [vec![]].into_iter().chain((0..16).map(|n| vec![n])).map(|p| compact(&p, false)).collect();
        assert_eq!(m.places(1, &c, &pools), first);
        assert!(m.places(1, &Contract::new([2; 20]), &pools).is_empty(), "nor anything of a contract without slots");
        m.note(1, [key(5)].into_iter());
        let places: Vec<Vec<u8>> = m.places(1, &c, &pools).into_iter().filter(|p| !first.contains(p)).collect();
        assert!(!places.is_empty() && places.iter().all(|p| starts_with(&key(5), 0, &from_compact(p).unwrap().0)), "{places:?}");
    }

    #[test]
    fn below_a_node_stand_its_sixteen_children_or_all_of_a_small_tree() {
        let mut c = Contract::new([1; 20]);
        (0..5000).for_each(|n| {
            c.storage.insert(&key(n), &[1]);
        });
        c.storage.root();
        // two full levels: the children, and none of theirs
        assert_eq!(below(&c, &[]), (0..16).map(|n| vec![n]).collect::<Vec<_>>());
        assert_eq!(below(&c, &[7]), (0..16).map(|n| vec![7, n]).collect::<Vec<_>>());
        // further down, where a node has some leaves under it: the nearest first, no more than so many, and each one is there
        let mut whole = 0;
        for at in (0..16).map(|n| vec![3, 9, n]) {
            let under = below(&c, &at);
            assert!(under.len() <= BELOW && under.windows(2).all(|w| w[0].len() <= w[1].len()));
            assert!(under.iter().all(|p| p[..3] == at[..] && matches!(c.storage.link_at_ro(p), Link::Hash(_))));
            let leaves = (0..5000).filter(|n| starts_with(&key(*n), 0, &at)).count();
            // (one leaf alone stands at the place itself)
            whole += (leaves > 1 && under.len() >= leaves) as u32;
        }
        assert!(whole >= 2, "{whole}");
        assert!(below(&c, &[0; 40]).is_empty() && below(&Contract::new([2; 20]), &[]).is_empty());
    }

    #[test]
    fn a_question_that_failed_is_asked_again_with_all_that_went_with_it() {
        let mut s = State::new();
        let keys: Vec<[u8; 32]> = s.contracts.iter().map(|c| c.key).collect();
        let mut ways = Ways::default();
        let root = s.accounts.root();
        accounts::walk(&root, &keys, &mut ways, &mut |places, _| Ok((s.serve(&places.iter().map(|p| vec![p.clone()]).collect()), 0))).unwrap();
        let mut ahead = Ahead::new(&ways, &keys);
        let mut asked = Vec::new();
        for _ in 0..2 {
            let r = ahead.accounts(&[compact(&[], false)], &[[9; 32]], &|_| Vec::new(), &mut |sets, _| {
                asked.push(sets.len());
                Err(Miss::NoState)
            });
            assert!(matches!(r, Err(Miss::NoState)));
        }
        assert!(asked[0] > 10 && asked[0] == asked[1], "{asked:?}");
    }
}
