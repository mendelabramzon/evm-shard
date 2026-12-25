//! The part ahead of its proofs: what the feed's transactions make of it, run here.
//!
//! A sequencer's message has a block's transactions in it the moment it is ordered. A proof of the state after it can
//! be had only once some node has run the block and answers for it: half a second to a second later. Between the two
//! this module runs the transactions that reach the held contracts on the last proved view, in their order, and keeps
//! what they write. That is the state `pending` names at the door.
//!
//! It is a forecast, not a proof, and is told as one:
//!
//! * a transaction may read what is not held. Of its sender it is taken that he can pay -- a pool does not care who
//!   pays -- and the result is marked as resting on that. Of a contract never met nothing is made up: it is fetched,
//!   and the next transaction through it finds it known;
//! * one that goes on to other pools depends on them as well, and what was fetched of those is soon old. Those that
//!   several transactions needed are therefore followed by running ([`Runner::near`]): the transactions that go to
//!   them are run too, what is written there is kept ([`Known::follow`]), and now and then it is fetched again with
//!   its proof. (To hold them as the list's contracts are held was tried: it cost four times the bytes a view, and
//!   fewer views made the forecasts worse, not better);
//! * which transactions reach a held contract is told by what they say (its address, or two pools' tokens, named in
//!   their bytes) and by where earlier ones went. One that says nothing of it is missed, the proof shows it, and the
//!   contract it went through is asked for by the pool's logs and followed from then on ([`Known::leads`]).
//!
//! Every forecast is held against the proof of the same block when that comes, and the score is in the node's status.

use crate::part::{Address, StateOf, View, Word};
use crate::txs::{self, Tx};
use shard_evm::{Acct, Call, Keys, Out, State};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What the transactions after a view have written so far.
#[derive(Clone, Default)]
pub struct Over {
    pub slots: BTreeMap<Address, BTreeMap<Word, Word>>,
    pub accounts: BTreeMap<Address, (u64, Word)>,
    /// Of these, what the view does not hold: written over a value known from another block, or made up. Good enough to
    /// run the next transaction on, and not to be told to anybody. (So is what a contract has of the chain's coin, where the view only
    /// goes on with it because its logs say that its slots are as they were: money comes and goes without a log.)
    leaning: HashSet<(Address, Word)>,
    leaning_accounts: HashSet<Address>,
}

impl Over {
    pub fn slot(&self, a: &Address, k: &Word) -> Option<Word> {
        self.slots.get(a)?.get(k).copied()
    }

    /// The same, if what it was written over is held.
    pub fn sure(&self, a: &Address, k: &Word) -> Option<Word> {
        self.slot(a, k).filter(|_| !self.leaning.contains(&(*a, *k)))
    }

    /// An account's nonce and balance, if those it had are held.
    pub fn sure_account(&self, a: &Address) -> Option<(u64, Word)> {
        self.accounts.get(a).filter(|_| !self.leaning_accounts.contains(a)).copied()
    }

    /// What a transaction wrote, over what the ones before it did on `view`.
    fn take(&mut self, w: shard_evm::Writes, view: &View) {
        for (a, s) in w.slots {
            self.leaning.extend(s.keys().filter(|k| view.slot(&a, k).is_none()).map(|k| (a, *k)));
            self.slots.entry(a).or_default().extend(s);
        }
        self.leaning_accounts.extend(w.accounts.keys().filter(|a| view.account(a).is_none() || view.since.contains_key(*a)));
        self.accounts.extend(w.accounts);
    }
}

/// The part as the blocks after a proved one leave it.
#[derive(Clone)]
pub struct Next {
    pub on: Arc<View>,
    /// The last block whose transactions are in it, its seconds and Ethereum's block in it; when it was heard and run.
    pub block: u64,
    pub time: u64,
    pub l1_block: u64,
    pub heard: u64,
    pub made: u64,
    /// What a unit of gas costs in it, where that is known and is not as in `on`.
    pub base_fee: Option<u64>,
    pub over: Over,
    /// Of the transactions since `on`: run with all they read held, run as if their senders could pay, not to be run.
    pub exact: u32,
    pub guessed: u32,
    pub unknown: u32,
}

impl Next {
    pub fn of(view: Arc<View>, time: u64, l1_block: u64) -> Next {
        Next { block: view.number(), time, l1_block, heard: view.heard, made: view.held, on: view, base_fee: None, over: Over::default(), exact: 0, guessed: 0, unknown: 0 }
    }
}

/// How a transaction went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Went {
    Exact,
    Guessed,
    Unknown,
}

/// How a transaction's run went, for whoever would do better the next time.
#[derive(Default)]
pub struct How {
    /// How each try ended, in words.
    pub why: String,
    /// The slots it read that are not held at this block (known from another, made up, or missing).
    pub leaned: BTreeSet<(Address, Word)>,
    /// What it wrote, if it was run.
    pub wrote: shard_evm::Writes,
    /// The accounts it read.
    pub read: BTreeSet<Address>,
}

