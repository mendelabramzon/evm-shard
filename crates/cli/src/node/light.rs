//! Views that nobody is asked for: where it is known what the blocks did to what is held ([`crate::touched`]).
//!
//! The view after a block that touched nothing is the one before it under the next header: it is made as soon as the block is
//! heard, or as soon as its receipts say so where the bloom does not. A block that did touch something is asked for as ever, but of
//! what it touched alone. So the far sides are asked where something moved; and beside that for a little of the rest with each
//! question, so that all of it is proved again within a minute or a few: to know that nothing moved unsaid.
//!
//! What only the door asked for may be any contract, and of these nothing is known by their logs: while one is held each view is
//! asked for, as it is without this, if with less in the question.

use super::*;
use crate::part::Known;
use crate::touched::Touched;
use std::cell::RefCell;

/// How soon it is proved again what is known to be as it was.
struct Again {
    /// A contract that was not proved for so long is with the next question (its account, so what it has of the chain's coin; and all
    /// its slots, if it is not held slot by slot); the same of the slots of one that is. One that waits for twice as long is asked for
    /// by itself.
    contracts: Duration,
    slots: Duration,
    /// Where these are so many that it would be more than this in a second, their time is longer: a v4 pool of which every tick is held has
    /// thousands, and hardly any of them ever moves.
    pace: f64,
    /// So many of each at a time, those that wait the longest first.
    most: usize,
    /// How often it is written down which the newest view is, to know which one there was so long ago.
    mark: Duration,
}

const AGAIN: Again = Again { contracts: Duration::from_secs(60), slots: Duration::from_secs(300), pace: 2.0, most: 8, mark: Duration::from_secs(5) };
/// How often it is looked at whether the pools' windows lack slots, while they do and nobody gave them.
const LACKING: Duration = Duration::from_millis(500);
/// How long nobody is asked for what is wanted beside what is held, after there was nothing in it to ask for.
const HOLD: Duration = Duration::from_millis(200);
/// How long the news of a block, or of its receipts, are waited for before the rest is looked at again.
const NEWS: Duration = Duration::from_millis(5);
/// A block that did not come is asked for as soon as one after it did ([`crate::receipts`]), and waited for so long: what it did is not
/// known without it, and all would have to be asked for.
const LOST: Duration = Duration::from_millis(200);
/// Receipts are waited for no longer than this before a question goes out, however many blocks lack theirs.
const WAITS: Duration = Duration::from_secs(1);

impl Again {
    /// The time of the slots that a view holds one by one.
    fn slots(&self, v: &View) -> Duration {
        let many: usize = v.pieces.values().filter(|p| p.is_loose()).map(|p| p.len()).sum();
        self.slots.max(Duration::from_secs_f64(many as f64 / self.pace))
    }
}

pub(super) struct Light {
    pub touched: Arc<Touched>,
    again: Again,
    marks: VecDeque<(Instant, u64)>,
    /// Whether the pools' windows lack slots, as of which view that somebody was asked for (and whether they were narrow ones: [`Node::narrow`]), and when that was
    /// looked at.
    short: ((u64, bool), bool, Instant),
    hold: Option<Instant>,
    /// Whether something was not proved for so long that somebody is asked for it alone: as of which view, and after which mark.
    due: (u64, Option<Instant>, bool),
    /// The view, the block after it, and whether all is known of that: it touched something that is held, or may have. (That is looked at once, and not every few
    /// milliseconds until somebody has his turn to be asked; and once more when its receipts have come.)
    moves: Option<(u64, Word, bool)>,
    /// The view, the block after it, and since when that one's receipts are waited for. (Anew after each question.)
    pub(super) waits: Option<(u64, Word, Instant)>,
}

/// What is known before a question goes out for the view after `view`.
pub(super) struct Plan<'a> {
    light: &'a Light,
    heads: &'a Heads,
    view: &'a View,
    /// What is to be proved though it is known to be as it was.
    pub check: BTreeMap<Address, Vec<Word>>,
    /// What was known when it was planned, for the block with this hash (None: for whichever is the newest): the first question is
    /// made of that.
    first: RefCell<Option<Known>>,
    of: Option<Word>,
    /// Whether some of that was guessed.
    guess: bool,
}

impl Plan<'_> {
    /// For whoever makes the view: at first what was known when it was planned, then what is known now.
    pub fn knows(&self, to: Option<&Said>) -> Known {
        let first = self.first.take().filter(|_| to.map(|b| b.hash) == self.of);
        // (what a question was for that guessed nothing is all that these blocks may have done: nobody's receipts are asked for once more for it)
        first.unwrap_or_else(|| self.upto(to, self.guess))
    }

    /// What the blocks after the view did, up to this one: receipts of these that are on their way are waited for. Or up to the
    /// newest that was heard, for one who is asked for his newest block, whichever that is: it is asked again when he has
    /// answered, and nothing is waited for before.
    fn upto(&self, to: Option<&Said>, again: bool) -> Known {
        let touched = &self.light.touched;
        let mut known = match to {
            Some(b) => {
                touched.hear(b);
                touched.catch_up(self.heads, self.view.number(), b.number);
                let t = Instant::now();
                while t.elapsed() < WAITS && touched.wait(&self.view.hash(), &b.hash, WAITS, again) {}
                touched.known(self.view, &b.hash, false)
            }
            None => self.heads.newest().and_then(|(n, _)| Some((n, self.heads.hash_of(n)?))).map_or_else(Known::default, |(n, hash)| {
                touched.catch_up(self.heads, self.view.number(), n);
                touched.known(self.view, &hash, true)
            }),
        };
        known.check.clone_from(&self.check);
        known
    }

    /// One of these contracts is to be proved as well, the one that was not for the longest time, though it is known to be as it was. Whether there is one.
    pub fn also<'b>(&mut self, of: impl Iterator<Item = &'b Address>) -> bool {
        let Some((a, p)) = of.filter_map(|a| self.view.pieces.get_key_value(a)).min_by_key(|(a, p)| (p.is_loose(), self.view.proved(a))) else { return false };
        let slots = p.eldest(u64::MAX, self.light.again.most);
        self.first.borrow_mut().iter_mut().for_each(|k| drop(k.check.insert(*a, slots.clone())));
        self.check.insert(*a, slots);
        true
    }

    /// Contracts that nobody needs to be asked for, as far as is known.
    pub fn still(&self, more: &Wanted) -> BTreeSet<Address> {
        let asked = |a: &Address| self.check.contains_key(a) || more.contains_key(a);
        self.first.borrow().iter().flat_map(|k| &k.moves).filter(|(a, m)| m.is_empty() && !asked(a)).map(|x| *x.0).collect()
    }
}

impl Light {
    pub fn new(touched: Arc<Touched>) -> Light {
        Light { touched, again: AGAIN, marks: VecDeque::new(), short: ((0, false), false, Instant::now()), hold: None, due: (0, None, true), moves: None, waits: None }
    }

    /// The number of the view that there was so long ago, if there was one.
    fn then(&self, ago: Duration) -> Option<u64> {
        self.marks.iter().rev().find(|m| m.0.elapsed() >= ago).map(|m| m.1)
    }

    /// What was not proved since so long ago: contracts (`times` their time), and slots of those held slot by slot.
    fn old(&self, v: &View, times: u32) -> BTreeMap<Address, Vec<Word>> {
        let (mut out, again) = (BTreeMap::new(), &self.again);
        if let Some(n) = self.then(again.contracts * times) {
            let mut all: Vec<(u64, Address)> = v.since.iter().filter(|(a, was)| **was <= n && v.pieces.contains_key(*a)).map(|(a, was)| (*was, *a)).collect();
            all.sort_unstable();
            out.extend(all.into_iter().take(again.most).map(|x| (x.1, Vec::new())));
        }
        if let Some(n) = self.then(again.slots(v) * times) {
            out.extend(v.pieces.values().map(|p| (p.address, p.eldest(n, again.most))).filter(|x| !x.1.is_empty()));
        }
        out
    }

    /// For a question that goes out now, for a block `to`, or (None) for the newest there is where it is asked.
    pub fn plan<'a>(&'a self, heads: &'a Heads, view: &'a View, to: Option<&Said>) -> Plan<'a> {
        let mut p = Plan { light: self, heads, view, check: self.old(view, 1), first: RefCell::default(), of: to.map(|b| b.hash), guess: false };
        let first = p.upto(to, true);
        p.guess = first.guess;
        p.first.replace(Some(first));
        p
    }

    /// Nothing came of what is wanted beside what is held.
    pub fn nothing(&mut self) {
        (self.hold, self.moves) = (Some(Instant::now() + HOLD), None);
    }
}

