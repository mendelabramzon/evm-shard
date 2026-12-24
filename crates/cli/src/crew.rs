//! Several sessions at once, each on a thread of its own, and every question raced: sent to the nearest sessions at
//! once, the first answer that checks is taken -- as cochain's listeners keep the first copy of what several
//! connections bring. A block is answered by whichever node ran it first; a node that lags costs nothing.
//!
//! Who asks still checks every answer (`accept`): a session is only where bytes come from. One whose answer does not
//! check is let go at once. One that dies is replaced; one far slower than the rest is let go now and then, so that
//! a nearer node can take its place.
//!
//! A question is a closure run on a session's thread, owning what it needs; what it brings back is checked on the
//! asker's thread.

use crate::sync::Miss;
use shard_net::{Fail, Peer};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What a session says of itself, for choosing it.
#[derive(Clone, Debug, Default)]
pub struct Tag {
    pub addr: String,
    pub client: String,
    pub eth: u64,
    pub snap: u64,
    pub lists: bool,
}

/// A session a crew can hold: one with a node of the network, or a stand-in in a test.
pub trait Session: Send + 'static {
    fn tag(&self) -> Tag;
    /// Keeps the session for `time`, asking nothing (what the node sends is dealt with).
    fn idle(&mut self, time: Duration) -> Result<(), Fail>;
    fn leave(self);
}

impl Session for Peer {
    fn tag(&self) -> Tag {
        Tag { addr: self.addr.to_string(), client: self.client.clone(), eth: self.eth, snap: self.snap, lists: self.has_access_lists() }
    }
    fn idle(&mut self, time: Duration) -> Result<(), Fail> {
        Peer::idle(self, time)
    }
    fn leave(self) {
        Peer::leave(self)
    }
}

/// A question for one session, run on its thread. Returns whether the session is still good after it.
type Work<S> = Box<dyn FnOnce(&mut S) -> bool + Send>;

struct Member<S> {
    id: u64,
    tag: Tag,
    tx: Sender<Work<S>>,
    alive: Arc<AtomicBool>,
    retire: Arc<AtomicBool>,
    /// Questions given to it and not yet answered: one that has `BUSY` waiting is not given more.
    busy: Arc<AtomicU64>,
    /// Small answers' round trips, averaged (ms). None: none measured yet.
    rtt: Option<f64>,
    wins: u64,
    since: Instant,
}

/// What is said of a member.
#[derive(Clone, Debug)]
pub struct Seen {
    pub tag: Tag,
    pub rtt_ms: Option<f64>,
    pub wins: u64,
    pub secs: u64,
}

struct Shared<S> {
    members: Mutex<Vec<Member<S>>>,
    next_id: AtomicU64,
    races: AtomicU64,
    /// Sessions taken, and let go for being slow or for an answer that did not check.
    joined: AtomicU64,
    culled: AtomicU64,
    stop: &'static AtomicBool,
}

pub struct Crew<S: Session> {
    shared: Arc<Shared<S>>,
}

/// A session far slower than the fastest -- this many times, and slower than `CULL_FLOOR` -- is let go (one at a
/// time, every `CULL_EVERY`, never one younger than `CULL_YOUNG`), and another is looked for.
const CULL_TIMES: f64 = 3.0;
const CULL_FLOOR: f64 = 150.0;
const CULL_EVERY: Duration = Duration::from_secs(60);
const CULL_YOUNG: Duration = Duration::from_secs(120);
/// Where all are far, the slowest is let go for another this long after the last, and twice as long each time it did not
/// help, up to this: on a small network there may be no near node that has room.
const FAR_FIRST: Duration = Duration::from_secs(120);
const FAR_LAST: Duration = Duration::from_secs(3600);
/// A near session that has been there for so long is one to count on.
const NEAR_FOR: Duration = Duration::from_secs(300);

/// Why a session is let go for another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    /// It is far slower than the fastest.
    Beside,
    /// Even the fastest is far, and this is the slowest. The nodes near by are few and mostly full, so the first that let a
    /// stranger in are far ones, and these have a block's state seconds after the near ones (2026-12-24: 4.8 s a block for ten
    /// minutes, by three nodes 270 to 750 ms away; 60 ms by one that was 15 ms away).
    Far,
}