/// Enough of anything: as a token's balance, as an allowance, as Permit2's packed one (all its amount, no end, nonce
/// 0) -- 2^208 - 1.
const PLENTY: Word = {
    let mut w = [0xff; 32];
    let mut i = 0;
    while i < 6 {
        w[i] = 0;
        i += 1;
    }
    w
};
/// Gas a transaction may use here at the most (as Arbitrum's own limit for one).
const TX_GAS: u64 = 32_000_000;
/// So many accounts and slots are known at the most: past that, the half that no transaction needed for the longest is let
/// go. (Most are of senders, who are seldom met again.)
const MOST: usize = 24_000;
/// Of so many blocks that wrote anything known it is remembered what they replaced.
const BLOCKS: usize = 64;
/// A contract that led to a held one, or whose state such a transaction needed, is let go when it has not for so long.
pub const STALE: Duration = Duration::from_secs(600);

/// A view with what came after it, and what is made up where nothing is known.
struct Guess<'a> {
    base: StateOf<'a>,
    over: &'a Over,
    /// What is known from other blocks (a router's settings, a sender met before): old, so a guess as well.
    known: &'a Known,
    /// The block it is run in.
    now: u64,
    from: Address,
    /// Contracts whose unknown slots are taken to hold plenty (all other unknown ones nothing). None: nothing is made
    /// up.
    rich: Option<&'a dyn Fn(&Address) -> bool>,
    /// Something was made up, or known from another block; the slots of which that is so.
    guessed: Cell<bool>,
    leaned: RefCell<Vec<(Address, Word)>>,
}

impl State for Guess<'_> {
    fn account(&self, a: &Address) -> Option<Acct> {
        let known = || {
            let x = self.known.accounts.get(a)?;
            x.used.set(self.now);
            self.guessed.set(true);
            Some(x.is.clone())
        };
        let acct = self.base.account(a).or_else(known).or_else(|| {
            self.rich.filter(|_| *a == self.from).map(|_| {
                self.guessed.set(true);
                let mut balance = [0; 32];
                balance[20] = 1;
                Acct { nonce: 0, balance, code_hash: [0; 32], code: None }
            })
        })?;
        Some(match self.over.accounts.get(a) {
            Some((nonce, balance)) => Acct { nonce: *nonce, balance: *balance, ..acct },
            None => acct,
        })
    }

    fn slot(&self, a: &Address, k: &Word) -> Option<Word> {
        if let Some(v) = self.base.slot(a, k) {
            return Some(v);
        }
        self.leaned.borrow_mut().push((*a, *k));
        if let Some(x) = self.known.slots.get(&(*a, *k)) {
            x.used.set(self.now);
            self.guessed.set(true);
            return Some(x.is);
        }
        self.rich.map(|rich| {
            self.guessed.set(true);
            if rich(a) { PLENTY } else { [0; 32] }
        })
    }

    fn block_hash(&self, n: u64) -> Option<Word> {
        self.base.block_hash(n)
    }

    fn own(&self) -> &[Address] {
        self.base.own()
    }
}

/// Something as it was after the block `at`; last fetched, written or read in the block `used`.
pub struct Old<T> {
    used: Cell<u64>,
    at: u64,
    pub is: T,
}

impl<T> Old<T> {
    fn new(at: u64, is: T) -> Old<T> {
        Old { used: at.into(), at, is }
    }
}

/// What was fetched for transactions and is not of the part: proved at a block of its own, or written since by a
/// transaction run here.
#[derive(Default)]
pub struct Known {
    pub accounts: HashMap<Address, Old<Acct>>,
    pub slots: HashMap<(Address, Word), Old<Word>>,
    /// What the writes of the last blocks replaced, by their blocks (`None`: what was written to was not known then): so that
    /// a proof is held against what was known of ITS block, not of a later one.
    before: VecDeque<(u64, HashMap<(Address, Word), Option<Word>>)>,
    /// Contracts that earlier transactions went through to reach a held one, found since.
    pub leads: HashSet<Address>,
    /// Slots fetched again: what was known of them by following was right, was not.
    pub kept: u64,
    pub lost: u64,
}

impl Known {
    /// What a block's transactions wrote, now that the block is behind the proved view. (Only over what is known: what
    /// was made up is not to be taken for known by having been written to.)
    pub fn follow(&mut self, block: u64, wrote: &shard_evm::Writes) {
        let mut before = HashMap::new();
        for (a, slots) in &wrote.slots {
            for (k, v) in slots {
                let x = self.slots.get_mut(&(*a, *k));
                before.insert((*a, *k), x.as_ref().map(|x| x.is));
                if let Some(x) = x {
                    *x = Old::new(block, *v);
                }
            }
        }
        if !before.is_empty() {
            self.before.push_back((block, before));
            if self.before.len() > BLOCKS {
                self.before.pop_front();
            }
        }
        for (a, (nonce, balance)) in &wrote.accounts {
            if let Some(x) = self.accounts.get_mut(a) {
                (x.used, x.at, x.is.nonce, x.is.balance) = (block.into(), block, *nonce, *balance);
            }
        }
    }

