//! Whose turn it is: which far side is asked for the next view, for which contracts, and what its answer says of it. These are
//! rules only -- no socket, and no clock but the `now` they are told -- so that an hour of somebody's trouble is tried in a
//! moment: the tests below put hundreds of troubles before them, made by chance, and hold them to what is promised here.
//!
//! * **One is asked at a time**: the one that would be the first to give a view. None is asked twice within `--every`: where blocks
//!   come sooner, others that are about as quick have the turns between. A slower one stands by, and is asked now and then.
//! * **What one does not give another may.** An answer is taken contract by contract. One that a side did not give is asked of it
//!   again after five seconds, then after twice as long each time, two minutes at the most. A side that may give what the list
//!   lacks has its turn before the others.
//! * **No block waits for long**: after five seconds without a view the sides are asked in turn, and one of the list that is
//!   not given is let go. It is held again as soon as somebody gives it.
//! * **How it is with a side is looked at, not guessed.** One that failed, was never asked, or has not the blocks when it should
//!   is asked which of the last ones it proves: a small question, beside the views, which wait for nobody's answer to it.
//! * **"Less often" is said of a machine**, whoever asked: the forecast yields first, then the door, and the views last
//!   ([`Manners`]). Said again and again to a view, it makes that smaller: what only the door asked for goes first, then half of
//!   the list. What went comes back in portions.

use crate::beat::{Beat, Rhythm};
use crate::far::{Has, Miss};
use crate::hex::hex;
use crate::part::Address;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// Contracts held beside the list's at the most; and how long it is before the door is given more room again, where some of
/// them were too much.
pub const CONTRACTS: usize = 150;
pub const FEWER: Duration = secs(300);
/// The same where a newest block was another before it had answered, so many times in a row. (Twice in a row is chance where blocks are
/// short: on Base once in eight seconds, and four times once in two minutes. So little is let go for it, and not for long.)
const BY_CHANCE: (u32, Duration) = (4, secs(10));
/// A side that would not be the first is tried one time in so many turns; each time in a row not before twice as long as the time
/// before, from this on, but for one that is asked again after so many times as long as it takes.
const TRIES: u64 = 24;
const TRIAL: (f64, f64) = (5.0, 50.0);
/// Contracts new in one view at the most.
pub const A_VIEW: usize = 60;
/// Slots new in one view, of contracts that it has: at first, at the most, and at the least where they were too much. The next has
/// as many as come in so many ms, by how long the last ones took.
pub const SLOTS: (usize, usize, usize) = (300, 1500, 50);
const SLOTS_IN: f64 = 1500.0;
/// So many contracts are a question as small as they come (two calls each at the most).
pub const SMALL: usize = 2;
/// Who asked a far side so lately may be why it now says "less often": not one that yielded since, and had asked nothing for so
/// long when that was put which is refused now.
const LATELY: (Duration, Duration) = (secs(5), secs(1));
/// How long a side is asked for no more of the list, where one contract of it was too much beside those held.
pub const LATER: Duration = secs(30);
/// And how long after a view that went well, where the list was made smaller because of "less often".
const AFTER: Duration = secs(5);
/// How long a side is not asked for a contract that it did not give: at first, and at the most. Each time twice as long: what
/// was a passing trouble of the side's is over about as soon again as it lasted.
pub const REFUSED: (Duration, Duration) = (secs(5), secs(120));
/// How often in a row a side must fail to give one of the list that is held before that is no chance: any call may fail for once.
const TIMES: u32 = 3;
/// For so long a block waits for a view before the sides are asked in turn, and for a view without what they do not give. (A
/// side that has the blocks no sooner than so, or is asked no more often, is as good as none.)
const WITHOUT: Duration = secs(5);
/// How long a side that fails again and again is left alone at the most: while another gives the views; the same where it may give
/// what the list lacks; and while no other gives any.
const LONGEST: (Duration, Duration, Duration) = (secs(60), secs(15), secs(4));
/// Where the views mostly need nobody ([`Turns::saves`]): so many questions that a side was spared may be asked of it at once, this far
/// apart.
const SPARED: (u32, Duration) = (2, Duration::from_millis(100));
/// How long a far side that says "less often" is left alone: the first time, and at the most (it says so again: twice as long).
pub const REST: (Duration, Duration) = (secs(15), secs(120));
/// The same for what the door asks: somebody waits for that. So what was too much is put again in smaller parts before the
/// waiting ends.
pub const REST_DOOR: (Duration, Duration) = (secs(1), secs(4));
/// When a view is asked for again where others yield after "less often".
const SOON: (Duration, Duration) = (secs(1), secs(2));
/// For so long nothing is asked beside the views of one that said nothing for once: by then it has said why (PublicNode holds a
/// question for three seconds before it says "less often").
const PAUSE: Duration = secs(4);
/// And so how long one is waited for that is looked at.
pub const LOOK: Duration = PAUSE;
/// The slowest a side is asked for views after "less often"; and how much of that is left after each second.
const SLOWEST: Duration = secs(8);
const EASES: f64 = 0.98;
/// A side that said "less often" to every view for so long is asked for less of the list; and for twice as long, it is left
/// alone by the views as well, whoever else asks it.
const ENOUGH: Duration = secs(10);
/// A view so old: many blocks' changes are to be proved with the next.
const OLD: Duration = secs(20);
/// How long ago the blocks were heard of which a look asks whether the side has them, down to the newest there is; and of which it
/// asks one that may not bear so many calls (they would be missing for the view, or be refused themselves). None is looked at
/// before a block was heard so long ago that it may well have it.
const AGES: [Duration; 9] = [LATEST, secs(5), secs(3), Duration::from_millis(1800), Duration::from_millis(1100), Duration::from_millis(650), RIPE, Duration::from_millis(200), Duration::ZERO];
const FEW_AGES: [Duration; 5] = [LATEST, Duration::from_millis(2500), Duration::from_millis(800), Duration::from_millis(250), Duration::ZERO];
pub const RIPE: Duration = Duration::from_millis(400);
/// A side that has the blocks later than so is not asked for a view only to know how it is. It is looked at now and then: it may
/// have them sooner by now.
const EARLY: Duration = secs(1);
/// How long after a look the next is due, where the first said nothing new.
const LOOKS: Duration = secs(15);
/// The latest a side is thought to have the blocks.
const LATEST: Duration = secs(10);
/// How often in a row the newest block of one that is asked for that may be another before it has answered.
const GOES_BY: u32 = 5;
/// After so many looks in a row in which the machines behind one address were as far as each other they are taken to be.
const EVEN: u32 = 3;

/// What the forecast asks of a far side: so many calls a second at the most, and what was not asked for so many seconds.
pub const PURSE: (f64, f64) = (64.0, 3.0);
/// Seconds in which a rate that was cut is whole again.
const BACK: f64 = 240.0;

/// For what a far side is asked: what matters the most first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd)]
pub enum For {
    Views,
    Door,
    Ahead,
    /// A contract taken whole (`whole.rs`): much is asked for, and nobody waits for it. What is said to that says nothing of the
    /// others, but they are why it yields.
    Whole,
    /// A contract's logs, a hint for the forecast. Many refuse these alone, or bear few of them (mainnet.base.org none, and
    /// says "less often" to the first): what comes of such a question says nothing of the others, nor theirs of it.
    Logs,
}

/// How one far side is to be asked. It counts the calls of a machine, not what each is for, and refuses whichever comes next.
/// So who matters the least yields first: the forecast, then the door; the views last.
pub struct Manners {
    /// When it was last asked something for each of these; until when it is left alone by each, and how long that was. (Who
    /// matters less leaves it alone as well.)
    pub last: [Option<Instant>; 5],
    pub rest: [Option<(Instant, Duration)>; 5],
    /// Whether the views leave it alone because another gives them.
    spare: bool,
    /// Who asks nothing for a moment, and until when, because it said nothing for once.
    pause: Option<(usize, Instant)>,
    /// What the forecast may still ask of it.
    pub purse: Purse,
    /// The newest block it named, where the heads are the far sides' word.
    pub named: Option<u64>,
}

impl Manners {
    pub fn new(most: f64) -> Manners {
        Manners { last: [None; 5], rest: [None; 5], spare: false, pause: None, purse: Purse::new(most), named: None }
    }

    /// Until when it is left alone by these, if it is or was.
    pub fn until(&self, who: For) -> Option<Instant> {
        let pause = self.pause.filter(|p| p.0 <= who as usize).map(|p| p.1);
        self.rest[..=who as usize].iter().flatten().map(|r| r.0).chain(pause).max()
    }

    pub fn rests(&self, who: For, now: Instant) -> bool {
        self.until(who).is_some_and(|t| now < t)
    }

    /// The least of those that asked it of late, `who` among them: who is to blame when it says "less often" to `who`. One that
    /// yielded and is quiet since is not: it is the next one's turn to yield.
    pub fn least(&self, who: For, now: Instant) -> usize {
        let put = self.last[who as usize].unwrap_or(now);
        let quiet = |i: usize, t: Instant| t + LATELY.1 < put && self.rest[..=i].iter().flatten().any(|r| t < r.0);
        let of_late = |i: &usize| self.last[*i].is_some_and(|t| now.saturating_duration_since(t) < LATELY.0 && !quiet(*i, t));
        (who as usize + 1..For::Logs as usize).rev().find(of_late).unwrap_or(who as usize)
    }

    /// It said "less often" to what goes before all else (a view, the newest block): the least of those that asked it of late
    /// beside that leaves it alone for a while, and at the least until that had its turn again, `turn` from now (else small
    /// questions would go on taking what a larger one needs). Whether there was one.
    pub fn yields(&mut self, now: Instant, turn: Duration) -> bool {
        let i = self.least(For::Views, now);
        if i == For::Views as usize {
            return false;
        }
        self.less_often(For::Views, now, false);
        if let Some(r) = &mut self.rest[i] {
            r.0 = r.0.max(now + turn);
        }
        true
    }

    /// It answered `who` after the last time these left it alone: the next time is half as long as it would have been. (Else a
    /// side that bears some of what is asked, and not all, would be left alone for the longest time again and again.)
    pub fn answers(&mut self, who: For, now: Instant) {
        if let Some((_, d)) = self.rest[who as usize].as_mut().filter(|r| now >= r.0) {
            *d /= 2;
        }
    }

    /// Nobody gives views now: these leave it alone no longer because another does.
    fn alone(&mut self, now: Instant) {
        if let Some((until, d)) = self.rest[For::Views as usize].as_mut().filter(|_| self.spare) {
            (*until, *d) = ((*until).min(now), REST.0);
        }
        self.spare = false;
    }

    /// It says so again and again, whoever yields: the views leave it alone too.
    fn tires(&mut self, now: Instant) {
        self.rest[For::Views as usize] = Some((now + REST.0, REST.0));
    }

    /// It said nothing for once. That may be a "less often" to come: until that is known the least of those that asked it of
    /// late asks nothing.
    pub fn wonders(&mut self, who: For, now: Instant) {
        self.pause = Some((self.least(who, now), now + PAUSE)).filter(|p| p.0 != who as usize);
    }

    /// It said "less often" to `who`: the least of those that asked it of late leaves it alone for a while, and longer if it
    /// says so again soon after. How long, if that is `who` itself; none: it may be asked again in a moment. `alone`: no
    /// other gives what it gives. Then its views are asked for again and again after the shortest of these times.
    pub fn less_often(&mut self, who: For, now: Instant, alone: bool) -> Option<Duration> {
        let i = self.least(who, now);
        let (first, most) = match i {
            i if i == For::Door as usize => REST_DOOR,
            i if i == For::Views as usize && alone => (REST.0, REST.0),
            _ => REST,
        };
        let long = match self.rest[i] {
            // (what was on its way when it was said counts once)
            Some((until, d)) if now < until => return (i == who as usize).then_some(d),
            Some((until, d)) if now < until + d => (d * 2).clamp(first, most),
            _ => first,
        };
        self.rest[i] = Some((now + long, long));
        self.spare = if i == For::Views as usize { !alone } else { self.spare };
        if who < For::Whole {
            self.purse.less(now + long);
        }
        (i == who as usize).then_some(long)
    }
}

/// What the forecast may still ask of a far side, in calls.
pub struct Purse {
    /// Up to when what comes in was counted.
    at: Instant,
    pub have: f64,
    /// Calls a second now, and at the most.
    pub rate: f64,
    most: f64,
}

impl Purse {
    pub fn new(most: f64) -> Purse {
        Purse { at: Instant::now(), have: most * PURSE.1, rate: most, most }
    }

    /// What there is now.
    pub fn has(&mut self, now: Instant) -> f64 {
        let past = now.saturating_duration_since(self.at).as_secs_f64();
        self.at = self.at.max(now);
        self.rate = (self.rate + self.most * past / BACK).min(self.most);
        self.have = (self.have + past * self.rate).min(self.rate * PURSE.1);
        self.have
    }

    /// It said "less often", and is left alone until then: from there on half as much, and nothing at once.
    fn less(&mut self, until: Instant) {
        self.at = self.at.max(until);
        self.rate = (self.rate / 2.0).max(self.most / 16.0);
        self.have = self.have.min(0.0);
    }
}

/// A contract that a far side did not give: until when that side is not asked for it; how long that was, if it gave others with
/// it (`refused`. None: that is not known, or it was too much beside what is held, as another would have been); how often in a
/// row it did not give it, which one of the list that is held may do for once; and whether it is left out only for the list to be
/// smaller.
#[derive(Clone, Debug)]
struct Passed {
    until: Instant,
    refused: Option<Duration>,
    times: u32,
    thin: bool,
}

/// A far side, as far as its answers tell.
pub struct Side {
    name: String,
    manners: Arc<Mutex<Manners>>,
    /// How long after a block is heard this one is asked for it: less while it has them, more when it does not. The youngest
    /// block it had of late, as far as is remembered; and how many views in a row said that it may be less.
    pub lag: Duration,
    young: Duration,
    good: u32,
    /// What `lag` was when it last gave a view, and how long that took, in ms.
    fine: (Duration, f64),
    /// When it last gave some contracts at a block that it said not to have for others: the machines behind its address are not as
    /// far as each other. And in how many looks in a row since then they were.
    mixed: Option<Instant>,
    even: u32,
    /// How old the last block was that it had not yet; and the last whose state it proved no more, if there was one, and how
    /// often in a row it said so.
    less: Duration,
    most: Option<Duration>,
    olds: u32,
    /// It proves the state after its newest block and after no other, and is asked for that, whichever it is: so it is once it
    /// said of the blocks that were asked of it, twice in a row, that it has their state no more; or once, of one that was as
    /// young as those it had not yet.
    pub newest: bool,
    /// And when it has just got one; how often it proved one that nobody told of; and for how many ms it was asked for what came to
    /// nothing, since it last gave a view.
    pub beat: Beat,
    pub unheard: u64,
    spent: f64,
    /// How long a view takes from it, in ms.
    pub took: f64,
    /// How far apart it is asked, and when it may be next. And how much longer than that it was left alone of late.
    pub pace: Duration,
    ready: Instant,
    spared: Duration,
    /// Not before this, whoever waits: it was looked at just now, and may count what it is asked by the second.
    hold: Instant,
    /// When it last answered, or was given up; and in whose turn that was.
    asked: Instant,
    last: u64,
    pub views: u64,
    pub late: u64,
    pub old: u64,
    pub failed: u64,
    pub lied: u64,
    /// Failures of late: each doubles how long it is left alone after the next.
    fails: u32,
    /// How many times in a row it was asked for a view and gave none; and how often in a row it had not the block.
    empty: u32,
    misses: u32,
    /// Whether it is looked at before it is asked for a view: it failed, or was never asked. When it is at the latest; how many
    /// looks in a row found it to have none of the last blocks; whether the last one said what it has; and whether it is being
    /// looked at (it is asked for nothing else meanwhile).
    doubt: bool,
    look_at: Instant,
    none: u32,
    seen: bool,
    looking: bool,
    /// Whether it answered a look since it was last asked for a view. And how many looks in a row went ever closer to where the
    /// blocks may be that it proves: it has some that it proves no more, and all younger ones that were asked of not yet.
    well: bool,
    finer: u32,
    /// How often in a row it was asked before its turn, for what the list lacks, and that came to nothing at all.
    early: u32,
    /// How often in a row it was asked only to know how it is.
    trials: u32,
    /// How many times in a row it said "less often" to a view (or nothing at all, which may be the same), since when, and when
    /// the last time; how far apart it was asked before that; whether less was held for the door because of it since it last
    /// gave a view; and whether the next is asked for without anything new, one with that having come to nothing.
    row: u32,
    row_at: Instant,
    word_at: Option<Instant>,
    before: Duration,
    cut: bool,
    plain: bool,
    /// The most contracts of the list that it ever gave at once; and until when it is asked for no more than are held.
    gave: usize,
    list_at: Instant,
}

/// Whose turn it is. `look`: it is only asked which of the last blocks it has. `early`: another would have been the first to give
/// a view, and does not give what the list lacks. `trial`: another would have been the first, and this is to know how this one is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Turn {
    pub side: usize,
    pub look: bool,
    pub early: bool,
    pub trial: bool,
}

/// What a side is asked for a view of, and how things stood when it was.
#[derive(Clone, Debug)]
pub struct Asked {
    turn: Turn,
    /// How long ago its block was heard.
    age: Duration,
    /// How many contracts are asked for, and how many of these are not held yet; the one of the list, where that is the only one;
    /// and how many are held only because the door asked for them.
    jobs: usize,
    fresh: usize,
    alone: Option<Address>,
    beside: usize,
    /// How many contracts of the list are asked for; and how many slots that are not held yet, of those that are, and of which.
    listed: usize,
    slots: usize,
    grown: BTreeSet<Address>,
    /// Whether more is asked for than what is held.
    more: bool,
    /// Whether another side gives views at present, and whether it does so about as soon.
    others: bool,
    as_soon: bool,
    /// Whether some of the view's questions were answered before one was not (a view goes in rounds).
    pub partly: bool,
}

/// Everything known of the far sides, and of the list.
pub struct Turns {
    pub sides: Vec<Side>,
    list: BTreeSet<Address>,
    /// How far apart the views are at the least.
    floor: Duration,
    /// Whether one may be asked for its newest block, whichever that is: where the blocks' maker signs the state after each, so
    /// that a proof says by itself which block it is of.
    pub by_root: bool,
    /// Whether most views need nobody: the blocks for which somebody is to be asked come in twos and threes then, and long after the
    /// last ones. So one that was asked for little of late may be asked for a few sooner than it is its turn, and all together no
    /// more often than so.
    pub saves: bool,
    /// What the newest view holds, and what it lacks of the list.
    held: Option<BTreeSet<Address>>,
    lacks: Vec<Address>,
    /// What a side did not give: of the list, and of what the door asked for.
    passed: HashMap<(usize, Address), Passed>,
    /// In whose turn a side was last asked for one of the list that was not held.
    tried: HashMap<(usize, Address), u64>,
    /// How many questions were asked.
    turn: u64,
    last_view: Option<Instant>,
    /// Since when a block is there that no view was brought of, though it was somebody's turn.
    since: Option<Instant>,
    paced: Instant,
    /// How many new contracts one view takes in at the most: half as many as were in one that was too much, and twice as many
    /// (and one) as could be in one that came. How often in a row one with something new was too much.
    portion: usize,
    choked: u32,
    /// How many new slots: a quarter of those in one that was too much; and after one that came by how long they took. And at the
    /// most: half of those in the last that was too much, and an eighth more after each that came.
    slots: usize,
    most: usize,
    /// Of which contracts that are held a side did not give slots that are not: until when it is asked for none of these, and how
    /// long that is.
    stuck: HashMap<(usize, Address), (Instant, Duration)>,
    /// Of which contracts that are held slots are wanted that are not; and when a side was last asked before its turn.
    short: BTreeSet<Address>,
    filled: Option<Instant>,
    /// How many contracts are held for the door at the most, and since when. And the same by what came too late ([`BY_CHANCE`]): each has
    /// its own time, and the smaller of the two counts.
    room: usize,
    room_at: Instant,
    spell: (usize, Instant),
    quiet: bool,
}

impl Turns {
    /// `sides`: what each is called where it is shown, and how it is to be asked. `lag`: how long after a block is heard they are
    /// thought to have it, until that is known better.
    pub fn new(sides: Vec<(String, Arc<Mutex<Manners>>)>, list: Vec<Address>, floor: Duration, lag: Duration, now: Instant) -> Turns {
        let side = |(name, manners)| Side {
            name,
            manners,
            lag,
            young: LATEST,
            good: 0,
            fine: (LATEST, 0.0),
            mixed: None,
            even: 0,
            less: Duration::ZERO,
            most: None,
            olds: 0,
            newest: false,
            beat: Beat::default(),
            unheard: 0,
            spent: 0.0,
            took: 250.0,
            pace: floor,
            ready: now,
            spared: Duration::ZERO,
            hold: now,
            asked: now,
            last: 0,
            views: 0,
            late: 0,
            old: 0,
            failed: 0,
            lied: 0,
            fails: 0,
            empty: 0,
            misses: 0,
            doubt: true,
            look_at: now,
            none: 0,
            seen: false,
            looking: false,
            well: false,
            finer: 0,
            early: 0,
            trials: 0,
            row: 0,
            row_at: now,
            word_at: None,
            before: floor,
            cut: false,
            plain: false,
            gave: 0,
            list_at: now,
        };
        Turns { sides: sides.into_iter().map(side).collect(), list: list.iter().copied().collect(), floor, by_root: false, saves: false, held: None, lacks: list, passed: HashMap::new(), tried: HashMap::new(), turn: 0, last_view: None, since: None, paced: now, portion: A_VIEW, choked: 0, stuck: HashMap::new(), short: BTreeSet::new(), filled: None, slots: SLOTS.0, most: SLOTS.1, room: CONTRACTS, room_at: now, spell: (CONTRACTS, now), quiet: false }
    }

    fn say(&self, i: usize, what: fmt::Arguments<'_>) {
        if !self.quiet {
            println!("{}: {what}", self.sides[i].name);
        }
    }