/// Which of these sessions (round trip in ms, age) is let go now, if one is, and why.
fn too_slow(of: &[(f64, Duration)]) -> Option<(usize, Why)> {
    if of.len() < 2 {
        return None;
    }
    let slower = |a: &(usize, &(f64, Duration)), b: &(usize, &(f64, Duration))| a.1 .0.total_cmp(&b.1 .0);
    let fastest = of.iter().map(|x| x.0).fold(f64::MAX, f64::min);
    let (i, old) = of.iter().enumerate().filter(|(_, x)| x.1 >= CULL_YOUNG).max_by(slower)?;
    if old.0 > (CULL_TIMES * fastest).max(CULL_FLOOR) {
        return Some((i, Why::Beside));
    }
    // (the slowest of all, or none while that one is young: else the first that came would go, however near it is beside the others)
    let (i, slowest) = of.iter().enumerate().max_by(slower)?;
    (fastest > CULL_FLOOR && slowest.1 >= CULL_YOUNG).then_some((i, Why::Far))
}

/// When the next session is let go because all are far.
struct Patience {
    since: Instant,
    wait: Duration,
    /// Since when a near one is there.
    near: Option<Instant>,
}

impl Patience {
    fn new(now: Instant) -> Patience {
        Patience { since: now, wait: FAR_FIRST, near: None }
    }

    /// Whether a near session is there at `now`: once one has been for a while, all begins anew. (One whose round trip is now a
    /// little under the line and now a little over it is none.)
    fn seen(&mut self, near: bool, now: Instant) {
        self.near = near.then(|| self.near.unwrap_or(now));
        if self.near.is_some_and(|t| now.duration_since(t) >= NEAR_FOR) {
            (self.since, self.wait) = (now, FAR_FIRST);
        }
    }

    /// Whether the time has come, at `now`; if so the next is twice as far off.
    fn spent(&mut self, now: Instant) -> bool {
        if now.duration_since(self.since) < self.wait {
            return false;
        }
        (self.since, self.wait) = (now, (self.wait * 2).min(FAR_LAST));
        true
    }
}
/// A round trip not yet measured is taken for this (ms): a new session is tried now and then, not first.
const UNKNOWN_RTT: f64 = 400.0;
/// Every this many races, every session is asked (a new one is measured, a far one may have come nearer).
const EXPLORE: u64 = 16;
/// An answer is waited for no longer than this (a session's own requests give up sooner).
const ANSWER_WAIT: Duration = Duration::from_secs(40);
/// No session at all: one is waited for this long before the question fails.
const SESSION_WAIT: Duration = Duration::from_secs(60);
/// A session with this many questions waiting is not given more (a slow one cannot pile them up).
const BUSY: u64 = 2;