    /// What was fetched since, proved at a block of its own. A slot written after that block keeps what was written, if it
    /// was known rightly until then; if not, what was written rests on the same mistake, and the proof is nearer the truth.
    /// `each` is told of every slot that was known already whether it was known rightly; and (`None`) of every one that was
    /// not, and was written to since: by a run that did not know it, so what it is now nobody can say, and this is old.
    pub fn take(&mut self, new: &mut Known, mut each: impl FnMut(&(Address, Word), Option<bool>)) {
        for (k, x) in new.slots.drain() {
            let written = self.before.iter().filter(|(b, _)| *b > x.at).find_map(|(_, w)| w.get(&k)).copied();
            let then = written.flatten();
            match self.slots.get_mut(&k) {
                // (the proof of a later block came first)
                Some(was) if then.is_none() && was.at > x.at => {}
                Some(was) => {
                    let right = then.unwrap_or(was.is) == x.is;
                    *(if right { &mut self.kept } else { &mut self.lost }) += 1;
                    if then.is_none() || !right {
                        *was = x;
                    }
                    each(&k, Some(right));
                }
                None => {
                    self.slots.insert(k, x);
                    if written.is_some() {
                        each(&k, None);
                    }
                }
            }
        }
        for (a, mut x) in new.accounts.drain() {
            if let Some(was) = self.accounts.get(&a) {
                if x.is.code.is_none() && was.is.code_hash == x.is.code_hash {
                    // (fetched again for its slots: its code is the one known)
                    x.is.code = was.is.code.clone();
                }
                if was.at > x.at {
                    (x.at, x.is.nonce, x.is.balance) = (was.at, was.is.nonce, was.is.balance);
                }
            }
            self.accounts.insert(a, x);
        }
        self.trim(MOST);
    }

    /// Lets go of what was used least lately, if there is more than `most`.
    fn trim(&mut self, most: usize) {
        if self.slots.len() + self.accounts.len() <= most {
            return;
        }
        let mut used: Vec<u64> = self.slots.values().map(|x| x.used.get()).chain(self.accounts.values().map(|x| x.used.get())).collect();
        let half = used.len() / 2;
        let cut = *used.select_nth_unstable(half).1;
        self.slots.retain(|_, x| x.used.get() > cut);
        self.accounts.retain(|_, x| x.used.get() > cut);
        (self.slots.shrink_to_fit(), self.accounts.shrink_to_fit());
    }
}

/// The fields of the block a transaction is in, as the feed says them.
#[derive(Clone, Copy, Debug)]
pub struct In {
    pub block: u64,
    pub time: u64,
    pub l1_block: u64,
}

pub struct Runner {
    pub chain: u64,
    pub nitro: bool,
    /// Whether data has its least price on this Nitro chain ([`shard_evm::Env::floor`]), and whether tips are taken there.
    pub floor: bool,
    pub tips: bool,
    /// The contracts whose state is forecast.
    pub held: HashSet<Address>,
    /// Pools' tokens: a transaction that names two of them, or a held contract, is run.
    pub tokens: HashSet<Address>,
    /// Contracts whose state transactions on a held one needed: the transactions to these are run as well. And those that
    /// transactions went through to reach a held one. Each with the time it last was of that use.
    pub near: HashMap<Address, Instant>,
    pub leads: HashMap<Address, Instant>,
    pub known: Known,
}

impl Runner {
    /// Whether a transaction may reach a held contract, by where it goes and what its bytes name.
    pub fn may_reach(&self, to: &Address, data: &[u8]) -> bool {
        if self.held.contains(to) || self.near.contains_key(to) || self.leads.contains_key(to) {
            return true;
        }
        let mut named: Option<Address> = None;
        for w in data.windows(20) {
            let a: &Address = w.try_into().unwrap();
            if self.held.contains(a) || self.near.contains_key(a) {
                return true;
            }
            if self.tokens.contains(a) {
                match named {
                    Some(b) if b != *a => return true,
                    _ => named = Some(*a),
                }
            }
        }
        false
    }

    /// Contracts through which transactions reached held ones are run from now on: `most` in all, the ones that led to none
    /// for the longest going first.
    pub fn lead(&mut self, new: impl Iterator<Item = Address>, most: usize) {
        let now = Instant::now();
        self.leads.extend(new.map(|a| (a, now)));
        if self.leads.len() > most {
            let mut all: Vec<Instant> = self.leads.values().copied().collect();
            all.sort_unstable_by(|a, b| b.cmp(a));
            let cut = all[most - 1];
            self.leads.retain(|_, t| *t >= cut);
        }
    }

    /// Lets go of the contracts beside the held ones that were of no use for so long.
    pub fn let_go(&mut self, after: Duration) {
        self.near.retain(|_, t| t.elapsed() < after);
        self.leads.retain(|_, t| t.elapsed() < after);
    }

    #[cfg(test)]
    pub fn step(&self, next: &mut Next, tx: &Tx, at: In) -> (Went, Keys) {
        self.run(next, tx, at, &mut How::default())
    }

