//! Called by others: a port open to the world on which the nodes of an OP Stack chain's network call (`part --listen`).
//!
//! Most of them have no place for a stranger who calls, and call others themselves: whom they find by the discovery. So a node
//! whose record there names the chain and the address it can be reached at is called, and one who calls and brings signed
//! blocks is a session as good as one that was won.
//!
//! But who calls is a stranger, and it is he who chooses when, how often and from where. Before he has said a word he costs a
//! socket and a thread: so there are so many places and no more, two for an address, so many calls in a minute, and an address
//! whose call came to nothing rests, each time longer. What he may cost from then on is bounded by what he brings: see `Ear` in
//! [`crate::gossip`].

use crate::gossip::KEPT;
use secp256k1::PublicKey;
use shard_opp2p::discv5::Node;
use shard_opp2p::peer::End;
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Callers at once, those among them who have not said yet who they are; and calls let in in a minute.
pub const PLACES: usize = 16;
const A_MINUTE: u32 = 120;
/// An address whose call came to nothing rests so long, each time twice as long, to an hour and four minutes; and that it did is
/// remembered for so long after its rest, of so many addresses.
const REST: Duration = Duration::from_secs(60);
const REMEMBERED: Duration = Duration::from_secs(3600);
const ADDRESSES: usize = 1024;
/// The same where that is no fault of his.
const BLAMELESS: Duration = Duration::from_secs(10);
/// Who hangs up so soon after he called has no place himself. (Base's client calls whomever the discovery finds it, and counts its
/// sessions only when one more stands. Of the calls of such a one some later one finds a place there: so he is not kept waiting.)
const FULL: Duration = Duration::from_secs(5);
/// So many such calls in a row; after that his rest is twice as long each time, to 160 s. (Else a dozen addresses that hang up at once
/// would have all of a minute's calls.) And so many bytes may come of him in one: who sends more has more to say than that he is full.
const PATIENT: u32 = 5;
const LITTLE: u64 = 64 << 10;

/// Who may come in.
pub struct Door {
    now: usize,
    /// Until when an address rests, how many of its calls came to nothing, one after another, and how many that was no fault of.
    rests: HashMap<Ipv4Addr, (Instant, u32, u32)>,
    minute: (Instant, u32),
}

/// How a call went.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Call {
    /// He brought blocks, for a while.
    Held,
    Nothing,
    /// He brought nothing, and that is no fault of his: nobody did, or he had no place himself.
    Blameless,
}

impl Call {
    /// One that ended so after so long, and cost so many bytes beyond what blocks weigh; `brought`: blocks of the present; `quiet`:
    /// nobody brings any now.
    pub fn of(end: &End, lasted: Duration, cost: u64, brought: bool, quiet: bool) -> Call {
        match end {
            _ if brought && lasted > KEPT => Call::Held,
            // (whatever it cost: by a clock that is wrong the blocks he sent are of another time, and weigh nothing)
            End::Idle if quiet => Call::Blameless,
            _ if cost > LITTLE => Call::Nothing,
            End::GoAway if lasted < FULL => Call::Blameless,
            _ => Call::Nothing,
        }
    }
}

impl Door {
    pub fn new(now: Instant) -> Door {
        Door { now: 0, rests: HashMap::new(), minute: (now, 0) }
    }

    /// Whether one who calls from this address is let in, where there is a place for the address (`room`).
    pub fn lets_in(&mut self, ip: Ipv4Addr, room: bool, now: Instant) -> bool {
        if now.duration_since(self.minute.0) >= Duration::from_secs(60) {
            self.minute = (now, 0);
        }
        let rests = self.rests.get(&ip).is_some_and(|r| now < r.0);
        let may = room && !rests && self.now < PLACES && self.minute.1 < A_MINUTE;
        (self.now, self.minute.1) = (self.now + may as usize, self.minute.1 + may as u32);
        may
    }

    /// One who was let in is gone.
    pub fn gone(&mut self, ip: Ipv4Addr, call: Call, now: Instant) {
        self.now -= 1;
        if call == Call::Held {
            self.rests.remove(&ip);
            return;
        }
        if self.rests.len() >= ADDRESSES {
            self.rests.retain(|_, r| now < r.0 + REMEMBERED);
        }
        if self.rests.len() >= ADDRESSES && !self.rests.contains_key(&ip) {
            let first = self.rests.iter().min_by_key(|r| r.1 .0).map(|r| *r.0);
            first.map(|ip| self.rests.remove(&ip));
        }
        let (nothing, full) = self.rests.get(&ip).filter(|r| now < r.0 + REMEMBERED).map_or((0, 0), |r| (r.1, r.2));
        let is = match call {
            Call::Blameless => (now + BLAMELESS * (1 << full.saturating_sub(PATIENT).min(4)), nothing, full + 1),
            _ => (now + REST * (1 << nothing.min(6)), nothing + 1, full),
        };
        self.rests.insert(ip, is);
    }
}

