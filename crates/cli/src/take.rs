//! A contract's storage taken whole: whom it is asked of, for which slots, and at which block. What is held and what proves it is in
//! `whole.rs`; none of those that are asked is believed.
//!
//! * **First some keys all over the trie**, with their proofs (`eth_getProof`): they bring the account with its storage root, and say about
//!   how many slots there are ([`Census`]). A contract that has more than are taken is left at that, for a few hundred kilobytes.
//! * **Then pages** (`debug_storageRangeAt`), from whoever gives them: the slots in the order of their keys, some 220 bytes each, 70 to 120 as
//!   they travel. A page is of the state BEFORE a transaction of a block; so what is after block N is asked for at the block that follows,
//!   before its first. (Where not every block is named here the copy stands at the one before a block that is.) Few far sides know the method. One that
//!   does not is not asked for a page again for an hour, nor is one whose page is not what the root says. Whoever gives none leaves what pages can
//!   bring to one who does, for as long as that one only rests for a while; and to one that never gave any, but may, through its first rest and no longer.
//! * **Proofs** for what nobody gives so, and for what changed meanwhile: a key that begins with an open place shows the node there, whether
//!   there is such a slot or not. That is 3 to 4 kilobytes a slot, and as it travels 300 bytes from who compresses and 2 kilobytes from who does
//!   not; some hundred keys a question, one question at a time to each far side, all of them beside each other. Keys for places of up to
//!   five nibbles are in a table (`ground.rs`). For deeper ones the numbers of slots that are known go first: those that a pool's layout names, those that
//!   came with a page. Only for the rest of these a number is looked for.
//! * **The block** that is asked at stays the same for some seconds, so that what is open gets less with every answer. Then, or as soon as it is
//!   too old for the one that is asked, the question is put at the newest, with what changes often among its keys: what was taken stays,
//!   and what changed is open again. One that proves its newest block and no other is asked for that, whichever it is.
//! * **Who yields**: a take is what matters the least of all that a far side is asked for ([`For::Whole`]). It pays with what the
//!   forecast has to spare of its calls, or with a quarter of them where that wants them all; and at the first "less often" it is the one
//!   that waits. Several takes ask a far side in turns.
//! * **Who fails** is left alone, for longer each time in a row, whatever it says: also where it is that it has the block not yet, or its state no more. One
//!   that lost a contract says that at every block, as soon as it is asked, and would keep all that is open from the others.

use crate::args::Args;
use crate::far::{Ask, Far, Head, Miss, Proved};
use crate::ground::{Ground, TABLE};
use crate::heads::Heads;
use crate::hex::{hex, short, size, unhex};
use crate::part::{Address, Word};
use crate::rpc::text;
use crate::run::STOP;
use crate::turns::{For, Manners, PURSE, REST};
use crate::uni::Def;
use crate::whole::{bound, page, At, Census, Held, Place};
use crate::{gossip, nitro};
use shard_base::keccak::keccak256;
use shard_base::now_ns;
use shard_state::bal::word;
use shard_trie::nibbles::span;
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// How long is waited for what. (Less where it is tried out.)
#[derive(Clone, Copy, Debug)]
struct Times {
    /// For an answer; and for that to the first question, before another is asked it too.
    ask: Duration,
    first: Duration,
    /// How long after a block was heard a far side is asked for it at first.
    lag: Duration,
    /// So old a block may be that proofs are asked at, and pages (Robinhood Chain's far sides give both for ten seconds).
    young: Duration,
    pages: Duration,
    /// After so long a place that is being asked for is asked of another as well; and after so long if there is nothing else to ask.
    busy: Duration,
    again: Duration,
    /// So long after pages were last asked for whoever gives none begins with proofs, if one who does, or may, is to be asked again within half of it.
    /// (Proofs are ten to thirty times the bytes.) And so long is waited for the answer of one that never gave a page.
    leave: Duration,
    late: Duration,
    /// How long one that failed is left alone the first time, and at the most (each time twice as long).
    rest: (Duration, Duration),
    /// How long keys are gathered that are looked for one by one.
    gather: Duration,
}

const TIMES: Times = Times { ask: ms(10_000), first: ms(1500), lag: ms(300), young: ms(4000), pages: ms(6000), busy: ms(6000), again: ms(1500), leave: ms(60_000), late: ms(3000), rest: (ms(500), ms(30_000)), gather: ms(2000) };

/// Keys of the first question; and of a second one, where the first cannot tell whether the contract is too large.
const CENSUS: (usize, usize) = (64, 960);
/// Keys a question: at the least, at first, at the most (nodes refuse more than 1,024); and how long one is to take, in seconds.
const KEYS: (usize, usize, usize) = (50, 400, 1000);
const LONG: f64 = 2.0;
/// Slots a page, and pages a request; and how many places may be asked for in one, each by a page of its own with so few slots.
const PAGE: usize = 4000;
const PAGES: usize = 2;
const EACH: (usize, usize) = (3, 16);
/// How much of a page is planned to be filled: slots lie evenly, but not quite.
const FULL: f64 = 0.75;
/// Fewer slots than this are had as soon by proofs.
const FEW: f64 = 300.0;
/// Neighbouring keys have most of their proofs in common, and the text of these says it again for each. Whoever packs his answers well sends less than this
/// share of what is said again; and who does not is asked for proofs only while nobody can be who does. (On Base two sent 0.07 to 0.18 of it, a third 0.40 to
/// 0.51: five times the bytes for the same neighbours. Without the third two contracts of 72,000 and 117,000 slots, taken at once, came in 33 and 62 MB instead
/// of 76 and 140; all but some 300 slots of each after 64 and 134 seconds instead of 54 and 84.)
const PACKS: f64 = 0.3;
/// For so long nobody is asked for pages who does not know the method, or lied; and who only failed at it so many times in a row.
const HOUR: Duration = Duration::from_secs(3600);
const FAILS: (u32, Duration) = (3, Duration::from_secs(600));
/// How long after a block was heard one that is behind is asked for it, at the most.
const BEHIND: Duration = ms(8000);
/// So many times in a row one may say that it has not the block, or its state no more, before it is left alone for that: a newer block, or a little later, may be
/// all that it takes.
const FREE: u32 = 2;
/// A take that found a far side busy with another's question has the next turn, if it comes for it within this time; and how often it looks.
const TURN: Duration = ms(200);
const LOOKS: Duration = ms(20);
/// The forecast asks the far sides out of the same purse, and may want more than comes into that for minutes on end: then so much of it is for the takes.
const SHARE: f64 = 0.25;
/// How long the word of a block is waited for that is here already.
const HEARD: Duration = Duration::from_secs(2);
/// After a take that received so many bytes the memory that it is done with goes back to the machine.
const MUCH: u64 = 4 << 20;

/// How a take ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// Every slot is held and proved at the block that the copy stands at.
    Whole,
    /// It has more slots than are taken: about so many.
    TooLarge(u64),
    /// All is proved but what lies in so many places: no number was found in time whose key leads there.
    TooDeep(usize),
    /// The time was up, or it was told to stop. The copy keeps what was taken, and another take goes on from there.
    Stopped,
}

/// How it stands, for whoever looks.
#[derive(Clone, Debug, Default)]
pub struct Told {
    pub address: Address,
    pub end: Option<End>,
    /// The block the copy stands at, the storage root there; how many times it went to a newer one.
    pub block: u64,
    pub root: Word,
    pub laid: u32,
    /// Slots held, about how many there are (by the first keys), places that are open; and how many slots were proved by pages.
    pub slots: usize,
    pub about: f64,
    pub open: usize,
    pub by_pages: usize,
    /// Requests, the calls in them, the bytes that came; how many of the requests were for pages, and how many questions came to nothing.
    pub requests: u64,
    pub calls: u64,
    pub bytes: u64,
    pub pages: u64,
    pub failed: u64,
    /// Numbers hashed to find keys since the program began (for every contract together).
    pub hashes: u64,
    pub took: Duration,
    /// Why the last question that failed did.
    pub why: String,
}

impl Told {
    pub fn json(&self) -> String {
        let is = match self.end {
            None => "\"taking\"".to_string(),
            Some(End::Whole) => "\"whole\"".to_string(),
            Some(End::TooLarge(_)) => "\"too large\"".to_string(),
            Some(End::TooDeep(_)) => "\"too deep\"".to_string(),
            Some(End::Stopped) => "\"stopped\"".to_string(),
        };
        format!(
            "{{\"address\":\"0x{}\",\"is\":{is},\"block\":{},\"root\":\"0x{}\",\"slots\":{},\"about\":{:.0},\"open\":{},\"by_pages\":{},\"laid\":{},\"requests\":{},\"pages\":{},\"calls\":{},\"received\":{},\"failed\":{},\"hashes\":{},\"took_ms\":{},\"last\":{}}}",
            hex(&self.address), self.block, hex(&self.root), self.slots, self.about, self.open, self.by_pages, self.laid, self.requests, self.pages, self.calls, self.bytes, self.failed, self.hashes, self.took.as_millis(), text(&self.why)
        )
    }
}

/// What was found out about a far side: it stays from one take to the next.
struct Ways {
    /// Not asked for pages before this; how many slots it is asked for in one, and the most that it gives; how often in a row one was of no use; whether
    /// any ever was; and whether it said "less often" to one (who has no pages mostly says that at once).
    pages: Instant,
    page: usize,
    most: usize,
    barren: u32,
    gave: bool,
    knows: bool,
    /// Keys a question; and how much of what the texts of its proofs say again came of late ([`PACKS`]; None: not known).
    keys: usize,
    again: Option<f64>,
    /// Questions in a row that came to nothing, for whatever reason.
    vain: u32,
    /// How long after a block is heard it is asked for it.
    lag: Duration,
    /// The newest block whose state it had no more; how often in a row that was a young one; and whether it is asked for its newest since.
    old: u64,
    olds: u32,
    newest: bool,
    /// Failures in a row, and until when it is left alone; when the question was put that it has now, if it has one; and about how long it took of late
    /// for the first question of a take (0: never asked).
    fails: u32,
    after: Instant,
    asked: Option<Instant>,
    quick: Duration,
    /// When what was asked of it last is paid for out of the takes' share of its purse.
    paid: Instant,
}

impl Ways {
    /// It failed once more. How long it is left alone for that: not at all for the first `free` in a row, and then twice as long each time.
    fn alone(&mut self, (first, most): (Duration, Duration), free: u32) -> Duration {
        self.fails += 1;
        self.fails.checked_sub(free + 1).map_or(Duration::ZERO, |n| (first * (1 << n.min(10))).min(most))
    }
}

struct Side {
    name: String,
    manners: Arc<Mutex<Manners>>,
    /// (One question at a time, whatever is taken: whoever asks has it.)
    far: Mutex<Far>,
    /// The take, by its contract, that found it busy last, and when.
    waits: Mutex<Option<(Address, Instant)>>,
    ways: Mutex<Ways>,
}

/// Whoever takes contracts whole: the far sides of a chain, and the numbers whose keys lead where they are wanted. It lives as long as the
/// program; several takes may go on at the same time.
pub struct Taker {
    heads: Arc<Heads>,
    sides: Vec<Side>,
    ground: Arc<Ground>,
    most: usize,
    times: Times,
}

/// One take.
struct Work {
    address: Address,
    /// The copy. (Its lock is had for as long as it takes to put in what came. Whoever has the one below takes this after it.)
    held: Arc<Mutex<Held>>,
    /// The pool that the contract is, if it is one.
    pool: Option<Def>,
    /// How long is waited for keys when nothing else is left.
    patience: Duration,
    began: Instant,
    state: Mutex<State>,
    news: Condvar,
}

struct State {
    /// The header of the block that the copy stands at, and that block's hash.
    head: Option<(Word, Head)>,
    /// Whether the first question has its answer; when it was put (none: it is to be put); and whether it is to be put again, because the
    /// copy's block is too old for pages.
    laid: bool,
    first: Option<Instant>,
    stale: bool,
    /// About how many slots there are, by the keys of the first question; whether these are to be counted, and the many of a second one.
    census: Census,
    count: bool,
    wide: bool,
    about: f64,
    /// Places that are being asked for, since when; and when the last question was put.
    busy: BTreeMap<Place, Instant>,
    put: Instant,
    /// When pages were last asked for.
    paged: Instant,
    /// The numbers that the pool's layout names, by their keys; when they were worked out, how long that took, of how many slots held.
    names: BTreeMap<Word, Word>,
    named: Option<(Instant, Duration, usize)>,
    /// Since when nothing is open but places that no key is known for; and the last block at which these were asked for as they were before it.
    stuck: Option<Instant>,
    before: u64,
    /// Whether one who gives no pages had nothing to ask because what lacks was left to one who does.
    leaves: bool,
    told: Told,
    end: Option<End>,
}

/// A page to be asked for: from which key on, how many slots at the most, and the places that it is to cover.
struct Span {
    from: Word,
    upto: Word,
    most: usize,
    places: Vec<Place>,
}

enum Job {
    /// Proofs for these slots, at the block the copy stands at (`at`, with its header) or a little before it, or else at the newest there is after `last`; or
    /// at the one before that (`before`), whose pages can be asked for at once. They are to show these places, whose nodes are named so. (None: it is
    /// the first question at that block.)
    Proofs { at: Option<(At, Option<Head>)>, last: Option<At>, before: bool, slots: Vec<Word>, places: Vec<(Place, Word)> },
    /// Pages of the state after the block `at`, asked for at the one that follows it.
    Pages { at: At, child: Word, spans: Vec<Span> },
}

/// What came: of which block it is, and the block's header if that is known now.
enum Got {
    Proof(At, Option<Head>, Proved),
    Pages(Vec<Result<String, Miss>>),
    /// Nobody was asked: there is no block to ask at.
    Nothing,
}