    /// Runs one transaction on `next`, its writes kept there. What it lacked is returned where it could not be run, or
    /// was run on a guess: fetched, it makes the next of its kind exact. In `how`: what else there is to learn of it.
    pub fn run(&self, next: &mut Next, tx: &Tx, at: In, how: &mut How) -> (Went, Keys) {
        let why = &mut how.why;
        let Some(to) = tx.to else {
            next.unknown += 1;
            return (Went::Unknown, Keys::default());
        };
        let mut env = next.on.env(self.chain, self.nitro);
        env.time = at.time;
        env.number = if self.nitro { at.l1_block } else { at.block };
        (env.floor, env.tips) = (env.floor && (!self.nitro || self.floor), !self.nitro || self.tips);
        // (a base fee that fell since the view may be over what it offers)
        let most = tx.max_fee.max(env.base_fee as u128);
        let call = Call { from: tx.from, to: Some(to), data: tx.data.clone(), value: tx.value, gas: tx.gas.min(TX_GAS), gas_price: most, tip: Some(tx.tip), unpaid: true, aside: 0 };
        let mut lacked = Keys::default();
        // as it is; if something is missing: the tokens rich and all else empty, then everything rich
        let token = |a: &Address| self.tokens.contains(a);
        let every = |_: &Address| true;
        let tries: [Option<&dyn Fn(&Address) -> bool>; 3] = [None, Some(&token), Some(&every)];
        for rich in tries {
            let base = StateOf { view: &next.on, nitro: self.nitro, chain: self.chain, hashes: &|_| None, over: Some(&next.over), leaning: true, number: Some(at.block), foreign: Default::default() };
            let state = Guess { base, over: &next.over, known: &self.known, now: at.block, from: tx.from, rich, guessed: Cell::new(false), leaned: RefCell::default() };
            let ran = match shard_evm::run(&state, &env, &call) {
                Ok(r) => r,
                Err(e) => {
                    why.push_str(&format!("not begun: {e}; "));
                    break;
                }
            };
            how.leaned.extend(state.leaned.take());
            how.read.extend(ran.read.accounts.iter().copied());
            if let Some(what) = state.base.foreign.get() {
                why.push_str(what);
                break;
            }
            if !ran.missing.hashes.is_empty() {
                // (what it does without that hash says nothing of what it does)
                why.push_str("asks for a block's hash");
                break;
            }
            why.push_str(&format!(
                "{} gas {}, lacked {} accounts {} codes {} contracts' slots; ",
                match &ran.out {
                    Out::Returned(_) => "returned".to_string(),
                    Out::Reverted(b) => format!("reverted 0x{}", crate::hex::hex(&b[..b.len().min(100)])),
                    Out::Halted(w) => w.clone(),
                },
                ran.gas,
                ran.missing.accounts.iter().map(|a| crate::hex::hex(a)).collect::<Vec<_>>().join(","),
                ran.missing.codes.len(),
                ran.missing.slots.iter().map(|(a, s)| format!("{}:{}", crate::hex::hex(&a[..4]), s.len())).collect::<Vec<_>>().join(",")
            ));
            if ran.missing.is_empty() && (rich.is_none() || matches!(ran.out, Out::Returned(_))) {
                let went = if state.guessed.get() { Went::Guessed } else { Went::Exact };
                how.wrote = ran.writes.clone();
                next.over.take(ran.writes, &next.on);
                match went {
                    Went::Exact => next.exact += 1,
                    _ => next.guessed += 1,
                }
                return (went, lacked);
            }
            // (each try goes another way and meets other things it lacks)
            lacked.join(ran.missing);
        }
        next.unknown += 1;
        (Went::Unknown, lacked)
    }

    /// The transactions of one block that may reach what is held, read; and whether there was any, read or not.
    pub fn of_block(&self, raw: &[Vec<u8>]) -> (Vec<Tx>, bool) {
        // (its sender costs a signature's work: read only where the bytes say it may matter)
        let may: Vec<&Vec<u8>> = raw.iter().filter(|t| self.may_reach(&to_of(t).unwrap_or([0; 20]), t)).collect();
        // (one that gives accounts code is not run here: the next proof tells what it did)
        (may.iter().filter_map(|t| txs::read(t, self.chain)).filter(|t| !t.sets_code).collect(), !may.is_empty())
    }
}

/// Where a transaction goes, without reading the rest.
pub fn to_of(raw: &[u8]) -> Option<Address> {
    use shard_base::rlp;
    let kind = if *raw.first()? < 0x80 { raw[0] } else { 0 };
    let (list, _) = rlp::item(if kind > 0 { &raw[1..] } else { raw })?;
    let mut f = list.body;
    for _ in 0..*[3, 4, 5, 5, 5].get(kind as usize)? {
        rlp::take(&mut f)?;
    }
    rlp::take(&mut f)?.bytes()?.try_into().ok()
}

/// How the forecasts of blocks went against their proofs, slot by slot of what is held.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Score {
    /// Views held against a forecast of their block.
    pub blocks: u64,
    /// Contracts' changes since the view before: told exactly (every slot that changed, and no other), told wrongly,
    /// not told at all; and told where nothing changed.
    pub right: u64,
    pub wrong: u64,
    pub missed: u64,
    pub vain: u64,
}

/// What the forecasts said of the held slots after each block, to be held against the proofs.
#[derive(Default)]
pub struct Book {
    said: VecDeque<(u64, u64, BTreeMap<Address, BTreeMap<Word, Word>>)>,
    pub score: Score,
    /// The score as it stood after each of the last views.
    past: VecDeque<Score>,
    /// Of the last view: each contract not told right, with the slots of it: (slot, before, told, proved).
    pub last: Vec<(Address, Vec<(Word, Word, Option<Word>, Word)>)>,
}

