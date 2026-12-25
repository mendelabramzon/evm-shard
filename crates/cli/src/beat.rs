//! When to ask one that proves the state after its newest block and after no other ([`crate::far::Far::newest`]).
//!
//! For what goes in one round any moment will do: the answer is of whichever block is the newest there. But what the first
//! proofs show to be needed beside is asked for in a second round, of the same block, and that one has to be the newest there
//! still. On Base it is for 200 ms, and a round takes about a hundred: put at any moment, a second round is too late every other
//! time. So such a one is asked when it has just got a block. When that is, its answers say: the block they are of had come
//! there by then, and the next one had not; and when that block came here is known.
//!
//! A block may be heard late, for reasons of the network that brings it here, and where one slow peer is all there is many are,
//! each by another while. But they are made evenly, and none is heard early: so when one should have come is told by the earliest
//! of the last ones ([`Rhythm`]).

use std::time::Duration;

/// So many of the last blocks tell how far apart they are, and so many when the newest should have come: by the latest of the
/// earliest eighth of them (the very first of all may be a slip of the clock).
pub const LAST: usize = 120;
const PHASE: usize = 60;
const EARLIEST: usize = 8;
/// Of a second, in ns.
const HUNDREDTH: f64 = 1e7;
/// Where so little of the time between two blocks is left beside a round, no moment is better than another.
const LITTLE: f64 = 0.1;
/// No block is waited for longer than so (ms): one that is far off is not the next one.
const MOST: f64 = 500.0;
/// So many ms after a block should have been heard nobody brings them, it seems.
const SILENT: f64 = 1000.0;
/// What is said of a block so many ms from the present says nothing of when the next one comes.
const FAR: f64 = 60_000.0;

/// When the blocks come here.
#[derive(Clone, Copy, Debug)]
pub struct Rhythm {
    /// The newest one; when it came, or should have, in ns since 1970; and how far apart they are, in ns.
    number: u64,
    at: f64,
    apart: f64,
    /// When it did come.
    heard: f64,
}

/// Of these, put in order, the one at the end of the first `nth` part (2: the middle).
fn end_of(nth: usize, mut of: Vec<f64>) -> Option<f64> {
    of.sort_by(f64::total_cmp);
    of.get(of.len() / nth).copied()
}

impl Rhythm {
    /// By these, the newest first: their numbers, and when each was heard.
    pub fn of(last: &[(u64, u64)]) -> Option<Rhythm> {
        let (number, heard) = *last.first()?;
        // (over as many blocks as can be: then what is wrong with one of them is little)
        let steps = last.iter().zip(&last[last.len().div_ceil(2)..]).filter(|(b, a)| b.0 > a.0);
        let apart = end_of(2, steps.map(|(b, a)| (b.1 as f64 - a.1 as f64) / (b.0 - a.0) as f64).collect()).filter(|x| *x > 0.0)?;
        // (every chain has settled on a whole number of hundredths of a second: what is as good as one is that. By half a
        // millisecond too much the first of sixty would seem to have come thirty too soon)
        let whole = (apart / HUNDREDTH).round() * HUNDREDTH;
        let apart = if (apart - whole).abs() < apart / 100.0 { whole } else { apart };
        let off = end_of(EARLIEST, last.iter().take(PHASE).map(|(n, t)| (*t as f64 - heard as f64) + number.saturating_sub(*n) as f64 * apart).collect())?;
        Some(Rhythm { number, at: heard as f64 + off, apart, heard: heard as f64 })
    }

    /// Whether the next block should have been heard long since. Then a newest block is not to be asked for: it is one of those
    /// that nobody told of, and what is proved of it could be held to nothing. (By when the newest was heard, too: after a pause of
    /// the chain itself the blocks before it say for as long as they count here that all of those after it are late.)
    pub fn silent(&self, now: u64) -> bool {
        self.age(self.number + 1, now) > SILENT && now as f64 - self.heard > self.apart + SILENT * 1e6
    }