/// How much of all keys lies between two (each the first or the last of a place).
fn share(from: &Word, upto: &Word) -> f64 {
    let n = |w: &Word| u64::from_be_bytes(w[..8].try_into().unwrap()) as f64;
    (n(upto) - n(from)) / u64::MAX as f64
}

fn age(at: &At) -> Duration {
    Duration::from_nanos(now_ns().saturating_sub(at.heard))
}

/// Whether a refusal is of the method, and not of this question: a client that has none says so in many ways.
fn unknown(words: &str) -> bool {
    let w = words.to_ascii_lowercase();
    ["method", "not supported", "unsupported", "not allowed", "not available on", "forbidden", "whitelist", "upgrade", "paid"].iter().any(|x| w.contains(x))
}

impl Taker {
    /// `sides`: the far sides' addresses, and how each is to be asked (shared with whoever else asks it). `most`: a contract with more slots is
    /// not taken. `pages`: whether they are asked for pages at all.
    pub fn new(heads: Arc<Heads>, sides: Vec<(String, Arc<Mutex<Manners>>)>, most: usize, pages: bool) -> Result<Arc<Taker>, String> {
        Taker::with(heads, sides, most, pages, TIMES, TABLE).map(Arc::new)
    }

    fn with(heads: Arc<Heads>, sides: Vec<(String, Arc<Mutex<Manners>>)>, most: usize, pages: bool, times: Times, table: usize) -> Result<Taker, String> {
        apart();
        let now = Instant::now();
        let ways = || Ways { pages: if pages { now } else { now + HOUR * 24 * 365 * 100 }, page: PAGE, most: PAGE, barren: 0, gave: false, knows: false, keys: KEYS.1, again: None, vain: 0, lag: times.lag, old: 0, olds: 0, newest: false, fails: 0, after: now, asked: None, quick: Duration::ZERO, paid: now };
        let side = |(url, manners): (String, Arc<Mutex<Manners>>)| Ok(Side { name: crate::web::shown(&url), manners, far: Mutex::new(Far::new(&url)?), waits: Mutex::default(), ways: Mutex::new(ways()) });
        Ok(Taker { heads, sides: sides.into_iter().map(side).collect::<Result<_, String>>()?, ground: Ground::begin(table), most, times })
    }

    /// A contract with more slots than this is not taken.
    pub fn most(&self) -> usize {
        self.most
    }

    /// A place with so many nibbles is always found, and one with more is not for sure ([`End::TooDeep`]).
    pub fn depth(&self) -> usize {
        self.ground.depth()
    }

    /// How many numbers were tried for keys.
    #[cfg(test)]
    pub(crate) fn tried(&self) -> u64 {
        self.ground.told().0
    }

    /// Takes what `held` lacks, until every slot is there: from nothing if nothing is held, what is open if something is. A copy that is whole
    /// is brought to the newest block. `pool`: which one the contract is, if it is a pool of the v3 kind (its layout names most of its
    /// slots). `patience`: how long is waited for keys of places too deep for the table when nothing else is open. `over`: whether it is to end as
    /// it stands; that is asked ten times a second and whenever something came, with the copy (whose lock is had meanwhile) and how the take
    /// stands, which `told` says to others. (The copy can be read all the time, and newer blocks be laid over it by others: this goes on at
    /// whichever it stands. So a copy that was whole when this ended need not be when that is read: [`Held::whole`] says it.)
    pub fn take(self: &Arc<Taker>, held: &Arc<Mutex<Held>>, pool: Option<Def>, patience: Duration, over: &dyn Fn(&Held, &Told) -> bool, told: &Mutex<Told>) -> End {
        let w = Arc::new(self.begins(held, pool, patience));
        // (they are not waited for at the end: one may still be waiting for an answer that nobody needs any more. Where the machine has no thread for one the
        // others do without it)
        let side = |i: &usize| {
            let (me, w, i) = (self.clone(), w.clone(), *i);
            std::thread::Builder::new().name("take".into()).spawn(move || me.work(i, &w)).is_ok()
        };
        let none = (0..self.sides.len()).filter(side).count() == 0;
        let mut st = w.state.lock().unwrap();
        loop {
            {
                let h = held.lock().unwrap();
                if st.end.is_none() && h.whole() {
                    self.done(&mut st, &h);
                }
                if st.end.is_none() && (none || over(&h, &st.told)) {
                    st.end = Some(End::Stopped);
                }
                let idle = st.end.filter(|_| st.told.requests == 0);
                match idle {
                    Some(End::Stopped) => st.told.why = self.idle(st.leaves),
                    Some(End::TooDeep(n)) => st.told.why = format!("nobody was asked, for no slot's number is known yet whose key leads to {n} of the places"),
                    _ => {}
                }
                self.tell(&w, &mut st, &h);
            }
            told.lock().unwrap().clone_from(&st.told);
            if let Some(end) = st.end {
                w.news.notify_all();
                let much = st.told.bytes > MUCH;
                drop(st);
                if much {
                    give_back();
                }
                return end;
            }
            st = w.news.wait_timeout(st, ms(100)).unwrap().0;
        }
    }

    /// A take of what the copy lacks, before anybody was asked for anything.
    fn begins(&self, held: &Arc<Mutex<Held>>, pool: Option<Def>, patience: Duration) -> Work {
        let now = Instant::now();
        let (address, count, about, laid) = {
            let h = held.lock().unwrap();
            // (how much of all keys lies where nothing is known. Of a copy that was nearly whole once it is known how many slots there are; else
            // they are counted, or it is told by how many there are where all is known)
            let (open, size) = (h.unknown(), h.size());
            let count = h.at().is_none() || open > 0.5 && size.is_none();
            let known = || h.contract().storage.len() - h.tops().iter().map(|p| h.below(p)).sum::<usize>();
            let about = if count { 0.0 } else { size.map_or_else(|| known() as f64 / (1.0 - open), |n| n as f64) };
            let young = h.at().is_some_and(|a| age(&a) < self.times.young && !self.heads.dead(a.number, &a.hash));
            (h.contract().address, count, about, young && !count && !h.whole())
        };
        let state = State {
            head: None,
            laid,
            first: None,
            stale: false,
            census: Census::default(),
            count,
            wide: false,
            about,
            busy: BTreeMap::new(),
            put: now,
            paged: now,
            names: BTreeMap::new(),
            named: None,
            stuck: None,
            before: 0,
            leaves: false,
            told: Told { address, ..Told::default() },
            end: None,
        };
        Work { address, held: held.clone(), pool: pool.filter(|d| !d.v4), patience, began: now, state: Mutex::new(state), news: Condvar::new() }
    }

    fn tell(&self, w: &Work, st: &mut State, held: &Held) {
        let (at, c) = (held.at(), held.contract());
        let t = &mut st.told;
        (t.block, t.root, t.slots, t.open) = (at.map_or(0, |a| a.number), c.account.storage_root, c.storage.len(), held.places());
        (t.about, t.hashes, t.took, t.end) = (st.about, self.ground.told().0, w.began.elapsed(), st.end);
    }

    /// One far side's part in a take: a question after the other.
    fn work(&self, i: usize, w: &Work) {
        let mut st = w.state.lock().unwrap();
        // (whether there was something to ask of it the last time: only then others wait for this)
        let mut wants = true;
        while st.end.is_none() {
            let wait = self.rests(i, Instant::now());
            let far = if wait.is_zero() { self.turn(i, &w.address, wants) } else { None };
            let job = far.and_then(|far| {
                let job = self.next(i, w, &mut st, &w.held.lock().unwrap());
                wants = job.is_some();
                Some((far, job?))
            });
            let Some((mut far, job)) = job else {
                // (somebody else's answer may make something to ask for; or a while has passed; or it was busy with another take's question)
                let tick = if st.laid && !st.stale && !(wants && wait.is_zero()) { ms(200) } else { LOOKS };
                st = w.news.wait_timeout(st, wait.clamp(tick, tick * 5)).unwrap().0;
                continue;
            };
            drop(st);
            let (t, before) = (Instant::now(), [far.bodies, far.calls, far.received(), far.text()]);
            // (as a node counts them: a proof of many slots is no small thing)
            let calls: f64 = match &job {
                Job::Proofs { slots, .. } => 1.0 + slots.len() as f64 / 60.0,
                Job::Pages { spans, .. } => spans.iter().map(|s| 1.0 + s.most as f64 / 500.0).sum(),
            };
            let rate = {
                let mut m = self.sides[i].manners.lock().unwrap();
                m.last[For::Whole as usize] = Some(t);
                m.purse.have -= calls;
                m.purse.rate
            };
            {
                let mut g = self.sides[i].ways.lock().unwrap();
                (g.asked, g.paid) = (Some(t), t + Duration::from_secs_f64(calls / (SHARE * rate)));
            }
            let (at, got) = self.ask(i, &mut far, w, &job);
            if matches!(got, Err(Miss::Broken(_) | Miss::Silent | Miss::Slow | Miss::False(_))) {
                far.anew();
            }
            let cost = [far.bodies - before[0], far.calls - before[1], far.received() - before[2], far.text() - before[3]];
            self.sides[i].ways.lock().unwrap().asked = None;
            drop(far);
            if let (Job::Proofs { slots, .. }, Ok(Got::Proof(_, _, p))) = (&job, &got) {
                // (fewer have little in common)
                if slots.len() >= KEYS.0 {
                    let once = p.nodes.hashes().filter_map(|h| p.nodes.get(h)).map(<[u8]>::len).sum::<usize>() as f64;
                    let share = ((cost[2] as f64 - once) / (cost[3] as f64 - once).max(1.0)).clamp(0.0, 1.0);
                    let mut g = self.sides[i].ways.lock().unwrap();
                    g.again = Some(g.again.map_or(share, |was| (3.0 * was + share) / 4.0));
                }
            }
            st = w.state.lock().unwrap();
            if st.end.is_none() {
                st.told.requests += cost[0];
                st.told.calls += cost[1];
                st.told.bytes += cost[2];
                self.had(i, &mut st, &mut w.held.lock().unwrap(), job, at, got, t.elapsed());
                w.news.notify_all();
            }
        }
    }

