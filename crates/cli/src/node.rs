//! `evm-shard part`: a node for chosen slots of chosen contracts on a chain whose state no peer hands out -- Arbitrum
//! One, Robinhood Chain, any chain with a JSON-RPC that gives proofs.
//!
//! * **Heads**: a Nitro chain's blocks from its sequencer's own feed, each hash signed by the sequencer's key
//!   ([`crate::nitro`]); an OP Stack chain's from its network's gossip, each block signed whole, its state root in it
//!   ([`crate::gossip`]); elsewhere the word of the JSON-RPCs, more than `--agree N` of them ([`crate::agreed`]).
//! * **State**: `eth_getProof` of any JSON-RPC (`--far URL`, as many as there are), every answer held to a head's
//!   state root ([`crate::far`], [`crate::part`]). None of them is trusted, so none matters: the one that would be the
//!   first to give a view is asked, and another where that fails ([`crate::turns`]: whose turn it is, and for what).
//! * **What is held**: the list's contracts -- of a Uniswap pool its words and the ticks around its price -- and
//!   whatever is asked for at the door: fetched with its proof, answered, and held from then on.
//! * **Ahead of the proofs**: the feed's own transactions are run on the last proved view as they come
//!   ([`crate::ahead`]): the tag `pending` answers from that, a forecast that the next proof confirms or not.
//! * **The door** (`--rpc ADDR`): state as a node answers it, `eth_call` run here ([`shard_evm`]), and what whoever sends
//!   transactions needs ([`sender`]): `eth_sendRawTransaction`, passed to the sequencer, its block told by the feed (`shard_tx`).

use crate::agreed;
use crate::ahead::{self, Book, In, Known, Next, Runner, Went};
use crate::args::Args;
use crate::far::{Far, Has, Head, Miss};
use crate::few::Few;
use crate::heads::{Heads, Said};
use crate::gossip;
use crate::hex::{hex, short, unhex};
use crate::ladder::{Climb, Ethereum, Ladder};
use crate::lp::text_of;
use crate::nitro;
use crate::part::{bring_known, Address, Cost, Knows, Left, Moved, Of, Piece, StateOf, View, Wanted, Word, Written};
use crate::rpc::{self, data, quantity, text, word_of, Answers, Refusal, Request};
use crate::touched::Touched;
use crate::turns::{For, Manners, Side, Turns, CONTRACTS, LATER, LOOK, PURSE, RIPE, SMALL};
use crate::uni::{Def, Pools, Tokens};
use crate::wholes::Wholes;
use shard_base::header::Header;
use shard_base::json::Val;
use shard_base::keccak::keccak256;
use shard_base::rec::shard as rec;
use shard_base::ring::Writer;
use shard_evm::{Call, Keys, Out, TX_GAS};
use shard_state::bal::word;
use shard_state::Contract;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::run::STOP;

mod light;
mod logs;
mod sender;
mod whole;

/// What the door and the follower share.
pub struct Node {
    chain: u64,
    nitro: bool,
    heads: Arc<Heads>,
    /// The last views, the newest last: a question may name any of their blocks.
    views: RwLock<VecDeque<Arc<View>>>,
    keep: usize,
    /// Asked for at the door and not of the part: taken in with the next views.
    wanted: Mutex<Wanted>,
    /// When each contract, and each slot, was last asked of: what came by the door and is not asked of for long is let go.
    used: Mutex<HashMap<Address, Instant>>,
    uses: Mutex<HashMap<(Address, Word), Instant>>,
    /// Contracts held at the most: what is asked for beyond them is answered, and not taken in. And how many of the list the
    /// newest view lacks: there is room for these.
    most: AtomicUsize,
    lacks: AtomicUsize,
    fars: Vec<String>,
    lines: Mutex<Vec<Far>>,
    /// Where transactions go, and which went.
    out: crate::sent::Out,
    /// What the last blocks' base fees were, and which transactions changed what is held.
    seen: crate::tips::Seen,
    pub status: RwLock<String>,
    pools: RwLock<Option<Arc<(Pools, Tokens)>>>,
    window: i32,
    /// The newest view with the transactions after it run on it, and what is told of that.
    next: RwLock<Option<Arc<Next>>>,
    forecast: Mutex<String>,
    /// What the forecasts say was written since a view (its round) up to a block: the last ones.
    beliefs: Mutex<VecDeque<(u64, u64, Arc<Written>)>>,
    /// The last block with a transaction that may have reached what is held (every block, where none are run here).
    reached: AtomicU64,
    /// Where a method not answered here is passed on, unproved (none: it is refused).
    pass: Option<String>,
    /// How each of the far sides is to be asked, in their order.
    manners: Vec<Arc<Mutex<Manners>>>,
    turn: AtomicUsize,
    /// When a far side last failed to answer a question beside the views (it is asked after the others then).
    failed: Mutex<HashMap<String, Instant>>,
    /// Whether a transaction's data has its least price here, and whether tips are taken (a Nitro chain's switches: read from
    /// its state).
    floor: AtomicBool,
    tips: AtomicBool,
    /// Questions at the door that wait for a transaction's block.
    waiting: AtomicUsize,
    /// The calls that are run for the door at this moment.
    runs: Few,
    /// How much one question of the door's may ask for.
    size: Mutex<Size>,
    /// How long after a block is heard each far side has given a view of it, as its views went lately.
    soon: Mutex<HashMap<String, Duration>>,
    /// What was asked of them beside the views, for the door and the forecast: bodies, calls, bytes received.
    aside: [AtomicU64; 3],
    /// The feeds the blocks are heard from, where it is feeds; or the network that gossips them.
    feeds: Vec<Arc<nitro::Line>>,
    gossip: Option<Arc<gossip::Net>>,
    /// What Ethereum says of the chain's blocks, where that is looked at.
    ladder: Option<Arc<Ladder>>,
    /// What the blocks did to the pools, by their logs, where that is looked at.
    touched: Option<Arc<Touched>>,
    /// When the views were late the last time (ns since 1970; [`Follower::late`]).
    late: AtomicU64,
    /// The contracts that are held whole beside the views (`--whole`), if any are.
    wholes: Option<Arc<Wholes>>,
}

/// What a call returned; anything else it came to is a refusal.
pub(crate) fn returned(out: Out) -> Result<Vec<u8>, Refusal> {
    match out {
        Out::Returned(b) => Ok(b),
        Out::Reverted(b) => Err(Refusal { code: 3, why: "execution reverted".into(), data: Some(data(&b)) }),
        Out::Halted(why) => refuse(-32000, why),
    }
}

pub(crate) fn refuse<T>(code: i32, why: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal { code, why: why.into(), data: None })
}

/// How long a slot that a pool's window brought is held after the window left it.
const LEFT: Duration = Duration::from_secs(120);
/// Slots held in all.
const SLOTS: usize = 50_000;
/// So many slots are kept in all the views together, or some: of a part with many, fewer views are kept.
const COPIES: usize = 1_000_000;
/// Bytes a call may hand back.
pub(crate) const RETURNED: usize = 1 << 20;
/// Blocks run ahead of the last proved one at the most.
const AHEAD: u64 = 128;
/// Accounts and slots fetched for one transaction at the most: one that lacks more is not looked into.
const LACKED: usize = 300;
/// Contracts and slots that the forecast asks for in one question at the most; and contracts it may ask for at least, however
/// little there is left to ask (a few together, later, cost less than one by one).
const A_QUESTION: (usize, usize) = (60, 600);
const A_FEW: usize = 4;
/// Contracts that lead to held ones: found by one question, and remembered, at the most.
const LEADS: (usize, usize) = (8, 64);
/// What the forecast asks costs calls, and there is a purse of those for each far side ([`PURSE`]: what a run lacked helps the
/// forecast of its own block only if it is here before the proof, a few hundred milliseconds. So the usual small questions go at
/// once, and what is held back is a flood: a busy list wants some 40 calls a second). A question counts as so many calls by
/// itself, as some far sides count those; so many slots as one more; so many may be owed.
const A_REQUEST: usize = 4;
const OWED: f64 = 24.0;
const HEAVY: usize = 60;
/// What was to be fetched for the forecast and waited so long is not asked for any more; what is wanted within so short a
/// time goes out together.
const WAITED: (Duration, Duration) = (Duration::from_secs(5), Duration::from_millis(100));
/// A call's runs at the most: each finds what the one before could not see for want of an answer.
const PASSES: usize = 24;
/// Transactions on a held contract that needed another's slot before that one is followed as well.
const NEEDED: u32 = 3;
/// How often a slot so followed is fetched again: at first, and once it was found right again and again.
const AGAIN: (Duration, Duration) = (Duration::from_secs(15), Duration::from_secs(240));
/// Such slots fetched at the most at a time.
const AT_ONCE: usize = 150;
/// Gas a question may use.
pub(crate) const CALL_GAS: u64 = 100_000_000;
/// Calls that are run at once for whoever asks at the door, whatever the number of processors: with that much gas one may take 141 MB
/// (it writes transient slots until the gas is gone) and 1.6 s, and the door has 32 visitors. What is run ahead of the proofs is none
/// of these, and does not wait for them.
const RUNS: usize = 2;
const WAIT: Duration = Duration::from_secs(8);
/// Between two tries of what was too much for a far side.
const MOMENT: Duration = Duration::from_millis(300);
/// How long a far side that failed to answer is asked only after the others.
const FAILED: Duration = Duration::from_secs(30);
/// What a question at `latest` lacked comes with one of the next views: that is waited for so long after it was asked, if one was
/// heard of so lately that another is to be expected.
const BRINGS: (Duration, Duration) = (Duration::from_secs(2), Duration::from_secs(3));
/// How long before the newest view's block another was heard that a far side some way behind has.
const BEFORE: Duration = Duration::from_secs(2);
/// Authorizations whose signature is checked for one account's next number: many can be put into one transaction.
const AUTHORIZED: usize = 256;
/// Questions that may wait at once, for a transaction's block or for a far side that is left alone for a moment: the door has
/// other visitors.
const WAITING: usize = 12;

impl Node {
    fn pools(&self) -> Option<Arc<(Pools, Tokens)>> {
        self.pools.read().unwrap().clone()
    }

    pub fn newest(&self) -> Option<Arc<View>> {
        self.views.read().unwrap().back().cloned()
    }

    /// The newest view, and the last of those whose blocks were heard so long before it that all have them.
    fn newest_and_older(&self) -> Vec<Arc<View>> {
        let g = self.views.read().unwrap();
        let older = g.back().and_then(|n| g.iter().rev().find(|v| v.heard + BEFORE.as_nanos() as u64 <= n.heard));
        g.back().into_iter().chain(older).cloned().collect()
    }

    /// The block a view's successor is above: its own -- or, where the chain turned, one below what is heard now.
    fn above(&self, v: &View) -> u64 {
        match (self.heads.hash_of(v.number()), self.heads.newest()) {
            (Some(h), _) if h != v.hash() => v.number().saturating_sub(1),
            (None, Some((n, _))) if n < v.number() => n.saturating_sub(1),
            _ => v.number(),
        }
    }

    fn add(&self, v: Arc<View>) {
        // (the block before it is the one its header names: if another was heard there, the chain turned)
        self.heads.linked(v.number(), &v.head.block.parent);
        self.seen.proved(v.number(), v.head.block.base_fee);
        let mut g = self.views.write().unwrap();
        // the views of blocks that are the chain's no more go: all from its own number on, and those of the other branch
        g.retain(|x| x.number() < v.number() && !self.heads.dead(x.number(), &x.hash()));
        let keep = self.keep.min((COPIES / v.slots().max(1)).max(4));
        g.push_back(v);
        while g.len() > keep {
            g.pop_front();
        }
    }

    /// The view a block tag names: none or `latest`, a number, a hash (`{"blockHash":..}` too) -- of those kept.
    fn view(&self, tag: Option<&str>) -> Result<Arc<View>, Refusal> {
        let g = self.views.read().unwrap();
        let newest = g.back().ok_or(Refusal::from((-32002, "nothing is held yet".to_string())))?;
        let tag = match tag.unwrap_or("latest") {
            t if t.starts_with('{') => rpc::member(t, "blockHash").or_else(|| rpc::member(t, "blockNumber")).unwrap_or("").trim_matches('"'),
            t => t,
        };
        // (`pending` where nothing runs ahead: the newest there is)
        if matches!(tag, "latest" | "pending" | "null") {
            return Ok(newest.clone());
        }
        let w = word_of(tag);
        let found = g.iter().rev().find(|v| if tag.len() == 66 { w == Some(v.hash()) } else { w == Some(word(&v.number().to_be_bytes())) });
        found.cloned().ok_or_else(|| (-32003, format!("{tag}: not a block held here: they are {} to {}, not every one of them", g[0].number(), newest.number())).into())
    }

    fn manners(&self, addr: &str) -> std::sync::MutexGuard<'_, Manners> {
        self.manners[self.fars.iter().position(|f| f == addr).expect("one of the far sides")].lock().unwrap()
    }

    /// How many calls the forecast may ask now of the far side that bears the most; one that failed of late counts only where
    /// there is no other (it says "less often" to nobody).
    fn room(&self) -> f64 {
        let (now, failed) = (Instant::now(), self.failed.lock().unwrap());
        let mut most = [None; 2];
        for (addr, m) in self.fars.iter().zip(&self.manners) {
            let mut m = m.lock().unwrap();
            if !m.rests(For::Ahead, now) {
                let most = &mut most[failed.get(addr).is_some_and(|t| t.elapsed() < FAILED) as usize];
                *most = Some(most.unwrap_or(0.0f64).max(m.purse.has(now)));
            }
        }
        most[0].or(most[1]).unwrap_or(0.0)
    }

    /// Something asked of any far side that answers, first of the one whose views came soonest (of those that gave none, each
    /// in its turn), all by `until` (`f` is told how long it may take): one line at a time is taken from those kept open.
    /// `calls`: what it costs, where it is for the forecast. For the door the answer is "less often" where one that is well
    /// said so, or is left alone and free again before `until`: it is worth waiting for, and nobody else is asked instead
    /// who failed of late. And one that has not the block yet will have it in a moment: for two seconds the door asks it again.
    fn asked<T>(&self, who: For, calls: usize, until: Instant, mut f: impl FnMut(&mut Far, Duration) -> Result<T, Miss>) -> Result<T, Miss> {
        let (mut last, mut later) = (Miss::Slower, false);
        let (turn, sides) = (self.turn.fetch_add(1, Relaxed), self.fars.len());
        let mut order: Vec<usize> = (0..sides).map(|i| (turn + i) % sides).collect();
        {
            let g = self.failed.lock().unwrap();
            let soon = self.soon.lock().unwrap();
            order.sort_by_key(|i| (g.get(&self.fars[*i]).is_some_and(|t| t.elapsed() < FAILED), soon.get(&self.fars[*i]).copied().unwrap_or(Duration::MAX)));
        }
        let mut behind = vec![false; sides];
        for i in 0..5 * sides {
            // (each twice; then after 300, 600 and 1,200 ms those that had it not)
            if i >= 2 * sides {
                if who != For::Door || !behind.contains(&true) {
                    break;
                }
                if i % sides == 0 {
                    std::thread::sleep(Duration::from_millis(75 << (i / sides)).min(until.saturating_duration_since(Instant::now())));
                }
                if !behind[order[i % sides]] {
                    continue;
                }
            }
            let (addr, now) = (&self.fars[order[i % sides]], Instant::now());
            let left = until.saturating_duration_since(now);
            if left < Duration::from_millis(10) {
                // (then nobody said anything)
                last = if i == 0 { Miss::Broken("no time was left to ask for it".into()) } else { last };
                break;
            }
            {
                // (what is for the forecast goes first where there is something left for it. Two may have counted on the same
                // calls: then they are owed. But one as large as another side bears is not for this one, if there is another)
                let bad = who == For::Door && self.failed.lock().unwrap().get(addr).is_some_and(|t| t.elapsed() < FAILED);
                let mut m = self.manners[order[i % sides]].lock().unwrap();
                let has = if who >= For::Ahead { m.purse.has(now) } else { f64::MAX };
                let rests = m.rests(who, now);
                later |= who == For::Door && rests && !bad && m.until(who).is_some_and(|t| t < until);
                if rests || later && bad || i < sides && has < 1.0 || sides > 1 && has + OWED < calls as f64 {
                    continue;
                }
                m.last[who as usize] = Some(now);
                m.purse.have -= if who >= For::Ahead { calls as f64 } else { 0.0 };
            }
            let line = {
                let mut g = self.lines.lock().unwrap();
                g.iter().position(|l| l.addr() == addr).map(|k| g.swap_remove(k))
            };
            let mut line = match line {
                Some(l) => l,
                None => Far::new(addr).map_err(Miss::Broken)?,
            };
            let before = [line.bodies, line.calls, line.received()];
            // (while there is another to ask, one that does not answer is not waited for to the end)
            let got = f(&mut line, left.min(if i + 1 < sides { WAIT / 2 } else { WAIT }));
            for (sum, (now, was)) in self.aside.iter().zip([line.bodies, line.calls, line.received()].into_iter().zip(before)) {
                sum.fetch_add(now - was, Relaxed);
            }
            // (behind its address may be several machines, and this connection leads to one that is not well)
            if matches!(got, Err(Miss::Broken(_) | Miss::Silent | Miss::Slow | Miss::False(_))) {
                line.anew();
            }
            self.lines.lock().unwrap().push(line);
            match got {
                Ok(x) => {
                    self.failed.lock().unwrap().remove(addr);
                    if who == For::Door {
                        self.manners[order[i % sides]].lock().unwrap().answers(who, Instant::now());
                    }
                    return Ok(x);
                }
                Err(m) => {
                    later |= who == For::Door && m == Miss::Slower;
                    behind[order[i % sides]] = m == Miss::NoBlock;
                    match m {
                        Miss::NoBlock | Miss::TooOld => {}
                        // (however it refuses logs)
                        _ if m == Miss::Slower || who == For::Logs => drop(self.manners[order[i % sides]].lock().unwrap().less_often(who, Instant::now(), false)),
                        _ => drop(self.failed.lock().unwrap().insert(addr.clone(), Instant::now())),
                    }
                    last = m;
                }
            }
            if i + 1 == sides {
                std::thread::sleep(Duration::from_millis(150));
            }
        }
        Err(if later { Miss::Slower } else { last })
    }

    /// When a far side may be asked something for these: now, or when the first of them is left alone no more. One that
    /// failed of late counts only where none of the others is free before `until`.
    fn free(&self, who: For, until: Instant) -> Instant {
        let (now, failed) = (Instant::now(), self.failed.lock().unwrap());
        let mut first: [Option<Instant>; 2] = [None; 2];
        for (addr, m) in self.fars.iter().zip(&self.manners) {
            let (t, first) = (m.lock().unwrap().until(who).map_or(now, |t| t.max(now)), &mut first[failed.get(addr).is_some_and(|t| t.elapsed() < FAILED) as usize]);
            *first = Some(first.map_or(t, |f| f.min(t)));
        }
        first[0].filter(|t| *t < until).or(first[1]).or(first[0]).unwrap_or(now)
    }

    /// Waits for a moment before `until`, if not too many wait already. Returns whether it is there.
    fn waits(&self, moment: Instant, until: Instant) -> bool {
        let long = moment.saturating_duration_since(Instant::now());
        if long.is_zero() || moment >= until {
            return long.is_zero();
        }
        let may = self.waiting.fetch_add(1, Relaxed) < WAITING;
        if may {
            std::thread::sleep(long);
        }
        self.waiting.fetch_sub(1, Relaxed);
        may
    }

    /// Waits for a view after that of this block, where one is to be expected before `until`.
    fn next_view(&self, after: &Word, until: Instant) -> bool {
        loop {
            match self.newest() {
                Some(v) if v.hash() != *after => return true,
                Some(v) if shard_base::now_ns().saturating_sub(v.heard) < BRINGS.1.as_nanos() as u64 => {}
                _ => return false,
            }
            if !self.waits(Instant::now() + Duration::from_millis(30), until) {
                return false;
            }
        }
    }

    /// Fetches, proved, what a view lacks. What is told "less often" is put again in parts of half as many contracts, down to one
    /// by one, and what was too much for any question ([`Size`]) is put so at once; where all that are well are left alone for a
    /// moment, that is waited for: all of it takes some seconds at the most.
    fn fetch(&self, view: &View, missing: &Keys, until: Instant) -> Result<(), Refusal> {
        // (a block's hash is nothing that is proved so)
        let (mut rest, until) = (Keys { hashes: BTreeSet::new(), ..missing.clone() }, until.min(Instant::now() + WAIT));
        // how often in a row this one was told so; and of how many contracts its parts are at the most, whatever others' are
        let (mut row, mut most) = (0, usize::MAX);
        while !rest.is_empty() {
            let mut got = Err(Miss::Slower);
            if self.waits(self.free(For::Door, until), until) {
                let ((contracts, slots), mut put) = ({ let g = self.size.lock().unwrap(); (g.contracts.most.min(most), g.slots.most) }, false);
                let part = rest.some(contracts, slots);
                let has = (part.accounts.iter().chain(&part.codes).chain(part.slots.keys()).collect::<BTreeSet<_>>().len(), part.slots.values().map(|s| s.len()).sum::<usize>());
                got = self.asked(For::Door, 0, until, |far, wait| {
                    put = true;
                    view.fetch(far, &part, wait)
                });
                match got {
                    Ok(()) => {
                        row = 0;
                        self.size.lock().unwrap().answered(has.0, has.1, Instant::now());
                    }
                    // (another's question may have closed the door between: then this one was not put at all)
                    Err(Miss::Slower) if put => {
                        (row, most) = (row + 1, has.0.div_ceil(2));
                        self.size.lock().unwrap().refused(has.0, has.1, row > 1, Instant::now());
                    }
                    _ => {}
                }
                if got == Err(Miss::Slower) && self.waits(Instant::now() + MOMENT, until) {
                    rest.join(part);
                    continue;
                }
            }
            got.map_err(|m| Refusal::from((-32010, format!("not held, and not to be had with a proof at this moment: {m}"))))?;
        }
        Ok(())
    }

    /// What was read is in use; and what of it is not held is taken in with one of the next views, while there is room.
    fn keep(&self, view: &View, read: &Keys) {
        let now = Instant::now();
        let (mut used, mut uses, mut wanted) = (self.used.lock().unwrap(), self.uses.lock().unwrap(), self.wanted.lock().unwrap());
        let mut contracts = self.most.load(Relaxed).saturating_sub(view.pieces.len() + self.lacks.load(Relaxed) + wanted.len());
        let mut slots = SLOTS.saturating_sub(view.slots() + wanted.values().map(|s| s.len()).sum::<usize>());
        for a in read.accounts.iter().chain(read.slots.keys()) {
            let piece = view.pieces.get(a);
            let of = || read.slots.get(a).into_iter().flatten();
            let new: BTreeSet<Word> = of().filter(|s| piece.is_none_or(|p| !p.follows(s))).copied().collect();
            let another = (piece.is_none() && !wanted.contains_key(a)) as usize;
            if another > contracts || new.len() > slots {
                continue; // (it was answered, and will be again, fetched each time)
            }
            (contracts, slots) = (contracts - another, slots - new.len());
            used.insert(*a, now);
            uses.extend(of().map(|s| ((*a, *s), now)));
            if piece.is_none() || !new.is_empty() {
                wanted.entry(*a).or_default().extend(new);
            }
        }
    }

    /// One account or one slot, of a view: held, or fetched.
    fn state(&self, view: &View, a: Address, slot: Option<Word>, until: Instant) -> Result<(), Refusal> {
        let read = Keys { accounts: [a].into(), slots: slot.map(|s| (a, [s].into())).into_iter().collect(), ..Keys::default() };
        let lacks = view.account(&a).is_none() || slot.is_some_and(|s| view.slot(&a, &s).is_none());
        let got = if lacks { self.fetch(view, &read, until) } else { Ok(()) };
        // (what was not to be had now comes with one of the next views, if there is room: whoever asks again finds it)
        self.keep(view, &read);
        got
    }

    /// The state ahead of the proofs, where `pending` is asked for and transactions are run here.
    fn ahead_of(&self, tag: Option<&str>) -> Option<Arc<Next>> {
        self.next.read().unwrap().clone().filter(|_| tag == Some("pending"))
    }

    /// What an account's next transaction is numbered: `next` by the view, or more by those of its own heard in the blocks
    /// after it, and by what it authorized in anybody's (EIP-7702). And when the last of these was heard (0: none was).
    fn next_nonce(&self, v: &View, a: &Address, mut next: u64) -> (u64, u64) {
        let (mut came, mut looks) = (0, AUTHORIZED);
        for (b, t) in self.heads.since(v.number()).iter().flat_map(|b| b.txs.iter().map(move |t| (b, t))) {
            // (whose it is takes a signature's check: only where its number may be the account's last, its next, or some after
            // those that were not heard)
            let near = crate::txs::nonce_of(t).is_some_and(|n| (next.saturating_sub(1)..next.saturating_add(64)).contains(&n));
            if let Some(t) = near.then(|| crate::txs::read(t, self.chain)).flatten().filter(|t| t.from == *a) {
                (next, came) = (next.max(t.nonce + 1), b.heard);
            }
            // (its sender's number is used first; and of an authorization something comes only if its number is the next just then)
            for x in crate::txs::authorizations(t, self.chain) {
                if x.number == next && looks > 0 {
                    looks -= 1;
                    if x.by() == Some(*a) {
                        (next, came) = (next + 1, b.heard);
                    }
                }
            }
        }
        (next, came)
    }

    /// Runs a call on a view (`next`: with what the transactions after it wrote): again and again while it lacks
    /// something, all it lacks fetched at once each time.
    pub fn call(&self, view: &View, next: Option<&Next>, call: &Call, until: Instant) -> Result<(shard_evm::Ran, usize), Refusal> {
        let mut env = view.env(self.chain, self.nitro);
        if let Some(n) = next {
            (env.time, env.number, env.base_fee) = (n.time, if self.nitro { n.l1_block } else { n.block }, n.base_fee.unwrap_or(env.base_fee));
        }
        (env.floor, env.tips) = (env.floor && (!self.nitro || self.floor.load(Relaxed)), !self.nitro || self.tips.load(Relaxed));
        let own = |a: &Address| self.nitro && crate::part::arbos(a).is_some();
        let keep = |k: Keys| self.keep(view, &Keys { accounts: k.accounts.into_iter().filter(|a| !own(a)).collect(), slots: self.not_whole(view, k.slots), ..k });
        // (a Nitro chain's BLOCKHASH is of Ethereum's blocks: not known here)
        // (what was run ahead of the view was heard block after block)
        let hashes = |n: u64| match next {
            _ if self.nitro => None,
            Some(x) if (view.number()..x.block).contains(&n) => self.heads.hash_of(n),
            _ => self.heads.before(view.number(), &view.head.block.parent, n),
        };
        for pass in 1..=PASSES {
            if Instant::now() >= until {
                return refuse(-32010, "the call took all the time a request has: what it read is held from now on, if there is room: ask again");
            }
            let state = StateOf { view, nitro: self.nitro, chain: self.chain, hashes: &hashes, over: next.map(|n| &n.over), leaning: false, number: next.map(|n| n.block), foreign: Default::default() };
            let ran = {
                let Some(_place) = self.runs.place(until) else {
                    return refuse(-32010, format!("{RUNS} calls are run at a time, and others took all the time that this one had: ask again"));
                };
                shard_evm::run(&state, &env, call)
            };
            let ran = ran.map_err(|e| Refusal::from((-32000, e)))?;
            if ran.missing.is_empty() {
                if let Some(what) = state.foreign.get() {
                    return refuse(-32005, format!("the call needs {what}: it is not run here"));
                }
                if ran.unpriced {
                    return refuse(-32005, "the call asks what a blob costs (BLOBBASEFEE): by what rule this chain prices its excess is not known here");
                }
                if matches!(&ran.out, Out::Returned(b) | Out::Reverted(b) if b.len() > RETURNED) {
                    return refuse(-32005, format!("the call hands back more than {RETURNED} bytes"));
                }
                keep(ran.read.clone());
                return Ok((ran, pass));
            }
            let fetch = Keys { hashes: BTreeSet::new(), ..ran.missing.clone() };
            if fetch.is_empty() {
                return refuse(-32005, "the call asks for the hash of a block that is not held");
            }
            let got = self.fetch(view, &fetch, until);
            if got.is_err() || pass == PASSES {
                // (what it lacked and what it had before come with the next views: whoever asks again finds them)
                let mut all = ran.read;
                all.join(fetch);
                keep(all);
            }
            got?;
        }
        refuse(-32010, format!("the call lacked something still after {PASSES} runs: what it read is held from now on, if there is room: ask again"))
    }

    /// One slot of one account, held or fetched, as a number.
    fn number_at(&self, v: &View, a: Address, k: Word, until: Instant) -> Result<u128, Refusal> {
        self.state(v, a, Some(k), until)?;
        let w = v.slot(&a, &k).ok_or(Refusal::from((-32010, "not held".to_string())))?;
        Ok(u128::from_be_bytes(w[16..].try_into().unwrap()))
    }

    /// What a unit of gas costs in the next block, and how that is known: on a Nitro chain the state says it, on an OP Stack
    /// chain it follows from the header; elsewhere it is what the last one took.
    fn next_fee_by(&self, v: &View, until: Instant) -> Result<(u128, &'static str), Refusal> {
        if self.nitro {
            return Ok((self.number_at(v, nitro::ARBOS, nitro::arbos_slot(nitro::NEXT_BASE_FEE), until)?, "state"));
        }
        let next = Header::read(&v.head.raw).and_then(|h| crate::cost::next_base_fee(&h));
        Ok(next.map_or((v.head.block.base_fee as u128, "last block"), |fee| (fee, "header")))
    }

    fn next_fee(&self, v: &View, until: Instant) -> Result<u128, Refusal> {
        self.next_fee_by(v, until).map(|x| x.0)
    }

    /// A call as it is asked for, on this chain; `most`: the gas it has if it names none, and at the most.
    pub(crate) fn call_of(r: &Request, chain: u64, most: u64) -> Result<Call, Refusal> {
        let bad = |w: &str| Refusal::from((-32602, w.to_string()));
        let o = r.params.first().filter(|p| p.starts_with('{')).ok_or_else(|| bad("a call is asked for: {to, data, ..}"))?;
        // (what is not looked at would be an answer to another question)
        for (i, what) in [(2, "state overrides are not read here"), (3, "block overrides are not read here")] {
            if r.params.get(i).is_some_and(|p| p != "null" && p != "{}") {
                return Err(bad(what));
            }
        }
        for (k, what) in [("authorizationList", "an authorization list is not read here"), ("accessList", "an access list is not read here"), ("blobVersionedHashes", "blobs are not read here")] {
            if rpc::member(o, k).is_some_and(|v| v != "null" && v.trim_matches(['[', ']']).trim() != "") {
                return Err(bad(what));
            }
        }
        let field = |k: &str| rpc::member(o, k).filter(|v| *v != "null").map(|v| v.trim_matches('"'));
        let bytes = |v: &str| -> Option<Vec<u8>> {
            let mut b = Vec::new();
            shard_base::put::unhex(v.as_bytes(), &mut b).then_some(b)
        };
        let number = |k: &str| -> Result<Option<Word>, Refusal> { field(k).map(|v| word_of(v).ok_or_else(|| bad(k))).transpose() };
        let small = |w: Word| if w[..16] == [0; 16] { u128::from_be_bytes(w[16..].try_into().unwrap()) } else { u128::MAX };
        // (whoever names a chain asks that one)
        if let Some(c) = number("chainId")?.map(small).filter(|c| *c != chain as u128) {
            return refuse(-32000, format!("chainId does not match node's (have={c}, want={chain})"));
        }
        // (as Geth has it: a price of the old kind, or the most and the tip, each 0 if it is not said)
        let (price, whole, tip) = (number("gasPrice")?.map(small), number("maxFeePerGas")?.map(small), number("maxPriorityFeePerGas")?.map(small));
        if price.is_some() && (whole.is_some() || tip.is_some()) {
            return Err(bad("both gasPrice and (maxFeePerGas or maxPriorityFeePerGas) are given"));
        }
        if tip.unwrap_or(0) > whole.unwrap_or(0) {
            return refuse(-32000, "max priority fee per gas higher than max fee per gas");
        }
        Ok(Call {
            from: field("from").map_or(Some([0; 20]), unhex).ok_or_else(|| bad("from"))?,
            to: field("to").map(|t| unhex(t).ok_or_else(|| bad("to"))).transpose()?,
            data: field("input").or(field("data")).map_or(Some(Vec::new()), bytes).ok_or_else(|| bad("data"))?,
            value: number("value")?.unwrap_or([0; 32]),
            gas: number("gas")?.map_or(most, |g| small(g).min(most as u128) as u64),
            gas_price: price.or(whole).unwrap_or(0),
            tip: price.is_none().then(|| tip.unwrap_or(0)),
            unpaid: false,
            aside: 0,
        })
    }

    /// A call as it is asked for, and what it is to be run on.
    fn asked_call(&self, r: &Request) -> Result<(Call, Arc<View>, Option<Arc<Next>>), Refusal> {
        let call = Self::call_of(r, self.chain, CALL_GAS)?;
        if self.nitro && call.to.is_some_and(|a| nitro::NODE_INTERFACE.contains(&a)) {
            return refuse(-32005, "NodeInterface is no contract of the chain: only Arbitrum's own nodes answer for it");
        }
        let (view, next) = self.at(r.params.get(1).map(String::as_str))?;
        Ok((call, view, next))
    }

    /// What a block tag names: a view, and what is run ahead of it.
    fn at(&self, tag: Option<&str>) -> Result<(Arc<View>, Option<Arc<Next>>), Refusal> {
        match self.ahead_of(tag) {
            Some(n) => Ok((n.on.clone(), Some(n))),
            None => Ok((self.view(tag)?, None)),
        }
    }

    fn answer_call(&self, r: &Request, until: Instant) -> Result<String, Refusal> {
        let (call, view, next) = self.asked_call(r)?;
        let out = self.call(&view, next.as_deref(), &call, until)?.0.out;
        // (where it ended by the bound of this node, and not by its own, that says nothing of the call)
        if call.gas == CALL_GAS && out.out_of_gas() {
            return refuse(-32005, format!("the call ran out of gas: here one has {CALL_GAS} at the most"));
        }
        Ok(data(&returned(out)?))
    }

    /// The gas a transaction needs: the least limit it does not fail at, to 1.5%, looked for by running it; and on a
    /// Nitro chain, where that is paid in gas too, what its bytes cost at the most (as if they did not compress).
    fn estimate(&self, r: &Request, until: Instant) -> Result<u64, Refusal> {
        let (mut call, view, next) = self.asked_call(r)?;
        // (EIP-7825 bounds a transaction's gas on the OP Stack as on Ethereum, and not on Nitro. From Amsterdam on that is not all it may
        // have, and what it is there nobody knows yet)
        let most = if self.nitro || view.env(self.chain, false).amsterdam { CALL_GAS } else { TX_GAS };
        call.gas = call.gas.min(most);
        if call.gas_price > 0 {
            self.state(&view, call.from, None, until)?;
            let has = next.as_ref().and_then(|n| n.over.sure_account(&call.from)).map(|x| x.1).or_else(|| view.account(&call.from).map(|x| word(&x.balance))).unwrap_or_default();
            Self::afford(&mut call, &has)?;
        }
        let run = |gas: u64| self.call(&view, next.as_deref(), &Call { gas, ..call.clone() }, until).map(|x| x.0);
        let least = Self::least_gas(&call, most, &run, &self.codeless(&view))?;
        if !self.nitro {
            return Ok(least);
        }
        let price = self.number_at(&view, nitro::ARBOS, nitro::arbos_slot(nitro::BYTES_PRICE), until)?;
        // (its other fields and its signature: under 180 bytes)
        let bytes = price * 16 * (call.data.len() as u128 + 180) / self.next_fee(&view, until)?.max(1);
        Ok(least.saturating_add(bytes as u64))
    }

    /// Which accounts of a view have no code, where money sent to one costs no more than that (on a Nitro chain it does).
    fn codeless<'a>(&'a self, view: &'a View) -> impl Fn(&Address) -> bool + 'a {
        move |to| !self.nitro && view.account(to).is_some_and(|x| !x.has_code())
    }

    /// A limit that the sender could not pay for is none it can have (`has`: its balance).
    pub(crate) fn afford(call: &mut Call, has: &Word) -> Result<(), Refusal> {
        let small = |w: &Word| if w[..16] == [0; 16] { u128::from_be_bytes(w[16..].try_into().unwrap()) } else { u128::MAX };
        let Some(left) = small(has).checked_sub(small(&call.value)) else { return refuse(-32000, "insufficient funds for transfer: the sender has less than it sends") };
        call.gas = call.gas.min((left / call.gas_price.max(1)).min(u64::MAX as u128) as u64);
        Ok(())
    }

    /// The least limit a call does not fail at, to 1.5% (`most`: what any may have; `run`: the call with such a limit; `codeless`:
    /// whether an account it read has no code, and money sent there costs what it costs).
    pub(crate) fn least_gas(call: &Call, most: u64, run: &dyn Fn(u64) -> Result<shard_evm::Ran, Refusal>, codeless: &dyn Fn(&Address) -> bool) -> Result<u64, Refusal> {
        let ran = match run(call.gas) {
            Err(Refusal { code: -32000, why, .. }) if call.gas < most => return refuse(-32000, format!("{why} (with a limit of {} gas: what was asked for, or what the sender can pay for)", call.gas)),
            ran => ran?,
        };
        if ran.out.out_of_gas() {
            return refuse(-32000, format!("gas required exceeds allowance ({})", call.gas));
        }
        returned(ran.out)?;
        Self::least_from(call, ran.gas, run, codeless)
    }

    /// The same of a call that did not fail with the limit it has, and used so much gas then.
    fn least_from(call: &Call, used: u64, run: &dyn Fn(u64) -> Result<shard_evm::Ran, Refusal>, codeless: &dyn Fn(&Address) -> bool) -> Result<u64, Refusal> {
        let plain = call.data.is_empty() && call.to.as_ref().is_some_and(codeless);
        if plain && run(used).is_ok_and(|x| matches!(x.out, Out::Returned(_))) {
            return Ok(used);
        }
        // (what it used may be less than it needs: some is given back at its end, and a call within is given 63/64)
        let (mut low, mut high) = (used.saturating_sub(1), call.gas);
        let mut mid = (used + 2300) * 64 / 63;
        while low + 1 < high && (high - low) as u128 * 1000 > high as u128 * 15 {
            let gas = mid.clamp(low + 1, high - 1);
            match run(gas) {
                Ok(x) if matches!(x.out, Out::Returned(_)) => high = gas,
                // (one whose limit does not cover what it costs to begin is not begun)
                Ok(_) | Err(Refusal { code: -32000, .. }) => low = gas,
                Err(e) => return Err(e),
            }
            mid = (low + (high - low) / 2).min(low.saturating_mul(2));
        }
        Ok(high)
    }

    /// A pool's own words, as the contract that the pools' readers read. None: not all of them are held (and what is not
    /// held is not told as nothing).
    fn pool(&self, view: &View, next: Option<&Next>, d: &Def) -> Option<Contract> {
        let mut c = Contract::new(d.holder);
        for k in d.stated() {
            let v = next.and_then(|n| n.over.sure(&d.holder, &k)).or_else(|| view.slot(&d.holder, &k))?;
            c.set_slot(&k, &v);
        }
        Some(c)
    }

    /// Runs the feed's transactions on the newest view as they come, for as long as the process runs.
    /// (`explain`: a line is written there of every view whose forecast was not right: what it said, what is.)
    fn run_ahead(self: &Arc<Self>, list: &[Address], tokens: &Tokens, near: usize, explain: Option<std::fs::File>) {
        // what transactions lacked is fetched by others, so that nothing waits for it here
        let (fetched, errands): (Arc<Mutex<Known>>, Arc<Errands>) = Default::default();
        for _ in 0..3 {
            let (node, fetched, errands) = (self.clone(), fetched.clone(), errands.clone());
            std::thread::spawn(move || loop {
                errands.wait();
                let room = loop {
                    match node.room() {
                        r if r >= 1.0 => break r,
                        _ => std::thread::sleep(Duration::from_millis(50)),
                    }
                };
                let until = Instant::now() + 2 * WAIT;
                match errands.take(room) {
                    Some(Errand::Fetch(keys)) => {
                        // (whoever is left to ask may be behind the one that gives the views)
                        for v in node.newest_and_older() {
                            match node.asked(For::Ahead, calls_of(&keys), until, |far, wait| v.fetch(far, &keys, wait)) {
                                Err(Miss::NoBlock) => continue,
                                Ok(()) => ahead::learn(&mut fetched.lock().unwrap(), &v, &keys),
                                Err(_) => {}
                            }
                            break;
                        }
                    }
                    Some(Errand::Missed(a, from, to)) => {
                        // whose transaction it was: by the blocks' receipts, where these are here; else by the contract's logs (a hint,
                        // not a proof: it says what to run, and only transactions of these blocks are taken from it, a few)
                        let txs: Vec<Vec<u8>> = match node.touched.as_ref().and_then(|t| t.logged(&a, from, to, &node.heads)) {
                            Some(places) => places.into_iter().filter_map(|(n, i)| node.heads.of(n)?.txs.get(i).cloned()).collect(),
                            None => {
                                let p = format!("{{\"address\":\"0x{}\",\"fromBlock\":\"0x{from:x}\",\"toBlock\":\"0x{to:x}\"}}", hex(&a));
                                let Ok(logs) = node.asked(For::Logs, A_REQUEST + 1, until, |far, wait| far.one("eth_getLogs", p.clone(), wait)) else { continue };
                                let hashes: BTreeSet<Word> = Val::parse(logs.as_bytes()).into_iter().flat_map(|(v, _)| v.items()).filter_map(|l| word_of(std::str::from_utf8(l.get("transactionHash")?.str()?).ok()?)).collect();
                                hashes.iter().filter_map(|h| node.heads.tx_in(h, from, to)).collect()
                            }
                        };
                        let to = txs.iter().filter_map(|t| ahead::to_of(t)).take(LEADS.0);
                        fetched.lock().unwrap().leads.extend(to);
                    }
                    None => {}
                }
            });
        }
        let held = list.iter().copied().collect();
        let tokens = tokens.list.iter().map(|t| t.address).filter(|a| *a != [0; 20]).collect();
        let runner = Runner { chain: self.chain, nitro: self.nitro, floor: true, tips: true, held, tokens, near: Default::default(), leads: Default::default(), known: Known::default() };
        let node = self.clone();
        std::thread::spawn(move || {
            let first = loop {
                match node.newest() {
                    Some(v) => break v,
                    None if STOP.load(Relaxed) => return,
                    None => std::thread::sleep(Duration::from_millis(20)),
                }
            };
            let mut runs = Runs::new(node, runner, near, first, errands, fetched, explain);
            while !STOP.load(Relaxed) {
                runs.turn();
            }
        });
    }

    /// Keeps to what a Nitro chain's switches say of the price of data and of tips, read with a proof: at the start, then
    /// every five minutes.
    fn watch_switches(self: &Arc<Self>) {
        let (node, floor, tips) = (self.clone(), nitro::arbos_slot(nitro::FEATURES), nitro::arbos_top(nitro::TIPS));
        std::thread::spawn(move || {
            let mut told = None;
            while !STOP.load(Relaxed) {
                let is = node.newest().and_then(|v| {
                    node.fetch(&v, &Keys { slots: [(nitro::ARBOS, [floor, tips].into())].into(), ..Keys::default() }, Instant::now() + 2 * WAIT).ok()?;
                    Some((v.slot(&nitro::ARBOS, &floor)?[31] & 1 == 1, v.slot(&nitro::ARBOS, &tips)? != [0; 32]))
                });
                if let Some(is) = is.filter(|is| told != Some(*is)) {
                    node.floor.store(is.0, Relaxed);
                    node.tips.store(is.1, Relaxed);
                    println!("ArbOS's switches: a transaction's data has {} (EIP-7623), and tips are {}", if is.0 { "its least price" } else { "no least price" }, if is.1 { "taken" } else { "not taken" });
                    told = Some(is);
                }
                std::thread::sleep(Duration::from_secs(if is.is_some() { 300 } else { 2 }));
            }
        });
    }
}