    fn manners(&self, i: usize) -> MutexGuard<'_, Manners> {
        self.sides[i].manners.lock().unwrap()
    }

    fn holds(&self, a: &Address) -> bool {
        self.held.as_ref().is_some_and(|h| h.contains(a))
    }

    /// How many contracts are held for the door at the most.
    pub fn room(&self) -> usize {
        self.room.min(self.spell.0)
    }

    /// How many slots that are not held yet side `i` is asked for at the most, of contracts that are. (Where a block waits for too
    /// long: none. A view comes first.)
    pub fn slots(&self, i: usize, now: Instant) -> usize {
        if self.plain(i, now) || self.late(now) { 0 } else { self.slots }
    }

    /// Whether side `i` is asked for such slots of this contract: not for a while where it did not give some.
    pub fn grows(&self, i: usize, a: &Address, now: Instant) -> bool {
        self.stuck.get(&(i, *a)).is_none_or(|x| now >= x.0)
    }

    /// Whether any side is.
    pub fn somewhere(&self, a: &Address, now: Instant) -> bool {
        (0..self.sides.len()).any(|i| self.grows(i, a, now))
    }

    /// Whether some side is not, for some contract: then it matters of which any are wanted (`lack`), another may give them.
    pub fn stuck(&self, now: Instant) -> bool {
        self.stuck.values().any(|x| now < x.0)
    }

    pub fn lack(&mut self, of: BTreeSet<Address>) {
        self.short = of;
    }

    /// Whether side `i` may give slots that another did not. (The more seldom the further it is behind: nobody gives a view while
    /// it is waited for.)
    fn may_fill(&self, i: usize, now: Instant) -> bool {
        let not = |a: &Address| (0..self.sides.len()).any(|j| !self.grows(j, a, now));
        let due = self.filled.is_none_or(|t| now >= t + WITHOUT + 10 * self.sides[i].lag);
        due && !self.late(now) && self.short.iter().any(|a| self.grows(i, a, now) && not(a))
    }

    pub fn last_view(&self) -> Option<Instant> {
        self.last_view
    }

    /// A view came without a question: no block waits for one.
    pub fn carried(&mut self, now: Instant) {
        (self.last_view, self.since) = (Some(now), None);
    }

    /// These are in the view that came as well, though nobody was asked for them: they are known to be as they were.
    pub fn beside(&mut self, more: impl Iterator<Item = Address>) {
        let held = self.held.get_or_insert_default();
        held.extend(more);
        self.lacks.retain(|a| !held.contains(a));
    }

    /// Whether nothing came of the last question to side `i`.
    pub fn vain(&self, i: usize) -> bool {
        self.sides[i].empty > 0
    }

    /// Whether a block waits for a view for too long.
    fn late(&self, now: Instant) -> bool {
        self.since.is_some_and(|t| now.saturating_duration_since(t) > WITHOUT)
    }

    /// Whether the last view is not old.
    fn lately(&self, now: Instant) -> bool {
        self.last_view.is_some_and(|t| now.saturating_duration_since(t) < OLD)
    }

    /// Whether side `i` is not asked for this contract at present: it did not give it, or that was too much for it.
    pub fn passes(&self, i: usize, a: &Address, now: Instant) -> bool {
        self.passed.get(&(i, *a)).is_some_and(|p| p.until > now)
    }

    /// Whether some side is not. What only the door asked for is held only where all are: so it costs a side few of its views.
    pub fn refused(&self, a: &Address, now: Instant) -> bool {
        (0..self.sides.len()).any(|i| self.passes(i, a, now))
    }

    /// Whether some side refused it so often that it is not waited for.
    pub fn never(&self, a: &Address) -> bool {
        (0..self.sides.len()).any(|i| self.passed.get(&(i, *a)).is_some_and(|p| p.refused >= Some(4 * REFUSED.0)))
    }

    /// Whether side `i` may give some of the list that is lacking: it is not passed over for all of it. Or slots that another did not
    /// give.
    fn may_add(&self, i: usize, now: Instant) -> bool {
        self.sides[i].list_at <= now && self.held.is_some() && (self.lacks.iter().any(|a| !self.passes(i, a, now)) || self.may_fill(i, now))
    }

    /// Whether it may at all, be it later: some of that it did not refuse, though it may have been too much for it. So it is not
    /// left alone for as long as one that gives nothing that another does not.
    fn adds(&self, i: usize, now: Instant) -> bool {
        let refuses = |a: &Address| self.passed.get(&(i, *a)).is_some_and(|p| p.until > now && p.refused.is_some());
        self.held.is_some() && self.lacks.iter().any(|a| !refuses(a))
    }

    /// Whether side `i` gives all of the list that is held, as far as is known.
    fn gives(&self, i: usize, now: Instant) -> bool {
        !self.passed.iter().any(|((j, a), p)| *j == i && p.until > now && self.holds(a) && self.list.contains(a))
    }

    /// Whether side `i` gives none of what is held, there being something.
    fn gives_none(&self, i: usize, now: Instant) -> bool {
        self.held.as_ref().is_some_and(|h| !h.is_empty() && h.iter().all(|a| self.passes(i, a, now)))
    }

    /// There is nothing at all to ask side `i` for (what is held for the door is not wanted any more): so the next time it is what
    /// is lacking of the list, but for what it refuses and another may give.
    pub fn nothing(&mut self, i: usize, now: Instant) {
        self.turn += 1;
        let others = self.another(i, now);
        self.passed.iter_mut().filter(|((j, _), p)| *j == i && (p.refused.is_none() || !others)).for_each(|(_, p)| p.until = p.until.min(now));
        let s = &mut self.sides[i];
        (s.last, s.asked, s.ready, s.plain, s.list_at) = (self.turn, now, now + SOON.0, false, s.list_at.min(now));
    }

    /// Whether a side beside `i` gives views and is not known not to give this contract.
    fn elsewhere(&self, i: usize, a: &Address, now: Instant) -> bool {
        self.sides.iter().enumerate().any(|(j, s)| j != i && s.views > 0 && !self.passes(j, a, now))
    }

    /// The sides beside `i` that give views at present.
    fn others(&self, i: usize, now: Instant) -> impl Iterator<Item = &Side> {
        // (by what came of the last times it was asked, however long ago: the slower of two is asked for few. One whose last word
        // was "less often" gives none just now, nor one that is left alone for longer than a moment: were it counted, two that
        // refuse the same would each be left alone for the other's sake)
        let well = move |j: usize, s: &Side| s.views > 0 && s.empty < 3 && s.none == 0 && s.row == 0 && s.fails == 0 && s.ready <= now + s.pace.max(SOON.1) && self.gives(j, now) && !self.manners(j).rests(For::Views, now);
        self.sides.iter().enumerate().filter(move |(j, s)| *j != i && well(*j, s)).map(|x| x.1)
    }

    fn another(&self, i: usize, now: Instant) -> bool {
        self.others(i, now).next().is_some()
    }

    /// Whether one of them gives views about as soon as `i`: what is too much for `i` can go there, and is not lost by it.
    fn as_soon(&self, i: usize, now: Instant) -> bool {
        let cost = |s: &Side| s.lag.as_secs_f64() * 1e3 + s.took;
        self.others(i, now).any(|s| cost(s) <= 2.0 * cost(&self.sides[i]) + 100.0)
    }

    /// Whether it is time to look at side `i`: it is not known how it is with it; or how far it is behind, if it does not say "less often".
    fn looks(&self, i: usize, now: Instant) -> bool {
        let s = &self.sides[i];
        (s.doubt || s.look_at <= now) && (s.doubt || s.none > 0 || s.misses > 2 || s.lag > EARLY && s.word_at.is_none_or(|t| now.saturating_duration_since(t) > 2 * LATER))
    }

    /// The side that is to be looked at now, if one is, where nobody has to be asked for a view: so none has to wait for that later.
    pub fn look(&mut self, now: Instant) -> Option<Turn> {
        let ready = |i: &usize| self.sides[*i].ready <= now && !self.sides[*i].looking && !self.manners(*i).rests(For::Views, now);
        let side = (0..self.sides.len()).find(|i| self.looks(*i, now) && ready(i) && (!self.gives_none(*i, now) || self.may_add(*i, now)))?;
        self.sides[side].looking = true;
        self.turn += 1;
        Some(Turn { side, look: true, early: false, trial: false })
    }

    /// The side to ask next, if it is ready: the one that would be the first to have a view whole -- one that will be ready in a
    /// moment may be sooner than a slow one that is, unless it is left alone for something. `waits`: when the first block was
    /// heard that no view is of yet, if there is one.
    pub fn next(&mut self, now: Instant, waits: Option<Instant>) -> Option<Turn> {
        let late = self.late(now);
        // (after "less often" slowly: were it as before while the rest it was given still counts, each would be twice the last)
        let eases = EASES.powf(now.saturating_duration_since(self.paced).as_secs_f64());
        self.paced = now;
        for s in &mut self.sides {
            s.pace = s.pace.mul_f64(eases).max(self.floor);
            if late {
                // (who was left alone for longer because another gave the views is asked as soon as one that is alone)
                s.ready = s.ready.min(s.asked + LONGEST.2).max(s.hold);
                s.manners.lock().unwrap().alone(now);
            }
        }
        // (one that refused all there is is asked for it again now and then, where nobody else gives anything)
        for i in (0..self.sides.len()).filter(|i| late && self.gives_none(*i, now)).collect::<Vec<_>>() {
            let again = self.sides[i].asked + LONGEST.1;
            self.passed.iter_mut().filter(|((j, _), _)| *j == i).for_each(|(_, p)| p.until = p.until.min(again));
        }
        let (sides, floor) = (&self.sides, self.floor);
        let n = 0..sides.len();
        let rests: Vec<bool> = n.clone().map(|i| self.manners(i).rests(For::Views, now)).collect();
        let gives: Vec<bool> = n.clone().map(|i| self.gives(i, now)).collect();
        // (one that is asked rarely, or has the blocks late, gives no view in time)
        let often = |i: usize| sides[i].pace < WITHOUT || sides[i].pace <= floor;
        let due = |i: usize| sides[i].doubt || sides[i].look_at <= now;
        // (nor is one asked for a view that was seen to have none of the last blocks, before it is seen to have one)
        let stands = |i: usize| sides[i].none > 0 && !due(i);
        let ready = |i: usize| sides[i].ready <= now && !rests[i] && !stands(i) && !sides[i].looking;
        let soon = |i: usize| sides[i].fails == 0 && sides[i].ready <= now + sides[i].pace && !rests[i] && !stands(i) && !sides[i].looking;
        // one that does not give all of the list that is held is asked where none does in time, or where a block waits for too long
        let any = late || !n.clone().any(|i| gives[i] && often(i) && sides[i].lag < WITHOUT);
        // (but not for nothing at all: a view of that would push out what is held)
        let some = |i: usize| !self.gives_none(i, now) || self.may_add(i, now);
        let all: Vec<usize> = n.clone().filter(|i| (any || gives[*i]) && (ready(*i) || soon(*i)) && some(*i)).collect();
        // then each in its turn, if it may have a block for us; and now and then all the same, to know how it is (the longer that
        // takes the more seldom: nobody else gives a view meanwhile)
        let rare = |s: &Side| now.saturating_duration_since(s.asked) >= Duration::from_secs_f64((TRIAL.0 * f64::from(1 << s.trials.min(9))).min(TRIAL.1 * s.took / 1e3));
        let there = |i: &usize| ready(*i) && if late { waits.is_some_and(|t| t + sides[*i].lag <= now) } else { sides[*i].lag <= EARLY && rare(&sides[*i]) };
        let cost = |i: usize| (sides[i].ready.saturating_duration_since(now) + sides[i].lag).as_secs_f64() * 1e3 + sides[i].took;
        // (where it is late whoever would be the first comes first; and who was asked since, after all who were not)
        let order = |i: usize| match self.since.filter(|t| late && sides[i].asked < *t + WITHOUT) {
            Some(_) => (0, sides[i].took),
            None => (1, sides[i].last as f64),
        };
        let oldest = if late || self.turn % TRIES == TRIES - 1 { all.iter().copied().filter(there).min_by(|a, b| order(*a).partial_cmp(&order(*b)).unwrap()) } else { None };
        let best = oldest.or_else(|| all.iter().copied().min_by(|a, b| cost(*a).total_cmp(&cost(*b))).filter(|i| ready(*i)));
        let mut turn = best.map(|side| Turn { side, look: false, early: false, trial: oldest.is_some() && !late });
        // who is to be looked at goes before all: the views do not wait for that
        if let Some(side) = n.clone().find(|i| ready(*i) && self.looks(*i, now) && some(*i)) {
            turn = Some(Turn { side, look: true, early: false, trial: false });
        } else if !turn.is_some_and(|t| self.may_add(t.side, now)) {
            // what is lacking of the list and this one does not give another may: that has its turn before it
            // (one that is to be asked without anything new has that behind it when it was not asked at all for a while)
            let new = |i: usize| !self.plain(i, now) || now >= sides[i].asked + LONGEST.1;
            let other = |i: &usize| gives[*i] && ready(*i) && self.may_add(*i, now) && new(*i) && often(*i) && (due(*i) || sides[*i].seen && sides[*i].lag < WITHOUT);
            turn = n.clone().find(other).map(|side| Turn { side, look: due(side), early: true, trial: false }).or(turn);
        }
        // (none of those that give all of it is asked soon: so the block waits for one that does not)
        if turn.is_none() && waits.is_some() && !n.clone().any(|i| gives[i] && soon(i)) {
            self.since.get_or_insert(now);
        }
        if let Some(t) = turn {
            let s = &mut self.sides[t.side];
            (s.looking, s.plain) = (t.look, s.plain && (t.look || !t.early));
            s.trials = if t.trial { s.trials + 1 } else { s.trials * t.look as u32 };
            self.turn += t.look as u64;
        }
        turn
    }

    /// Whether side `i` may bear few questions: it failed, or said "less often" of late.
    fn weak(&self, i: usize, now: Instant) -> bool {
        self.sides[i].fails > 0 || self.sides[i].word_at.is_some_and(|t| now.saturating_duration_since(t) < 2 * LATER)
    }

    /// Of which blocks side `i` is asked whether it has them, when it is looked at: heard so long ago, the oldest first.
    pub fn ages(&self, i: usize, now: Instant) -> Vec<Duration> {
        let s = &self.sides[i];
        let few: &[Duration] = if self.weak(i, now) { &FEW_AGES } else { &AGES };
        // (it stands by, and was that far behind or somewhat less, but not as little as this: so it is asked about two between as well)
        let known = !s.doubt && s.none == 0 && s.lag > EARLY && !s.less.is_zero() && s.less < s.lag && s.lag < few[0];
        match s.most.filter(|_| s.finer > 0) {
            Some(m) => (0..6).map(|k| m - m.saturating_sub(s.less) * k / 5).collect(),
            None if known => {
                let between = (0..3).map(|k| s.lag - (s.lag - s.less) * k / 3);
                few[..1].iter().copied().chain(between).chain(few.iter().copied().filter(|a| *a <= s.less)).collect()
            }
            None => few.to_vec(),
        }
    }

    /// Side `i` was looked at: which of the last blocks it has, the first heard first, each with how long ago that was; or why it
    /// did not say. That took so many ms. (None were heard yet: it is looked at in a moment.)
    pub fn looked(&mut self, i: usize, got: Result<Vec<(Duration, Has)>, Miss>, took: f64, now: Instant) {
        let (others, adds, turn, late, lately) = (self.another(i, now), self.adds(i, now), self.turn, self.late(now), self.lately(now));
        let by_root = self.by_root;
        // (the view comes a second later then: many a side counts by the second, and the look would be missing for it)
        let rest = if self.weak(i, now) { SOON.0 } else { Duration::ZERO };
        let s = &mut self.sides[i];
        (s.looking, s.hold) = (false, now + rest);
        let (finer, mut got) = (std::mem::take(&mut s.finer), got);
        // it has blocks, and of those that were asked of it proves none: some no more, the others not yet. So it is looked at again,
        // of those between. If there is nothing it is of no more use than one that says nothing
        if let Some(gone) = got.as_ref().ok().filter(|ages| ages.iter().all(|x| x.1 != Has::It)).and_then(|ages| ages.iter().rev().find(|x| x.1 == Has::NoMore)).map(|x| x.0) {
            let lack = got.iter().flatten().find(|x| x.0 < gone).map_or(Duration::ZERO, |x| x.0);
            if by_root {
                // (so that is what it proves: its newest, one between these two. It is well, and is asked for that)
                (s.doubt, s.seen, s.well, s.misses, s.none, s.look_at) = (false, true, true, 0, 0, now + LOOKS);
                (s.ready, s.took, s.lag) = (s.ready.max(now + rest), (s.took / 2.0).max(took), lack);
                self.newest(i);
                return;
            }
            (s.less, s.most) = (lack, Some(gone));
            if finer < 4 && gone - lack > Duration::from_millis(50) {
                (s.finer, s.doubt, s.ready) = (finer + 1, true, now + rest.max(Duration::from_millis(50)));
                return;
            }
            (s.less, s.most, got) = (Duration::ZERO, None, Err(Miss::TooOld));
        }
        let ages = match got {
            Ok(ages) if ages.is_empty() => {
                s.ready = now + Duration::from_millis(100);
                return;
            }
            Ok(ages) => ages,
            Err(m) => {
                (s.doubt, s.seen, s.misses, s.look_at, s.last, s.asked) = (true, false, 0, now + LATER, turn, now);
                if m == Miss::Slower {
                    self.counts(i, now);
                    let (next, left) = self.slower(i, others && !adds, Because::Views, now);
                    self.sides[i].ready = now + next;
                    self.say(i, format_args!("{m}, to the smallest of questions: asked again in {} ms", left.unwrap_or(next).as_millis()));
                } else {
                    (s.failed, s.fails) = (s.failed + 1, s.fails + 1);
                    let rest = failing(s.fails, others, adds, lately);
                    s.ready = now + rest.saturating_sub(Duration::from_secs_f64(took / 1e3));
                    self.say(i, format_args!("{m}, to the smallest of questions: asked that once in {} s", rest.as_secs()));
                }
                return;
            }
        };
        // (it is well again, after looks that said nothing: so what it may add is asked of it at once)
        if !s.seen {
            (s.list_at, s.plain) = (s.list_at.min(now), false);
        }
        // (it has a block and not one that is older: several machines answered, and one of them is behind the others)
        if let Some(k) = ages.iter().rposition(|x| x.1 == Has::It) {
            s.even = if ages[..k].iter().any(|x| x.1 == Has::Not) { 0 } else { s.even + 1 };
        }
        // (it was asked too soon again and again: whatever this look says, that is not made less now. Nor where its machines differ:
        // this may be the word of the quickest alone. So it is looked at some times more)
        let mixed = s.even < EVEN && s.mixed.is_some_and(|t| now.saturating_duration_since(t) < FEWER);
        let often = s.misses > 2 || mixed;
        // (what takes longer than so is no faster for a view; and what is quick may be so again)
        (s.doubt, s.seen, s.misses, s.ready, s.took) = (false, true, 0, s.ready.max(now + rest), (s.took / 2.0).max(took));
        s.well = true;
        // (it is there: so the next that goes wrong is one, and not one more of many)
        if !others {
            s.fails = s.fails.min(1);
        }
        // the oldest it proves; the oldest of the younger ones that it has not yet, and the youngest it proves that is older than that
        // (a younger one may be there all the same: several machines answered, and one of them is behind the others); and the
        // youngest of the older ones that it proves no more
        let oldest = ages.iter().find(|x| x.1 == Has::It).map(|x| x.0);
        let lack = ages.iter().find(|x| x.1 == Has::Not && oldest.is_none_or(|h| x.0 < h)).map(|x| x.0);
        let have = ages.iter().rev().find(|x| x.1 == Has::It && lack.is_none_or(|l| x.0 > l)).map(|x| x.0);
        let gone = ages.iter().rev().find(|x| x.1 == Has::NoMore && have.is_none_or(|h| x.0 > h)).map(|x| x.0);
        let was = s.lag;
        match have {
            // (none of them: it stands still, or all that were heard are too young for it)
            None => {
                (s.none, s.last, s.less, s.most) = (s.none + 1, turn, ages[0].0, None);
                s.lag = s.lag.max(ages[0].0 * 4 / 3).min(LATEST);
                s.look_at = now + secs(s.none.saturating_sub(3).clamp(1, if late || !others { 2 } else { 15 }) as u64);
                if s.none == 5 {
                    self.say(i, format_args!("it has none of the last blocks, nor one that was heard {} s ago: asked for nothing else until it has one", ages[0].0.as_secs()));
                }
            }
            Some(h) => {
                // (where blocks are far apart the youngest it has may be much older than it is behind. And of one that had none of
                // them until now it is not known how far it is behind, whatever was thought)
                let anew = std::mem::take(&mut s.none) > 0;
                // (somewhere between these two. If a block waits for a view already, it is asked for one that it surely has)
                // (what it lacked before counts as well, if that is younger than what it has now: whatever it had not at an older age is
                // long ago)
                s.less = lack.unwrap_or_default().max(if s.less < h || often { s.less } else { Duration::ZERO });
                s.most = gone.into_iter().chain(s.most.filter(|m| Some(*m) > oldest)).min().filter(|m| *m > s.less);
                let less = s.less;
                if anew && lack.is_none() {
                    // (it has all of them again: then it may be as it was)
                    s.lag = s.lag.min(s.fine.0.max(less));
                }
                s.lag = match (lack.filter(|_| s.lag < less || anew), s.most) {
                    (None, Some(m)) if lack.is_none() => between(less, m.min(h), 1),
                    (None, _) => s.lag.min(h),
                    (Some(_), Some(m)) => between(less, m.min(h), 1),
                    (Some(_), None) if late => h,
                    // (one that may have them just in time is asked just in time)
                    (Some(_), None) => h.min(less * 5 / 3).min(if less < WITHOUT { WITHOUT - Duration::from_millis(100) } else { LATEST }),
                };
                s.lag = if often && !anew { s.lag.max(was) } else { s.lag }.min(LATEST);
                // (it proves older ones beside its newest, by now: so it is asked for one by its hash again. How old they are says
                // nothing of that: it may be behind)
                s.newest &= oldest.is_none_or(|t| t < h + EARLY);
                s.most = s.most.filter(|_| !s.newest);
                s.look_at = now + if s.lag > was || mixed && s.even > 0 { secs(1) } else { LOOKS };
            }
        }
    }

    /// How long to wait before side `i` is asked, if it is asked for its newest block. None: nobody says which blocks there are, so
    /// it is not asked for that now. It had its turn all the same: another may prove the last one that was heard. `first`: the first
    /// block that a view is wanted of.
    pub fn beat(&mut self, i: usize, first: u64, rhythm: impl FnOnce() -> Option<Rhythm>, clock: u64, now: Instant) -> Option<Duration> {
        let Some(r) = Some(()).filter(|_| self.sides[i].newest).and_then(|_| rhythm()) else { return Some(Duration::ZERO) };
        if !r.silent(clock) {
            return Some(self.sides[i].beat.wait(&r, clock, first));
        }
        self.turn += 1;
        let rest = if self.another(i, now) { SOON.0 } else { Duration::from_millis(100) };
        let s = &mut self.sides[i];
        (s.last, s.asked, s.ready) = (self.turn, now, now + rest);
        None
    }

    /// Side `i` is asked for its newest block from now on, whichever that is.
    fn newest(&mut self, i: usize) {
        let s = &mut self.sides[i];
        (s.less, s.most, s.olds) = (Duration::ZERO, None, 0);
        if !std::mem::replace(&mut s.newest, true) {
            self.say(i, format_args!("it proves the state after its newest block, and after no other: so it is asked for that one, whichever it is"));
        }
    }

    /// Whether side `i` is asked for a block heard `age` ago, the newest that it may have. Not where it did not prove one as old any
    /// more: the next is about to come. (If none comes for a second this one may be its newest still.)
    pub fn fresh(&self, i: usize, age: Duration) -> bool {
        self.sides[i].most.is_none_or(|m| age < m || age > m + SOON.0)
    }

    /// Of the list, what side `i` is asked for beside what is held: all that is lacking at once, or as much as was not too much.
    /// Those that it was never asked for come first, then who has waited the longest: each has its turn. And how many contracts
    /// that only the door asked for may come with these: none before the list is whole, but for what this side refuses.
    pub fn lacking(&self, i: usize, now: Instant) -> (Vec<Address>, usize) {
        let passed = |a: &Address| self.passed.get(&(i, *a));
        let mut lacks = self.lacks.clone();
        lacks.sort_by_key(|a| (self.passes(i, a, now), self.tried.get(&(i, *a))));
        let next = lacks.iter().filter(|a| !self.passes(i, a, now)).count();
        let whole = lacks.iter().all(|a| passed(a).is_some_and(|p| p.refused.is_some() && p.until > now));
        let plain = self.plain(i, now);
        lacks.truncate(match self.held {
            None => self.portion.min(next).max(1),
            Some(_) if plain || now < self.sides[i].list_at => 0,
            Some(_) => self.portion.max(1).min(next),
        });
        (lacks, if whole && !plain && self.held.is_some() { self.portion } else { 0 })
    }

    /// Whether side `i` is asked for the next view without anything new. (If that leaves something to ask it for.)
    pub fn plain(&self, i: usize, now: Instant) -> bool {
        self.sides[i].plain && !self.gives_none(i, now)
    }

    /// Side `i` is asked for a view: of `jobs` contracts, `new` among them, and so many new `slots` of the others, of a block heard
    /// `age` ago; `beside`: how many are held only because the door asked for them; `wants`: whether the door waits for something.
    #[allow(clippy::too_many_arguments)]
    pub fn asks(&mut self, turn: Turn, age: Duration, jobs: usize, new: &[Address], grown: BTreeMap<Address, usize>, beside: usize, wants: bool, now: Instant) -> Asked {
        self.since.get_or_insert(now);
        self.turn += 1;
        let slots = grown.values().sum();
        let (i, listed) = (turn.side, new.iter().any(|a| self.list.contains(a)));
        self.tried.extend(new.iter().filter(|a| self.list.contains(*a)).map(|a| ((i, *a), self.turn)));
        self.filled = if turn.early { Some(now) } else { self.filled };
        self.manners(i).last[For::Views as usize] = Some(now);
        Asked {
            turn,
            age,
            jobs,
            fresh: new.len(),
            alone: new.first().copied().filter(|a| new.len() == 1 && self.list.contains(a)),
            beside,
            listed: self.list.iter().filter(|a| self.holds(a) && !self.passes(i, a, now)).count() + new.iter().filter(|a| self.list.contains(*a)).count(),
            slots,
            grown: grown.into_keys().collect(),
            more: !self.plain(i, now) && (wants || self.held.is_some() && listed || slots > 0),
            // (who is well by the books gives none in time, if a block waits for too long)
            others: !self.late(now) && self.another(i, now),
            as_soon: self.as_soon(i, now),
            partly: false,
        }
    }

    /// How long the side whose turn it is is waited for, `new` slots being asked for beside what is held. (Nothing else goes on
    /// meanwhile: one that failed lately, or is only tried, is not waited for long where another is well, unless it may give what
    /// that one does not. But after a break, and at the start, there is more to prove than a view has otherwise, whoever is asked:
    /// where there is another the first try is half as long.)
    pub fn patience(&self, turn: Turn, new: usize, now: Instant) -> Duration {
        let i = turn.side;
        // (as many as it is thought to give in that time, if that is few. One or two more are none of that)
        let much = new > 200 || new > 0 && self.slots < SLOTS.0 && 2 * new >= self.slots || !self.lately(now);
        let s = &self.sides[i];
        // (if there are others: until they are asked in turn, or twice as long as it took the last time. And then as long as some
        // hold a question before they say why; more only now and then, if it gave none for long)
        let most = match self.since.unwrap_or(now) + WITHOUT {
            _ if self.sides.len() == 1 => 10.0,
            t if t > now => (t - now).as_secs_f64().max(1.0).max(2.0 * s.fine.1 / 1e3),
            _ if s.empty > 0 && s.empty % 5 != 4 => PAUSE.as_secs_f64().max(2.0 * s.fine.1 / 1e3),
            _ => 10.0,
        };
        Duration::from_secs_f64(f64::min(most, if much {
            if self.sides.len() > 1 && s.fails == 0 { 5.0 } else { 10.0 }
        } else if (s.fails > 0 || turn.trial) && !self.may_add(i, now) && self.another(i, now) {
            2.0
        } else {
            // (one that is slow and has no other beside it has the time for two or three rounds)
            let long = if self.another(i, now) { 0.0 } else { (3.0 * s.took / 1e3).min(10.0) };
            // (and one that gave none the last times that it was asked before its turn is not waited for as long again)
            (6.0 * s.took / 1e3).clamp(1.0, if turn.early && s.early > 1 { PAUSE.as_secs_f64() } else { 6.0 }).max(long)
        }))
    }

    /// Whether the view may be without this contract, if so many are not given, this one among them: if it is new, or only the
    /// door asked for it. One of the list that is held only if the block waited for too long; or this side refused it before, or
    /// failed to give it again and again, and no other gives it, or there is more of the list in this view than is held now. (And
    /// never where slots of it that are new were asked for: it may be these. The next view is without them.)
    pub fn may(&self, q: &Asked, a: &Address, lost: usize, now: Instant) -> bool {
        let i = q.turn.side;
        let refused = || self.passed.get(&(i, *a)).is_some_and(|p| p.refused.is_some() || p.times + 1 >= TIMES);
        let more = || q.listed > self.list.iter().filter(|a| self.holds(a)).count() + lost;
        !self.holds(a) || !self.list.contains(a) || !q.grown.contains(a) && (self.late(now) || refused() && (!self.elsewhere(i, a, now) || more()))
    }

    /// Side `i` did not give one contract: it is not asked for it for a while, and for longer each time that it `refuses` it;
    /// the others go on. Was it only too much beside what is held, no other of the list is asked of that side either for that
    /// while: the next would be too.
    fn pass_over(&mut self, i: usize, one: Address, m: &Miss, refuses: bool, now: Instant) {
        let held = self.held.as_ref().map_or(0, |h| h.len());
        let p = self.passed.entry((i, one)).or_insert(Passed { until: now, refused: None, times: 0, thin: false });
        if refuses {
            p.refused = Some(p.refused.map_or(REFUSED.0, |d| (2 * d).min(REFUSED.1)));
        }
        let rest = p.refused.filter(|_| refuses).unwrap_or(LATER);
        (p.until, p.thin) = (now + rest, false);
        if !refuses && held > 0 {
            self.sides[i].list_at = now + LATER;
        }
        if (refuses || held > 0) && self.list.contains(&one) {
            self.say(i, format_args!("0x{}, of the list, beside the {held} contracts held: {m}. It is asked for that again in {} s", hex(&one), rest.as_secs()));
        }
        // (what only the door asked for and was refused long ago is forgotten)
        self.passed.retain(|(_, a), p| self.list.contains(a) || p.until + REFUSED.1 > now);
    }

    /// What side `i` did not give, or not truly, of a view of which it gave the rest (`out`, with why): that is about these, and
    /// not about the side. It is not asked for them for a while; for one of the list that is held not before that failed `TIMES`
    /// in a row, or if it did before (and not where it was asked for new slots of it as well, `grown`: it may be only these). Returns
    /// how often in a row such a one failed that is yet to be asked for again.
    fn not_given(&mut self, i: usize, out: &BTreeMap<Address, Miss>, grown: &BTreeSet<Address>, now: Instant) -> u32 {
        // (in a row: what was given meanwhile begins anew)
        self.passed.iter_mut().filter(|((j, a), _)| *j == i && !out.contains_key(a)).for_each(|(_, p)| p.times = 0);
        let mut again = 0;
        for (a, m) in out {
            let must = self.list.contains(a) && self.holds(a);
            if must && grown.contains(a) {
                continue;
            }
            let p = self.passed.entry((i, *a)).or_insert(Passed { until: now, refused: None, times: 0, thin: false });
            p.times += 1;
            if must && p.refused.is_none() && p.times < TIMES {
                again = again.max(p.times);
            } else {
                self.pass_over(i, *a, m, true, now);
            }
        }
        if !out.is_empty() {
            let (s, lies) = (&mut self.sides[i], out.values().any(|m| matches!(m, Miss::False(_))));
            (s.lied, s.failed) = (s.lied + lies as u64, s.failed + !lies as u64);
        }
        again
    }

    /// A view came, of these contracts, in `took` ms; it was made without `out`.
    pub fn came(&mut self, q: &Asked, got: BTreeSet<Address>, out: &BTreeMap<Address, Miss>, took: f64, now: Instant) {
        let i = q.turn.side;
        self.not_given(i, out, &q.grown, now);
        let (s, floor) = (&mut self.sides[i], self.floor);
        // (one that said "less often" was not spared anything)
        let spared = (s.spared + now.saturating_duration_since(s.asked)).saturating_sub(s.pace).min(SPARED.0 * s.pace);
        s.spared = if self.saves && s.pace <= floor { spared } else { Duration::ZERO };
        let sooner = s.spared.min(s.pace.saturating_sub(SPARED.1));
        (s.last, s.asked, s.ready) = (self.turn, now, now + s.pace - sooner);
        s.views += 1;
        s.gave = s.gave.max(self.list.iter().filter(|a| got.contains(*a)).count());
        // (it had this one: so it may be asked for the next a little sooner. By less at first, or every fifth question would be too
        // soon again. A fortieth: one that was far behind for a while is soon asked as early as before. But not much sooner than it
        // had any: where blocks are seconds apart, and come in step with the views, that is not tried)
        (s.young, s.good) = ((s.young * 257 / 256).min(q.age), (s.good + 1).min(20));
        // (and where it soon proves a block's state no more: not at all, before twenty went well)
        (s.less, s.most) = (s.less.min(q.age), s.most.filter(|m| *m > q.age && s.good < 20));
        let least = s.young.saturating_sub((s.young / 20).max(Duration::from_millis(50)));
        if s.lag > least && s.most.is_none() {
            s.lag = s.lag.saturating_sub(Duration::from_millis(12).max(s.lag / 40) * s.good / 20).max(least);
        }
        // (and by half each time, until there is one that it has not yet)
        if s.less.is_zero() && s.most.is_none() {
            s.lag = s.lag.min(s.young / 2);
        }
        // (what they took is what it took longer than it does otherwise. Four times as many at the most; and where fewer were
        // lacking than there might have been, that says nothing of more)
        if 2 * q.slots >= self.slots {
            let long = (took - s.took).max(1.0);
            self.most = (self.most + self.most / 8).min(SLOTS.1);
            self.slots = ((q.slots as f64 * (SLOTS_IN / long).min(4.0)) as usize).clamp(SLOTS.2, self.most);
        }
        // (after a failure: as slow as it then was, until it is seen to be fast again. Of one that is asked for its newest block, what
        // came to nothing before this counts too: so much of the others' time a view of it takes)
        let all = (took + std::mem::take(&mut s.spent)).min(10.0 * took);
        s.took = 0.8 * s.took.min(4.0 * all) + 0.2 * all;
        (s.fails, s.early, s.well, s.fine) = (0, 0, false, (s.lag, took));
        // (many a "less often" in a row say no more of how often it may be asked than one)
        if s.row > 0 {
            s.pace = s.pace.min((2 * s.before).max(SOON.0));
        }
        // (asked too soon every other time is too soon again and again)
        s.misses = if s.good > 3 { 0 } else { s.misses };
        (s.empty, s.olds, s.row, s.cut, s.plain) = (0, 0, 0, false, false);
        if q.more {
            self.choked = 0;
        }
        for a in q.grown.iter().filter(|a| got.contains(*a)) {
            self.stuck.remove(&(i, *a));
        }
        if q.fresh > 0 || self.portion == 0 {
            self.portion = (2 * self.portion + 1).min(A_VIEW);
        }
        // what this side gave now it gives, whatever it did before: but of one that is new its slots are still to come. And where
        // it gave one more of the list, others are not too much for it any more
        let held = self.held.take();
        let had = |a: &Address| held.as_ref().is_some_and(|h| h.contains(a));
        let more = self.lacks.iter().any(|a| got.contains(a));
        self.lacks = self.list.iter().filter(|a| !got.contains(*a)).copied().collect();
        self.passed.retain(|(j, a), p| {
            if *j == i && got.contains(a) {
                (p.until, p.times) = (now, 0);
                return p.refused.is_some() && !had(a);
            }
            *j != i || p.refused.is_some() || !more
        });
        // (the list was made smaller for it, and that went well: the rest is asked for again soon)
        let mut thin = false;
        for p in self.passed.iter_mut().filter(|((j, _), p)| *j == i && p.thin).map(|x| x.1) {
            (p.until, p.thin, thin) = (p.until.min(now + AFTER), false, true);
        }
        if thin {
            self.sides[i].list_at = self.sides[i].list_at.min(now + AFTER);
        }
        if self.room < CONTRACTS && now.saturating_duration_since(self.room_at) > FEWER {
            (self.room, self.room_at) = ((2 * self.room + 1).min(CONTRACTS), now);
        }
        if self.spell.0 < CONTRACTS && now.saturating_duration_since(self.spell.1) > BY_CHANCE.1 {
            self.spell = ((2 * self.spell.0 + 1).min(CONTRACTS), now);
        }
        (self.held, self.last_view, self.since) = (Some(got), Some(now), None);
    }

    /// A view failed, and what was new in it may be why: too much for that side, or something that it does not have. The next is
    /// without anything new, and the one after it has less of it (and if the one without it fails too, it was not for that).
    /// `named`: contracts that are held and were not given, slots being asked for of them that are not, others being given: it was
    /// these slots, too many of them or one. If that is not known, and one contract alone, or slots alone, were in the way again
    /// and again, what the door wants is let go: whether that is so.
    fn without(&mut self, q: &Asked, m: &Miss, named: &[Address], now: Instant) -> bool {
        let i = q.turn.side;
        self.sides[i].plain = q.more;
        if !q.more && matches!(m, Miss::Refused(_) | Miss::False(_) | Miss::Broken(_)) {
            // (nor was it before)
            self.choked = 0;
            self.stuck.retain(|(j, _), _| *j != i);
        }
        if !named.is_empty() {
            match q.slots > SLOTS.2 {
                true => self.fewer(q.slots),
                false => named.iter().for_each(|a| self.sticks(i, *a, m, now)),
            }
            return false;
        }
        self.choked += (q.more && q.fresh < 2) as u32;
        if self.choked < 3 {
            return false;
        }
        self.choked = 0;
        if matches!(m, Miss::Slower | Miss::Silent) && !q.as_soon {
            (self.room, self.room_at) = (q.beside, now);
        }
        // (that was not for their number: one of them it does not prove, whoever wants it)
        if !matches!(m, Miss::Slower | Miss::Silent | Miss::Slow) {
            q.grown.iter().for_each(|a| self.sticks(i, *a, m, now));
        }
        true
    }

    /// So many new slots were too many for one view.
    fn fewer(&mut self, slots: usize) {
        (self.slots, self.most) = ((slots / 4).max(SLOTS.2), (slots / 2).max(SLOTS.2));
    }

    /// Side `i` did not give slots of this contract that are not held yet, and gives the others: it is asked for none of these for a
    /// while, each time for twice as long.
    fn sticks(&mut self, i: usize, a: Address, m: &Miss, now: Instant) {
        let long = self.stuck.get(&(i, a)).filter(|x| now < x.0 + x.1).map_or(REFUSED.0, |x| (2 * x.1).min(REFUSED.1));
        self.stuck.insert((i, a), (now + long, long));
        self.stuck.retain(|_, x| now < x.0 + x.1);
        self.say(i, format_args!("slots of 0x{} that are not held yet: {m}. It is asked for such again in {} s", hex(&a), long.as_secs()));
    }

    /// The chain turned while the view was proved: as if that side had not had the block.
    pub fn turned(&mut self, q: &Asked, now: Instant) {
        let s = &mut self.sides[q.turn.side];
        (s.last, s.asked, s.ready) = (self.turn, now, now + s.pace);
    }

    /// Side `i` says "less often" once more: in a row, unless the last time is long ago.
    fn counts(&mut self, i: usize, now: Instant) {
        let s = &mut self.sides[i];
        if s.row == 0 || s.word_at.is_none_or(|t| now.saturating_duration_since(t) > LATER) {
            (s.row, s.before, s.row_at) = (0, s.pace, now);
        }
        (s.row, s.word_at) = (s.row + 1, Some(now));
    }

    /// It is said of the machine, whoever asked. Whoever asks it beside the views yields first, until the view had its turn
    /// again; the second time in a row so does what the views carry for the door, whoever else asks (or a view that has become
    /// too large would be asked for again and again); the views come last. Where another gives views they lose nothing by leaving
    /// this one alone. When it is asked again; and how long the views leave it alone, if they do.
    fn slower(&mut self, i: usize, others: bool, why: Because, now: Instant) -> (Duration, Option<Duration>) {
        let another = !self.late(now) && self.another(i, now);
        let s = &mut self.sides[i];
        let mut g = s.manners.lock().unwrap();
        let (next, soon) = (s.pace.max(SOON.0), s.pace.clamp(SOON.0, SOON.1));
        let turn = soon + Duration::from_secs_f64(s.took / 1e3).min(SOON.1);
        let tires = now.saturating_duration_since(s.row_at) > 2 * ENOUGH;
        match why {
            // (it was the new ones: the next view has fewer)
            Because::New => (next, None),
            // (it is asked for less the next time, and soon)
            Because::Smaller => {
                g.yields(now, turn);
                (soon, None)
            }
            _ if tires => {
                g.tires(now);
                (next, Some(REST.0))
            }
            _ if g.yields(now, turn) => (soon, None),
            Because::Door => (next, None),
            // (nor where it answered the first questions of this very view: it bears about as much, and is asked less often)
            Because::Views | Because::Last if others || s.row > 1 && !matches!(why, Because::Last) => {
                let left = g.less_often(For::Views, now, !others);
                // (it is left alone because another gives views, for whatever else it is asked: no longer than that does)
                g.spare |= another;
                (next, left)
            }
            Because::Views | Because::Last => {
                s.pace = (s.pace * 2).clamp(SOON.0, SLOWEST);
                (s.pace, None)
            }
        }
    }

    /// No view came, for `m`; or it could not be without some of `out`. `but`: of which contracts alone `m` was said, if others were
    /// given. Whether what waits for the door is let go (it would come in and push others out).
    pub fn failed(&mut self, q: &Asked, m: &Miss, out: &BTreeMap<Address, Miss>, but: &BTreeSet<Address>, took: f64, now: Instant) -> bool {
        let i = q.turn.side;
        // whether "no such block", or its state no more, was said of something new alone, and says nothing of what this side has.
        // (Where nothing is held yet all is new: then it may be what one of the machines behind its address has not.) And whether
        // there was nothing else to ask for: then it may be for that, and the next tells, which is without it
        let first = self.held.is_none();
        let new = |a: &Address| !self.holds(a) || q.grown.contains(a);
        let odd = !first && matches!(m, Miss::NoBlock | Miss::TooOld) && !but.is_empty() && but.iter().all(new);
        let perhaps = !first && q.more && !odd && q.jobs <= q.fresh + q.grown.len();
        // whose new slots were not given, as far as is known
        let refuses = matches!(m, Miss::Refused(_) | Miss::False(_));
        let slots = |a: &&Address| out.contains_key(*a) || odd && but.contains(*a) || perhaps && refuses && out.is_empty();
        let named: Vec<Address> = q.grown.iter().filter(slots).copied().collect();
        let again = self.not_given(i, out, &q.grown, now);
        let (late, since, adds, lately) = (self.late(now), self.since, self.adds(i, now), self.lately(now));
        // (another that gave views when this one was asked gives none any more if a block waits for so long)
        let others = q.others && !late;
        // whether the view may have been too much for it, whoever else is to blame
        let whole = out.is_empty() && !matches!(m, Miss::NoBlock | Miss::TooOld | Miss::Unheard);
        if whole && q.slots > SLOTS.2 {
            self.fewer(q.slots);
        }
        let s = &mut self.sides[i];
        (s.last, s.asked, s.ready) = (self.turn, now, now + s.pace);
        if !out.is_empty() && !named.is_empty() {
            // (the next is without these)
            return self.without(q, m, &named, now);
        }
        if !out.is_empty() {
            // one of the list that is held: asked for again soon, and less soon each time; at the latest when it may be left out
            let left = since.map_or(Duration::MAX, |t| (t + WITHOUT).saturating_duration_since(now));
            let rest = secs(again as u64).min(left).max(if s.pace > self.floor { s.pace } else { s.pace.min(SOON.0) });
            (s.empty, s.fails, s.ready) = (s.empty + (again > 0) as u32, if again > 0 { s.fails + 1 } else { 0 }, now + rest);
            self.say(i, format_args!("{} contracts of a view not given: {m}: asked again in {} ms", out.len(), rest.as_millis()));
            return false;
        }
        s.empty += 1;
        // whether what is held for the door is too much of it, or the list itself
        let (mut many, mut thin, mut clear, mut yields) = (false, false, false, false);
        let alone = q.alone.filter(|_| whole);
        if whole && q.fresh > 0 {
            self.portion = q.fresh / 2;
        }
        // whether it was asked for whichever block is its newest, and that was another before it had answered; and whether that may be
        // for how much was asked for: it was so the last time as well, or there was nothing else in it but what is new
        let changed = s.newest && *m == Miss::TooOld;
        let long = changed && (perhaps || s.olds > 0);
        // (it answers small questions and not this one: nobody else giving views, it is asked for the view once more before it is
        // looked at again. Else, where every other question goes to a machine that is ill, that would be the view each time)
        let doubt = others || !std::mem::take(&mut s.well);
        s.spent += if s.newest { took } else { 0.0 };
        // (its newest block comes to nothing now and then: once more, soon. After that not before its time, whoever else is there)
        let pace = s.pace;
        let soon = move |n: u32| now + if n > 1 { pace } else { pace.min(Duration::from_millis(100)) };
        match m {
            Miss::NoBlock | Miss::TooOld if odd => {}
            Miss::TooOld if perhaps => {}
            // (that says nothing of how late it has the blocks. But again and again: is it that it has none of those that are heard?)
            Miss::Unheard => {
                (s.unheard, s.ready, s.misses) = (s.unheard + 1, soon(s.misses + 1), s.misses + 1);
                // (then it is none that gives views: the others are not kept waiting for it)
                if s.misses > 2 {
                    (s.look_at, s.fails) = (now, s.fails + 1);
                    let (times, rest) = (s.misses, failing(s.fails, others, adds, lately));
                    s.ready = now + rest;
                    self.say(i, format_args!("{m}, {times} times in a row: asked again in {} s", rest.as_secs()));
                }
            }
            Miss::NoBlock => {
                (s.late, s.good) = (s.late + 1, 0);
                // (it will have it in a moment)
                s.ready = now + s.pace.min((s.pace / 4).max(Duration::from_millis(500))).max(Duration::from_millis(50));
                (s.less, s.most, s.olds) = (q.age.max(Duration::from_millis(1)), s.most.filter(|m| *m > q.age), 0);
                s.lag = match s.most {
                    Some(m) => between(q.age, m, 1),
                    // (what it may add matters more than how old the view is: but it is asked for that only if it has the blocks in time)
                    None if q.turn.early => (s.lag + (s.lag / 4).max(Duration::from_millis(250))).min(s.lag.max(WITHOUT - Duration::from_millis(100))),
                    None => s.lag + (s.lag / 10).max(Duration::from_millis(50)) * (1 << s.misses.min(2)),
                };
                // (it gave others at that block: each call goes to one of several machines, and some are behind the others. If a look
                // made it less since the last view, that was the word of one of them)
                if !but.is_empty() {
                    (s.mixed, s.even) = (Some(now), 0);
                    s.lag = s.lag.max(if s.views > 0 { s.fine.0 } else { s.lag });
                }
                s.lag = s.lag.min(LATEST);
                s.young = s.young.max(s.lag);
                s.misses += 1;
                // (again and again: it is looked at how far it is behind)
                if s.misses > 2 {
                    s.look_at = now;
                }
            }
            // (its newest block was another by the time that all of it was answered, and what was of the one before is gone: soon
            // once more. But if that goes on it takes too long for this, or more than one machine answers: that is no way either)
            Miss::TooOld if s.newest => {
                (s.old, s.olds, s.ready) = (s.old + 1, s.olds + 1, soon(s.olds + 1));
                if s.olds > GOES_BY {
                    (s.newest, s.doubt, s.fails) = (false, true, s.fails + 1);
                    let rest = failing(s.fails, others, adds, lately);
                    s.ready = now + rest;
                    self.say(i, format_args!("its newest block was another before it had answered, {} times in a row: asked again in {} s", GOES_BY + 1, rest.as_secs()));
                }
            }
            // (it proves only its newest blocks: it is to be asked sooner, but not so soon that it had none yet. Not even those, if there
            // is nothing between the two)
            Miss::TooOld => {
                let nothing = q.age < s.less + Duration::from_millis(50);
                // (again: then it has them sooner than it once did)
                s.olds += 1;
                s.less = if nothing { Duration::ZERO } else if s.olds > 1 { s.less * 3 / 4 } else { s.less };
                if self.by_root && (s.olds > 1 || nothing) {
                    (s.old, s.good, s.ready) = (s.old + 1, 0, now + s.pace.min(Duration::from_millis(100)));
                    self.newest(i);
                    return false;
                }
                (s.old, s.good, s.most, s.lag) = (s.old + 1, 0, Some(q.age), between(s.less, q.age, s.olds));
                // (and again: it is looked at which it has)
                s.doubt |= s.olds % 3 == 0;
                if nothing || s.empty > if others { 2 } else { 8 } {
                    s.fails += 1;
                    s.ready = now + failing(s.fails, others, adds, lately);
                } else if s.olds < 3 {
                    // (for the next block, as soon as it has that)
                    s.ready = now + s.pace.min(Duration::from_millis(100));
                }
            }
            // "less often"; or nothing at all from one that answered every time: that may be the same, only later (PublicNode
            // holds such a question for three seconds first)
            Miss::Slower | Miss::Silent if *m == Miss::Slower || s.fails == 0 && s.views > 0 => {
                let (silent, small) = (*m == Miss::Silent, first && q.fresh <= 1);
                // (it says so every other time: that is as good as twice in a row)
                let again = self.sides[i].word_at.is_some_and(|t| now.saturating_duration_since(t) < LATELY.0);
                self.counts(i, now);
                // (one of the list that is new and too much beside what is held for the door goes before that. Where another gives
                // views less is held for the door only once, and not at all if the other's come about as soon)
                let s = &self.sides[i];
                let cut = (q.fresh == 0 || alone.is_some()) && q.beside > 0 && !q.as_soon && !(s.cut && others);
                // (one of the list alone is not made fewer: if somebody else asked it of late that one yields, and it is asked for
                // once more)
                let blame = self.manners(i).least(For::Views, now);
                let new = q.fresh > 0 && !small && (blame == 0 || blame == For::Door as usize && alone.is_none());
                yields = !silent && blame > 0 && s.row <= 1;
                many = cut && (s.row > 1 || again && blame == 0 || new || late);
                // (nothing is beside the list, and nobody else gives views: one that is gone gave more of the list than this one
                // bears. Or it bears less than it did: that is known when it said so for a while)
                let bare = q.fresh == 0 && (q.beside == 0 || late) && !others && !silent;
                if bare {
                    // (what was left out for this before stays so until a view comes)
                    self.passed.iter_mut().filter(|((j, _), p)| *j == i && p.thin).for_each(|(_, p)| p.until = now + LATER);
                    let asked = self.list.iter().filter(|a| self.holds(a) && !self.passes(i, a, now)).count();
                    let s = &self.sides[i];
                    thin = asked > SMALL && (now.saturating_duration_since(s.row_at) > ENOUGH || asked > s.gave && s.row > 1 || late);
                }
                self.sides[i].cut |= many;
                if silent {
                    let s = &mut self.sides[i];
                    if !new {
                        s.manners.lock().unwrap().wonders(For::Views, now);
                    }
                    (s.failed, s.fails, s.took, s.ready, s.doubt) = (s.failed + 1, 1, s.took.max(0.6 * took), now, true);
                } else {
                    let why = match () {
                        _ if new => Because::New,
                        _ if thin || many => Because::Smaller,
                        _ if cut => Because::Door,
                        _ if q.partly => Because::Last,
                        _ => Because::Views,
                    };
                    let (next, left) = self.slower(i, others && !adds, why, now);
                    let s = &mut self.sides[i];
                    if let Some(d) = left {
                        s.pace = (s.pace * 2).clamp(Duration::from_millis(400), SLOWEST);
                        let pace = s.pace.as_millis();
                        self.say(i, format_args!("{m}: left alone for {} s, then asked for a view once in {pace} ms", d.as_secs()));
                    } else {
                        (s.empty, s.ready) = (s.empty - 1, now + next);
                        self.say(i, format_args!("{m}: asked again in {} ms", next.as_millis()));
                    }
                }
            }
            // (one that was answering, and slowly, is given the time, and nobody yields)
            Miss::Slow if s.fails == 0 && s.views > 0 => (s.failed, s.fails, s.took, s.ready, s.doubt) = (s.failed + 1, 1, s.took.max(0.6 * took), now, true),
            // (nothing at all was given. It may be for the new ones all the same: the next view is without them, or has fewer. Where
            // another gives views it is that one's meanwhile; else it is asked for soon. Where there is no view yet each is a trial
            // of its own: soon at first)
            Miss::Refused(_) | Miss::False(_) if q.fresh > 0 || perhaps => {
                (s.failed, s.lied) = (s.failed + matches!(m, Miss::Refused(_)) as u64, s.lied + matches!(m, Miss::False(_)) as u64);
                let rest = match first {
                    false if others => s.pace.max(secs(3)),
                    false => s.pace,
                    true => secs(1u64 << (s.fails / 2).min(6)).min(if others { LONGEST.0 } else { LONGEST.2 }),
                };
                s.fails += first as u32;
                s.ready = now + rest;
                let new = q.fresh + q.grown.len();
                self.say(i, format_args!("{new} contracts new in a view, or with slots that are: {m}: asked again in {} ms", rest.as_millis()));
            }
            Miss::False(_) => {
                s.lied += 1;
                s.ready = now + secs(60);
                self.say(i, format_args!("{m}: left alone for a minute"));
            }
            // (it failed)
            _ => {
                (s.failed, s.fails, s.took, s.doubt) = (s.failed + 1, s.fails + 1, s.took.max(took), doubt);
                let rest = failing(s.fails.saturating_sub(matches!(m, Miss::Silent | Miss::Slow) as u32).max(1), others, adds, lately);
                s.ready = now + rest;
                self.say(i, format_args!("{m}: left alone for {} s{}", rest.as_secs(), if late { ", as the others are" } else { "" }));
            }
        }
        // (an answer that takes longer than a block is the newest comes to nothing however often it is asked for: so the next is without
        // what is new, and then half of that comes; and where nothing was new, without half of what is held for the door)
        if long && q.fresh > 0 {
            self.portion = q.fresh / 2;
        }
        if long && q.slots > SLOTS.2 {
            self.fewer(q.slots);
        }
        if whole || odd || perhaps || long {
            clear = self.without(q, m, &named, now);
        }
        if long {
            self.sides[i].plain = true;
            if q.fresh == 0 && q.slots == 0 && q.beside > 0 && self.sides[i].olds >= BY_CHANCE.0 {
                // (what was cut for "less often" keeps its own time)
                (self.spell, clear) = ((if late { 0 } else { q.beside / 2 }, now), true);
            }
        }
        // (all it was asked for was refused, and nobody else gives a view: it may give what is not held of the list)
        if refuses && q.fresh == 0 && !perhaps && !others {
            let held = self.held.take().unwrap_or_default();
            self.passed.iter_mut().filter(|((j, a), p)| *j == i && !p.thin && !held.contains(a)).for_each(|(_, p)| p.until = p.until.min(now));
            self.held = Some(held).filter(|_| !first);
            self.sides[i].list_at = now;
        }
        // (or others were left out for the view to be smaller: these instead)
        let asked: Vec<Address> = self.list.iter().filter(|a| self.holds(a) && !self.passes(i, a, now)).copied().collect();
        if refuses && !perhaps && !asked.is_empty() {
            let mut left: Vec<&mut Passed> = self.passed.iter_mut().filter(|((j, _), p)| *j == i && p.thin && p.until > now).map(|x| x.1).collect();
            if !left.is_empty() {
                left.iter_mut().take(asked.len()).for_each(|p| (p.until, p.thin) = (now, false));
                asked.iter().for_each(|a| self.pass_over(i, *a, m, true, now));
                let s = &mut self.sides[i];
                (s.ready, s.doubt) = (now + s.pace, false);
            }
        }
        if thin {
            let mut asked = asked;
            asked.sort_by_key(|a| self.passed.get(&(i, *a)).is_some_and(|p| p.refused.is_some()));
            // (a quarter where a block waits for too long already: what it bears of the rest comes back soon)
            let stay = asked.len().div_ceil(if late { 4 } else { 2 }).max(SMALL);
            for a in &asked[stay..] {
                let p = self.passed.entry((i, *a)).or_insert(Passed { until: now, refused: None, times: 0, thin: false });
                (p.until, p.thin) = (now + LATER, true);
            }
            self.sides[i].list_at = now + LATER;
            self.say(i, format_args!("{m}: it is asked for {stay} of the {} contracts of the list that are held", asked.len()));
        }
        if many {
            // or what the views bring for the door already, so that the view is half as large: the list's own come last. (Held it
            // costs a call with every view, fetched when it is asked for two in all)
            let stay = match self.sides[i].row {
                _ if late => 0,
                2.. => (q.beside / 2).min(q.beside.saturating_sub(q.jobs / 2)),
                _ => q.beside / 2,
            };
            (self.room, self.room_at, clear) = (stay, now, true);
            self.say(i, format_args!("{m}: {} of the {} contracts that only the door asked for are let go", q.beside - stay, q.beside));
        }
        // (of a side that failed before as well, or gave nothing of what is held either, that says nothing of this one)
        let down = if refuses { !first } else { *m != Miss::Slower && self.sides[i].fails > 1 };
        if let Some(a) = alone.filter(|_| !down && !many && !yields) {
            self.pass_over(i, a, m, refuses, now);
        }
        if q.turn.early && whole && q.others {
            let s = &mut self.sides[i];
            (s.list_at, s.early) = (now + LATER * (1 << s.early.min(2)), s.early + 1);
        }
        clear
    }
}