    /// The far side, if nobody asks it anything now, and no other take has waited for that. (`wants`: whether this one is to have the next turn if not.)
    fn turn(&self, i: usize, who: &Address, wants: bool) -> Option<MutexGuard<'_, Far>> {
        let mut waits = self.sides[i].waits.lock().unwrap();
        if waits.is_some_and(|(other, since)| other != *who && since.elapsed() < TURN) {
            return None;
        }
        let far = self.sides[i].far.try_lock().ok();
        if far.is_some() || wants {
            *waits = far.is_none().then(|| (*who, Instant::now()));
        }
        far
    }

    /// Whether the side is asked for pages now, or would be if there were any to ask for.
    fn gives(&self, i: usize, now: Instant) -> bool {
        self.sides[i].ways.lock().unwrap().pages <= now
    }

    /// For how long the side is not to be asked anything here.
    fn rests(&self, i: usize, now: Instant) -> Duration {
        let (after, paid) = { let g = self.sides[i].ways.lock().unwrap(); (g.after, g.paid) };
        let mut m = self.sides[i].manners.lock().unwrap();
        // (the forecast asks out of the same purse: something is left for it, and something by it)
        let thin = if m.purse.has(now) < m.purse.rate { paid.saturating_duration_since(now).min(ms(100)) } else { Duration::ZERO };
        let until = m.until(For::Whole).map_or(after, |t| t.max(after));
        until.saturating_duration_since(now).max(thin)
    }

    /// Whether the same proofs come in far fewer bytes from somebody else, who is there or will be soon: he packs them, and this one does not. (Of two who do not
    /// both are asked. And one who gave nothing the last few times is not waited for: some say for ever that they do not have the block yet.)
    fn dear(&self, i: usize, now: Instant) -> bool {
        let packs = |j: usize| {
            let g = self.sides[j].ways.lock().unwrap();
            g.vain < FAILS.0 && g.again.is_some_and(|a| a < PACKS)
        };
        let not = self.sides[i].ways.lock().unwrap().again.is_some_and(|a| a >= PACKS);
        not && (0..self.sides.len()).any(|j| packs(j) && self.rests(j, now) < ms(1000))
    }

    /// Whether there is one who gives pages, or may, and is to be asked again within so long. One that never gave any is no longer hoped for once it failed at
    /// anything, or has a block only when that is old, or said "less often" again after its first rest (unless that was to a page); and nobody is whose answer is
    /// out for long, for that may be one that says nothing to anybody.
    fn back(&self, now: Instant, within: Duration) -> bool {
        let hope = |s: &Side| {
            let (g, m) = (s.ways.lock().unwrap(), s.manners.lock().unwrap());
            let may = g.gave || g.fails == 0 && g.lag < self.times.young && (g.knows || m.rest[For::Whole as usize].is_none_or(|r| r.1 <= REST.0));
            may && g.pages <= now && g.asked.is_none_or(|t| now < t + if g.gave { self.times.busy } else { self.times.late })
        };
        (0..self.sides.len()).any(|i| hope(&self.sides[i]) && self.rests(i, now) <= within)
    }

    /// The same, and it is free soon.
    fn somebody(&self, now: Instant) -> bool {
        self.back(now, ms(1000))
    }

    /// Why nobody was asked anything, for whoever looks: which far sides are left alone, and for how long from now on; and whether the others left it to one who
    /// gives pages (`leaves`).
    fn idle(&self, leaves: bool) -> String {
        let now = Instant::now();
        let rest = |(i, s): (usize, &Side)| Some(self.rests(i, now)).filter(|t| !t.is_zero()).map(|t| format!("{} for {:.1} s", s.name, t.as_secs_f64()));
        let all: Vec<String> = self.sides.iter().enumerate().filter_map(rest).collect();
        let why = if leaves { "much lacks, and who gives pages may be asked again soon" } else { "those that are free had nothing to be asked for" };
        match all.join(", ") {
            who if all.len() == self.sides.len() => format!("nobody was asked, for all are left alone: {who}"),
            _ if all.is_empty() => format!("nobody was asked, for {why}"),
            who => format!("nobody was asked, for {why}; left alone: {who}"),
        }
    }

    /// The number of a slot whose key begins with `place`. (None: not yet, if it is looked for.)
    fn number(&self, st: &State, held: &Held, place: &[u8]) -> Option<Word> {
        if place.len() > self.ground.depth() {
            let named = st.names.range(bound(place, 0)..=bound(place, 15)).next().map(|x| *x.1);
            if let Some(n) = held.number(place).or(named) {
                return Some(n);
            }
        }
        self.ground.key(place)
    }

    /// What is asked for at a newer block whatever else is, and where the root itself is not known: the words that a pool writes the most often, what
    /// was found to change of late (so many of these at the most), and a key below each of the root's children, so that what has changed is
    /// open where it is and not at the top.
    fn always(&self, w: &Work, st: &State, held: &Held, moved: usize) -> Vec<Word> {
        let mut all: Vec<Word> = Vec::new();
        if let Some(d) = &w.pool {
            all.extend(d.window(&|s| Some(held.contract().slot(s)), 0));
        }
        for k in held.moved().take(moved) {
            all.extend(self.number(st, held, &span(k, 0, 64)).or_else(|| self.ground.key(&span(k, 0, self.ground.depth()))));
        }
        all.extend((0..16).filter_map(|n| self.ground.key(&[n])));
        let mut seen = HashSet::new();
        all.retain(|n| seen.insert(*n));
        all
    }

    /// The numbers that the pool's layout names, as far as it is known by now. (Some ten thousand hashes: not again for every question.)
    fn layout(&self, w: &Work, st: &mut State, held: &Held, now: Instant) {
        let (Some(d), n) = (&w.pool, held.contract().storage.len()) else { return };
        if st.named.is_none_or(|(t, long, was)| was != n && now > t + ms(500) + 10 * long) {
            st.names = d.layout(&|s| Some(held.contract().slot(s))).into_iter().map(|n| (keccak256(&n), n)).collect();
            st.named = Some((now, now.elapsed(), n));
        }
    }

    /// What the side is asked next. None: there is nothing to ask of it now.
    fn next(&self, i: usize, w: &Work, st: &mut State, held: &Held) -> Option<Job> {
        let (now, times, about) = (Instant::now(), &self.times, st.about);
        let gives = self.gives(i, now);
        let (page, keys, old, olds, newest, lag) = {
            let g = self.sides[i].ways.lock().unwrap();
            (g.page, g.keys, g.old, g.olds, g.newest, g.lag)
        };
        let last = held.at().filter(|a| !self.heads.dead(a.number, &a.hash));
        let Some(at) = last.filter(|_| st.laid && !st.stale) else {
            if st.first.is_some_and(|t| now < t + times.first) {
                return None;
            }
            // (the one that was the quickest of late puts it; any other a moment later, if that one does not)
            let quick = |i: usize| self.sides[i].ways.lock().unwrap().quick;
            let quicker = (0..self.sides.len()).filter(|j| quick(*j) < quick(i) && self.rests(*j, now).is_zero()).count();
            if now < st.put + ms(50) * quicker as u32 {
                return None;
            }
            let mut slots = self.always(w, st, held, usize::MAX);
            if !st.laid && st.count {
                let n = if st.wide { CENSUS.1 } else { CENSUS.0 };
                slots.extend((0..n).map(|k| k * 4096 / n).filter_map(|k| self.ground.key(&[(k >> 8) as u8, (k >> 4) as u8 & 15, k as u8 & 15])));
            }
            // (at the very start the table has next to nothing for a moment)
            if slots.len() < 16 || !st.laid && st.count && slots.len() < CENSUS.0 {
                return None;
            }
            (st.first, st.put) = (Some(now), now);
            return Some(Job::Proofs { at: None, last, before: st.stale || st.count, slots, places: Vec::new() });
        };
        let free = |st: &State, p: &Place, long: Duration| st.busy.get(p).is_none_or(|t| now > *t + long);

        // by pages: where nothing is held yet, while somebody gives them. (A block that none has followed yet has no page: that is soon. Nor
        // has the far side the one that follows as soon as it is heard here.)
        let child = self.heads.hash_of(at.number + 1);
        let ripe = self.heads.first_above(at.number).is_some_and(|t| now_ns().saturating_sub(t) >= lag.as_nanos() as u64);
        let newer = self.heads.newest().is_some_and(|n| n.0 > at.number + 1);
        let good = at.number > old && (age(&at) < times.pages || !newer);
        // (where not every block is named, this one's child may never be: a later one is, and it is asked at the parent of that)
        let nameless = child.is_none() && newer && olds == 0 && self.heads.newest().and_then(|n| self.heads.of(n.0)).is_some_and(|b| b.parent.is_some());
        // (whoever gives none waits for a while for one who does; and for longer for one who said "less often", and may be asked again before long)
        let pages = match gives {
            true => child.is_some() || nameless || age(&at) < HEARD,
            false => now < st.put + times.young && self.somebody(now) || now < st.paged + times.leave && self.back(now, times.leave / 2),
        };
        let mut opens = false;
        if pages {
            let bare: Vec<Place> = held.tops().into_iter().filter(|p| free(st, p, times.busy) && held.below(p) == 0).collect();
            if bare.iter().map(|p| each(about, p)).sum::<f64>() >= FEW {
                // (a page that ends inside a place says nothing of it. So one that has more than a page brings is opened first, by a proof)
                let fit: Vec<Place> = bare.into_iter().filter(|p| each(about, p) <= FULL * page as f64).collect();
                opens = gives && fit.is_empty();
                if !opens {
                    st.leaves |= !gives;
                    return match child.filter(|_| gives && ripe) {
                        Some(child) if good => {
                            let spans = spans(&fit, about, page);
                            st.busy.extend(spans.iter().flat_map(|s| &s.places).map(|p| (p.clone(), now)));
                            (st.put, st.paged) = (now, now);
                            Some(Job::Pages { at, child, spans })
                        }
                        // (first a newer block)
                        Some(_) if newer => self.anew(i, w, st, held),
                        None if gives && nameless => self.anew(i, w, st, held),
                        _ => None,
                    };
                }
            }
        }

        if self.dear(i, now) {
            return None;
        }
        // by proofs: a key for each open place, those near the root first. Where many slots are to be expected and none is held, one for each place
        // further down that most likely has one; and where little is open one for each child, for it is not known which of them changed.
        let all = held.wants();
        let mut open: Vec<Place> = all.iter().filter(|p| free(st, p, times.busy)).cloned().collect();
        if open.is_empty() && all.len() <= KEYS.0 * 4 {
            open = all.iter().filter(|p| free(st, p, times.again)).cloned().collect();
        }
        let here = !newest && at.number > old && age(&at) < times.young;
        // (whoever follows the chain without asking anybody lays blocks over the copy that this side has not yet, one after another. It is asked at the newest
        // that it should have: what did not change between the two has the same name in both)
        let early = here && age(&at) < lag;
        let there = if early { At::from(&self.heads.pick(0, lag, now).filter(|b| b.number > old)?) } else { at };
        // (what is asked for shows all that it lies in)
        let shown = |st: &State, q: &Place| st.busy.range(q.clone()..).take_while(|(b, _)| b.starts_with(q)).any(|(_, t)| now <= *t + times.busy);
        let mut slots = match here {
            true if open.first().is_some_and(|p| p.is_empty()) && !st.count => self.always(w, st, held, 16),
            true => Vec::new(),
            false => self.always(w, st, held, usize::MAX),
        };
        let (depth, few, before) = (self.ground.depth(), open.len() <= 8, slots.len());
        // (also where only that is open which changed: of what the coming or going of a position writes the half are ticks, and words of the bitmap)
        if open.iter().rev().take_while(|p| p.len() > depth).any(|p| self.number(st, held, p).is_none()) {
            self.layout(w, st, held, now);
        }
        let (mut places, mut none): (Vec<(Place, Word)>, Vec<Place>) = (Vec::new(), Vec::new());
        let mut had: HashSet<Word> = slots.iter().copied().collect();
        let mut push = |slots: &mut Vec<Word>, n: Word| slots.extend(had.insert(n).then_some(n));
        for p in open {
            if slots.len() >= before + keys {
                break;
            }
            let (mut each, mut further) = (each(about, &p), 0);
            if held.below(&p) > 0 {
                further = few as usize;
            } else {
                // (what pages are to bring is only opened)
                while each > 16.0 * 1.6 && !opens {
                    (each, further) = (each / 16.0, further + 1);
                }
            }
            let (further, mut some) = (further.min(3).min(depth.saturating_sub(p.len())), false);
            for n in 0..1usize << (4 * further) {
                let mut q = p.clone();
                q.extend((0..further).rev().map(|k| (n >> (4 * k)) as u8 & 15));
                if let Some(n) = self.number(st, held, &q) {
                    // (one that is asked for in any case shows this place as well)
                    some = true;
                    push(&mut slots, n);
                }
            }
            if some {
                places.extend(held.named(&p).map(|name| (p, name)));
            } else if p.len() > depth {
                // no key leads there. But what it lies in may be open as well, for something changed since: that is shown by any key that begins so
                let around = held.around(&p);
                match around.iter().find_map(|q| Some((q.clone(), self.number(st, held, q)?))) {
                    Some((q, _)) if shown(st, &q) || places.iter().any(|x| x.0.starts_with(&q)) => {}
                    Some((q, n)) => {
                        let more = if q.is_empty() { self.always(w, st, held, 16) } else { Vec::new() };
                        more.into_iter().chain([n]).for_each(|n| push(&mut slots, n));
                        places.extend(held.named(&q).map(|name| (q, name)));
                    }
                    // (a page of the outermost of these has all of them. One that is asked for already is waited for)
                    None => match around.into_iter().last() {
                        Some(q) if !free(st, &q, times.busy) => {}
                        q => none.push(q.unwrap_or(p)),
                    },
                }
            }
        }
        if !none.is_empty() {
            // whoever gives pages can give one of just that; of the state before the copy's block, where none has followed that one yet: what lies there is known by
            // its name, and changes seldom. Else a key is looked for, and is there some time
            let only = none.len() == all.len();
            none.sort();
            none.dedup();
            let of = match child.filter(|_| ripe) {
                Some(child) => Some((at, child)),
                None if age(&at) >= lag && st.before != at.number => Some((At { number: at.number.saturating_sub(1), hash: [0; 32], heard: at.heard }, at.hash)),
                None => None,
            };
            if let Some((state, child)) = of.filter(|_| gives) {
                if good {
                    st.before = at.number;
                    let spans: Vec<Span> = none.into_iter().take(EACH.0).map(|p| Span { from: bound(&p, 0), upto: bound(&p, 15), most: EACH.1, places: vec![p] }).collect();
                    st.busy.extend(spans.iter().map(|s| (s.places[0].clone(), now)));
                    return Some(Job::Pages { at: state, child, spans });
                }
                if only && newer {
                    return self.anew(i, w, st, held);
                }
            }
            if only {
                // (none of them is waited for whose key nobody looks for any more; but one who gives pages has a while to show them)
                let (since, n) = (*st.stuck.get_or_insert(now), none.len());
                let patience = if none.iter().any(|p| self.ground.seeks(p)) { w.patience } else { Duration::ZERO };
                let patience = if self.somebody(now) { patience.max(times.busy) } else { patience };
                st.end = (now >= since + patience).then_some(End::TooDeep(n));
                return None;
            }
            // (they are found one by one: a question for each would be many)
            if slots.len() - before < KEYS.0 && places.iter().all(|p| p.0.len() > depth) && now < st.put + times.gather {
                return None;
            }
        }
        if places.is_empty() {
            return None;
        }
        st.busy.extend(places.iter().map(|p| (p.0.clone(), now)));
        st.put = now;
        let head = st.head.as_ref().filter(|h| h.0 == there.hash).map(|h| h.1.clone());
        Some(Job::Proofs { at: here.then_some((there, head)), last, before: false, slots, places })
    }

    /// The first question again, for the copy is to stand at a newer block. (If it is another that is to put it, that one hears so.)
    fn anew(&self, i: usize, w: &Work, st: &mut State, held: &Held) -> Option<Job> {
        (st.stale, st.first) = (true, None);
        let job = self.next(i, w, st, held);
        if job.is_none() {
            w.news.notify_all();
        }
        job
    }

    /// The block to ask at, where that is not the one the copy stands at: the newest after it that a far side should have by now; or, if there is
    /// none, that one again. Where pages are wanted (`before`) and given it is the one before the newest: what is after it is asked for at the next.
    /// (For the first question a new one is waited for. Later on it is not, if none was heard: what is open can be asked for at the old one.)
    fn pick(&self, i: usize, last: Option<At>, before: bool, first: bool) -> Option<At> {
        let (lag, olds) = {
            let g = self.sides[i].ways.lock().unwrap();
            (g.lag, g.olds)
        };
        let (above, now) = (last.map_or(0, |a| a.number), Instant::now());
        let comes = first || self.heads.newest().is_some_and(|n| n.0 > above);
        let Some(b) = self.heads.pick(above, lag, if comes { now + HEARD } else { now }) else { return last };
        let pages = before && olds == 0 && self.somebody(now);
        let before = b.number.checked_sub(1).filter(|n| pages && *n > above).and_then(|n| match self.heads.of(n) {
            Some(x) => Some(At::from(&x)),
            // (nobody named that one by itself, but this one's header does)
            None => b.parent.map(|hash| At { number: n, hash, heard: b.heard }),
        });
        Some(before.unwrap_or(At::from(&b)))
    }

    /// The question put: at which block, and what came.
    fn ask(&self, i: usize, far: &mut Far, w: &Work, job: &Job) -> (Option<At>, Result<Got, Miss>) {
        let of = format!("\"0x{}\"", hex(&w.address));
        match job {
            Job::Pages { at, child, spans } => {
                let calls: Vec<(&str, String)> = spans.iter().map(|s| ("debug_storageRangeAt", format!("\"0x{}\",0,{of},\"0x{}\",{}", hex(child), hex(&s.from), s.most))).collect();
                (Some(*at), far.ask(&calls, self.times.ask).map(Got::Pages))
            }
            Job::Proofs { at, last, before, slots, places } => {
                let asks = [Ask { address: w.address, slots: slots.clone() }];
                let newest = self.sides[i].ways.lock().unwrap().newest;
                let (at, head) = match at {
                    Some((at, head)) => (*at, head.as_ref()),
                    None if newest => return (None, self.newest(far, &asks)),
                    None => match self.pick(i, *last, *before, places.is_empty()) {
                        Some(at) => (at, None),
                        None => return (None, Ok(Got::Nothing)),
                    },
                };
                let got = far.prove(&at.hash, head, &asks, &[], self.times.ask).and_then(|(head, mut got, _)| Ok(Got::Proof(at, Some(head), led(got.pop().unwrap()?, slots)?)));
                (Some(at), got)
            }
        }
    }

    /// The same at whichever block is the far side's newest: what it proved says which that is, and that one must be known here.
    fn newest(&self, far: &mut Far, asks: &[Ask]) -> Result<Got, Miss> {
        let which = |roots: &[Word], upto: Option<u64>, until: Instant| self.heads.of_roots(roots, 0, upto, until.min(Instant::now() + HEARD));
        let mut n = far.newest(asks, &[], self.times.ask, &which)?;
        let (number, until) = (n.of.0, Instant::now() + HEARD);
        let at = loop {
            match self.heads.of(number) {
                Some(b) if b.hash == n.of.1 => break At::from(&b),
                Some(_) => return Err(Miss::False("a block that is not the chain's")),
                None if Instant::now() >= until => return Err(Miss::Unheard),
                None => self.heads.wait_news(number.saturating_sub(1), ms(50)),
            }
        };
        // (none: its next block came in the middle of it)
        Ok(Got::Proof(at, n.head, led(n.got.pop().flatten().ok_or(Miss::NoBlock)??, &asks[0].slots)?))
    }

    /// What came of a question.
    fn had(&self, i: usize, st: &mut State, held: &mut Held, job: Job, at: Option<At>, got: Result<Got, Miss>, took: Duration) {
        let (pages, first) = (matches!(job, Job::Pages { .. }), matches!(&job, Job::Proofs { places, .. } if places.is_empty()));
        let asked: Vec<&Place> = match &job {
            Job::Proofs { places, .. } => places.iter().map(|p| &p.0).collect(),
            Job::Pages { spans, .. } => spans.iter().flat_map(|s| &s.places).collect(),
        };
        for p in asked {
            st.busy.remove(p);
        }
        st.told.pages += pages as u64;
        if first {
            st.first = None;
        }
        {
            let mut g = self.sides[i].ways.lock().unwrap();
            g.barren += pages as u32; // (until it is seen to be of use)
            g.quick = match (&got, first) {
                (Ok(_), true) if g.quick.is_zero() => took,
                (Ok(_), true) => (g.quick * 3 + took) / 4,
                (Ok(_), false) => g.quick * 9 / 10,
                (Err(_), _) if pages => g.quick,
                (Err(_), _) => (g.quick * 2).clamp(self.times.first / 3, self.times.first * 2),
            };
        }
        let miss = match (got, &job) {
            (Ok(Got::Proof(at, head, p)), Job::Proofs { slots, places, .. }) => self.proved(i, st, held, (slots, places), at, head, p, took),
            (Ok(Got::Pages(all)), Job::Pages { at, spans, .. }) => self.paged(i, st, held, at, spans, all),
            (Ok(_), _) => None,
            (Err(m), _) => Some(m),
        };
        if let Some(m) = miss {
            self.missed(i, st, m, at, pages);
        }
        {
            // (one that never gave any has none, most likely, whatever it says to that)
            let mut g = self.sides[i].ways.lock().unwrap();
            if g.barren >= if g.gave { FAILS.0 } else { FAILS.0 - 1 } {
                (g.pages, g.barren, g.page, g.most) = (g.pages.max(Instant::now() + FAILS.1), 0, PAGE, PAGE);
            }
        }
        self.done(st, held);
    }

    /// Proofs that came: the nodes are given to the copy, or the newer block is laid over it with them. What is wrong with them, if anything is.
    #[allow(clippy::too_many_arguments)]
    fn proved(&self, i: usize, st: &mut State, held: &mut Held, (slots, places): (&[Word], &[(Place, Word)]), at: At, head: Option<Head>, p: Proved, took: Duration) -> Option<Miss> {
        if self.heads.dead(at.number, &at.hash) {
            return None;
        }
        let (last, root) = (held.at().filter(|a| !self.heads.dead(a.number, &a.hash)), p.account.storage_root);
        if places.is_empty() && !st.laid && st.count {
            slots.iter().for_each(|s| st.census.count(&root, &keccak256(s), &p.nodes));
            st.about = st.census.about().0;
        }
        let read = if last.is_none_or(|l| at.number > l.number) {
            st.head = head.map(|h| (at.hash, h));
            st.told.laid += 1;
            held.lay(at, p.account, &[], &p.nodes)
        } else {
            if last == Some(at) {
                st.head = head.map(|h| (at.hash, h));
            }
            held.give(&p.nodes)
        };
        if read.is_err() {
            return Some(Miss::False("a trie that does not read"));
        }
        // (the newest there is, if it is the same again)
        if last.is_none_or(|l| at.number >= l.number) {
            (st.laid, st.stale) = (true, false);
        }
        let mut g = self.sides[i].ways.lock().unwrap();
        (g.fails, g.olds, g.vain, g.lag) = (0, 0, 0, (g.lag * 9 / 10).max(self.times.lag));
        let took = took.as_secs_f64().max(0.02);
        if slots.len() * 3 > g.keys * 2 || took > 2.0 * LONG {
            g.keys = ((slots.len() as f64 * LONG / took) as usize).clamp(g.keys / 2, g.keys * 2).clamp(KEYS.0, KEYS.2);
        }
        drop(g);
        self.sides[i].manners.lock().unwrap().answers(For::Whole, Instant::now());
        None
    }

    /// Pages that came, set against the root.
    fn paged(&self, i: usize, st: &mut State, held: &mut Held, at: &At, spans: &[Span], all: Vec<Result<String, Miss>>) -> Option<Miss> {
        let (mut miss, mut good, mut late, same) = (None, false, false, held.at() == Some(*at));
        for (s, got) in spans.iter().zip(all) {
            // (what it was asked for may be closed by now, or lie in something larger that is open since)
            late |= !s.places.iter().any(|p| held.named(p).is_some() && held.around(p).is_empty());
            match got.and_then(|text| page(&text, &s.from, s.most)) {
                Ok((slots, next)) => {
                    let (proved, other) = held.fill(&s.from, next.as_ref(), &slots, same);
                    st.told.by_pages += proved;
                    if same && other > 0 {
                        miss = Some(Miss::False("a page that is not what the root says"));
                    }
                    good |= proved + other > 0;
                    // (it ended inside its first place: there are more slots than the first keys told, and such places are to be opened first)
                    if next.is_some() && proved + other == 0 && s.most >= KEYS.0 {
                        st.about = st.about.max(slots.len() as f64 * 16f64.powi(s.places[0].len() as i32));
                    }
                    // (fewer than were asked for, and there are more: it gives no more in one)
                    if next.is_some() && slots.len() < s.most {
                        let mut g = self.sides[i].ways.lock().unwrap();
                        g.most = slots.len().max(KEYS.0);
                        g.page = g.page.min(g.most);
                    }
                }
                Err(m) => miss = miss.filter(|x| matches!(x, Miss::False(_))).or(Some(m)),
            }
        }
        if good {
            // (what was too much for once need not be so the next time)
            let mut g = self.sides[i].ways.lock().unwrap();
            (g.barren, g.gave, g.fails, g.vain, g.page) = (0, true, 0, 0, (g.page * 2).min(g.most));
        } else if late && miss.is_none() {
            // (that it was of no use says nothing of who gave it)
            let mut g = self.sides[i].ways.lock().unwrap();
            g.barren = g.barren.saturating_sub(1);
        }
        self.sides[i].manners.lock().unwrap().answers(For::Whole, Instant::now());
        miss
    }

    /// Why a question came to nothing, and what that means for the next one to this side.
    fn missed(&self, i: usize, st: &mut State, m: Miss, at: Option<At>, pages: bool) {
        let (side, now) = (&self.sides[i], Instant::now());
        st.told.failed += 1;
        st.told.why = format!("{}: {}{}", side.name, if pages { "a page: " } else { "" }, m.to_string().split_whitespace().collect::<Vec<_>>().join(" "));
        let mut g = side.ways.lock().unwrap();
        g.vain += 1;
        let young = at.is_some_and(|a| age(&a) < self.times.young + self.times.lag);
        match &m {
            Miss::Slower => {
                let mut manners = side.manners.lock().unwrap();
                manners.less_often(For::Whole, now, false);
                g.knows |= pages;
                match pages {
                    // (that is about how often it is asked, and not about pages; unless it says so of one after the longest rest as well)
                    true if manners.rest[For::Whole as usize].is_none_or(|r| r.1 < REST.1) => g.barren = g.barren.saturating_sub(1),
                    true => {}
                    false => g.keys = (g.keys / 2).max(KEYS.0),
                }
            }
            Miss::Refused(words) | Miss::Broken(words) if pages && unknown(words) => g.pages = now + HOUR,
            Miss::False(_) if pages => g.pages = now + HOUR,
            // (that it has not the state, or an error that is only that: a newer block is better. Else it is asked for less at once)
            Miss::TooOld | Miss::Refused(_) if pages => {
                g.page = (g.page / 2).max(KEYS.1).min(g.most);
                g.after = now + self.times.rest.0;
                if g.gave || at.is_some_and(|a| age(&a) > HEARD) {
                    (st.stale, st.first) = (true, None);
                }
            }
            // (one that is behind is asked later from now on: its pages may be as good as anybody's. Unless that is as late as it can be already)
            Miss::NoBlock if pages && g.lag < BEHIND => {
                g.barren = g.barren.saturating_sub(1);
                g.lag = (g.lag * 2).clamp(LOOKS, BEHIND);
                g.after = now + g.lag;
            }
            Miss::NoBlock => {
                g.lag = (g.lag * 2).clamp(LOOKS, BEHIND);
                g.after = now + g.alone(self.times.rest, FREE).max(if pages { g.lag } else { ms(100) });
            }
            // (a newer block is better, and is asked at soon; unless it says so of any)
            Miss::TooOld => {
                g.old = g.old.max(at.map_or(0, |a| a.number));
                g.olds += young as u32;
                g.newest |= g.olds >= 2;
                g.after = now + g.alone(self.times.rest, FREE);
            }
            _ => {
                g.after = now + g.alone(self.times.rest, 0);
                if matches!(m, Miss::Silent | Miss::Slow) {
                    match pages {
                        true => g.page = (g.page / 2).max(KEYS.1).min(g.most),
                        false => g.keys = (g.keys / 2).max(KEYS.0),
                    }
                }
            }
        }
    }

    /// Whether that was the last: all is there, or the contract is too large.
    fn done(&self, st: &mut State, held: &Held) {
        let Some(at) = held.at().filter(|_| st.laid) else { return };
        // (what is proved, and at least one more for each place that is open. It is counted only if it may matter)
        let (tops, most) = (held.tops(), self.most);
        let mut seen = held.contract().storage.len() + tops.len();
        if seen > most {
            seen -= tops.iter().map(|p| held.below(p)).sum::<usize>();
        }
        let (about, least, upto) = if st.count { st.census.about() } else { (0.0, 0.0, 0.0) };
        if seen > most || least > most as f64 {
            st.end = Some(End::TooLarge(about.max(seen as f64) as u64));
        } else if self.heads.dead(at.number, &at.hash) {
            // (it is asked at a block of the chain as it is now)
            if !st.stale {
                (st.stale, st.first) = (true, None);
            }
        } else if tops.is_empty() {
            st.end = Some(End::Whole);
        } else if upto > most as f64 && st.count && !st.wide {
            // (it may be too large: more keys say so before much is fetched)
            (st.wide, st.laid, st.first) = (true, false, None);
        }
    }
}