/// How many of something (contracts, or slots) one question of the door's may ask for, as far as is known.
struct Bound {
    most: usize,
    /// The most that was answered of late (within `LATER`), and the last that was too much, each with when.
    borne: Option<(usize, Instant)>,
    over: Option<(usize, Instant)>,
}

impl Bound {
    fn of_late(x: Option<(usize, Instant)>, now: Instant) -> Option<usize> {
        x.filter(|x| now.saturating_duration_since(x.1) < LATER).map(|x| x.0)
    }

    /// So many were answered. Were they as many as may be, the next may be twice as many: but for `LATER` not as many as were
    /// too much.
    fn answered(&mut self, n: usize, now: Instant) {
        if Self::of_late(self.borne, now).is_none_or(|b| n >= b) {
            self.borne = Some((n, now));
        }
        let twice = self.most.saturating_mul(2);
        if n >= self.most && Self::of_late(self.over, now).is_none_or(|o| twice < o) {
            self.most = twice;
        }
    }

    fn halve(&mut self, n: usize, now: Instant) {
        (self.most, self.over) = (n.div_ceil(2), Some((n, now)));
    }
}

/// How much one question of the door's may ask for at once.
struct Size {
    contracts: Bound,
    slots: Bound,
}

impl Default for Size {
    fn default() -> Size {
        let any = || Bound { most: usize::MAX, borne: None, over: None };
        Size { contracts: any(), slots: any() }
    }
}

impl Size {
    fn answered(&mut self, contracts: usize, slots: usize, now: Instant) {
        self.contracts.answered(contracts, now);
        self.slots.answered(slots, now);
    }

    /// One was told "less often": the next has half of what it was mostly made of. But one that was small, or no larger than
    /// another that was answered of late, was asked too soon and not for too much, unless the same is told so `again`: that
    /// says nothing of a larger one. And one that is as small as they come never does.
    fn refused(&mut self, contracts: usize, slots: usize, again: bool, now: Instant) {
        // (a contract is two calls, and so many slots of it are one)
        let few = 2 * HEAVY * contracts;
        let (of, n, least) = if slots > few { (&mut self.slots, slots, few) } else { (&mut self.contracts, contracts, SMALL) };
        let soon = !again && (n <= 2 * least || Bound::of_late(of.borne, now).is_some_and(|b| n <= b));
        if n > least && !soon {
            of.halve(n, now);
        }
    }
}

/// What it costs to ask for these with their proofs ([`View::fetch`]), in calls: a proof for each contract, the code of each
/// that is new; many slots are as good as some more, and so is the request itself.
fn calls_of(k: &Keys) -> usize {
    let new: BTreeSet<&Address> = k.accounts.iter().chain(&k.codes).collect();
    A_REQUEST + new.len() + new.iter().copied().chain(k.slots.keys()).collect::<BTreeSet<_>>().len() + k.slots.values().map(|s| s.len()).sum::<usize>() / HEAVY
}

/// Something to be fetched for the runner.
enum Errand {
    /// What transactions lacked.
    Fetch(Keys),
    /// A contract that changed and of which nothing was said, in the blocks from the first to the second.
    Missed(Address, u64, u64),
}

/// All that is to be fetched for it: what is wanted within a moment is joined, so that one question brings what many
/// transactions lacked.
#[derive(Default)]
struct Errands {
    asked: Mutex<(VecDeque<(Instant, Keys)>, VecDeque<(Address, u64, u64)>)>,
    some: Condvar,
}

impl Errands {
    fn fetch(&self, keys: Keys) {
        let (mut g, now) = (self.asked.lock().unwrap(), Instant::now());
        match g.0.back_mut() {
            Some((t, k)) if now.saturating_duration_since(*t) < WAITED.1 => k.join(keys),
            _ => g.0.push_back((now, keys)),
        }
        drop(g);
        self.some.notify_one();
    }

    fn missed(&self, a: Address, from: u64, to: u64) {
        let mut g = self.asked.lock().unwrap();
        g.1.push_back((a, from, to));
        if g.1.len() > 4 {
            g.1.pop_front();
        }
        drop(g);
        self.some.notify_one();
    }

    /// Waits until there is anything to do.
    fn wait(&self) {
        let mut g = self.asked.lock().unwrap();
        while g.0.is_empty() && g.1.is_empty() {
            g = self.some.wait(g).unwrap();
        }
    }

    /// As much of it as one question of some `calls` holds, the last wanted first: where less may be asked than is wanted,
    /// that is what may still be here in time, and what waited too long is let go. (None: others have done it.)
    fn take(&self, calls: f64) -> Option<Errand> {
        let mut g = self.asked.lock().unwrap();
        if let Some((a, from, to)) = g.1.pop_front() {
            return Some(Errand::Missed(a, from, to));
        }
        g.0.retain(|(t, _)| t.elapsed() < WAITED.0);
        // (a contract is two calls, where it is new)
        let (mut all, mut contracts, mut slots) = (Keys::default(), (calls as usize / 2).clamp(A_FEW, A_QUESTION.0), A_QUESTION.1);
        while let Some((t, mut keys)) = g.0.pop_back() {
            let some = keys.some(contracts, slots);
            contracts -= some.accounts.iter().chain(&some.codes).chain(some.slots.keys()).collect::<BTreeSet<_>>().len();
            slots -= some.slots.values().map(|s| s.len()).sum::<usize>();
            all.join(some);
            if !keys.is_empty() {
                g.0.push_back((t, keys));
                break;
            }
        }
        // (another may do the rest meanwhile)
        if !g.0.is_empty() {
            self.some.notify_one();
        }
        Some(all).filter(|k| !k.is_empty()).map(Errand::Fetch)
    }
}

/// What runs the feed's transactions ahead of the proofs: one thread's own.
struct Runs {
    node: Arc<Node>,
    runner: Runner,
    /// How many contracts beside the held ones may be followed.
    near: usize,
    next: Next,
    book: Book,
    errands: Arc<Errands>,
    /// What was fetched since it was last looked at.
    fetched: Arc<Mutex<Known>>,
    explain: Option<std::fs::File>,
    /// The transactions that may matter, by their block: its number and hash.
    read: BTreeMap<(u64, Word), Vec<crate::txs::Tx>>,
    /// The last block looked at, run or not.
    looked: u64,
    /// The blocks run on this view, their numbers and hashes; what each wrote.
    ran: Vec<(u64, Word)>,
    wrote: VecDeque<(u64, shard_evm::Writes)>,
    /// Slots not held that transactions on the held contracts read; when those in use were last looked at.
    needed: HashMap<(Address, Word), Need>,
    again: Instant,
    /// When a kind of thing was last asked for.
    asked_at: HashMap<u64, Instant>,
    /// How long after they were heard blocks were run (ms); how each transaction went: exact, on a guess, not at all.
    lags: VecDeque<f64>,
    went: [u64; 3],
    went_of: HashMap<Word, (Went, String)>,
    last_missed: String,
    missed_at: Option<Instant>,
}

impl Runs {
    fn new(node: Arc<Node>, runner: Runner, near: usize, first: Arc<View>, errands: Arc<Errands>, fetched: Arc<Mutex<Known>>, explain: Option<std::fs::File>) -> Runs {
        let next = Runs::on(&node, first, 0);
        Runs { node, runner, near, next, book: Book::default(), errands, fetched, explain, read: Default::default(), looked: 0, ran: Vec::new(), wrote: Default::default(), needed: Default::default(), again: Instant::now(), asked_at: Default::default(), lags: Default::default(), went: [0; 3], went_of: Default::default(), last_missed: String::new(), missed_at: None }
    }

    /// Nothing run yet on a view. `l1`: Ethereum's block in it, where the feed no more remembers it.
    fn on(node: &Node, v: Arc<View>, l1: u64) -> Next {
        let (time, l1) = (v.head.block.time, node.heads.of(v.number()).map_or(l1, |s| s.l1_block));
        Next::of(v, time, l1)
    }

    /// Everything after the view is to be run again.
    fn begin(&mut self) {
        self.next = Runs::on(&self.node, self.next.on.clone(), self.next.l1_block);
        self.wrote.clear();
        self.ran.clear();
    }

    fn turn(&mut self) {
        self.node.heads.wait_news(self.next.block.max(self.looked), Duration::from_millis(50));
        (self.runner.floor, self.runner.tips) = (self.node.floor.load(Relaxed), self.node.tips.load(Relaxed));
        let v = self.node.newest().unwrap_or_else(|| self.next.on.clone());
        if self.next.on.round != v.round {
            // blocks whose proof came before they were run here are run all the same, on the view before: what they wrote
            // to contracts that are followed and not held would be lost
            if v.number() <= self.next.block + AHEAD {
                self.heard(Some(v.number()));
            }
            self.view(v);
        }
        self.take_fetched();
        self.look_again();
        self.heard(None);
        self.glance();
        self.tell();
    }

    /// The blocks heard that were not run -- so far after the view that what is said of them is worth little, and costs more
    /// with each: whether anything in them may have reached what is held.
    fn glance(&mut self) {
        let from = self.next.block.max(self.looked);
        if self.node.heads.newest().is_none_or(|(n, _)| n <= from) {
            return;
        }
        for b in self.node.heads.since(from) {
            if b.txs.is_empty() || self.runner.of_block(&b.txs).1 {
                self.node.reached.fetch_max(b.number, Relaxed);
            }
            self.looked = b.number;
        }
    }

    /// The blocks heard and not run yet. `proved`: only those up to this one, whose state is proved already: nothing is
    /// forecast of them.
    fn heard(&mut self, proved: Option<u64>) {
        let (v, heads) = (&self.next.on, &self.node.heads);
        let last = proved.unwrap_or(v.number() + AHEAD);
        if !heads.still(v.number(), &self.ran) {
            // another block is where one was run, or one has come late: what was run is not what the chain did
            self.begin();
            self.book.unsay();
            self.looked = 0;
        }
        if self.next.block >= last || self.node.heads.dead(self.next.on.number(), &self.next.on.hash()) {
            return;
        }
        for b in self.node.heads.since(self.next.block).into_iter().take_while(|b| b.number <= last) {
            let key = (b.number, b.hash);
            let first = !self.read.contains_key(&key);
            if first {
                let (txs, may) = self.runner.of_block(&b.txs);
                // (of a block that came by way of Ethereum nobody says what is in it)
                if may || b.txs.is_empty() {
                    self.node.reached.fetch_max(b.number, Relaxed);
                }
                self.read.insert(key, txs);
            }
            let txs = self.read[&key].clone();
            let at = In { block: b.number, time: b.time, l1_block: b.l1_block };
            let mut all = shard_evm::Writes::default();
            for tx in &txs {
                let wrote = self.run(tx, at, first);
                self.node.seen.ran(b.number, tx.hash, &wrote, |a| self.runner.held.contains(a));
                all.join(wrote);
            }
            self.wrote.push_back((b.number, all));
            self.ran.push(key);
            let n = &mut self.next;
            (n.block, n.time, n.l1_block, n.heard, n.made) = (b.number, b.time, b.l1_block, b.heard, shard_base::now_ns());
            if proved.is_some() {
                continue;
            }
            self.book.say(n, &self.runner.held);
            let told: Written = n.over.slots.iter().filter(|(a, _)| n.on.pieces.contains_key(*a)).map(|(a, s)| (*a, s.clone())).collect();
            {
                let mut g = self.node.beliefs.lock().unwrap();
                g.push_back((n.on.round, b.number, Arc::new(told)));
                if g.len() > 4 * AHEAD as usize {
                    g.pop_front();
                }
            }
            if first {
                self.lags.push_back((n.made - n.heard) as f64 / 1e6);
                if self.lags.len() > 600 {
                    self.lags.pop_front();
                }
            }
        }
    }

    /// One transaction, run on what came before it: what it wrote. `first`: it was not run before (on another view).
    fn run(&mut self, tx: &crate::txs::Tx, at: In, first: bool) -> shard_evm::Writes {
        let mut how = ahead::How::default();
        let (went, lacked) = self.runner.run(&mut self.next, tx, at, &mut how);
        let now = Instant::now();
        if first {
            self.went[went as usize] += 1;
        }
        if first && how.read.iter().any(|a| self.runner.held.contains(a)) {
            if let Some(t) = tx.to.and_then(|to| self.runner.leads.get_mut(&to)) {
                *t = now;
            }
            for (a, k) in how.leaned {
                if let Some(t) = self.runner.near.get_mut(&a) {
                    *t = now;
                }
                let x = self.needed.entry((a, k)).or_insert(Need { times: 0, last: now, due: now + AGAIN.0, every: AGAIN.0 });
                (x.times, x.last) = (x.times + 1, now);
                if x.times >= NEEDED && self.runner.near.len() < self.near && !self.runner.tokens.contains(&a) && self.runner.known.accounts.get(&a).is_some_and(|x| x.is.has_code()) {
                    self.runner.near.insert(a, now);
                }
            }
            if self.needed.len() > 50_000 {
                self.needed.retain(|_, x| x.last.elapsed() < Duration::from_secs(60));
            }
        }
        if self.explain.is_some() {
            self.went_of.insert(tx.hash, (went, how.why));
        }
        let many = lacked.accounts.len() + lacked.codes.len() + lacked.slots.values().map(|s| s.len()).sum::<usize>();
        if many == 0 || many > LACKED {
            return how.wrote;
        }
        // (one kind of thing is asked for once in a while, not once a transaction)
        let id = u64::from_be_bytes(keccak256(format!("{lacked:?}").as_bytes())[..8].try_into().unwrap());
        if self.asked_at.get(&id).is_none_or(|t| t.elapsed() > Duration::from_secs(20)) {
            if self.asked_at.len() > 10_000 {
                self.asked_at.clear();
            }
            self.asked_at.insert(id, now);
            self.errands.fetch(lacked);
        }
        how.wrote
    }

    /// A view proved: what was said of its block is held against it, and what comes after is run on it.
    fn view(&mut self, v: Arc<View>) {
        let n = &self.next;
        for a in self.book.proved(&n.on, &v, &self.runner.held) {
            self.last_missed = format!("0x{} at {}", hex(&a), v.number());
            if self.missed_at.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
                self.missed_at = Some(Instant::now());
                self.errands.missed(a, n.on.number() + 1, v.number());
            }
        }
        self.explain(&v);
        self.read.retain(|(b, _), _| *b > v.number());
        self.node.beliefs.lock().unwrap().retain(|(round, _, _)| *round >= v.round);
        if self.went_of.len() > 20_000 {
            self.went_of.clear();
        }
        // what is not held is taken to be as the runs up to this block left it; what came after is run again
        for (b, w) in self.wrote.drain(..).filter(|(b, _)| *b <= v.number()) {
            self.runner.known.follow(b, &w);
        }
        self.next = Runs::on(&self.node, v, self.next.l1_block);
        self.ran.clear();
    }

    /// A line of a view whose forecast was not right, where that was asked for.
    fn explain(&mut self, v: &View) {
        let (Some(f), false) = (&mut self.explain, self.book.last.is_empty()) else { return };
        use std::io::Write;
        let (from, to) = (self.next.on.number(), v.number());
        let txs: Vec<String> = self
            .read
            .range((from + 1, [0; 32])..(to + 1, [0; 32]))
            .flat_map(|((b, _), t)| t.iter().map(move |t| (b, t)))
            .map(|(b, t)| {
                let went = self.went_of.get(&t.hash);
                format!("{{\"block\":{b},\"hash\":{},\"to\":{},\"went\":\"{:?}\",\"how\":{}}}", data(&t.hash), data(&t.to.unwrap_or_default()), went.map(|w| w.0), text(went.map_or("", |w| &w.1)))
            })
            .collect();
        let all: usize = self.node.heads.since(from).iter().filter(|b| b.number <= to).map(|b| b.txs.len()).sum();
        let slot = |(k, was, told, is): &(Word, Word, Option<Word>, Word)| format!("{{\"slot\":{},\"was\":{},\"told\":{},\"is\":{}}}", data(k), data(was), told.map_or("null".into(), |t| data(&t)), data(is));
        let off: Vec<String> = self.book.last.iter().map(|(a, s)| format!("{{\"address\":{},\"slots\":[{}]}}", data(a), s.iter().map(slot).collect::<Vec<_>>().join(","))).collect();
        let _ = writeln!(f, "{{\"from\":{from},\"to\":{to},\"all_txs\":{all},\"txs\":[{}],\"off\":[{}]}}", txs.join(","), off.join(","));
    }

    /// What was fetched since is known from now on, and what was run without it is run again.
    fn take_fetched(&mut self) {
        let Ok(mut k) = self.fetched.try_lock() else { return };
        if !(k.accounts.is_empty() && k.slots.is_empty()) {
            self.next = Runs::on(&self.node, self.next.on.clone(), self.next.l1_block);
            self.wrote.clear();
            self.ran.clear();
        }
        let (now, needed) = (Instant::now(), &mut self.needed);
        self.runner.lead(k.leads.drain(), LEADS.1);
        self.runner.known.take(&mut k, |key, right| {
            if let Some(x) = needed.get_mut(key) {
                x.every = if right == Some(true) { (x.every * 2).min(AGAIN.1) } else { AGAIN.0 };
                // (one that was old when it came is due at once)
                x.due = if right.is_some() { now + x.every } else { now };
            }
        });
    }

    /// Slots that are in use, not held, and were not looked at for a while are fetched again, all of them at once.
    fn look_again(&mut self) {
        if self.again.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.again = Instant::now();
        self.runner.let_go(ahead::STALE);
        let (now, runner) = (self.again, &self.runner);
        let followed = |a: &Address| runner.near.contains_key(a) || runner.tokens.contains(a);
        let mut due: Vec<(&(Address, Word), &mut Need)> = self.needed.iter_mut().filter(|((a, _), x)| x.times >= NEEDED && x.due <= now && x.last.elapsed() < Duration::from_secs(60) && followed(a)).collect();
        if due.iter().map(|(_, x)| x.due.elapsed()).max().is_some_and(|late| late > AGAIN.0 / 2 || due.len() >= AT_ONCE) {
            due.sort_by_key(|(_, x)| x.due);
            let mut keys = Keys::default();
            for ((a, k), x) in due.into_iter().take(AT_ONCE) {
                keys.slots.entry(*a).or_default().insert(*k);
                x.due = now + x.every;
            }
            self.errands.fetch(keys);
        }
    }

    fn tell(&self) {
        *self.node.next.write().unwrap() = Some(Arc::new(self.next.clone()));
        let score = |s: &ahead::Score| format!("\"proved\":{},\"right\":{},\"wrong\":{},\"missed\":{},\"vain\":{}", s.blocks, s.right, s.wrong, s.missed, s.vain);
        let (k, [exact, guessed, unknown]) = (&self.runner.known, self.went);
        *self.node.forecast.lock().unwrap() = format!(
            "{{\"block\":{},\"after_ms\":{{\"p50\":{:.2},\"p90\":{:.2}}},\"exact\":{exact},\"guessed\":{guessed},\"unknown\":{unknown},{},\"lately\":{{{}}},\"last_missed\":{},\"leads\":{},\"near\":{},\"known\":{},\"followed\":{{\"right\":{},\"wrong\":{}}}}}",
            self.next.block, at_share(&self.lags, 0.5), at_share(&self.lags, 0.9), score(&self.book.score), score(&self.book.lately()), text(&self.last_missed), self.runner.leads.len(), self.runner.near.len(), k.accounts.len() + k.slots.len(), k.kept, k.lost
        );
    }
}