impl Book {
    /// What was said since the view is no forecast of the chain as it went on.
    pub fn unsay(&mut self) {
        self.said.clear();
    }

    pub fn say(&mut self, next: &Next, held: &HashSet<Address>) {
        self.said.push_back((next.on.number(), next.block, next.over.slots.iter().filter(|(a, _)| held.contains(*a)).map(|(a, s)| (*a, s.clone())).collect()));
        while self.said.len() > 512 {
            self.said.pop_front();
        }
    }

    /// The score of the last views alone (up to 300 of them): what it is once warm.
    pub fn lately(&self) -> Score {
        let (Some(a), b) = (self.past.front(), &self.score) else { return Score::default() };
        Score { blocks: b.blocks - a.blocks, right: b.right - a.right, wrong: b.wrong - a.wrong, missed: b.missed - a.missed, vain: b.vain - a.vain }
    }

    /// A view proved: the forecast of its block that stood on the view before it is held against it. Returns the
    /// contracts that changed and of which nothing was said.
    pub fn proved(&mut self, before: &View, view: &View, held: &HashSet<Address>) -> Vec<Address> {
        let said = self.said.iter().rev().find(|(on, b, _)| *b == view.number() && *on == before.number()).map(|s| s.2.clone());
        self.said.retain(|(_, b, _)| *b > view.number());
        self.last.clear();
        let Some(said) = said else { return Vec::new() };
        self.past.push_back(self.score.clone());
        if self.past.len() > 300 {
            self.past.pop_front();
        }
        self.score.blocks += 1;
        let mut missed = Vec::new();
        for a in held {
            let (Some(p), Some(q)) = (before.pieces.get(a), view.pieces.get(a)) else { continue };
            let changed: BTreeMap<Word, Word> = q.slots().filter(|(k, v)| p.slot(k).is_some_and(|old| old != *v)).collect();
            // (a slot written with what it held is no change; one not held on both sides cannot be told)
            let told: BTreeMap<Word, Word> = said.get(a).into_iter().flatten().filter(|(k, v)| p.slot(k).is_some_and(|old| old != **v) && q.slot(k).is_some()).map(|(k, v)| (*k, *v)).collect();
            match (changed.is_empty(), told.is_empty()) {
                (true, true) => {}
                (true, false) => self.score.vain += 1,
                (false, true) => {
                    self.score.missed += 1;
                    missed.push(*a);
                }
                (false, false) if changed == told => self.score.right += 1,
                (false, false) => self.score.wrong += 1,
            }
            if changed != told {
                let keys: BTreeSet<&Word> = changed.keys().chain(told.keys()).collect();
                let is = |k: &Word| (*k, p.slot(k).unwrap_or_default(), told.get(k).copied(), q.slot(k).unwrap_or_default());
                self.last.push((*a, keys.into_iter().filter(|k| changed.get(*k) != told.get(*k)).map(is).collect()));
            }
        }
        missed
    }
}