/// Takes calls for as long as the process runs: each that is let in (`may` gives him his place) is `serve`d on a thread of its
/// own. One that is not is hung up on, two hundred in a second at the most: more wait with the system, and are lost there.
pub fn answer<P: Send + 'static>(l: TcpListener, mut may: impl FnMut(Ipv4Addr) -> Option<P> + Send + 'static, serve: impl Fn(TcpStream, P) + Send + Sync + 'static) -> std::io::Result<()> {
    let serve = Arc::new(serve);
    std::thread::Builder::new().name("door".into()).spawn(move || loop {
        let (s, ip) = match l.accept() {
            Ok((s, SocketAddr::V4(a))) => (s, *a.ip()),
            Ok(_) => continue,
            // (every descriptor is in use, say: that passes, and going round as fast as can be helps nobody)
            Err(_) => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        let Some(place) = may(ip) else {
            drop(s);
            std::thread::sleep(Duration::from_millis(5));
            continue;
        };
        let serve = serve.clone();
        // (where the system has no thread for him the closure is dropped, his place and his socket with it)
        let _ = std::thread::Builder::new().name("caller".into()).spawn(move || serve(s, place));
    })?;
    Ok(())
}

/// The address more than half of the answers name, three of them at the least; and whether they name another port than this one.
fn agreed(said: &[SocketAddrV4], port: u16) -> Option<(Ipv4Addr, Option<u16>)> {
    let of = |ip: &Ipv4Addr| said.iter().filter(|a| a.ip() == ip).count();
    let ip = *said.iter().map(|a| a.ip()).max_by_key(|ip| of(ip))?;
    let other = said.iter().filter(|a| *a.ip() == ip).map(|a| a.port()).find(|p| *p != port);
    (said.len() >= 3 && 2 * of(&ip) > said.len()).then_some((ip, other))
}