/// A header as a node says a block. `txs`: the hashes of its transactions as they were heard; `whole`: these are all of
/// them. (On a Nitro chain the first, ArbOS's own, is never among them, nor is anything that came by way of Ethereum.
/// Clients read `transactions` whether they want it or not: it is there, and `transactionsWhole` says what it is.)
fn block_json(raw: &[u8], hash: &Word, txs: &[Word], whole: bool) -> String {
    let h = Header::read(raw).expect("a header that was read");
    const NAMES: [(&str, bool); 23] = [
        ("parentHash", false),
        ("sha3Uncles", false),
        ("miner", false),
        ("stateRoot", false),
        ("transactionsRoot", false),
        ("receiptsRoot", false),
        ("logsBloom", false),
        ("difficulty", true),
        ("number", true),
        ("gasLimit", true),
        ("gasUsed", true),
        ("timestamp", true),
        ("extraData", false),
        ("mixHash", false),
        ("nonce", false),
        ("baseFeePerGas", true),
        ("withdrawalsRoot", false),
        ("blobGasUsed", true),
        ("excessBlobGas", true),
        ("parentBeaconBlockRoot", false),
        ("requestsHash", false),
        ("blockAccessListHash", false),
        ("slotNumber", true),
    ];
    let fields = NAMES.iter().zip(&h.fields).map(|((name, number), f)| {
        let v = hex(f.body);
        let v = if *number { format!("0x{}", if v.is_empty() { "0" } else { v.trim_start_matches('0') }) } else { format!("0x{v}") };
        format!("\"{name}\":\"{v}\"")
    });
    // (the root of no transactions at all: there are none to be told)
    let whole = whole || h.fields[4].body == shard_trie::EMPTY_ROOT;
    let txs = txs.iter().map(|h| data(h)).collect::<Vec<_>>().join(",");
    format!("{{\"hash\":{},{},\"transactions\":[{txs}],\"transactionsWhole\":{whole}}}", data(hash), fields.collect::<Vec<_>>().join(","))
}

impl Answers for Node {
    /// What a question at `latest` lacks and nobody proves at this moment is wanted from then on, and comes with one of the next
    /// views: so where these come it is asked again of the next one, for a moment. (Of a far side that proves only its newest
    /// block most of what is not held is to be had in no other way.)
    fn answer(&self, r: &Request, until: Instant) -> Result<String, Refusal> {
        let at = match r.method.as_str() {
            "eth_call" | "eth_estimateGas" | "eth_getCode" | "eth_getBalance" | "eth_getTransactionCount" | "shard_cost" => 1,
            "eth_getStorageAt" => 2,
            // (always of the newest)
            "eth_gasPrice" => 0,
            _ => return self.answered(r, until),
        };
        let newest = r.params.get(at).is_none_or(|t| matches!(t.as_str(), "latest" | "pending" | "null"));
        let (from, mut left) = (Instant::now(), until);
        let end = until.min(from + BRINGS.0);
        loop {
            let before = self.newest().map(|v| v.hash());
            let said = self.answered(r, left);
            // (not when the moment is over, however many views came meanwhile: others wait for this line, and for the far sides)
            let again = newest && Instant::now() < end && matches!(&said, Err(e) if e.code == -32010);
            if !again || !before.is_some_and(|h| self.next_view(&h, end)) {
                return said;
            }
            left = until.min(from + WAIT);
        }
    }
}

impl Node {
    fn answered(&self, r: &Request, until: Instant) -> Result<String, Refusal> {
        let param = |i: usize| r.params.get(i).map(String::as_str);
        let address = |i: usize| -> Result<Address, Refusal> { param(i).and_then(unhex).ok_or_else(|| (-32602, "an address is asked for".to_string()).into()) };
        // (what one asks who sends, or is about to: from now on the ways to the sequencer stand ready)
        match r.method.as_str() {
            "eth_sendRawTransaction" | "shard_sendIf" | "shard_cost" | "shard_tips" => self.out.sends(),
            "eth_getTransactionCount" if param(1) == Some("pending") => self.out.sends(),
            _ => {}
        }
        // (what is not known here goes on to where all goes that is no state)
        if let Some(logs) = (r.method == "eth_getLogs").then(|| self.logs(r)).flatten() {
            return Ok(logs);
        }
        match r.method.as_str() {
            "eth_chainId" => Ok(quantity(self.chain)),
            "net_version" => Ok(format!("\"{}\"", self.chain)),
            "eth_blockNumber" => Ok(quantity(self.view(None)?.number())),
            "eth_getBlockByNumber" | "eth_getBlockByHash" => {
                if param(1) == Some("true") {
                    return refuse(-32005, "a block's transactions are told by their hashes only here: ask with false");
                }
                let v = self.view(param(0))?;
                let txs: Vec<Word> = self.heads.of(v.number()).filter(|s| s.hash == v.hash()).iter().flat_map(|s| s.txs.iter().map(|t| keccak256(t))).collect();
                Ok(block_json(&v.head.raw, &v.hash(), &txs, !self.nitro && !txs.is_empty()))
            }
            "eth_gasPrice" => Ok(format!("\"0x{:x}\"", self.next_fee(&*self.view(None)?, until)?)),
            // (none is asked for; what one more pays is for its place among others: the sender's to weigh)
            "eth_maxPriorityFeePerGas" => Ok(quantity(0)),
            "eth_estimateGas" => Ok(quantity(self.estimate(r, until)?)),
            "eth_getStorageAt" => {
                let (a, k) = (address(0)?, param(1).and_then(word_of).ok_or(Refusal::from((-32602, "a slot is asked for".to_string())))?);
                let next = self.ahead_of(param(2));
                if let Some(x) = next.as_ref().and_then(|n| n.over.sure(&a, &k)) {
                    return Ok(data(&x));
                }
                let v = next.map_or_else(|| self.view(param(2)), |n| Ok(n.on.clone()))?;
                self.state(&v, a, Some(k), until)?;
                Ok(data(&v.slot(&a, &k).ok_or(Refusal::from((-32010, "not held".to_string())))?))
            }
            "eth_getCode" | "eth_getBalance" | "eth_getTransactionCount" => {
                let (a, next) = (address(0)?, self.ahead_of(param(1)));
                let mut v = next.as_ref().map_or_else(|| self.view(param(1)), |n| Ok(n.on.clone()))?;
                if v.since.contains_key(&a) && r.method != "eth_getCode" {
                    // (nobody was asked for it in this view: what it stores is as it was, but anybody can have sent it money)
                    v = Arc::new(v.bare());
                    self.fetch(&v, &Keys { accounts: [a].into(), ..Keys::default() }, until)?;
                } else {
                    self.state(&v, a, None, until)?;
                }
                let acct = v.account(&a).ok_or(Refusal::from((-32010, "not held".to_string())))?;
                // `pending`: as the transactions that were run here leave it, and with those heard of it that were not; and its
                // number with those that went from here and are in no block yet
                let pending = param(1) == Some("pending");
                let after = next.as_ref().and_then(|n| n.over.sure_account(&a));
                match r.method.as_str() {
                    "eth_getTransactionCount" => {
                        // (from the view's own number: what the blocks after it authorized is judged from there)
                        let ran = after.map_or(0, |x| x.0);
                        Ok(quantity(if pending { self.counted(&v, &a, acct.nonce, ran) } else { acct.nonce.max(ran) }))
                    }
                    "eth_getBalance" => {
                        let has = after.map_or_else(|| word(&acct.balance), |x| x.1);
                        let digits = hex(&has).trim_start_matches('0').to_string();
                        Ok(format!("\"0x{}\"", if digits.is_empty() { "0" } else { &digits }))
                    }
                    _ => {
                        if v.code(&a).is_none() {
                            self.fetch(&v, &Keys { codes: [a].into(), ..Keys::default() }, until)?;
                        }
                        Ok(data(&v.code(&a).ok_or(Refusal::from((-32004, "this contract's code is not held at this moment".to_string())))?))
                    }
                }
            }
            "eth_call" => self.answer_call(r, until),
            "eth_sendRawTransaction" => self.send(param(0).unwrap_or(""), until),
            "shard_tx" => {
                let h = param(0).filter(|h| h.len() == 66).and_then(word_of).ok_or(Refusal::from((-32602, "a transaction's hash is asked for".to_string())))?;
                self.tx(h, param(1).and_then(|w| w.parse().ok()).unwrap_or(0), until)
            }
            "shard_cost" => self.cost(r, until),
            "shard_tips" => self.tips_paid(r),
            "shard_sendIf" => self.send_if(r, until),
            "shard_ifPrice" => self.if_price(r),
            "shard_ladder" => match &self.ladder {
                Some(l) => Ok(l.json(&self.heads)),
                None => refuse(-32601, "shard_ladder: this node does not look at Ethereum for it (--ladder)"),
            },
            "shard_status" => Ok(Some(self.status.read().unwrap().clone()).filter(|s| !s.is_empty()).unwrap_or("null".into())),
            "shard_held" => {
                let v = self.view(None)?;
                let proved = |p: &Piece| if self.touched.is_some() { format!(",\"proved\":{}", v.proved_of(&p.address, &p.slots().map(|x| x.0).collect::<Vec<_>>())) } else { String::new() };
                let all: Vec<String> = v.pieces.values().map(|p| format!("{{\"address\":{},\"slots\":{},\"storageRoot\":{},\"places\":{}{}}}", data(&p.address), p.len(), data(&p.account.storage_root), p.storage.places(), proved(p))).collect();
                Ok(format!("[{}]", all.join(",")))
            }
            "shard_slots" => {
                let (a, v) = (address(0)?, self.view(param(1))?);
                let p = v.pieces.get(&a).ok_or(Refusal::from((-32001, format!("0x{} is not held", hex(&a)))))?;
                Ok(format!("{{\"block\":{},\"hash\":{},\"slots\":{{{}}}}}", v.number(), data(&v.hash()), p.slots().map(|(k, x)| format!("{}:{}", data(&k), data(&x))).collect::<Vec<_>>().join(",")))
            }
            "shard_pools" => {
                let next = self.ahead_of(param(0));
                let v = next.as_ref().map_or_else(|| self.view(param(0)), |n| Ok(n.on.clone()))?;
                // (`pending`: as what was done in the pools after the view left them, by the logs of its blocks)
                let logs = self.touched.as_ref().filter(|_| param(0) == Some("pending") && next.is_none()).and_then(|t| t.since(&v.hash(), &self.heads.hash_of(self.heads.newest()?.0)?));
                let (mut all, mut not) = (Vec::new(), Vec::new());
                for (i, (d, tokens)) in self.pools().iter().flat_map(|x| x.0.defs.iter().map(move |d| (d, &x.1))).enumerate() {
                    let Some(mut c) = self.pool(&v, next.as_deref(), d) else {
                        not.push(text(&d.name));
                        continue;
                    };
                    let since = logs.iter().filter_map(|l| l.1.get(&i)).flatten();
                    since.clone().for_each(|(_, e)| e.put(d, &mut c));
                    let mut pool = rpc::pool_json(d, &c, d.known_spacing(), tokens);
                    if self.touched.is_some() {
                        // the block of the last swap, and the last in which liquidity was put in or taken out
                        let last = |name: &str, swap: bool| since.clone().filter(|(_, e)| matches!(e, crate::touched::Event::Swap { .. }) == swap).last().map_or(String::new(), |x| format!(",\"{name}\":{}", x.0));
                        pool.insert_str(pool.len() - 1, &format!(",\"proved\":{}{}{}", v.proved_of(&d.holder, &d.words), last("swapped", true), last("modified", false)));
                    }
                    all.push(pool);
                }
                let ahead = next.map_or(String::new(), |n| format!(",\"ahead\":{{\"block\":{},\"time\":{},\"heard\":{},\"made\":{},\"exact\":{},\"guessed\":{},\"unknown\":{}}}", n.block, n.time, n.heard, n.made, n.exact, n.guessed, n.unknown));
                let logs = logs.map_or(String::new(), |l| format!(",\"logs\":{{\"block\":{}}}", l.0));
                Ok(format!("{{\"block\":{},\"hash\":{},\"time\":{}{ahead}{logs},\"pools\":[{}],\"not_held\":[{}]}}", v.number(), data(&v.hash()), v.head.block.time, all.join(","), not.join(",")))
            }
            "shard_whole" if self.wholes.is_some() => Ok(self.whole_json(true).unwrap_or_default()),
            "shard_pool" if self.wholes.is_some() => self.deep(r, until),
            m => match &self.pass {
                // what is not state cannot be proved here: passed on as it is, where that was asked for (and what comes back is
                // written into an answer of this door: only if it is JSON)
                Some(to) if !m.starts_with("shard_") => {
                    let json = |x: &str| shard_base::json::valid(x.as_bytes());
                    match rpc::call_within(to, m, std::slice::from_ref(&r.written), 16 << 20, until.saturating_duration_since(Instant::now())) {
                        Ok(x) if json(&x) => Ok(x),
                        Ok(_) => refuse(-32010, "passed on, and answered with what is no JSON"),
                        // (should it name the path it was asked at, that is not for whoever asks here)
                        Err(rpc::Failure::Rpc(e)) => Err(Refusal {
                            code: rpc::member(&e, "code").and_then(|c| c.trim().parse().ok()).unwrap_or(-32000),
                            why: crate::web::words(to, &rpc::member(&e, "message").map_or_else(|| e.clone(), text_of), usize::MAX),
                            data: rpc::member(&e, "data").map(|d| crate::web::words(to, d, usize::MAX)).filter(|d| json(d)),
                        }),
                        Err(rpc::Failure::Other(e)) => refuse(-32010, format!("passed on, and not answered: {e}")),
                    }
                }
                _ => refuse(-32601, format!("{m}: not a method of this node")),
            },
        }
    }
}

/// A slot not held that transactions on the held contracts read: how many did, when the last; when it is to be fetched
/// again, and how long after that once more.
struct Need {
    times: u32,
    last: Instant,
    due: Instant,
    every: Duration,
}

/// What the follower tells of itself.
#[derive(Default)]
struct Told {
    views: u64,
    rounds: u64,
    first: u64,
    further: u64,
    moved: u64,
    believed: u64,
    passed: u64,
    /// The last views' ages when they were whole (ms since their block was heard), and how far apart they came; when the last did.
    ages: VecDeque<f64>,
    gaps: VecDeque<f64>,
    last: Option<Instant>,
}

fn at_share(v: &VecDeque<f64>, share: f64) -> f64 {
    let mut s: Vec<f64> = v.iter().copied().collect();
    s.sort_by(f64::total_cmp);
    s.get(((s.len() as f64 * share) as usize).min(s.len().saturating_sub(1))).copied().unwrap_or(0.0)
}

/// What came of a look at a side: how old those blocks were that it was asked about, and whether it proves them; and how long
/// that took, in ms.
struct Looked {
    side: usize,
    far: Far,
    got: Result<Vec<(Duration, Has)>, Miss>,
    took: f64,
}

/// How long the word of a block is waited for whose state is proved already.
const HEARD: Duration = Duration::from_secs(1);

/// What a connection has counted: bodies, calls, how often it was told "less often", bytes; how often it was asked for its newest
/// block, and all of the answer was of one.
fn counted(f: &Far) -> [u64; 6] {
    [f.bodies, f.calls, f.slower, f.received(), f.latest.0, f.latest.1]
}

pub struct Follower {
    node: Arc<Node>,
    /// The far sides, by a connection of the views' own to each: none to one that is looked at, which goes on beside the views.
    /// What each had counted before that; what comes of the looks; and whose turn it is, for what.
    fars: Vec<Option<Far>>,
    counted: Vec<[u64; 6]>,
    looks: (Sender<Looked>, Receiver<Looked>),
    turns: Turns,
    list: Vec<Address>,
    forget: Duration,
    ring: Option<Writer>,
    /// Whether the ring has named every pool of the list.
    listed: bool,
    list_text: String,
    manager: Address,
    tokens: Tokens,
    told: Told,
    /// Run the feed's transactions ahead of the proofs, and where to write of the forecasts that were not right.
    ahead: bool,
    explain: Option<std::fs::File>,
    /// Contracts beside the list's that are followed by running because transactions on those need them, at the most.
    near: usize,
    /// How long a proof may wait while nothing heard may have reached what is held.
    idle: Duration,
    /// Every slot held, with the time it came or was last seen to be in a pool's window; when that was last looked at;
    /// after how long out of it one is let go, unless it is asked for at the door; those that are, with the next view.
    brought: HashMap<(Address, Word), Instant>,
    swept: Instant,
    left: Duration,
    less: Wanted,
    /// Which contracts lack slots of their pools' windows, in which view (its round).
    short: (u64, BTreeSet<Address>),
    /// Where it is known what the blocks do to what is held: the views that nobody is asked for.
    light: Option<light::Light>,
}

impl Follower {
    /// Since when a block waits that is above this one, if one does.
    fn waits(&self, above: u64) -> Option<Instant> {
        let ago = shard_base::now_ns().saturating_sub(self.node.heads.first_above(above)?);
        Some(Instant::now().checked_sub(Duration::from_nanos(ago)).unwrap_or_else(Instant::now))
    }

    /// How many of the list's contracts a view has.
    fn of_list(&self, v: &View) -> usize {
        self.list.iter().filter(|a| v.pieces.contains_key(*a)).count()
    }

    /// What the next view should have beside what is held, asked of side `i`: of the list what is lacking, the pools' windows as
    /// the price stands, and what the door asked for.
    fn more(&self, i: usize, view: Option<&View>) -> Wanted {
        let now = Instant::now();
        let (lacks, mut contracts) = self.turns.lacking(i, now);
        let mut more: Wanted = lacks.into_iter().map(|a| (a, BTreeSet::new())).collect();
        let Some(v) = view.filter(|_| !self.turns.plain(i, now)) else { return more };
        let mut slots = self.turns.slots(i, now);
        let grows = |a: &Address| self.turns.grows(i, a, now);
        for (a, new) in self.windows(v, slots, &grows) {
            slots -= new.len();
            more.entry(a).or_default().extend(new);
        }
        let mut wanted = self.node.wanted.lock().unwrap();
        // (one of the list comes when it is its turn, whoever asks for it: it may be passed over. And what no side gives of one that
        // is held is fetched each time)
        let held = |a: &Address| v.pieces.contains_key(a);
        wanted.retain(|a, _| if self.list.contains(a) { held(a) } else { !self.turns.refused(a, now) } && (!held(a) || self.turns.somewhere(a, now)));
        for (a, s) in wanted.iter() {
            let another = !held(a) as usize;
            if another > contracts || another == 0 && (slots == 0 || !grows(a)) {
                continue;
            }
            let some: Vec<Word> = s.iter().take(slots).copied().collect();
            (contracts, slots) = (contracts - another, slots - some.len());
            more.entry(*a).or_default().extend(some);
        }
        more
    }

    /// What a view lacks of its pools' windows, as the price stands in it: so many slots at the most, of these contracts.
    fn windows(&self, v: &View, most: usize, of: &dyn Fn(&Address) -> bool) -> Wanted {
        let (mut out, mut left) = (Wanted::new(), most);
        for d in self.node.pools().iter().flat_map(|x| &x.0.defs).filter(|d| v.pieces.contains_key(&d.holder) && of(&d.holder)) {
            let get = |k: &Word| v.pieces.get(&d.holder).and_then(|p| p.slot(k));
            let had = |k: &Word| get(k).is_some() || out.get(&d.holder).is_some_and(|s| s.contains(k));
            let window = d.window(&get, self.node.width(d));
            if let Some(l) = self.light.as_ref().filter(|_| d.v4) {
                l.touched.whose(d, &window);
            }
            let new: Vec<Word> = window.into_iter().filter(|k| !had(k)).take(left).collect();
            left -= new.len();
            if !new.is_empty() {
                out.entry(d.holder).or_default().extend(new);
            }
        }
        out
    }

    /// Whether a view has all of the list, and all of its pools' windows.
    fn whole(&self, v: &View) -> bool {
        self.of_list(v) == self.list.len() && self.windows(v, 1, &|_| true).is_empty()
    }

    /// What the next view, asked of side `i`, is without: what only the door asked for, not for long now, or beyond the room there
    /// is for it (those asked for last stay); and what this side does not give, but for what nobody needs to be asked for (`still`).
    /// And how much of the door's is in it.
    fn less(&self, i: usize, view: Option<&View>, more: &Wanted, still: &BTreeSet<Address>) -> (BTreeSet<Address>, usize) {
        let now = Instant::now();
        let mut used = self.node.used.lock().unwrap();
        used.retain(|_, t| t.elapsed() <= self.forget);
        let held = || view.iter().flat_map(|v| v.pieces.keys());
        let mut doors: Vec<(Option<Instant>, Address)> = held().filter(|a| !self.list.contains(a) && **a != self.manager).map(|a| (used.get(a).copied(), *a)).collect();
        doors.sort_by(|a, b| b.cmp(a));
        let goes = |k: usize, t: &Option<Instant>, a: &Address| (t.is_none() || k >= self.turns.room()) && !more.contains_key(a) || self.turns.refused(a, now);
        let mut drop: BTreeSet<Address> = doors.iter().enumerate().filter(|(k, (t, a))| goes(*k, t, a)).map(|(_, x)| x.1).collect();
        let beside = doors.len() - drop.len();
        drop.extend(held().filter(|a| self.turns.passes(i, a, now) && !still.contains(*a)));
        (drop, beside)
    }

    /// Side `i` is asked which of the last blocks it proves, beside the views: it may be long before it says so, or it never does.
    fn look(&mut self, i: usize) -> bool {
        let t = Instant::now();
        let (ages, hashes): (Vec<Duration>, Vec<Word>) = self.node.heads.ages(&self.turns.ages(i, t)).into_iter().unzip();
        let Some(mut far) = self.fars[i].take_if(|_| ages.first().is_some_and(|a| *a >= RIPE)) else {
            self.turns.looked(i, Ok(Vec::new()), 0.0, t);
            return false;
        };
        self.counted[i] = counted(&far);
        let to = self.looks.0.clone();
        std::thread::spawn(move || {
            let got = far.have(&hashes, LOOK);
            // (of no use: behind its address may be a machine that is well)
            if !matches!(&got, Err(Miss::Slower)) && !got.as_ref().is_ok_and(|has| has.contains(&Has::It)) {
                far.anew();
            }
            let got = got.map(|has| ages.into_iter().zip(has).collect());
            // (nobody takes it: the program ends)
            let _ = to.send(Looked { side: i, far, got, took: t.elapsed().as_secs_f64() * 1e3 });
        });
        true
    }

    /// One question to a far side, if it is somebody's turn: a view more, or how it is with it. Returns whether any was asked.
    pub fn step(&mut self) -> bool {
        for l in self.looks.1.try_iter() {
            // (it proves none of the last blocks: the door's questions, at the newest view's, go to the others first)
            if l.got.as_ref().is_ok_and(|got| !got.is_empty() && got.iter().all(|x| x.1 != Has::It)) {
                self.node.soon.lock().unwrap().remove(&self.node.fars[l.side]);
            }
            self.fars[l.side] = Some(l.far);
            self.turns.looked(l.side, l.got, l.took, Instant::now());
        }
        let view = self.node.newest();
        if let Some(v) = view.as_ref().filter(|_| self.turns.stuck(Instant::now())) {
            if self.short.0 != v.round {
                self.short = (v.round, self.windows(v, usize::MAX, &|_| true).into_keys().collect());
            }
            let wanted = self.node.wanted.lock().unwrap();
            self.turns.lack(self.short.1.iter().chain(wanted.keys().filter(|a| v.pieces.contains_key(*a))).copied().collect());
        }
        let above = view.as_ref().map_or(0, |v| self.node.above(v));
        let late = self.late(above);
        // (what is wanted beside what is held has its turn before the views that need none)
        let mut turn = None;
        if let Some(v) = view.as_ref().filter(|_| self.light.is_some()) {
            turn = if self.needs(v) { self.turns.next(Instant::now(), self.waits(above)) } else { self.turns.look(Instant::now()) };
            if let Some(made) = if turn.is_none() { self.carry(v) } else { None } {
                return made;
            }
        }
        if turn.is_none() {
            turn = self.turns.next(Instant::now(), self.waits(above));
        }
        let Some(turn) = turn else {
            std::thread::sleep(Duration::from_millis(5));
            return false;
        };
        let i = turn.side;
        if turn.look {
            return self.look(i);
        }
        if let (Some(v), Some(at)) = (&view, self.turns.last_view()) {
            // nothing heard since may have reached what is held: the proof can wait a while
            let quiet = self.node.reached.load(Relaxed) <= v.number() && above == v.number();
            if quiet && at.elapsed() < self.idle && self.more(i, Some(v)).is_empty() {
                std::thread::sleep(Duration::from_millis(5));
                return false;
            }
        }
        let ripe = |above| self.node.heads.pick(above, self.turns.sides[i].lag, Instant::now() + Duration::from_millis(100));
        let age = |b: &Said| Duration::from_nanos(shard_base::now_ns().saturating_sub(b.heard));
        // (the newest that it may have; or the next one, where it proves none as old as that any more)
        let Some(said) = ripe(above).and_then(|b| if self.turns.fresh(i, age(&b)) { Some(b) } else { ripe(b.number) }) else { return false };
        // (one that is asked for its newest block: when it has just got it, and while blocks are heard)
        let Some(moment) = self.turns.beat(i, above + 1, || self.node.heads.rhythm(), shard_base::now_ns(), Instant::now()) else {
            std::thread::sleep(Duration::from_millis(5));
            return false;
        };
        std::thread::sleep(moment);
        let mut more = self.more(i, view.as_deref());
        let newest = self.turns.sides[i].newest;
        // (what is known to be as it was nobody is asked for)
        let mut plan = self.light.as_ref().zip(view.as_deref()).map(|(l, v)| l.plan(&self.node.heads, v, Some(&said).filter(|_| !newest)));
        let still = plan.as_ref().map(|p| p.still(&more)).unwrap_or_default();
        let (drop, beside) = self.less(i, view.as_deref(), &more, &still);
        more.retain(|a, _| !drop.contains(a));
        let held = |a: &Address| view.as_ref().is_some_and(|v| v.pieces.contains_key(a));
        let new: Vec<Address> = more.keys().filter(|a| !held(a)).copied().collect();
        let mut jobs = view.as_ref().map_or(0, |v| v.pieces.keys().filter(|a| !drop.contains(*a) && !still.contains(*a)).count()) + new.len();
        let (t, wants) = (Instant::now(), !self.node.wanted.lock().unwrap().is_empty());
        // (one of the rest is asked for as well, though it is known to be as it was. Where something is to go and there is nothing to ask for: as long as that
        // is held no view is made without a question, for of this nothing is known. And beside one or two if nothing came of this side's last answer:
        // whether that was for these is seen by what else comes)
        if let Some(p) = plan.as_mut().filter(|_| jobs == 0 && !drop.is_empty() || (1..3).contains(&jobs) && self.turns.vain(i)) {
            jobs += p.also(still.iter().filter(|a| !drop.contains(*a) && !self.turns.passes(i, a, t))) as usize;
        }
        if jobs == 0 && !self.list.is_empty() {
            // (a view of nothing would push out what is held)
            match &mut self.light {
                Some(l) if !still.is_empty() => l.nothing(),
                _ => self.turns.nothing(i, t),
            }
            return false;
        }
        // (of its newest block nothing is believed: which one that is is known only when it has answered. And what tells it is a proof:
        // where there is nothing to prove, no list and nothing asked for yet, the last block heard is asked for by its hash)
        let newest = newest && jobs > 0;
        let told = view.as_ref().filter(|_| !newest).and_then(|v| self.node.beliefs.lock().unwrap().iter().rev().find(|(r, b, _)| (*r, *b) == (v.round, said.number)).map(|x| x.2.clone()));
        let mut less = self.less.clone();
        for (a, s) in view.iter().filter(|_| late).flat_map(|v| self.thin(v, &said, newest)) {
            less.entry(a).or_default().extend(s);
        }
        let thinner = view.as_ref().filter(|_| !less.is_empty()).map(|v| v.without(&less));
        let wait = self.turns.patience(turn, more.values().map(|s| s.len()).sum(), t);
        let grown = more.iter().filter(|x| held(x.0) && !x.1.is_empty()).map(|x| (*x.0, x.1.len())).collect();
        let mut q = self.turns.asks(turn, age(&said), jobs, &new, grown, beside, wants, t);
        let turns = &self.turns;
        let may = |a: &Address, lost: usize| turns.may(&q, a, lost, Instant::now());
        let mut left = Left { may: &may, out: BTreeMap::new(), rounds: 0, number: None };
        let far = self.fars[i].as_mut().expect("nobody is asked for a view while it is looked at");
        // (for how many ms the word of its newest block was waited for)
        let (asked, waited) = (shard_base::now_ns(), Cell::new(0.0));
        let which = |roots: &[Word], upto: Option<u64>, until: Instant| {
            let t = Instant::now();
            let said = self.node.heads.of_roots(roots, above, upto, until.min(t + HEARD));
            waited.set(waited.get() + t.elapsed().as_secs_f64() * 1e3);
            said
        };
        let of = if newest { Of::Newest(&which) } else { Of::Block(&said) };
        let knows = plan.as_ref().map(|p| |to: Option<&Said>| p.knows(to));
        let got = bring_known(far, thinner.as_ref().or(view.as_deref()), of, &more, &drop, told.as_deref(), wait, &mut left, knows.as_ref().map(|k| k as Knows));
        let but = std::mem::take(&mut far.but);
        let checked = plan.as_ref().map_or(0, |p| p.check.len());
        let (out, rounds, number, took, now) = (left.out, left.rounds, left.number, t.elapsed().as_secs_f64() * 1e3, Instant::now());
        q.partly = rounds > 1;
        if let (Some(number), Some(rhythm)) = (number, self.node.heads.rhythm()) {
            self.turns.sides[i].beat.met(&rhythm, number, asked, rounds, took - waited.get(), matches!(got, Err(Miss::TooOld)));
        }
        match got {
            Ok((v, ..)) if self.node.heads.dead(v.number(), &v.hash()) => self.turns.turned(&q, now),
            Ok((mut v, moved, cost)) => {
                (self.less, v.whole) = (less, self.node.wholes.clone());
                self.turns.came(&q, v.pieces.keys().filter(|a| !v.since.contains_key(*a)).copied().collect(), &out, took, now);
                self.turns.beside(v.since.keys().copied());
                let s = &self.turns.sides[i];
                self.node.soon.lock().unwrap().insert(self.node.fars[i].clone(), s.lag + Duration::from_secs_f64(s.took / 1e3));
                more.retain(|a, _| v.pieces.contains_key(a));
                self.holds_to(view.as_ref(), &v, &moved, checked);
                self.made(view, Arc::new(v), moved, cost, &more);
            }
            Err(m) => {
                // (the next question may go to another machine behind its address)
                if out.is_empty() && !matches!(m, Miss::Slower | Miss::NoBlock | Miss::TooOld | Miss::Unheard) {
                    self.fars[i].iter_mut().for_each(Far::anew);
                }
                if self.turns.failed(&q, &m, &out, &but, took, now) {
                    self.node.wanted.lock().unwrap().clear();
                }
            }
        }
        if let Some(l) = &mut self.light {
            l.waits = None;
        }
        self.node.most.store(self.list.len() + self.turns.room(), Relaxed);
        true
    }