/// About how many slots lie below a place, of so many in all.
fn each(about: f64, place: &[u8]) -> f64 {
    about / 16f64.powi(place.len() as i32)
}

/// What was proved, if it leads to each of the slots that were asked for. An answer that leaves some out is no answer: it would pass for one in which there is
/// nothing to see, of the first keys, by which the slots are counted, or of a newer block.
fn led(p: Proved, slots: &[Word]) -> Result<Proved, Miss> {
    p.words(slots).map(|_| p)
}

/// The pages to ask for in one request: for each as many places, one after the other, as have a page's slots between them ([`FULL`] of it).
fn spans(bare: &[Place], about: f64, page: usize) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    for p in bare {
        let (from, upto, full) = (bound(p, 0), bound(p, 15), out.len() == PAGES);
        match out.last_mut().filter(|s| about * share(&s.from, &upto) <= FULL * page as f64) {
            Some(s) => {
                s.upto = upto;
                s.places.push(p.clone());
            }
            None if full => break,
            None => out.push(Span { from, upto, most: page, places: vec![p.clone()] }),
        }
    }
    out
}

/// Answers are of some megabytes here, and slots small. A large piece of memory is to come from the machine and to go back to it, always: by its own
/// rule the C library puts the later ones between the small ones that stay, and keeps their places (45 MB after 40,000 slots by proofs).
fn apart() {
    // SAFETY: it sets a number of the allocator's
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 128 << 10)
    };
}

/// Memory that nothing holds any more goes back to the machine, as far as it lies in whole pages between the slots that stay.
fn give_back() {
    // SAFETY: it touches only what is free
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::malloc_trim(0)
    };
}