impl Follower {
    /// Whether somebody is to be asked whatever the blocks do: something is wanted beside what is held, or what is held was not
    /// proved for long.
    pub(super) fn needs(&mut self, v: &View) -> bool {
        let now = Instant::now();
        let Some(l) = &mut self.light else { return false };
        if l.marks.back().is_none_or(|m| now - m.0 >= l.again.mark) {
            l.marks.push_back((now, v.number()));
            let long = 2 * (l.again.slots(v).max(l.again.contracts) + l.again.mark);
            l.marks.retain(|m| now - m.0 < long);
        }
        if l.hold.is_some_and(|t| now < t) {
            return false;
        }
        // (thousands of slots may have to be looked at for this)
        let mark = l.marks.back().map(|m| m.0);
        if (l.due.0, l.due.1) != (v.round, mark) {
            l.due = (v.round, mark, !l.old(v, 2).is_empty());
        }
        if l.due.2 || !self.node.wanted.lock().unwrap().is_empty() || (0..self.fars.len()).any(|i| !self.turns.lacking(i, now).0.is_empty()) {
            return true;
        }
        // (the windows move only where a price does)
        let ((of, short, at), is) = (l.short, (v.asked, self.node.narrow()));
        if of != is || short && at.elapsed() > LACKING {
            let short = !self.windows(v, 1, &|a| self.turns.somewhere(a, now)).is_empty();
            self.light.as_mut().unwrap().short = (is, short, now);
            return short;
        }
        short
    }

    /// The view of the block after `v`, if that is known to have left all that is held as it was. Returns whether it was made; or that
    /// it is not known yet, and is to be looked at again; or (None) that somebody is to be asked.
    pub(super) fn carry(&mut self, v: &Arc<View>) -> Option<bool> {
        let (touched, heads) = (self.light.as_ref()?.touched.clone(), self.node.heads.clone());
        if v.pieces.is_empty() || heads.dead(v.number(), &v.hash()) {
            return None;
        }
        let Some(hash) = heads.hash_of(v.number() + 1) else {
            let Some(after) = heads.first_above(v.number()) else {
                heads.wait_news(v.number(), NEWS);
                return Some(false);
            };
            // (one after it came, and it did not)
            let waits = touched.asks() && shard_base::now_ns().saturating_sub(after) < LOST.as_nanos() as u64;
            return waits.then(|| {
                std::thread::sleep(NEWS);
                false
            });
        };
        let next = || heads.of(v.number() + 1).filter(|b| b.hash == hash);
        if !touched.knows(&hash) {
            touched.hear(&next()?);
        }
        let l = self.light.as_mut()?;
        let since = l.waits.filter(|w| (w.0, w.1) == (v.round, hash)).map_or_else(Instant::now, |w| w.2);
        l.waits = Some((v.round, hash, since));
        // (each time that they are asked for again they are waited for again, but not for ever: then somebody is asked for what they would have said, and they are asked for
        // beside that)
        let waits = since.elapsed() < WAITS;
        if touched.wait(&v.hash(), &hash, if waits { NEWS } else { Duration::ZERO }, true) && waits {
            return Some(false);
        }
        let moves = Some((v.round, hash, touched.knows_all(&hash)));
        if l.moves == moves {
            return None;
        }
        let known = touched.known(v, &hash, false);
        if !v.pieces.keys().all(|a| known.moves.get(a).is_some_and(|m| m.is_empty())) {
            self.light.as_mut()?.moves = moves;
            return None;
        }
        let said = next()?;
        let new = Arc::new(v.carried(Head::of(&said)?, said.heard));
        touched.carried();
        self.tell(Some(v), &new, Cost::default());
        self.node.whole_goes(Some(v), &new, &[]);
        self.publish(Some(v), &new, &[], &Wanted::new());
        self.turns.carried(Instant::now());
        self.node.add(new);
        heads.nudge();
        Some(true)
    }