    /// What is in no pool's window any more, and was not asked for at the door for long, is let go (the ticks a price went
    /// away from, an oracle's old places, a holder's balance somebody asked for once: hours of these would be more than
    /// all the rest).
    fn sweep(&mut self, v: &View) {
        let now = Instant::now();
        self.swept = now;
        for d in self.node.pools().iter().flat_map(|x| &x.0.defs) {
            for k in d.window(&|k| v.pieces.get(&d.holder).and_then(|p| p.slot(k)), self.node.stays(d)) {
                if let Some(t) = self.brought.get_mut(&(d.holder, k)) {
                    *t = now;
                }
            }
        }
        if let Some(l) = &self.light {
            l.touched.forget(|s| v.slot(&self.manager, s).is_some());
        }
        let waiting = self.node.waiting();
        let (left, less, mut uses, manager) = (self.left, &mut self.less, self.node.uses.lock().unwrap(), self.manager);
        uses.retain(|_, t| now - *t < self.forget);
        self.brought.retain(|(a, k), t| {
            let left = if *a == manager && waiting.contains(k) { Duration::ZERO } else { left };
            let stays = *t == now || now - *t < left || uses.contains_key(&(*a, *k));
            if !stays && v.pieces.contains_key(a) {
                less.entry(*a).or_default().insert(*k);
            }
            stays
        });
    }

    fn made(&mut self, before: Option<Arc<View>>, v: Arc<View>, moved: Vec<Moved>, cost: Cost, more: &Wanted) {
        let less = std::mem::take(&mut self.less);
        for (a, k) in less.iter().flat_map(|(a, s)| s.iter().map(move |k| (*a, *k))) {
            self.brought.remove(&(a, k));
        }
        // what was wanted and is held now is wanted no more
        {
            let mut w = self.node.wanted.lock().unwrap();
            let now = Instant::now();
            self.brought.extend(more.iter().flat_map(|(a, s)| s.iter().map(|k| ((*a, *k), now))));
            for a in more.keys() {
                if let Some(s) = w.get_mut(a) {
                    s.retain(|k| v.pieces.get(a).is_none_or(|p| !p.follows(k)));
                    if s.is_empty() {
                        w.remove(a);
                    }
                }
            }
        }
        let (had, has) = (before.as_ref().map(|b| self.of_list(b)), self.of_list(&v));
        self.node.lacks.store(self.list.len() - has, Relaxed);
        // (one more of the list is there, whatever went)
        if before.as_ref().is_none_or(|b| self.list.iter().any(|a| v.pieces.contains_key(a) && !b.pieces.contains_key(a))) {
            // the list's pools, their tokens proved by the codes now held (once, unless the list comes in parts)
            let pools = Pools::of_list(&self.list_text, self.manager, &self.tokens, &|a| v.code(a).map(|c| c.to_vec()));
            pools.defs.iter().for_each(Def::by_name);
            if has == self.list.len() {
                println!("{}", pools.said());
            } else {
                println!("{has} of the list's {} contracts are held so far", self.list.len());
            }
            if std::mem::take(&mut self.ahead) {
                self.node.run_ahead(&self.list, &self.tokens, self.near, self.explain.take());
            }
            let pools = Arc::new((pools, self.tokens.clone()));
            if let Some(l) = &self.light {
                let odd = l.touched.watch(pools.clone(), &|a| v.code(a));
                if odd > 0 {
                    println!("{odd} of the contracts that have the list's pools are not of a code that is known here to log all it writes: they are asked for with each view");
                }
            }
            *self.node.pools.write().unwrap() = Some(pools);
        }
        if had.is_some_and(|n| n > has) {
            println!("{has} of the list's {} contracts are held on: nobody gives the rest at present", self.list.len());
        }
        if self.swept.elapsed() > self.left / 8 {
            self.sweep(&v);
        }
        self.tell(before.as_deref(), &v, cost);
        self.node.whole_goes(before.as_deref(), &v, &moved);
        self.publish(before.as_deref(), &v, &moved, &less);
        self.node.add(v);
        self.node.heads.nudge();
    }

    /// One view more: what it cost, how old it is.
    fn tell(&mut self, before: Option<&View>, v: &View, cost: Cost) {
        let t = &mut self.told;
        t.views += 1;
        t.rounds += cost.rounds as u64;
        t.moved += cost.moved as u64;
        t.believed += cost.believed as u64;
        t.first += cost.first as u64;
        t.further += cost.further as u64;
        t.passed += before.as_ref().map_or(0, |b| v.number().saturating_sub(b.number() + 1));
        t.ages.push_back((v.held.saturating_sub(v.heard)) as f64 / 1e6);
        if let Some(l) = t.last.replace(Instant::now()) {
            t.gaps.push_back(l.elapsed().as_secs_f64() * 1e3);
        }
        for q in [&mut t.ages, &mut t.gaps] {
            if q.len() > 600 {
                q.pop_front();
            }
        }
    }

    /// The view on the ring: what it changed and what is held no more, then its block, as every reader of a shard's ring
    /// takes them.
    fn publish(&mut self, before: Option<&View>, v: &View, moved: &[Moved], less: &Wanted) {
        let Some(ring) = self.ring.as_mut() else { return };
        let (now, b) = (shard_base::now_ns(), &v.head.block);
        let mut put = |kind: u16, data: Vec<u8>| {
            if ring.publish(kind, 0, now, &[&data]).is_none() {
                crate::die("the ring took no record: what it says would not be whole");
            }
        };
        if before.is_none() {
            put(rec::START, rec::Start { number: 0, hash: [0; 32], chain: self.node.chain, held: Some(self.list.iter().filter(|a| v.pieces.contains_key(*a)).copied().collect()) }.write());
        }
        // what was let go: the ring says no change of it from here on
        for p in before.iter().flat_map(|b| b.pieces.values()).filter(|p| !v.pieces.contains_key(&p.address)) {
            put(rec::HELD, rec::Held { number: b.number, address: p.address, slots: 0, storage_root: p.account.storage_root }.write());
        }
        for (a, k) in less.iter().flat_map(|(a, s)| s.iter().map(move |k| (a, k))) {
            if v.pieces.get(a).is_some_and(|p| !p.follows(k)) {
                put(rec::GONE, rec::Gone { number: b.number, address: *a, key: keccak256(k) }.write());
            }
        }
        let mut pools: HashMap<usize, u32> = HashMap::new();
        for m in moved {
            let Some(p) = v.pieces.get(&m.address) else { continue };
            let a = &p.account;
            put(rec::ACCOUNT, rec::Account { number: b.number, address: m.address, nonce: a.nonce, balance: word(&a.balance), storage_root: a.storage_root, code_hash: a.code_hash }.write());
            for (key, value) in &m.slots {
                put(rec::SLOT, rec::Slot { number: b.number, address: m.address, key: *key, value: *value }.write());
            }
            if let Some((defs, _)) = self.node.pools().as_deref() {
                defs.touched(&m.address, &mut m.slots.iter().map(|s| s.0), &mut pools);
            }
        }
        if let Some((defs, _)) = self.node.pools().as_deref() {
            // every pool once, with the first block that finds the words of all of them held (a listing of some would say
            // that there are no others: but one whose contract was refused again and again is not waited for)
            if !self.listed && defs.defs.iter().all(|d| self.node.pool(v, None, d).is_some() || self.turns.never(&d.holder)) {
                self.listed = true;
                (0..defs.defs.len()).for_each(|i| *pools.entry(i).or_default() |= rec::POOL_ALL);
            }
            for (i, flags) in pools.into_iter().collect::<BTreeMap<_, _>>() {
                let d = &defs.defs[i];
                if let Some(c) = self.node.pool(v, None, d) {
                    let s = d.state(&c);
                    put(rec::POOL, rec::Pool { number: b.number, holder: d.holder, id: d.id, flags, sqrt_price: s.sqrt_price, tick: s.tick, liquidity: s.liquidity, fee_growth0: s.fee_growth0, fee_growth1: s.fee_growth1, lp_fee: s.lp_fee, protocol_fee: s.protocol_fee }.write());
                }
            }
        }
        let (base_number, base_hash) = before.map_or((0, [0; 32]), |x| (x.number(), x.hash()));
        let flags = rec::FROM_GOSSIP | if base_hash == b.parent { 0 } else { rec::NOT_THE_CHILD };
        put(rec::BLOCK, rec::Block { chain: self.node.chain, number: b.number, time: b.time, hash: b.hash, parent: b.parent, state_root: b.state_root, flags, changed: moved.len() as u32, base_number, base_hash, base_fee: b.base_fee }.write());
    }

    /// How the node stands, as a line of JSON.
    pub fn say(&self) -> String {
        let (t, h) = (&self.told, self.node.heads.told());
        // (what a view cost: of those that somebody was asked for)
        let n = t.views.saturating_sub(self.light.as_ref().map_or(0, |l| l.touched.told().carried)).max(1) as f64;
        let v = self.node.newest();
        let (heard, at) = self.node.heads.newest().unwrap_or((0, 0));
        let now = shard_base::now_ns();
        let side = |(i, s): (usize, &Side)| {
            let ([bodies, calls, slower, received, latest, one], addr) = (self.fars[i].as_ref().map_or(self.counted[i], counted), &self.node.fars[i]);
            let m = self.node.manners(addr);
            let named = m.named.map_or(String::new(), |n| format!("\"names\":{n},"));
            let newest = if s.newest || latest > 0 { format!("\"newest\":{{\"is\":{},\"asked\":{latest},\"of_one\":{one},\"unheard\":{}}},", s.newest, s.unheard) } else { String::new() };
            format!("{{\"url\":{},{named}\"views\":{},\"late\":{},\"too_old\":{},\"slower\":{slower},\"failed\":{},\"lied\":{},{newest}\"lag_ms\":{},\"took_ms\":{:.0},\"bodies\":{bodies},\"calls\":{calls},\"received\":{received},\"ahead_most\":{:.0}}}", text(&crate::web::shown(addr)), s.views, s.late, s.old, s.failed, s.lied, s.lag.as_millis(), s.took, m.purse.rate)
        };
        let sides: Vec<String> = self.turns.sides.iter().enumerate().map(side).collect();
        let aside = self.node.aside.each_ref().map(|n| n.load(Relaxed));
        let feed = |l: &Arc<nitro::Line>| format!("{{\"url\":{},\"up\":{},\"told\":{},\"first\":{},\"behind_ms\":{}}}", text(&crate::web::shown(&l.url)), l.up.load(Relaxed), l.told.load(Relaxed), l.first.load(Relaxed), l.behind().map_or("null".into(), |ms| ms.to_string()));
        let feeds: Vec<String> = self.node.feeds.iter().map(feed).collect();
        let gossip = self.node.gossip.as_ref().map_or(String::new(), |g| format!(",\"gossip\":{}", g.json()));
        let ladder = self.node.ladder.as_ref().map_or(String::new(), |l| format!(",\"ladder\":{}", l.short()));
        let receipts = self.light.as_ref().map_or(String::new(), |l| format!(",\"receipts\":{}", l.touched.json()));
        let whole = self.node.whole_json(false).map_or(String::new(), |w| format!(",\"whole\":{w}"));
        format!(
            "{{\"chain\":{},\"head\":{},\"hash\":{},\"old_s\":{},\"heard\":{heard},\"heard_ms_ago\":{:.0},\"behind\":{},\"contracts\":{},\"slots\":{},\"views\":{},\"passed_over\":{},\"age_ms\":{{\"p10\":{:.0},\"p50\":{:.0},\"p90\":{:.0},\"p99\":{:.0}}},\"apart_ms\":{{\"p50\":{:.0},\"p90\":{:.0}}},\"rounds\":{:.2},\"slots_first\":{:.1},\"slots_further\":{:.1},\"moved\":{},\"believed\":{},\"feed\":{{\"blocks\":{},\"connects\":{},\"gaps\":{},\"late\":{},\"not_theirs\":{},\"not_read\":{},\"turned\":{},\"untimely\":{},\"off_s\":{},\"odd\":{}}},\"feeds\":[{}]{gossip},\"signer\":{},\"ahead\":{},\"far\":[{}],\"aside\":{{\"bodies\":{},\"calls\":{},\"received\":{}}},\"updated\":{now},\"started\":{},\"send\":[{}]{ladder}{receipts}{whole}}}",
            self.node.chain,
            v.as_ref().map_or(0, |v| v.number()),
            v.as_ref().map_or("null".into(), |v| data(&v.hash())),
            v.as_ref().map_or("null".into(), |v| (now / 1_000_000_000).saturating_sub(v.head.block.time).to_string()),
            now.saturating_sub(at) as f64 / 1e6,
            v.as_ref().map_or(0, |v| heard.saturating_sub(v.number())),
            v.as_ref().map_or(0, |v| v.pieces.len()),
            v.as_ref().map_or(0, |v| v.slots()),
            t.views,
            t.passed,
            at_share(&t.ages, 0.1),
            at_share(&t.ages, 0.5),
            at_share(&t.ages, 0.9),
            at_share(&t.ages, 0.99),
            at_share(&t.gaps, 0.5),
            at_share(&t.gaps, 0.9),
            t.rounds as f64 / n,
            t.first as f64 / n,
            t.further as f64 / n,
            t.moved,
            t.believed,
            h.blocks,
            h.connects,
            h.gaps,
            h.late,
            h.not_theirs,
            h.not_read,
            h.turned,
            h.untimely,
            h.off,
            h.odd,
            feeds.join(","),
            self.node.heads.signer().map_or("null".into(), |(at, is)| format!("{{\"is\":{is},\"checked_s_ago\":{}}}", now.saturating_sub(at) / 1_000_000_000)),
            Some(self.node.forecast.lock().unwrap().clone()).filter(|f| !f.is_empty()).unwrap_or("null".into()),
            sides.join(","),
            aside[0],
            aside[1],
            aside[2],
            self.node.out.since,
            self.node.lines_json()
        )
    }
}

/// The value of a slot of one of Ethereum's contracts as an Ethereum JSON-RPC says it: one whose word is taken, such as
/// `evm-shard run` holding that contract.
fn said(ethereum: &str, contract: &str, slot: &Word) -> Result<Word, String> {
    let p = [format!("\"{contract}\""), data(slot), "\"latest\"".to_string()];
    let got = rpc::call_typed(ethereum, "eth_getStorageAt", &p, 1 << 16).map_err(|e| match e {
        rpc::Failure::Rpc(e) => crate::web::words(ethereum, &e, 400),
        rpc::Failure::Other(e) => e,
    })?;
    word_of(got.trim_matches('"')).ok_or(format!("{got}: not a slot's value"))
}

/// The lines of a list that name no pool: what stands before the `=`, or the name.
fn no_pools<'a>(text: &'a str, manager: &Address, tokens: &Tokens) -> Vec<&'a str> {
    let lines = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'));
    lines.filter(|l| crate::uni::Def::of_line(l, manager, tokens, &|_| None).is_none()).map(|l| l.split_once('=').map_or(l, |x| x.1)).collect()
}

/// Whether a chain named by its number alone is one of Arbitrum's kind, and so to be run as one (NUMBER is Ethereum's block,
/// ArbOS stands behind some addresses, bytes cost gas of their own): only there the code of ArbSys is the one byte 0xfe.
/// All far sides are asked at once, and `need` of them must say the same, as for a block. None: not so many do.
fn of_nitros_kind(fars: &[String], need: usize) -> Option<bool> {
    let (tell, said) = channel();
    for a in fars {
        let (a, tell) = (a.clone(), tell.clone());
        std::thread::spawn(move || {
            let code = Far::new(&a).ok().and_then(|mut f| f.one("eth_getCode", format!("\"0x{:040x}\",\"latest\"", 0x64), WAIT).ok());
            code.filter(|c| c.starts_with("\"0x")).map(|c| tell.send(c == "\"0xfe\""))
        });
    }
    drop(tell);
    let mut say = [0; 2];
    said.iter().find(|is| {
        say[*is as usize] += 1;
        say[*is as usize] >= need
    })
}

/// A far side of another chain is a mistake in how the program was started: nothing it says would ever be taken, and nobody be told
/// why. So each is asked for its chain's number, beside all else; one that does not say it is left alone. Where the blocks are
/// `signed` one that is wrong is no reason to go without the others: only if all of them are there is an `end`. Else what they agree
/// on is the chain.
fn same_chain(fars: &[String], chain: u64, signed: bool, end: impl Fn(&str) + Clone + Send + 'static) -> Vec<std::thread::JoinHandle<()>> {
    let left = Arc::new(AtomicUsize::new(if signed { fars.len() } else { 1 }));
    let ask = |addr: &String| {
        let (addr, left, end) = (addr.clone(), left.clone(), end.clone());
        std::thread::spawn(move || {
            for _ in 0..3 {
                let said = Far::new(&addr).ok().and_then(|mut f| f.one("eth_chainId", String::new(), WAIT).ok());
                if let Some(n) = said.and_then(|x| u64::from_str_radix(x.trim_matches('"').strip_prefix("0x")?, 16).ok()) {
                    let why = format!("{} is a JSON-RPC of chain {n}, and this is chain {chain}", crate::web::shown(&addr));
                    match n == chain || left.fetch_sub(1, Relaxed) > 1 {
                        false => end(&why),
                        true if n != chain => eprintln!("{why}: nothing of what it says will be taken"),
                        true => {}
                    }
                    return;
                }
                std::thread::sleep(Duration::from_secs(10));
            }
        })
    };
    fars.iter().map(ask).collect()
}

/// The flags of `part` that take a value, and the switches.
const VALUED: [&str; 37] = [
    "--listen", "--at", "--chain", "--chain-id", "--far", "--agree", "--poll", "--feed", "--archive", "--want", "--list", "--contract", "--tokens", "--manager", "--window", "--rpc", "--pass", "--send-to", "--warm", "--ring", "--ring-mb", "--status", "--ethereum", "--events", "--trust", "--trust-file", "--beacon", "--every", "--lag", "--idle", "--keep", "--forget", "--near", "--explain", "--seconds", "--whole", "--whole-most",
];
const SWITCHES: [&str; 4] = ["--attested", "--ladder", "--no-ahead", "--no-receipts"];

/// Whether these flags can stand together: what would check nothing where somebody counts on it is refused, not passed over.
fn flags_ok(a: &Args) -> Result<(), String> {
    a.known(&VALUED, &SWITCHES)?;
    if a.has("--attested") && !a.has("--ethereum") {
        return Err("--attested: with --ethereum URL: that is who is asked for the proofs".into());
    }
    if let Some(f) = ["--trust", "--trust-file", "--beacon"].iter().find(|f| a.has(f) && !a.has("--attested")) {
        return Err(format!("{f}: with --attested (and --ethereum URL): without it the word of that JSON-RPC is taken as it is"));
    }
    if a.has("--ladder") && !(a.has("--ethereum") && a.has("--chain")) {
        return Err("--ladder: with --chain and --ethereum URL: its upper rungs are Ethereum's (and with --attested they are proved)".into());
    }
    if a.has("--events") && !(a.has("--ladder") && a.get("--chain").and_then(nitro::chain_of).is_some()) {
        return Err("--events: with --ladder and a chain whose assertions are told in Ethereum's events (--chain arbitrum, robinhood)".into());
    }
    if a.has("--chain") && a.has("--chain-id") {
        return Err("--chain and --chain-id: one of them".into());
    }
    if let Some(f) = ["--agree", "--poll"].iter().find(|f| a.has(f) && !a.has("--chain-id")) {
        return Err(format!("{f}: with --chain-id: where the blocks are signed the JSON-RPCs are not asked for them"));
    }
    if let Some(f) = ["--feed", "--archive"].iter().find(|f| a.has(f) && a.get("--chain").and_then(nitro::chain_of).is_none()) {
        return Err(format!("{f}: with a chain whose sequencer has a feed (--chain arbitrum, robinhood)"));
    }
    if a.has("--no-receipts") && a.get("--chain").and_then(gossip::chain_of).and_then(|c| crate::receipts::net_of(c.id)).is_none() {
        return Err("--no-receipts: with a chain whose own nodes are asked for them (--chain base)".into());
    }
    if a.has("--want") && a.get("--chain").and_then(gossip::chain_of).is_none() {
        return Err("--want: with a chain whose blocks are gossiped (--chain base, optimism, unichain, ink, world)".into());
    }
    if let Some(f) = ["--send-to", "--warm", "--pass"].iter().find(|f| a.has(f) && !a.has("--rpc")) {
        return Err(format!("{f}: with --rpc HOST:PORT: what is sent, or handed on, comes in at that door"));
    }
    whole::named(a)?;
    opens(a).map(|_| ())
}

/// Where this node is called by its chain's network (`--listen`, and `--at`: where others reach that port), if it is.
fn opens(a: &Args) -> Result<Option<gossip::Open>, String> {
    let ip = a.get("--at").map(|x| x.parse().map_err(|_| format!("--at {}: the IPv4 address others reach this machine at", crate::web::shown(x)))).transpose()?;
    let Some(x) = a.get("--listen") else {
        return if ip.is_some() { Err("--at: with --listen 0.0.0.0:PORT: it says where others reach that port".into()) } else { Ok(None) };
    };
    if a.get("--chain").and_then(gossip::chain_of).is_none() {
        return Err("--listen: with a chain whose blocks are gossiped (base, optimism, unichain, ink, world): nobody else calls".into());
    }
    let bind: std::net::SocketAddrV4 = x.parse().map_err(|_| format!("--listen {}: an IPv4 address of this machine and a port, 0.0.0.0:9222 say", crate::web::shown(x)))?;
    // (the network's nodes write to no port below: discovery is what is looked for behind those above)
    if bind.port() < 1024 {
        return Err(format!("--listen {bind}: a port of 1024 or above, and a fixed one: others are told of it"));
    }
    Ok(Some(gossip::Open { bind, ip: ip.or(Some(*bind.ip()).filter(|_| shard_opp2p::discv5::public(&bind))) }))
}

/// Asks Ethereum whether the key the chain's blocks are signed with is the chain's: before anything is taken, and every
/// five minutes. A no shuts the heads until it says yes again; no answer changes nothing (after the first), and the
/// status tells how long ago the last one was. `now`: the value of the slot that names the key, and by whose word it is
/// that.
fn watch_signer(mut now: impl FnMut() -> Result<(Word, String), String> + Send + 'static, contract: String, want: Word, heads: Arc<Heads>) {
    let mut ask = move || -> Result<bool, String> {
        let (w, by) = now()?;
        println!("Ethereum's {contract} says {} of the key the blocks are signed with ({by})", if w == want { "yes" } else { "NO" });
        Ok(w == want)
    };
    match ask() {
        Ok(true) => heads.open(true),
        Ok(false) => crate::die("the key known here is not the chain's any more: nothing it signs is taken"),
        Err(e) => crate::die(&format!("--ethereum: {e}")),
    }
    std::thread::spawn(move || {
        let mut wait = 300;
        loop {
            std::thread::sleep(Duration::from_secs(wait));
            wait = 300;
            match ask() {
                Ok(is) => heads.open(is),
                Err(e) => {
                    let since = heads.signer().map_or(0, |(at, _)| shard_base::now_ns().saturating_sub(at) / 1_000_000_000);
                    println!("--ethereum: {e}: asked again in a minute; the key's last answer is {} min old", since / 60);
                    wait = 60;
                }
            }
        }
    });
}

/// Two stores for what all threads allocate, and not one for each. There are some thirty: who talk to peers or to far sides, who run the forecast, who
/// answer at the door. What any of them brings is remembered for minutes: none of so many stores could ever give anything back, and each would grow to what
/// all of it needs. (After five and a half hours three services used 34 to 43 MB each, and kept 97 to 132 MB more in 27 to 33 stores. Where the C library is another one
/// it has no such stores.)
fn few_stores() {
    #[cfg(target_env = "gnu")]
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
    }
}