/// The times of the tests: their servers answer at once.
#[cfg(test)]
const FAST: Times = Times { ask: ms(4000), first: ms(400), lag: ms(0), young: ms(400), pages: ms(600), busy: ms(1500), again: ms(300), leave: ms(4000), late: ms(2000), rest: (ms(20), ms(200)), gather: ms(30) };

/// One that is as quick as that, for the tests of whoever has contracts taken.
#[cfg(test)]
pub(crate) fn quick(heads: Arc<Heads>, sides: Vec<(String, Arc<Mutex<Manners>>)>, most: usize) -> Arc<Taker> {
    Arc::new(Taker::with(heads, sides, most, true, FAST, 4).unwrap())
}

/// Two numbers from this one on whose slots' keys have the first eight nibbles in common: for a place so deep no key is found while a test lasts. (Neither is the
/// first of all whose key begins with the same four: that is the one which the table of a test has. Whoever is asked for one of two small slots shows both.)
#[cfg(test)]
pub(crate) fn alike(from: u64) -> (u64, u64) {
    let (mut first, mut seen): (HashSet<Word>, BTreeMap<Word, u64>) = Default::default();
    let begin = |k: &Word, bytes: usize| std::array::from_fn(|i| if i < bytes { k[i] } else { 0 });
    let twice = |n: u64| {
        let k = keccak256(&word(&n.to_be_bytes()));
        if first.insert(begin(&k, 2)) { None } else { seen.insert(begin(&k, 4), n).map(|m| (m, n)) }
    };
    (from.max(1)..).find_map(twice).unwrap()
}

/// What this process holds of the machine's memory, in bytes.
fn resident() -> u64 {
    let pages = std::fs::read_to_string("/proc/self/statm").ok().and_then(|s| s.split(' ').nth(1)?.parse::<u64>().ok());
    pages.unwrap_or(0) * 4096
}

const VALUED: [&str; 8] = ["--chain", "--contract", "--far", "--feed", "--whole-most", "--patience", "--again", "--seconds"];
const SWITCHES: [&str; 1] = ["--no-pages"];