    /// How long before `now` this block came, in ms (less than 0: it comes after it).
    fn age(&self, number: u64, now: u64) -> f64 {
        ((now as f64 - self.at) + (self.number as f64 - number as f64) * self.apart) / 1e6
    }
}

/// How it is with one far side, in ms.
#[derive(Clone, Copy, Debug, Default)]
pub struct Beat {
    /// How long after a block came here a question has to be put that is the first to find it there. Less than 0: it is there
    /// before it is here.
    comes: f64,
    /// How long a round takes. 0: not known yet.
    round: f64,
}

impl Beat {
    /// How long to wait with a question: not at all, if a second round after it would be in time; else until the next block is
    /// there, and a little. And in any case until the block `first` is there: those before it are of no use.
    pub fn wait(&self, r: &Rhythm, now: u64, first: u64) -> Duration {
        let apart = r.apart / 1e6;
        let room = apart - self.round;
        if self.round <= 0.0 || room < LITTLE * apart {
            return Duration::ZERO;
        }
        // for how long the block that is found now has been there; and what may differ from one time to the next
        let (there, some) = ((r.age(r.number, now) - self.comes).rem_euclid(apart), room.min(self.round));
        let early = self.comes + 0.25 * some - r.age(first, now);
        if early > 0.0 {
            return Duration::from_secs_f64(early.min(MOST) / 1e3);
        }
        if there + self.round + 0.3 * some <= apart {
            return Duration::ZERO;
        }
        Duration::from_secs_f64((apart - there + 0.25 * some) / 1e3)
    }

    /// It was asked at this moment, and answered of this block, in so many rounds that took so many ms together; `gone`: in the
    /// last of them it had the next one.
    pub fn met(&mut self, r: &Rhythm, number: u64, asked: u64, rounds: u32, took: f64, gone: bool) {
        let (round, apart, age) = (took / f64::from(rounds.max(1)), r.apart / 1e6, r.age(number, asked));
        if age.abs() > FAR {
            return;
        }
        self.round = if self.round <= 0.0 { round } else { 0.8 * self.round + 0.2 * round };
        // the block was there when the first question came, and not yet the next one; nor when the last came, or by then it was
        let mut comes = self.comes.max(age - apart).min(age);
        let last = age + round * f64::from(rounds.saturating_sub(1)) - apart;
        if rounds > 1 {
            comes = if gone { comes.min(last) } else { comes.max(last) };
        }
        // (half of the way: neither blocks nor answers come so evenly that one of them says it)
        self.comes += (comes - self.comes) / 2.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: f64 = 1e6;

    struct Dice(u64);

    impl Dice {
        fn next(&mut self) -> f64 {
            self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) as f64 / (1u64 << 31) as f64
        }
    }

    /// The last blocks as they were heard until `t`.
    fn heard(here: &[f64], t: f64) -> Rhythm {
        let newest = here.partition_point(|x| *x <= t + 1000.0).min(here.len() - 1);
        let last: Vec<(u64, u64)> = (newest.saturating_sub(LAST)..=newest).rev().filter(|i| here[*i] <= t).map(|i| (i as u64, (here[i] * MS) as u64)).collect();
        Rhythm::of(&last).unwrap()
    }