fn serve<S: Session>(mut s: S, rx: std::sync::mpsc::Receiver<Work<S>>, alive: Arc<AtomicBool>, retire: Arc<AtomicBool>, stop: &'static AtomicBool) {
    loop {
        if stop.load(Relaxed) || retire.load(Relaxed) {
            alive.store(false, Relaxed);
            s.leave();
            return;
        }
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(work) => {
                if !work(&mut s) {
                    alive.store(false, Relaxed);
                    return;
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if s.idle(Duration::from_millis(1)).is_err() {
                    alive.store(false, Relaxed);
                    return;
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                alive.store(false, Relaxed);
                s.leave();
                return;
            }
        }
    }
}

impl<S: Session> Shared<S> {
    fn add(&self, s: S) {
        let (tx, rx) = channel::<Work<S>>();
        let (alive, retire, busy) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
        let (id, tag) = (self.next_id.fetch_add(1, Relaxed), s.tag());
        let (a, r, stop) = (alive.clone(), retire.clone(), self.stop);
        if std::thread::Builder::new().name(format!("session-{id}")).spawn(move || serve(s, rx, a, r, stop)).is_err() {
            eprintln!("crew: no thread for a session: it is not taken");
            return;
        }
        self.joined.fetch_add(1, Relaxed);
        self.members.lock().unwrap().push(Member { id, tag, tx, alive, retire, busy, rtt: None, wins: 0, since: Instant::now() });
    }

    /// An answer's time, noted on the session's thread: a small answer's is its round trip (and the node's own wait for
    /// the block, which is what counts); no answer in time, as slow as the wait.
    fn timed<T>(&self, id: u64, took: Duration, small: bool, r: &Result<T, Fail>) {
        let mut m = self.members.lock().unwrap();
        let Some(x) = m.iter_mut().find(|x| x.id == id) else { return };
        let ms = took.as_secs_f64() * 1e3;
        match r {
            Ok(_) if small => x.rtt = Some(x.rtt.map_or(ms, |r| 0.8 * r + 0.2 * ms)),
            Err(Fail::Timeout) => x.rtt = Some(x.rtt.map_or(ms, |r| r.max(ms))),
            _ => {}
        }
    }

    fn live(&self) -> usize {
        self.members.lock().unwrap().iter().filter(|m| m.alive.load(Relaxed) && !m.retire.load(Relaxed)).count()
    }
}

impl<S: Session> Crew<S> {
    /// A crew that keeps `want` sessions, beginning with `first` if there is one. `dial` gives another session when
    /// one is wanted (it may take long; `None`: none for now, asked again in a moment). Everything ends when `stop`
    /// is set.
    pub fn new(want: usize, first: Option<S>, mut dial: Box<dyn FnMut(&AtomicBool) -> Option<S> + Send>, stop: &'static AtomicBool) -> Crew<S> {
        let shared = Arc::new(Shared { members: Mutex::new(Vec::new()), next_id: AtomicU64::new(1), races: AtomicU64::new(0), joined: AtomicU64::new(0), culled: AtomicU64::new(0), stop });
        if let Some(s) = first {
            shared.add(s);
        }
        let keeper = shared.clone();
        let started = std::thread::Builder::new()
            .name("crew".into())
            .spawn(move || {
                let mut culled_at = Instant::now();
                let mut far = Patience::new(culled_at);
                while !keeper.stop.load(Relaxed) {
                    keeper.members.lock().unwrap().retain(|m| m.alive.load(Relaxed));
                    if keeper.live() < want.max(1) {
                        match dial(keeper.stop) {
                            Some(s) => keeper.add(s),
                            None => std::thread::sleep(Duration::from_millis(200)),
                        }
                        continue;
                    }
                    if culled_at.elapsed() >= CULL_EVERY {
                        culled_at = Instant::now();
                        let m = keeper.members.lock().unwrap();
                        let measured: Vec<(&Member<S>, f64)> = m.iter().filter(|x| x.alive.load(Relaxed) && !x.retire.load(Relaxed)).filter_map(|x| x.rtt.map(|r| (x, r))).collect();
                        far.seen(measured.iter().any(|x| x.1 <= CULL_FLOOR), culled_at);
                        let of: Vec<(f64, Duration)> = measured.iter().map(|(x, r)| (*r, x.since.elapsed())).collect();
                        if let Some((i, why)) = too_slow(&of) {
                            if why == Why::Beside || far.spent(culled_at) {
                                measured[i].0.retire.store(true, Relaxed);
                                keeper.culled.fetch_add(1, Relaxed);
                            }
                        }
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            });
        if started.is_err() {
            crate::die("no thread for the crew");
        }
        Crew { shared }
    }

    /// Up to `n` live sessions that are not busy, the nearest first (every `EXPLORE`th time all of them). Waits for
    /// one if there is none.
    fn pick(&self, n: usize) -> Vec<(u64, Sender<Work<S>>, Arc<AtomicU64>)> {
        let (until, explore) = (Instant::now() + SESSION_WAIT, self.shared.races.fetch_add(1, Relaxed) % EXPLORE == EXPLORE - 1);
        loop {
            {
                let m = self.shared.members.lock().unwrap();
                let mut live: Vec<&Member<S>> = m.iter().filter(|x| x.alive.load(Relaxed) && !x.retire.load(Relaxed) && x.busy.load(Relaxed) < BUSY).collect();
                if !live.is_empty() {
                    live.sort_by(|a, b| a.rtt.unwrap_or(UNKNOWN_RTT).partial_cmp(&b.rtt.unwrap_or(UNKNOWN_RTT)).unwrap());
                    let take = if explore { live.len() } else { n.max(1).min(live.len()) };
                    return live[..take].iter().map(|x| (x.id, x.tx.clone(), x.busy.clone())).collect();
                }
            }
            if Instant::now() >= until || self.shared.stop.load(Relaxed) {
                return Vec::new();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// What the asker found of an answer: it did not check (the session is let go), or it was the one taken.
    fn judge(&self, id: u64, bad: bool, won: bool) {
        let mut m = self.shared.members.lock().unwrap();
        let Some(x) = m.iter_mut().find(|x| x.id == id) else { return };
        if bad {
            x.retire.store(true, Relaxed);
            self.shared.culled.fetch_add(1, Relaxed);
        }
        if won {
            x.wins += 1;
        }
    }

    /// Asks `n` sessions at once (the nearest) and takes the first answer `accept` takes. An answer `accept` refuses
    /// as not checking (`Miss::Bad`) lets its session go. `small`: the answer is small enough that its time is a
    /// round trip (and is counted as one).
    pub fn race<T: Send + 'static, R>(&self, n: usize, small: bool, fetch: Arc<dyn Fn(&mut S) -> Result<T, Fail> + Send + Sync>, accept: &mut dyn FnMut(T) -> Result<R, Miss>) -> Result<R, Miss> {
        let picked = self.pick(n);
        let (rtx, rrx) = channel::<(u64, Result<T, Fail>)>();
        let mut sent = 0;
        for (id, tx, busy) in picked {
            let (f, rtx, shared) = (fetch.clone(), rtx.clone(), self.shared.clone());
            busy.fetch_add(1, Relaxed);
            let b = busy.clone();
            let work: Work<S> = Box::new(move |s: &mut S| {
                let t0 = Instant::now();
                let r = f(s);
                b.fetch_sub(1, Relaxed);
                // the time of every answer is noted here, whether its race is over or not
                shared.timed(id, t0.elapsed(), small, &r);
                // a session that only took too long goes on (a late answer is read as nobody's); any other failure ends it
                let keep = matches!(r, Ok(_) | Err(Fail::Timeout));
                let _ = rtx.send((id, r));
                keep
            });
            if tx.send(work).is_ok() {
                sent += 1;
            } else {
                busy.fetch_sub(1, Relaxed);
            }
        }
        drop(rtx);
        if sent == 0 {
            return Err(Miss::Peer(Fail::Io("no session".into())));
        }
        let mut last = Miss::NoState;
        loop {
            match rrx.recv_timeout(ANSWER_WAIT) {
                Ok((id, r)) => match r {
                    Ok(t) => match accept(t) {
                        Ok(x) => {
                            self.judge(id, false, true);
                            return Ok(x);
                        }
                        Err(m) => {
                            self.judge(id, matches!(m, Miss::Bad(_)), false);
                            last = m;
                        }
                    },
                    Err(f) => last = Miss::Peer(f),
                },
                // every question answered (or its session gone), and none taken
                Err(RecvTimeoutError::Disconnected) => return Err(last),
                Err(RecvTimeoutError::Timeout) => return Err(Miss::Peer(Fail::Timeout)),
            }
        }
    }

    /// The sessions held, the nearest first.
    pub fn seen(&self) -> Vec<Seen> {
        let m = self.shared.members.lock().unwrap();
        let mut v: Vec<Seen> = m.iter().filter(|x| x.alive.load(Relaxed)).map(|x| Seen { tag: x.tag.clone(), rtt_ms: x.rtt, wins: x.wins, secs: x.since.elapsed().as_secs() }).collect();
        v.sort_by(|a, b| a.rtt_ms.unwrap_or(UNKNOWN_RTT).partial_cmp(&b.rtt_ms.unwrap_or(UNKNOWN_RTT)).unwrap());
        v
    }

    /// Sessions taken since the start, and let go for being slow or giving an answer that did not check.
    pub fn counts(&self) -> (u64, u64) {
        (self.shared.joined.load(Relaxed), self.shared.culled.load(Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// A stand-in session: it answers `answer` after `delay`, or fails.
    struct Fake {
        name: &'static str,
        delay: Duration,
        answer: Result<u32, Fail>,
        idles: Arc<AtomicUsize>,
    }

    impl Session for Fake {
        fn tag(&self) -> Tag {
            Tag { addr: self.name.into(), ..Default::default() }
        }
        fn idle(&mut self, t: Duration) -> Result<(), Fail> {
            self.idles.fetch_add(1, Relaxed);
            std::thread::sleep(t);
            Ok(())
        }
        fn leave(self) {}
    }

    fn fake(name: &'static str, ms: u64, answer: Result<u32, Fail>) -> Fake {
        Fake { name, delay: Duration::from_millis(ms), answer, idles: Arc::new(AtomicUsize::new(0)) }
    }

    fn ask() -> Arc<dyn Fn(&mut Fake) -> Result<(u32, &'static str), Fail> + Send + Sync> {
        Arc::new(|s: &mut Fake| {
            std::thread::sleep(s.delay);
            s.answer.clone().map(|a| (a, s.name))
        })
    }

    fn stop() -> &'static AtomicBool {
        Box::leak(Box::new(AtomicBool::new(false)))
    }

    /// A crew of the stand-ins given, and no more to be had.
    fn crew_of(sessions: Vec<Fake>) -> (Crew<Fake>, &'static AtomicBool) {
        let stop = stop();
        let crew = Crew::new(sessions.len(), None, Box::new(|_| None), stop);
        for s in sessions {
            crew.shared.add(s);
        }
        (crew, stop)
    }

    #[test]
    fn the_slowest_session_is_let_go_beside_a_far_faster_one_and_where_all_are_far() {
        let (old, young) = (CULL_YOUNG, CULL_YOUNG / 2);
        // one is near: those that are far slower go; never one that has just come
        assert_eq!(too_slow(&[(15.0, old), (269.0, old), (753.0, old)]), Some((2, Why::Beside)));
        assert_eq!(too_slow(&[(15.0, old), (269.0, old), (753.0, young)]), Some((1, Why::Beside)));
        for none in [vec![], vec![(753.0, old)], vec![(15.0, old), (753.0, young)], vec![(15.0, old), (140.0, old)], vec![(100.0, old), (160.0, old), (290.0, old)]] {
            assert_eq!(too_slow(&none), None, "{none:?}");
        }
        // all are far, and none far slower than the fastest: the slowest makes room, once it has had its time
        assert_eq!(too_slow(&[(269.0, old), (288.0, old), (753.0, old)]), Some((2, Why::Far)));
        assert_eq!(too_slow(&[(269.0, young), (753.0, old), (288.0, young)]), Some((1, Why::Far)));
        // never another in its place: the first that came is the only old one for a while, and may be the nearest
        for none in [[(200.0, old), (250.0, young), (590.0, young)], [(200.0, young), (250.0, old), (590.0, young)]] {
            assert_eq!(too_slow(&none), None, "{none:?}");
        }
    }

    #[test]
    fn where_no_near_node_is_to_be_had_sessions_are_let_go_less_and_less_often() {
        let t = Instant::now();
        let mut far = Patience::new(t);
        let minute = |m: u64| t + Duration::from_secs(60 * m);
        let mut gone = |from: u64, to: u64, near: &dyn Fn(u64) -> bool| -> Vec<u64> {
            (from..=to)
                .filter(|m| {
                    far.seen(near(*m), minute(*m));
                    !near(*m) && far.spent(minute(*m))
                })
                .collect()
        };
        // (one that is near at every other look is not one to count on)
        assert_eq!(gone(0, 240, &|m| m % 2 == 1), [2, 6, 14, 30, 62, 122, 182]);
        // once one has been there for some minutes and goes, all begins anew
        assert_eq!(gone(241, 260, &|m| m <= 250), [252, 256]);
    }

    #[test]
    fn the_first_answer_that_checks_is_taken() {
        let (crew, stop) = crew_of(vec![fake("slow", 300, Ok(2)), fake("fast", 10, Ok(1))]);
        // both asked: the fast one's answer comes first
        let t0 = Instant::now();
        assert_eq!(crew.race(2, true, ask(), &mut |(a, who)| Ok((a, who))), Ok((1, "fast")));
        assert!(t0.elapsed() < Duration::from_millis(250), "the slow one is not waited for");
        // the fast one's answer does not check (as a node that has not run the block yet): the slow one's is taken
        assert_eq!(crew.race(2, true, ask(), &mut |(a, who)| if a == 1 { Err(Miss::NoState) } else { Ok(who) }), Ok("slow"));
        // none checks: the last word is said
        assert_eq!(crew.race(2, true, ask(), &mut |_: (u32, &str)| Err::<(), _>(Miss::NoState)), Err(Miss::NoState));
        // measured -- the slow one's answers too, though their races were over: the fast one is the nearer, and a
        // question for one goes to it
        std::thread::sleep(Duration::from_millis(700));
        let seen = crew.seen();
        assert_eq!(seen[0].tag.addr, "fast");
        assert!(seen[0].rtt_ms.unwrap() < seen[1].rtt_ms.unwrap());
        assert_eq!(crew.race(1, true, ask(), &mut |(_, who)| Ok(who)), Ok("fast"));
        stop.store(true, Relaxed);
    }

    #[test]
    fn a_session_whose_answer_does_not_check_is_let_go_and_one_that_fails_ends() {
        let (crew, stop) = crew_of(vec![fake("liar", 5, Ok(7)), fake("gone", 5, Err(Fail::Disconnected(4))), fake("honest", 60, Ok(1))]);
        assert_eq!(crew.race(3, true, ask(), &mut |(a, who)| if a == 7 { Err(Miss::Bad("a proof that does not hold")) } else { Ok(who) }), Ok("honest"));
        std::thread::sleep(Duration::from_millis(200));
        let left: Vec<String> = crew.seen().into_iter().map(|s| s.tag.addr).collect();
        assert_eq!(left, ["honest"], "the liar was let go, the one that failed ended");
        assert_eq!(crew.counts(), (3, 1));
        stop.store(true, Relaxed);
    }

    #[test]
    fn a_session_with_questions_waiting_is_given_no_more() {
        let (crew, stop) = crew_of(vec![fake("stuck", 400, Ok(9)), fake("free", 5, Ok(1))]);
        // the stuck one takes two questions and is busy: the next races go to the free one alone
        for _ in 0..2 {
            assert_eq!(crew.race(2, true, ask(), &mut |(_, who)| Ok(who)), Ok("free"));
        }
        let t0 = Instant::now();
        for _ in 0..5 {
            assert_eq!(crew.race(2, true, ask(), &mut |(_, who)| Ok(who)), Ok("free"));
        }
        assert!(t0.elapsed() < Duration::from_millis(300), "nothing waits behind the stuck one");
        stop.store(true, Relaxed);
    }

    #[test]
    fn sessions_wait_between_questions_and_a_missing_one_is_dialled() {
        let stop = stop();
        let idles = Arc::new(AtomicUsize::new(0));
        let mut queue = vec![Fake { name: "second", delay: Duration::from_millis(5), answer: Ok(2), idles: idles.clone() }];
        let crew = Crew::new(2, Some(Fake { name: "first", delay: Duration::from_millis(5), answer: Ok(1), idles: idles.clone() }), Box::new(move |_| queue.pop()), stop);
        // the crew wants two: the second is dialled at once
        let t0 = Instant::now();
        while crew.seen().len() < 2 && t0.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(crew.seen().len(), 2);
        std::thread::sleep(Duration::from_millis(100));
        assert!(idles.load(Relaxed) > 0, "a session with nothing to do keeps its peer answered");
        stop.store(true, Relaxed);
        // a crew with nobody: the question waits, then fails (here at once: told to stop)
        let (empty, stop2) = crew_of(Vec::new());
        stop2.store(true, Relaxed);
        assert_eq!(empty.race(2, true, ask(), &mut |(a, _)| Ok(a)), Err(Miss::Peer(Fail::Io("no session".into()))));
    }
}