/// The accounts and slots of `keys` as a view has them after they were fetched, to be known from then on.
pub fn learn(known: &mut Known, view: &View, keys: &Keys) {
    if known.slots.len() + known.accounts.len() > MOST {
        *known = Known::default(); // (nobody takes it)
    }
    let n = view.number();
    let all: BTreeSet<&Address> = keys.accounts.iter().chain(&keys.codes).chain(keys.slots.keys()).collect();
    for a in all {
        if let Some(x) = view.account(a) {
            known.accounts.insert(*a, Old::new(n, Acct { nonce: x.nonce, balance: shard_state::bal::word(&x.balance), code_hash: x.code_hash, code: view.code(a) }));
        }
    }
    for (a, s) in &keys.slots {
        for k in s {
            if let Some(v) = view.slot(a, k) {
                known.slots.insert((*a, *k), Old::new(n, v));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::far::testing::{serve, Chain, World};
    use crate::far::{Far, Head};
    use crate::heads::Said;
    use crate::part::bring;
    use shard_state::bal::word;
    use shard_state::Account;
    use std::sync::Mutex;

    const T: Duration = Duration::from_secs(10);
    const POOL: Address = [1; 20];
    const TOKEN: Address = [2; 20];
    const ME: Address = [0x77; 20];

    fn n(i: u64) -> Word {
        word(&i.to_be_bytes())
    }

    /// token(who, amount): takes the amount from the balance in slot `who`, or reverts.
    const TOKEN_CODE: &[u8] = &[0x5f, 0x35, 0x54, 0x60, 0x20, 0x35, 0x80, 0x82, 0x10, 0x60, 0x12, 0x57, 0x90, 0x03, 0x5f, 0x35, 0x55, 0x00, 0x5b, 0x5f, 0x5f, 0xfd];

    /// pool(amount): has the token take it from the caller, reverts if that does, adds it to its slot 0.
    fn pool_code() -> Vec<u8> {
        let mut c = vec![0x33, 0x5f, 0x52, 0x5f, 0x35, 0x60, 0x20, 0x52, 0x5f, 0x5f, 0x60, 0x40, 0x5f, 0x5f, 0x73];
        c.extend(TOKEN);
        c.extend([0x5a, 0xf1, 0x15, 0x60, 0x31, 0x57, 0x5f, 0x54, 0x5f, 0x35, 0x01, 0x5f, 0x55, 0x00, 0x5b, 0x5f, 0x5f, 0xfd]);
        c
    }

    fn tx(amount: u64) -> Tx {
        Tx { hash: [0; 32], from: ME, to: Some(POOL), nonce: 0, gas: 500_000, max_fee: 1 << 40, tip: 0, value: [0; 32], data: n(amount).to_vec(), sets_code: false }
    }

    fn world(balance: u64) -> World {
        let mut w = World::default();
        w.contracts.insert(POOL, (Account { nonce: 1, ..Account::default() }, [(n(0), n(1000)), (n(9), n(1))].into(), pool_code()));
        w.contracts.insert(TOKEN, (Account { nonce: 1, ..Account::default() }, [(word(&ME), n(balance)), (n(5), n(5))].into(), TOKEN_CODE.to_vec()));
        w
    }

    /// A transaction of a sender nobody has met, on a pool that is held, through a token that is not: first the token
    /// is asked for and nothing is said; then it is run as if he could pay; then with what he has. And the forecast
    /// against the proof: right, not told, told in vain, wrong.
    #[test]
    fn transactions_are_run_on_the_last_proved_view_and_the_proof_tells_how_well() {
        let chain = Arc::new(Mutex::new(Chain::default()));
        let mut w = world(70);
        let mut far = Far::new(&serve(chain.clone())).unwrap();
        let said = |chain: &Mutex<Chain>| {
            let g = chain.lock().unwrap();
            let b = g.blocks.last().unwrap();
            Said { number: b.0, hash: b.1, parent: None, state_root: None, header: None, time: 0, l1_block: 0, heard: 1, txs: Vec::new() }
        };
        chain.lock().unwrap().add(w.clone());
        let more = [(POOL, [n(0), n(9)].into())].into();
        let v1 = Arc::new(bring(&mut far, None, &said(&chain), &more, &Default::default(), None, T, &mut crate::part::Left::none()).unwrap().0);
        let mut r = Runner { chain: 4663, nitro: false, floor: true, tips: true, held: [POOL].into(), tokens: [TOKEN, [3; 20]].into(), near: Default::default(), leads: Default::default(), known: Known::default() };
        let at = In { block: 101, time: 5, l1_block: 0 };
        // the token was never met: it is asked for, and nothing is said of the pool
        let mut next = Next::of(v1.clone(), 5, 0);
        let (went, lacked) = r.step(&mut next, &tx(60), at);
        assert_eq!((went, next.unknown, lacked.accounts.contains(&TOKEN), next.over.slots.len()), (Went::Unknown, 1, true, 0));
        // met, and what the sender has is not known: he can pay
        v1.fetch(&mut far, &Keys { accounts: [TOKEN].into(), ..Keys::default() }, T).unwrap();
        learn(&mut r.known, &v1, &Keys { accounts: [TOKEN].into(), ..Keys::default() });
        let mut next = Next::of(v1.clone(), 5, 0);
        assert_eq!(r.step(&mut next, &tx(60), at).0, Went::Guessed);
        let (went, lacked) = r.step(&mut next, &tx(60), at);
        assert_eq!((went, next.over.slot(&POOL, &n(0))), (Went::Guessed, Some(n(1120))), "one after the other");
        // (what was made up for that is good for the next transaction, and is not told: neither what the sender has of the
        // token, nor what else he has)
        assert!(next.over.slot(&TOKEN, &word(&ME)).is_some_and(|x| x > n(u64::MAX)) && next.over.sure(&TOKEN, &word(&ME)).is_none());
        assert!(next.over.accounts.contains_key(&ME) && next.over.sure_account(&ME).is_none());
        assert_eq!(next.over.sure(&POOL, &n(0)), Some(n(1120)));
        assert!(lacked.accounts.contains(&ME) || lacked.slots.contains_key(&TOKEN), "{lacked:?}");
        // (money that a held contract is sent: known where its account was proved in this very view. Where the view only goes on with it, for its
        // logs say that its slots are as they were, it may have been sent some since that nobody said)
        let mut raw = tx(1);
        (raw.to, raw.value) = (Some(POOL), n(7));
        let later = Arc::new(v1.carried(Head { block: crate::chain::Block { number: v1.number() + 1, ..v1.head.block.clone() }, raw: v1.head.raw.clone() }, 5));
        assert!(later.since.contains_key(&POOL) && later.account(&POOL).is_some());
        for (v, sure) in [(&v1, true), (&later, false)] {
            let mut next = Next::of(v.clone(), 5, 0);
            let went = r.step(&mut next, &raw, at).0;
            assert!(went != Went::Unknown && next.over.accounts.get(&POOL).is_some_and(|x| x.1 >= n(7)), "{went:?}");
            assert_eq!(next.over.sure_account(&POOL).is_some(), sure);
        }
        // all known of this very block: exact, and the second cannot pay: it changes nothing
        let all = Keys { accounts: [ME, TOKEN].into(), slots: [(TOKEN, [word(&ME)].into())].into(), ..Keys::default() };
        v1.fetch(&mut far, &all, T).unwrap();
        let mut next = Next::of(v1.clone(), 5, 0);
        assert_eq!((r.step(&mut next, &tx(60), at).0, r.step(&mut next, &tx(60), at).0, next.exact), (Went::Exact, Went::Exact, 2));
        assert_eq!((next.over.slot(&POOL, &n(0)), next.over.sure(&TOKEN, &word(&ME))), (Some(n(1060)), Some(n(10))));
        next.block = 101;
        // the proof of block 101 says the same; of 102 more than was said; of 103 nothing where a change was said
        let mut book = Book::default();
        let bring_next = |w: &World, before: &View, far: &mut Far| {
            chain.lock().unwrap().add(w.clone());
            Arc::new(bring(far, Some(before), &said(&chain), &Default::default(), &Default::default(), None, T, &mut crate::part::Left::none()).unwrap().0)
        };
        book.say(&next, &r.held);
        w.contracts.get_mut(&POOL).unwrap().1.insert(n(0), n(1060));
        let v2 = bring_next(&w, &v1, &mut far);
        assert_eq!((book.proved(&v1, &v2, &r.held), book.score.clone()), (vec![], Score { blocks: 1, right: 1, ..Score::default() }));
        // what the sender has of the token is fetched again on this view, and that alone: the token's code is known still
        let asked = chain.lock().unwrap().asked.len();
        v2.fetch(&mut far, &Keys { slots: [(TOKEN, [word(&ME)].into())].into(), ..Keys::default() }, T).unwrap();
        assert!(!chain.lock().unwrap().asked[asked..].iter().any(|q| q.starts_with("eth_getCode")));
        let (went, lacked) = r.step(&mut Next::of(v2.clone(), 5, 0), &tx(5), at);
        assert!(went != Went::Unknown && lacked.codes.is_empty(), "{went:?} {lacked:?}");
        let mut next = Next::of(v2.clone(), 5, 0);
        next.block = 102;
        book.say(&next, &r.held);
        w.contracts.get_mut(&POOL).unwrap().1.insert(n(9), n(2));
        let v3 = bring_next(&w, &v2, &mut far);
        assert_eq!((book.proved(&v2, &v3, &r.held), book.score.missed), (vec![POOL], 1));
        let mut next = Next::of(v3.clone(), 5, 0);
        next.block = 103;
        next.over.slots.insert(POOL, [(n(0), n(5))].into());
        book.say(&next, &r.held);
        let v4 = bring_next(&w, &v3, &mut far);
        assert_eq!((book.proved(&v3, &v4, &r.held).len(), book.score.vain), (0, 1));
        let mut next = Next::of(v4.clone(), 5, 0);
        next.block = 104;
        next.over.slots.insert(POOL, [(n(0), n(5))].into());
        book.say(&next, &r.held);
        w.contracts.get_mut(&POOL).unwrap().1.insert(n(0), n(6));
        let v5 = bring_next(&w, &v4, &mut far);
        assert_eq!((book.proved(&v4, &v5, &r.held).len(), book.score), (0, Score { blocks: 4, right: 1, wrong: 1, missed: 1, vain: 1 }));
    }

    #[test]
    fn a_transaction_that_may_reach_a_pool_is_told_by_its_bytes() {
        let mut r = Runner { chain: 1, nitro: true, floor: true, tips: true, held: [POOL].into(), tokens: [TOKEN, [3; 20]].into(), near: Default::default(), leads: Default::default(), known: Known::default() };
        let to = [9; 20];
        let named = |a: &[&[u8]]| a.concat();
        assert!(r.may_reach(&POOL, &[]) && r.may_reach(&to, &named(&[&[0, 5], &POOL, &[4]])));
        assert!(!r.may_reach(&to, &[]) && !r.may_reach(&to, &named(&[&TOKEN, &[7], &TOKEN])), "one token twice is no pool");
        assert!(r.may_reach(&to, &named(&[&TOKEN, &[7, 7, 7], &[3; 20]])));
        // one that is not run here (it gives an account code) may reach it all the same
        let field = |b: &[u8]| {
            let mut o = Vec::new();
            shard_base::rlp::put_bytes(b, &mut o);
            o
        };
        let mut raw = vec![4u8];
        shard_base::rlp::put_list(&[field(&[1]), field(&[]), field(&[]), field(&[9]), field(&[0x52, 8]), field(&POOL), field(&[]), field(&[]), vec![0xc0], vec![0xc0], field(&[]), field(&[3; 32]), field(&[4; 32])].concat(), &mut raw);
        assert_eq!((to_of(&raw), r.of_block(&[vec![0xc0], raw.clone()])), (Some(POOL), (vec![], true)));
        assert_eq!(r.of_block(&[vec![0xc0]]), (vec![], false));
        r.leads.insert(to, Instant::now());
        assert!(r.may_reach(&to, &[]) && !r.may_reach(&[8; 20], &named(&[&[8; 20]])));
        r.near.insert([8; 20], Instant::now());
        assert!(r.may_reach(&[8; 20], &[]) && r.may_reach(&[7; 20], &named(&[&[8; 20]])));
        // of no use for a while: let go
        r.let_go(T);
        assert!(r.may_reach(&to, &[]) && r.may_reach(&[8; 20], &[]));
        std::thread::sleep(Duration::from_millis(20));
        r.leads.insert(to, Instant::now());
        r.let_go(Duration::from_millis(15));
        assert!(r.may_reach(&to, &[]) && !r.may_reach(&[8; 20], &[]));
        // so many that lead to a held one, and no more: the ones of no use for the longest go
        r.leads.clear();
        for i in 0..6u8 {
            r.lead([[100 + i; 20]].into_iter(), 4);
            std::thread::sleep(Duration::from_millis(2));
            if let Some(t) = r.leads.get_mut(&[100; 20]) {
                *t = Instant::now();
            }
        }
        let mut left: Vec<u8> = r.leads.keys().map(|a| a[0]).collect();
        left.sort();
        assert_eq!(left, [100, 103, 104, 105]);
    }

    #[test]
    fn what_no_transaction_needed_for_the_longest_is_let_go() {
        let keccak256 = shard_base::keccak::keccak256;
        let acct = |code: &[u8]| Acct { nonce: 0, balance: [0; 32], code_hash: keccak256(code), code: Some(Arc::new(code.to_vec())) };
        let mut k = Known::default();
        for i in 0..10u8 {
            let mut new = Known::default();
            new.accounts.insert([i; 20], Old::new(i as u64, acct(if i % 2 == 0 { b"even" } else { b"odd" })));
            new.slots.insert(([i; 20], [1; 32]), Old::new(i as u64, [i; 32]));
            k.take(&mut new, |_, _| ());
        }
        // fetched again without its code: that stays as it is known, unless it is another by now
        for (code, is) in [(&b"even"[..], true), (b"other", false)] {
            let mut new = Known::default();
            new.accounts.insert([4; 20], Old::new(4, Acct { nonce: 7, code: None, ..acct(code) }));
            k.take(&mut new, |_, _| ());
            assert_eq!((k.accounts[&[4; 20]].is.nonce, k.accounts[&[4; 20]].is.code.is_some()), (7, is));
        }
        // what a later block is known to have written is not put back by the proof of an earlier one that says the same as was
        // known then; where it says something else, what was written since rested on a mistake
        let (key, mut told) = (([5; 20], [1; 32]), Vec::new());
        let wrote = |v: u8| shard_evm::Writes { slots: [(key.0, [(key.1, [v; 32])].into())].into(), accounts: [([5; 20], (9, [9; 32]))].into() };
        k.follow(8, &wrote(88));
        k.follow(10, &wrote(99));
        for (at, proved, right, is, nonce) in [(7u64, 5u8, true, 99u8, 9u64), (9, 88, true, 99, 9), (10, 99, true, 99, 1), (9, 77, false, 77, 1), (11, 66, false, 66, 1)] {
            let mut new = Known::default();
            new.slots.insert(key, Old::new(at, [proved; 32]));
            new.accounts.insert([5; 20], Old::new(at, Acct { nonce: 1, ..acct(b"odd") }));
            k.take(&mut new, |_, right| told.push(right));
            assert_eq!((told.pop(), k.slots[&key].is, k.accounts[&[5; 20]].is.nonce), (Some(Some(right)), [is; 32], nonce), "{at} {proved}");
        }
        assert_eq!((k.kept, k.lost), (3, 2));
        // one that was written to before it was known is old when it comes; and an older proof that comes after a newer one is
        // of no use
        let late = ([5; 20], [2; 32]);
        k.follow(12, &shard_evm::Writes { slots: [(late.0, [(late.1, [1; 32])].into())].into(), ..Default::default() });
        for (at, proved, says, is) in [(11u64, 55u8, Some(None), 55u8), (10, 44, None, 55), (13, 45, Some(Some(false)), 45)] {
            let mut new = Known::default();
            new.slots.insert(late, Old::new(at, [proved; 32]));
            k.take(&mut new, |_, right| told.push(right));
            assert_eq!((told.pop(), k.slots.remove(&late).map(|x| (x.at.max(11), x.is))), (says, Some((at.max(11), [is; 32]))), "{at}");
            k.slots.insert(late, Old::new(at.max(11), [is; 32]));
        }
        k.slots.remove(&late);
        for b in 20..200 {
            k.follow(b, &wrote(b as u8));
        }
        assert_eq!(k.before.len(), BLOCKS);
        k.slots.get_mut(&key).unwrap().used.set(5);
        k.accounts.get_mut(&[5; 20]).unwrap().used.set(5);
        k.trim(20);
        assert_eq!((k.accounts.len(), k.slots.len()), (10, 10), "no more than there may be");
        // the first is read again, late: it stays, with the newest
        k.slots[&([0; 20], [1; 32])].used.set(99);
        k.trim(19);
        let mut left: Vec<u8> = k.slots.keys().map(|(a, _)| a[0]).collect();
        left.sort();
        assert_eq!((left, k.accounts.len()), (vec![0, 6, 7, 8, 9], 4));
        k.trim(8);
        assert_eq!((k.slots.len(), k.accounts.len()), (2, 1));
    }
}