    /// Asked every half a second, and sooner where a view came to nothing, for blocks 200 ms apart, each of which is there `later`
    /// than here (its way there and the question's taken together), every view in two rounds: of how many in a hundred the second
    /// was too late. Here one block in twenty is heard up to 400 ms later than it should be; and of each eighty the last forty come
    /// `slow` later, by another peer.
    fn late(later: impl Fn(f64) -> f64, round: f64, uneven: f64, slow: f64, timed: bool) -> f64 {
        let (mut b, mut t, mut n, mut dice) = (Beat::default(), 5000.0, [0u32; 2], Dice(7));
        let here = |i: i32| 1000.0 + f64::from(i) * 200.0 + f64::from(i / 40 % 2) * slow;
        let here: Vec<f64> = (0..2000).map(|i| here(i) + uneven * dice.next() + if dice.next() < 0.05 { 400.0 * dice.next() } else { 0.0 }).collect();
        let there: Vec<f64> = (0..2000).map(|i| 1000.0 + i as f64 * 200.0 + later(i as f64) + 20.0 * dice.next()).collect();
        let newest = |t: f64| there.iter().rposition(|x| *x <= t).unwrap();
        while t < 390_000.0 {
            let wait = b.wait(&heard(&here, t), (t * MS) as u64, 0).as_secs_f64() * 1e3;
            assert!(wait < 260.0);
            t += if timed { wait } else { 0.0 };
            let block = newest(t);
            let gone = newest(t + round) != block;
            b.met(&heard(&here, t), block as u64, (t * MS) as u64, 2, 2.0 * round, gone);
            if t > 20_000.0 {
                n[gone as usize] += 1;
            }
            t += 2.0 * round + if gone { 100.0 } else { 500.0 - 2.0 * round } + 40.0 * dice.next();
        }
        100.0 * n[1] as f64 / (n[0] + n[1]) as f64
    }

    /// Whether the blocks are there before or long after they are here, and also when that changes, or when they come here most
    /// unevenly: it is found out when to ask, and few second rounds are too late, where at any moment a quarter to three quarters
    /// of them would be.
    #[test]
    fn it_is_learned_when_one_has_just_got_a_block() {
        let mut bad = Vec::new();
        for later in [-90.0, -20.0, 0.0, 60.0, 150.0, 900.0] {
            for (round, uneven, slow, most) in [(50.0, 20.0, 0.0, 3.0), (100.0, 20.0, 0.0, 5.0), (100.0, 80.0, 0.0, 5.0), (140.0, 20.0, 0.0, 5.0), (100.0, 300.0, 0.0, 6.0), (100.0, 20.0, 200.0, 5.0)] {
                let [timed, any] = [true, false].map(|timed| late(|_| later, round, uneven, slow, timed));
                let is = format!("{later} ms later, rounds of {round}, heard up to {uneven} apart and by turns {slow} later: {timed:.1} % too late, at any moment {any:.1} %");
                println!("{is}");
                bad.extend(Some(is).filter(|_| timed > most || any < 20.0 || timed > any / 3.0));
            }
        }
        let changes = late(|i| if i < 900.0 { -20.0 } else { 80.0 }, 100.0, 20.0, 0.0, true);
        println!("it changes in the middle: {changes:.1} % too late");
        assert!(bad.is_empty() && changes < 7.0, "{changes:.1} %; {}", bad.join("\n"));
    }

    /// Nothing is waited for before anything is known, where a block stays the newest for long, or where no moment is early
    /// enough; and never longer than for the next block.
    #[test]
    fn it_is_waited_only_where_that_helps() {
        let of = |apart: f64| Rhythm { number: 1000, at: 1e18, apart: apart * MS, heard: 1e18 };
        let at = |ms: f64| (1e18 + ms * MS) as u64;
        let wait = |b: &Beat, age: f64, apart: f64| b.wait(&of(apart), at(age), 0).as_secs_f64() * 1e3;
        let mut b = Beat::default();
        assert_eq!(wait(&b, 190.0, 200.0), 0.0);
        // (a block is there 30 ms after it was heard here and for 200 ms, and a round takes 100: by two of the answers)
        for _ in 0..12 {
            b.met(&of(200.0), 1000, at(31.0), 1, 100.0, false);
            b.met(&of(200.0), 999, at(29.0), 1, 100.0, false);
        }
        assert!((b.round - 100.0).abs() < 1e-6 && (28.0..32.0).contains(&b.comes), "{b:?}");
        assert_eq!([31.0, 60.0, 98.0].map(|age| wait(&b, age, 200.0)), [0.0; 3]);
        for age in [0.0, 105.0, 150.0, 228.0, 310.0, 1150.0] {
            let w = wait(&b, age, 200.0);
            assert!((20.0..160.0).contains(&w) && ((age + w - b.comes) % 200.0 - 25.0).abs() < 1.0, "{age}: {w}");
        }
        assert_eq!([31.0, 700.0, 1700.0, 1890.0].map(|age| wait(&b, age, 2000.0)), [0.0; 4]);
        assert!((1.0..100.0).contains(&wait(&b, 1990.0, 2000.0)));
        assert_eq!([0.0, 50.0, 99.0].map(|age| wait(&b, age, 105.0)), [0.0; 3], "too little is left of the time");
        // one who wants the next block and none before it waits for that one, if it is not far off
        let first = |age: f64, first: u64| b.wait(&of(200.0), at(age), first).as_secs_f64() * 1e3;
        assert!(first(60.0, 1000) == 0.0 && (190.0..200.0).contains(&first(60.0, 1001)) && first(60.0, 1010) == MOST);
        // and a block that does not come for a second is not waited for by asking for it, however far apart they are
        assert_eq!([(1190.0, 200.0), (1210.0, 200.0), (2900.0, 2000.0), (3100.0, 2000.0)].map(|(age, apart)| of(apart).silent(at(age))), [false, true, false, true]);
    }