/// Why a side may have said "less often": what was new in the view; what makes the next one smaller; what is held for the door,
/// which goes the next time; the views as they are; or only the last questions of one, those before them being answered.
enum Because {
    New,
    Smaller,
    Door,
    Views,
    Last,
}

/// How long after a block was heard one is asked for it that had none of that age `less`, and proves those older than `most` no
/// more. (Nearer to the first: a block is asked for from this age on, until the next one is as old. And nearer still where it
/// said the last of these `times` in a row.)
fn between(less: Duration, most: Duration, times: u32) -> Duration {
    less + most.saturating_sub(less) / (4 * times)
}

/// How long a side is left alone after it failed `times` in a row; `others`: another gives the views; `adds`: it may give what the
/// list lacks; `lately`: views came until just now. (Then one that is alone is asked again at once each time: behind its address may
/// be a machine that is well beside one that is not.)
fn failing(times: u32, others: bool, adds: bool, lately: bool) -> Duration {
    let (first, most) = match others {
        true => (3, if adds { LONGEST.1 } else { LONGEST.0 }),
        false => (1, if lately { SOON.0 } else { LONGEST.2 }),
    };
    secs(first << times.saturating_sub(1).min(6)).min(most)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::ops::Range;

    /// Numbers that look like chance and are the same each time (splitmix64).
    #[derive(Clone)]
    struct Chance(u64);

    impl Chance {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }

        fn is(&mut self, share: f64) -> bool {
            self.within(0.0, 1.0) < share
        }

        fn within(&mut self, a: f64, b: f64) -> f64 {
            a + (b - a) * (self.next() >> 11) as f64 / (1u64 << 53) as f64
        }

        fn of<T: Copy>(&mut self, some: &[T]) -> T {
            some[(self.next() % some.len() as u64) as usize]
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Trouble {
        /// Its newest block stays the same.
        Stuck,
        Broken,
        Hangs,
        /// It says "less often" to everything.
        Tired,
        /// It has the blocks and not their state.
        Old,
        /// It answers small questions, and never one for a view.
        Heavy,
        /// Each answer takes so long.
        Slow(f64),
    }

    /// A far side as others have seen them, in made time (seconds).
    #[derive(Clone, Debug)]
    struct Made {
        takes: f64,
        /// How long after it is heard it has a block, and proves its state no more.
        behind: f64,
        window: f64,
        /// Of the machines behind its address some have the blocks so much later: which one answers is chance.
        slower: f64,
        /// So long after it has a block it can prove anything at it.
        proves: f64,
        refuses: BTreeMap<u16, Range<f64>>,
        /// Calls a second, and as many at once; and how long it holds a question before it says "less often".
        bears: Option<f64>,
        holds: f64,
        trouble: Vec<(Range<f64>, Trouble)>,
        /// Of two machines behind its address one has this trouble: every other question goes to it (or it is chance which do).
        half: Vec<(Range<f64>, Trouble)>,
        by_chance: bool,
        turn: bool,
        /// What the question it was just asked met: that trouble, and since when.
        met: Option<(f64, Trouble)>,
        /// How long a view takes for each new slot in it.
        a_slot: f64,
        /// The share of calls that fail for no reason. And of the views that need another round, of one to four calls: what one
        /// that came to nothing had found to be needed is asked for at once by the next.
        fails: f64,
        further: f64,
        /// Contracts of which alone it says what sounds as if it were of the block; how often in a row it did (after three times that
        /// is of the contract: `Far` sees to it). And those of which a slot that is not held yet is not to be had, with what it says.
        odd: BTreeMap<u16, Miss>,
        lost: BTreeMap<u16, u32>,
        slot: BTreeMap<u16, Miss>,
        /// So many slots that are not held yet it gives in one answer; the contracts with those beyond that are refused.
        body: usize,
        /// Of the machines behind its address each is given some of the calls: in this time this share goes to one that has the
        /// blocks so much later.
        split: Option<(Range<f64>, f64, f64)>,
        chance: Chance,
        has: (f64, f64),
        /// It is being asked for its newest block, whichever that is: it proves that one's state, however old it is.
        newest: bool,
        /// So many contracts it proves before the next block comes: with more that is there first, and the state gone.
        in_time: usize,
        /// Its blocks are none that anybody tells of.
        apart: bool,
    }

    impl std::fmt::Debug for Chance {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "..")
        }
    }

    fn made(takes: f64) -> Made {
        Made { takes, behind: 0.0, window: 60.0, slower: 0.0, proves: 0.0, refuses: BTreeMap::new(), bears: None, holds: 0.0, trouble: Vec::new(), half: Vec::new(), by_chance: false, turn: false, met: None, a_slot: 0.0, fails: 0.0, further: 0.0, odd: BTreeMap::new(), lost: BTreeMap::new(), slot: BTreeMap::new(), body: usize::MAX, split: None, chance: Chance(1), has: (f64::MAX, 0.0), newest: false, in_time: usize::MAX, apart: false }
    }

    impl Made {
        /// A question comes: what trouble it meets.
        fn meets(&mut self, t: f64) {
            self.turn = if self.by_chance { self.chance.is(0.5) } else { !self.turn };
            let now = |of: &[(Range<f64>, Trouble)]| of.iter().find(|x| x.0.contains(&t)).map(|x| (x.0.start, x.1));
            self.met = now(&self.trouble).or(now(&self.half).filter(|_| self.turn));
        }

        /// The newest block it has is one heard before this.
        fn sees(&mut self, t: f64) -> f64 {
            let slower = if self.slower > 0.0 && self.chance.is(0.3) { self.slower } else { 0.0 };
            self.met.filter(|x| x.1 == Trouble::Stuck).map_or(t, |x| x.0) - self.behind - slower
        }

        fn is(&self, refused: u16, t: f64) -> bool {
            self.refuses.get(&refused).is_some_and(|r| r.contains(&t))
        }

        /// What it says to `calls` calls at once, before what they ask for is looked at; and after how long, `slots` more being
        /// asked for than small questions have.
        fn says(&mut self, t: f64, wait: f64, calls: usize, slots: usize) -> (Option<Miss>, f64) {
            self.meets(t);
            let trouble = self.met.map(|x| x.1);
            match trouble {
                Some(Trouble::Hangs) => return (Some(Miss::Silent), wait),
                Some(Trouble::Broken) => return (Some(Miss::Broken("refused".into())), 0.003),
                _ => {}
            }
            let mut may = trouble != Some(Trouble::Tired);
            if let Some(most) = self.bears {
                self.has = ((self.has.0 + (t - self.has.1) * most).min(most), t);
                may &= self.has.0 >= calls as f64;
                self.has.0 -= if may { calls as f64 } else { 0.0 };
            }
            let takes = if let Some(Trouble::Slow(x)) = trouble { x } else { self.takes } + slots as f64 * self.a_slot;
            match self.holds + 0.05 {
                held if !may && held < wait => (Some(Miss::Slower), held),
                _ if !may || takes > wait => (Some(Miss::Silent), wait),
                _ => (None, takes),
            }
        }

        /// Up to when it has all that was heard, and proves it.
        fn up_to(&self, t: f64) -> f64 {
            self.trouble.iter().find(|x| x.0.contains(&t) && x.1 == Trouble::Stuck).map_or(t, |x| x.0.start) - self.behind - self.proves
        }

        /// How it is with a block heard at `block`, for one who has all up to `last`.
        fn has(&self, t: f64, block: f64, last: f64) -> Has {
            match block {
                b if b > last - self.proves => Has::Not,
                b if t - b > self.window + self.proves && !self.newest || self.met.is_some_and(|x| x.1 == Trouble::Old) => Has::NoMore,
                _ => Has::It,
            }
        }

        fn looked(&mut self, t: f64, wait: f64, blocks: &[f64]) -> (Result<Vec<Has>, Miss>, f64) {
            match self.says(t, wait, blocks.len(), 0) {
                (Some(m), took) => (Err(m), took),
                (None, took) => {
                    let last = self.sees(t);
                    let got = blocks.iter().map(|b| if self.later(t, t - b) { Has::Not } else { self.has(t, *b, last) }).collect();
                    (Ok(got), took)
                }
            }
        }

        /// Whether a call about a block heard so long ago goes to a machine that has it not yet.
        fn later(&mut self, t: f64, age: f64) -> bool {
            self.split.as_ref().is_some_and(|x| x.0.contains(&t) && age < x.2 && self.chance.is(x.1))
        }

        /// Of these contracts, `ill` being refused already, some it speaks of alone: which it refuses in all, or what it says and of
        /// which if others were given ([`Far::but`]). As `Far` asks: again what sounds as if it were of the block, if half of all came.
        fn of_one(&mut self, t: f64, jobs: &BTreeSet<Address>, slots: &BTreeMap<Address, usize>, mut ill: BTreeSet<Address>, age: f64) -> Result<BTreeSet<Address>, (Miss, BTreeSet<Address>)> {
            let (mut gone, mut new) = (BTreeMap::new(), 0);
            for a in jobs.iter().filter(|a| !ill.contains(*a)).copied().collect::<Vec<_>>() {
                let n = slots.get(&a).copied().unwrap_or(0);
                new += n;
                match self.odd.get(&number(&a)).or(self.slot.get(&number(&a)).filter(|_| n > 0)) {
                    _ if n > 0 && new > self.body => drop(ill.insert(a)),
                    Some(Miss::Refused(_)) => drop(ill.insert(a)),
                    Some(m) => drop(gone.insert(a, m.clone())),
                    None => {}
                }
            }
            let mut later: BTreeSet<Address> = jobs.iter().filter(|_| self.later(t, age)).copied().collect();
            for _ in 0..2 {
                let none = |a: &&Address| ill.contains(*a) || gone.contains_key(*a) || later.contains(*a);
                if 2 * jobs.iter().filter(none).count() <= jobs.len() {
                    later.retain(|_| self.later(t, age));
                }
            }
            gone.extend(later.into_iter().filter(|a| !ill.contains(a)).map(|a| (a, Miss::NoBlock)));
            let given = jobs.iter().any(|a| !gone.contains_key(a) && !ill.contains(a));
            self.lost.retain(|c, _| gone.contains_key(&address(*c)) || !jobs.contains(&address(*c)));
            gone.keys().filter(|_| given).for_each(|a| *self.lost.entry(number(a)).or_default() += 1);
            match gone.iter().find(|(a, _)| !given || self.lost[&number(a)] < 3) {
                Some((_, m)) => Err((m.clone(), if given { gone.into_keys().collect() } else { BTreeSet::new() })),
                None => Ok(ill.into_iter().chain(gone.into_keys()).collect()),
            }
        }

        /// Asked for these contracts, and so many new slots of them, at a block heard at `block`: which it does not give, or what it
        /// says (and of which contracts alone).
        #[allow(clippy::type_complexity)]
        fn answer(&mut self, t: f64, wait: f64, block: f64, jobs: &BTreeSet<Address>, calls: usize, slots: &BTreeMap<Address, usize>) -> (Result<BTreeSet<Address>, (Miss, BTreeSet<Address>)>, f64) {
            let (says, last) = (self.says(t, wait, calls, slots.values().sum()), self.sees(t));
            let all = |m: Miss| Err((m, BTreeSet::new()));
            match says {
                (Some(m), took) => (all(m), took),
                (None, _) if self.met.is_some_and(|x| x.1 == Trouble::Heavy) => (all(Miss::Silent), wait),
                (None, took) if self.has(t, block, last) == Has::Not => (all(Miss::NoBlock), took),
                (None, took) if self.has(t, block, last) == Has::NoMore || jobs.len() > self.in_time => (all(Miss::TooOld), took),
                (None, took) => {
                    let ill = jobs.iter().filter(|a| self.is(number(a), t) || self.fails > 0.0 && self.chance.is(self.fails)).copied().collect();
                    (self.of_one(t, jobs, slots, ill, t - block), took)
                }
            }
        }
    }

    fn address(n: u16) -> Address {
        let mut a = [0; 20];
        a[..2].copy_from_slice(&n.to_be_bytes());
        a
    }

    fn number(a: &Address) -> u16 {
        u16::from_be_bytes([a[0], a[1]])
    }

    /// Contracts from here on are the door's.
    const DOORS: u16 = 1000;

    #[derive(Clone, Debug)]
    struct Came {
        at: f64,
        side: usize,
        /// How many of the list it has, and how many for the door; how old its block was.
        list: usize,
        door: usize,
        age: f64,
        /// How many slots of the pools' windows were lacking after it; and for how long the first of them.
        lacks: usize,
        lacked: f64,
    }

    /// These seconds as the clock would have them.
    fn ns(t: f64) -> u64 {
        1_000_000_000_000 + (t * 1e9) as u64
    }

    /// The follower, with nothing in it but whose turn it is.
    struct Follower {
        fars: Vec<Made>,
        turns: Turns,
        zero: Instant,
        now: f64,
        every: f64,
        /// How far apart the blocks are; and how much later than evenly one may be heard, as a share of that. And when none is heard,
        /// though they are made; and which share of the others is not either, some of them eight in a row.
        blocks: f64,
        uneven: f64,
        silence: Range<f64>,
        missed: f64,
        block: u64,
        came: Vec<Came>,
        /// The looks that are under way: when each is over, whom at, what came of it, how long it took.
        looks: Vec<(f64, usize, Result<Vec<(Duration, Has)>, Miss>, f64)>,
        /// Every question: when, whom, how many calls, what came of it, how long it took.
        asked: Vec<(f64, usize, usize, String, f64)>,
        /// What the door asks: when, of whom, for which contract.
        door: Vec<(f64, usize, u16)>,
        wanted: BTreeSet<Address>,
        used: HashMap<Address, f64>,
        list: u16,
        /// How many slots each contract's windows lack, and since when; those that a price's move will bring; and whether a view that
        /// came to nothing had found more to be needed.
        windows: BTreeMap<Address, (usize, f64)>,
        moves: Vec<(f64, u16, usize)>,
        owed: bool,
    }

    impl Follower {
        fn new(list: u16, every: f64, blocks: f64, fars: Vec<Made>) -> Follower {
            let zero = Instant::now();
            let sides = fars.iter().map(|_| (String::new(), Arc::new(Mutex::new(Manners::new(PURSE.0))))).collect();
            let mut turns = Turns::new(sides, (1..=list).map(address).collect(), Duration::from_secs_f64(every), Duration::from_millis(500), zero);
            turns.quiet = true;
            Follower { fars, turns, zero, now: 0.3, every, blocks, uneven: 0.0, silence: 0.0..0.0, missed: 0.0, block: 0, came: Vec::new(), looks: Vec::new(), asked: Vec::new(), door: Vec::new(), wanted: BTreeSet::new(), used: HashMap::new(), list, windows: BTreeMap::new(), moves: Vec::new(), owed: false }
        }

        fn at(&self, t: f64) -> Instant {
            self.zero + Duration::from_secs_f64(t)
        }

        /// How many slots the pools' windows lack.
        fn lack(&self) -> usize {
            self.windows.values().map(|x| x.0).sum()
        }

        fn heard(&self, block: u64) -> f64 {
            (block as f64 + self.uneven * (block as f64 * 0.618034).fract()) * self.blocks
        }

        /// Whether anybody tells of this block.
        fn told_of(&self, block: u64) -> bool {
            let lost = |salt: u64| self.missed > 0.0 && Chance(salt * 0x9e37).is(self.missed / 2.0);
            !self.silence.contains(&self.heard(block)) && !lost(2 * block) && !lost(2 * (block / 8) + 1)
        }

        fn rhythm(&self) -> Option<Rhythm> {
            Rhythm::of(&(0..=self.old(0.0)).rev().filter(|b| self.told_of(*b)).take(120).map(|b| (b, ns(self.heard(b)))).collect::<Vec<_>>())
        }

        /// The newest block at this time, whether it was heard or not.
        fn made(&self, t: f64) -> u64 {
            let last = (t / self.blocks).max(0.0) as u64;
            last - (last > 0 && self.heard(last) > t) as u64
        }

        /// The newest block heard so long ago.
        fn old(&self, age: f64) -> u64 {
            let last = self.made(self.now - age + 1e-9);
            (0..=last).rev().find(|b| self.told_of(*b)).unwrap_or(0)
        }

        /// The first block above this one that is heard.
        fn above(&self, block: u64) -> u64 {
            (block + 1..).find(|b| self.told_of(*b)).unwrap()
        }

        fn step(&mut self) {
            while let Some(k) = self.looks.iter().position(|l| l.0 <= self.now) {
                let (at, i, got, took) = self.looks.swap_remove(k);
                self.turns.looked(i, got, took * 1e3, self.at(at.max(self.now)));
            }
            let (now, first) = (self.at(self.now), self.heard(self.above(self.block)));
            for (t, c, n) in self.moves.iter().filter(|x| x.0 <= self.now) {
                self.windows.entry(address(*c)).or_insert((0, *t)).0 += n;
            }
            self.moves.retain(|x| x.0 > self.now);
            if self.turns.stuck(now) {
                self.turns.lack(self.windows.keys().filter(|a| self.turns.holds(a)).copied().collect());
            }
            let Some(turn) = self.turns.next(now, (first <= self.now).then(|| self.at(first))) else {
                self.now += 0.05;
                return;
            };
            let i = turn.side;
            if turn.look {
                let mut blocks: Vec<u64> = self.turns.ages(i, now).iter().map(|a| self.old(a.as_secs_f64())).filter(|b| *b > 0).collect();
                blocks.dedup();
                blocks.retain(|_| self.old(RIPE.as_secs_f64()) > 0);
                let ages: Vec<f64> = blocks.iter().map(|b| (self.now - self.heard(*b)).max(0.0)).collect();
                let heard: Vec<f64> = blocks.iter().map(|b| self.heard(*b)).collect();
                let (got, took) = if blocks.is_empty() { (Ok(Vec::new()), 0.0) } else { self.fars[i].looked(self.now, LOOK.as_secs_f64(), &heard) };
                self.asked.push((self.now, i, blocks.len(), format!("look {got:?}"), took));
                // (the views go on meanwhile)
                self.looks.push((self.now + took, i, got.map(|has| ages.into_iter().map(Duration::from_secs_f64).zip(has).collect()), took));
                self.now += 0.005;
                return;
            }
            let lag = self.turns.sides[i].lag.as_secs_f64();
            let ripe = first + lag;
            if ripe > self.now + 0.1 {
                self.now += 0.1;
                return;
            }
            self.now = self.now.max(ripe);
            let mut said = self.old(lag);
            if !self.turns.fresh(i, Duration::from_secs_f64((self.now - self.heard(said)).max(0.0))) {
                let next = self.above(said);
                if self.heard(next) + lag > self.now + 0.1 {
                    self.now += 0.1;
                    return;
                }
                (self.now, said) = (self.now.max(self.heard(next) + lag), next);
            }
            let (rhythm, at) = (self.rhythm(), self.at(self.now));
            let Some(moment) = self.turns.beat(i, self.block + 1, || rhythm, ns(self.now), at) else {
                self.now += 0.005;
                return;
            };
            self.now += moment.as_secs_f64();
            // what is asked for, as the node has it: never nothing at all
            let at = self.at(self.now);
            let held = self.turns.held.clone().unwrap_or_default();
            let (mut more, contracts) = self.turns.lacking(i, at);
            if !self.turns.plain(i, at) && self.turns.held.is_some() {
                self.wanted.retain(|a| if number(a) < DOORS { held.contains(a) } else { !self.turns.refused(a, at) });
                more.extend(self.wanted.iter().filter(|a| !held.contains(*a)).take(contracts));
            }
            let mut doors: Vec<Address> = held.iter().filter(|a| number(a) >= DOORS).copied().collect();
            doors.sort_by(|a, b| self.used.get(b).unwrap_or(&-1.0).total_cmp(self.used.get(a).unwrap_or(&-1.0)));
            let mut drop: BTreeSet<Address> = doors.iter().enumerate().filter(|(k, a)| (!self.used.contains_key(*a) || *k >= self.turns.room()) && !more.contains(a) || self.turns.refused(a, at)).map(|x| *x.1).collect();
            let beside = doors.len() - drop.len();
            drop.extend(held.iter().filter(|a| self.turns.passes(i, a, at)));
            more.retain(|a| !drop.contains(a));
            let jobs: BTreeSet<Address> = held.iter().filter(|a| !drop.contains(*a)).chain(&more).copied().collect();
            if jobs.is_empty() {
                self.asked.push((self.now, i, 0, "nothing".into(), 0.0));
                return self.turns.nothing(i, at);
            }
            let (mut left, mut slots) = (self.turns.slots(i, at), BTreeMap::new());
            for (a, (n, _)) in self.windows.iter().filter(|(a, _)| held.contains(*a) && jobs.contains(*a) && self.turns.grows(i, a, at)) {
                let n = left.min(*n);
                left -= n;
                slots.extend(Some((*a, n)).filter(|x| x.1 > 0));
            }
            let wait = self.turns.patience(turn, slots.values().sum(), at).as_secs_f64();
            let mut q = self.turns.asks(turn, Duration::from_secs_f64((self.now - self.heard(said)).max(0.0)), jobs.len(), &more, slots.clone(), beside, !self.wanted.is_empty(), at);
            let mut calls = 1 + jobs.len() + more.len();
            let (t, mut block) = (self.now, self.heard(said));
            // (or for whichever is its newest: none, if that is not new, or if nobody told of it)
            self.fars[i].newest = self.turns.sides[i].newest;
            if self.fars[i].newest {
                said = self.made(self.fars[i].up_to(t) + 1e-9);
                block = if said > self.block { self.heard(said) - 1e-6 } else { f64::INFINITY };
            }
            let (mut got, mut took) = self.fars[i].answer(t, wait, block, &jobs, calls, &slots);
            self.fars[i].newest = false;
            // (what fails is asked for twice more, if there is time for that; and if that is all there is, only where it is little)
            let mut long = took;
            for _ in 0..2 {
                let ill = match &got {
                    Ok(ill) if !ill.is_empty() && (ill.len() < jobs.len() || jobs.len() <= SMALL) && took + 1.5 * long <= wait => ill.clone(),
                    _ => break,
                };
                let next = self.fars[i].answer(t + took, wait - took, block, &ill, ill.len(), &slots.iter().filter(|x| ill.contains(x.0)).map(|x| (*x.0, *x.1)).collect());
                (took, long) = (took + next.1, next.1);
                if next.0.is_ok() || !ill.iter().all(|a| self.turns.may(&q, a, ill.len(), self.at(t + took))) {
                    got = next.0;
                }
            }
            // (a view goes in rounds: what the first proofs show to be needed beside is asked for then)
            let (first, mut rounds) = (got.is_ok(), 1);
            for _ in 0..3 {
                let f = &mut self.fars[i];
                if got.is_err() || self.owed || f.further == 0.0 || !f.chance.is(f.further) {
                    break;
                }
                let k = 1 + f.chance.next() as usize % 4;
                let (more, long) = f.answer(t + took, wait - took, block, &BTreeSet::new(), k, &BTreeMap::new());
                (calls, took, rounds) = (calls + k, took + long, rounds + 1);
                if let Err(m) = more {
                    (got, q.partly) = (Err(m), true);
                }
            }
            if self.turns.sides[i].newest && first {
                let gone = matches!(got, Err((Miss::TooOld, _)));
                if let Some(rhythm) = self.rhythm() {
                    self.turns.sides[i].beat.met(&rhythm, said, ns(t), rounds, took * 1e3, gone);
                }
                // (the word of it is waited for, until a later one is heard)
                let told = self.told_of(said) && !self.fars[i].apart;
                took += (self.heard(if told { said } else { self.above(said) }) - t - took).clamp(0.0, 1.0);
                if got.is_ok() && !told {
                    got = Err((Miss::Unheard, BTreeSet::new()));
                }
            }
            self.now += took;
            let now = self.at(self.now);
            let mut out = BTreeMap::new();
            let but = got.as_ref().err().map(|x| x.1.clone()).unwrap_or_default();
            let got = got.map_err(|x| x.0).and_then(|ill| {
                if !ill.is_empty() {
                    let m = Miss::Refused("no".into());
                    if ill.len() == jobs.len() {
                        return Err(m);
                    }
                    out = ill.iter().map(|a| (*a, m.clone())).collect();
                    if ill.iter().any(|a| !self.turns.may(&q, a, ill.len(), now)) {
                        return Err(m);
                    }
                }
                Ok(jobs.iter().filter(|a| !ill.contains(*a)).copied().collect::<BTreeSet<_>>())
            });
            self.owed = got.is_err() && (self.owed || q.partly);
            let of = |some: &BTreeSet<Address>| some.iter().map(|a| number(a).to_string()).collect::<Vec<_>>().join(" ");
            let new = if slots.is_empty() { String::new() } else { format!(", new slots of {}", of(&slots.keys().copied().collect())) };
            self.asked.push((t, i, calls, got.as_ref().map_or_else(|m| format!("{m:?} {} {}{new}", out.len(), of(&but)), |_| format!("view{new}")), took));
            match got {
                Ok(got) => {
                    self.wanted.retain(|a| !got.contains(a));
                    let list = got.iter().filter(|a| number(a) < DOORS).count();
                    for (a, n) in slots.iter().filter(|x| got.contains(x.0)) {
                        self.windows.get_mut(a).unwrap().0 -= n;
                    }
                    self.windows.retain(|_, x| x.0 > 0);
                    let since = self.windows.values().map(|x| x.1).fold(self.now, f64::min);
                    self.came.push(Came { at: self.now, side: i, list, door: got.len() - list, age: self.now - block, lacks: self.lack(), lacked: self.now - since });
                    self.block = said;
                    self.turns.came(&q, got, &out, took * 1e3, now);
                }
                Err(m) => {
                    if self.turns.failed(&q, &m, &out, &but, took * 1e3, now) {
                        self.wanted.clear();
                    }
                }
            }
        }

        fn run(&mut self, until: f64) -> &mut Follower {
            self.door.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut next = 0;
            while self.now < until {
                // (whatever is asked takes time: a side is never asked again and again at one moment)
                let last = self.asked.len().saturating_sub(40);
                assert!(self.asked.len() < 40 || self.now - self.asked[last].0 > 0.01, "asked for ever:\n{}", self.told(self.now - 1.0, self.now + 1.0));
                while let Some(&(t, i, c)) = self.door.get(next).filter(|x| x.0 <= self.now) {
                    next += 1;
                    // (it asks this side two calls, if it may)
                    let at = self.at(t);
                    if !self.turns.manners(i).rests(For::Door, at) {
                        self.turns.manners(i).last[For::Door as usize] = Some(at);
                        if self.fars[i].says(t, 1.0, 2, 0).0 == Some(Miss::Slower) {
                            self.turns.manners(i).less_often(For::Door, at, false);
                        }
                    }
                    let (a, lacks) = (address(c), self.turns.lacks.len());
                    let Some(held) = self.turns.held.as_ref() else { continue };
                    if held.contains(&a) || self.wanted.contains(&a) || self.list as usize + self.turns.room() > held.len() + lacks + self.wanted.len() {
                        self.used.insert(a, t);
                        if !held.contains(&a) {
                            self.wanted.insert(a);
                        }
                    }
                }
                self.step();
            }
            self
        }

        /// The longest time without a view, from `a` to `b`; and how many came, how many of these had all of the list.
        fn gap(&self, a: f64, b: f64) -> f64 {
            let times: Vec<f64> = std::iter::once(a).chain(self.came.iter().map(|v| v.at).filter(|t| (a..b).contains(t))).chain([b]).collect();
            times.windows(2).map(|w| w[1] - w[0]).fold(0.0, f64::max)
        }

        /// What was asked in the longest time without a view, from `a` to `b`.
        fn told_of_gap(&self, a: f64, b: f64) -> String {
            let times: Vec<f64> = std::iter::once(a).chain(self.came.iter().map(|v| v.at).filter(|t| (a..b).contains(t))).chain([b]).collect();
            let w = times.windows(2).max_by(|x, y| (x[1] - x[0]).total_cmp(&(y[1] - y[0]))).unwrap();
            self.told(w[0] - 12.0, w[1] + 2.0)
        }

        fn views(&self, a: f64, b: f64) -> (usize, usize) {
            let some = || self.came.iter().filter(|v| (a..b).contains(&v.at));
            (some().count(), some().filter(|v| v.list == self.list as usize).count())
        }

        /// When the first view after `t` came that has `n` of the list.
        fn with(&self, n: usize, t: f64) -> f64 {
            self.came.iter().find(|v| v.at >= t && v.list >= n).map_or(f64::INFINITY, |v| v.at - t)
        }

        fn told(&self, a: f64, b: f64) -> String {
            let some = self.asked.iter().filter(|q| (a..b).contains(&q.0));
            some.map(|q| format!("{:.1}: {} {} calls, {:.1} s: {}", q.0, q.1, q.2, q.4, q.3)).collect::<Vec<_>>().join("\n")
        }
    }

    /// A situation made by chance: one to three sides, each with troubles of its own; a list, and slots of its pools' windows that
    /// come to be wanted; how often views are asked for, how often blocks come; and a door that is busy or not.
    fn by_chance(seed: u64) -> (Follower, String) {
        let (mut c, mut d) = (Chance(seed), Chance(seed ^ 0x5107));
        let n: u16 = c.of(&[1, 2, 5, 5, 9, 20, 30, 60, 110]);
        let sides = c.of(&[1, 2, 2, 2, 3]);
        let (every, blocks) = (c.of(&[0.5, 0.5, 0.5, 1.0, 2.0]), c.of(&[0.25, 0.25, 0.25, 2.0, 12.0]));
        let mut fars = Vec::new();
        for i in 0..sides {
            let mut f = Made { chance: Chance(seed * 7 + i), ..made(c.of(&[0.03, 0.06, 0.12, 0.3])) };
            if c.is(0.6) {
                for _ in 0..c.of(&[1, 1, 2, 3, n / 2]).min(n) {
                    let when = [0.0..1e9, 0.0..1e9, 0.0..c.within(1.0, 60.0), c.within(20.0, 200.0)..1e9, c.within(20.0, 100.0)..c.within(100.0, 200.0)];
                    f.refuses.insert(1 + (c.next() % n as u64) as u16, when[(c.next() % 5) as usize].clone());
                }
            }
            let mut t = c.within(0.0, 120.0);
            while t < LONG && c.is(0.6) {
                let long = c.of(&[1.0, 3.0, 8.0, 20.0, 60.0, 120.0]);
                f.trouble.push((t..t + long, c.of(&[Trouble::Stuck, Trouble::Stuck, Trouble::Broken, Trouble::Hangs, Trouble::Tired, Trouble::Old, Trouble::Heavy, Trouble::Slow(1.3), Trouble::Slow(3.0)])));
                t += long + c.within(5.0, 120.0);
            }
            f.bears = c.is(0.35).then(|| c.of(&[8.0, 12.0, 25.0, 50.0, 100.0]));
            f.behind = if c.is(0.8) { c.of(&[0.1, 0.3, 0.3, 0.6, 1.5, 3.0]) } else { 0.0 };
            // (until the next block comes, or the fourth)
            f.window = if c.is(0.1) { f.behind + blocks * c.of(&[1.0, 4.0]) } else { f.window };
            f.holds = if c.is(0.2) { 3.0 } else { 0.0 };
            f.fails = c.of(&[0.0, 0.0, 0.0, 0.01, 0.05]);
            // (not of one that proves only its newest blocks: then what one of its machines has the other has no more)
            f.slower = c.of(&[0.0, 0.0, 0.0, 0.0, 0.15, 0.5, 2.0]) * (f.window == 60.0) as u8 as f64;
            f.proves = c.of(&[0.0, 0.0, 0.0, 0.0, 0.0, 0.15, 0.5, 1.5]);
            f.further = [0.0, 0.3, 0.6][(seed % 3) as usize];
            f.split = Some((0.0..1e9, d.of(&[0.1, 0.3, 0.5]), d.of(&[0.2, 0.6, 1.0, 2.0]))).filter(|_| d.is(0.12) && f.window == 60.0);
            f.body = if d.is(0.1) { d.of(&[60, 130, 400]) } else { usize::MAX };
            f.a_slot = d.of(&[0.0, 0.0, 0.0001, 0.001]);
            if d.is(0.25) {
                f.slot.extend((0..d.of(&[1, 1, 3])).map(|_| (1 + (d.next() % n as u64) as u16, SAYS[(d.next() % 3) as usize]())).collect::<Vec<_>>());
            }
            fars.push(f);
        }
        let mut f = Follower::new(n, every, blocks, fars);
        f.uneven = if blocks < 1.0 { 0.6 } else { 0.05 };
        let (at_first, each) = (d.of(&[0, 20, 60, 200]), d.of(&[3.0, 20.0, 1e9]));
        f.moves = (1..=n).filter(|_| at_first > 0 && d.is(0.7)).map(|c| (0.0, c, at_first)).collect();
        f.moves.extend((0..100).map(|k| (d.within(0.0, 2.0 * each) + k as f64 * each, 1 + (k * 7 % n), 1 + k as usize % 4)).filter(|x| x.0 < LONG));
        if c.is(0.4) {
            let new = c.of(&[0.1, 1.0]);
            f.door = (4..2 * LONG as usize).map(|t| (t as f64 / 2.0, (c.next() % sides) as usize, DOORS + (t as f64 * new) as u16)).collect();
        }
        let is = format!("seed {seed}: a list of {n}, {at_first} slots of each and some more each {each} s, views each {every} s, blocks each {blocks} s, the door {}: {:#?}", if f.door.is_empty() { "quiet" } else { "busy" }, f.fars);
        (f, is)
    }

    /// How long each of these is watched, in seconds.
    const LONG: f64 = 300.0;

    /// Whether a side is well from `a` to `b`: it has no trouble, is not far behind, gives some of the list, and bears whatever it is
    /// asked. (Or not even that, its answers may be slow, and it may prove only its newest blocks.)
    fn well(f: &Follower, side: &Made, a: f64, b: f64, bears: bool) -> bool {
        let during = |r: &Range<f64>| r.start < b && r.end > a;
        let ill = |t: &Trouble| bears || side.window < 60.0 || !matches!(t, Trouble::Slow(_));
        (side.bears.is_none() && side.window == 60.0 && side.split.is_none() || !bears) && side.behind <= 3.0 && !side.trouble.iter().any(|x| during(&x.0) && ill(&x.1)) && (1..=f.list).any(|c| !side.refuses.get(&c).is_some_and(during))
    }

    /// What is promised and was not so.
    fn broken(f: &Follower) -> Vec<String> {
        let mut out = Vec::new();
        let slack = 2.0 * f.every + f.blocks;
        let times: Vec<f64> = std::iter::once(0.0).chain(f.came.iter().map(|v| v.at)).chain([LONG]).collect();
        for w in times.windows(2) {
            let (a, b) = (w[0], w[1]);
            let is = |bears| f.fars.iter().any(|s| well(f, s, a, b, bears));
            if b - a > 7.5 + slack && is(true) || b - a > 30.0 + slack && is(false) {
                out.push(format!("no view for {:.1} s from {a:.1} on\n{}", b - a, f.told(a - 3.0, b + 0.1)));
            }
        }
        // where one gave all of the list for a little more than two minutes, all of it is held
        let long = REFUSED.1.as_secs_f64() + 10.0;
        let gives = |s: &Made, t: f64| well(f, s, t - long, t, true) && s.behind < 2.5 && s.fails == 0.0 && !s.refuses.values().any(|r| r.start < t && r.end > t - long);
        if let Some(v) = f.came.iter().find(|v| v.at > long + 5.0 && v.list < f.list as usize && f.blocks < 10.0 && f.fars.iter().any(|s| gives(s, v.at))) {
            out.push(format!("{} of the list at {:.1}, though one gives all of it\n{}", v.list, v.at, f.told(v.at - 20.0, v.at + 0.1)));
        }
        // and each slot that was wanted for so long (a view brings some of many: where blocks are far apart that takes longer)
        let proves = |s: &Made, t: f64| s.slot.is_empty() && s.body == usize::MAX && gives(s, t);
        if let Some(v) = f.came.iter().find(|v| v.lacked > long && f.blocks < 10.0 && f.fars.iter().any(|s| proves(s, v.at))) {
            out.push(format!("a slot wanted for {:.1} s at {:.1}, though one gives all of them\n{}", v.lacked, v.at, f.told(v.at - 20.0, v.at + 0.1)));
        }
        out
    }

    /// So many of these situations, each `changed`: in how many of a thousand some promise was not kept, which share of the calls was
    /// for nothing, and how many views there were.
    fn situations(many: u64, changed: impl Fn(u64, &mut Follower)) -> (u64, f64, usize) {
        let (many, first) = (std::env::var("SITUATIONS").map_or(many, |n| n.parse().unwrap()), std::env::var("FROM").map_or(0, |n| n.parse().unwrap()));
        let (mut bad, mut of, mut calls, mut ages) = (Vec::new(), 0, [0usize; 2], (0.0, 0usize));
        for seed in first..first + many {
            let (mut f, is) = by_chance(seed);
            changed(seed, &mut f);
            f.run(LONG);
            let b = broken(&f);
            if !b.is_empty() {
                of += 1;
                if bad.len() < 6 {
                    bad.push(format!("{is}\n{}", b[..b.len().min(2)].join("\n")));
                } else {
                    bad.push(format!("seed {seed}: {}", b[0].lines().next().unwrap()));
                }
            }
            for q in &f.asked {
                calls[q.3.starts_with("view") as usize] += q.2;
            }
            // (of those whose blocks come often: how old their views are)
            if f.blocks < 1.0 {
                ages = (ages.0 + f.came.iter().map(|v| v.age).sum::<f64>(), ages.1 + f.came.len());
            }
        }
        let wasted = calls[0] as f64 / (calls[0] + calls[1]) as f64;
        println!("{of} of {many} situations; {:.1} % of the calls were for nothing; {} views, {:.3} s old in the mean\n{}", 100.0 * wasted, ages.1, ages.0 / ages.1 as f64, bad.join("\n\n"));
        (of * 1000 / many, wasted, ages.1)
    }

    #[test]
    fn whatever_is_wrong_with_the_sides_views_come_while_one_is_well_and_the_list_is_held() {
        let (of, wasted, _) = situations(1000, |_, _| {});
        // (a promise may be missed by a little where several troubles come together: not in more than one of a hundred)
        assert!(of <= 10 && wasted < 0.2, "{of} of 1000, {:.1} % for nothing", 100.0 * wasted);
    }

    /// The same where half of the sides prove no block but their newest: asked for whichever that is they give more views than asked
    /// for one by its hash, and the promises are kept more often. (No less is for nothing: where the next block is there before the
    /// first answer is, what a view needs in a second round is always asked for too late.)
    #[test]
    fn whatever_is_wrong_with_sides_that_prove_only_their_newest_block_views_come() {
        let [hash, root] = [false, true].map(|by_root| {
            situations(300, |seed, f| {
                let (mut c, blocks) = (Chance(seed ^ 0x2e8), f.blocks);
                f.turns.by_root = by_root;
                // (one may have a block before the word of it comes here)
                f.fars.iter_mut().filter(|x| x.behind < 0.2 && c.is(0.3)).for_each(|x| x.behind = -0.6 * blocks.min(0.5));
                f.fars.iter_mut().filter(|_| c.is(0.5)).for_each(|x| x.window = x.behind + blocks);
                f.missed = if blocks < 1.0 { c.of(&[0.0, 0.0, 0.04, 0.15]) } else { 0.0 };
            })
        });
        println!("asked for one by its hash: {hash:?}; for whichever is the newest: {root:?}");
        assert!(root.0 <= 20 && root.0 < hash.0 && root.1 < 0.35 && root.2 > hash.2, "{hash:?}, {root:?}");
    }

    /// A view goes in rounds. One that bears the first of these and refuses the last is asked less often: it is not left alone.
    #[test]
    fn one_that_bears_the_first_questions_of_a_view_and_not_the_last_is_not_left_alone() {
        for bears in [8.0, 10.0, 15.0, 25.0] {
            for further in [0.3, 0.6, 0.9] {
                let mut f = Follower::new(4, 0.5, 0.1, vec![Made { bears: Some(bears), further, ..made(0.06) }]);
                f.run(300.0);
                let (gap, n, calls) = (f.gap(1.0, 300.0), f.came.len(), f.asked.iter().map(|q| q.2).sum::<usize>());
                let is = format!("{bears} calls a second, {further} of the views go on: {n} views, {gap:.1} s without one at the most, {calls} calls");
                println!("{is}");
                assert!(gap < 13.0 && n > 5 * (bears as usize - 1), "{is}\n{}", f.told(0.0, 60.0));
            }
        }
    }

    /// Two sides, the first of which does not give the third of a list of five; the other goes away in this way from 20 s on.
    fn gone(how: Trouble, every: f64, phase: f64) -> Follower {
        let first = Made { refuses: BTreeMap::from([(3, 0.0..1e9)]), ..made(0.03) };
        Follower::new(5, every, 0.25, vec![first, Made { trouble: vec![(20.0 + phase..320.0, how)], ..made(0.1) }])
    }

    #[test]
    fn what_only_one_gives_is_let_go_when_that_one_goes_and_is_held_again_when_it_is_back() {
        for how in [Trouble::Stuck, Trouble::Broken, Trouble::Hangs, Trouble::Tired, Trouble::Old] {
            for every in [0.5, 2.0] {
                for k in 0..12 {
                    let mut f = gone(how, every, k as f64 * (every / 2.0 + 0.13));
                    f.run(460.0);
                    let (gap, late, back) = (f.gap(19.0, 120.0), f.views(220.0, 320.0), f.with(5, 320.0));
                    let few = if every < 1.0 { 130 } else { 40 };
                    assert!(f.views(2.0, 19.0).1 * 10 > f.views(2.0, 19.0).0 * 9, "{how:?}: whole before\n{}", f.told(0.0, 20.0));
                    assert!(gap < 9.0 + every, "{how:?}, each {every} s: {gap:.1} s without a view\n{}", f.told(18.0, 40.0));
                    assert!(late.0 >= few && late.1 == 0, "{how:?}, each {every} s: {late:?} views while it is gone\n{}", f.told(220.0, 240.0));
                    assert!(back < 20.0, "{how:?}, each {every} s: whole again after {back:.1} s\n{}", f.told(315.0, 345.0));
                }
            }
        }
    }

    #[test]
    fn one_that_has_the_blocks_late_gives_what_only_it_gives_and_alone_all() {
        for (behind, whole, first) in [(0.3, 2.0, 1.5), (1.0, 6.0, 2.5), (2.0, 12.0, 5.0), (3.0, 17.0, 7.0), (4.5, 17.0, 9.0), (8.0, f64::MAX, 14.0)] {
            let mut f = gone(Trouble::Stuck, 0.5, 1e6);
            f.fars[1].behind = behind;
            f.run(100.0);
            let (n, all) = f.views(0.0, 100.0);
            assert!((f.with(5, 0.0) < whole && all * 10 > n * 9 || behind > 5.0) && n > 130, "{behind} s behind: whole after {:.1} s, {all} of {n}\n{}", f.with(5, 0.0), f.told(0.0, 20.0));
            let mut f = Follower::new(5, 0.5, 0.25, vec![Made { behind, ..made(0.05) }]);
            f.run(100.0);
            let (n, all) = f.views(0.0, 100.0);
            let vain = f.asked.iter().filter(|q| !q.3.starts_with("view")).count();
            assert!(f.with(5, 0.0) < first && n > 140 && all == n && vain * 4 < n, "alone, {behind} s behind: {:.1} s to the first, {n} views, {vain} for nothing\n{}", f.with(5, 0.0), f.told(0.0, 20.0));
        }
    }

    /// A view is as old as it must be: a side that has each block at once is asked for the newest, soon after the start and after
    /// each trouble; one that has them later, just when it has them.
    #[test]
    fn a_side_is_asked_for_the_newest_block_that_it_has() {
        for (takes, blocks, every) in [(0.1, 0.25, 0.5), (0.05, 0.25, 0.5), (0.13, 0.1, 0.5), (0.1, 0.25, 1.0), (0.1, 2.0, 0.5), (0.1, 2.0, 2.0), (0.1, 12.0, 0.5)] {
            for behind in [0.0, 0.1, 0.3, 0.6] {
                for bears in [None, Some(20.0)] {
                    let mut f = Follower::new(5, every, blocks, vec![Made { behind, bears, trouble: vec![(100.0..103.0, Trouble::Broken)], ..made(takes) }]);
                    f.uneven = 0.6;
                    f.run(400.0);
                    let is = format!("takes {takes}, blocks each {blocks}, views each {every}, behind {behind}, bears {bears:?}");
                    for (a, b) in [(5.0, 100.0), (110.0, 200.0), (200.0, 400.0)] {
                        let came: Vec<f64> = f.came.iter().filter(|v| (a..b).contains(&v.at)).map(|v| v.age).collect();
                        let late = f.asked.iter().filter(|q| (a..b).contains(&q.0) && q.3.starts_with("NoBlock")).count();
                        // (the block asked for is half of a block's time older than that in the mean, where they come faster than views)
                        let (mean, least) = (came.iter().sum::<f64>() / came.len() as f64, behind + takes + if blocks <= every { 0.5 * blocks } else { 0.0 });
                        let much = if blocks > 10.0 { 0.3 } else { 0.18 };
                        assert!(mean < least + much && late <= came.len() / 5, "{is}: {a}-{b}: {} views, {mean:.3} s old, {least:.3} at the least; {late} asked for too soon", came.len());
                    }
                }
            }
        }
    }

    /// A look may say that it has all, and the next view that it has not: some of the machines behind an address are slower than
    /// others, or prove a block's state later than they have the block. That is not believed again and again.
    #[test]
    fn one_whose_looks_say_more_than_its_views_is_not_asked_too_soon_again_and_again() {
        for (blocks, slower, proves) in [(0.1, 0.1, 0.0), (0.1, 0.4, 0.0), (0.25, 0.15, 0.0), (0.25, 0.6, 0.0), (2.0, 0.5, 0.0), (0.1, 0.0, 0.3), (0.1, 0.0, 1.0), (0.25, 0.0, 0.3), (0.25, 0.0, 0.7), (2.0, 0.0, 0.7), (0.25, 0.3, 0.3)] {
            for other in [None, Some(0.3)] {
                let mut fars = vec![Made { slower, proves, behind: 0.05, ..made(0.07) }];
                fars.extend(other.map(made));
                let mut f = Follower::new(5, 0.5, blocks, fars);
                f.uneven = 0.6;
                f.run(300.0);
                let asked = f.asked.iter().filter(|q| q.1 == 0 && !q.3.starts_with("look")).count();
                let soon = f.asked.iter().filter(|q| q.1 == 0 && q.3.starts_with("NoBlock")).count();
                let age = f.came.iter().map(|v| v.age).sum::<f64>() / f.came.len() as f64;
                let is = format!("blocks each {blocks}, some {slower} later, proofs {proves} later, another {other:?}: {soon} of {asked} asked too soon, {} views, {age:.3} s old", f.came.len());
                assert!(soon * 6 <= asked + 18 && f.came.len() > if blocks > 1.0 { 140 } else { 350 }, "{is}");
                println!("{is}");
            }
        }
    }

    /// Two machines behind one address, one of them ill: in turn, or by chance, every other question goes to that one. Views come
    /// all the same, and at once when it is well again.
    #[test]
    fn where_every_other_question_goes_to_a_machine_that_is_ill_views_come_all_the_same() {
        for how in [Trouble::Broken, Trouble::Hangs, Trouble::Heavy, Trouble::Old] {
            for by_chance in [false, true] {
                for seed in 0..6 {
                    let half = vec![(20.0..320.0, how)];
                    let mut f = Follower::new(5, 0.5, 0.25, vec![Made { half, by_chance, turn: seed % 2 == 0, chance: Chance(seed), ..made(0.05) }]);
                    f.now += seed as f64 * 0.11;
                    f.run(400.0);
                    let ((n, _), gap, after) = (f.views(20.0, 320.0), f.gap(19.0, 320.0), f.with(5, 320.0));
                    // (by chance it may be the ill one five times in a row; and one that says nothing is waited for each time)
                    let most = match how {
                        _ if !by_chance => 9.0,
                        Trouble::Broken | Trouble::Old => 25.0,
                        _ => 90.0,
                    };
                    let is = format!("{how:?}, {}, {seed}: {n} views, {gap:.1} s without one, the first {after:.1} s after", if by_chance { "by chance" } else { "in turn" });
                    println!("{is}");
                    assert!(n >= if by_chance { 25 } else { 50 } && gap < most && after < 10.0, "{is}\n{}", f.told(20.0, 60.0));
                }
            }
        }
    }

    /// Away for an hour, both, or only the quick one: a minute after that all is as it was before.
    #[test]
    fn after_an_hour_away_views_are_as_many_and_as_young_as_before() {
        for both in [false, true] {
            for other in [0.9, 3.0] {
                let away = |is: bool| if is { vec![(60.0..3660.0, Trouble::Broken)] } else { Vec::new() };
                let mut f = Follower::new(5, 0.5, 0.25, vec![Made { trouble: away(true), ..made(0.05) }, Made { trouble: away(both), ..made(other) }]);
                f.run(3800.0);
                let age = |a: f64, b: f64| f.came.iter().filter(|v| (a..b).contains(&v.at)).map(|v| v.age).sum::<f64>() / f.views(a, b).0 as f64;
                let (before, after) = ((f.views(20.0, 60.0).0, age(20.0, 60.0)), (f.views(3720.0, 3760.0).0, age(3720.0, 3760.0)));
                let is = format!("both {both}, the other takes {other}: {before:?} in 40 s before, {after:?} after");
                println!("{is}");
                assert!(after.0 * 10 > before.0 * 9 && after.1 < before.1 + 0.05, "{is}\n{}", f.told(3700.0, 3720.0));
            }
        }
    }

    /// A side that was slow for a few seconds is asked again soon: also one that has the blocks a little late (that may be a minute
    /// later: one that says nothing may mean "less often").
    #[test]
    fn one_that_was_slow_for_once_is_asked_again() {
        for behind in [0.0, 0.6, 1.1, 1.3] {
            let quick = |trouble| Made { behind, trouble, ..made(0.05) };
            let of = |trouble: Vec<_>| {
                let mut f = Follower::new(5, 0.5, 0.25, vec![quick(trouble), made(1.5)]);
                f.run(340.0);
                f.views(200.0, 340.0).0
            };
            let (n, without) = (of(vec![(100.0..104.0, Trouble::Slow(3.0))]), of(Vec::new()));
            println!("{behind} s behind: {n} views, {without} where it was never slow");
            assert!(n * 5 > without * 4, "{behind} s behind: {n} views, {without} where it was never slow");
        }
    }

    /// Some answer small questions and no large one, and may give what the list lacks: they are not waited for again and again.
    #[test]
    fn those_that_never_give_a_view_do_not_hold_the_others_back() {
        for many in 1..=4 {
            let good = Made { refuses: BTreeMap::from([(3, 0.0..1e9)]), ..made(0.05) };
            let ill = Made { trouble: vec![(0.0..1e9, Trouble::Heavy)], ..made(0.03) };
            let mut f = Follower::new(5, 0.5, 0.25, std::iter::once(good).chain(vec![ill; many]).collect());
            f.run(600.0);
            let mut without = 0.0;
            for w in f.came.windows(2).filter(|w| w[0].at > 60.0 && w[1].at - w[0].at > 3.0) {
                without += w[1].at - w[0].at;
            }
            let is = format!("{many} such: {} views, {:.1} s without one at the most, {:.0} % of the time", f.came.len(), f.gap(5.0, 600.0), without / 5.4);
            println!("{is}");
            assert!(f.gap(60.0, 600.0) < 15.0 && without < 540.0 * 0.06 * many as f64, "{is}\n{}", f.told(60.0, 120.0));
        }
    }

    /// Each gives a part of the list, and not the same: the greater part is held, whoever came first.
    #[test]
    fn of_two_parts_of_the_list_the_greater_is_held() {
        for (n, few) in [(60, 2), (60, 30), (110, 50), (20, 2), (5, 1)] {
            for quick in [false, true] {
                // the first gives only the first `few`; the other all but the first
                let first = Made { refuses: (few + 1..=n).map(|k| (k, 0.0..1e9)).collect(), ..made(if quick { 0.05 } else { 0.1 }) };
                let mut f = Follower::new(n, 0.5, 0.25, vec![first, Made { refuses: BTreeMap::from([(1, 0.0..1e9)]), ..made(if quick { 0.1 } else { 0.05 }) }]);
                f.run(200.0);
                let least = f.came.iter().filter(|v| v.at > 30.0).map(|v| v.list).min().unwrap();
                let is = format!("a list of {n}, {few} of one, all but one of the other, {}: {least} held, {:.1} s without a view", if quick { "that one quicker" } else { "the other quicker" }, f.gap(0.0, 200.0));
                println!("{is}");
                assert!(least >= n as usize - 1 && f.gap(5.0, 200.0) < 4.0, "{is}\n{}", f.told(0.0, 20.0));
            }
        }
    }

    /// The slots of the pools' windows are asked for in parts where all at once are too much.
    #[test]
    fn many_slots_that_take_too_long_at_once_come_in_parts() {
        for (a_slot, windows, first) in [(0.0005, 2400, 10.0), (0.004, 2400, 40.0), (0.008, 2400, 60.0), (0.02, 2400, 130.0)] {
            for sides in [1, 2] {
                let mut f = Follower::new(3, 0.5, 0.25, vec![Made { a_slot, ..made(0.05) }; sides]);
                f.moves = (1..=3).map(|c| (0.0, c, windows / 3)).collect();
                f.run(300.0);
                let whole = f.asked.iter().rev().find(|q| q.4 > 0.2).map_or(0.0, |q| q.0 + q.4);
                let is = format!("{sides}, {a_slot} s a slot: all after {whole:.1} s, {} lack at the end, {:.1} s without a view at the most", f.lack(), f.gap(0.0, 300.0));
                println!("{is}");
                assert!(f.lack() == 0 && whole < first && f.gap(0.0, 300.0) < 25.0, "{is}\n{}", f.told(0.0, 60.0));
            }
        }
    }

    /// All that is held is refused, by whoever is left: then it is asked for what is not held of the list, however long ago that
    /// was refused.
    #[test]
    fn where_all_that_is_held_is_refused_the_rest_of_the_list_is_asked_for() {
        // the first gives only the second contract, the other only the first, until it gives that no more; and one alone
        let two = vec![Made { refuses: BTreeMap::from([(1, 0.0..1e9)]), ..made(0.05) }, Made { refuses: BTreeMap::from([(2, 0.0..1e9), (1, 100.0..1e9)]), ..made(0.03) }];
        let one = vec![Made { refuses: BTreeMap::from([(1, 20.0..90.0), (2, 100.0..1e9)]), ..made(0.05) }];
        // (or the first of them is refused as well: each has its turn)
        let third = vec![Made { refuses: BTreeMap::from([(1, 0.0..1e9), (2, 100.0..1e9), (3, 0.0..95.0), (4, 0.0..95.0)]), ..made(0.05) }];
        for (n, fars) in [(2, two), (2, one), (4, third)] {
            let mut f = Follower::new(n, 0.5, 0.25, fars);
            f.run(200.0);
            assert!(f.gap(0.0, 200.0) < 11.0 && f.views(110.0, 200.0).0 > 120, "{n}: {:.1} s without\n{}", f.gap(0.0, 200.0), f.told(98.0, 130.0));
        }
    }

    #[test]
    fn one_that_proves_only_its_newest_blocks_is_asked_just_when_it_has_them() {
        // (and where views are asked for as often as blocks come, not always just before the next)
        for behind in [0.0, 0.3, 1.5, 3.0] {
            for (blocks, every) in [(0.25, 0.5), (0.25, 2.0), (2.0, 0.5), (2.0, 2.0), (12.0, 0.5)] {
                let mut f = Follower::new(5, every, blocks, vec![Made { behind, window: behind + blocks, ..made(0.05) }]);
                f.run(200.0);
                let ((n, _), vain) = (f.views(20.0, 200.0), f.asked.iter().filter(|q| q.0 > 20.0 && !q.3.starts_with("view") && !q.3.starts_with("look")).count());
                assert!(f.with(5, 0.0) < 15.0 + blocks && n as f64 > 90.0 / f64::max(blocks, every) && vain < n && f.gap(20.0, 200.0) < 6.0 + blocks + every, "{behind} s behind, blocks each {blocks} s, views each {every}: {:.1} s to the first, {n} views, {:.1} s without one, {vain} for nothing\n{}", f.with(5, 0.0), f.gap(20.0, 200.0), f.told(40.0, 90.0));
            }
        }
    }

    /// The same where a block is heard a while after that side had it: it proves it for a part of the time until the next is heard.
    #[test]
    fn one_that_proves_a_block_only_for_a_moment_is_asked_in_that_moment() {
        for share in [1.0, 0.6, 0.3] {
            for (blocks, every) in [(0.1, 0.5), (0.25, 0.25), (0.25, 0.5), (0.25, 2.0), (0.45, 0.5), (2.0, 0.5), (12.0, 0.5)] {
                for uneven in [0.0, 0.6] {
                    let mut f = Follower { uneven, ..Follower::new(5, every, blocks, vec![Made { window: blocks * share, ..made(0.05) }]) };
                    f.run(200.0);
                    let ((n, _), gap) = (f.views(20.0, 200.0), f.gap(20.0, 200.0));
                    let vain = f.asked.iter().filter(|q| q.0 > 20.0 && !q.3.starts_with("view") && !q.3.starts_with("look")).count();
                    let is = format!("{share} of a block's time, blocks each {blocks} s (uneven by {uneven}), views each {every} s: {n} views, {vain} for nothing, {gap:.1} s without one");
                    assert!(n as f64 > 0.6 * 180.0 / f64::max(blocks, every) && 3 * vain < n && gap < 1.5 * f64::max(blocks, every) + 0.8, "{is}\n{}", f.told(40.0, 60.0));
                }
            }
        }
    }

    /// One that proves only its newest block, and so many contracts before the next one is there: however much the door asks for, and
    /// however long the list is, the views go on, with as much of it as comes in that time.
    #[test]
    fn what_takes_longer_than_a_block_is_the_newest_is_asked_for_in_smaller_parts() {
        for (list, door, others) in [(5, 0, false), (5, 1, false), (5, 1, true), (5, 60, false), (5, 200, false), (60, 0, false), (60, 1, false)] {
            for (in_time, known) in [(20, false), (20, true), (12, true)] {
                let mut fars = vec![Made { behind: 0.05, window: 0.25, in_time, ..made(0.1) }];
                // (another has the blocks late: it is no way out for one that would give younger views)
                fars.extend(Some(Made { behind: 3.0, ..made(0.3) }).filter(|_| others));
                let mut f = Follower { uneven: 0.3, ..Follower::new(list, 0.5, 0.2, fars) };
                (f.turns.by_root, f.turns.sides[0].newest) = (true, known);
                // (so many at once, and then others all the time)
                f.door = (0..door).map(|k| (20.0, 0, DOORS + k)).chain((0..400 * u32::from(door > 0)).map(|k| (20.0 + f64::from(k) * 0.4, 0, DOORS + 300 + k as u16))).collect();
                f.run(200.0);
                let (gap, held) = (f.gap(15.0, 200.0), f.came.iter().filter(|v| v.at > 15.0).map(|v| (v.list, v.list + v.door)).collect::<Vec<_>>());
                let (least, most) = (held.iter().map(|h| h.0).min().unwrap_or(0), held.iter().map(|h| h.1).max().unwrap_or(0));
                let is = format!("a list of {list}, {door} at once for the door, {in_time} in time, another: {others}: {} views, {gap:.1} s without one, {least} of the list at the least, {most} in all at the most", held.len());
                println!("{is}");
                assert!(gap < 4.0 && least >= usize::from(list).min(in_time / 2) && (door == 0 || most > in_time / 2) && held.len() > 60, "{is}\n{}", f.told(18.0, 40.0));
            }
        }
    }

    /// One that proves only its newest block has mostly another when the last of a question is answered, now and then twice in a row and
    /// more seldom four times: that is chance, and what the door asks for stays held. But what is too much for the time there is goes.
    #[test]
    fn what_comes_too_late_by_chance_takes_nothing_from_the_door() {
        let old = (3..75).map(|k| 8.0 * f64::from(k)).map(|t| (t..t + if t % 96.0 == 0.0 { 2.4 } else { 0.7 }, Trouble::Old)).collect();
        let mut f = Follower { uneven: 0.3, ..Follower::new(5, 0.5, 0.2, vec![Made { behind: 0.05, window: 0.25, trouble: old, ..made(0.1) }]) };
        (f.turns.by_root, f.turns.sides[0].newest) = (true, true);
        let asks = |from: f64| (0..6000u16).map(|k| (from + f64::from(k) * 0.1, 0, DOORS + k % 10)).collect::<Vec<_>>();
        f.door = asks(10.0);
        f.run(600.0);
        let held: Vec<usize> = f.came.iter().filter(|v| v.at > 30.0).map(|v| v.door).collect();
        let (all, late) = (held.iter().filter(|n| **n == 10).count(), f.asked.iter().filter(|q| q.3.starts_with("TooOld")).count());
        println!("all ten in {all} of {} views, {late} of {} questions too late, {:.1} s without one", held.len(), f.asked.len(), f.gap(30.0, 600.0));
        assert!(10 * all > 7 * held.len() && f.gap(30.0, 600.0) < 5.0 && late > 100, "all ten in {all} of {} views\n{}", held.len(), f.told(20.0, 60.0));
        // (and where from some time on only eight are proved in time the views go on, with less)
        (f.fars[0].trouble, f.fars[0].in_time, f.door) = (Vec::new(), 8, asks(600.0));
        f.run(700.0);
        println!("eight in time: {:?} views, {:.1} s without one", f.views(610.0, 700.0), f.gap(600.0, 700.0));
        assert!(f.gap(600.0, 700.0) < 8.0 && f.views(610.0, 700.0).0 > 30, "{:.1} s without\n{}", f.gap(600.0, 700.0), f.told(600.0, 620.0));
    }

    /// What was let go because one said "less often" comes back in its own time, however often the newest block goes by meanwhile.
    #[test]
    fn what_comes_too_late_by_chance_does_not_keep_out_what_less_often_let_go() {
        let old = (3..187).map(|k| 8.0 * f64::from(k)).map(|t| (t..t + if t % 96.0 == 0.0 { 2.8 } else { 0.7 }, Trouble::Old));
        let trouble = std::iter::once((140.0..142.2, Trouble::Tired)).chain(old).collect();
        let mut f = Follower { uneven: 0.3, ..Follower::new(5, 0.5, 0.2, vec![Made { behind: 0.05, window: 0.25, trouble, ..made(0.1) }]) };
        (f.turns.by_root, f.turns.sides[0].newest) = (true, true);
        f.door = (0..14_900u16).map(|k| (10.0 + f64::from(k) * 0.1, 0, DOORS + k % 10)).collect();
        f.run(1500.0);
        let held: Vec<usize> = f.came.iter().filter(|v| v.at > 900.0).map(|v| v.door).collect();
        let all = held.iter().filter(|n| **n == 10).count();
        println!("all ten in {all} of {} views", held.len());
        assert!(10 * all > 7 * held.len(), "all ten in {all} of {} views\n{}", held.len(), f.told(138.0, 150.0));
    }

    /// One whose newest block is none that anybody told of, again and again, gives no views: it is asked more and more seldom, and
    /// the others have the time.
    #[test]
    fn one_whose_newest_block_nobody_tells_of_is_asked_more_seldom() {
        let mut f = Follower { uneven: 0.2, ..Follower::new(5, 0.5, 0.2, vec![Made { behind: 0.05, window: 0.25, apart: true, ..made(0.06) }, made(0.3)]) };
        (f.turns.by_root, f.turns.sides[0].newest) = (true, true);
        f.run(300.0);
        let asked = |i: usize, a: f64| f.asked.iter().filter(|q| q.1 == i && q.0 > a && !q.3.starts_with("look")).count();
        // (alone the other would be asked 250 times)
        assert!(asked(0, 100.0) < 20 && asked(1, 100.0) > 240 && f.gap(10.0, 300.0) < 2.0, "{} and {}\n{}", asked(0, 100.0), asked(1, 100.0), f.told(100.0, 130.0));
        assert!(f.turns.sides[0].unheard > 5, "{}", f.told(0.0, 30.0));
    }

    /// While no block is heard one that proves only its newest is asked for nothing: what it proved could be held to nothing. The last
    /// that was heard is proved by another at once, if one keeps older states; and when blocks are heard again both go on.
    #[test]
    fn what_nobody_told_of_is_not_asked_for() {
        for alone in [true, false] {
            let newest = Made { behind: 0.05, window: 0.25, further: 0.3, ..made(0.1) };
            let mut fars = vec![newest];
            fars.extend(Some(made(0.4)).filter(|_| !alone));
            let mut f = Follower { uneven: 0.3, silence: 100.0..130.0, ..Follower::new(5, 0.5, 0.2, fars) };
            f.turns.by_root = true;
            f.run(200.0);
            let last = f.asked.iter().filter(|q| q.1 == 0 && !q.3.starts_with("look") && (101.5..130.0).contains(&q.0)).count();
            assert!(f.turns.sides[0].newest && last == 0, "asked {last} times\n{}", f.told(99.0, 131.0));
            let after = f.came.iter().find(|v| v.at > 130.0).map_or(f64::INFINITY, |v| v.at - 130.0);
            assert!(after < 1.0 && f.gap(131.0, 200.0) < 2.0, "{after} s after it\n{}", f.told(129.0, 134.0));
            if !alone {
                let (last, of) = (f.heard(f.made(100.0 - 1e-9)), f.came.iter().rfind(|v| v.at < 103.0).map_or(0.0, |v| v.at - v.age));
                assert!((last - of).abs() < 1e-3, "the last was heard at {last}, and the view is of the one heard at {of}\n{}", f.told(99.0, 110.0));
            }
        }
    }

    /// Three as they are on Base: one is near and proves only its newest block, one proves older ones and takes longer, one has the
    /// blocks later. The first is asked for its newest, and that gives views that are younger, and as many (but for one in twenty
    /// at the most: it is chance, too) as if it was asked by a block's hash and left alone for that: also where a part of the
    /// blocks is not heard.
    #[test]
    fn one_that_proves_only_its_newest_takes_from_the_others_no_turn_for_nothing() {
        let mut bad = Vec::new();
        for (missed, further, late) in [(0.0, 0.8, 0.0), (0.06, 0.8, 0.0), (0.06, 0.8, 0.1), (0.06, 0.8, -0.15), (0.2, 0.8, 0.0), (0.0, 0.3, 0.0), (0.0, 1.0, 0.1)] {
            let [hash, root] = [false, true].map(|by_root| {
                let near = Made { behind: late, window: late + 0.2, further, ..made(0.065) };
                let mut f = Follower { uneven: 0.2, missed, ..Follower::new(4, 0.5, 0.2, vec![Made { behind: 0.28, further, ..made(0.115) }, near, Made { further, ..made(0.13) }]) };
                f.turns.by_root = by_root;
                f.run(600.0);
                let of = |i: usize| f.came.iter().filter(|v| v.side == i).count();
                (f.came.len(), 1e3 * f.came.iter().map(|v| v.age).sum::<f64>() / f.came.len() as f64, [of(0), of(1), of(2)])
            });
            let is = format!("{missed} of the blocks not heard, {further} of the views go on, {late} s later than here: by a block's hash {} views, {:.0} ms old {:?}; for its newest {}, {:.0} ms {:?}", hash.0, hash.1, hash.2, root.0, root.1, root.2);
            println!("{is}");
            bad.extend(Some(is).filter(|_| (root.0 as f64) < 0.95 * hash.0 as f64 || root.1 > hash.1));
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    /// Where a proof says by itself which block it is of, one that proves only its newest is asked for whichever that is: then no
    /// moment has to be met, but where a view needs a second round. And for one by its hash again when it proves older ones.
    #[test]
    fn one_that_proves_only_its_newest_block_is_asked_for_whichever_that_is() {
        let (mut of_newest, mut bad) = (0, Vec::new());
        for behind in [0.0, 0.15, 0.6, 2.0] {
            for (blocks, every) in [(0.2, 0.2), (0.2, 0.5), (0.2, 1.0), (1.0, 0.5), (2.0, 0.5), (12.0, 0.5)] {
                for (takes, further, known) in [(0.05, 0.0, false), (0.05, 0.3, true), (0.15, 0.3, false), (0.15, 0.3, true), (0.3, 0.6, false), (0.3, 0.6, true)] {
                    let mut f = Follower { uneven: 0.6, ..Follower::new(5, every, blocks, vec![Made { behind, window: behind + blocks, further, ..made(takes) }]) };
                    // (it may be known from before that it is of this kind)
                    (f.turns.by_root, f.turns.sides[0].newest) = (true, known);
                    f.run(200.0);
                    let ((n, _), gap, age) = (f.views(20.0, 200.0), f.gap(20.0, 200.0), f.came.iter().map(|v| v.age).sum::<f64>() / f.came.len() as f64);
                    let vain = f.asked.iter().filter(|q| q.0 > 20.0 && !q.3.starts_with("view") && !q.3.starts_with("look")).count();
                    let is = format!("{behind} s behind, blocks each {blocks} s, views each {every} s in {takes} s, {further} of them in two rounds: {n} views, {age:.2} s old, {vain} for nothing, {gap:.1} s without one");
                    println!("{is}");
                    // (where the next block is there before the first answer is, a second round is asked for too late each time)
                    let late = if takes >= blocks { further } else { 0.0 };
                    let each = (f64::max(blocks, every) + takes * (1.0 + 2.0 * further)) / (1.0 - late);
                    of_newest += f.turns.sides[0].newest as u32;
                    if !(f.with(5, 0.0) < 15.0 + 1.6 * blocks && n as f64 > 0.6 * 180.0 / each && vain as f64 <= (0.6 + 2.0 * late) * n as f64 + 20.0 && gap < 4.0 * each + 2.0 && age < behind + takes + 0.7 * blocks + 0.4) {
                        bad.push(format!("{is}\n{}", f.told(40.0, 50.0)));
                    }
                    f.fars[0].window = 60.0;
                    f.run(260.0);
                    let after = f.gap(200.0, 260.0);
                    if after > 4.0 * each + 2.0 {
                        bad.push(format!("{is}; then it proves all: {after:.1} s without one\n{}", f.told(200.0, 215.0)));
                    }
                }
            }
        }
        println!("{of_newest} of 144 are asked so at the end");
        assert!(bad.is_empty() && of_newest > 72, "{of_newest}; {} not as they should be:\n{}", bad.len(), bad.join("\n"));
        // one whose newest is always another before it has answered is left alone, and another is asked
        let mut f = Follower::new(5, 0.5, 0.2, vec![Made { trouble: vec![(0.0..1e9, Trouble::Old)], ..made(0.05) }, made(0.4)]);
        f.turns.by_root = true;
        f.run(200.0);
        let (n, vain) = (f.views(20.0, 200.0).0, f.asked.iter().filter(|q| q.0 > 20.0 && q.1 == 0 && !q.3.starts_with("look")).count());
        assert!(n > 150 && vain < 60 && f.gap(20.0, 200.0) < 4.0, "{n} views, {vain} questions to the first, {:.1} s without one\n{}", f.gap(20.0, 200.0), f.told(20.0, 60.0));
    }

    #[test]
    fn of_a_list_that_is_too_much_for_the_one_that_is_left_a_part_is_held() {
        for (n, bears) in [(30, 25.0), (60, 50.0), (60, 25.0), (110, 25.0)] {
            for every in [0.5, 2.0] {
                let strong = Made { trouble: vec![(20.0..260.0, Trouble::Broken)], ..made(0.1) };
                let mut f = Follower::new(n, every, 0.25, vec![Made { bears: Some(bears), ..made(0.05) }, strong]);
                f.run(350.0);
                let (gap, back) = (f.gap(17.0, 260.0), f.with(n as usize, 260.0));
                let (views, _) = f.views(60.0, 260.0);
                let least = f.came.iter().filter(|v| (60.0..260.0).contains(&v.at)).map(|v| v.list).min().unwrap_or(0);
                let is = format!("{n} contracts, {bears} calls a second, views each {every} s: {gap:.1} s without a view, {views} after, {least} of the list at the least, whole again after {back:.1} s");
                assert!(gap < 11.0 && views as f64 * every > 65.0 && least >= 12 && back < 35.0, "{is}\n{}", f.told(17.0, 60.0));
            }
        }
    }

    #[test]
    fn however_much_the_door_wants_the_list_is_held() {
        // one of the list is refused at first, and the only side bears so many calls a second; the door asks for ever more
        for (bears, every, least, share) in [(12.0, 0.5, 170, 75), (12.0, 1.0, 170, 95), (25.0, 0.5, 200, 98), (25.0, 1.0, 160, 98)] {
            let mut f = Follower::new(9, every, 0.25, vec![Made { bears: Some(bears), refuses: BTreeMap::from([(3, 0.0..8.0)]), ..made(0.05) }]);
            f.door = (4..500).map(|k| (k as f64 / 2.0, 0, DOORS + k)).collect();
            f.run(300.0);
            let (n, whole) = f.views(60.0, 300.0);
            assert!(n >= least && whole * 100 >= n * share && f.gap(60.0, 300.0) < 6.0, "{bears} calls a second, each {every} s: {n} views, {whole} of them whole, {:.1} s without\n{}", f.gap(60.0, 300.0), f.told(60.0, 90.0));
        }
    }

    /// What the door asks for may be such that a side has no good answer to it: it says of that one contract to have no such block,
    /// or its state no more. That costs a view now and then, and never two in a row of one side.
    #[test]
    fn what_is_not_to_be_had_of_one_contract_costs_the_list_a_view_now_and_then() {
        for sides in 1..=2 {
            for how in [Miss::NoBlock, Miss::TooOld] {
                for (each, least) in [(1e9, 0.88), (5.0, 0.75), (1.0, 0.45)] {
                    let odd: BTreeMap<u16, Miss> = (DOORS..DOORS + 200).map(|c| (c, how.clone())).collect();
                    let mut f = Follower::new(5, 0.5, 0.25, vec![Made { odd, ..made(0.05) }; sides]);
                    f.door = (0..200).map(|k| (10.0 + k as f64 * each, k % sides, DOORS + k as u16)).filter(|x| x.0 < 110.0).collect();
                    f.run(120.0);
                    let (n, whole) = f.views(10.0, 120.0);
                    let (gap, all) = (f.gap(10.0, 120.0), if sides == 1 { 200.0 } else { 400.0 });
                    let is = format!("{sides} sides, {how:?}, one each {each} s: {n} views, {whole} of them whole, {gap:.1} s without");
                    assert!(n as f64 > all * least && whole == n && gap < 2.2, "{is}\n{}", f.told(10.0, 24.0));
                }
            }
        }
    }

    /// What a side may say of a slot that it does not prove: that, or what sounds as if it were of the block.
    const SAYS: [fn() -> Miss; 3] = [|| Miss::Refused("no".into()), || Miss::NoBlock, || Miss::TooOld];

    /// The price moves, and slots of three of the list are wanted that are not held; one of them is not to be had of the only side,
    /// or of the quicker one. The others' come all the same, and that one from the other side, if there is one. The views go on.
    #[test]
    fn a_slot_that_one_does_not_prove_keeps_no_others_out() {
        for says in SAYS {
            for n in [1, 3, 4, 20] {
                for behind in [None, Some(0.0), Some(0.5), Some(1.0), Some(1.5), Some(3.0)] {
                    let sides = std::iter::once(Made { slot: BTreeMap::from([(1, says())]), ..made(0.05) }).chain(behind.map(|behind| Made { behind, ..made(0.08) }));
                    let mut f = Follower::new(n, 0.5, 0.25, sides.collect());
                    f.moves = (1..=n.min(3)).flat_map(|c| [(10.0, c, 40), (70.0, c, 2)]).collect();
                    f.run(130.0);
                    let after = |t: f64, lacks: usize| f.came.iter().find(|v| v.at > t && v.lacks <= lacks).map_or(f64::INFINITY, |v| v.at - t);
                    let (left, own, long) = if behind.is_some() { (0, 0, 8.0) } else { (40, 42, 4.0) };
                    let ((views, whole), gap) = (f.views(10.0, 130.0), f.gap(9.0, 130.0));
                    let is = format!("{:?} of one of {n}, another {behind:?} s behind: the slots there after {:.1} s and {:.1} s, {views} views, {whole} of them whole, {gap:.1} s without one", says(), after(10.0, left), after(70.0, own));
                    println!("{is}");
                    let good = after(10.0, left) < long && after(70.0, own) < long && whole == views && gap < 2.2 + 1.5 * behind.unwrap_or(0.0);
                    assert!(good && views > if behind.unwrap_or(0.0) > 1.0 { 150 } else { 190 }, "{is}\n{}", f.told(9.0, 40.0));
                }
            }
        }
    }

    /// Too many new slots for one answer: they come in smaller parts, whether all fails for them or only some contracts are refused.
    #[test]
    fn more_slots_than_one_answer_holds_come_in_parts() {
        for body in [60, 130, 250] {
            for n in [3, 20] {
                let mut f = Follower::new(n, 0.5, 0.25, vec![Made { body, ..made(0.05) }]);
                f.moves = (1..=3).map(|c| (10.0, c, 100)).collect();
                f.run(100.0);
                let there = f.came.iter().find(|v| v.at > 10.0 && v.lacks == 0).map_or(f64::INFINITY, |v| v.at - 10.0);
                let is = format!("{body} of 300 at once, a list of {n}: all after {there:.1} s, {} views, {:.1} s without one", f.views(10.0, 100.0).0, f.gap(9.0, 100.0));
                println!("{is}");
                assert!(there < 10.0 && f.views(10.0, 100.0).0 > 155 && f.gap(9.0, 100.0) < 2.2, "{is}\n{}", f.told(9.0, 30.0));
            }
        }
    }

    /// An address hands each call to one of its machines, and some of these have the blocks later. The first view comes as soon as it
    /// is asked for a block that all of them have.
    #[test]
    fn an_address_with_a_machine_that_is_behind_gives_the_first_view_soon() {
        for (share, late) in [(0.5, 1.0), (0.5, 2.0), (0.3, 2.0), (0.1, 2.0), (0.5, 3.0)] {
            for n in [1, 3, 5, 20, 40, 110] {
                let (mut first, mut whole, mut gap) = (0.0f64, 0.0f64, 0.0f64);
                for seed in 0..20 {
                    let mut f = Follower::new(n, 0.5, 0.25, vec![Made { split: Some((0.0..1e9, share, late)), chance: Chance(seed), ..made(0.05) }]);
                    f.moves = (1..=n.min(3)).map(|c| (0.0, c, 40)).collect();
                    f.run(100.0);
                    let there = f.came.iter().find(|v| v.lacks == 0 && v.list == n as usize).map_or(f64::INFINITY, |v| v.at);
                    (first, whole, gap) = (first.max(f.with(1, 0.0)), whole.max(there), gap.max(f.gap(f.with(1, 0.0), 100.0)));
                    assert!(first < 6.0 + 2.0 * late && whole < 12.0 + 3.0 * late && gap < 6.0, "{share} of the calls {late} s later, a list of {n}, {seed}: {first:.1} s to the first view, {whole:.1} s until it is whole, {gap:.1} s without one\n{}\n\n{}", f.told(0.0, 10.0), f.told_of_gap(1.0, 100.0));
                }
                println!("{share} of the calls {late} s later, a list of {n}: {first:.1} s to the first view, {whole:.1} s until it is whole, {gap:.1} s without one, all at the most");
            }
        }
    }

    /// One of the machines behind an address is far behind for a quarter of a minute, once. That is not held against the address for
    /// long: soon the views are as young as before, and what another does not give is held again.
    #[test]
    fn a_machine_that_was_behind_for_a_while_is_forgotten_soon() {
        for n in [5, 20] {
            for (share, late) in [(0.3, 20.0), (0.3, 4.0), (0.5, 20.0), (0.15, 20.0), (0.5, 2.0)] {
                for beside in ["nobody", "one that is 2.5 s behind", "one that does not give all"] {
                    let (mut oldest, mut fewest, mut gap) = (0.0f64, usize::MAX, 0.0f64);
                    for seed in 0..10 {
                        let side = Made { split: Some((60.0..75.0, share, late)), chance: Chance(seed), ..made(0.05) };
                        let other = match beside {
                            "nobody" => None,
                            "one that is 2.5 s behind" => Some(Made { behind: 2.5, ..made(0.05) }),
                            _ => Some(Made { refuses: BTreeMap::from([(3, 0.0..1e9)]), ..made(0.05) }),
                        };
                        let mut f = Follower::new(n, 0.5, 0.25, std::iter::once(side).chain(other).collect());
                        f.run(200.0);
                        // (it is looked at each quarter of a minute, and then some times more)
                        let ages: Vec<f64> = f.came.iter().filter(|v| v.at > 100.0).map(|v| v.age).collect();
                        (oldest, fewest) = (oldest.max(ages.iter().sum::<f64>() / ages.len() as f64), fewest.min(f.views(100.0, 200.0).1));
                        gap = gap.max(f.gap(30.0, 200.0));
                        // (what half of the calls do not find is not to be had whole while that lasts, if nobody else gives it)
                        assert!(oldest < 0.6 && fewest > 170 && gap < if beside == "nobody" { 17.0 } else { 6.0 }, "{share} of the calls {late} s later, a list of {n}, beside {beside}, {seed}: {oldest:.2} s old, {fewest} whole, {gap:.1} s without\n{}", f.told(58.0, 100.0));
                    }
                    println!("{share} of the calls {late} s later for a while, a list of {n}, beside {beside}: after that {oldest:.2} s old at the most in the mean, {fewest} whole in 100 s at the least; {gap:.1} s without a view");
                }
            }
        }
    }

    /// Where one said "less often" to the first windows, few new slots are asked for at once after that: but who asks for one or two
    /// waits no longer for an answer that never comes than who asks for none.
    #[test]
    fn a_few_new_slots_are_not_waited_for_longer() {
        for at_first in [20, 60, 100, 300] {
            for tired in [0.0, 1.0, 3.0] {
                let hangs = [25.0, 40.0, 55.0].map(|t| (t..t + 0.6, Trouble::Hangs));
                let mut f = Follower::new(3, 0.5, 0.25, vec![Made { trouble: std::iter::once((0.8..0.8 + tired, Trouble::Tired)).chain(hangs).collect(), ..made(0.05) }]);
                f.moves = (1..=3).map(|c| (0.0, c, at_first)).chain((0..300).map(|k| (10.0 + 0.3 * k as f64, 1 + k % 3, 1))).collect();
                f.run(100.0);
                let is = format!("{at_first} slots of each at first, \"less often\" for {tired} s: {:.1} s without a view, {} views", f.gap(20.0, 100.0), f.views(20.0, 100.0).0);
                println!("{is}");
                assert!(f.gap(20.0, 100.0) < 4.0, "{is}\n{}", f.told_of_gap(20.0, 100.0));
            }
        }
    }

    /// One of the list was refused for some seconds, and slots of it are wanted that are not given at all: it is held all the same as
    /// soon as it is given again. It is the slots that are not asked for.
    #[test]
    fn one_of_the_list_is_not_given_up_for_a_slot_that_is_not_to_be_had() {
        for says in SAYS {
            for long in [3.0, 7.0, 20.0, 40.0, 100.0] {
                for n in [1, 5] {
                    let mut f = Follower::new(n, 0.5, 0.25, vec![Made { slot: BTreeMap::from([(1, says())]), refuses: BTreeMap::from([(1, 20.0..20.0 + long)]), ..made(0.05) }]);
                    f.moves = vec![(10.0, 1, 1)];
                    f.run(400.0);
                    // (what was refused for so long is asked for again after as long at the most)
                    let ((views, whole), again) = (f.views(21.0 + 2.2 * long, 400.0), f.with(n as usize, 20.0 + long));
                    let is = format!("{:?} of a slot, and all of it refused for {long} s, a list of {n}: whole again after {again:.1} s; from then on {whole} of {views}", says());
                    println!("{is}");
                    assert!(again < 6.0 + 1.2 * long && whole + 2 > views && whole as f64 > 1.5 * (400.0 - 21.0 - 2.2 * long), "{is}\n{}", f.told(19.0, 60.0 + 2.0 * long));
                }
            }
        }
    }

    /// All sides are away for a while, and slots are wanted since just before: these come as soon as the views do.
    #[test]
    fn new_slots_come_soon_after_all_were_away() {
        for sides in 1..=3 {
            for how in [Trouble::Broken, Trouble::Hangs, Trouble::Stuck, Trouble::Old, Trouble::Tired] {
                for long in [5.0, 10.0, 20.0, 60.0, 180.0, 600.0] {
                    let mut f = Follower::new(5, 0.5, 0.25, vec![Made { trouble: vec![(30.0..30.0 + long, how)], ..made(0.05) }; sides]);
                    f.moves = vec![(29.9, 1, 40), (30.0 + long / 2.0, 2, 5)];
                    f.run(80.0 + long);
                    let view = f.with(1, 30.0 + long);
                    let there = f.came.iter().find(|v| v.at > 30.0 + long && v.lacks == 0).map_or(f64::INFINITY, |v| v.at - 30.0 - long);
                    let is = format!("{sides} away for {long} s, {how:?}: the first view after {view:.1} s, the slots after {there:.1} s");
                    println!("{is}");
                    assert!(view < 16.0 && there < view + 8.0, "{is}\n{}", f.told(29.0, 50.0 + long));
                }
            }
        }
    }

    #[test]
    fn after_a_time_of_less_often_all_is_soon_as_before() {
        for long in [3.0, 10.0, 30.0, 90.0] {
            let mut f = Follower::new(20, 0.5, 0.25, vec![Made { trouble: vec![(30.0..30.0 + long, Trouble::Tired)], ..made(0.05) }]);
            f.run(200.0);
            let (whole, (n, _)) = (f.with(20, 30.0 + long), f.views(30.0 + long, 90.0 + long));
            let during = f.asked.iter().filter(|q| (30.0..30.0 + long).contains(&q.0)).count() as f64;
            assert!(whole < 18.0 && n > 55 && during < 4.0 + long / 3.0, "{long} s of it: whole again after {whole:.1} s, {n} views in the minute after, {during} questions in it\n{}", f.told(29.0, 50.0 + long));
        }
    }

    #[test]
    fn one_that_stands_still_costs_no_views_however_often_they_are_asked_for() {
        for every in [0.0, 0.5] {
            for how in [Trouble::Stuck, Trouble::Old, Trouble::Hangs] {
                let mut f = Follower::new(5, every, 0.25, vec![made(0.05), Made { trouble: vec![(10.0..1e9, how)], ..made(0.02) }]);
                f.run(200.0);
                let (n, whole) = f.views(20.0, 200.0);
                let (gap, most) = (f.gap(20.0, 200.0), if every > 0.0 { 280 } else { 500 });
                assert!(n > most && whole == n && gap < 2.5, "{how:?}, each {every} s: {n} views, {gap:.1} s without\n{}", f.told(100.0, 110.0));
            }
        }
    }

    #[test]
    fn one_contract_that_nobody_gives_is_asked_for_ever_less_often_and_costs_the_others_nothing() {
        let refuses = BTreeMap::from([(2, 0.0..1e9)]);
        let mut f = Follower::new(5, 0.5, 0.25, vec![Made { refuses: refuses.clone(), ..made(0.05) }, Made { refuses, ..made(0.08) }]);
        f.run(300.0);
        let (n, _) = f.views(0.0, 300.0);
        let least = f.came.iter().map(|v| v.list).min().unwrap();
        assert!(n > 450 && least == 4 && f.gap(0.0, 300.0) < 2.0, "{n} views, {least} of the list, {:.1} s without\n{}", f.gap(0.0, 300.0), f.told(0.0, 20.0));
        assert!(f.turns.never(&address(2)) && f.turns.passed.values().all(|p| p.refused == Some(REFUSED.1)), "{:?}", f.turns.passed);
    }

    #[test]
    fn a_call_that_fails_now_and_then_costs_no_view_of_the_list() {
        let mut f = Follower::new(30, 0.5, 0.25, vec![Made { fails: 0.05, ..made(0.05) }]);
        f.run(300.0);
        let (n, whole) = f.views(0.0, 300.0);
        assert!(n > 400 && whole * 100 > n * 97, "{n} views, {whole} of them whole\n{}", f.told(0.0, 20.0));
    }

    #[test]
    fn what_only_a_slower_side_gives_is_asked_of_it_whatever_came_of_it_before() {
        // it was cut off, or hung, just when it was asked for that; and blocks are far apart, so that it often has none yet
        for how in [Trouble::Broken, Trouble::Hangs, Trouble::Tired] {
            for from in 0..20 {
                let first = Made { refuses: BTreeMap::from([(3, 0.0..1e9)]), ..made(0.03) };
                let from = 1.0 + from as f64 * 0.7;
                let mut f = Follower::new(5, 0.5, 2.0, vec![first, Made { trouble: vec![(from..from + 40.0, how)], behind: 1.0, ..made(0.3) }]);
                f.run(from + 100.0);
                assert!(f.with(5, from + 40.0) < 22.0, "{how:?} from {from} on: whole again after {:.1} s\n{}", f.with(5, from + 40.0), f.told(from + 35.0, from + 80.0));
            }
        }
    }

    #[test]
    fn those_that_are_all_slow_give_views_all_the_same() {
        // one or two, slow from the first or from some time on (the way to them, perhaps)
        for sides in [1, 2] {
            for (from, takes) in [(0.0, 1.3), (0.0, 3.0), (30.0, 1.3), (30.0, 3.0)] {
                let slow = Made { trouble: vec![(from..1e9, Trouble::Slow(takes))], ..made(0.05) };
                let mut f = Follower::new(5, 0.5, 0.25, vec![slow; sides]);
                f.run(130.0);
                let ((n, whole), gap) = (f.views(from + 20.0, 130.0), f.gap(from, 130.0));
                assert!(whole == n && n as f64 > 0.8 * (110.0 - from) / (takes + 0.5) && gap < 26.0, "{sides}, {takes} s an answer from {from} on: {n} views, {gap:.1} s without\n{}", f.told(from, from + 30.0));
            }
        }
    }

    #[test]
    fn the_first_to_give_a_view_is_asked_and_the_others_now_and_then() {
        let mut f = Follower::new(5, 0.5, 0.25, vec![made(0.05), made(0.9), Made { behind: 6.0, ..made(0.02) }]);
        f.run(240.0);
        let of = |i: usize| (f.came.iter().filter(|v| v.side == i).count(), f.asked.iter().filter(|q| q.1 == i && !q.3.starts_with("look")).count());
        let (n, whole) = f.views(0.0, 240.0);
        assert!(whole == n && f.gap(5.0, 240.0) < 2.5 && of(0).0 > 380 && (4..25).contains(&of(1).0), "{:?} {:?} {:?}, {:.1} s without\n{}", of(0), of(1), of(2), f.gap(5.0, 240.0), f.told(20.0, 40.0));
        assert!(of(2).1 < 4, "one that is far behind is only looked at: {:?}\n{}", of(2), f.told(20.0, 40.0));
    }

    /// A side that is quick and bears little; ten contracts are held for the door. Where another gives the views about as soon,
    /// they stay; where it gives them much later, as many go as are too much for the quick one.
    #[test]
    fn what_is_held_for_the_door_goes_only_where_that_makes_the_views_sooner() {
        // (as many as it bears with every view)
        for (behind, room) in [(0.0, CONTRACTS), (3.0, 2)] {
            let mut f = Follower::new(1, 0.5, 0.25, vec![Made { bears: Some(9.0), ..made(0.05) }, Made { behind, ..made(0.1) }]);
            f.door = (0..10).map(|k| (3.0 + k as f64, 1, DOORS + k)).collect();
            f.run(120.0);
            let held = f.came.iter().filter(|v| v.at > 60.0).map(|v| v.door).min().unwrap();
            assert!(f.turns.room() >= room && held >= room.min(10) && (room < 10) == (f.turns.room() < 10), "{behind} s behind: room for {}, {held} held\n{}", f.turns.room(), f.told(10.0, 40.0));
        }
    }

    /// The door's small questions pass where the view's larger one does not: it asks nothing before the view had its turn.
    #[test]
    fn who_yields_is_quiet_until_the_view_had_its_turn() {
        let t = Instant::now();
        for (turn, rest) in [(100, 1000), (2700, 2700)] {
            let mut m = Manners::new(PURSE.0);
            assert!(!m.yields(t, Duration::from_millis(turn)), "nobody else asked it");
            m.last[For::Door as usize] = Some(t);
            assert!(m.yields(t, Duration::from_millis(turn)) && !m.rests(For::Views, t));
            assert_eq!(m.until(For::Door), Some(t + Duration::from_millis(rest)));
        }
    }

    /// The forecast's small questions go at once; a flood of them waits; and after "less often" they are fewer for a while.
    #[test]
    fn a_purse_is_for_small_questions_and_not_for_a_flood() {
        let (mut p, now) = (Purse::new(32.0), Cell::new(Instant::now()));
        let later = |ms: u64| now.set(now.get() + Duration::from_millis(ms));
        // questions of four calls, as many as go
        let at_once = |p: &mut Purse| (0..1000).take_while(|_| p.has(now.get()) >= 1.0 && (p.have -= 4.0) == ()).count();
        assert_eq!(at_once(&mut p), 24);
        later(510);
        assert_eq!(at_once(&mut p), 4, "eight a second");
        // one of more than there is, is owed
        p.have = 1.0;
        assert_eq!((p.has(now.get()) >= 1.0, p.have -= 65.0), (true, ()));
        later(2000);
        assert_eq!(at_once(&mut p), 0);
        later(100);
        assert_eq!(at_once(&mut p), 1);
        // told to ask less often: nothing for as long as it is left alone, then half of it from nothing, and all again after
        // some minutes
        later(60_000);
        p.less(now.get() + REST.0);
        later(14_000);
        assert_eq!((at_once(&mut p), p.rate), (0, 16.0));
        later(2010);
        assert_eq!(at_once(&mut p), 4);
        (0..10).for_each(|_| p.less(now.get()));
        assert_eq!((at_once(&mut p), p.rate), (0, 2.0));
        later(300_000);
        assert_eq!(at_once(&mut p), 24);
    }

    /// Told "less often" again soon after, the door rests longer; what it was answered in between makes that shorter again.
    #[test]
    fn what_the_door_was_answered_makes_its_next_rest_shorter() {
        let (mut m, t) = (Manners::new(64.0), Instant::now());
        let at = |ms: u64| t + Duration::from_millis(ms);
        let mut refused = |ms: u64, answers: &[u64]| {
            answers.iter().for_each(|ms| m.answers(For::Door, at(*ms)));
            m.last[For::Door as usize] = Some(at(ms));
            m.less_often(For::Door, at(ms), false).unwrap().as_secs()
        };
        assert_eq!([refused(0, &[]), refused(1100, &[]), refused(3200, &[]), refused(7300, &[])], [1, 2, 4, 4]);
        assert_eq!([refused(11_400, &[11_310]), refused(15_500, &[15_410, 15_420])], [4, 2], "as long after one, half after two");
        assert_eq!(refused(17_600, &[17_510, 17_520, 17_530, 17_540]), 1);
        assert_eq!([refused(18_700, &[18_000, 18_100]), refused(20_800, &[])], [2, 4], "not what was answered while it rested: that was asked before");
    }

    /// Who matters least leaves a far side alone that says "less often", and for longer if it says so again.
    #[test]
    fn at_less_often_the_forecast_yields_first_then_the_door_and_the_views_last() {
        let (mut m, t) = (Manners::new(PURSE.0), Instant::now());
        let at = |s: u64| t + Duration::from_secs(s);
        let who = |m: &Manners, s: u64| [For::Views, For::Door, For::Ahead].map(|w| m.rests(w, at(s)));
        // nobody else asked: the views leave it alone, and so do all
        assert_eq!((m.less_often(For::Views, t, false), who(&m, 1), who(&m, 15)), (Some(REST.0), [true; 3], [false; 3]));
        assert_eq!((m.less_often(For::Views, at(2), false), who(&m, 15)), (Some(REST.0), [false; 3]), "(what was on its way when it was said counts once)");
        // again soon after: twice as long, and so on to the most; after as long without it, as at first
        assert_eq!([16, 47, 108, 229].map(|s| m.less_often(For::Views, at(s), false).unwrap().as_secs()), [30, 60, 120, 120]);
        assert_eq!(m.less_often(For::Views, at(229 + 120 + 121), false), Some(REST.0));
        // the door and the forecast asked of late: the forecast alone leaves it, whoever is told
        let mut m = Manners::new(PURSE.0);
        (m.last[1], m.last[2]) = (Some(at(0)), Some(at(1)));
        assert_eq!((m.less_often(For::Views, at(2), false), who(&m, 2), who(&m, 17)), (None, [false, false, true], [false; 3]));
        assert_eq!((m.less_often(For::Door, at(3), false), who(&m, 3)), (None, [false, false, true]));
        // that was not enough, and the door asked it something since: the door as well. And then the views
        m.last[1] = Some(at(6));
        assert_eq!((m.less_often(For::Views, at(7), false), who(&m, 7)), (None, [false, true, true]));
        assert_eq!((m.less_often(For::Views, at(12), false), who(&m, 12)), (Some(REST.0), [true; 3]));
        // one that yielded and is quiet since is why no longer: then it is the door's turn, which goes on asking; and then the views'
        let mut m = Manners::new(PURSE.0);
        let mut view = |forecast: Option<u64>, door: u64, put: u64| {
            let ms = |n: u64| t + Duration::from_millis(n);
            m.last[2] = forecast.map(ms).or(m.last[2]);
            (m.last[1], m.last[0]) = (Some(ms(door)), Some(ms(put)));
            (m.yields(ms(put + 60), SOON.0), [For::Views, For::Door, For::Ahead].map(|w| m.rests(w, ms(put + 60))))
        };
        assert_eq!(view(Some(0), 400, 500), (true, [false, false, true]));
        assert_eq!(view(None, 700, 900), (true, [false, false, true]), "(what it asked may still count)");
        assert_eq!(view(None, 1900, 1950), (true, [false, true, true]));
        assert_eq!(view(None, 1900, 2920), (false, [false, true, true]));
        assert_eq!(view(None, 1900, 3200), (false, [false, false, true]), "(its rest is over, and it asked nothing since)");
        // told to one of its own questions, the forecast leaves it, and the door too when it is the door's
        let mut m = Manners::new(PURSE.0);
        assert_eq!((m.less_often(For::Ahead, t, false), who(&m, 1)), (Some(REST.0), [false, false, true]));
        assert_eq!((m.less_often(For::Door, t, false), who(&m, 0), who(&m, 1)), (Some(REST_DOOR.0), [false, true, true], [false, false, true]));
        assert_eq!([1, 3, 7, 11].map(|s| m.less_often(For::Door, at(s), false).unwrap().as_secs()), [2, 4, 4, 4], "(somebody waits for the door's)");
        // logs are another matter: said of them it is of nothing else; and where the forecast asks nothing, it asks for no logs
        let mut m = Manners::new(PURSE.0);
        (m.last[For::Ahead as usize], m.last[For::Logs as usize]) = (Some(t), Some(t));
        assert_eq!((m.less_often(For::Logs, t, false), who(&m, 1), m.rests(For::Logs, at(1)), m.purse.rate), (Some(REST.0), [false; 3], true, PURSE.0));
        assert_eq!((m.less_often(For::Views, at(20), false), who(&m, 21), m.rests(For::Logs, at(21))), (Some(REST.0), [true; 3], true));
        let mut m = Manners::new(PURSE.0);
        assert_eq!((m.less_often(For::Ahead, t, false), m.rests(For::Logs, at(1))), (Some(REST.0), true));
        // who takes a contract whole is the first to yield to anybody; and told so himself he takes nothing from the forecast's purse
        let mut m = Manners::new(PURSE.0);
        m.last = [Some(t); 5];
        assert_eq!((m.less_often(For::Views, at(1), false), who(&m, 1), m.rests(For::Whole, at(1))), (None, [false; 3], true));
        let mut m = Manners::new(PURSE.0);
        assert_eq!((m.less_often(For::Whole, t, false), who(&m, 1), m.rests(For::Whole, at(1)), m.purse.rate), (Some(REST.0), [false; 3], true, PURSE.0));
    }

    /// Where most views need nobody, a side may be asked for a few of them at once after it was left alone; all together it is asked no
    /// more often than ever, and one that is asked all the time as evenly as ever.
    #[test]
    fn one_that_was_spared_many_questions_is_asked_a_few_at_once() {
        let now = Instant::now();
        let at = |s: f64| now + Duration::from_secs_f64(s);
        let asked = |saves: bool, blocks: &dyn Fn(f64) -> bool| -> Vec<f64> {
            let mut t = Turns::new(vec![("one".into(), Arc::new(Mutex::new(Manners::new(PURSE.0))))], vec![[1; 20]], Duration::from_millis(500), Duration::ZERO, now);
            t.saves = saves;
            t.looked(0, Ok(vec![(Duration::ZERO, Has::It)]), 1.0, now);
            let (mut out, mut s) = (Vec::new(), 1.0);
            while s < 60.0 {
                if let Some(turn) = t.next(at(s), Some(at(s))).filter(|turn| !turn.look && blocks(s)) {
                    let q = t.asks(turn, Duration::ZERO, 1, &[], BTreeMap::new(), 0, false, at(s));
                    out.push(s);
                    s += 0.05;
                    t.came(&q, [[1; 20]].into(), &BTreeMap::new(), 50.0, at(s));
                }
                s += 0.01;
            }
            out
        };
        // all the time; and for one second in ten
        let (all, some) = (|_: f64| true, |s: f64| s % 10.0 < 1.0);
        let within = |a: &[f64], from: f64, to: f64| a.iter().filter(|s| (from..to).contains(*s)).count();
        for saves in [false, true] {
            // (59 s of twice a second: from one question's end to the next one's, or to its beginning)
            let a = asked(saves, &all);
            assert!((105..=121).contains(&a.len()) && within(&a, 30.0, 40.0) <= 21, "{} times in a minute: {saves}", a.len());
            let a = asked(saves, &some);
            let (least, most) = if saves { (4, 6) } else { (2, 2) };
            assert!((1..6).all(|k| (least..=most).contains(&within(&a, 10.0 * k as f64, 10.0 * k as f64 + 1.0))), "{saves}: {a:?}");
        }
    }

    /// Where the views need nobody, a side that is behind is looked at all the same when that is due. A view that came without a
    /// question is one: no block waits any more. And what it holds is not lacking.
    #[test]
    fn a_side_is_looked_at_when_that_is_due_though_nobody_is_asked_for_a_view() {
        let (now, list) = (Instant::now(), vec![[1; 20], [2; 20]]);
        let one = || Turns::new(vec![("one".into(), Arc::new(Mutex::new(Manners::new(PURSE.0))))], list.clone(), Duration::ZERO, Duration::ZERO, now);
        let looks = |t: &mut Turns, after: Duration| t.look(now + after).map(|x| (x.side, x.look));
        let mut t = one();
        assert_eq!((looks(&mut t, Duration::ZERO), looks(&mut t, Duration::ZERO)), (Some((0, true)), None), "nothing is known of it; and it is being looked at");
        t.looked(0, Ok(vec![(Duration::ZERO, Has::It)]), 1.0, now);
        assert_eq!(looks(&mut t, 10 * LOOKS), None, "it has the blocks at once");
        let mut t = one();
        t.looked(0, Ok(vec![(secs(8), Has::It), (secs(3), Has::It), (secs(1), Has::Not)]), 1.0, now);
        assert_eq!((looks(&mut t, Duration::ZERO), looks(&mut t, LOOKS)), (None, Some((0, true))), "it is some seconds behind");
        t.since = Some(now);
        t.carried(now + secs(1));
        t.beside([[1; 20]].into_iter());
        assert_eq!((t.since, t.last_view(), &t.lacks[..]), (None, Some(now + secs(1)), &[[2; 20]][..]));
    }
}