    /// A view was brought from `before`: what changed of it is held to what is known of the blocks between.
    pub(super) fn holds_to(&self, before: Option<&Arc<View>>, v: &View, moved: &[Moved], checked: usize) {
        let (Some(l), Some(before)) = (&self.light, before) else { return };
        let odd = l.touched.held_to(before, &l.touched.known(before, &v.hash(), false), moved, checked);
        if !odd.is_empty() {
            println!("changed without a word of it in the logs of the blocks from {} to {}: {}: from now on asked for with each view", before.number() + 1, v.number(), odd.join(", "));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{follower, n, node};
    use super::*;
    use crate::far::testing::{serve, Chain, World};
    use crate::pools::v4_id;
    use crate::receipts::{Got, Receipts};
    use crate::take::{quick, End};
    use crate::touched::{likeness, ONCE_MORE};
    use crate::touched::testing::{receipts, Dice, Made, Says};
    use shard_net::receipts::Mark;
    use shard_state::Account;

    const V3: Address = [7; 20];
    const PANCAKE: Address = [8; 20];
    const MANAGER: Address = [9; 20];
    /// (one that has no way to write)
    const QUOTER: Address = [5; 20];
    const T: Duration = Duration::from_secs(120);
    static GO: AtomicBool = AtomicBool::new(false);

    /// A code like that of all pools of one maker, with this one's address in it.
    fn code(kind: u8, of: &Address) -> Vec<u8> {
        [&[0x7f][..], &[0; 12], of, &[0x60, kind, 0x5f, 0x55, 0x00]].concat()
    }

    /// A chain with four pools of the list, and one in the manager that is on no list; and a node that follows it.
    struct Base {
        chain: Arc<Mutex<Chain>>,
        heads: Arc<Heads>,
        receipts: Arc<Receipts>,
        touched: Arc<Touched>,
        node: Arc<Node>,
        f: Follower,
        w: World,
        pools: Vec<Made>,
        dice: Dice,
        /// What was logged in the last block, by each transaction.
        said: Vec<Vec<Says>>,
    }

    impl Base {
        /// `newest`: its far side proves the state after its newest block and after no other.
        fn new(newest: bool) -> Base {
            Base::with(newest, &[])
        }

        /// The same with contracts that are to be held whole beside the views. (Nobody takes them yet.)
        fn with(newest: bool, whole: &[Address]) -> Base {
            Base::made(newest, whole, false)
        }

        /// `inside`: and so is the first pool in the manager.
        fn made(newest: bool, whole: &[Address], inside: bool) -> Base {
            let tokens = Tokens::read_text(&format!("A 0x{} 18 USD\nB 0x{} 18 USD\n", "aa".repeat(20), "bb".repeat(20))).unwrap();
            let id = |fee: u32| hex(&v4_id(&[0xaa; 20], &[0xbb; 20], fee, 10, &[0; 20]));
            let v4 = |fee: u32| format!("v4:0x{}=v4-A-B-{fee}-10", id(fee));
            let list = [format!("0x{}=v3-A-B-500", hex(&V3)), format!("0x{}=pancake3-A-B-500", hex(&PANCAKE)), v4(500), v4(3000)];
            let pools: Vec<Made> = list.iter().chain([&v4(100)]).map(|l| Made::new(l, &MANAGER, &tokens, 1)).collect();
            let mut w = World::default();
            for (a, code) in [(V3, code(1, &V3)), (PANCAKE, code(1, &PANCAKE)), (MANAGER, code(2, &MANAGER)), (QUOTER, vec![0x5f, 0x54, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3, 0x55]), ([0x44; 20], vec![0x5f, 0x5f, 0x55, 0x00])] {
                w.contracts.insert(a, (Account { nonce: 1, ..Account::default() }, [(n(2), n(22))].into(), code));
            }
            let (chain, heads) = (Arc::new(Mutex::new(Chain { newest_only: newest, ..Chain::default() })), Arc::new(Heads::default()));
            let receipts = Receipts::of_sessions(1);
            let touched = Touched::with(receipts.clone(), vec![likeness(&code(1, &V3)), likeness(&code(2, &MANAGER))]);
            let mut of = Node { touched: Some(touched.clone()), keep: 64, ..Arc::into_inner(node(vec![serve(chain.clone())], heads.clone(), vec![])).unwrap() };
            of.wholes = (!whole.is_empty() || inside).then(|| {
                let taker = quick(heads.clone(), vec![(of.fars[0].clone(), Arc::new(Mutex::new(Manners::new(PURSE.0 * 25.0))))], 10_000);
                let pool = |a: &Address| pools.iter().find(|m| m.d.holder == *a).map(|m| m.d.clone());
                Arc::new(Wholes::new(heads.clone(), Some(taker), whole.iter().map(|a| (*a, String::new(), pool(a))).collect(), inside.then(|| pools[2].d.id).into_iter().collect(), of.keep))
            });
            let node = Arc::new(of);
            let mut f = follower(node.clone(), vec![V3, PANCAKE, MANAGER, QUOTER]);
            (f.list_text, f.manager, f.tokens, f.light) = (list.join("\n"), MANAGER, tokens, Some(Light::new(touched.clone())));
            (f.turns.by_root, f.turns.sides[0].newest) = (newest, newest);
            let mut b = Base { chain, heads, receipts, touched, node, f, w, pools, dice: Dice(88172645463325252), said: vec![] };
            // until all is held, the pools' windows too
            let t = Instant::now();
            loop {
                b.block(&[], &[]);
                b.view();
                if b.f.whole(&b.newest()) && !b.lacks() {
                    return b;
                }
                assert!(t.elapsed() < T, "{}", b.f.say());
            }
        }

        fn newest(&self) -> Arc<View> {
            self.node.newest().unwrap()
        }

        /// Whether the windows lack slots.
        fn lacks(&self) -> bool {
            !self.f.windows(&self.newest(), 1, &|_| true).is_empty()
        }

        /// What was asked for since that was last looked at.
        fn asked(&self) -> Vec<String> {
            std::mem::take(&mut self.chain.lock().unwrap().asked)
        }

        /// One block more, in which something was done to these pools, and this was said beside it.
        fn block(&mut self, to: &[usize], beside: &[Says]) -> Said {
            let b = self.unheard(to, beside);
            self.hears(&b);
            b
        }

        fn hears(&self, b: &Said) {
            self.heads.say(b.clone());
            self.touched.hear(b);
        }

        /// The same, and nobody told of it.
        fn unheard(&mut self, to: &[usize], beside: &[Says]) -> Said {
            let mut c = self.chain.lock().unwrap();
            let time = 1_797_000_000 + c.blocks.last().map_or(100, |b| b.0 + 1);
            to.iter().for_each(|i| self.pools[*i].act(&mut self.dice, time));
            for holder in [V3, PANCAKE, MANAGER] {
                self.w.contracts.get_mut(&holder).unwrap().1 = self.pools.iter().filter(|m| m.d.holder == holder).flat_map(|m| m.all.iter().map(|x| (*x.0, *x.1))).collect();
            }
            let said = self.pools.iter_mut().flat_map(|m| m.said.drain(..).collect::<Vec<_>>());
            self.said = vec![vec![([0x33; 20], vec![n(time)], vec![])], said.collect(), beside.to_vec()];
            self.w.receipts = receipts(&self.said);
            c.add(self.w.clone());
            Said { heard: shard_base::now_ns(), txs: (0..3).map(|i| [&time.to_be_bytes()[..], &[i]].concat()).collect(), ..c.signed() }
        }

        /// Its receipts, from somebody who has them. Whether they were wanted.
        fn give(&self, b: &Said) -> bool {
            self.receipts.give(&b.hash, &self.w.receipts)
        }

        /// Steps until there is a view of the newest block, which is as the world is.
        fn view(&mut self) -> Arc<View> {
            let v = self.view_anyhow();
            for (a, p) in &v.pieces {
                let truth = self.w.contracts.get(a);
                for (k, x) in p.slots() {
                    assert_eq!(x, truth.and_then(|t| t.1.get(&k)).copied().unwrap_or_default(), "slot {} of {} in block {}: {}", hex(&k), hex(a), v.number(), self.f.say());
                }
            }
            v
        }

        /// What a view of the newest block says of the slots that a contract has, and of some that it has not, is what is there, or nothing. How many it
        /// does not know.
        fn unknown(&self, v: &View, a: &Address) -> usize {
            let is = &self.w.contracts[a].1;
            let not = |k: &Word| {
                let told = v.slot(a, k);
                assert!(told.is_none_or(|x| x == is.get(k).copied().unwrap_or_default()), "slot {} of {} in block {}", hex(k), hex(a), v.number());
                told.is_none()
            };
            is.keys().copied().chain((0..20).map(|i| n(1000 + i))).filter(not).count()
        }

        /// What is open of the contracts that are held whole is asked for until nothing is. (A far side whose answer did not come in time is left alone for
        /// a while: a walk then ends with nothing done.)
        fn walk(&self) {
            let (w, t) = (self.node.wholes.as_ref().unwrap(), Instant::now());
            while (0..2).any(|k| w.walk(k, &GO).is_some_and(|end| end != End::Whole)) {
                assert!(t.elapsed() < T, "{:?}", w.json(true));
            }
        }

        fn view_anyhow(&mut self) -> Arc<View> {
            let (t, number) = (Instant::now(), self.heads.newest().unwrap().0);
            while self.node.newest().is_none_or(|v| v.number() != number || self.heads.dead(number, &v.hash())) {
                assert!(t.elapsed() < T, "{}", self.f.say());
                self.f.step();
            }
            self.newest()
        }
    }

    fn names(asked: &[String], a: &Address) -> bool {
        asked.iter().any(|c| c.starts_with("eth_getProof") && c.contains(&hex(a)))
    }

    /// Hundreds of blocks in which this or that is done to the pools, or nothing; the receipts of them at once, late, or never. Every
    /// view is as the chain is. After a block that touched nothing nobody is asked for anything, though the one contract of all v4 pools
    /// changed with each; and of one that touched a pool nobody is asked for another's contract.
    #[test]
    fn where_nothing_moved_nobody_is_asked_and_every_view_is_true() {
        for (newest, blocks) in [(false, 400), (true, 150)] {
            let mut b = Base::new(newest);
            let holders = [V3, PANCAKE, MANAGER, MANAGER, MANAGER];
            let (mut quiet, mut calls, mut whole) = (0, 0, 0);
            for i in 0..blocks {
                let to: Vec<usize> = (0..5).filter(|k| b.dice.below(if *k == 4 { 2 } else { 12 }) == 0).collect();
                let (lacks, still) = (b.lacks(), to.iter().all(|k| *k == 4));
                b.asked();
                let said = b.block(&to, &[]);
                let wanted = b.receipts.waits(&said.hash);
                assert!(!still || !wanted, "{to:?}: the bloom rules it out");
                let late = match b.dice.below(6) {
                    0 => {
                        b.receipts.none(&said.hash);
                        None
                    }
                    1 => {
                        let (rec, list) = (b.receipts.clone(), b.w.receipts.clone());
                        Some(std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_millis(5));
                            rec.give(&said.hash, &list);
                        }))
                    }
                    _ => {
                        assert_eq!(b.give(&said), wanted, "nobody asks for the receipts of a block that touched nothing");
                        None
                    }
                };
                let v = b.view();
                late.into_iter().for_each(|t| t.join().unwrap());
                let asked = b.asked();
                if still && !lacks {
                    assert!(asked.is_empty() && v.since.len() == 4 && v.proved(&QUOTER) < v.number(), "{i}: {asked:?}");
                    quiet += 1;
                } else if !lacks {
                    for a in [V3, PANCAKE, MANAGER, QUOTER].iter().filter(|a| !to.iter().any(|k| holders[*k] == **a)) {
                        assert!(!names(&asked, a) && v.since.contains_key(a), "{i} {to:?}: {asked:?}");
                    }
                }
                (calls, whole) = (calls + asked.len(), whole + 5);
            }
            let t = b.touched.told();
            assert!(quiet > blocks / 3 && t.carried >= quiet as u64 && t.unsaid == 0, "{quiet} of {blocks}: {t:?}");
            assert!(calls * 3 < whole, "{calls} calls, and it would have been {whole}");
        }
    }

    /// Pools that are held whole beside views for which nobody is asked but for what the logs say was written: whatever is done to them, near the
    /// price or far from it, every slot is proved with the view of its block, and nobody is asked for anything for the copies' sake. Where the
    /// receipts do not come, or a log does not say what was written, a walk shows the rest.
    #[test]
    fn a_pool_that_is_held_whole_goes_with_the_views_by_what_its_logs_say_it_wrote() {
        for newest in [false, true] {
            let mut b = Base::with(newest, &[V3, PANCAKE]);
            // (nothing is proved again only because a while has passed)
            b.f.light.as_mut().unwrap().again = Again { contracts: Duration::from_secs(3600), slots: Duration::from_secs(3600), ..AGAIN };
            // (its ticks from 4000 on are in a word of the bitmap that no window has while the price is where it is)
            b.pools[0].range(9, 4000, 6000, true);
            let said = b.block(&[], &[]);
            b.give(&said);
            b.view();
            let w = b.node.wholes.clone().unwrap();
            assert!(w.first(0, &GO) && w.first(1, &GO));
            b.block(&[], &[]);
            let v = b.view();
            // (one may have been taken as it was before the newest block, and with that something was written)
            b.walk();
            assert_eq!([V3, PANCAKE].map(|a| b.unknown(&v, &a)), [0, 0], "{:?}", w.json(true));
            let more = keccak256(b"IncreaseObservationCardinalityNext(uint16,uint16)");
            let (mut still, mut told, mut open) = (0, 0, 0);
            for i in 0..160 {
                let to: Vec<usize> = (0..5).filter(|_| b.dice.below(6) == 0).collect();
                let lacks = b.lacks();
                b.asked();
                match i {
                    100 => b.pools[0].swap(9, 5000, true),
                    110 => b.pools[0].swap(9, 7, false),
                    _ => {}
                }
                let said = b.block(if [100, 110].contains(&i) { &[] } else { &to }, &[]);
                let known = b.dice.below(12) > 0 || [100, 110].contains(&i);
                if known {
                    b.give(&said);
                } else {
                    b.receipts.none(&said.hash);
                }
                let of = |a: Address| b.said[1].iter().any(|l| l.0 == a);
                let quiet = !lacks && ![V3, PANCAKE, MANAGER].iter().any(|a| of(*a));
                let sure = known && !b.said[1].iter().any(|l| l.1[0] == more);
                let v = b.view();
                assert!(!quiet || b.asked().is_empty());
                let not = b.unknown(&v, &V3) + b.unknown(&v, &PANCAKE);
                assert!(not == 0 || !sure, "{i}: {not} slots are not known after {:?}: {:?}", b.said[1], w.json(true));
                (still, told) = (still + quiet as u32, told + (sure && !quiet) as u32);
                if not > 0 {
                    open += 1;
                    b.walk();
                    assert_eq!([V3, PANCAKE].map(|a| b.unknown(&v, &a)), [0, 0], "{i}: {:?}", w.json(true));
                }
            }
            assert!(still > 25 && told > 50 && open > 0 && open < 30, "{still} {told} {open}: {:?}", w.json(true));
            assert_eq!(b.touched.told().unsaid, 0);
        }
    }

    /// The bloom says of a pool that it may have been touched, and it was not: who makes the views waits for the block's receipts for as
    /// long as they usually take, and asks nobody.
    #[test]
    fn a_pool_that_is_in_a_blocks_bloom_by_chance_costs_no_question() {
        let mut b = Base::new(false);
        let (mut bloom, mut topics) = ([0; 256], Vec::new());
        while !Mark::of(&V3).is_in(&bloom) {
            topics.push(n(1 << 32 | topics.len() as u64));
            Mark::of(topics.last().unwrap()).set(&mut bloom);
        }
        let beside: Vec<Says> = topics.chunks(4).map(|t| ([0x33; 20], t.to_vec(), vec![])).collect();
        b.receipts.usually(250.0);
        b.asked();
        let said = b.block(&[], &beside);
        assert!(b.receipts.waits(&said.hash));
        for _ in 0..3 {
            assert!(!b.f.step() && b.newest().number() < said.number);
        }
        assert!(b.give(&said));
        assert_eq!((b.view().number(), b.asked(), b.touched.told().by_chance), (said.number, vec![], 1));
        // and where they do not come at all, all of that pool is asked for, and of the others that are in the bloom
        b.block(&[], &beside);
        let t = Instant::now();
        b.view();
        let (asked, waited) = (b.asked(), t.elapsed());
        for a in [V3, PANCAKE] {
            assert_eq!(names(&asked, &a), Mark::of(&a).is_in(&bloom), "{asked:?}");
        }
        assert!(!names(&asked, &QUOTER) && (Duration::from_millis(200)..Duration::from_millis(1500)).contains(&waited), "{waited:?}: {asked:?}");
        // (they come when they are not waited for any more, and before somebody has his turn to be asked: what was found without them does not stand)
        let said = Said { heard: shard_base::now_ns() - 1_000_000_000, ..b.unheard(&[], &beside) };
        b.hears(&said);
        let v = b.newest();
        assert!((0..3).all(|_| b.f.carry(&v).is_none() && b.f.light.as_ref().unwrap().moves == Some((v.round, said.hash, false))));
        assert!(b.give(&said));
        assert_eq!((b.f.carry(&v), b.newest().number(), b.asked()), (Some(true), said.number, vec![]));
    }

    /// A slot that changed though no log said so: the views have it as it was until it is proved again, which each is after a while.
    /// Then it is known, and the pool it is of is asked for with each view.
    #[test]
    fn what_changed_without_a_word_is_found_and_that_pool_is_believed_no_more() {
        for (pool, holder) in [(3, MANAGER), (0, V3)] {
            let mut b = Base::new(false);
            b.f.light.as_mut().unwrap().again = Again { contracts: Duration::from_millis(100), slots: Duration::from_millis(100), pace: f64::INFINITY, most: 8, mark: Duration::from_millis(5) };
            let slot = b.pools[pool].d.words[1];
            b.pools[pool].all.insert(slot, n(5));
            b.block(&[], &[]);
            assert_ne!(b.view_anyhow().slot(&holder, &slot), Some(n(5)));
            let t = Instant::now();
            while b.touched.told().unsaid == 0 {
                assert!(t.elapsed() < T, "{}", b.f.say());
                b.block(&[4], &[]);
                b.view_anyhow();
                std::thread::sleep(Duration::from_millis(3));
            }
            assert_eq!(b.newest().slot(&holder, &slot), Some(n(5)));
            for i in 0..5 {
                b.pools[pool].all.insert(slot, n(6 + i));
                b.asked();
                b.block(&[4], &[]);
                assert!(b.view().slot(&holder, &slot) == Some(n(6 + i)) && names(&b.asked(), &holder));
            }
            let t = b.touched.told();
            assert!(t.unsaid == 1 && t.checked > 0, "{t:?}");
        }
    }

    /// (Found by a review: the list has a v4 pool whose hooks set its fee under the fee that it had when the list was made.) No log says that they set
    /// it: so the word with it is asked for each time, for no pool without hooks has that id.
    #[test]
    fn the_first_word_of_a_v4_pool_that_may_have_hooks_is_asked_for_with_each_view() {
        let mut b = Base::new(false);
        let id = v4_id(&[0xaa; 20], &[0xbb; 20], 0x80_0000, 10, &[0x99; 20]);
        let text = format!("{}\nv4:0x{}=v4-A-B-500-k{}", b.f.list_text, hex(&id), hex(&id[..4]));
        let v = b.newest();
        let pools = Pools::of_list(&text, MANAGER, &b.f.tokens, &|a| v.code(a).map(|c| c.to_vec()));
        let words = pools.defs.last().filter(|d| d.id == id && d.fee == 500).unwrap().words;
        let mut first = b.pools[2].all[&b.pools[2].d.words[0]];
        // (it is held in the words of the one that is on no list)
        b.pools[4].all.extend([(words[0], first), (words[1], n(1)), (words[2], n(1)), (words[3], n(7))]);
        let pools = Arc::new((pools, b.f.tokens.clone()));
        b.touched.watch(pools.clone(), &|a| v.code(a));
        *b.node.pools.write().unwrap() = Some(pools);
        b.f.list_text = text;
        let t = Instant::now();
        while {
            b.block(&[], &[]);
            b.view();
            b.lacks() || b.newest().slot(&MANAGER, &words[0]) != Some(first)
        } {
            assert!(t.elapsed() < T, "{}", b.f.say());
        }
        for fee in 1..5 {
            first[4] = fee;
            b.pools[4].all.insert(words[0], first);
            b.asked();
            b.block(&[], &[]);
            assert_eq!(b.view().slot(&MANAGER, &words[0]), Some(first));
            let asked = b.asked();
            assert!(names(&asked, &MANAGER) && !names(&asked, &V3) && asked.iter().filter(|c| c.contains(&hex(&words[0]))).all(|c| !c.contains(&hex(&words[1]))), "{asked:?}");
        }
        assert_eq!(b.touched.told().unsaid, 0);
    }

    /// (Found by a review: a slot that was let go and proved again by one question was taken for one that had changed without a word in the logs. Its pool
    /// was asked for with each view from then on, and the slot was not let go any more.) What is let go is not proved again; and if somebody wants
    /// it at that very moment it is held anew, and that is no change.
    #[test]
    fn what_is_let_go_is_not_taken_for_something_that_changed() {
        let ms = Duration::from_millis;
        for wanted in [false, true] {
            let mut b = Base::new(false);
            // (each view is noted, however soon it comes after the one before)
            b.f.light.as_mut().unwrap().again = Again { contracts: Duration::from_secs(3600), slots: ms(100), pace: f64::INFINITY, most: 1000, mark: Duration::ZERO };
            // (a word of the window of a pool, so it is asked for again later)
            let slot = b.pools[3].d.words[1];
            for _ in 0..3 {
                b.block(&[], &[]);
                b.view();
                std::thread::sleep(ms(250));
                b.f.less.entry(MANAGER).or_default().insert(slot);
                if wanted {
                    b.node.wanted.lock().unwrap().entry(MANAGER).or_default().insert(slot);
                }
                b.asked();
                b.block(&[], &[]);
                let v = b.view();
                assert_eq!((names(&b.asked(), &MANAGER), v.pieces[&MANAGER].follows(&slot)), (true, wanted));
                let t = Instant::now();
                while b.lacks() {
                    assert!(t.elapsed() < T, "{}", b.f.say());
                    b.block(&[], &[]);
                    b.view();
                }
            }
            let t = b.touched.told();
            assert!(t.unsaid == 0 && t.checked > 0, "{wanted}: {t:?}");
        }
    }

    /// (Found by a review: thousands of proofs were asked for, more than anybody gives in one answer, and there was no view until the block was
    /// forgotten.) Whoever likes has a v3 pool say thousands of times that somebody was paid nothing, for what he never had. Then what is
    /// held of the pool is asked for, and no more; and what a swap beside that left is told as ever.
    #[test]
    fn a_pool_that_is_made_to_log_thousands_of_things_is_asked_for_by_what_is_held_of_it() {
        let name = keccak256(b"Collect(address,address,int24,int24,uint128,uint128)");
        let int = |x: i32| crate::uni::int_word(x as i64);
        let paid = |many: i32| -> Vec<Says> { (0..many).map(|i| (V3, vec![name, [0x66; 32], int(-10 * (i + 1)), int(10 * (i + 1))], [[0x66; 32], [0; 32], [0; 32]].concat())).collect() };
        for many in [3, 300, 4000] {
            let mut b = Base::new(false);
            let held = b.newest().pieces[&V3].len();
            let to = b.pools[0].tick + 1;
            b.pools[0].swap(9, to, true);
            b.asked();
            let said = b.block(&[], &paid(many));
            assert!(b.give(&said));
            let pending = rpc::reply("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"shard_pools\",\"params\":[\"pending\"]}", &*b.node);
            assert!(pending.contains(&format!("\"tick\":{to},")) && pending.contains(&format!("\"swapped\":{}}}", said.number)), "{pending}");
            b.view();
            let of: Vec<String> = b.asked().into_iter().filter(|c| c.starts_with("eth_getProof") && c.contains(&hex(&V3))).collect();
            let slots: usize = of.iter().map(|c| c.matches("\"0x").count() - 2).sum();
            // (five words of each position that is named, where they are few; or the words that are held)
            assert!(if many == 3 { slots < 30 } else { slots <= held + 8 }, "{many}: {slots} of {held}");
            let t = b.touched.told();
            assert_eq!((t.touched, t.unsaid), (1, 0));
        }
    }

    /// Thousands of slots that are held one by one are not proved again as often as a few: so many in a second and no more.
    #[test]
    fn the_more_slots_are_held_one_by_one_the_longer_each_waits_to_be_proved_again() {
        let v = Base::new(false).newest();
        let many = v.pieces[&MANAGER].len() as f64;
        for (pace, secs) in [(many, 300.0), (many / 1200.0, 1200.0)] {
            assert!((Again { pace, ..AGAIN }.slots(&v).as_secs_f64() - secs).abs() < 1e-3);
        }
    }

    /// What the door asked for may be any contract, and is asked for with each view; money that was sent to a contract that nobody is asked
    /// for is told as it is; the chain turns, and the views are of the branch that is the chain's.
    #[test]
    fn of_what_is_not_known_the_far_side_is_asked_as_ever() {
        let mut b = Base::new(false);
        let ask = |b: &Base, method: &str, params: String| rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{method}\",\"params\":[{params}]}}"), &*b.node);
        b.w.contracts.get_mut(&V3).unwrap().0.balance = vec![77];
        b.block(&[], &[]);
        assert!(b.view().since.contains_key(&V3));
        assert!(ask(&b, "eth_getBalance", format!("\"0x{}\"", hex(&V3))).contains("\"result\":\"0x4d\""));
        assert!(ask(&b, "eth_getStorageAt", format!("\"0x{}\",\"0x2\"", "44".repeat(20))).contains(&hex(&n(22))));
        let t = Instant::now();
        while !b.newest().pieces.contains_key(&[0x44; 20]) {
            assert!(t.elapsed() < T, "{}", b.f.say());
            b.block(&[], &[]);
            b.view();
        }
        for i in 0..5 {
            b.w.contracts.get_mut(&[0x44; 20]).unwrap().1.insert(n(2), n(30 + i));
            b.asked();
            b.block(&[4], &[]);
            let (v, asked) = (b.view(), b.asked());
            assert!(v.slot(&[0x44; 20], &n(2)) == Some(n(30 + i)) && names(&asked, &[0x44; 20]) && !names(&asked, &V3), "{asked:?}");
        }
        // another block at the height of the last one, in which something else was done to a pool. (Who asks what was logged in the one
        // that it came in the place of, by its hash, is not told what was logged in this one: also while its view is still there)
        for _ in 0..3 {
            let last = b.newest().hash();
            let logs = |b: &Base, hash: &Word| ask(b, "eth_getLogs", format!("{{\"blockHash\":{},\"address\":\"0x{}\"}}", data(hash), hex(&PANCAKE)));
            assert!(logs(&b, &last).contains("\"result\":["), "{}", logs(&b, &last));
            b.chain.lock().unwrap().blocks.pop();
            for k in [1, 2] {
                let to = b.pools[k].tick + 1;
                b.pools[k].swap(9, to, true);
            }
            let said = b.block(&[1], &[]);
            b.give(&said);
            assert!(b.node.view(Some(&format!("0x{}", hex(&last)))).is_ok() && logs(&b, &last).contains("-32601"), "{}", logs(&b, &last));
            assert_eq!(b.view().hash(), said.hash);
            assert!(logs(&b, &last).contains("-32601") && logs(&b, &said.hash).contains(&hex(&said.hash)));
        }
        assert_eq!(b.touched.told().unsaid, 0);
    }

    /// (Found by a review: after a call that named no sender every view of the next minute cost a question, for the address of noughts.) One who is named may
    /// send something or be sent something at any time, and is asked for with each view.
    #[test]
    fn a_call_that_names_no_sender_makes_no_view_cost_a_question() {
        let mut b = Base::new(false);
        for (from, who, free) in [(String::new(), [0; 20], true), (format!("\"from\":\"0x{}\",", "66".repeat(20)), [0x66; 20], false)] {
            let call = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_call\",\"params\":[{{{from}\"to\":\"0x{}\"}},\"latest\"]}}", hex(&QUOTER));
            assert!(rpc::reply(&call, &*b.node).contains("\"result\""));
            let t = Instant::now();
            while !b.newest().pieces.contains_key(&who) {
                assert!(t.elapsed() < T, "{}", b.f.say());
                b.block(&[], &[]);
                b.view();
            }
            b.asked();
            for _ in 0..5 {
                b.block(&[], &[]);
                b.view();
                let asked = b.asked();
                assert!(asked.is_empty() == free && !names(&asked, &[0; 20]) && names(&asked, &who) != free, "{from}: {asked:?}");
            }
        }
    }

    /// What only the door asked for goes when nobody has asked for it for a while, and what nobody gives any more goes as well. No view waits for that until a
    /// block touches something else, or until something is to be proved again.
    #[test]
    fn a_view_from_which_something_goes_is_made_though_all_else_is_as_it_was() {
        let mut b = Base::new(false);
        let (other, all) = ([0x44; 20], [V3, PANCAKE, MANAGER, QUOTER]);
        let get = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_getStorageAt\",\"params\":[\"0x{}\",\"0x2\"]}}", hex(&other));
        assert!(rpc::reply(&get, &*b.node).contains(&hex(&n(22))));
        let t = Instant::now();
        while !b.newest().pieces.contains_key(&other) || b.lacks() {
            assert!(t.elapsed() < T, "{}", b.f.say());
            b.block(&[], &[]);
            b.view();
        }
        b.f.forget = Duration::from_millis(50);
        std::thread::sleep(2 * b.f.forget);
        b.f.light.as_mut().unwrap().hold = None;
        for (goes, asks) in [(true, 1), (false, 0)] {
            b.asked();
            b.block(&[], &[]);
            let (v, asked) = (b.view(), b.asked());
            assert!(v.pieces.keys().eq(all.iter().collect::<BTreeSet<_>>()) && !names(&asked, &other), "{goes}: {asked:?}");
            assert_eq!(all.iter().filter(|a| names(&asked, a)).count(), asks, "{goes}: {asked:?}");
        }
        // the only one there is does not prove a pool any more that a block touched: the views go on without it, and the rest is proved as before
        b.chain.lock().unwrap().bad = Some((PANCAKE, false));
        // (it is asked for a few times, and beside something that is given: so it is known that it is for that pool alone)
        let said = b.block(&[1], &[]);
        b.give(&said);
        let v = b.view();
        assert!(!v.pieces.contains_key(&PANCAKE) && v.pieces.len() == 3 && !b.f.whole(&v));
        let of = b.asked().iter().filter(|c| c.starts_with("eth_getProof") && c.contains(&hex(&PANCAKE))).count();
        assert!(of <= 12, "{of}: {}", b.f.say());
        assert!(b.f.light.as_ref().unwrap().hold.is_none() && b.touched.told().unsaid == 0);
    }

    /// (Found by a review: while nobody gave receipts each block that touched a pool in the manager that is held whole cost all of its slots, thousands of them,
    /// with nearly every view.) Then such a pool goes by its window, as the others do; and so does one of which something changed without a log.
    #[test]
    fn a_pool_in_the_manager_is_held_whole_only_while_its_logs_are_known() {
        let mut b = Base::made(false, &[], true);
        let is = |b: &Base, what: &str| b.node.whole_json(true).unwrap().contains(&format!("\"is\":\"{what}\""));
        let has = |b: &Base| b.newest().pieces[&MANAGER].len();
        // one block that does something to it: how many slots of the manager were asked for until the view of it
        let does = |b: &mut Base, given: bool| {
            let said = loop {
                b.asked();
                let said = b.block(&[2], &[]);
                // (what is done to it may be nothing at all: such a block has no logs, and nobody's receipts are wanted)
                if !b.said[1].is_empty() {
                    break said;
                }
                b.view();
            };
            if given {
                assert!(b.give(&said));
            } else {
                b.receipts.none(&said.hash);
            }
            b.view();
            let of = |c: &String| c.starts_with("eth_getProof") && c.contains(&hex(&MANAGER));
            b.asked().iter().filter(|c| of(c)).map(|c| c.matches("\"0x").count() - 2).sum::<usize>()
        };
        let few = has(&b);
        assert!(few < 100 && is(&b, "waits"), "nobody gave any yet: {few}");
        for _ in 0..2 {
            // somebody gives them
            let t = Instant::now();
            while !is(&b, "whole") {
                assert!(t.elapsed() < T, "{}", b.f.say());
                does(&mut b, true);
            }
            assert!(has(&b) > 690);
            for _ in 0..5 {
                assert!(does(&mut b, true) < 60);
            }
            // one block without them is no reason: all that may have changed is asked for, once. (What was done to it may have put a tick in use, whose
            // words come with the next view: then it is one that is being taken for a moment)
            let (all, next) = (does(&mut b, false), does(&mut b, true));
            assert!(all > 690 && next < 60 && !is(&b, "waits"), "{all} and then {next}");
            // and nobody does any more: soon it is held no more, though nothing else is let go within so short a time. (That is looked at once in a while:
            // here with each view)
            let t = Instant::now();
            while has(&b) > 100 {
                assert!(t.elapsed() < T, "{}", b.f.say());
                b.f.swept = Instant::now().checked_sub(b.f.left).unwrap();
                does(&mut b, false);
            }
            assert!(is(&b, "waits") && does(&mut b, false) < 100);
        }
        // its logs do not say all: it is found out when the slot is proved again
        while !is(&b, "whole") {
            does(&mut b, true);
        }
        b.f.light.as_mut().unwrap().again = Again { contracts: Duration::from_secs(3600), slots: Duration::from_millis(100), pace: f64::INFINITY, most: 1000, mark: Duration::from_millis(5) };
        let slot = b.pools[2].d.tick_words(900).nth(1).unwrap();
        assert!(b.newest().slot(&MANAGER, &slot).is_some_and(|x| x != n(5)));
        b.pools[2].all.insert(slot, n(5));
        let t = Instant::now();
        while b.touched.told().unsaid == 0 || has(&b) > 100 {
            assert!(t.elapsed() < T, "{}", b.f.say());
            b.f.swept = Instant::now().checked_sub(b.f.left).unwrap();
            let said = b.block(&[3], &[]);
            b.give(&said);
            b.view_anyhow();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(b.receipts.gives() && is(&b, "waits") && b.touched.told().unsaid == 1);
        assert!((0..10).all(|_| does(&mut b, true) < 100) && is(&b, "waits"));
    }

    /// Nobody gave a block's receipts in time, and a view stands behind it: they are asked for again at once, and the far side is asked for what they say, and not
    /// for all that the block may have touched, which is thousands of slots where a pool is held whole. (If they do not come then either, it is.)
    #[test]
    fn what_a_view_stands_behind_is_waited_for_once_more_before_all_is_asked_for() {
        let mut b = Base::made(false, &[], true);
        let t = Instant::now();
        while !b.node.whole_json(true).unwrap().contains("\"is\":\"whole\"") {
            assert!(t.elapsed() < T, "{}", b.f.say());
            let said = b.block(&[2], &[]);
            b.give(&said);
            b.view();
        }
        for comes in [true, false, true] {
            // (what is done to the pool may be nothing at all: such a block has no logs, and nobody's receipts are wanted)
            let said = loop {
                b.asked();
                let said = b.block(&[2], &[]);
                if !b.said[1].is_empty() {
                    break said;
                }
                b.view();
            };
            // (who gives them may be slow to wake)
            b.receipts.usually(if comes { 5000.0 } else { 300.0 });
            b.receipts.none(&said.hash);
            assert!(!b.receipts.waits(&said.hash));
            let (receipts, list) = (b.receipts.clone(), b.w.receipts.clone());
            // (nobody takes them who does not want them, and only one who stands behind the block does)
            let given = comes.then(|| {
                std::thread::spawn(move || {
                    let t = Instant::now();
                    while !receipts.give(&said.hash, &list) {
                        assert!(t.elapsed() < T, "nobody wants them");
                        std::thread::sleep(Duration::from_millis(1));
                    }
                })
            });
            b.view();
            given.into_iter().for_each(|t| t.join().unwrap());
            let of = |c: &String| c.starts_with("eth_getProof") && c.contains(&hex(&MANAGER));
            let all = b.asked().iter().filter(|c| of(c)).map(|c| c.matches("\"0x").count() - 2).sum::<usize>();
            assert!(if comes { all < 60 } else { all > 690 }, "{comes}: {all} slots were asked for");
        }
        // (asked for again and again, and in vain each time: that is not waited for for ever)
        let said = loop {
            let said = b.block(&[2], &[]);
            if !b.said[1].is_empty() {
                break said;
            }
            b.view();
        };
        b.receipts.none(&said.hash);
        let (v, t) = (b.newest(), Instant::now());
        while b.f.carry(&v) == Some(false) {
            b.receipts.none(&said.hash);
        }
        assert!(b.newest().number() < said.number && (WAITS..WAITS * 5).contains(&t.elapsed()), "{:?}", t.elapsed());
        // (but asked for all the same; and waited for again when a question has ended)
        assert!(b.f.carry(&v).is_none() && b.receipts.of(&said.hash) == Got::Waits);
        b.receipts.none(&said.hash);
        b.f.light.as_mut().unwrap().waits = None;
        assert_eq!(b.f.carry(&v), Some(false));
        // (and where many blocks lack theirs none of these is asked for again)
        for (many, again) in [(ONCE_MORE, true), (ONCE_MORE + 1, false)] {
            b.view();
            let (v, mut blocks) = (b.newest(), Vec::new());
            while blocks.len() < many {
                let said = b.block(&[2], &[]);
                if !b.said[1].is_empty() {
                    b.receipts.none(&said.hash);
                    blocks.push(said.hash);
                }
            }
            assert_eq!(b.touched.wait(&v.hash(), &blocks[many - 1], Duration::from_millis(1), true), again);
            assert!(blocks.iter().all(|h| (b.receipts.of(h) == Got::Waits) == again && !b.receipts.waits(h)), "{many}");
            assert!(!b.touched.wait(&v.hash(), &blocks[many - 1], Duration::from_millis(1), false), "nobody is asked for the first time");
        }
        assert_eq!(b.touched.told().unsaid, 0);
    }

    /// The views are late, and each slot of a pool that is held whole in the manager would have to be asked for: a block between may have touched it and nobody gives
    /// the receipts, or it logged more than is followed. Then the far side is asked for its window alone; and for the rest, some of it with each view, when they have
    /// been on time for a while. Where no more than a few of its slots would be asked for nothing goes.
    #[test]
    fn a_view_that_is_late_is_made_without_the_far_ticks_of_a_pool_that_is_held_whole() {
        let mut b = Base::made(false, &[], true);
        let is = |b: &Base, what: &str| b.node.whole_json(true).unwrap().contains(&format!("\"is\":\"{what}\""));
        let has = |b: &Base| b.newest().pieces[&MANAGER].len();
        // (how many slots far from its price would be asked for beside what the next view needs)
        let far = |b: &Base| {
            let v = b.newest();
            let near = b.pools[2].d.window(&|k| v.slot(&MANAGER, k), b.node.window);
            b.f.more(0, Some(&v)).remove(&MANAGER).map_or(0, |s| s.iter().filter(|k| !near.contains(k)).count())
        };
        let gift: Says = (MANAGER, vec![keccak256(b"Donate(bytes32,address,uint256,uint256)"), b.pools[2].d.id, [0x66; 32]], vec![0; 64]);
        // to which pool something is done, whether the receipts come, how many gifts of nothing are beside it; and whether the far ticks go
        for (pool, known, gifts, goes) in [(2, true, 0, false), (0, false, 0, false), (2, false, 0, true), (2, true, 1001, true), (2, false, 0, true)] {
            let (case, t) = (format!("{pool} {known} {gifts}"), Instant::now());
            while !is(&b, "whole") {
                assert!(t.elapsed() < T, "{case}: {}", b.f.say());
                let said = b.block(&[2], &[]);
                b.give(&said);
                b.view();
            }
            assert!(has(&b) > 690);
            // (what is done to a pool may be nothing at all: such a block has no logs)
            let said = loop {
                let said = Said { heard: shard_base::now_ns() - 2 * whole::STUCK.as_nanos() as u64, ..b.unheard(&[pool], &vec![gift.clone(); gifts]) };
                if gifts > 0 || !b.said[1].is_empty() {
                    break said;
                }
                b.hears(&said);
                b.view();
            };
            b.asked();
            b.hears(&said);
            if known {
                assert!(b.give(&said));
            } else {
                b.receipts.none(&said.hash);
            }
            b.view();
            let of = |c: &String| c.starts_with("eth_getProof") && c.contains(&hex(&MANAGER));
            let all = b.asked().iter().filter(|c| of(c)).map(|c| c.matches("\"0x").count() - 2).sum::<usize>();
            assert!((all > 0) == (pool == 2) && all < 100, "{case}: {all} slots were asked for");
            assert!(if goes { has(&b) < 100 } else { has(&b) > 690 }, "{case}: {} are held", has(&b));
            assert!(b.f.brought.keys().all(|(a, k)| b.newest().pieces[a].follows(k)), "{case}: what went is not let go again");
            if goes {
                // (late until something else is said, however slow the machine is)
                b.node.late.store(u64::MAX, Relaxed);
                assert!(is(&b, "waits") && far(&b) == 0, "{case}: {}", far(&b));
                b.node.late.store(0, Relaxed);
                assert!(is(&b, "taking") && far(&b) >= 50, "{case}: {}", far(&b));
            }
        }
        assert_eq!(b.touched.told().unsaid, 0);
    }

    /// Money that is sent to a contract is in no log. So of each contract it is asked again what it has when a while has passed, also of the one
    /// that has all the v4 pools, whose slots are proved again one by one and each much later: what a call reads of it is no older than that.
    #[test]
    fn what_a_contract_has_of_the_chains_coin_is_proved_again_after_a_while_whatever_it_is() {
        let mut b = Base::new(false);
        let ms = Duration::from_millis;
        b.f.light.as_mut().unwrap().again = Again { contracts: ms(100), slots: Duration::from_secs(3600), pace: f64::INFINITY, most: 8, mark: ms(5) };
        for a in [V3, PANCAKE, MANAGER, QUOTER] {
            b.w.contracts.get_mut(&a).unwrap().0.balance = vec![77];
        }
        let t = Instant::now();
        while !b.newest().pieces.values().all(|p| p.account.balance == [77]) {
            assert!(t.elapsed() < Duration::from_secs(20), "{:?}", b.newest().pieces.values().map(|p| (hex(&p.address), p.account.balance.clone())).collect::<Vec<_>>());
            b.block(&[], &[]);
            b.view();
            std::thread::sleep(ms(3));
        }
        assert_eq!(b.touched.told().unsaid, 0);
    }

    /// A block did not come: what it did is not known, so all is asked for with the next view, and that is true. Once it is there, late,
    /// what is known goes on from it.
    #[test]
    fn after_a_block_that_did_not_come_all_is_asked_for_once() {
        let mut b = Base::new(false);
        let lost = b.unheard(&[0, 3], &[]);
        let list = b.w.receipts.clone();
        let next = b.block(&[], &[]);
        b.asked();
        let (v, asked) = (b.view(), b.asked());
        assert!([V3, PANCAKE, MANAGER, QUOTER].iter().all(|a| names(&asked, a)) && v.since.is_empty() && v.number() == next.number, "{asked:?}");
        // (it comes late; and a pool is touched in the block after)
        b.hears(&lost);
        assert!(b.receipts.give(&lost.hash, &list));
        let t = &b.touched;
        assert_eq!(t.logged(&V3, lost.number, next.number, &b.heads).map(|l| l.iter().map(|x| x.0).collect::<BTreeSet<_>>()), Some([lost.number].into()));
        while b.lacks() {
            b.block(&[], &[]);
            b.view();
        }
        b.asked();
        let said = b.block(&[1], &[]);
        b.give(&said);
        let (v, asked) = (b.view(), b.asked());
        assert!(!names(&asked, &V3) && !names(&asked, &MANAGER) && v.since.contains_key(&V3) && b.touched.told().unsaid == 0, "{asked:?}");
    }

    /// One that comes a moment after the block that follows it is waited for: what the two did is known then, and nobody is asked for
    /// more than that.
    #[test]
    fn a_block_that_comes_a_moment_late_costs_no_question() {
        let mut b = Base::new(false);
        for to in [&[][..], &[1]] {
            while b.lacks() {
                b.block(&[], &[]);
                b.view();
            }
            let (lost, first) = (b.unheard(&[], &[]), b.unheard(to, &[]));
            let list = b.w.receipts.clone();
            let last = b.unheard(&[], &[]);
            b.asked();
            // (only the heads are told: whoever makes the views finds out by himself that one more is there)
            b.heads.say(last.clone());
            let (heads, touched, receipts, later) = (b.heads.clone(), b.touched.clone(), b.receipts.clone(), first.clone());
            let word = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(40));
                heads.say(lost);
                heads.say(later.clone());
                touched.hear(&later);
                receipts.give(&later.hash, &list);
            });
            let (v, asked) = (b.view(), b.asked());
            word.join().unwrap();
            assert!(v.hash() == last.hash && !names(&asked, &V3) && !names(&asked, &MANAGER) && names(&asked, &PANCAKE) != to.is_empty(), "{to:?}: {asked:?}");
        }
        // and where three came at once, and the question is for the last of them, it is of what all three touched, and of nothing else
        while b.lacks() {
            b.block(&[], &[]);
            b.view();
        }
        let all: Vec<(Word, Vec<u8>)> = [&[0][..], &[1], &[]].iter().map(|to| {
            let said = b.unheard(to, &[]);
            b.heads.say(said.clone());
            (said.hash, b.w.receipts.clone())
        }).collect();
        b.asked();
        let (receipts, until) = (b.receipts.clone(), Instant::now() + Duration::from_secs(2));
        let word = std::thread::spawn(move || {
            let mut given = 0;
            while given < 2 && Instant::now() < until {
                given += all.iter().filter(|x| receipts.give(&x.0, &x.1)).count();
                std::thread::sleep(Duration::from_millis(1));
            }
            given
        });
        let (v, asked) = (b.view(), b.asked());
        assert_eq!((v.number(), word.join().unwrap()), (b.heads.newest().unwrap().0, 2));
        assert_eq!([V3, PANCAKE, MANAGER, QUOTER].map(|a| names(&asked, &a)), [true, true, false, false], "{asked:?}");
    }

    /// The logs of the list's pools in the last blocks are told by their receipts, whole and in their places; and where one of these is
    /// not here nothing is told as if it were all.
    #[test]
    fn what_the_pools_logged_is_told_by_the_receipts_that_were_signed() {
        let mut b = Base::new(false);
        let blocks: Vec<(Said, Vec<Vec<Says>>)> = [&[0, 2][..], &[], &[1, 3, 4], &[0]].iter().map(|to| {
            for p in b.pools.iter_mut().enumerate().filter(|p| to.contains(&p.0)).map(|p| p.1) {
                p.swap(9, p.tick + 1, true);
            }
            let said = b.block(&[], &[]);
            b.give(&said);
            b.view();
            (said, b.said.clone())
        }).collect();
        let ask = |b: &Base, filter: String| rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_getLogs\",\"params\":[{{{filter}}}]}}"), &*b.node);
        let (first, last) = (blocks[0].0.number, blocks[3].0.number);
        let all = |is: &dyn Fn(&Says) -> bool| -> Vec<String> {
            let mut out = Vec::new();
            for (said, txs) in &blocks {
                for (place, (i, l)) in txs.iter().enumerate().flat_map(|(i, t)| t.iter().map(move |l| (i, l))).enumerate().filter(|x| is(x.1 .1)) {
                    let topics: Vec<String> = l.1.iter().map(|t| data(t)).collect();
                    out.push(format!(
                        "{{\"address\":{},\"topics\":[{}],\"data\":{},\"blockHash\":{},\"blockNumber\":\"0x{:x}\",\"transactionHash\":{},\"transactionIndex\":\"0x{i:x}\",\"logIndex\":\"0x{place:x}\",\"removed\":false}}",
                        data(&l.0), topics.join(","), data(&l.2), data(&said.hash), said.number, data(&keccak256(&said.txs[i]))
                    ));
                }
            }
            out
        };
        let told = |logs: Vec<String>| format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":[{}]}}", logs.join(","));
        let range = format!("\"fromBlock\":\"0x{first:x}\",\"toBlock\":\"latest\"");
        let (v3, id) = (all(&|l| l.0 == V3), b.pools[2].d.id);
        assert_eq!(v3.len(), 2);
        assert_eq!(ask(&b, format!("{range},\"address\":\"0x{}\"", hex(&V3))), told(v3));
        let one = all(&|l| l.0 == MANAGER && l.1[1] == id);
        assert!(!one.is_empty());
        assert_eq!(ask(&b, format!("{range},\"address\":[\"0x{}\"],\"topics\":[null,[\"0x{}\"]]", hex(&MANAGER), hex(&id))), told(one));
        let swaps = keccak256(b"Swap(address,address,int256,int256,uint160,uint128,int24)");
        assert_eq!(ask(&b, format!("{range},\"topics\":[[\"0x{}\"]]", hex(&swaps))), told(all(&|l| l.1[0] == swaps)));
        let of_one = format!("\"blockHash\":{},\"address\":\"0x{}\"", data(&blocks[2].0.hash), hex(&PANCAKE));
        assert_eq!(ask(&b, of_one), told(all(&|l| l.0 == PANCAKE).into_iter().filter(|l| l.contains(&format!("\"0x{:x}\"", blocks[2].0.number))).collect()));
        // (with no block named it is the newest that is meant; more topics than it has are none of a log's)
        assert_eq!(ask(&b, format!("\"address\":\"0x{}\",\"topics\":[null,null,null,null,null]", hex(&V3))), told(vec![]));
        // the receipts of the last block come no more; a block that was never heard; another contract, which was in each block
        let said = b.block(&[0], &[]);
        b.receipts.none(&said.hash);
        for (filter, to) in [(format!("\"address\":\"0x{}\"", hex(&V3)), last + 1), (format!("\"address\":\"0x{}\"", hex(&V3)), last + 2), (format!("\"address\":\"0x{}\"", "33".repeat(20)), last), ("\"address\":\"0x07\"".into(), last)] {
            assert!(ask(&b, format!("\"fromBlock\":\"0x{first:x}\",\"toBlock\":\"0x{to:x}\",{filter}")).contains("-32601"), "{filter}");
        }
    }

    /// `pending` says of a pool what was done in it since, as soon as the logs of that block are here, before a view has it: marked for what
    /// it is. `latest` is the view's, and says where the pool was proved the last time.
    #[test]
    fn the_door_says_what_a_swap_left_before_it_is_proved_and_that_it_is_not() {
        let mut b = Base::new(false);
        b.block(&[4], &[]);
        let v = b.view();
        let ask = |b: &Base, tag: &str| rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"shard_pools\",\"params\":[\"{tag}\"]}}"), &*b.node);
        let of = |text: &str, name: &str| -> String { text.split("{\"key\":").find(|p| p.contains(&format!("\"name\":\"{name}\""))).unwrap().to_string() };
        assert!(!ask(&b, "pending").contains("\"logs\"") && !ask(&b, "latest").contains("swapped"));
        let proved = v.proved(&V3);
        assert!(proved < v.number() && of(&ask(&b, "latest"), "v3-A-B-500").contains(&format!(",\"proved\":{proved}}}")));
        for k in [0, 2] {
            let to = b.pools[k].tick + 3;
            b.pools[k].swap(9, to, true);
        }
        let said = b.block(&[], &[]);
        assert!(!ask(&b, "pending").contains("\"logs\""), "the receipts are not here yet");
        assert!(b.give(&said));
        let (pending, latest) = (ask(&b, "pending"), ask(&b, "latest"));
        assert!(pending.contains(&format!("{{\"block\":{},", v.number())) && pending.contains(&format!(",\"logs\":{{\"block\":{}}},", said.number)), "{pending}");
        for (k, name) in [(0, "v3-A-B-500"), (2, "v4-A-B-500-10")] {
            let (one, tick) = (of(&pending, name), format!("\"tick\":{},", b.pools[k].tick));
            assert!(one.contains(&tick) && one.contains(&format!(",\"swapped\":{}}}", said.number)), "{one}");
            assert!(!of(&latest, name).contains(&tick) && !of(&latest, name).contains("swapped"), "{latest}");
        }
        assert!(!of(&pending, "pancake3-A-B-500").contains("swapped") && Val::parse(pending.as_bytes()).is_some());
        // liquidity is put in where the price is, and taken out where it is not, in the block after it: no swap says that
        for k in [0, 1, 2] {
            let at = b.pools[k].tick.div_euclid(10) * 10;
            b.pools[k].range(9, at - 10, at + 20, true);
            b.pools[k].range(9, 300, 400, true);
            b.pools[k].range(9, 300, 400, false);
        }
        let more = b.block(&[], &[]);
        assert!(b.give(&more));
        let (pending, latest) = (ask(&b, "pending"), ask(&b, "latest"));
        assert!(pending.contains(&format!(",\"logs\":{{\"block\":{}}},", more.number)), "{pending}");
        for (k, name) in [(0, "v3-A-B-500"), (1, "pancake3-A-B-500"), (2, "v4-A-B-500-10")] {
            let (one, liquidity) = (of(&pending, name), format!("\"liquidity\":\"{}\"", b.pools[k].liquidity));
            let swapped = if k == 1 { String::new() } else { format!(",\"swapped\":{}", said.number) };
            assert!(one.contains(&liquidity) && one.contains(&format!("{swapped},\"modified\":{}}}", more.number)), "{liquidity}: {one}");
            assert!(!of(&latest, name).contains(&liquidity) && !of(&latest, name).contains("modified"), "{latest}");
        }
        // and then it is proved
        let v = b.view();
        assert_eq!(v.number(), more.number);
        for (k, name) in [(0, "v3-A-B-500"), (1, "pancake3-A-B-500"), (2, "v4-A-B-500-10")] {
            assert!(of(&ask(&b, "latest"), name).contains(&format!("\"liquidity\":\"{}\"", b.pools[k].liquidity)), "{name}");
        }
        assert!(of(&ask(&b, "latest"), "v3-A-B-500").contains(&format!(",\"proved\":{}}}", more.number)) && !ask(&b, "pending").contains("swapped"));
        let held = rpc::reply("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"shard_held\",\"params\":[]}", &*b.node);
        assert_eq!(held.matches(",\"proved\":").count(), 4, "{held}");
    }
}