/// This machine's address as others see it: these nodes of the discovery are asked, all at once. (What one says is his word;
/// a wrong address in the record brings no calls, and nothing worse.)
pub fn seen_at(dht: &Node, ask: &[(SocketAddrV4, PublicKey)]) -> Option<(Ipv4Addr, Option<u16>)> {
    let said: Vec<SocketAddrV4> = std::thread::scope(|s| {
        let all: Vec<_> = ask.iter().take(16).map(|(at, key)| s.spawn(move || dht.ping(*at, key, Duration::from_secs(2)))).collect();
        all.into_iter().filter_map(|t| t.join().ok()?).map(|(_, at)| at).filter(|at| shard_opp2p::discv5::public(&SocketAddrV4::new(*at.ip(), 1024))).collect()
    });
    agreed(&said, dht.port())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stranger_has_a_place_only_while_there_is_one_and_rests_after_a_call_for_nothing() {
        let t = Instant::now();
        let s = |n: u64| t + Duration::from_secs(n);
        let ip = |n: u8| Ipv4Addr::new(9, 9, 9, n);
        let mut d = Door::new(t);
        assert_eq!((0..20).filter(|i| d.lets_in(ip(*i), true, t)).count(), PLACES);
        d.gone(ip(0), Call::Held, s(1));
        assert!(!d.lets_in(ip(20), false, s(1)), "the address has its places");
        assert!(d.lets_in(ip(0), true, s(1)) && !d.lets_in(ip(21), true, s(1)), "who held is welcome again, and it is full again");
        // each call for nothing makes the next rest twice as long, to an hour and four minutes; one that held ends that
        let mut at = 2;
        for rest in [60, 120, 240, 480, 960, 1920, 3840, 3840] {
            d.gone(ip(1), Call::Nothing, s(at));
            assert!(!d.lets_in(ip(1), true, s(at + rest - 1)) && d.lets_in(ip(1), true, s(at + rest)), "{rest}");
            at += rest;
        }
        d.gone(ip(1), Call::Held, s(at));
        assert!(d.lets_in(ip(1), true, s(at)));
        d.gone(ip(1), Call::Nothing, s(at));
        assert!(d.lets_in(ip(1), true, s(at + 60)));
        // where nobody brings blocks he is asked to wait a moment, and it does not count; and what was long ago is forgotten
        d.gone(ip(1), Call::Blameless, s(at + 60));
        assert!(!d.lets_in(ip(1), true, s(at + 69)) && d.lets_in(ip(1), true, s(at + 70)));
        d.gone(ip(1), Call::Nothing, s(at + 70));
        assert!(!d.lets_in(ip(1), true, s(at + 189)) && d.lets_in(ip(1), true, s(at + 190 + 3600)));
        d.gone(ip(1), Call::Nothing, s(at + 4000));
        assert!(d.lets_in(ip(1), true, s(at + 4060)));
        // who hangs up at once again and again is kept waiting too, though never for as long
        d.gone(ip(1), Call::Held, s(at + 4060));
        let mut at = at + 4060;
        for rest in [10, 10, 10, 10, 10, 10, 20, 40, 80, 160, 160] {
            assert!(d.lets_in(ip(2), true, s(at)));
            d.gone(ip(2), Call::Blameless, s(at));
            assert!(!d.lets_in(ip(2), true, s(at + rest - 1)), "{rest}");
            at += rest;
        }
    }

    /// Who has no place himself says so by hanging up at once, and may call again soon; who stays and brings nothing, or speaks
    /// something else, may not.
    #[test]
    fn what_a_call_came_to_is_told_by_how_it_ended() {
        let of = |end: End, ms: u64, brought: bool, quiet: bool| Call::of(&end, Duration::from_millis(ms), 3000, brought, quiet);
        let long = KEPT.as_millis() as u64 + 1000;
        assert_eq!([of(End::GoAway, 200, false, false), of(End::GoAway, 20_000, false, false), of(End::GoAway, long, true, false)], [Call::Blameless, Call::Nothing, Call::Held]);
        assert_eq!([of(End::Idle, 20_000, false, true), of(End::Idle, 20_000, false, false), of(End::Idle, long, true, false)], [Call::Blameless, Call::Nothing, Call::Held]);
        assert_eq!([of(End::Io("not a multistream line".into()), 10, false, true), of(End::Silent, 10_000, false, true)], [Call::Nothing; 2]);
        let sent = |end: End, ms: u64, brought: bool| Call::of(&end, Duration::from_millis(ms), 1 << 20, brought, true);
        assert_eq!([sent(End::GoAway, 200, false), sent(End::Idle, 20_000, false), sent(End::GoAway, long, true)], [Call::Nothing, Call::Blameless, Call::Held], "a megabyte is no hanging up; but it may be blocks, and this machine's clock wrong");
        assert_eq!(Call::of(&End::Idle, Duration::from_secs(20), 1 << 20, false, false), Call::Nothing, "while others bring blocks it was none");
    }

    #[test]
    fn calls_are_counted_by_the_minute_and_addresses_are_not_remembered_without_end() {
        let t = Instant::now();
        let mut d = Door::new(t);
        let mut let_in = 0;
        for i in 0..5000u32 {
            let (ip, now) = (Ipv4Addr::from(0x0b00_0000 + i), t + Duration::from_millis(i as u64));
            if d.lets_in(ip, true, now) {
                let_in += 1;
                d.gone(ip, Call::Nothing, now);
            }
        }
        assert_eq!(let_in, A_MINUTE);
        for i in 0..5000u32 {
            let now = t + Duration::from_secs(60 + i as u64);
            assert!(d.lets_in(Ipv4Addr::from(0x0c00_0000 + i), true, now));
            d.gone(Ipv4Addr::from(0x0c00_0000 + i), Call::Nothing, now);
            assert!(d.rests.len() <= ADDRESSES);
        }
        assert_eq!((d.rests.len(), d.now), (ADDRESSES, 0));
    }

    #[test]
    fn an_address_is_believed_when_most_of_three_or_more_say_it() {
        let a = |ip: u8, port: u16| SocketAddrV4::new(Ipv4Addr::new(7, 7, 7, ip), port);
        assert_eq!(agreed(&[], 9222), None);
        assert_eq!(agreed(&[a(1, 9222), a(1, 9222)], 9222), None, "two are few");
        assert_eq!(agreed(&[a(1, 9222), a(2, 9222), a(1, 9222)], 9222), Some((Ipv4Addr::new(7, 7, 7, 1), None)));
        assert_eq!(agreed(&[a(1, 9222), a(2, 9222), a(1, 9222), a(2, 9222)], 9222), None, "no more than half");
        assert_eq!(agreed(&[a(1, 40001), a(1, 40001), a(1, 9222)], 9222), Some((Ipv4Addr::new(7, 7, 7, 1), Some(40001))), "somebody translates between");
    }
}