/// `evm-shard whole`: contracts taken whole, to see what that costs and whether it comes to an end.
pub fn run(a: &Args) {
    let usage = "whole --chain arbitrum|robinhood|base|optimism|unichain|ink|world --contract 0xADDRESS[=v3-A-B-FEE] [--contract ..] [--far URL ..] [--feed URL ..] [--whole-most 300000] [--no-pages] [--patience 300] [--again 0] [--seconds 600]";
    a.known(&VALUED, &SWITCHES).unwrap_or_else(|e| crate::die(&format!("whole: {e}: {usage}")));
    crate::run::stop_on_signals();
    let (feed, op) = (a.get("--chain").and_then(nitro::chain_of), a.get("--chain").and_then(gossip::chain_of));
    let heads = Arc::new(Heads::default());
    let (name, id, rpc) = match (&feed, &op) {
        (Some(c), _) => (c.name, c.id, c.rpc),
        (_, Some(c)) => (c.name, c.id, c.rpc),
        _ => crate::die(usage),
    };
    let given = a.all("--contract");
    if given.is_empty() {
        crate::die(usage);
    }
    let contracts: Vec<(Address, Option<Def>)> = given
        .iter()
        .map(|c| {
            let address = unhex(c.split('=').next().unwrap()).unwrap_or_else(|| crate::die(&format!("--contract {c}: not 0xADDRESS[=v3-A-B-FEE]")));
            (address, Def::of_line(c, &[0; 20], &Default::default(), &|_| None).inspect(Def::by_name))
        })
        .collect();
    let fars: Vec<String> = Some(a.all("--far")).filter(|f| !f.is_empty()).unwrap_or(vec![rpc]).iter().map(|f| f.to_string()).collect();
    match (&feed, &op) {
        (Some(c), _) => {
            let urls: Vec<String> = Some(a.all("--feed")).filter(|f| !f.is_empty()).unwrap_or(c.feeds.to_vec()).iter().map(|s| s.to_string()).collect();
            nitro::listen(c, &urls, Some(c.archive.to_string()), &heads, &STOP);
        }
        (_, Some(c)) => drop(gossip::listen(c.clone(), 8, heads.clone(), None, &STOP)),
        _ => {}
    }
    println!("{name} (chain {id}): {} JSON-RPCs asked, blocks as they are signed", fars.len());
    let sides = fars.iter().map(|f| (f.clone(), Arc::new(Mutex::new(Manners::new(PURSE.0))))).collect();
    let taker = Taker::new(heads.clone(), sides, a.num("--whole-most", 300_000) as usize, !a.has("--no-pages")).unwrap_or_else(|e| crate::die(&e));
    let (t0, until) = (Instant::now(), Instant::now() + Duration::from_secs(a.num("--seconds", 600)));
    while heads.since(0).len() < 2 {
        // (a feed says one at once; of peers one is to be found that has room)
        if STOP.load(Relaxed) || t0.elapsed() > Duration::from_secs(if op.is_some() { 300 } else { 30 }) {
            crate::die("no block was heard");
        }
        std::thread::sleep(ms(20));
    }
    println!("blocks are heard {:.1} s after the start", t0.elapsed().as_secs_f64());
    let (patience, again, before) = (Duration::from_secs(a.num("--patience", 300)), a.num("--again", 0), resident());
    std::thread::scope(|s| {
        for (address, pool) in contracts {
            let (taker, told) = (taker.clone(), Arc::new(Mutex::new(Told::default())));
            let look = told.clone();
            let over = Arc::new(AtomicBool::new(false));
            let is = over.clone();
            s.spawn(move || {
                while !is.load(Relaxed) {
                    std::thread::sleep(Duration::from_secs(1));
                    let t = look.lock().unwrap().clone();
                    if t.end.is_none() && t.requests > 0 {
                        println!("  0x{} {:.1} s: {} slots held of about {:.0}, {} places open, at block {}; {} requests, {}, {:.0} million hashes{}", short(&address), t.took.as_secs_f64(), t.slots, t.about, t.open, t.block, t.requests, size(t.bytes), t.hashes as f64 / 1e6, if t.why.is_empty() { String::new() } else { format!("; {} came to nothing, the last: {}", t.failed, t.why) });
                    }
                }
            });
            s.spawn(move || {
                let copy = Arc::new(Mutex::new(Held::new(address)));
                for round in 0.. {
                    let end = taker.take(&copy, pool.clone(), patience, &|_: &Held, _: &Told| STOP.load(Relaxed) || Instant::now() >= until, &told);
                    let (t, mut held) = (told.lock().unwrap().clone(), copy.lock().unwrap());
                    let root = held.root();
                    let by = match (t.by_pages, round) {
                        (0, 0) => "all of them by proofs".to_string(),
                        (0, _) => "what changed since by proofs".to_string(),
                        (n, _) => format!("{n} of them proved by {} requests for pages", t.pages),
                    };
                    println!(
                        "0x{} {end:?} at block {}: {} slots, {by}; root 0x{} {}; {:.1} s, {} requests of {} calls, {} received, {} blocks laid, {} questions came to nothing{}",
                        hex(&address), t.block, t.slots, hex(&root), if root == held.contract().account.storage_root { "is the account's" } else { "of what is held is not the account's" }, t.took.as_secs_f64(), t.requests, t.calls, size(t.bytes), t.laid, t.failed,
                        if t.why.is_empty() { String::new() } else { format!(" (the last: {})", t.why) }
                    );
                    if round == 0 {
                        let (hashes, spent) = taker.ground.told();
                        println!("  {}\n  slot 0 is {}; {} million hashes in {:.1} s of one thread; the process holds {} ({} before)", t.json(), held.slot(&word(&[0])).map_or("not known".into(), |v| format!("0x{}", hex(&v))), hashes / 1_000_000, spent.as_secs_f64(), size(resident()), size(before));
                    }
                    if again == 0 || !matches!(end, End::Whole | End::TooDeep(_)) || Instant::now() + Duration::from_secs(again) > until || STOP.load(Relaxed) {
                        break;
                    }
                    drop(held);
                    std::thread::sleep(Duration::from_secs(again));
                }
                over.store(true, Relaxed);
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::far::testing::{serve, Chain, Leaf, World};
    use crate::heads::Said;
    use shard_state::Account;

    const A: Address = [0xaa; 20];
    /// (Some of these look for numbers with what a machine has left over, which may be little: with 60 seconds eight of them failed on one that was busy.)
    const LONG: Duration = Duration::from_secs(300);

    fn number(n: u64) -> Word {
        word(&n.to_be_bytes())
    }

    /// A take goes on for so long from now on.
    fn within(long: Duration) -> impl Fn(&Held, &Told) -> bool {
        let until = Instant::now() + long;
        move |_, _| Instant::now() >= until
    }

    /// A contract of so many slots, small values and large ones.
    fn contract(n: u64) -> (Account, BTreeMap<Word, Word>, Vec<u8>) {
        let value = |i: u64| if i % 3 == 0 { keccak256(&number(i)) } else { number(i + 1) };
        (Account { nonce: 1, ..Account::default() }, (0..n).map(|i| (number(i * 7), value(i))).collect(), Vec::new())
    }

    fn world(n: u64) -> World {
        World { contracts: [(A, contract(n)), ([1; 20], contract(2))].into(), ..World::default() }
    }

    /// A chain of two blocks with the same state, and the taker of it by so many far sides (each a chain of its own, of the same blocks).
    struct Trial {
        chains: Vec<Arc<Mutex<Chain>>>,
        heads: Arc<Heads>,
        taker: Arc<Taker>,
        told: Mutex<Told>,
    }

    impl Trial {
        fn new(w: &World, sides: Vec<Chain>, most: usize) -> Trial {
            let chains: Vec<Arc<Mutex<Chain>>> = sides.into_iter().map(|c| Arc::new(Mutex::new(c))).collect();
            let heads = Arc::new(Heads::default());
            let sides = chains.iter().map(|c| (serve(c.clone()), Arc::new(Mutex::new(Manners::new(PURSE.0 * 25.0))))).collect();
            let t = Trial { taker: quick(heads.clone(), sides, most), chains, heads, told: Mutex::default() };
            (t.block(w), t.block(w));
            t
        }

        /// One more block: at every far side, and heard here.
        fn block(&self, w: &World) {
            for c in &self.chains {
                c.lock().unwrap().add(w.clone());
            }
            self.heads.say(self.chains[0].lock().unwrap().said().pop().unwrap());
        }

        /// Goes on with a copy (a new one: from nothing).
        fn take(&self, held: Held, patience: u64, long: Duration) -> (Held, End) {
            let held = Arc::new(Mutex::new(held));
            let end = self.taker.take(&held, None, ms(patience), &within(long), &self.told);
            let had = std::mem::replace(&mut *held.lock().unwrap(), Held::new(A));
            (had, end)
        }

        fn told(&self) -> Told {
            self.told.lock().unwrap().clone()
        }

        /// Block after block of that state while something is done.
        fn blocks<T>(&self, w: &World, f: impl FnOnce() -> T) -> T {
            self.meanwhile(|| self.block(w), f)
        }

        /// The first again and again while the second is done.
        fn meanwhile<T>(&self, again: impl Fn() + Sync, f: impl FnOnce() -> T) -> T {
            let over = AtomicBool::new(false);
            std::thread::scope(|s| {
                let _ends = Ends(&over);
                s.spawn(|| {
                    for n in (0..).take_while(|_| !over.load(Relaxed)) {
                        again();
                        std::thread::sleep(pause(50, n));
                    }
                });
                let out = f();
                over.store(true, Relaxed);
                out
            })
        }

        /// How many questions of a kind a far side had since this was last asked.
        fn asked(&self, i: usize, what: &str) -> usize {
            let mut c = self.chains[i].lock().unwrap();
            let n = c.asked.iter().filter(|q| q.starts_with(what)).count();
            c.asked.retain(|q| !q.starts_with(what));
            n
        }
    }

    /// How long it is to the next block after so many, where they come while something is done: `first` milliseconds, and longer and longer. So whoever has little of
    /// the machine catches up with them, and what the chain keeps (all that there is after each of its blocks) does not fill the memory.
    fn pause(first: u64, n: u64) -> Duration {
        ms(first + n * n / 50)
    }

    /// Says that it is over when a test ends, be it because something was not as it should be: nobody makes blocks for ever then.
    struct Ends<'a>(&'a AtomicBool);

    impl Drop for Ends<'_> {
        fn drop(&mut self) {
            self.0.store(true, Relaxed);
        }
    }

    /// Every slot is what the contract has at the block that the copy stands at.
    fn right(t: &Trial, held: &mut Held, a: &Address) {
        let c = t.chains[0].lock().unwrap();
        let of = c.blocks.iter().find(|b| Some((b.0, b.1)) == held.at().map(|a| (a.number, a.hash))).expect("a block of the chain");
        let slots = &of.2.contracts[a].1;
        assert_eq!((held.contract().storage.len(), held.root()), (slots.values().filter(|v| **v != [0; 32]).count(), of.2.storage(a).root()));
        assert_eq!(held.root(), held.contract().account.storage_root);
        assert!(slots.iter().all(|(k, v)| held.slot(k) == Some(*v)) && held.slot(&number(1)) == Some([0; 32]));
    }

    /// What is told of a copy at any moment: each slot is what the contract has at the block that the copy stands at, or not known. How many are not.
    fn known(t: &Trial, held: &Held, a: &Address) -> usize {
        let Some(at) = held.at() else { return usize::MAX };
        let c = t.chains[0].lock().unwrap();
        let slots = &c.blocks.iter().find(|b| b.1 == at.hash).expect("a block of the chain").2.contracts[a].1;
        let others = (0..50).map(|n| (number(n * 7 + 1), [0; 32]));
        let mut not = 0;
        for (k, v) in slots.iter().map(|(k, v)| (*k, *v)).chain(others) {
            match held.slot(&k) {
                Some(is) => assert_eq!(is, v, "slot {} at block {}", hex(&k), at.number),
                None => not += 1,
            }
        }
        not
    }

    fn plain() -> Chain {
        Chain::default()
    }

    fn paged(change: fn(&mut Vec<Leaf>)) -> Chain {
        Chain { ranges: Some(change), ..Chain::default() }
    }

    #[test]
    fn a_contract_is_taken_by_pages_where_somebody_gives_them() {
        let w = world(2600);
        let t = Trial::new(&w, vec![plain(), paged(|_| {}), plain()], 10_000);
        let (mut held, end) = t.take(Held::new(A), 0, LONG);
        assert_eq!(end, End::Whole, "{:?}", t.told());
        right(&t, &mut held, &A);
        let told = t.told();
        assert!(told.by_pages > 2300 && told.requests < 25 && (2000.0..3400.0).contains(&told.about), "{told:?}");
        // who does not know the method is asked for it once (that may be two pages), and not again by the takes that follow
        for _ in 0..3 {
            assert_eq!(t.take(Held::new(A), 0, LONG).1, End::Whole);
        }
        assert!([0, 2].iter().all(|i| t.asked(*i, "debug_") <= 2) && t.asked(1, "debug_") >= 4);
        assert!(told.json().contains("\"is\":\"whole\"") && shard_base::json::valid(told.json().as_bytes()), "{}", told.json());
    }

    /// One that gives pages and is to be asked less often is waited for, if that is not long: by proofs the same would be ten to thirty times the bytes.
    #[test]
    fn one_who_gives_pages_and_rests_for_a_while_is_waited_for() {
        let w = world(2600);
        let after = |rest: Duration| {
            let t = Trial::new(&w, vec![paged(|_| {}), plain()], 10_000);
            t.taker.sides[0].manners.lock().unwrap().rest[For::Whole as usize] = Some((Instant::now() + rest, rest));
            let (mut held, end) = t.blocks(&w, || t.take(Held::new(A), 60_000, LONG));
            assert_eq!(end, End::Whole, "{:?}", t.told());
            right(&t, &mut held, &A);
            t.told()
        };
        assert_eq!(after(HOUR).by_pages, 0);
        // (on a machine that has much else to do its page may take so long that it is not waited for: then that is tried again)
        let mut told = Vec::new();
        while !told.last().is_some_and(|t: &Told| t.by_pages > 2300 && t.took > ms(450)) {
            assert!(told.len() < 5, "{told:?}");
            told.push(after(ms(900)));
        }
    }

    /// One who sends what proofs have in common once for each of them is asked for proofs only while nobody can be who packs that away.
    #[test]
    fn one_who_does_not_pack_his_answers_is_asked_when_nobody_else_can_be() {
        let (w, packing) = (world(1500), || Chain { packs: true, ..plain() });
        // each alone, to see what he needs
        let [one, other] = [packing(), plain()].map(|side| {
            let t = Trial::new(&w, vec![side], 10_000);
            assert_eq!(t.take(Held::new(A), 60_000, LONG).1, End::Whole, "{:?}", t.told());
            let again = t.taker.sides[0].ways.lock().unwrap().again;
            again.expect("enough was asked for in one")
        });
        assert!(one < PACKS / 2.0 && other > 0.99, "{one} {other}");
        // both, of whom that is known: the first question may go to either. And the same while the one that packs is to be left alone for an hour
        for rest in [None, Some(HOUR)] {
            let t = Trial::new(&w, vec![packing(), plain()], 10_000);
            t.taker.sides.iter().zip([one, other]).for_each(|(s, share)| s.ways.lock().unwrap().again = Some(share));
            t.taker.sides[0].manners.lock().unwrap().rest[For::Whole as usize] = rest.map(|r| (Instant::now() + r, r));
            let (mut held, end) = t.take(Held::new(A), 60_000, LONG);
            assert_eq!(end, End::Whole, "{:?}", t.told());
            right(&t, &mut held, &A);
            let asked = [0, 1].map(|i| t.asked(i, "eth_getProof"));
            assert!(if rest.is_none() { asked[1] <= 3 && asked[0] > asked[1] } else { asked[0] == 0 }, "{asked:?}: {:?}", t.told());
        }
        // whoever packs as well, or is not known not to, is asked like the other; and so is one who does not if nobody does, or who does gives nothing now
        let t = Trial::new(&world(1), vec![plain(), plain()], 10);
        let dear = |again: [Option<f64>; 2], vain: u32, rest: Duration| {
            for (s, share) in t.taker.sides.iter().zip(again) {
                let mut g = s.ways.lock().unwrap();
                (g.again, g.vain) = (share, vain);
            }
            t.taker.sides[0].manners.lock().unwrap().rest[For::Whole as usize] = Some((Instant::now() + rest, rest));
            [0, 1].map(|i| t.taker.dear(i, Instant::now()))
        };
        let (none, two) = (Duration::ZERO, [Some(0.1), Some(0.5)]);
        assert_eq!(dear(two, 0, none), [false, true]);
        for (again, vain, rest) in [([None, Some(0.5)], 0, none), ([Some(0.1), None], 0, none), ([Some(0.1), Some(0.2)], 0, none), ([Some(0.5), Some(1.0)], 0, none), (two, FAILS.0, none), (two, 0, HOUR)] {
            assert_eq!(dear(again, vain, rest), [false, false], "{again:?} {vain} {rest:?}");
        }
        assert_eq!(dear(two, FAILS.0 - 1, ms(500)), [false, true], "that is soon");
    }

    /// Whatever comes into the purse the forecast has a use for: the takes would wait for as long as it lacks something.
    #[test]
    fn a_forecast_that_wants_all_that_a_far_side_bears_leaves_a_quarter_of_it_to_the_takes() {
        let mut w = world(2600);
        let t = Trial::new(&w, vec![paged(|_| {})], 10_000);
        let side = &t.taker.sides[0];
        *side.manners.lock().unwrap() = Manners::new(PURSE.0);
        let hungry = |w: &World| {
            t.block(w);
            let mut m = side.manners.lock().unwrap();
            let has = m.purse.has(Instant::now());
            m.purse.have -= has.max(0.0);
        };
        hungry(&w);
        let (held, end) = t.meanwhile(|| hungry(&w), || t.take(Held::new(A), 60_000, LONG));
        assert_eq!(end, End::Whole, "{:?}", t.told());
        // and so it is with the few questions of a walk
        w.contracts.get_mut(&A).unwrap().1.insert(number(7), number(99));
        t.block(&w);
        let (mut held, end) = t.meanwhile(|| hungry(&w), || t.take(held, 60_000, LONG));
        assert!(end == End::Whole && t.told().requests < 10, "{:?}", t.told());
        right(&t, &mut held, &A);
        // the next question goes when the last is paid for; at once if enough is left
        let now = Instant::now();
        let rests = |have: f64, paid: Duration| {
            side.manners.lock().unwrap().purse.have = have;
            let mut g = side.ways.lock().unwrap();
            (g.after, g.paid) = (now, now + paid);
            drop(g);
            t.taker.rests(0, now)
        };
        assert_eq!([rests(-20.0, LONG), rests(-20.0, ms(30)), rests(-20.0, Duration::ZERO), rests(PURSE.0, LONG)], [ms(100), ms(30), Duration::ZERO, Duration::ZERO]);
    }

    #[test]
    fn a_take_that_asked_nobody_says_why() {
        let t = Trial::new(&world(2600), vec![paged(|_| {}), plain()], 10_000);
        let rest = |i: usize, long: Duration| t.taker.sides[i].manners.lock().unwrap().rest[For::Views as usize] = Some((Instant::now() + long, long));
        (rest(0, LONG), rest(1, LONG));
        let (_, end) = t.take(Held::new(A), 0, ms(50));
        assert!(end == End::Stopped && t.told().requests == 0 && t.told().why.starts_with("nobody was asked, for all are left alone: ") && t.told().why.matches(" for ").count() == 3, "{:?}", t.told());
        // much lacks, and one who gives pages may be asked again soon: the other leaves it to him
        let held = Arc::new(Mutex::new(Held::new(A)));
        (rest(0, Duration::ZERO), rest(1, Duration::ZERO));
        t.taker.take(&held, None, LONG, &|_, told| told.requests > 0, &t.told);
        (t.taker.sides[0].ways.lock().unwrap().gave, t.taker.sides[1].ways.lock().unwrap().pages) = (true, Instant::now() + HOUR);
        rest(0, FAST.leave / 2);
        let w = t.taker.begins(&held, None, LONG);
        let (held, mut st) = (held.lock().unwrap(), w.state.lock().unwrap());
        (st.laid, st.count, st.about) = (true, false, 2600.0);
        assert!(t.taker.next(1, &w, &mut st, &held).is_none() && st.leaves);
        assert!(t.taker.idle(true).starts_with("nobody was asked, for much lacks, and who gives pages may be asked again soon; left alone: "), "{}", t.taker.idle(true));
    }

    /// One never gave a page and failed, or says "less often" after its rest again, or has said nothing for long: it may be one that never gives anything.
    #[test]
    fn who_gives_none_waits_for_one_who_did_and_for_one_who_may_through_its_first_rest() {
        let t = Trial::new(&world(1), vec![plain()], 10);
        // (`knows`: it said "less often" to a page)
        let waits = |(gave, knows, fails, lag, rest, asked): (bool, bool, u32, Duration, Duration, Option<Duration>)| {
            let (now, side) = (Instant::now(), &t.taker.sides[0]);
            {
                let mut g = side.ways.lock().unwrap();
                (g.gave, g.knows, g.fails, g.lag, g.asked) = (gave, knows, fails, lag, asked.map(|d| now - d));
                side.manners.lock().unwrap().rest[For::Whole as usize] = Some((now + rest, rest));
            }
            t.taker.back(now, REST.0 * 2)
        };
        let (none, y, n) = (Duration::ZERO, true, false);
        for yes in [(n, n, 0, none, none, None), (n, n, 0, none, REST.0, None), (n, y, 0, none, REST.0 * 2, None), (n, n, 0, none, none, Some(ms(1))), (y, n, 2, BEHIND, REST.0 * 2, None)] {
            assert!(waits(yes), "{yes:?}");
        }
        for no in [(n, n, 1, none, none, None), (n, y, 1, none, none, None), (n, n, 0, BEHIND, none, None), (n, n, 0, none, REST.0 * 2, None), (n, n, 0, none, none, Some(LONG)), (y, n, 0, none, none, Some(LONG)), (y, y, 0, none, REST.0 * 4, None)] {
            assert!(!waits(no), "{no:?}");
        }
    }

    /// "Less often", and that it has not the block yet, is about when one is asked and not about what; unless it says so whenever it is asked.
    #[test]
    fn one_that_was_asked_for_a_page_too_soon_is_asked_for_pages_again() {
        let t = Trial::new(&world(1), vec![plain()], 10);
        let (held, side, at) = (Arc::new(Mutex::new(Held::new(A))), &t.taker.sides[0], At::from(&t.heads.of(100).unwrap()));
        let w = t.taker.begins(&held, None, LONG);
        // how many times in a row until it is not asked for any more
        let times = |miss: Miss, gave: bool| {
            let mut g = side.ways.lock().unwrap();
            (g.pages, g.barren, g.gave, g.lag) = (Instant::now(), 0, gave, TIMES.lag);
            drop(g);
            (1..20).find(|_| {
                let job = Job::Pages { at, child: [0; 32], spans: Vec::new() };
                t.taker.had(0, &mut w.state.lock().unwrap(), &mut held.lock().unwrap(), job, Some(at), Err(miss.clone()), ms(1));
                // (its rest is over)
                side.manners.lock().unwrap().rest.iter_mut().flatten().for_each(|r| r.0 = Instant::now());
                !t.taker.gives(0, Instant::now())
            })
        };
        assert_eq!([times(Miss::Silent, false), times(Miss::Silent, true), times(Miss::Slower, false), times(Miss::NoBlock, false)], [Some(2), Some(3), Some(5), Some(7)]);
    }

    /// While a page travels somebody else may show what it was asked for, or a newer block is laid over that.
    #[test]
    fn a_page_that_comes_too_late_to_be_of_use_is_not_held_against_who_gave_it() {
        let t = Trial::new(&world(300), vec![paged(|_| {})], 10_000);
        let (held, _) = t.take(Held::new(A), 60_000, LONG);
        let (at, held) = (held.at().unwrap(), Arc::new(Mutex::new(held)));
        let w = t.taker.begins(&held, None, LONG);
        for _ in 0..5 {
            // (nothing is open there)
            let p: Place = vec![3, 3];
            let job = Job::Pages { at, child: [0; 32], spans: vec![Span { from: bound(&p, 0), upto: bound(&p, 15), most: 16, places: vec![p] }] };
            let got = Got::Pages(vec![Ok("{\"storage\":{},\"nextKey\":null}".into())]);
            t.taker.had(0, &mut w.state.lock().unwrap(), &mut held.lock().unwrap(), job, Some(at), Ok(got), ms(1));
        }
        assert!(t.taker.gives(0, Instant::now()));
    }

    /// What was too much for one page need not be too much for ever; and of a place that has more slots than a page brings none says anything.
    #[test]
    fn a_page_grows_again_and_a_place_that_has_more_than_one_is_opened_first() {
        let t = Trial::new(&world(2600), vec![paged(|_| {})], 10_000);
        let side = &t.taker.sides[0];
        side.ways.lock().unwrap().page = 500;
        assert_eq!(t.take(Held::new(A), 0, LONG).1, End::Whole);
        assert!(side.ways.lock().unwrap().page > 500);
        // of another copy the first keys alone are here: they show 16 places each of 16, and further down
        let held = Arc::new(Mutex::new(Held::new(A)));
        t.block(&world(2600));
        t.taker.take(&held, None, LONG, &|_, told| told.requests > 0, &t.told);
        let w = t.taker.begins(&held, None, LONG);
        let (mut held, mut st) = (held.lock().unwrap(), w.state.lock().unwrap());
        (st.laid, st.count) = (true, false);
        let next = |st: &mut State, about: f64, page: usize| {
            (st.about, side.ways.lock().unwrap().page) = (about, page);
            st.busy.clear();
            match t.taker.next(0, &w, st, &held).unwrap() {
                Job::Pages { spans, .. } => (spans.len(), 0),
                Job::Proofs { places, .. } => (0, places.len()),
            }
        };
        assert_eq!(next(&mut st, 105_000.0, PAGE), (PAGES, 0));
        // (as many slots as this, and a page would end inside each place: so each is shown by a key. By proofs alone it would be 16 for each, or more)
        let (pages, places) = next(&mut st, 1e8, KEYS.1);
        assert!(pages == 0 && places > 100, "{places}");
        // a page did end inside its place: there are more slots than was thought
        let (p, at) = (held.tops()[0].clone(), held.at().unwrap());
        let key = |i: u8| { let mut k = bound(&p, 0); k[31] = i; hex(&k) };
        let slots: Vec<String> = (0..60).map(|i| format!("\"0x{}\":{{\"key\":null,\"value\":\"0x{}\"}}", key(i), hex(&number(1)))).collect();
        let text = format!("{{\"storage\":{{{}}},\"nextKey\":\"0x{}\"}}", slots.join(","), key(60));
        let spans = [Span { from: bound(&p, 0), upto: bound(&p, 15), most: 60, places: vec![p.clone()] }];
        st.about = 2600.0;
        assert_eq!(t.taker.paged(0, &mut st, &mut held, &at, &spans, vec![Ok(text)]), None);
        assert_eq!(st.about, 60.0 * 16f64.powi(p.len() as i32));
    }

    /// Where the newest block is asked for now and then, and not every one is named, the one after the copy's may never be. But each names the one before it.
    #[test]
    fn pages_are_asked_for_where_not_every_block_is_named() {
        let w = world(2600);
        let t = Trial::new(&w, vec![plain(), paged(|_| {})], 10_000);
        let third = || {
            for c in &t.chains {
                for _ in 0..3 {
                    c.lock().unwrap().add(w.clone());
                }
            }
            let c = t.chains[0].lock().unwrap();
            let before = c.blocks[c.blocks.len() - 2].1;
            t.heads.say(Said { parent: Some(before), ..c.said().pop().unwrap() });
        };
        third();
        let by = |_| {
            let (mut held, end) = t.meanwhile(third, || t.take(Held::new(A), 60_000, LONG));
            assert_eq!(end, End::Whole, "{:?}", t.told());
            right(&t, &mut held, &A);
            t.told().by_pages
        };
        // (nearly all of it. But on a machine that has much else to do a page may come when proofs have brought already what it was asked for)
        assert!((0..5).map(by).any(|n| n > 0), "{:?}", t.told());
    }

    #[test]
    fn no_slot_is_in_a_question_twice() {
        let mut w = world(300);
        let t = Trial::new(&w, vec![plain()], 10_000);
        let (mut held, _) = t.take(Held::new(A), 60_000, LONG);
        w.contracts.get_mut(&A).unwrap().1.insert(number(7), number(99));
        t.block(&w);
        let at = At::from(&t.heads.of(t.heads.newest().unwrap().0).unwrap());
        held.lay(at, Account { storage_root: w.storage(&A).root(), ..Account::default() }, &[], &Default::default()).unwrap();
        let held = Arc::new(Mutex::new(held));
        let work = t.taker.begins(&held, None, LONG);
        let mut st = work.state.lock().unwrap();
        st.laid = true;
        // (the root itself is open: a key below each of its children, and these are among the ones that are asked for whenever it is)
        match t.taker.next(0, &work, &mut st, &held.lock().unwrap()) {
            Some(Job::Proofs { slots, places, .. }) => assert!(slots.len() >= 16 && slots.iter().collect::<HashSet<_>>().len() == slots.len() && places[0].0.is_empty(), "{}", slots.len()),
            _ => panic!("there is something to ask for"),
        };
    }

    #[test]
    fn two_takes_have_a_far_side_in_turns() {
        let t = Trial::new(&world(1), vec![plain()], 10);
        let (a, b, of) = (A, [0xcc; 20], |who: &Address, wants: bool| t.taker.turn(0, who, wants));
        let far = of(&a, true).unwrap();
        assert!(of(&b, true).is_none(), "it is asked something");
        drop(far);
        assert!(of(&a, true).is_none(), "the other one waited");
        assert!(of(&b, true).is_some() && of(&a, true).is_some());
        // one that had nothing to ask, or does not come for it, is not waited for
        let far = of(&a, true).unwrap();
        assert!(of(&b, false).is_none());
        drop(far);
        let far = of(&a, true).unwrap();
        assert!(of(&b, true).is_none());
        drop(far);
        assert!(of(&a, true).is_none());
        std::thread::sleep(TURN);
        assert!(of(&a, true).is_some());
    }

    #[test]
    fn where_nobody_gives_pages_it_is_taken_by_proofs() {
        let w = world(1500);
        let t = Trial::new(&w, vec![plain(), Chain { slots: 150, ..plain() }], 10_000);
        let (mut held, end) = t.take(Held::new(A), 60_000, LONG);
        assert_eq!(end, End::Whole, "{:?}", t.told());
        right(&t, &mut held, &A);
        let keys: usize = t.chains.iter().map(|c| c.lock().unwrap().asked.iter().filter(|q| q.starts_with("eth_getProof")).map(|q| crate::rpc::elements(crate::rpc::elements(&q[13..])[1]).len()).sum::<usize>()).sum();
        assert!(t.told().by_pages == 0 && keys < 3 * 1500, "{keys} keys for 1,500 slots: {:?}", t.told());
    }

    /// The root finds out a page with a slot left out, with one made up, with one changed; all of them; and proofs that lead nowhere.
    #[test]
    fn a_side_that_lies_is_found_out_and_the_rest_comes_from_others() {
        let w = world(1200);
        let left: fn(&mut Vec<Leaf>) = |s| s.retain({ let gone = s.get(50).map(|l| l.0); move |l| Some(l.0) != gone });
        let made: fn(&mut Vec<Leaf>) = |s| if s.len() > 100 { s.insert(51, { let mut l = s[50]; l.0[31] ^= 1; l }) };
        let changed: fn(&mut Vec<Leaf>) = |s| if s.len() > 100 { s[50].2[31] ^= 1 };
        let all: fn(&mut Vec<Leaf>) = |s| s.iter_mut().for_each(|l| l.2[30] ^= 1);
        for (i, lie) in [left, made, changed, all].into_iter().enumerate() {
            let t = Trial::new(&w, vec![paged(lie), plain()], 10_000);
            let (mut held, end) = t.take(Held::new(A), 60_000, LONG);
            assert_eq!(end, End::Whole, "{i}: {:?}", t.told());
            right(&t, &mut held, &A);
            let told = t.told();
            assert!(told.failed > 0 && t.taker.sides[0].ways.lock().unwrap().pages > Instant::now() + HOUR / 2, "{i}: {told:?}");
            assert!((told.by_pages > 500) == (i < 3), "{i}: what is right in it is taken: {told:?}");
        }
        let nowhere: fn(String) -> String = |t| match t.find("\"storageProof\"") {
            Some(i) => format!("{}\"storageProof\":[]}}", &t[..i]),
            None => t,
        };
        let t = Trial::new(&w, vec![Chain { twist: Some(nowhere), ..plain() }, plain()], 10_000);
        let (mut held, end) = t.take(Held::new(A), 60_000, LONG);
        assert_eq!(end, End::Whole, "{:?}", t.told());
        right(&t, &mut held, &A);
        // where it is the first that is asked, what it says is not taken for a contract without slots: they are counted, and come by pages from who gives these
        let t = Trial::new(&w, vec![Chain { twist: Some(nowhere), ..plain() }, paged(|_| {})], 10_000);
        t.taker.sides[1].ways.lock().unwrap().quick = ms(100);
        assert_eq!(t.take(Held::new(A), 60_000, LONG).1, End::Whole, "{:?}", t.told());
        assert!(t.told().by_pages > 1000 && t.told().about > 800.0, "{:?}", t.told());
        // alone it brings nothing, and is not asked without end for that
        let t = Trial::new(&w, vec![Chain { twist: Some(nowhere), ..plain() }], 10_000);
        let (held, end) = t.take(Held::new(A), 60_000, ms(1500));
        assert!(end == End::Stopped && held.contract().storage.is_empty() && t.told().requests < 40 && t.told().why.contains("does not lead to it"), "{:?}", t.told());
    }

    /// One may say at every block, and as soon as it is asked, that the contract's state is gone, or that it has no such block. All that is open would be at its hands
    /// again and again, and nobody else would come to it.
    #[test]
    fn one_that_has_the_contract_at_no_block_does_not_keep_it_from_the_others() {
        let w = world(1500);
        let unheard: fn(String) -> String = |t| if t.contains("accountProof") { "\"error\":{\"code\":-32000,\"message\":\"header for hash not found\"}".into() } else { t };
        for i in 0..2 {
            let bad = || if i == 0 { Chain { lost: Some(A), ..plain() } } else { Chain { twist: Some(unheard), ..plain() } };
            let t = Trial::new(&w, vec![bad(), plain()], 10_000);
            let (mut held, end) = t.take(Held::new(A), 60_000, LONG);
            assert_eq!(end, End::Whole, "{:?}", t.told());
            right(&t, &mut held, &A);
            // nor is it asked without end where it is the only one
            let t = Trial::new(&w, vec![bad()], 10_000);
            let (_, end) = t.take(Held::new(A), 60_000, ms(1500));
            assert!(end == End::Stopped && t.asked(0, "eth_getProof") < 25, "{:?}", t.told());
        }
    }

    /// One that stops answering is left for the others. If it was the only one, what was taken stays, and the next take goes on from there.
    #[test]
    fn what_was_taken_stays_when_a_side_stops() {
        let w = world(1500);
        let stops = |t: &Trial, i: usize, after: usize| {
            let c = t.chains[i].clone();
            std::thread::spawn(move || {
                while c.lock().unwrap().asked.len() < after {
                    std::thread::sleep(ms(1));
                }
                c.lock().unwrap().no = Some(("eth_", "502 Bad Gateway"));
            })
        };
        let t = Trial::new(&w, vec![plain(), plain()], 10_000);
        let stopping = stops(&t, 0, 6);
        let (mut held, end) = t.take(Held::new(A), 60_000, LONG);
        assert_eq!(end, End::Whole, "{:?}", t.told());
        stopping.join().unwrap();
        right(&t, &mut held, &A);
        let t = Trial::new(&w, vec![plain()], 10_000);
        let stopping = stops(&t, 0, 6);
        let (held, end) = t.take(Held::new(A), 60_000, ms(2500));
        stopping.join().unwrap();
        let had = held.contract().storage.len();
        assert!(end == End::Stopped && had > 100 && held.places() > 0 && t.told().why.contains("502"), "{had} {:?}", t.told());
        t.chains[0].lock().unwrap().no = None;
        t.asked(0, "eth_");
        let (mut held, end) = t.take(held, 60_000, LONG);
        assert_eq!(end, End::Whole, "{:?}", t.told());
        right(&t, &mut held, &A);
    }

    /// The contract changes while it is taken, block after block, by pages and by proofs, at sides that prove some blocks back and at one that
    /// proves its newest alone. Whoever reads the copy meanwhile is told what it is at the copy's block, or that it is not known.
    #[test]
    fn a_contract_that_changes_meanwhile_is_whole_at_one_of_its_blocks() {
        for kind in 0..3 {
            let mut w = world(1200);
            let sides = match kind {
                0 => vec![paged(|_| {}), plain()],
                1 => vec![plain(), plain()],
                _ => vec![Chain { newest_only: true, ..plain() }],
            };
            let t = Trial::new(&w, sides, 10_000);
            let (over, held, looks) = (AtomicBool::new(false), Arc::new(Mutex::new(Held::new(A))), AtomicBool::new(false));
            let take = || t.taker.take(&held, None, LONG, &within(LONG), &t.told);
            std::thread::scope(|s| {
                let _ends = Ends(&over);
                s.spawn(|| {
                    for n in 0u64.. {
                        if over.load(Relaxed) {
                            break;
                        }
                        // (a few slots over and over, as a pool's; others now and then; one comes, one goes)
                        let slots = &mut w.contracts.get_mut(&A).unwrap().1;
                        slots.extend((0..4).map(|k| (number(k * 7), number(1000 + n))));
                        slots.insert(number(7 * (n * 37 % 1200)), number(n + 1));
                        slots.insert(number(100_000 + n), number(1));
                        slots.insert(number(7 * (n * 11 % 1200)), [0; 32]);
                        t.block(&w);
                        // (that a side proves its newest alone is found out by two questions in a row that came too late: so there they do not become slow soon)
                        std::thread::sleep(if kind == 2 { pause(60, n / 4) } else { pause(25, n) });
                    }
                });
                s.spawn(|| {
                    while !over.load(Relaxed) {
                        looks.fetch_or(known(&t, &held.lock().unwrap(), &A) < 1200, Relaxed);
                        std::thread::sleep(ms(20));
                    }
                });
                assert_eq!(take(), End::Whole, "{kind}: {:?}", t.told());
                let first = held.lock().unwrap().at().unwrap().number;
                right(&t, &mut held.lock().unwrap(), &A);
                // and brought to a newer one for little: only what changed is asked for
                std::thread::sleep(ms(200));
                let (taken, end) = (t.told(), take());
                assert!(end == End::Whole && held.lock().unwrap().at().unwrap().number > first, "{kind}: {:?}", t.told());
                right(&t, &mut held.lock().unwrap(), &A);
                let told = t.told();
                assert!(told.by_pages == 0 && told.requests < 60, "{kind}: {told:?}, taken by {taken:?}");
                // (that one is found out when it says twice in a row of a young block that it is too old. If chance did not bring that, now a block more comes to it
                // with each call)
                let found = || t.taker.sides[0].ways.lock().unwrap().newest;
                for _ in 0..200 {
                    if kind < 2 || found() {
                        break;
                    }
                    {
                        let mut c = t.chains[0].lock().unwrap();
                        let more = c.blocks.last().unwrap().2.clone();
                        c.next = vec![(0, more); 8].into();
                    }
                    std::thread::sleep(ms(30));
                    assert_eq!(take(), End::Whole, "{:?}", t.told());
                }
                over.store(true, Relaxed);
                assert!(kind < 2 || found());
                right(&t, &mut held.lock().unwrap(), &A);
            });
            assert!(looks.load(Relaxed), "{kind}: some was known before all was");
        }
    }

    /// Whoever follows the contract lays each block over the copy as it comes, with what he believes it wrote, while the take goes on: that comes to its
    /// end at whichever block it is then. And of a copy that is whole and right again no question is asked.
    #[test]
    fn others_may_lay_newer_blocks_over_the_copy_while_it_is_taken() {
        let mut w = world(1500);
        let t = Trial::new(&w, vec![plain(), plain()], 10_000);
        let held = Arc::new(Mutex::new(Held::new(A)));
        let over = AtomicBool::new(false);
        std::thread::scope(|s| {
            let taken = s.spawn(|| {
                let end = t.taker.take(&held, None, LONG, &within(LONG), &t.told);
                over.store(true, Relaxed);
                end
            });
            for n in 0u64.. {
                let wrote: Vec<(Word, Word)> = (0..5).map(|k| (number(7 * ((n * 31 + k * 17) % 1500)), number(n + 1))).collect();
                w.contracts.get_mut(&A).unwrap().1.extend(wrote.iter().copied());
                t.block(&w);
                let at = At::from(&t.heads.of(t.heads.newest().unwrap().0).unwrap());
                // (one of the five is forgotten now and then)
                let writes: Vec<(Word, Vec<u8>)> = wrote.iter().skip((n % 3 == 0) as usize).map(|(k, v)| (keccak256(k), shard_state::contract::slot_rlp(&v[v.iter().position(|b| *b > 0).unwrap()..]))).collect();
                let mut h = held.lock().unwrap();
                if over.load(Relaxed) {
                    break;
                }
                h.lay(at, Account { storage_root: w.storage(&A).root(), ..Account::default() }, &writes, &Default::default()).unwrap();
                known(&t, &h, &A);
                drop(h);
                std::thread::sleep(pause(20, n));
            }
            assert_eq!(taken.join().unwrap(), End::Whole, "{:?}", t.told());
        });
        // (one more may have been laid after that, with something forgotten: what is known is right then too, and the next take finds the rest)
        known(&t, &held.lock().unwrap(), &A);
        assert_eq!(t.taker.take(&held, None, LONG, &within(LONG), &t.told), End::Whole, "{:?}", t.told());
        right(&t, &mut held.lock().unwrap(), &A);
    }

    /// Views for which nobody had to be asked come before the far side has their blocks, one after another: it is asked at a block that it has, and what is
    /// open closes all the same.
    #[test]
    fn a_side_that_has_not_the_copys_block_yet_is_asked_at_one_that_it_has() {
        let mut w = world(600);
        let t = Trial::new(&w, vec![plain()], 10_000);
        let held = Arc::new(Mutex::new(t.take(Held::new(A), 60_000, LONG).0));
        // (five slots are written, and nobody says which. From there on each block is laid over the copy as it is heard, and the far side has it 200 ms later)
        w.contracts.get_mut(&A).unwrap().1.extend((0..5).map(|k| (number(k * 7 * 100), number(9))));
        let mut chain = Chain { blocks: t.chains[0].lock().unwrap().blocks.clone(), ..plain() };
        let side = (serve(t.chains[0].clone()), Arc::new(Mutex::new(Manners::new(PURSE.0 * 25.0))));
        let taker = Arc::new(Taker::with(t.heads.clone(), vec![side], 10_000, false, Times { lag: ms(20), young: LONG, ..FAST }, 4).unwrap());
        let (over, root) = (AtomicBool::new(false), w.storage(&A).root());
        std::thread::scope(|s| {
            let _ends = Ends(&over);
            s.spawn(|| {
                for i in 0.. {
                    if over.load(Relaxed) {
                        break;
                    }
                    chain.add(w.clone());
                    t.heads.say(chain.said().pop().unwrap());
                    let at = At::from(&t.heads.of(t.heads.newest().unwrap().0).unwrap());
                    held.lock().unwrap().lay(at, Account { storage_root: root, ..Account::default() }, &[], &Default::default()).unwrap();
                    if i >= 4 {
                        t.chains[0].lock().unwrap().add(w.clone());
                    }
                    std::thread::sleep(pause(50, i));
                }
            });
            while held.lock().unwrap().whole() {
                std::thread::sleep(ms(1));
            }
            let end = taker.take(&held, None, Duration::ZERO, &within(LONG), &t.told);
            over.store(true, Relaxed);
            assert_eq!(end, End::Whole, "{:?}", t.told());
        });
        assert_eq!((held.lock().unwrap().root(), t.told().why.contains("does not have the block")), (root, true), "{:?}", t.told());
    }

    /// Two leaves that part after eight nibbles or more: no key is ground for these in no time. All else is known, and they are as well as soon as somebody gives a
    /// page of just that.
    #[test]
    fn leaves_that_part_too_deep_are_told_of_and_taken_where_somebody_shows_them() {
        let (a, b) = alike(0);
        let mut w = world(300);
        w.contracts.get_mut(&A).unwrap().1.extend([(number(a), number(5)), (number(b), number(6))]);
        let t = Trial::new(&w, vec![plain()], 10_000);
        // (both numbers are among the first that are tried for a key: these are over before the place is wanted)
        while t.taker.tried() <= b {
            std::thread::sleep(ms(1));
        }
        let (held, end) = t.take(Held::new(A), 200, LONG);
        assert_eq!(end, End::TooDeep(1), "{:?}", t.told());
        assert_eq!((held.slot(&number(a)), held.slot(&number(b)), held.places(), held.contract().storage.len()), (None, None, 1, 300));
        assert!((0..300).all(|i| held.slot(&number(i * 7)).is_some()));
        // nothing new is asked for it again, unless it is waited for longer
        t.asked(0, "eth_");
        let (mut held, end) = t.take(held, 0, LONG);
        assert!(end == End::TooDeep(1) && t.asked(0, "eth_") < 5);
        assert!(t.told().requests > 0 || t.told().why.contains("no slot's number is known yet"), "{:?}", t.told());
        // something else changes, and it is not known what: then all of it is open, and that is asked for though no key leads to the one below
        w.contracts.get_mut(&A).unwrap().1.insert(number(7), number(8));
        t.block(&w);
        let at = At::from(&t.heads.of(t.heads.newest().unwrap().0).unwrap());
        held.lay(at, Account { storage_root: w.storage(&A).root(), ..Account::default() }, &[], &Default::default()).unwrap();
        assert!(held.places() == 2 && held.wants().len() == 1 && held.slot(&number(7)).is_none() && held.slot(&number(700)).is_none());
        let (held, end) = t.take(held, 0, LONG);
        assert_eq!((end, held.places(), held.slot(&number(7)), held.slot(&number(a))), (End::TooDeep(1), 1, Some(number(8)), None), "{:?}", t.told());
        assert!((0..300).all(|i| held.slot(&number(i * 7)).is_some()) && t.asked(0, "eth_") < 8);
        t.chains[0].lock().unwrap().ranges = Some(|_| {});
        t.taker.sides[0].ways.lock().unwrap().pages = Instant::now();
        // (no block follows the copy's: what was there before that one is as good, for nothing changed there)
        let (mut held, end) = t.take(held, 10_000, LONG);
        assert_eq!((end, t.told().by_pages), (End::Whole, 2), "{:?}", t.told());
        right(&t, &mut held, &A);
        // whose numbers came with a page they are asked for by these from then on
        t.chains[0].lock().unwrap().ranges = None;
        w.contracts.get_mut(&A).unwrap().1.insert(number(a), number(7));
        (t.block(&w), t.block(&w));
        let (mut held, end) = t.take(held, 200, LONG);
        assert_eq!(end, End::Whole, "{:?}", t.told());
        right(&t, &mut held, &A);
    }

    #[test]
    fn an_empty_contract_is_whole_at_once_and_so_is_one_that_is_not_there() {
        let t = Trial::new(&world(0), vec![plain()], 100);
        for a in [A, [0xbb; 20]] {
            let (mut held, end) = t.take(Held::new(a), 0, LONG);
            assert!(end == End::Whole && held.root() == shard_trie::EMPTY_ROOT && held.slot(&number(0)) == Some([0; 32]) && t.told().requests <= 2, "{:?}", t.told());
        }
    }

    #[test]
    fn a_contract_that_is_too_large_is_left_before_much_is_fetched() {
        let t = Trial::new(&world(4000), vec![paged(|_| {}), plain()], 1000);
        let (_, end) = t.take(Held::new(A), 0, LONG);
        assert!(matches!(end, End::TooLarge(n) if (3000..5300).contains(&n)) && t.told().requests <= 2, "{end:?} {:?}", t.told());
        // where the first keys cannot tell, more do; and one that is just small enough is taken
        for (n, is) in [(1300, false), (960, true)] {
            let t = Trial::new(&world(n), vec![paged(|_| {})], 1000);
            let (held, end) = t.take(Held::new(A), 60_000, LONG);
            assert_eq!(end == End::Whole, is, "{end:?} {:?}", t.told());
            assert!(is || matches!(end, End::TooLarge(_)) && held.contract().storage.len() <= 1000 && t.asked(0, "debug_") == 0, "{end:?} {:?}", t.told());
        }
    }

    #[test]
    fn two_contracts_are_taken_beside_each_other() {
        let mut w = world(900);
        w.contracts.insert([0xcc; 20], contract(700));
        let t = Trial::new(&w, vec![paged(|_| {}), plain()], 10_000);
        std::thread::scope(|s| {
            for a in [A, [0xcc; 20]] {
                let t = &t;
                s.spawn(move || {
                    let held = Arc::new(Mutex::new(Held::new(a)));
                    let end = t.taker.take(&held, None, LONG, &within(LONG), &Mutex::default());
                    assert_eq!(end, End::Whole);
                    right(t, &mut held.lock().unwrap(), &a);
                });
            }
        });
    }

    /// Two of a pool's words whose keys part after six nibbles: made for the purpose such a key takes millions of hashes, but the pool's layout names both.
    #[test]
    fn a_pools_own_layout_names_its_slots() {
        let d = Def::of_line("0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa=v3-A-B-100", &[0; 20], &Default::default(), &|_| None).unwrap();
        // (its first word: a price, tick 60, and 9,000 observations. The bitmap of a pool of that fee has 6,932 words)
        let mut first = [0u8; 32];
        (first[11], first[31], first[5], first[6]) = (60, 1, 0x23, 0x28);
        let names = d.layout(&|k| Some(if *k == [0; 32] { first } else { [0; 32] }));
        let mut keys: Vec<(Word, Word)> = names.iter().map(|n| (keccak256(n), *n)).collect();
        keys.sort();
        keys.dedup();
        let pair = keys.windows(2).find(|w| shard_trie::nibbles::common(&w[0].0, &w[1].0, 0) >= 6).expect("among 16,000 there is one");
        let mut w = world(400);
        w.contracts.get_mut(&A).unwrap().1.extend([(number(0), first), (pair[0].1, number(1)), (pair[1].1, number(1))]);
        for pool in [Some(d.clone()), None] {
            let t = Trial::new(&w, vec![plain()], 10_000);
            let (held, named) = (Arc::new(Mutex::new(Held::new(A))), pool.is_some());
            let end = t.taker.take(&held, pool, Duration::ZERO, &within(LONG), &t.told);
            // (one of the two may be a small number, and so in the table)
            let not = known(&t, &held.lock().unwrap(), &A);
            assert!(if named { (end, not) == (End::Whole, 0) } else { matches!(end, End::TooDeep(1..=2)) && (1..=2).contains(&not) }, "{not} {:?}", t.told());
            // and what was opened again because one of them changed
            if named {
                let mut w = w.clone();
                w.contracts.get_mut(&A).unwrap().1.insert(pair[1].1, number(2));
                t.block(&w);
                let end = t.taker.take(&held, Some(d.clone()), Duration::ZERO, &within(LONG), &t.told);
                assert_eq!((end, known(&t, &held.lock().unwrap(), &A)), (End::Whole, 0), "{:?}", t.told());
            }
        }
    }

    #[test]
    fn a_refusal_of_the_method_is_told_from_one_of_the_question() {
        for w in ["the method debug_storageRangeAt does not exist/is not available", "HTTP 403: <html><body><h1>403 Forbidden</h1>", "Method not found", "this method is not supported on the free tier", "debug_storageRangeAt is not whitelisted"] {
            assert!(unknown(w), "{w}");
        }
        for w in ["Temporary internal error. Please retry, trace-id: 4c6a", "Unknown state. First available state is 1", "response too large"] {
            assert!(!unknown(w), "{w}");
        }
    }

    #[test]
    fn every_flag_that_is_read_is_one_that_is_known() {
        let read = crate::args::read_in(include_str!("take.rs"));
        let known: std::collections::BTreeSet<&str> = VALUED.into_iter().chain(SWITCHES).collect();
        assert_eq!(read, known);
        let of = |words: &str| Args::of(words.split(' ').map(str::to_string)).known(&VALUED, &SWITCHES);
        assert!(of("whole --chain arbitrum --no-pages").is_ok() && of("whole --page 5").is_err());
    }
}