    /// The chain stands still for ten seconds and goes on: its blocks come again, and it is not said for as long as those before
    /// the pause count that nobody brings any. If it stands still once more, that is said (a second later for a while: by the pause
    /// they seem to be further apart than they are).
    #[test]
    fn after_a_pause_the_blocks_that_come_again_are_blocks() {
        for apart in [200.0, 2000.0] {
            let here: Vec<f64> = (0..300).map(|i| 1000.0 + f64::from(i) * apart + if i < 100 { 0.0 } else { 10_000.0 }).collect();
            for i in 60..300 {
                let of = heard(&here, here[i]);
                assert!([0.0, apart / 2.0, apart + 900.0].iter().all(|late| !of.silent(((here[i] + late) * MS) as u64)), "{apart} ms apart, the block {i}");
                assert!(of.silent(((here[i] + apart + 3000.0) * MS) as u64), "{apart} ms apart, nothing after the block {i}");
            }
        }
    }

    /// One that was heard late, or not at all, changes nothing; and a few are enough to begin with.
    #[test]
    fn when_a_block_came_is_told_by_the_last_ones_together() {
        let (now, ms) = (1_800_000_000_000_000_000u64, 1_000_000u64);
        assert!(Rhythm::of(&[]).is_none() && Rhythm::of(&[(5, now)]).is_none() && Rhythm::of(&[(5, now), (4, now)]).is_none());
        let r = Rhythm::of(&[(5, now), (4, now - 200 * ms)]).unwrap();
        assert!((r.age(5, now + 50 * ms) - 50.0).abs() < 0.1 && (r.age(3, now) - 400.0).abs() < 0.1 && (r.age(6, now) + 200.0).abs() < 0.1);
        let even = |n: u64| now - (1000 - n) * 200 * ms;
        let last: Vec<(u64, u64)> = (0..LAST as u64).map(|k| 1000 - k).filter(|n| n % 13 != 5).map(|n| (n, even(n) + if n % 9 == 1 { 700 * ms } else { 0 })).collect();
        assert_eq!(last[0], (1000, now + 700 * ms), "the newest itself was heard late");
        let r = Rhythm::of(&last).unwrap();
        assert!((r.apart - 200.0 * MS).abs() < 1.0 && r.age(1000, now).abs() < 0.1, "{r:?}");
        // and nearly even is even, but what is made by another measure stays that
        let every = |us: u64| Rhythm::of(&(0..LAST as u64).map(|k| (1000 - k, now - k * us * 1000)).collect::<Vec<_>>()).unwrap().apart / MS;
        for (us, ms) in [(199_300, 200.0), (200_900, 200.0), (2_004_000, 2000.0), (203_500, 203.5), (61_000, 61.0), (4_000, 4.0)] {
            assert!((every(us) - ms).abs() < 1e-3, "{us}: {}", every(us));
        }
    }
}