pub fn run(a: &Args) {
    let usage = "part --chain arbitrum|robinhood|base|optimism|unichain|ink|world [--far URL ..] | --chain-id N --far URL [--far URL ..] [--agree 1]; --list FILE [--contract 0xADDRESS ..] [--whole 0xADDRESS|v4:0xPOOLID .. [--whole-most 300000]] [--tokens FILE] [--manager 0xPOOLMANAGER] [--window 300] [--rpc 127.0.0.1:8557] [--ring PATH] [--status FILE] [--send-to URL ..] [--warm 2] [--ethereum URL [--attested [--trust 0xROOT | --trust-file FILE] [--beacon URL ..]] [--ladder [--events URL ..]]] [--pass URL] [--every 500] [--idle 0] [--keep 64] [--forget 600] [--near 40] [--no-ahead] [--no-receipts] [--explain FILE] [--feed URL ..] [--archive URL|none] [--want 8] [--listen 0.0.0.0:PORT [--at IP]] [--poll 500] [--lag 500] [--ring-mb 16] [--seconds N]";
    flags_ok(a).unwrap_or_else(|e| crate::die(&format!("part: {e} (docs/part.md)")));
    crate::run::stop_on_signals();
    let (feed, op) = (a.get("--chain").and_then(nitro::chain_of), a.get("--chain").and_then(gossip::chain_of));
    few_stores();
    // the chain, its own JSON-RPC, its sequencer's door
    let known = feed.as_ref().map(|c| (c.id, c.rpc, c.send)).or(op.as_ref().map(|c| (c.id, c.rpc, c.send)));
    if let (Some(c), None) = (a.get("--chain"), &known) {
        crate::die(&format!("--chain {c}: not a chain whose signed blocks are heard here: {usage}"));
    }
    let chain = known.as_ref().map(|c| c.0).or_else(|| a.get("--chain-id").map(|_| a.num("--chain-id", 0))).unwrap_or_else(|| crate::die(usage));
    let mut fars: Vec<String> = a.all("--far").iter().map(|s| s.to_string()).collect();
    if let (true, Some(c)) = (fars.is_empty(), &known) {
        fars.push(c.1.to_string());
    }
    if fars.is_empty() {
        crate::die(usage);
    }
    // (one would agree with itself, and be asked twice as often as it should)
    let bare = |f: &String| f.strip_prefix("http://").unwrap_or(f).trim_end_matches('/').to_ascii_lowercase();
    if let Some(f) = fars.iter().enumerate().find_map(|(i, f)| fars[..i].iter().any(|x| bare(x) == bare(f)).then_some(f)) {
        crate::die(&format!("--far {}: named twice", crate::web::shown(f)));
    }
    let mut list_text = a.get("--list").map(|f| std::fs::read_to_string(f).unwrap_or_else(|e| crate::die(&format!("{f}: {e}")))).unwrap_or_default();
    // (what is given by `--contract` is meant to be a contract, unless it says that it is a pool)
    let of_file = list_text.len();
    a.all("--contract").iter().for_each(|c| list_text.push_str(&format!("\n{c}")));
    whole::listed(a, &mut list_text);
    let manager: Address = a.get("--manager").map(|m| unhex(m).unwrap_or_else(|| crate::die("--manager: an address"))).unwrap_or([0; 20]);
    let mut list: Vec<Address> = Vec::new();
    for l in list_text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let what = l.split('=').next().unwrap();
        let address = if what.starts_with("v4:") { (manager != [0; 20]).then_some(manager).unwrap_or_else(|| crate::die("a v4 pool in the list: --manager says where the PoolManager is")) } else { unhex(what).unwrap_or_else(|| crate::die(&format!("{l}: not 0xADDRESS=name"))) };
        if !list.contains(&address) {
            list.push(address);
        }
    }
    let tokens = a.get("--tokens").map(|t| Tokens::read(t).unwrap_or_else(|e| crate::die(&e))).unwrap_or_default();
    let plain = no_pools(&list_text[..of_file], &manager, &tokens);
    if !plain.is_empty() {
        println!("{} of the list's lines name no pool (0xADDRESS=v3-A-B-FEE, v4:0xID=v4-A-B-FEE-SPACING): of those contracts the account is held, and the slots that are asked for: {}{}", plain.len(), plain[..plain.len().min(5)].join(", "), if plain.len() > 5 { ", .." } else { "" });
    }
    let ahead = known.is_some() && !a.has("--no-ahead");
    if a.num("--idle", 0) > 0 && !ahead {
        println!("--idle changes nothing here: which blocks may have reached what is held is known only where their transactions are heard and run");
    }
    same_chain(&fars, chain, known.is_some(), |why: &str| crate::die(why));
    let heads = Arc::new(Heads::default());
    let mut ethereum = None;
    if let Some(e) = a.get("--ethereum") {
        let (contract, slot, want) = match (&feed, &op) {
            (Some(c), _) => (c.inbox, nitro::poster_slot(&c.signer), word(&[1])),
            (_, Some(c)) => (c.config, unhex(gossip::SIGNER_SLOT).unwrap(), word(&c.signer)),
            _ => crate::die("--ethereum: with --chain: it says whose key signs its blocks"),
        };
        let (url, whose) = (e.to_string(), contract.to_string());
        let mut newest = None;
        if a.has("--attested") {
            // the URL gives proofs and is not believed: they are held to a block Ethereum's validators signed
            let asked = Arc::new(Mutex::new(crate::attest::Asked::new(a, e).unwrap_or_else(|e| crate::die(&format!("--attested: {e}")))));
            let (at, net, same) = (unhex(contract).unwrap(), shard_beacon::Net::of(1).unwrap(), asked.clone());
            watch_signer(move || asked.lock().unwrap().slot(at, slot, net.slot_at(shard_base::now_ns())).map(|(w, n)| (w, format!("proved from block {n}, which its validators signed"))), whose, want, heads.clone());
            newest = Some(Box::new(move || same.lock().unwrap().newest(net.slot_at(shard_base::now_ns()))) as crate::ladder::Newest);
        } else {
            watch_signer(move || said(&url, &whose, &slot).map(|w| (w, format!("by the word of {}", crate::web::shown(&url)))), contract.to_string(), want, heads.clone());
        }
        if a.has("--ladder") {
            let events: Vec<String> = Some(a.all("--events")).filter(|x| !x.is_empty()).unwrap_or(crate::ladder::EVENTS.to_vec()).iter().map(|x| x.to_string()).collect();
            ethereum = Some(Ethereum::new(e, newest, &events).unwrap_or_else(|e| crate::die(&format!("--ladder: {e}"))));
        }
    }
    let ladder = ethereum.as_ref().map(|_| Arc::new(Ladder::new(chain, a.get("--ethereum").filter(|_| !a.has("--attested")).map(crate::web::shown))));
    let agree = a.num("--agree", (fars.len() > 1) as u64) as usize;
    if known.is_none() && agree >= fars.len() {
        crate::die(&format!("--agree {agree}: that many beside one must have a block, and there are {} JSON-RPCs in all", fars.len()));
    }
    let (mut feeds, mut net, mut touched) = (Vec::new(), None, None);
    match (&feed, &op) {
        (Some(c), _) => {
            let given = a.all("--feed");
            let urls: Vec<String> = if given.is_empty() { &c.feeds[..] } else { &given[..] }.iter().map(|s| s.to_string()).collect();
            let archive = Some(a.get("--archive").unwrap_or(c.archive)).filter(|u| *u != "none").map(str::to_string);
            let said: Vec<String> = urls.iter().map(|u| crate::web::shown(u)).collect();
            println!("{} (chain {}): heads from {}{}, signed by {}", c.name, c.id, said.join(" and "), archive.as_ref().map_or(String::new(), |u| format!(" (what these do not say from {})", crate::web::shown(u))), nitro::signer_text(c));
            feeds = nitro::listen(c, &urls, archive, &heads, &STOP);
        }
        (None, Some(c)) => {
            println!("{} (chain {}): heads from its network's gossip, signed by 0x{} (Ethereum's {} says so)", c.name, c.id, hex(&c.signer), c.config);
            net = Some(gossip::listen(c.clone(), a.num("--want", 8).clamp(1, 32) as usize, heads.clone(), opens(a).unwrap_or_else(|e| crate::die(&e)), &STOP));
            if let Some(n) = crate::receipts::net_of(c.id).filter(|_| !a.has("--no-receipts")) {
                println!("what its blocks touched is known by their receipts, from nodes of its execution network, and only that is asked for (--no-receipts: all of it with each view)");
                let t = Touched::new(crate::receipts::listen(n, heads.clone(), &STOP).unwrap_or_else(|e| crate::die(&format!("a socket for the search for those nodes: {e}"))));
                crate::touched::listen(t.clone(), heads.clone(), &STOP);
                touched = Some(t);
            }
        }
        (None, None) => {
            let whose = if fars.len() == 1 { crate::web::shown(&fars[0]) } else { format!("{} of the {} JSON-RPCs", agree + 1, fars.len()) };
            println!("chain {chain}: heads are the word of {whose}: nobody's signature is checked");
        }
    }
    let send: Vec<String> = match a.all("--send-to")[..] {
        [] => known.iter().map(|c| c.2.to_string()).collect(),
        ref s => s.iter().map(|x| x.to_string()).collect(),
    };
    let floor = Duration::from_millis(a.num("--every", 500));
    let nitro = feed.is_some() || known.is_none() && of_nitros_kind(&fars, agree + 1).unwrap_or_else(|| crate::die(&format!("what kind of chain this is must be said by {} of the JSON-RPCs, and is not (eth_getCode of ArbSys; --agree {agree})", agree + 1)));
    if nitro && feed.is_none() {
        println!("chain {chain} is one of Arbitrum's kind (by ArbSys's code), and run as one");
    }
    // (whose own node it is, asked for a view as often as it likes, may be asked for the rest as well)
    let manners: Vec<Arc<Mutex<Manners>>> = fars.iter().map(|_| Arc::new(Mutex::new(Manners::new(PURSE.0 * if floor.is_zero() { 25.0 } else { 1.0 })))).collect();
    // (where there is a view of every block, more of them for as long a time)
    let keep = a.num("--keep", if touched.is_some() { 256 } else { 64 }).max(1) as usize;
    let node = Arc::new(Node {
        chain,
        nitro,
        heads: heads.clone(),
        views: RwLock::default(),
        keep,
        wanted: Mutex::default(),
        used: Mutex::default(),
        uses: Mutex::default(),
        most: AtomicUsize::new(list.len() + CONTRACTS),
        lacks: AtomicUsize::new(0),
        fars: fars.clone(),
        lines: Mutex::default(),
        out: crate::sent::Out::new(&send),
        seen: Default::default(),
        status: RwLock::default(),
        pools: RwLock::default(),
        window: a.num("--window", 300) as i32,
        next: RwLock::default(),
        forecast: Mutex::default(),
        beliefs: Mutex::default(),
        pass: a.get("--pass").map(str::to_string),
        wholes: whole::begin(a, &list_text, &manager, &tokens, &heads, keep, fars.iter().cloned().zip(manners.iter().cloned()).collect()),
        manners,
        turn: AtomicUsize::new(0),
        failed: Mutex::default(),
        floor: AtomicBool::new(true),
        tips: AtomicBool::new(true),
        waiting: AtomicUsize::new(0),
        runs: Few::new(RUNS),
        size: Default::default(),
        soon: Mutex::default(),
        aside: Default::default(),
        feeds,
        gossip: net,
        ladder: ladder.clone(),
        touched: touched.clone(),
        late: AtomicU64::new(0),
        reached: AtomicU64::new(if ahead { 0 } else { u64::MAX }),
    });
    if feed.is_none() && op.is_none() {
        agreed::listen(&fars, &node.manners, heads.clone(), agree, Duration::from_millis(a.num("--poll", 500)), &STOP);
    }
    let sides = fars.iter().zip(&node.manners).map(|(f, m)| (crate::web::shown(f), m.clone())).collect();
    let mut turns = Turns::new(sides, list.clone(), floor, Duration::from_millis(a.num("--lag", 500)), Instant::now());
    let saves = touched.is_some();
    (turns.by_root, turns.saves) = (op.is_some(), saves);
    let ring = a.get("--ring").map(|p| Writer::create(Path::new(p), (a.num("--ring-mb", 16) as usize) << 20).unwrap_or_else(|e| crate::die(&format!("{p}: {e}"))));
    let explain = a.get("--explain").map(|p| std::fs::File::create(p).unwrap_or_else(|e| crate::die(&format!("{p}: {e}"))));
    let mut f = Follower {
        node: node.clone(),
        fars: fars.iter().map(|u| Some(Far::new(u).unwrap_or_else(|e| crate::die(&e)))).collect(),
        counted: vec![[0; 6]; fars.len()],
        looks: channel(),
        turns,
        list,
        // (where most views cost no question at all, each of them does for as long as something is held of which no log tells)
        forget: Duration::from_secs(a.num("--forget", if saves { 60 } else { 600 })),
        ring,
        listed: false,
        list_text,
        manager,
        tokens,
        told: Told::default(),
        ahead,
        explain,
        near: a.num("--near", 40) as usize,
        idle: Duration::from_millis(a.num("--idle", 0)),
        brought: HashMap::new(),
        swept: Instant::now(),
        left: LEFT,
        less: Wanted::new(),
        short: Default::default(),
        light: touched.map(light::Light::new),
    };
    if let Some(addr) = a.get("--rpc") {
        rpc::serve(addr, node.clone());
        // (the handshakes are most of the time a transaction takes to a sequencer far away: they are done before there is one, from
        // the first question of somebody who sends on)
        node.out.to.iter().for_each(|to| to.keep(a.num("--warm", 2).min(8) as usize, &STOP));
    }
    if node.nitro {
        node.watch_switches();
    }
    if let (Some(e), Some(l), Some(contracts)) = (ethereum, ladder, crate::rungs::of(chain)) {
        let (of, views) = (heads.clone(), node.clone());
        if op.is_some() {
            heads.remember(crate::ladder::LONG);
        }
        let proved = Box::new(move || views.newest().map(|v| v.head.clone()));
        Climb::new(l, contracts, of, proved, &fars, e).unwrap_or_else(|e| crate::die(&format!("--ladder: {e}"))).climb(&STOP);
    }
    let (t0, seconds) = (Instant::now(), a.num("--seconds", u64::MAX));
    let (mut said_at, mut first, mut whole, mut deaf, mut blind) = (None::<Instant>, true, false, false, false);
    while !STOP.load(Relaxed) && t0.elapsed().as_secs() < seconds {
        f.step();
        if !deaf && first && t0.elapsed() > Duration::from_secs(20) && node.heads.newest().is_none() {
            deaf = true;
            let h = node.heads.told();
            if known.is_some() {
                println!("no block taken in 20 s: {} connections, {} blocks signed by the chain's key and of another time (the last {} s behind this machine's clock), {} not signed by it, {} that do not read", h.connects, h.untimely, h.off, h.not_theirs, h.not_read);
            } else {
                println!("no block taken in 20 s: none that more than {agree} of the JSON-RPCs have (--agree): {} times they named different ones at a height, {} times one named none", h.not_theirs, h.not_read);
            }
        }
        let v = node.newest();
        if !blind && !deaf && v.is_none() && t0.elapsed() > Duration::from_secs(20) {
            blind = true;
            println!("no view in 20 s, though blocks are heard: {}", f.say());
        }
        if let (true, Some(v)) = (first, &v) {
            println!("the first view: block {} ({}), {} contracts, {:.0} ms after the start", v.number(), short(&v.hash()), v.pieces.len(), t0.elapsed().as_secs_f64() * 1e3);
            first = false;
        }
        if !whole && v.as_ref().is_some_and(|v| f.whole(v)) {
            println!("the list is held whole: {} slots of {} contracts, {:.0} ms after the start", v.as_ref().unwrap().slots(), v.as_ref().unwrap().pieces.len(), t0.elapsed().as_secs_f64() * 1e3);
            whole = true;
        }
        if said_at.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
            said_at = Some(Instant::now());
            let line = f.say();
            if let Some(p) = a.get("--status") {
                let tmp = format!("{p}.tmp");
                let _ = std::fs::write(&tmp, format!("{line}\n")).and_then(|_| std::fs::rename(&tmp, p));
            }
            *node.status.write().unwrap() = line;
        }
    }
    println!("{}", f.say());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::far::testing::{serve, Chain, World};
    use crate::turns::{REST, REST_DOOR};
    use shard_base::rlp;
    use shard_state::Account;

    pub(super) fn node(fars: Vec<String>, heads: Arc<Heads>, send: Vec<String>) -> Arc<Node> {
        Arc::new(Node { chain: 4663, nitro: true, heads, views: RwLock::default(), keep: 8, late: AtomicU64::new(0), wanted: Mutex::default(), used: Mutex::default(), uses: Mutex::default(), most: AtomicUsize::new(CONTRACTS), lacks: AtomicUsize::new(0), manners: fars.iter().map(|_| Arc::new(Mutex::new(Manners::new(PURSE.0)))).collect(), soon: Mutex::default(), aside: Default::default(), feeds: Vec::new(), gossip: None, fars, lines: Mutex::default(), out: crate::sent::Out::new(&send), seen: Default::default(), status: RwLock::default(), pools: RwLock::default(), window: 100, next: RwLock::default(), forecast: Mutex::default(), beliefs: Mutex::default(), pass: None, reached: AtomicU64::new(u64::MAX), turn: AtomicUsize::new(0), failed: Mutex::default(), floor: AtomicBool::new(true), tips: AtomicBool::new(true), waiting: AtomicUsize::new(0), runs: Few::new(RUNS), size: Default::default(), ladder: None, touched: None, wholes: None })
    }

    /// Each far side was seen to have the blocks as soon as they are heard; `floor`: how far apart the views are at the least.
    fn follower_at(node: Arc<Node>, list: Vec<Address>, floor: Duration) -> Follower {
        let sides = node.fars.iter().zip(&node.manners).map(|(f, m)| (crate::web::shown(f), m.clone())).collect();
        let mut turns = Turns::new(sides, list.clone(), floor, Duration::ZERO, Instant::now());
        (0..node.fars.len()).for_each(|i| turns.looked(i, Ok(vec![(Duration::ZERO, Has::It)]), 1.0, Instant::now()));
        Follower { fars: node.fars.iter().map(|u| Some(Far::new(u).unwrap())).collect(), counted: vec![[0; 6]; node.fars.len()], looks: channel(), turns, node, list, forget: Duration::from_secs(600), ring: None, listed: false, list_text: String::new(), manager: [0; 20], tokens: Tokens::default(), told: Told::default(), ahead: false, explain: None, near: 0, idle: Duration::ZERO, brought: HashMap::new(), swept: Instant::now(), left: LEFT, less: Wanted::new(), short: Default::default(), light: None }
    }

    pub(super) fn follower(node: Arc<Node>, list: Vec<Address>) -> Follower {
        follower_at(node, list, Duration::ZERO)
    }

    /// Steps until one view more has come.
    pub(super) fn view(f: &mut Follower) -> Arc<View> {
        let (t, before) = (Instant::now(), f.told.views);
        while f.told.views == before {
            assert!(t.elapsed() < Duration::from_secs(20), "{}", f.say());
            f.step();
        }
        f.node.newest().unwrap()
    }

    pub(super) fn said(chain: &Mutex<Chain>, txs: Vec<Vec<u8>>) -> Said {
        let g = chain.lock().unwrap();
        let b = g.blocks.last().unwrap();
        Said { number: b.0, hash: b.1, parent: None, state_root: None, header: None, time: 0, l1_block: 0, heard: shard_base::now_ns(), txs }
    }

    pub(super) fn n(i: u64) -> Word {
        word(&i.to_be_bytes())
    }

    /// sload(sload(calldata word)) + 1, returned; and one that reverts with its calldata's first word
    const READS: &[u8] = &[0x5f, 0x35, 0x54, 0x54, 0x60, 1, 0x01, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3];
    const REVERTS: &[u8] = &[0x5f, 0x35, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xfd];

    /// Calls `to` with what it was itself given, and returns 1 or 0: whether that went well. (It goes on either way.)
    fn tries(to: Address) -> Vec<u8> {
        let mut c = vec![0x36, 0x5f, 0x5f, 0x37, 0x5f, 0x5f, 0x36, 0x5f, 0x5f, 0x73];
        c.extend(to);
        c.extend([0x5a, 0xf1, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3]);
        c
    }

    fn world() -> World {
        let mut w = World::default();
        for (a, code) in [(1u8, READS), (2, REVERTS), (3, &[0xef, 0xf0, 0, 0][..])] {
            let slots = (0..50).map(|i| (n(i), n(i + 100))).chain((100..150).map(|i| (n(i), n(i * 2)))).collect();
            w.contracts.insert([a; 20], (Account { nonce: 1, balance: vec![a], ..Account::default() }, slots, code.to_vec()));
        }
        w
    }

    #[test]
    fn every_flag_that_is_read_is_known_and_no_other_is_passed_over() {
        let read = crate::args::read_in(include_str!("node.rs"));
        assert!(read.len() > 25 && read.contains("--far"), "{read:?}");
        read.iter().for_each(|f| assert!(VALUED.contains(f) || SWITCHES.contains(f), "{f}"));
        let of = |w: &str| flags_ok(&Args::of(format!("part {w}").split_whitespace().map(str::to_string)));
        assert_eq!(of("--chain base --every 500 --no-ahead --far 127.0.0.1:1 --far 127.0.0.1:2 --ethereum URL --attested --trust 0x00"), Ok(()));
        let open = |w: &str| opens(&Args::of(format!("part --chain base {w}").split_whitespace().map(str::to_string))).unwrap().map(|o| (o.bind.to_string(), o.ip.map(|ip| ip.to_string())));
        assert_eq!([open(""), open("--listen 0.0.0.0:9222"), open("--listen 0.0.0.0:9222 --at 9.9.9.9"), open("--listen 9.9.9.9:9222")], [None, Some(("0.0.0.0:9222".into(), None)), Some(("0.0.0.0:9222".into(), Some("9.9.9.9".into()))), Some(("9.9.9.9:9222".into(), Some("9.9.9.9".into())))]);
        assert_eq!(of("--chain base --no-receipts --no-ahead"), Ok(()));
        for (w, why) in [("--chain arbitrum --no-receipts", "whose own nodes are asked"), ("--chain optimism --no-receipts", "whose own nodes are asked"), ("--chain-id 8453 --no-receipts", "whose own nodes are asked"), ("--no-receipts yes", "takes no value"), ("--every-ms 5000", "not a flag of part's"), ("--no-ahead false", "takes no value"), ("--every --no-ahead", "a value is asked for"), ("--chain base --ladder", "with --chain and --ethereum"), ("--chain-id 5 --ethereum URL --ladder", "with --chain and --ethereum"), ("--chain base --ethereum URL --ladder --events URL", "told in Ethereum's events"), ("--chain robinhood --ethereum URL --events URL", "with --ladder"), ("--attested", "with --ethereum"), ("--ethereum URL --trust 0x00", "with --attested"), ("--chain base --agree 1", "with --chain-id"), ("--chain base --chain-id 8453", "one of them"), ("--chain base --archive none", "whose sequencer has a feed"), ("--chain-id 5 --feed URL", "whose sequencer has a feed"), ("--chain robinhood --want 3", "are gossiped"), ("--chain base --at 1.2.3.4", "with --listen"), ("--chain arbitrum --listen 0.0.0.0:9222", "whose blocks are gossiped"), ("--chain base --listen 9222", "an IPv4 address of this machine and a port"), ("--chain base --listen 0.0.0.0:80", "1024 or above"), ("--chain base --listen 0.0.0.0:9222 --at here", "the IPv4 address"), ("--chain base --send-to URL", "with --rpc"), ("--chain base --warm 3", "with --rpc"), ("--chain base --pass URL", "with --rpc")] {
            assert!(of(w).is_err_and(|e| e.contains(why)), "{w}");
        }
        assert_eq!((of("--chain arbitrum --feed URL --feed URL --archive none"), of("--chain base --want 3")), (Ok(()), Ok(())));
        assert_eq!(of("--chain base --rpc 127.0.0.1:0 --send-to URL --send-to URL --warm 0 --pass URL"), Ok(()));
        assert_eq!((of("--chain arbitrum --ethereum URL --attested --ladder --events URL --events URL"), of("--chain world --ethereum URL --ladder")), (Ok(()), Ok(())));
    }

    #[test]
    fn the_ladder_is_told_at_the_door_and_in_the_status_only_where_it_is_kept() {
        let chain = Arc::new(Mutex::new(Chain::default()));
        chain.lock().unwrap().add(world());
        let heads = Arc::new(Heads::default());
        let ask = |node: &Node, method: &str| rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{method}\",\"params\":[]}}"), node);
        let without = node(vec![serve(chain.clone())], heads.clone(), vec![]);
        assert!(ask(&without, "shard_ladder").contains("\"code\":-32601,\"message\":\"shard_ladder: this node does not look at Ethereum for it (--ladder)\""));
        let mut with = Arc::into_inner(node(vec![serve(chain.clone())], heads.clone(), vec![])).unwrap();
        with.ladder = Some(Arc::new(Ladder::new(4663, None)));
        let with = Arc::new(with);
        assert!(ask(&with, "shard_ladder").contains("\"result\":{\"chain\":4663,\"ethereum\":null,\"signed\":null,\"asserted\":null,"));
        // the status is as it was, and with the ladder it has one more member at its end
        let (a, b) = (follower(without, vec![[3; 20]]), follower(with, vec![[3; 20]]));
        let (a, b) = (a.say(), b.say());
        assert!(a.ends_with("\"send\":[]}") && !a.contains("ladder"), "{a}");
        assert!(b.contains("\"send\":[],\"ladder\":{\"asserted\":null,\"age_s\":null,") && b.ends_with("}}") && Val::parse(b.as_bytes()).is_some(), "{b}");
    }

    #[test]
    fn lines_of_the_list_that_name_no_pool_are_told_of() {
        let (a, id) = ("0x0101010101010101010101010101010101010101", format!("v4:0x{}", "ab".repeat(32)));
        let list = format!("# some\n{a}=v3-USDG-WETH-500\n{a}=my first pool\n\n{a}\n{id}=v4-USDG-WETH-500-10\n{id}=v4-USDG-WETH-500-k0123abcd\n{id}=the big one\n");
        assert_eq!(no_pools(&list, &[9; 20], &Tokens::default()), ["my first pool", a, "the big one"]);
    }

    /// A far side that proves only its newest block has gone on when the door asks at the newest view's: what was lacking comes with
    /// the next view, and the answer with that. But a question at a block by its number is not another's to answer.
    #[test]
    fn what_nobody_proves_any_more_is_answered_when_the_next_view_brings_it() {
        let chain = Arc::new(Mutex::new(Chain { newest_only: true, ..Chain::default() }));
        chain.lock().unwrap().add(world());
        let heads = Arc::new(Heads::default());
        let node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
        heads.say(said(&chain, vec![]));
        let mut f = follower(node.clone(), vec![[3; 20]]);
        view(&mut f);
        let ask = |node: &Node, method: &str, params: &str| rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{method}\",\"params\":[{params}]}}"), node);
        // (it has a block that was not heard yet)
        chain.lock().unwrap().add(world());
        let (two, call) = (format!("\"0x{}\"", "02".repeat(20)), format!("{{\"to\":\"0x{}\",\"data\":\"0x{}\"}}", "01".repeat(20), hex(&n(7))));
        let all = [("eth_getBalance", format!("{two},\"latest\"")), ("eth_getStorageAt", format!("{two},\"0x5\"")), ("eth_call", format!("{call},\"latest\""))];
        let t = Instant::now();
        assert!(ask(&node, "eth_getBalance", &format!("{two},\"0x64\"")).contains("-32010") && t.elapsed() < WAIT / 2);
        // (a machine with much to do may take longer for the views than the door waits for them: then it is asked again, as it says)
        let patient = move |node: &Node, m: &str, p: &str| loop {
            let (since, said) = (Instant::now(), ask(node, m, p));
            if !said.contains("-32010") || since.elapsed() < BRINGS.0 * 9 / 10 {
                return said;
            }
        };
        let asked: Vec<_> = all.into_iter().map(|(m, p)| { let node = node.clone(); std::thread::spawn(move || patient(&node, m, &p)) }).collect();
        // (a call reads one slot after the other: each time the next view has one more)
        while !asked.iter().all(|a| a.is_finished()) {
            assert!(t.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(200));
            heads.say(said(&chain, vec![]));
            view(&mut f);
            chain.lock().unwrap().add(world());
        }
        let got: Vec<String> = asked.into_iter().map(|a| a.join().unwrap()).collect();
        assert!(got[0].contains("\"result\":\"0x2\"") && got[1].contains(&format!("\"result\":{}", data(&n(105)))) && got[2].contains(&format!("\"result\":{}", data(&n(215)))), "{got:?}");
    }

    /// What no far side gives is refused after two seconds, or one try, though one view comes after the other; what waits behind it in
    /// the same line is answered; the views go on; and nobody is said to have refused what nobody was asked.
    #[test]
    fn what_nobody_gives_is_refused_soon_and_the_views_go_on() {
        let no_block: fn(String) -> String = |t| t.replace("missing trie node 5c1f (path )", "header for hash not found");
        for twist in [None, Some(no_block)] {
            let sides: Vec<_> = (0..2).map(|_| Arc::new(Mutex::new(Chain { lost: Some([2; 20]), twist, ..Chain::default() }))).collect();
            let grow = || {
                for c in &sides {
                    c.lock().unwrap().add(world());
                }
            };
            grow();
            let heads = Arc::new(Heads::default());
            let node = node(sides.iter().map(|c| serve(c.clone())).collect(), heads.clone(), vec![]);
            heads.say(said(&sides[0], vec![]));
            let mut f = follower(node.clone(), vec![[1; 20]]);
            view(&mut f);
            let balance = |id: u8, a: u8| format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"eth_getBalance\",\"params\":[\"0x{}\",\"latest\"]}}", hex(&[a; 20]));
            let (t, both, by) = (Instant::now(), format!("[{},{}]", balance(1, 2), balance(2, 1)), node.clone());
            let asked = std::thread::spawn(move || (rpc::reply(&both, &*by), t.elapsed()));
            let mut longest = Duration::ZERO;
            while !asked.is_finished() {
                std::thread::sleep(Duration::from_millis(100));
                grow();
                heads.say(said(&sides[0], vec![]));
                let t = Instant::now();
                view(&mut f);
                longest = longest.max(t.elapsed());
            }
            let ((got, took), calls) = (asked.join().unwrap(), sides.iter().map(|c| c.lock().unwrap().asked.iter().filter(|a| a.contains(&hex(&[2; 20]))).count()).sum::<usize>());
            println!("{took:?}, {calls} calls, {longest:?} for a view: {got}");
            assert!(got.contains("-32010") && got.contains("\"id\":2,\"result\":\"0x1\""), "{got}");
            assert!(took > Duration::from_secs(1) && took < Duration::from_secs(5) && longest < Duration::from_secs(2) && calls < 200, "{took:?}, {calls} calls, {longest:?} for a view");
            let late = node.fetch(&node.newest().unwrap(), &Keys { accounts: BTreeSet::from([[9; 20]]), ..Keys::default() }, Instant::now()).unwrap_err();
            assert!(late.why.contains("no time was left"), "{}", late.why);
        }
    }

    /// The door of a node that begins with one contract and no slot of it: what is asked is fetched, proved, answered,
    /// held; a call runs here; views kept answer for their blocks; a far side that lies or is late costs nothing.
    #[test]
    fn what_is_asked_at_the_door_is_answered_and_held_from_then_on() {
        let chain = Arc::new(Mutex::new(Chain::default()));
        let mut w = world();
        chain.lock().unwrap().add(w.clone());
        let liar = Arc::new(Mutex::new(Chain::default()));
        liar.lock().unwrap().add(World::default());
        let heads = Arc::new(Heads::default());
        let node = node(vec![serve(liar.clone()), serve(chain.clone())], heads.clone(), vec![]);
        let ask = |method: &str, params: &str| rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{method}\",\"params\":[{params}]}}"), &*node);
        assert!(ask("eth_blockNumber", "").contains("-32002"));
        let mut f = follower(node.clone(), vec![[1; 20]]);
        heads.say(said(&chain, vec![]));
        for _ in 0..6 {
            f.step();
        }
        // (the first side does not have the block: the second did)
        assert_eq!((node.newest().unwrap().number(), node.newest().unwrap().slots(), f.turns.sides[0].views, f.turns.sides[1].views), (100, 0, 0, 1));
        assert_eq!(ask("eth_blockNumber", ""), r#"{"jsonrpc":"2.0","id":1,"result":"0x64"}"#);
        let one = format!("\"0x{}\"", "01".repeat(20));
        let result = |x: u64| format!("\"result\":\"0x{}\"", hex(&n(x)));
        assert!(ask("eth_getStorageAt", &format!("{one},\"0x7\",\"latest\"")).contains(&result(107)));
        assert!(ask("eth_getStorageAt", &format!("{one},\"0x99999\"")).contains(&result(0)));
        // a call: two reads, the second known by the first; the answer in as many runs as that takes
        let call = |to: &str, x: u64, tag: &str| ask("eth_call", &format!("{{\"to\":{to},\"data\":\"0x{}\"}}{tag}", hex(&n(x))));
        assert!(call(&one, 5, "").contains(&result(211)), "{}", call(&one, 5, ""));
        let revert = call(&format!("\"0x{}\"", "02".repeat(20)), 9, ",\"0x64\"");
        assert!(revert.contains("\"code\":3") && revert.contains(&format!("\"data\":\"0x{}\"", hex(&n(9)))), "{revert}");
        assert!(call(&format!("\"0x{}\"", "03".repeat(20)), 9, "").contains("Stylus"));
        assert!(ask("eth_getBalance", &format!("\"0x{}\"", "02".repeat(20))).contains("\"result\":\"0x2\""));
        assert!(ask("eth_getCode", &one).contains(&hex(READS)) && ask("eth_getTransactionCount", &format!("\"0x{}\"", "aa".repeat(20))).contains("\"0x0\""));
        // the next block: all of that is of the part, and changes with it
        w.contracts.get_mut(&[1; 20]).unwrap().1.insert(n(105), n(777));
        chain.lock().unwrap().add(w.clone());
        heads.say(said(&chain, vec![vec![0xc0, 7]]));
        for _ in 0..4 {
            f.step();
        }
        let v = node.newest().unwrap();
        assert_eq!((v.number(), v.pieces[&[1; 20]].len()), (101, 4), "slots 7, 0x99999, 5 and 105");
        let before = chain.lock().unwrap().asked.len();
        assert!(call(&one, 5, "").contains(&result(778)) && call(&one, 5, ",\"0x64\"").contains(&result(211)), "the newest block, and the one before by its number");
        assert!(call(&one, 5, &format!(",{{\"blockHash\":\"0x{}\"}}", hex(&v.hash()))).contains(&result(778)));
        assert_eq!(chain.lock().unwrap().asked.len(), before, "nothing was asked of anybody");
        assert!(call(&one, 5, ",\"0x63\"").contains("-32003") && ask("eth_getBlockByNumber", "\"latest\",false").contains("\"baseFeePerGas\":\"0x1312d00\""));
        // the newest by its other names; a block's transactions by their hashes, as far as they were heard, and only so
        assert!([",null", ",{\"blockNumber\":\"latest\"}", ",{\"blockNumber\":\"0x65\"}"].iter().all(|t| call(&one, 5, t).contains(&result(778))));
        let whole = |tag: &str| rpc::member(rpc::member(&ask("eth_getBlockByNumber", &format!("\"{tag}\",false")), "result").unwrap(), "transactionsWhole").unwrap().to_string();
        assert!(ask("eth_getBlockByNumber", "\"0x65\",false").contains(&format!("\"transactions\":[{}]", data(&keccak256(&[0xc0, 7])))) && whole("0x65") == "false");
        assert!(ask("eth_getBlockByNumber", "\"0x64\",false").contains("\"transactions\":[]") && ask("eth_getBlockByNumber", "\"latest\",true").contains("-32005"));
        // what cannot be fetched is refused, with why (`latest` is a block that nobody has any more)
        let blocks = std::mem::take(&mut chain.lock().unwrap().blocks);
        let gone = ask("eth_getStorageAt", &format!("{one},\"0x1234\""));
        assert!(gone.contains("-32010") && gone.contains("not to be had with a proof"), "{gone}");
        assert!(ask("eth_getStorageAt", &format!("{one},\"0x7\"")).contains(&result(107)), "what is held is answered all the same");
        chain.lock().unwrap().blocks = blocks;
        // blocks the far side has, told falsely by one: the other's are taken
        liar.lock().unwrap().blocks = chain.lock().unwrap().blocks.clone();
        f.turns.sides[1].took = 1e6; // (so that the liar is asked first)
        liar.lock().unwrap().twist = Some(|t| t.replace("\"accountProof\":[\"0xf8", "\"accountProof\":[\"0xf9"));
        let mut last = 0;
        // (where the machine is slow what he says may come too late to be looked at: then he is asked again)
        while last < 5 || f.turns.sides[0].lied == 0 && last < 200 {
            last += 1;
            w.contracts.get_mut(&[1; 20]).unwrap().1.insert(n(105), n(800 + last));
            chain.lock().unwrap().add(w.clone());
            liar.lock().unwrap().blocks = chain.lock().unwrap().blocks.clone();
            heads.say(said(&chain, vec![]));
            for _ in 0..3 {
                f.step();
            }
        }
        assert_eq!((node.newest().unwrap().slot(&[1; 20], &n(105)), f.turns.sides[0].views), (Some(n(800 + last)), 0));
        assert!(f.turns.sides[0].lied >= 1, "{}", f.say());
        assert!(Val::parse(f.say().as_bytes()).is_some_and(|(_, rest)| rest.is_empty()));
    }

    /// One call may take all the memory that a service has to spare for a few of them: so few are run at once, and one that got no turn
    /// in its time is told to ask again. What is no call does not wait for them.
    #[test]
    fn a_call_waits_while_as_many_are_run_as_there_is_memory_for() {
        let chain = Arc::new(Mutex::new(Chain::default()));
        chain.lock().unwrap().add(world());
        let heads = Arc::new(Heads::default());
        let node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
        heads.say(said(&chain, vec![]));
        view(&mut follower(node.clone(), vec![[1; 20]]));
        let ask = |method: &str, what: String, ms: u64| node.answer(&Request { id: "1".into(), method: method.into(), written: what.clone(), params: vec![what] }, Instant::now() + Duration::from_millis(ms)).map_err(|e| (e.code, e.why));
        let call = |ms: u64| ask("eth_call", format!("{{\"to\":\"0x{}\",\"data\":\"0x{}\"}}", hex(&[1; 20]), hex(&n(7))), ms);
        let is = Ok(data(&n(215)));
        assert_eq!(call(5000), is);
        let mut others = [(); RUNS].map(|_| Some(node.runs.place(Instant::now()).unwrap()));
        let t = Instant::now();
        assert!(call(200).is_err_and(|e| e.0 == -32010 && e.1.contains("2 calls are run at a time")) && t.elapsed() >= Duration::from_millis(200));
        assert!(ask("eth_getBalance", format!("0x{}", hex(&[1; 20])), 200).is_ok());
        // one of them ends while it waits
        std::thread::scope(|s| {
            let waits = s.spawn(|| call(5000));
            std::thread::sleep(Duration::from_millis(50));
            others[0] = None;
            assert_eq!(waits.join().unwrap(), is);
        });
        assert_eq!(call(5000), is);
    }

    /// What only the nodes of a chain answer for as if it were a contract is told apart from a contract that fails: a call
    /// that goes on after it is refused too.
    #[test]
    fn a_call_that_needs_what_only_the_chains_own_nodes_have_is_refused_even_if_it_would_go_on() {
        let system = |n: u8| std::array::from_fn(|i| if i == 19 { n } else { 0 });
        let mut token = [0u8; 20];
        (token[0], token[19]) = (0xb2, 9);
        let mut w = world();
        let all = [system(0x64), system(0x6c), system(0xc8), token, [2; 20]];
        for (i, to) in all.into_iter().enumerate() {
            w.contracts.insert([0x40 + i as u8; 20], (Account { nonce: 1, ..Account::default() }, BTreeMap::new(), tries(to)));
        }
        // (a token's code as Base's state has it: one byte that no machine runs)
        w.contracts.insert(token, (Account { nonce: 1, ..Account::default() }, BTreeMap::new(), vec![0xef]));
        for (chain_id, nitro) in [(42_161, true), (8453, false)] {
            let chain = Arc::new(Mutex::new(Chain::default()));
            chain.lock().unwrap().add(w.clone());
            let heads = Arc::new(Heads::default());
            let mut node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
            let inner = Arc::get_mut(&mut node).unwrap();
            (inner.chain, inner.nitro) = (chain_id, nitro);
            let mut f = follower(node.clone(), vec![[1; 20]]);
            heads.say(said(&chain, vec![]));
            while node.newest().is_none() {
                f.step();
            }
            let call = |i: u8, signature: &str| rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_call\",\"params\":[{{\"to\":\"0x{}\",\"data\":\"0x{}\"}},\"latest\"]}}", hex(&[0x40 + i; 20]), hex(&keccak256(signature.as_bytes())[..4])), &*node);
            let (went, failed) = (format!("\"result\":\"0x{}\"", hex(&n(1))), format!("\"result\":\"0x{}\"", hex(&n(0))));
            // a contract that reverts: so the call says
            assert!(call(4, "any()").contains(&failed), "{}", call(4, "any()"));
            if nitro {
                assert!(call(0, "arbBlockNumber()").contains(&went) && call(0, "arbChainID()").contains(&went));
                for (i, signature, what) in [(0, "arbOSVersion()", "ArbSys"), (0, "arbBlockHash(uint256)", "ArbSys"), (1, "getPricesInWei()", "ArbOS")] {
                    let said = call(i, signature);
                    assert!(said.contains("-32005") && said.contains(what), "{signature}: {said}");
                }
            } else {
                let said = call(3, "balanceOf(address)");
                assert!(said.contains("-32005") && said.contains("Base"), "{said}");
                assert!(call(0, "arbOSVersion()").contains(&went), "on another chain these are addresses with nothing at them");
            }
            // what is not a contract of any chain is refused where it is asked of itself
            let node_interface = rpc::reply("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_call\",\"params\":[{\"to\":\"0x00000000000000000000000000000000000000c8\"},\"latest\"]}", &*node);
            assert_eq!(node_interface.contains("-32005"), nitro, "{node_interface}");
        }
    }

    /// A v3 pool of the list: the ticks around its price are held; when the price goes away they are let go after a while,
    /// and what somebody asked for at the door is not, until nobody has asked for it for long. The ring says each.
    #[test]
    fn what_a_pools_window_has_left_is_let_go_and_what_the_door_asked_for_is_not() {
        let pool = [7u8; 20];
        // slot 0: the price, the tick, the oracle's place (index, how many there are)
        let slot0 = |tick: i32, index: u8| {
            let mut w = [0u8; 32];
            (w[31], w[8], w[6]) = (1, index, 200);
            w[9..12].copy_from_slice(&tick.to_be_bytes()[1..]);
            w
        };
        // a word of the bitmap (v3 keeps it at slot 6, the ticks at slot 5): bit 3 of word 0 is tick 30
        let of_map = |key: i64, at: u64| keccak256(&[crate::uni::int_word(key), n(at)].concat());
        let (word0, tick30) = (of_map(0, 6), of_map(30, 5));
        let mut w = World::default();
        let slots = [(n(0), slot0(5, 0)), (word0, n(8)), (tick30, n(1234)), (n(40), n(4))];
        w.contracts.insert(pool, (Account { nonce: 1, balance: vec![1], ..Account::default() }, slots.into(), READS.to_vec()));
        let chain = Arc::new(Mutex::new(Chain::default()));
        let heads = Arc::new(Heads::default());
        let node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
        let mut f = follower(node.clone(), vec![pool]);
        (f.list_text, f.left) = (format!("0x{}=v3-A-B-500", hex(&pool)), Duration::from_millis(400));
        let dir = std::env::temp_dir().join(format!("evm-shard-part-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        f.ring = Some(Writer::create(&dir.join("ring"), 1 << 20).unwrap());
        let mut ring = shard_base::ring::Reader::open(&dir.join("ring")).unwrap();
        ring.seek_oldest();
        // (and two more: the second stores nothing)
        let (other, bare) = ([8u8; 20], [9u8; 20]);
        w.contracts.insert(other, (Account { nonce: 1, ..Account::default() }, [(n(2), n(22))].into(), READS.to_vec()));
        w.contracts.insert(bare, (Account { nonce: 1, ..Account::default() }, BTreeMap::new(), READS.to_vec()));
        let block = |f: &mut Follower, w: &World| {
            chain.lock().unwrap().add(w.clone());
            heads.say(said(&chain, vec![]));
            let t = Instant::now();
            while node.newest().is_none_or(|v| v.hash() != chain.lock().unwrap().blocks.last().unwrap().1) {
                assert!(t.elapsed() < Duration::from_secs(10), "{}", f.say());
                f.step();
            }
            node.newest().unwrap()
        };
        let set = |w: &mut World, k: Word, v: Word| {
            w.contracts.get_mut(&pool).unwrap().1.insert(k, v);
        };
        // (the bitmap's word first, then the tick it marks; the door asks for slot 40)
        for i in 1..4 {
            set(&mut w, n(0), slot0(5 + i, 0));
            block(&mut f, &w);
        }
        for (of, slot, is) in [(pool, "0x28", 4), (other, "0x2", 22), (bare, "0x5", 0)] {
            assert!(rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_getStorageAt\",\"params\":[\"0x{}\",\"{slot}\"]}}", hex(&of)), &*node).contains(&hex(&n(is))));
        }
        set(&mut w, n(0), slot0(3, 1));
        let v = block(&mut f, &w);
        assert_eq!([word0, tick30, n(40), n(8), n(9)].map(|k| v.slot(&pool, &k)), [Some(n(8)), Some(n(1234)), Some(n(4)), Some(n(0)), Some(n(0))]);
        // the price goes far away, and the oracle on: nothing is let go at once
        set(&mut w, n(0), slot0(90_000, 5));
        block(&mut f, &w);
        set(&mut w, n(0), slot0(90_001, 5));
        let v = block(&mut f, &w);
        assert!(v.slot(&pool, &tick30).is_some() && v.slot(&pool, &n(8)).is_some());
        let before = v.slots();
        for i in 0..8 {
            std::thread::sleep(Duration::from_millis(80));
            set(&mut w, n(0), slot0(90_002 + i, 5));
            set(&mut w, n(40), n(50 + i as u64));
            block(&mut f, &w);
        }
        let v = node.newest().unwrap();
        assert_eq!([word0, tick30, n(8), n(9), n(40), n(0), n(13)].map(|k| v.slot(&pool, &k)), [None, None, None, None, Some(n(57)), Some(slot0(90_009, 5)), Some(n(0))]);
        assert!(v.slots() < before, "{} of {before}", v.slots());
        // and it comes back with the price
        for i in 0..3 {
            set(&mut w, n(0), slot0(20 + i, 5));
            block(&mut f, &w);
        }
        assert_eq!(node.newest().unwrap().slot(&pool, &tick30), Some(n(1234)));
        // what the door asked for goes when nobody has asked for it for so long: a slot, and a contract
        assert!(node.newest().unwrap().slot(&other, &n(2)) == Some(n(22)) && node.newest().unwrap().slot(&pool, &n(40)).is_some());
        assert!(node.newest().unwrap().pieces[&bare].follows(&n(5)));
        f.forget = Duration::from_millis(100);
        for i in 0..6 {
            std::thread::sleep(Duration::from_millis(80));
            // (of the one that stores nothing the balance is still asked for, and its slot no more)
            assert!(rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_getBalance\",\"params\":[\"0x{}\"]}}", hex(&bare)), &*node).contains("result"));
            set(&mut w, n(0), slot0(23 + i, 5));
            block(&mut f, &w);
        }
        let v = node.newest().unwrap();
        assert!(!v.pieces.contains_key(&other) && v.slot(&pool, &n(40)).is_none() && v.slot(&pool, &tick30) == Some(n(1234)));
        assert!(!v.pieces[&bare].follows(&n(5)));
        // the ring: who reads it by its rules holds, of all it was told, what the node holds, and nothing that is gone
        let (mut held, mut listings, mut gone, mut blocks) = (HashMap::<(Address, Word), Word>::new(), 0, 0, 0);
        loop {
            let shard_base::ring::Poll::Rec(r) = ring.poll() else { break };
            match r.kind {
                rec::SLOT => {
                    let s = rec::Slot::read(r.data).unwrap();
                    held.insert((s.address, s.key), s.value);
                }
                rec::GONE => {
                    let g = rec::Gone::read(r.data).unwrap();
                    gone += held.remove(&(g.address, g.key)).is_some() as usize;
                }
                rec::HELD => {
                    let h = rec::Held::read(r.data).unwrap();
                    assert_eq!((h.address, h.slots), (other, 0));
                    held.retain(|(a, _), _| *a != h.address);
                }
                rec::POOL => listings += (rec::Pool::read(r.data).unwrap().flags & rec::POOL_ALL != 0) as usize,
                rec::BLOCK => blocks += 1,
                _ => {}
            }
        }
        let is: HashMap<(Address, Word), Word> = v.pieces.values().flat_map(|p| p.slots().map(|(k, x)| ((p.address, keccak256(&k)), x))).collect();
        assert!(held == is && gone >= 5 && listings == 1 && blocks > 20, "{} told and {} held; {gone} gone, {listings} listings, {blocks} blocks", held.len(), is.len());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A transaction on the feed, whose block no far side has yet: the pool's state after it is there at `pending`
    /// and not at `latest`; the block's proof then says the same. What the transactions read of another contract is
    /// followed by running those that go there.
    #[test]
    fn the_feeds_transactions_are_run_ahead_of_the_proofs() {
        // pool: slot 0 += slot 3 of the other contract (asked of it by a call); other: returns its slot 3, or, given
        // anything, adds 1 to it
        let (pool, other) = ([1u8; 20], [2u8; 20]);
        let mut code = vec![0x60, 0x20, 0x5f, 0x5f, 0x5f, 0x5f, 0x73];
        code.extend(other);
        code.extend([0x5a, 0xf1, 0x50, 0x5f, 0x51, 0x5f, 0x54, 0x01, 0x5f, 0x55, 0x00]);
        let mut w = World::default();
        w.contracts.insert(pool, (Account { nonce: 1, ..Account::default() }, [(n(0), n(1000)), (n(9), n(1))].into(), code));
        w.contracts.insert(other, (Account { nonce: 1, ..Account::default() }, [(n(3), n(7)), (n(4), n(1))].into(), vec![0x36, 0x60, 13, 0x57, 0x60, 3, 0x54, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3, 0x5b, 0x60, 3, 0x54, 0x60, 1, 0x01, 0x60, 3, 0x55, 0x00]));
        let chain = Arc::new(Mutex::new(Chain::default()));
        chain.lock().unwrap().add(w.clone());
        let heads = Arc::new(Heads::default());
        let node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
        let mut f = follower(node.clone(), vec![pool]);
        (f.ahead, f.near) = (true, 5);
        // (whatever is run for the door meanwhile: the forecast waits for none of it)
        let _busy = [(); RUNS].map(|_| node.runs.place(Instant::now()).unwrap());
        let key = secp256k1::SecretKey::from_slice(&[0x42; 32]).unwrap();
        let to = |to: Address, nonce: u64, data: Vec<u8>| crate::keep::Tx { chain: 4663, nonce, tip: 0, max_fee: 1 << 40, gas: 200_000, to, value: 0, data }.signed(&key).unwrap().0;
        let tx = |nonce: u64| to(pool, nonce, vec![]);
        let ask = |method: &str, params: &str| rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{method}\",\"params\":[{params}]}}"), &*node);
        let at = |tag: &str| ask("eth_getStorageAt", &format!("\"0x{}\",\"0x0\",\"{tag}\"", "01".repeat(20)));
        let me = crate::txs::read(&tx(1), 4663).unwrap().from;
        let nonce = |tag: &str| {
            let said = ask("eth_getTransactionCount", &format!("\"0x{}\",\"{tag}\"", hex(&me)));
            u64::from_str_radix(said.split("\"result\":\"0x").nth(1).unwrap_or_else(|| panic!("{said}")).trim_end_matches("\"}"), 16).unwrap()
        };
        let until = |what: &str, f: &mut dyn FnMut() -> bool| {
            let t = Instant::now();
            while !f() {
                assert!(t.elapsed() < Duration::from_secs(20), "{what}: {}", node.forecast.lock().unwrap());
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        heads.say(said(&chain, vec![]));
        until("the first view", &mut || f.step() && node.newest().is_some());
        ask("eth_getStorageAt", &format!("\"0x{}\",\"0x0\"", "01".repeat(20)));
        for i in 1..=4u64 {
            // the block as its maker says it, its transaction in it; the far side is asked for it only later
            w.contracts.get_mut(&pool).unwrap().1.insert(n(0), n(1000 + 7 * i));
            let was = format!("\"result\":\"0x{}\"", hex(&n(1000 + 7 * (i - 1))));
            let is = format!("\"result\":\"0x{}\"", hex(&n(1000 + 7 * i)));
            chain.lock().unwrap().add(w.clone());
            heads.say(said(&chain, vec![tx(i)]));
            // (the sender's next number by what was heard, whether it was run or not; at `latest` this chain knows no sender)
            assert_eq!((nonce("pending"), nonce("latest")), (i + 1, 0));
            if i > 1 {
                // (the first time the other contract is not known: it is fetched, and nothing is said meanwhile)
                until("the forecast", &mut || at("pending").contains(&is));
                assert!(at("latest").contains(&was), "{}", at("latest"));
                assert!(ask("shard_pools", "\"pending\"").contains("\"ahead\":{\"block\":"));
            }
            until("the block's proof", &mut || f.step() && node.newest().unwrap().number() == 100 + i);
            assert!(at("latest").contains(&is));
            until("what it needs is known", &mut || !node.forecast.lock().unwrap().contains("\"known\":0"));
        }
        // (block 101 is not counted: the pool's slot was not held before it)
        until("the proofs held against the forecasts", &mut || node.forecast.lock().unwrap().contains("\"right\":3,\"wrong\":0,\"missed\":0,\"vain\":0,\"lately\""));
        // the other contract's slot was needed by several transactions: those that go to it are run from now on
        let mut i = 4;
        while node.forecast.lock().unwrap().contains("\"near\":0") {
            i += 1;
            assert!(i < 12, "{}", node.forecast.lock().unwrap());
            w.contracts.get_mut(&pool).unwrap().1.insert(n(0), n(1000 + 7 * i));
            chain.lock().unwrap().add(w.clone());
            heads.say(said(&chain, vec![tx(i)]));
            until("one block more", &mut || f.step() && node.newest().unwrap().number() == 100 + i);
            std::thread::sleep(Duration::from_millis(100));
        }
        w.contracts.get_mut(&other).unwrap().1.insert(n(3), n(8));
        chain.lock().unwrap().add(w.clone());
        heads.say(said(&chain, vec![to(other, i + 1, vec![1])]));
        until("the block of the other contract", &mut || f.step() && node.newest().unwrap().number() == 101 + i);
        std::thread::sleep(Duration::from_millis(100));
        w.contracts.get_mut(&pool).unwrap().1.insert(n(0), n(1000 + 7 * i + 8));
        chain.lock().unwrap().add(w.clone());
        heads.say(said(&chain, vec![tx(i + 2)]));
        until("a forecast on what was followed", &mut || at("pending").contains(&hex(&n(1000 + 7 * i + 8))));
        assert!(!node.newest().unwrap().pieces.contains_key(&other), "followed, not held");
        // the chain turns before that block is proved: another is at its height, without the transaction, and one after it with
        // another one. What the block that is no more did is told no more
        let number = 102 + i;
        let branch = |number: u64, tag: u8, txs: Vec<Vec<u8>>| Said { number, hash: [tag; 32], parent: None, state_root: None, header: None, time: 0, l1_block: 0, heard: shard_base::now_ns(), txs };
        heads.say(branch(number, 0xe1, vec![vec![0xc0]]));
        until("the other branch", &mut || at("pending").contains(&hex(&n(1000 + 7 * i))) && ask("shard_pools", "\"pending\"").contains(&format!("\"ahead\":{{\"block\":{number},")));
        heads.say(branch(number + 1, 0xe2, vec![tx(i + 3)]));
        until("its next block", &mut || at("pending").contains(&hex(&n(1000 + 7 * i + 8))) && ask("shard_pools", "\"pending\"").contains(&format!("\"ahead\":{{\"block\":{},", number + 1)));
        // and the blocks run rightly were proved by their storage's root, no slot asked for
        assert!(f.told.believed >= 3 && f.told.believed <= f.told.moved, "{}", f.say());
    }

    /// A far side that refuses logs, in whatever words, is asked for all else as before, and not for them again at once.
    #[test]
    fn a_refusal_of_logs_says_nothing_of_other_questions() {
        for (status, said) in [("429 Too Many Requests", Miss::Slower), ("403 Forbidden", Miss::Refused(String::new()))] {
            let chain = Arc::new(Mutex::new(Chain { no: Some(("eth_getLogs", status)), ..Chain::default() }));
            chain.lock().unwrap().add(world());
            let node = node(vec![serve(chain.clone())], Arc::new(Heads::default()), vec![]);
            let until = || Instant::now() + Duration::from_secs(1);
            let logs = || node.asked(For::Logs, 1, until(), |f, wait| f.one("eth_getLogs", "{}".into(), wait)).unwrap_err();
            let ask = |who| node.asked(who, 4, until(), |f, wait| f.latest(wait)).map(|_| ());
            assert_eq!(std::mem::discriminant(&logs()), std::mem::discriminant(&said));
            assert_eq!((logs(), ask(For::Ahead), ask(For::Door)), (Miss::Slower, Ok(()), Ok(())));
            assert_eq!(chain.lock().unwrap().asked.iter().filter(|a| a.starts_with("eth_getLogs")).count(), 1);
            assert!(node.failed.lock().unwrap().is_empty() && node.manners(&node.fars[0]).purse.rate == PURSE.0);
        }
    }

    #[test]
    fn a_far_side_that_failed_is_asked_after_the_others_for_a_while() {
        let chain = Arc::new(Mutex::new(Chain::default()));
        chain.lock().unwrap().add(world());
        // one that takes a connection and never says a word
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let deaf = l.local_addr().unwrap().to_string();
        let node = node(vec![deaf.clone(), serve(chain.clone())], Arc::new(Heads::default()), vec![]);
        let ask = |wait: Duration| node.asked(For::Door, 0, Instant::now() + wait, |f, wait| f.latest(wait)).map(|h| h.block.number);
        // (in its turn it is asked first, and only half as long as if it were the only one)
        let t = Instant::now();
        assert_eq!((ask(WAIT + WAIT), node.failed.lock().unwrap().contains_key(&deaf)), (Ok(100), true));
        assert!(t.elapsed() < WAIT * 3 / 4, "{:?}", t.elapsed());
        let t = Instant::now();
        for _ in 0..4 {
            assert_eq!(ask(WAIT), Ok(100));
        }
        assert!(t.elapsed() < WAIT / 3, "{:?}", t.elapsed());
        // of two that answer, the one whose views came soonest is asked, and the other when that one has failed
        let sides = [serve(chain.clone()), serve(chain.clone())];
        let node = self::node(sides.to_vec(), Arc::new(Heads::default()), vec![]);
        let asked = || {
            let mut who = String::new();
            node.asked(For::Door, 0, Instant::now() + WAIT, |f, wait| f.latest(wait).map(|_| who = f.addr().to_string())).unwrap();
            who
        };
        *node.soon.lock().unwrap() = [(sides[0].clone(), Duration::from_millis(300)), (sides[1].clone(), Duration::from_millis(90))].into();
        assert_eq!([asked(), asked(), asked()], [sides[1].clone(), sides[1].clone(), sides[1].clone()]);
        node.failed.lock().unwrap().insert(sides[1].clone(), Instant::now());
        assert_eq!(asked(), sides[0]);
    }

    /// A side that takes connections and says nothing does not make the heads late where another confirms them.
    #[test]
    fn heads_by_word_do_not_wait_for_a_side_that_hangs() {
        let chain = Arc::new(Mutex::new(Chain::default()));
        chain.lock().unwrap().add(world());
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (good, heads) = (serve(chain.clone()), Arc::new(Heads::default()));
        let node = node(vec![good.clone(), l.local_addr().unwrap().to_string(), serve(chain.clone())], heads.clone(), vec![]);
        agreed::listen(&node.fars, &node.manners, heads.clone(), 1, Duration::from_millis(50), &STOP);
        let until = |n: u64| {
            let t = Instant::now();
            while heads.newest().is_none_or(|h| h.0 < n) && t.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(10));
            }
            t.elapsed()
        };
        assert!(until(100) < Duration::from_secs(8));
        // (one or the other of seven may be late for another reason: on a machine with much to do a thread may not run for seconds)
        let mut took: Vec<Duration> = Vec::new();
        for n in 101..108 {
            chain.lock().unwrap().add(world());
            took.push(until(n));
        }
        took.sort();
        assert!(took[3] < Duration::from_millis(500), "{took:?}");
        // it says "less often", and the door asked it too: the door yields, and it is asked again soon
        node.manners(&good).last[For::Door as usize] = Some(Instant::now());
        chain.lock().unwrap().too_often = true;
        let t = Instant::now();
        while !node.manners(&good).rests(For::Door, Instant::now()) {
            assert!(t.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!node.manners(&good).rests(For::Views, Instant::now()));
        chain.lock().unwrap().too_often = false;
        chain.lock().unwrap().add(world());
        assert!(until(108) < Duration::from_secs(8));
        // what kind of chain it is, by the code of ArbSys
        let kind = || of_nitros_kind(&["127.0.0.1:1".into(), good.clone()], 1);
        assert_eq!(kind(), Some(false));
        let (mut w, mut arbsys) = (world(), [0; 20]);
        arbsys[19] = 0x64;
        w.contracts.insert(arbsys, (Account::default(), Default::default(), vec![0xfe]));
        chain.lock().unwrap().add(w);
        assert_eq!((kind(), of_nitros_kind(&["127.0.0.1:1".into()], 1)), (Some(true), None));
        // (as for a block, so many must say it; and one that hangs is not waited for where they do)
        let (t, other) = (Instant::now(), Arc::new(Mutex::new(Chain::default())));
        other.lock().unwrap().add(world());
        let all = [node.fars[1].clone(), serve(other), good.clone(), serve(chain.clone())];
        assert_eq!((of_nitros_kind(&all, 2), of_nitros_kind(&all[1..3], 2)), (Some(true), None));
        assert!(t.elapsed() < Duration::from_secs(4));
    }

    /// What the forecast asks is counted in calls; and of a far side that says "less often" it asks nothing more for a while.
    #[test]
    fn the_forecast_asks_as_much_as_there_is_for_it_and_yields() {
        // how many calls it is: a proof of each contract, the code of each that is new; many slots are more
        let slots = |n: u64| (0..n).map(self::n).collect::<BTreeSet<Word>>();
        let keys = Keys { accounts: [[1; 20], [2; 20]].into(), codes: [[2; 20], [3; 20]].into(), slots: [([1; 20], slots(5)), ([4; 20], slots(60))].into(), ..Keys::default() };
        assert_eq!(calls_of(&keys), A_REQUEST + 4 + 3 + 1);
        // a far side that says so makes it less, and is asked nothing more for the forecast
        let chain = Arc::new(Mutex::new(Chain { too_often: true, ..Chain::default() }));
        chain.lock().unwrap().add(world());
        let node = node(vec![serve(chain.clone())], Arc::new(Heads::default()), vec![]);
        let ask = |who: For| node.asked(who, 4, Instant::now() + Duration::from_secs(1), |f, wait| f.latest(wait)).map(|_| ());
        assert!(node.room() > PURSE.0);
        assert_eq!((ask(For::Ahead), node.room()), (Err(Miss::Slower), 0.0));
        assert!(node.manners(&node.fars[0]).purse.rate <= PURSE.0 / 2.0);
        // (the door's go on)
        chain.lock().unwrap().too_often = false;
        assert_eq!((ask(For::Ahead), ask(For::Door)), (Err(Miss::Slower), Ok(())));
    }

    /// A question as large as one far side bears is not put to another that bears little; and one that failed has no say in how
    /// large it may be, while there is another.
    #[test]
    fn a_question_goes_to_a_side_that_has_the_budget_for_it() {
        let chains: [_; 2] = std::array::from_fn(|_| Arc::new(Mutex::new(Chain::default())));
        for c in &chains {
            c.lock().unwrap().add(world());
        }
        let node = node(chains.iter().map(|c| serve(c.clone())).collect(), Arc::new(Heads::default()), vec![]);
        let asked = || chains.each_ref().map(|c| std::mem::take(&mut c.lock().unwrap().asked).len());
        let ask = |calls: usize| node.asked(For::Ahead, calls, Instant::now() + Duration::from_secs(1), |f, wait| f.latest(wait)).is_ok();
        let little = |have: f64| {
            let mut m = node.manners(&node.fars[0]);
            (m.purse.rate, m.purse.have) = (4.0, have);
        };
        little(5.0);
        assert!(node.room() > 100.0);
        assert!((0..4).all(|_| ask(40)));
        assert_eq!(asked(), [0, 4]);
        assert!((0..4).all(|_| ask(1)));
        assert_eq!(asked(), [2, 2]);
        // (a few more than it has may be owed; and where nobody has as much, nobody is asked)
        little(5.0);
        node.manners(&node.fars[1]).rest[For::Ahead as usize] = Some((Instant::now() + REST.0, REST.0));
        assert_eq!((ask(12), ask(40), asked()), (true, false, [1, 0]));
        node.manners(&node.fars[1]).rest = [None; 5];
        // the second fails: how much is asked goes by the first, and by the second only while the first is left alone
        little(5.0);
        node.failed.lock().unwrap().insert(node.fars[1].clone(), Instant::now());
        assert!(node.room() < 6.0);
        node.manners(&node.fars[0]).rest[For::Ahead as usize] = Some((Instant::now() + REST.0, REST.0));
        assert!(node.room() > 20.0);
    }

    /// A far side that is behind the one that gives the views is asked at a block that it has.
    #[test]
    fn the_older_view_is_the_last_heard_some_seconds_before_the_newest() {
        let chain = Arc::new(Mutex::new(Chain::default()));
        let heads = Arc::new(Heads::default());
        let node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
        let mut f = follower(node.clone(), vec![[1; 20]]);
        let (now, mut two) = (shard_base::now_ns(), vec![]);
        for i in 0..5u64 {
            chain.lock().unwrap().add(world());
            heads.say(Said { heard: now + i * 900_000_000, ..said(&chain, vec![]) });
            view(&mut f);
            two.push(node.newest_and_older().iter().map(|v| v.number()).collect::<Vec<_>>());
        }
        assert_eq!(two, [vec![100], vec![101], vec![102], vec![103, 100], vec![104, 101]]);
    }

    /// What is wanted last is fetched first, no more of it than there is room for, and nothing that waited too long.
    #[test]
    fn of_more_than_may_be_asked_the_last_wanted_goes_first() {
        let (e, keys) = (Errands::default(), |a: std::ops::Range<u8>| Keys { accounts: a.map(|a| [a; 20]).collect(), ..Keys::default() });
        let take = |calls: f64| match e.take(calls) {
            Some(Errand::Fetch(k)) => k.accounts.iter().map(|a| a[0]).collect::<Vec<_>>(),
            _ => vec![],
        };
        e.fetch(keys(1..4));
        e.fetch(keys(4..6));
        assert_eq!((take(100.0), take(100.0)), (vec![1, 2, 3, 4, 5], vec![]));
        e.asked.lock().unwrap().0 = [(Instant::now(), keys(1..6)), (Instant::now(), keys(20..23))].into();
        assert_eq!((take(10.0), take(1.0), take(100.0)), (vec![1, 2, 20, 21, 22], vec![3, 4, 5], vec![]));
        e.asked.lock().unwrap().0 = [(Instant::now(), keys(1..9))].into();
        assert_eq!((take(1.0), take(1.0), take(1.0)), (vec![1, 2, 3, 4], vec![5, 6, 7, 8], vec![]));
        e.fetch(keys(1..4));
        e.asked.lock().unwrap().0[0].0 = Instant::now().checked_sub(WAITED.0).unwrap();
        assert!(take(100.0).is_empty());
        e.missed([7; 20], 1, 2);
        assert!(matches!(e.take(1.0), Some(Errand::Missed(_, 1, 2))));
    }

    /// A far side that bears twenty calls a second. The views need some seven, and the forecast asks all it may: the forecast
    /// is what yields, and the views go on.
    #[test]
    fn where_a_far_side_bears_little_the_forecast_yields_and_the_views_go_on() {
        // (it goes by the clock, and a machine that is busy with other things may spoil it: once in three is enough)
        let spoilt: Vec<String> = (0..3).map_while(|_| the_forecast_yields().err()).collect();
        assert!(spoilt.len() < 3, "{spoilt:?}");
    }

    fn the_forecast_yields() -> Result<(), String> {
        let (chain, mut w) = (Arc::new(Mutex::new(Chain { bears: 20.0, ..Chain::default() })), world());
        let heads = Arc::new(Heads::default());
        let node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
        let mut f = follower_at(node.clone(), vec![[1; 20]], Duration::from_millis(300));
        let (t, long) = (Instant::now(), Duration::from_secs(6));
        let asks = std::thread::spawn({
            let node = node.clone();
            move || {
                let (mut had, mut refused) = (0, 0);
                while t.elapsed() < long {
                    match (node.room() >= 1.0).then(|| node.asked(For::Ahead, 1, Instant::now() + WAIT, |f, wait| f.latest(wait))) {
                        Some(Ok(_)) => had += 1,
                        Some(Err(_)) => refused += 1,
                        None => std::thread::sleep(Duration::from_millis(5)),
                    }
                }
                (had, refused)
            }
        });
        let (mut next, mut came) = (t, vec![t]);
        while t.elapsed() < long {
            if Instant::now() >= next {
                w.contracts.get_mut(&[1; 20]).unwrap().1.insert(n(7), n(came.len() as u64));
                chain.lock().unwrap().add(w.clone());
                heads.say(said(&chain, vec![]));
                next += Duration::from_millis(100);
            }
            let views = f.told.views;
            f.step();
            if f.told.views > views {
                came.push(Instant::now());
            }
        }
        came.push(Instant::now());
        let gap = came.windows(2).map(|w| w[1] - w[0]).max().unwrap();
        let (had, refused) = asks.join().unwrap();
        let good = gap < Duration::from_secs(4) && came.len() > 6 && had >= 10 && (1..10).contains(&refused);
        let is = || format!("{gap:?} without a view, {} came; the forecast had {had} answers and {refused} refusals", came.len() - 2);
        good.then_some(()).ok_or_else(is)
    }

    /// What comes after a far side's host may be the key its owner pays for: whoever asks at the door does not see it.
    #[test]
    fn a_far_sides_key_is_told_to_nobody() {
        let chain = Arc::new(Mutex::new(Chain::default()));
        chain.lock().unwrap().add(world());
        let heads = Arc::new(Heads::default());
        let far = format!("http://{}/v2/KEY", serve(chain.clone()));
        let node = node(vec![far.clone(), "http://127.0.0.1:1/v2/KEY".into()], heads.clone(), vec!["http://127.0.0.1:1/v2/KEY".into()]);
        let mut f = follower(node.clone(), vec![[1; 20]]);
        heads.say(said(&chain, vec![]));
        assert!(f.step());
        let told = f.say();
        assert!(told.contains(&format!("\"url\":\"{}..\",\"views\":1", &far[..far.len() - 6])) && !told.contains("KEY"), "{told}");
        // (a transaction of chain 4663, all else in it of no account)
        let word = |x: u8| [&[0x94u8][..], &[x; 20]].concat();
        let body = [&[0x82, 0x12, 0x37, 1, 0x80, 9, 0x82, 0x52, 8][..], &word(7), &[0x80, 0x80, 0xc0, 1, 3, 4]].concat();
        let raw = [&[2u8, 0xc0 + body.len() as u8][..], &body].concat();
        let refused = node.send(&format!("0x{}", hex(&raw)), Instant::now() + WAIT).unwrap_err();
        let (why, said) = (refused.why, refused.data.unwrap());
        assert!(said.contains("http://127.0.0.1:1/..: ") && !said.contains("KEY") && !why.contains("KEY"), "{why}: {said}");
    }

    /// One that answers at once and then says nothing (PublicNode: for three seconds, and "less often" only then) is not
    /// waited for so long, and asked again; what is asked of it beside the views yields as if it had said it.
    #[test]
    fn a_side_that_says_nothing_for_once_is_asked_again_and_the_others_yield() {
        let chain = Arc::new(Mutex::new(Chain::default()));
        chain.lock().unwrap().add(world());
        let heads = Arc::new(Heads::default());
        let node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
        let mut f = follower(node.clone(), vec![[1; 20]]);
        heads.say(said(&chain, vec![]));
        view(&mut f);
        node.manners(&node.fars[0]).last[For::Ahead as usize] = Some(Instant::now());
        (chain.lock().unwrap().too_often, chain.lock().unwrap().holds) = (true, Duration::from_secs(3));
        chain.lock().unwrap().add(world());
        heads.say(said(&chain, vec![]));
        let (t, rests) = (Instant::now(), |who: For| node.manners(&node.fars[0]).rests(who, Instant::now()));
        assert!(f.step() && t.elapsed() < Duration::from_millis(1500), "{:?}", t.elapsed());
        assert_eq!((f.turns.sides[0].failed, rests(For::Views), rests(For::Door), rests(For::Ahead)), (1, false, false, true));
        chain.lock().unwrap().too_often = false;
        // (it is looked at first, and the view comes a second later)
        assert_eq!(view(&mut f).number(), 101);
        assert!(t.elapsed() < Duration::from_millis(3500) && f.turns.sides[0].failed == 1, "{:?} {}", t.elapsed(), f.say());
    }

    /// One whose answer had begun when its time was over held nothing back: it is asked again with the time it takes, and
    /// nobody yields.
    #[test]
    fn an_answer_that_is_only_slow_is_waited_for_and_nobody_yields() {
        let chain = Arc::new(Mutex::new(Chain::default()));
        chain.lock().unwrap().add(world());
        let heads = Arc::new(Heads::default());
        let node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
        let mut f = follower(node.clone(), vec![[1; 20]]);
        heads.say(said(&chain, vec![]));
        view(&mut f);
        node.manners(&node.fars[0]).last[For::Ahead as usize] = Some(Instant::now());
        chain.lock().unwrap().halts = Duration::from_millis(1300);
        chain.lock().unwrap().add(world());
        heads.say(said(&chain, vec![]));
        assert!(f.step());
        let rests = || node.manners(&node.fars[0]).rests(For::Ahead, Instant::now());
        assert_eq!((f.turns.sides[0].views, f.turns.sides[0].failed, rests(), node.most.load(Relaxed)), (1, 1, false, 1 + CONTRACTS));
        assert_eq!((view(&mut f).number(), f.turns.sides[0].failed, rests()), (101, 1, false), "{}", f.say());
        // (silence is measured by the time there was for an answer)
        let of = |left: u64, all: u64| Miss::Silent.having(Duration::from_millis(left), Duration::from_millis(all));
        assert_eq!([of(1000, 1000), of(500, 1000), of(499, 1000)], [Miss::Silent, Miss::Silent, Miss::Slow]);
        assert_eq!(Miss::Slower.having(Duration::ZERO, Duration::from_secs(1)), Miss::Slower);
    }

    /// Two or more far sides of one chain, a list of five contracts beside contract 1, and a node and a follower of them.
    fn of_five(sides: Vec<Chain>) -> (Vec<Arc<Mutex<Chain>>>, World, Vec<Address>, Arc<Heads>, Arc<Node>, Follower) {
        let (mut w, list): (_, Vec<Address>) = (world(), (100..105u8).map(|a| [a; 20]).collect());
        w.contracts.extend(list.iter().map(|a| (*a, (Account { nonce: 1, ..Account::default() }, BTreeMap::new(), vec![0x60, a[0]]))));
        let (sides, heads): (Vec<_>, _) = (sides.into_iter().map(|c| Arc::new(Mutex::new(c))).collect(), Arc::new(Heads::default()));
        let node = node(sides.iter().map(|c| serve(c.clone())).collect(), heads.clone(), vec![]);
        let f = follower(node.clone(), list.clone());
        (sides, w, list, heads, node, f)
    }

    /// One block more, which these sides have.
    fn block(sides: &[Arc<Mutex<Chain>>], w: &mut World, heads: &Heads) {
        let slots = &mut w.contracts.get_mut(&[1; 20]).unwrap().1;
        let x = slots.get(&n(7)).map_or(0, |x| u64::from_be_bytes(x[24..].try_into().unwrap()));
        slots.insert(n(7), n(x + 1));
        sides.iter().for_each(|c| {
            c.lock().unwrap().add(w.clone());
        });
        heads.say(said(&sides[0], vec![]));
    }

    /// One contract of the list that is refused, or whose answer is false, wherever it stands: the others are held, and what the
    /// door asks for.
    #[test]
    fn one_of_the_list_that_is_not_to_be_had_keeps_nothing_else_out() {
        for (x, lies) in [(100u8, false), (102, true), (104, false)] {
            let (sides, mut w, _, heads, node, mut f) = of_five(vec![Chain { bad: Some(([x; 20], lies)), ..Chain::default() }]);
            block(&sides, &mut w, &heads);
            let v = view(&mut f);
            assert_eq!((v.pieces.len(), v.pieces.contains_key(&[x; 20]), node.lacks.load(Relaxed)), (4, false, 1), "{x} {lies}");
            node.fetch(&v, &Keys { accounts: [[50; 20]].into(), ..Keys::default() }, Instant::now() + WAIT).unwrap();
            node.keep(&v, &Keys { accounts: [[50; 20]].into(), ..Keys::default() });
            for held in [5, 5] {
                block(&sides, &mut w, &heads);
                let v = view(&mut f);
                assert_eq!((v.pieces.len(), v.pieces.contains_key(&[50; 20]), f.whole(&v)), (held, true, false), "{x} {lies}: {}", f.say());
            }
            assert_eq!((f.turns.sides[0].views, f.turns.sides[0].lied > 0, f.turns.sides[0].failed > 0), (3, lies, !lies));
        }
    }

    /// The quicker of two sides refuses one contract of the list: the other brings it. Then that one goes, and after some seconds
    /// the views go on without it.
    #[test]
    fn what_one_side_does_not_give_another_brings_and_no_block_waits_for_it_for_long() {
        let quick = Chain { bad: Some(([102; 20], false)), ..Chain::default() };
        let (sides, mut w, list, heads, _node, mut f) = of_five(vec![quick, Chain { halts: Duration::from_millis(25), ..Chain::default() }]);
        let t = Instant::now();
        loop {
            block(&sides, &mut w, &heads);
            let v = view(&mut f);
            if f.of_list(&v) == list.len() {
                break;
            }
            assert!(t.elapsed() < Duration::from_secs(3), "{}", f.say());
        }
        sides[1].lock().unwrap().no = Some(("eth_", "502 Bad Gateway"));
        let (t, mut came) = (Instant::now(), vec![]);
        while came.len() < 20 {
            block(&sides, &mut w, &heads);
            let v = view(&mut f);
            came.push((t.elapsed().as_secs_f64(), f.of_list(&v)));
        }
        let first = came.iter().position(|c| c.1 == 4).unwrap();
        assert!((4.5..9.0).contains(&came[first].0) && came[first..].iter().all(|c| c.1 == 4) && came[19].0 < came[first].0 + 4.0, "{came:?}");
    }

    /// What the door asked for is more than the far side answers at a time, and it says "less often": the list's views come
    /// without that, then with some of it, and in the end with as much as it bears.
    #[test]
    fn a_view_refused_for_what_the_door_wants_comes_with_as_much_as_goes() {
        let (chain, mut w, heads) = ([Arc::new(Mutex::new(Chain::default()))], world(), Arc::new(Heads::default()));
        let node = node(vec![serve(chain[0].clone())], heads.clone(), vec![]);
        let mut f = follower(node.clone(), vec![[1; 20]]);
        block(&chain, &mut w, &heads);
        view(&mut f);
        // a header, a proof of each that is held, a proof and a code of each that is new
        chain[0].lock().unwrap().busy = 5;
        for a in 50..60u8 {
            node.used.lock().unwrap().insert([a; 20], Instant::now());
            node.wanted.lock().unwrap().insert([a; 20], BTreeSet::new());
        }
        let (mut last, mut held, mut gap) = (Instant::now(), vec![], Duration::ZERO);
        while !node.wanted.lock().unwrap().is_empty() {
            block(&chain, &mut w, &heads);
            held.push(view(&mut f).pieces.len());
            (gap, last) = (gap.max(last.elapsed()), Instant::now());
            assert!(held.len() < 100, "{held:?}");
        }
        assert!(held.is_sorted() && held.contains(&2) && held.last() == Some(&3) && gap < Duration::from_millis(3500), "{gap:?} {held:?}");
        assert_eq!(node.most.load(Relaxed), 1 + 2, "no more is taken in for a while");
        block(&chain, &mut w, &heads);
        assert_eq!(view(&mut f).pieces.keys().map(|a| a[0]).collect::<Vec<_>>(), [1, 50, 51]);
    }

    /// What the quicker side refuses is to be had at the door though the other is some way behind: it is asked again until it
    /// has the block. And of several that are asked for each side is asked only for what the one before did not give.
    #[test]
    fn the_door_waits_a_moment_for_a_side_that_is_behind() {
        let quick = Chain { bad: Some(([50; 20], false)), ..Chain::default() };
        let (sides, mut w, _, heads, node, mut f) = of_five(vec![quick, Chain::default()]);
        block(&sides, &mut w, &heads);
        view(&mut f);
        block(&sides[..1], &mut w, &heads);
        let (v, keys) = (view(&mut f), Keys { accounts: [[50; 20], [51; 20], [52; 20]].into(), ..Keys::default() });
        assert_eq!(v.number(), 101);
        sides[1].lock().unwrap().asked.clear();
        let (all, late) = (sides[0].lock().unwrap().blocks.clone(), sides[1].clone());
        std::thread::scope(|s| {
            s.spawn(move || {
                std::thread::sleep(Duration::from_millis(700));
                late.lock().unwrap().blocks = all;
            });
            node.fetch(&v, &keys, Instant::now() + WAIT).unwrap();
        });
        assert!([50, 51, 52].iter().all(|a| v.account(&[*a; 20]).is_some()));
        let asked = &sides[1].lock().unwrap().asked;
        assert!(asked.iter().all(|c| c.contains("3232323232") && !c.contains("3333333333")), "{asked:?}");
    }

    /// What a side answered the door since it was last left alone makes the next rest shorter, however the question came.
    #[test]
    fn a_question_of_the_doors_that_is_answered_makes_the_next_rest_shorter() {
        let (sides, mut w, _, heads, node, mut f) = of_five(vec![Chain::default()]);
        block(&sides, &mut w, &heads);
        let v = view(&mut f);
        let rest = || node.manners(&node.fars[0]).rest[For::Door as usize].unwrap().1;
        for (i, halved) in [(0, true), (1, false)] {
            node.manners(&node.fars[0]).rest[For::Door as usize] = Some((Instant::now(), Duration::from_secs(4)));
            sides[0].lock().unwrap().too_often = !halved;
            let keys = Keys { accounts: [[60 + i; 20]].into(), ..Keys::default() };
            assert_eq!(node.fetch(&v, &keys, Instant::now() + Duration::from_millis(300)).is_ok(), halved);
            assert_eq!(rest() < Duration::from_secs(4), halved);
        }
    }

    /// What was refused says how much may be asked for at once only where it was large; and that grows again by what is answered.
    #[test]
    fn a_small_question_that_is_refused_makes_no_large_one_smaller() {
        let (t, any) = (Instant::now(), usize::MAX);
        let at = |s: u64| t + Duration::from_secs(s);
        let is = |s: &Size| (s.contracts.most, s.slots.most);
        let mut s = Size::default();
        for (contracts, slots) in [(1, 0), (2, 5), (1, 100)] {
            (0..5).for_each(|i| s.refused(contracts, slots, i > 0, at(i)));
            assert_eq!(is(&s), (any, any), "{contracts} {slots}");
        }
        s.refused(4, 4, false, at(6));
        assert_eq!(is(&s), (any, any), "small: it came too soon");
        // (whatever others are answered meanwhile)
        s.answered(1, 0, at(7));
        s.refused(4, 4, true, at(7));
        assert_eq!(is(&s), (2, any), "or not");
        // it grows: not to what was too much, for a while, and then twice as large with each that is answered
        let mut s = Size::default();
        s.refused(80, 80, false, at(0));
        assert_eq!(is(&s), (40, any));
        s.answered(40, 40, at(1));
        s.refused(30, 0, false, at(2));
        assert_eq!(is(&s), (40, any), "no larger than one that was answered");
        s.refused(30, 0, true, at(3));
        assert_eq!(is(&s), (15, any), "twice in a row");
        for (i, most) in [(4, 15), (32, 15), (33, 30), (34, 60), (35, 120)] {
            s.answered(s.contracts.most, 0, at(i));
            assert_eq!(is(&s), (most, any), "{i}");
        }
        // one that is mostly slots has fewer slots
        s.refused(2, 4000, false, at(40));
        assert_eq!(is(&s), (120, 2000));
        s.refused(2, 2000, true, at(41));
        s.refused(2, 1000, true, at(42));
        assert_eq!(is(&s), (120, 500));
        s.answered(2, 500, at(80));
        assert_eq!(is(&s), (120, 1000));
    }

    /// What a call lacks is more than a far side bears at once: it comes in parts, and is waited for.
    #[test]
    fn what_is_too_much_at_once_for_the_door_comes_in_parts() {
        let chain = Arc::new(Mutex::new(Chain::default()));
        chain.lock().unwrap().add(world());
        let heads = Arc::new(Heads::default());
        let node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
        heads.say(said(&chain, vec![]));
        let v = view(&mut follower(node.clone(), vec![[1; 20]]));
        // twelve contracts are a proof and a code each: six at once are too many as well, three are not
        chain.lock().unwrap().busy = 8;
        chain.lock().unwrap().asked.clear();
        let keys = |a: std::ops::Range<u8>| Keys { accounts: a.map(|a| [a; 20]).collect(), ..Keys::default() };
        let t = Instant::now();
        assert!(node.fetch(&v, &keys(50..62), t + WAIT).is_ok());
        assert!((50..62u8).all(|a| v.account(&[a; 20]).is_some()));
        assert_eq!(chain.lock().unwrap().asked.len(), 24 + 12 + 4 * 6);
        assert!(t.elapsed() > REST_DOOR.0 * 3 && t.elapsed() < Duration::from_secs(6), "a second, then two: {:?}", t.elapsed());
        // the next questions are of that size at once; and larger again when nothing was too much for a while
        let t = Instant::now();
        assert!(node.fetch(&v, &keys(70..82), t + WAIT).is_ok() && t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
        assert_eq!(node.size.lock().unwrap().contracts.most, 3);
        node.size.lock().unwrap().contracts.over = Some((6, t.checked_sub(LATER).unwrap()));
        chain.lock().unwrap().busy = 0;
        assert!(node.fetch(&v, &keys(82..94), t + WAIT).is_ok());
        assert_eq!(node.size.lock().unwrap().contracts.most, 12);
        // a small one that comes too soon says nothing of what a large one may have
        chain.lock().unwrap().too_often = true;
        assert!(node.fetch(&v, &keys(94..95), Instant::now() + Duration::from_millis(100)).is_err());
        chain.lock().unwrap().too_often = false;
        assert_eq!(node.size.lock().unwrap().contracts.most, 12);
        std::thread::sleep(REST_DOOR.0);
        // (nothing that is asked for this way: nothing to wait for)
        assert!(node.fetch(&v, &Keys { hashes: [7].into(), ..Keys::default() }, t + WAIT).is_ok());
        // (it is not to be had in the time there is)
        chain.lock().unwrap().too_often = true;
        let t = Instant::now();
        assert_eq!(node.fetch(&v, &keys(62..64), t + Duration::from_millis(900)).unwrap_err().code, -32010);
        assert!(t.elapsed() < WAIT / 2);
        // (nor where enough others wait already; and nobody waits any more when it is over)
        node.waiting.store(WAITING, Relaxed);
        let t = Instant::now();
        assert_eq!(node.fetch(&v, &keys(62..64), t + WAIT).unwrap_err().code, -32010);
        assert!(t.elapsed() < WAIT / 2 && node.waiting.swap(0, Relaxed) == WAITING);
    }

    /// A question that is told "less often" is made smaller, whatever others are answered between, down to one contract; and
    /// whoever asks for more is none the worse for it.
    #[test]
    fn a_question_that_is_refused_again_is_made_smaller_whoever_else_is_answered() {
        let chain = Arc::new(Mutex::new(Chain { busy: 6, ..Chain::default() }));
        chain.lock().unwrap().add(world());
        let heads = Arc::new(Heads::default());
        let node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
        heads.say(said(&chain, vec![]));
        let v = view(&mut follower(node.clone(), vec![[1; 20]]));
        let keys = |a: std::ops::Range<u8>| Keys { accounts: a.map(|a| [a; 20]).collect(), ..Keys::default() };
        let (done, small) = (AtomicBool::new(false), AtomicUsize::new(0));
        std::thread::scope(|s| {
            s.spawn(|| {
                for a in (100..200u8).take_while(|_| !done.load(Relaxed)) {
                    std::thread::sleep(Duration::from_millis(15));
                    small.fetch_add(node.fetch(&v, &keys(a..a + 1), Instant::now() + WAIT).is_ok() as usize, Relaxed);
                }
            });
            while small.load(Relaxed) == 0 {
                std::thread::sleep(Duration::from_millis(5));
            }
            let got = node.fetch(&v, &keys(200..204), Instant::now() + WAIT);
            done.store(true, Relaxed);
            assert!(got.is_ok(), "{}", got.unwrap_err().why);
        });
        let most = node.size.lock().unwrap().contracts.most;
        for (busy, asked) in [(6, 206..210), (3, 204..206)] {
            chain.lock().unwrap().busy = busy;
            node.manners(&node.fars[0]).rest = [None; 5];
            let (before, calls) = (chain.lock().unwrap().asked.len(), 2 * asked.len());
            assert!(node.fetch(&v, &keys(asked), Instant::now() + WAIT).is_ok());
            assert_eq!((chain.lock().unwrap().asked.len() - before, node.size.lock().unwrap().contracts.most), (2 * calls, most), "once whole, then in two halves");
        }
        assert!(most >= SMALL, "{most}");
    }

    /// One of two is well and says "less often", the other is down: the door waits for the one that is well, and is not told
    /// what the other said.
    #[test]
    fn the_door_waits_for_the_one_that_is_well() {
        let chain = Arc::new(Mutex::new(Chain::default()));
        chain.lock().unwrap().add(world());
        let heads = Arc::new(Heads::default());
        let node = node(vec![serve(chain.clone()), "http://127.0.0.1:1".into()], heads.clone(), vec![]);
        heads.say(said(&chain, vec![]));
        let v = view(&mut follower(node.clone(), vec![[1; 20]]));
        let keys = |a: std::ops::Range<u8>| Keys { accounts: a.map(|a| [a; 20]).collect(), ..Keys::default() };
        node.failed.lock().unwrap().insert(node.fars[1].clone(), Instant::now());
        // (eight at once are too many, four are not)
        chain.lock().unwrap().busy = 8;
        let t = Instant::now();
        assert!(node.fetch(&v, &keys(50..58), t + WAIT).is_ok());
        assert!(t.elapsed() > REST_DOOR.0 && t.elapsed() < REST_DOOR.0 * 3, "{:?}", t.elapsed());
        // (the one that is well is not free again in the time there is: then the other is tried)
        chain.lock().unwrap().too_often = true;
        let t = Instant::now();
        assert_eq!(node.fetch(&v, &keys(60..61), t + Duration::from_millis(500)).unwrap_err().code, -32010);
        assert!(t.elapsed() < WAIT / 2);
        // (both failed of late: they are asked all the same)
        node.failed.lock().unwrap().insert(node.fars[0].clone(), Instant::now());
        node.manners(&node.fars[0]).rest = [None; 5];
        chain.lock().unwrap().too_often = false;
        assert!(node.fetch(&v, &keys(60..61), t + WAIT).is_ok());
    }

    /// The feed goes on past a hole, or no far side answers for long: the blocks too far after the view to be run are looked
    /// at all the same, once each, and nothing spins meanwhile.
    #[test]
    fn blocks_too_far_ahead_to_be_run_are_looked_at_once() {
        let chain = Arc::new(Mutex::new(Chain::default()));
        chain.lock().unwrap().add(world());
        let heads = Arc::new(Heads::default());
        let node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
        let mut f = follower(node.clone(), vec![[1; 20]]);
        heads.say(said(&chain, vec![]));
        view(&mut f);
        node.reached.store(0, Relaxed);
        let runner = Runner { chain: 4663, nitro: true, floor: true, tips: true, held: [[1; 20]].into(), tokens: Default::default(), near: Default::default(), leads: Default::default(), known: Known::default() };
        let mut r = Runs::new(node.clone(), runner, 0, node.newest().unwrap(), Default::default(), Default::default(), None);
        let key = secp256k1::SecretKey::from_slice(&[0x42; 32]).unwrap();
        let block = |number: u64, to: u8| {
            let tx = crate::keep::Tx { chain: 4663, nonce: 0, tip: 0, max_fee: 1 << 40, gas: 100_000, to: [to; 20], value: 0, data: vec![] }.signed(&key).unwrap().0;
            Said { number, hash: [(number % 251) as u8; 32], parent: None, state_root: None, header: None, time: 0, l1_block: 0, heard: shard_base::now_ns(), txs: vec![tx] }
        };
        // (nothing in it for what is held)
        heads.say(block(400, 9));
        let t = Instant::now();
        (0..4).for_each(|_| r.turn());
        assert!(t.elapsed() > Duration::from_millis(120), "it waits for news: {:?}", t.elapsed());
        assert_eq!((node.reached.load(Relaxed), r.next.block, r.looked), (0, 100, 400));
        heads.say(block(401, 1));
        r.turn();
        assert_eq!((node.reached.load(Relaxed), r.next.block, r.looked), (401, 100, 401));
        // one that comes late, and near enough, is run
        heads.say(block(101, 1));
        r.turn();
        assert_eq!((r.next.block, r.ran.len()), (101, 1));
    }

    /// A server that proves the state of its newest block and of no other: it is asked sooner after a block is heard, until
    /// what it is asked for is still its newest.
    #[test]
    fn a_far_side_that_proves_only_its_newest_block_is_asked_sooner() {
        let (chain, mut w, heads) = ([Arc::new(Mutex::new(Chain { newest_only: true, ..Chain::default() }))], world(), Arc::new(Heads::default()));
        let node = node(vec![serve(chain[0].clone())], heads.clone(), vec![]);
        let mut f = follower(node.clone(), vec![[1; 20]]);
        f.turns.sides[0].lag = Duration::from_millis(400);
        // (a block each three tenths of a second)
        let began = Instant::now();
        while f.told.views < 4 {
            assert!(began.elapsed() < Duration::from_secs(20), "{}", f.say());
            block(&chain, &mut w, &heads);
            let t = Instant::now();
            while t.elapsed() < Duration::from_millis(300) {
                f.step();
            }
        }
        let s = &f.turns.sides[0];
        assert!(s.old >= 1 && s.failed == 0 && s.lag <= Duration::from_millis(300), "{}", f.say());
    }

    /// The same where the blocks' maker signs the state after each, and they come so fast that a question that names one is too late:
    /// such a one is asked for whichever is its newest, though the word of that one comes here only when it is not that any more. And
    /// while no word of any block comes it is asked for nothing.
    #[test]
    fn where_the_state_is_signed_such_a_side_is_asked_for_whichever_block_is_its_newest() {
        let (chain, mut w, heads) = (Arc::new(Mutex::new(Chain { newest_only: true, ..Chain::default() })), world(), Arc::new(Heads::default()));
        let node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
        node.wanted.lock().unwrap().insert([1; 20], [n(7)].into());
        let mut f = follower(node.clone(), vec![[1; 20]]);
        f.turns.by_root = true;
        let (over, silent, began) = (AtomicBool::new(false), AtomicBool::new(false), Instant::now());
        let asked = |f: &Follower| f.fars[0].as_ref().map_or(f.counted[0], counted)[4];
        std::thread::scope(|s| {
            s.spawn(|| {
                // (a block each 60 ms, and the word of it when the next one is there already, however slow this machine is)
                let mut last = None;
                for number in 100.. {
                    w.contracts.get_mut(&[1; 20]).unwrap().1.insert(n(7), n(number + 7));
                    let mut c = chain.lock().unwrap();
                    c.add(w.clone());
                    let this = c.said().pop();
                    drop(c);
                    std::thread::sleep(Duration::from_millis(20));
                    if let Some(word) = std::mem::replace(&mut last, this).filter(|_| !silent.load(Relaxed)) {
                        heads.say(Said { heard: shard_base::now_ns(), ..word });
                    }
                    std::thread::sleep(Duration::from_millis(40));
                    if over.load(Relaxed) || began.elapsed() > Duration::from_secs(20) {
                        break;
                    }
                }
            });
            while f.told.views < 12 && began.elapsed() < Duration::from_secs(20) {
                f.step();
            }
            silent.store(true, Relaxed);
            let (before, t) = (asked(&f), Instant::now());
            while t.elapsed() < Duration::from_secs(4) {
                f.step();
            }
            let more = asked(&f) - before;
            silent.store(false, Relaxed);
            while f.told.views < 24 && began.elapsed() < Duration::from_secs(20) {
                f.step();
            }
            over.store(true, Relaxed);
            // (the last that were heard, and one or two while the next was thought to be late)
            assert!(more <= 8 && f.told.views == 24, "{more} times in four seconds of silence: {}", f.say());
        });
        let (v, s, said) = (node.newest().expect("a view"), &f.turns.sides[0], f.say());
        assert_eq!(v.slot(&[1; 20], &n(7)), Some(n(v.number() + 7)), "{said}");
        assert!(s.newest && s.old > 0 && s.failed == 0 && said.contains("\"newest\":{\"is\":true,\"asked\":"), "{said}");
    }

    /// With no list, and nothing asked for at the door yet, there is no proof that would say which block its newest is. The views come
    /// all the same; what is asked for then comes with the next; and when that is let go they still come. (And where the blocks'
    /// receipts say what moved.)
    #[test]
    fn without_a_list_one_that_proves_only_its_newest_block_gives_views_too() {
        (0..2).for_each(|i| views_without_a_list(i == 1));
    }

    fn views_without_a_list(light: bool) {
        let (chain, w, heads) = (Arc::new(Mutex::new(Chain { newest_only: true, ..Chain::default() })), world(), Arc::new(Heads::default()));
        let node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
        let mut f = follower(node.clone(), vec![]);
        (f.turns.by_root, f.turns.sides[0].newest) = (true, true);
        f.light = light.then(|| light::Light::new(crate::touched::Touched::with(crate::receipts::Receipts::of_sessions(1), vec![])));
        let mut had = Vec::new();
        for wants in [false, true, false] {
            let (t, before) = (Instant::now(), f.told.views);
            if wants {
                node.wanted.lock().unwrap().insert([1; 20], [n(7)].into());
            }
            while f.told.views < before + 3 {
                assert!(t.elapsed() < Duration::from_secs(20), "{wants}: {}", f.say());
                chain.lock().unwrap().add(w.clone());
                let c = chain.lock().unwrap();
                let said = if light { c.signed() } else { c.said().pop().unwrap() };
                drop(c);
                heads.say(said);
                std::thread::sleep(Duration::from_millis(20));
                f.step();
                had.extend(node.newest().and_then(|v| v.slot(&[1; 20], &n(7))));
            }
            assert_eq!(had.is_empty(), !wants && before == 0, "{}", f.say());
            // (whoever has the headers needs nobody for a view of nothing)
            assert!(!light || !had.is_empty() || chain.lock().unwrap().asked.is_empty(), "{}", f.say());
        }
        assert!(had.iter().all(|x| *x == n(107)) && f.turns.sides[0].newest, "{}", f.say());
    }

    /// What a call sees of prices: of the most that is offered the base fee and the tip, and on a Nitro chain that takes no
    /// tips the base fee alone. What a blob costs is told where it is the least; where the chain has no such instruction the
    /// call fails as it does there; and where the price is not known here it is refused.
    #[test]
    fn a_call_sees_the_prices_of_its_chain_or_is_refused() {
        let answers = |op: u8| vec![op, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3];
        for (on_nitro, tips, excess, blob) in [(true, true, None, Err("-32000")), (true, false, None, Err("-32000")), (false, true, Some(0), Ok(1)), (false, true, Some(5), Err("-32005"))] {
            let mut w = World { excess, ..World::default() };
            for (a, op) in [(7, 0x3a), (8, 0x4a)] {
                w.contracts.insert([a; 20], (Account { nonce: 1, ..Account::default() }, BTreeMap::new(), answers(op)));
            }
            w.contracts.insert([5; 20], (Account { balance: vec![1; 8], ..Account::default() }, BTreeMap::new(), vec![]));
            let chain = Arc::new(Mutex::new(Chain::default()));
            chain.lock().unwrap().add(w);
            let heads = Arc::new(Heads::default());
            let mut node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
            Arc::get_mut(&mut node).unwrap().nitro = on_nitro;
            node.tips.store(tips, Relaxed);
            let mut f = follower(node.clone(), vec![[7; 20]]);
            heads.say(said(&chain, vec![]));
            while !f.step() {}
            assert_eq!(node.newest().unwrap().head.block.base_fee, 20_000_000);
            let call = |to: u8, more: &str| rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_call\",\"params\":[{{\"from\":\"0x{}\",\"to\":\"0x{}\",\"gas\":\"0xffff\"{more}}}]}}", "05".repeat(20), format!("{to:02x}").repeat(20)), &*node);
            let (most, tip) = (",\"maxFeePerGas\":\"0x3938700\"", ",\"maxPriorityFeePerGas\":\"0x989680\"");
            for (more, sees) in [("".into(), 0), (",\"gasPrice\":\"0x3938700\"".into(), if tips { 60_000_000 } else { 20_000_000 }), (most.to_string(), 20_000_000), (format!("{most}{tip}"), if tips { 30_000_000 } else { 20_000_000 })] {
                let said = call(7, &more);
                assert!(said.contains(&format!("\"result\":\"0x{}\"", hex(&n(sees)))), "{more} {tips}: {said}");
            }
            assert!(call(7, &format!("{most},\"gasPrice\":\"0x3938700\"")).contains("-32602"));
            assert!(call(7, tip).contains("max priority fee per gas higher than max fee per gas"));
            assert!(call(7, ",\"maxFeePerGas\":\"0x1\"").contains("-32000"), "under the base fee");
            // (the chain it names, if it names one)
            assert!(call(7, ",\"chainId\":\"0x1237\"").contains("\"result\"") && call(7, ",\"chainId\":\"0x1\"").contains("(have=1, want=4663)"));
            let said = call(8, "");
            assert!(blob.map_or_else(|code| said.contains(code), |x| said.contains(&hex(&n(x)))), "{excess:?}: {said}");
            assert_eq!(said.contains("BLOBBASEFEE"), excess == Some(5), "{said}");
        }
    }

    /// (Found by a review of `run`: code of any length, and gas without a bound. What each chain allows its public nodes said.)
    #[test]
    fn a_contract_is_as_long_and_a_transaction_has_as_much_gas_as_its_chain_allows() {
        let mut w = World::default();
        w.contracts.insert(nitro::ARBOS, (Account { nonce: 1, ..Account::default() }, [(nitro::arbos_slot(nitro::NEXT_BASE_FEE), n(20_000_000))].into(), vec![]));
        let chain = Arc::new(Mutex::new(Chain::default()));
        chain.lock().unwrap().add(w);
        for (id, on_nitro) in [(8453, false), (42161, true), (4663, true)] {
            let heads = Arc::new(Heads::default());
            let mut node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
            let set = Arc::get_mut(&mut node).unwrap();
            (set.chain, set.nitro) = (id, on_nitro);
            let mut f = follower(node.clone(), vec![nitro::ARBOS]);
            heads.say(said(&chain, vec![]));
            while !f.step() {}
            let ask = |method: &str, what: &str| rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{method}\",\"params\":[{{\"data\":\"0x{what}\"}}]}}"), &*node);
            // code of 24,576 zeros, and of one more
            assert!(ask("eth_estimateGas", "6160005ff3").contains("\"result\":\"0x4c7"), "{id}");
            let long = ask("eth_estimateGas", "6160015ff3");
            assert_eq!((long.contains("CreateContractSizeLimit"), long.contains("\"result\"")), (id != 4663, id == 4663), "{long}");
            // a million turns of 26 gas; and what goes on for ever
            let turns = "620f42405b600190038060045700";
            let much = ask("eth_estimateGas", turns);
            assert_eq!((much.contains("gas required exceeds allowance (16777216)"), much.contains("\"result\"")), (!on_nitro, on_nitro), "{much}");
            assert!(ask("eth_call", turns).contains("\"result\":\"0x\""));
            let ever = ask("eth_call", "5b5f56");
            assert!(ever.contains("-32005") && ever.contains("here one has 100000000 at the most"), "{ever}");
        }
    }

    /// The count at `pending`: by every transaction of the account that was heard, however far after the view, and though
    /// one of them was missed. And by what it authorized, in whoever's transaction: where the number was the next just then.
    #[test]
    fn the_next_number_of_an_account_is_by_all_that_was_heard_of_it() {
        use crate::txs::testing::{authorizes, bringing};
        let chain = Arc::new(Mutex::new(Chain::default()));
        chain.lock().unwrap().add(world());
        let heads = Arc::new(Heads::default());
        let node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
        let mut f = follower(node.clone(), vec![[1; 20]]);
        heads.say(said(&chain, vec![]));
        while !f.step() {}
        let (key, other) = (secp256k1::SecretKey::from_slice(&[7; 32]).unwrap(), secp256k1::SecretKey::from_slice(&[8; 32]).unwrap());
        let tx = |key: &secp256k1::SecretKey, nonce: u64| crate::keep::Tx { chain: 4663, nonce, tip: 0, max_fee: 1 << 40, gas: 100_000, to: [9; 20], value: 0, data: vec![] }.signed(key).unwrap().0;
        let count = |tag: &str| rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_getTransactionCount\",\"params\":[\"0x{}\",\"{tag}\"]}}", hex(&crate::keep::address_of(&key))), &*node);
        for (number, txs, says) in [(101, vec![tx(&other, 0)], 0), (150, vec![tx(&key, 0), tx(&other, 1)], 1), (390, vec![tx(&key, 3)], 4), (391, vec![tx(&other, 4), tx(&other, 2)], 4),
            (392, vec![bringing(&other, 4663, 5, &[authorizes(&key, 4663, 5), authorizes(&key, 4663, 4), authorizes(&key, 0, 5), authorizes(&key, 1, 6)])], 6),
            (393, vec![bringing(&key, 4663, 6, &[authorizes(&key, 4663, 7), authorizes(&key, 4663, 7)])], 8),
            (394, vec![bringing(&other, 4663, 6, &[authorizes(&other, 4663, 8)])], 8)] {
            heads.say(Said { number, hash: n(number), txs, ..said(&chain, vec![]) });
            assert!(count("pending").contains(&format!("\"result\":\"0x{says:x}\"")), "{number}: {}", count("pending"));
            assert!(count("latest").contains("\"result\":\"0x0\""));
        }
    }

    /// What a transaction needs is found by running it: more than it uses, where some is given back at its end. On a
    /// Nitro chain its price and what its bytes cost are read from ArbOS's own state.
    #[test]
    fn a_transactions_gas_and_its_price_are_told_from_the_state() {
        let mut w = World::default();
        let word_at = |at: (u8, u8), x: u64| (nitro::arbos_slot(at), n(x));
        // clears its slot 9 (most of whose cost is given back), and calls itself first if given anything
        let code = vec![0x36, 0x60, 9, 0x57, 0x5f, 0x60, 9, 0x55, 0x00, 0x5b, 0x5f, 0x5f, 0x5f, 0x5f, 0x5f, 0x30, 0x5a, 0xf1, 0x00];
        w.contracts.insert([1; 20], (Account { nonce: 1, ..Account::default() }, [(n(9), n(1)), (n(10), n(1))].into(), code));
        // (somebody who can pay for 100,000 gas at a gwei each)
        w.contracts.insert([5; 20], (Account { balance: (100_000u64 * 1_000_000_000).to_be_bytes()[2..].to_vec(), ..Account::default() }, BTreeMap::new(), vec![]));
        w.contracts.insert(nitro::ARBOS, (Account { nonce: 1, ..Account::default() }, [word_at(nitro::NEXT_BASE_FEE, 20_016_000), word_at(nitro::BYTES_PRICE, 10_030_564)].into(), vec![]));
        let chain = Arc::new(Mutex::new(Chain::default()));
        chain.lock().unwrap().add(w);
        for on_nitro in [false, true] {
            let heads = Arc::new(Heads::default());
            let mut node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
            Arc::get_mut(&mut node).unwrap().nitro = on_nitro;
            let mut f = follower(node.clone(), vec![[1; 20]]);
            heads.say(said(&chain, vec![]));
            while !f.step() {}
            let ask = |method: &str, more: &str| {
                let r = rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{method}\",\"params\":[{{\"to\":\"0x{}\"{more}}}]}}", "01".repeat(20)), &*node);
                rpc::member(&r, "result").map(|v| v.trim_matches('"').to_string()).ok_or(r)
            };
            let number = |s: String| u64::from_str_radix(&s[2..], 16).unwrap();
            let price = number(rpc::member(&rpc::reply("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_gasPrice\",\"params\":[]}", &*node), "result").unwrap().trim_matches('"').to_string());
            assert_eq!(price, if on_nitro { 20_016_000 } else { node.newest().unwrap().head.block.base_fee });
            for data in ["", ",\"data\":\"0x01\""] {
                let gas = number(ask("eth_estimateGas", data).unwrap());
                let bytes = if on_nitro { 10_030_564 * 16 * (180 + !data.is_empty() as u64) / 20_016_000 } else { 0 };
                let enough = |gas: u64| ask("eth_call", &format!("{data},\"gas\":\"0x{gas:x}\"")).is_ok();
                assert!(enough(gas - bytes) && gas - bytes < 60_000, "{gas}");
                assert!(!data.is_empty() || !enough((gas - bytes) * 98 / 100), "{gas}: a fiftieth less is not enough");
            }
            // with a price and a sender: no limit is tried that the sender could not pay for, and one who cannot pay is told so
            let from = format!(",\"from\":\"0x{}\"", "05".repeat(20));
            let of = |more: &str| ask("eth_estimateGas", &format!("{from}{more}"));
            let (paid, free) = (number(of(",\"maxFeePerGas\":\"0x3b9aca00\"").unwrap()), number(ask("eth_estimateGas", "").unwrap()));
            assert!(paid.abs_diff(free) * 50 < free, "{paid} {free}: each to 1.5%");
            let poor = of(",\"maxFeePerGas\":\"0x174876e800\"").unwrap_err();
            assert!(poor.contains("-32000") && poor.contains("a limit of 1000 gas"), "{poor}");
            assert!(of(",\"maxFeePerGas\":\"0x3b9aca00\",\"value\":\"0x5af3107a4001\"").unwrap_err().contains("insufficient funds"));
            // money sent to an account without code: to the unit
            if !on_nitro {
                let sent = rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_estimateGas\",\"params\":[{{\"to\":\"0x{}\",\"from\":\"0x{}\",\"value\":\"0x1\"}}]}}", "06".repeat(20), "05".repeat(20)), &*node);
                assert!(sent.contains("\"result\":\"0x5208\""), "{sent}");
            }
        }
    }

    /// The chain turns: blocks above some height are taken back and others said. The next view is of the chain as it
    /// is now, and no view kept is of what is no more.
    #[test]
    fn a_chain_that_turns_is_followed_onto_its_new_way() {
        let (chain, mut w) = (Arc::new(Mutex::new(Chain::default())), world());
        let heads = Arc::new(Heads::default());
        let node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
        let mut f = follower(node.clone(), vec![[1; 20]]);
        let say = |w: &mut World, x: u64, f: &mut Follower| {
            w.contracts.get_mut(&[1; 20]).unwrap().1.insert(n(7), n(x));
            chain.lock().unwrap().add(w.clone());
            heads.say(said(&chain, vec![]));
            for _ in 0..3 {
                f.step();
            }
            node.newest().unwrap()
        };
        for x in 0..4 {
            say(&mut w, 500 + x, &mut f);
        }
        let ask = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_getStorageAt\",\"params\":[\"0x{}\",\"0x7\"]}}", "01".repeat(20));
        assert!(rpc::reply(&ask, &*node).contains(&hex(&n(503))) && node.newest().unwrap().number() == 103);
        // blocks 102 and 103 are no more; another 102 is said, and then 103
        chain.lock().unwrap().blocks.truncate(2);
        let v = say(&mut w, 900, &mut f);
        assert_eq!((v.number(), v.slot(&[1; 20], &n(7))), (102, Some(n(900))));
        assert_eq!(node.views.read().unwrap().iter().map(|v| v.number()).collect::<Vec<_>>(), [100, 101, 102]);
        let v = say(&mut w, 901, &mut f);
        assert_eq!((v.number(), v.slot(&[1; 20], &n(7)), heads.told().turned), (103, Some(n(901)), 1));
        // it turns again, two blocks deep, and only the second of the new ones is heard: its header names a parent that was
        // not, so the other 102 is no more; and how far down the branches are one nobody has said, so nothing before is told
        chain.lock().unwrap().blocks.truncate(2);
        w.contracts.get_mut(&[1; 20]).unwrap().1.insert(n(7), n(950));
        chain.lock().unwrap().add(w.clone());
        let v = say(&mut w, 951, &mut f);
        assert_eq!((v.number(), v.slot(&[1; 20], &n(7))), (103, Some(n(951))));
        assert_eq!(node.views.read().unwrap().iter().map(|v| v.number()).collect::<Vec<_>>(), [103]);
        assert!(rpc::reply(&ask.replace("\"0x7\"", "\"0x7\",\"0x66\""), &*node).contains("-32003"));
        // it turns while its newest block is being proved: the proof of what is no more is of no use to anybody
        static TURN: Mutex<Option<(Arc<Heads>, Said)>> = Mutex::new(None);
        chain.lock().unwrap().add(w.clone());
        let other = Said { hash: [0xbb; 32], ..said(&chain, vec![]) };
        *TURN.lock().unwrap() = Some((heads.clone(), other.clone()));
        chain.lock().unwrap().twist = Some(|t| {
            if let Some((h, b)) = TURN.lock().unwrap().take() {
                h.say(b);
            }
            t
        });
        heads.say(said(&chain, vec![]));
        f.step();
        assert_eq!((node.newest().unwrap().number(), heads.hash_of(104), TURN.lock().unwrap().is_none()), (103, Some(other.hash), true));
    }

    /// A call is told the hash of a block before the view's only if it is known to be of the same branch.
    #[test]
    fn a_call_reads_no_hash_of_a_branch_that_was_left() {
        let mut w = world();
        // BLOCKHASH(calldata word), returned
        w.contracts.insert([9; 20], (Account { nonce: 1, ..Account::default() }, BTreeMap::new(), vec![0x5f, 0x35, 0x40, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3]));
        let (chain, heads) = (Arc::new(Mutex::new(Chain::default())), Arc::new(Heads::default()));
        let mut node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
        Arc::get_mut(&mut node).unwrap().nitro = false;
        let mut f = follower(node.clone(), vec![[9; 20]]);
        let say = |w: &World, heard: bool| {
            let mut g = chain.lock().unwrap();
            let hash = g.add(w.clone());
            let (number, parent) = (g.blocks.last().unwrap().0, g.blocks.len().checked_sub(2).map(|k| g.blocks[k].1));
            drop(g);
            if heard {
                heads.say(Said { parent, ..said(&chain, vec![]) });
            }
            (number, hash)
        };
        let asked = |number: u64| rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_call\",\"params\":[{{\"to\":\"0x{}\",\"data\":\"0x{}\"}},\"latest\"]}}", hex(&[9; 20]), hex(&n(number))), &*node);
        let is = |x: (u64, Word)| assert!(asked(x.0).contains(&hex(&x.1)), "{}: {}", x.0, asked(x.0));
        let (a, b, c) = (say(&w, true), say(&w, true), say(&w, true));
        assert_eq!(view(&mut f).number(), c.0);
        is(a);
        is(b);
        // the next is not heard, and the one after it is: its header names the one before it, and of what was before that nothing
        // is known. (It may be that the chain turned there, and those that were heard are of the other branch.)
        let (d, e) = (say(&w, false), say(&w, true));
        assert_eq!(view(&mut f).number(), e.0);
        is(d);
        for x in [a, b, c] {
            assert!(asked(x.0).contains("-32005"), "{}", asked(x.0));
        }
        let g = say(&w, true);
        assert_eq!(view(&mut f).number(), g.0);
        is(e);
        is(d);
        assert!(asked(c.0).contains("-32005"));
    }

    /// Where nobody signs the blocks, one far above all others is looked for in vain while it is said. After that the views go on with
    /// the chain's, and where the whole chain was put back, below the last view.
    #[test]
    fn the_views_go_to_the_newest_block_there_is_by_the_last_word() {
        let (chain, heads) = (Arc::new(Mutex::new(Chain::default())), Arc::new(Heads::default()));
        for _ in 0..8 {
            chain.lock().unwrap().add(world());
        }
        let node = node(vec![serve(chain.clone())], heads.clone(), vec![]);
        let mut f = follower(node.clone(), vec![[1; 20]]);
        let now = |k: usize| {
            let g = chain.lock().unwrap();
            heads.now(Said { number: g.blocks[k].0, hash: g.blocks[k].1, parent: Some(g.blocks[k - 1].1), state_root: None, header: None, time: 0, l1_block: 0, heard: shard_base::now_ns(), txs: vec![] });
        };
        now(3);
        assert_eq!(view(&mut f).number(), 103);
        heads.now(Said { number: 1 << 40, hash: [9; 32], ..said(&chain, vec![]) });
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(1) {
            f.step();
        }
        assert_eq!((f.told.views, node.newest().unwrap().number()), (1, 103));
        for (k, number, kept) in [(4, 104, vec![103, 104]), (6, 106, vec![103, 104, 106]), (1, 101, vec![101]), (2, 102, vec![101, 102])] {
            now(k);
            let t = Instant::now();
            assert_eq!(view(&mut f).number(), number);
            assert!(t.elapsed() < Duration::from_secs(5), "{number}: {:?}, {}", t.elapsed(), f.say());
            assert_eq!(node.views.read().unwrap().iter().map(|v| v.number()).collect::<Vec<_>>(), kept);
        }
    }

    #[test]
    fn what_is_not_state_is_passed_on_as_it_was_written_where_that_was_asked_for() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let to = l.local_addr().unwrap().to_string();
        let got = std::thread::spawn(move || {
            use std::io::{Read, Write};
            ["\"result\":{\"status\":\"0x1\"}", "\"error\":{\"code\":-32005,\"message\":\"no \\\"such\\\"\",\"data\":\"0x01\"}", "\"error\":{\"code\":-32000,\"message\":\"no /v2/0123456789abcdef\",\"data\":{\"at\":\"/v2/0123456789abcdef\"}}"].map(|a| {
                let (mut s, _) = l.accept().unwrap();
                let mut b = [0u8; 4096];
                let n = s.read(&mut b).unwrap();
                let a = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,{a}}}");
                s.write_all(format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{a}", a.len()).as_bytes()).unwrap();
                String::from_utf8_lossy(&b[..n]).into_owned()
            })
        });
        let mut node = node(vec!["127.0.0.1:1".into()], Arc::new(Heads::default()), vec![]);
        let ask = |node: &Arc<Node>, method: &str, params: &str| rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"{method}\",\"params\":[{params}]}}"), &**node);
        let logs = "{\"address\": \"0x01\", \"topics\":[null,\"0x02\"]}, true";
        assert!(ask(&node, "eth_getLogs", logs).contains("-32601"), "not asked for: refused");
        Arc::get_mut(&mut node).unwrap().pass = Some(to);
        assert_eq!(ask(&node, "eth_getTransactionReceipt", "\"0xab\""), "{\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"status\":\"0x1\"}}");
        // what the other side says against it is told as it said it
        assert_eq!(ask(&node, "eth_getLogs", logs), "{\"jsonrpc\":\"2.0\",\"id\":7,\"error\":{\"code\":-32005,\"message\":\"no \\\"such\\\"\",\"data\":\"0x01\"}}");
        // but for the path it was asked at, which may be somebody's key
        let node_of = |to: String| {
            let mut n = self::node(vec!["127.0.0.1:1".into()], Arc::new(Heads::default()), vec![]);
            Arc::get_mut(&mut n).unwrap().pass = Some(to);
            n
        };
        assert_eq!(ask(&node_of(format!("{}/v2/0123456789abcdef", node.pass.as_ref().unwrap())), "eth_getLogs", logs), "{\"jsonrpc\":\"2.0\",\"id\":7,\"error\":{\"code\":-32000,\"message\":\"no ..\",\"data\":{\"at\":\"..\"}}}");
        let got = got.join().unwrap();
        assert!(got[0].ends_with("\"method\":\"eth_getTransactionReceipt\",\"params\":[\"0xab\"]}") && got[1].ends_with(&format!("\"params\":[{}]}}", "{\"address\": \"0x01\", \"topics\":[null,\"0x02\"]},true")), "{got:?}");
        assert!(ask(&node, "shard_nothing", "").contains("-32601"), "one of this node's own is no one else's");
    }

    #[test]
    fn a_transaction_is_passed_on_only_if_it_is_the_chains_and_its_block_is_told_by_the_feed() {
        // one signed for chain 4663 (type 2), one for chain 1 (legacy, v 37), one for none
        let list = |items: &[&[u8]]| {
            let (mut b, mut o) = (Vec::new(), Vec::new());
            items.iter().for_each(|i| rlp::put_bytes(i, &mut b));
            rlp::put_list(&b, &mut o);
            o
        };
        let ours = [&[2u8][..], &list(&[&[0x12, 0x37], &[1], &[], &[9], &[0x52, 8], &[7; 20], &[], &[], &[], &[1], &[3; 32], &[4; 32]])].concat();
        let legacy = |v: u8| list(&[&[], &[9], &[0x52, 8], &[7; 20], &[], &[], &[v], &[3; 32], &[4; 32]]);
        assert_eq!((crate::txs::chain_of(&ours), crate::txs::chain_of(&legacy(37)), crate::txs::chain_of(&legacy(27)), crate::txs::chain_of(&[2, 0x80]), crate::txs::chain_of(&[9, 0xc0])), (Some(Some(4663)), Some(Some(1)), Some(None), None, None));
        // a sequencer that takes what it is given
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let to = l.local_addr().unwrap().to_string();
        let got = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut s, _) = l.accept().unwrap();
            let mut b = [0u8; 4096];
            let n = s.read(&mut b).unwrap();
            let a = "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":\"0x00\"}";
            s.write_all(format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{a}", a.len()).as_bytes()).unwrap();
            String::from_utf8_lossy(&b[..n]).into_owned()
        });
        let heads = Arc::new(Heads::default());
        let node = node(vec!["127.0.0.1:1".into()], heads.clone(), vec![to]);
        let ask = |method: &str, params: &str| rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{method}\",\"params\":[{params}]}}"), &*node);
        let raw = |t: &[u8]| format!("\"0x{}\"", hex(t));
        assert!(ask("eth_sendRawTransaction", &raw(&legacy(37))).contains("this is chain 4663") && ask("eth_sendRawTransaction", "\"0x\"").contains("-32602"));
        let hash = data(&keccak256(&ours));
        assert!(ask("eth_sendRawTransaction", &raw(&ours)).contains(&format!("\"result\":{hash}")));
        assert!(got.join().unwrap().contains(&hex(&ours)));
        assert!(ask("shard_tx", &hash).contains("\"block\":null") && !ask("shard_tx", &hash).contains("\"sent\":null"));
        // (it is waited for, unless so many wait already that nobody else could come in)
        let waits = || {
            let t = Instant::now();
            assert!(ask("shard_tx", &format!("{hash},\"300\"")).contains("\"block\":null") && ask("shard_tx", &format!("{hash},300")).contains("\"block\":null"));
            t.elapsed() >= Duration::from_millis(300)
        };
        assert!(waits());
        node.waiting.store(WAITING, Relaxed);
        let (t, turned_away) = (Instant::now(), ask("shard_tx", &format!("{hash},3000")));
        assert!(turned_away.contains("-32010") && t.elapsed() < Duration::from_millis(2500), "{turned_away}");
        assert!(ask("shard_tx", &hash).contains("\"block\":null") && node.waiting.swap(0, Relaxed) == WAITING, "who does not wait is told how it stands");
        heads.say(Said { number: 55, hash: [1; 32], parent: None, state_root: None, header: None, time: 0, l1_block: 0, heard: shard_base::now_ns(), txs: vec![vec![1], ours] });
        let told = ask("shard_tx", &hash);
        assert!(told.contains("\"block\":55,\"index\":1,\"heard_after_ms\":") && !told.contains("null"), "{told}");
        assert!(ask("eth_getBalance", &format!("\"0x{}\"", "02".repeat(20))).contains("-32002"), "nothing is held yet");
        // nobody answers: that is no refusal, and it is remembered as sent; one that is refused is not
        let mut other = [&[2u8][..], &list(&[&[0x12, 0x37], &[2], &[], &[9], &[0x52, 8], &[7; 20], &[], &[], &[], &[1], &[3; 32], &[4; 32]])].concat();
        let hash = data(&keccak256(&other));
        assert!(ask("eth_sendRawTransaction", &raw(&other)).contains("-32007"));
        assert!(!ask("shard_tx", &hash).contains("\"sent\":null") && ask("shard_tx", &hash).contains("\"taken_after_ms\":null"));
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let refusing = self::node(vec!["127.0.0.1:1".into()], heads.clone(), vec![format!("{}/0123456789abcdef", l.local_addr().unwrap())]);
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut s, _) = l.accept().unwrap();
            let a = "{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-32000,\"message\":\"insufficient funds (0123456789abcdef)\"}}";
            let _ = s.read(&mut [0u8; 4096]).unwrap();
            s.write_all(format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{a}", a.len()).as_bytes()).unwrap();
        });
        other[6] = 3; // (another number: another transaction)
        assert_eq!(crate::txs::chain_of(&other), Some(Some(4663)));
        let ask = |method: &str, params: &str| rpc::reply(&format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{method}\",\"params\":[{params}]}}"), &*refusing);
        let said = ask("eth_sendRawTransaction", &raw(&other));
        assert!(said.contains("-32000") && said.contains("insufficient funds (..)"), "{said}");
        assert!(ask("shard_tx", &data(&keccak256(&other))).contains("\"sent\":null"));
    }
}
