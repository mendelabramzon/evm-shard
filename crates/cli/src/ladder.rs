//! The ladder (`part --ladder`): how far a rollup's blocks have come beyond the signature of its sequencer.
//!
//! What a sequencer signed is one party's word. Ethereum says more, later:
//!
//! * **signed**: the newest block that the sequencer signed.
//! * **asserted**: the newest block of which somebody said on Ethereum, with money at stake, that it is the chain's. Whoever finds it
//!   wrong may say so there for some days; this tells whether anybody does.
//! * **confirmed**: the newest of which that time is over.
//!
//! A thread looks every few minutes. One JSON-RPC of Ethereum's is asked for proofs, and they are held to a block that Ethereum's
//! validators signed, or, where that is not checked, to the one that the JSON-RPC calls the newest. The events in which an assertion is
//! told whole come from anybody who has them: what they say hashes to the assertion ([`crate::rungs`]).
//!
//! **Whether the asserted block is in the chain that the sequencer signs now** is what makes these rungs of one ladder: one could be
//! signed and another asserted. The chain has its own last blocks' hashes in a contract. So one slot, proved at the newest view, says
//! which block stands at a number some hours back. What is further back is reached in steps: the same slot, proved at the oldest
//! block that the step before gave (for which somebody must have that block's old state). Or the sequencer's signature on it was
//! heard here when it was made, and nothing since took it back: that is told as such. Once a block is known to be in the chain that
//! is carried on for one slot a look: if the block of the last look still is, so is all that came before it.

use crate::far::{Ask, Far, Head, Miss};
use crate::heads::Heads;
use crate::hex::{hex, short};
use crate::part::{Address, Word};
use crate::rpc::{data, text};
use crate::rungs::{self, Assertion, Contracts, Kept, Listed, Which};
use crate::web::shown;
use shard_base::json::Val;
use shard_base::keccak::keccak256;
use shard_state::bal::word;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Between two looks; and after one that lacked something, a few times.
const EVERY: (Duration, Duration) = (Duration::from_secs(300), Duration::from_secs(60));
const SOON: u32 = 5;
const WAIT: Duration = Duration::from_secs(10);
/// Between two questions of a kind that go to the same one after another; and before one is asked again for a block that it had not.
const PAUSE: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 500 });
const LATER: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 3000 });
/// Steps down the chain's own memory at the most.
const STEPS: u64 = 12;
/// How many assertions between the confirmed and the newest are looked at again in one look, those first that were not for the
/// longest; and how many are asked for at a time that never were.
const AGAIN: usize = 8;
const AT_ONCE: usize = 40;
/// So many of Ethereum's blocks are asked for their events at a time (those who give any older ones for nothing give 10,000), and
/// so long may that take, as nobody waits for it. Where not all are had they are asked for again at the next looks, so many in a
/// row, and then so long after each time.
const PIECE: u64 = 9_000;
const SEARCH: Duration = Duration::from_secs(30);
const REFILL: (u32, Duration) = (3, Duration::from_secs(600));
/// Who is asked for the events that `--ethereum` does not give, where nobody else is named: a week back most who are asked for
/// nothing give none, these did on 2026-12-24.
pub const EVENTS: [&str; 2] = ["https://eth.api.pocket.network", "https://rpc.mevblocker.io"];
/// Assertions made since the last look that are read in one, at the most; and games of the factory's list.
const NEWS: usize = 20;
const GAMES: u64 = 8;
/// Hashes of blocks that are known to be the chain's, and headers, that are kept.
const KNOWN: usize = 4096;
const HEADERS: usize = 16;
/// Of so many signed blocks the hashes are remembered where the chain's own memory is short (Base's: 27 minutes): 3.6 hours of
/// Base's, 40 bytes each.
pub const LONG: usize = 1 << 16;

fn secs() -> u64 {
    shard_base::now_ns() / 1_000_000_000
}

/// By what a block is known to be in the chain that is signed now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Link {
    /// The chain's own memory of its blocks, proved.
    History,
    /// The sequencer's signature, heard when the block was made.
    Heard,
    /// The asserted one stands on it by the assertions' own hashes, and that one is in the chain. That is the word of whoever made it:
    /// nobody has to look at what his stands on before it is confirmed.
    Assertions,
}

impl Link {
    fn name(&self) -> &'static str {
        match self {
            Link::History => "history",
            Link::Heard => "heard",
            Link::Assertions => "assertions",
        }
    }
}

/// A block of the chain that Ethereum names.
#[derive(Clone, Debug)]
struct Rung {
    hash: Word,
    /// Its number and its time. None: nobody who was asked has such a block.
    at: Option<(u64, u64)>,
    /// The assertion (its hash) or the game (its address) that names it.
    whose: Vec<u8>,
    /// Since when it does (seconds), and in which of Ethereum's blocks it was made (0: that is not told).
    posted: u64,
    made: u64,
    /// Since when it is known here.
    since: u64,
    /// Whether it is in the chain that is signed now, and by what that is known. None: it is not known.
    link: Option<(bool, Link)>,
    /// Whether anybody disputes it (of an assertion: or one that it stands on, down to the confirmed one; of a game: it alone); and
    /// what more is told of it, as members of JSON.
    disputed: Option<bool>,
    more: String,
}

impl Rung {
    /// Whether its own hash is known to be in the chain that is signed now, or not to be. (That another one stands on it is somebody's
    /// word.)
    fn in_chain(&self) -> Option<bool> {
        self.link.filter(|l| l.1 != Link::Assertions).map(|l| l.0)
    }
}

#[derive(Clone, Default)]
struct Told {
    /// Ethereum's block that was looked at last: its number, its time.
    ethereum: Option<(u64, u64)>,
    asserted: Option<Rung>,
    confirmed: Option<Rung>,
    /// The signed block as of which the links are known.
    linked: u64,
    /// When the last look was over that lacked nothing, and what the last one lacked.
    looked: u64,
    lacks: Option<String>,
    /// Calls and bytes so far: of Ethereum's side, of the chain's.
    asked: [(u64, u64); 2],
}

/// What is told of the ladder.
pub struct Ladder {
    chain: u64,
    /// By whose word Ethereum's newest block is that. None: its validators signed it.
    word: Option<String>,
    told: Mutex<Told>,
}

fn or_null<T: ToString>(x: Option<T>) -> String {
    x.map_or("null".into(), |x| x.to_string())
}

impl Ladder {
    pub fn new(chain: u64, word: Option<String>) -> Ladder {
        Ladder { chain, word, told: Mutex::default() }
    }

    /// `shard_ladder`: each rung with its block, how old that is, by what it is known and since when.
    pub fn json(&self, heads: &Heads) -> String {
        let (t, now) = (self.told.lock().unwrap().clone(), secs());
        let by = if self.word.is_some() { "word" } else { "proof" };
        let signed = heads.newest().and_then(|(n, _)| heads.of(n)).map(|b| {
            let key = heads.signer().filter(|s| s.1).map(|s| s.0 / 1_000_000_000);
            format!("{{\"number\":{},\"hash\":{},\"time\":{},\"age_s\":{},\"since\":{},\"by\":\"signature\",\"key_checked\":{}}}", b.number, data(&b.hash), b.time, now.saturating_sub(b.time), b.heard / 1_000_000_000, or_null(key))
        });
        let rung = |r: &Rung| {
            let whose = if r.whose.len() == 20 { "game" } else { "assertion" };
            let (number, time) = (r.at.map(|x| x.0), r.at.map(|x| x.1));
            let disputed = if r.more.is_empty() { String::new() } else { format!(",\"disputed\":{}{}", or_null(r.disputed), r.more) };
            format!(
                "{{\"number\":{},\"hash\":{},\"time\":{},\"age_s\":{},\"since\":{},\"by\":\"{by}\",\"{whose}\":{},\"posted\":{},\"posted_block\":{},\"in_chain\":{},\"link\":{}{disputed}}}",
                or_null(number),
                data(&r.hash),
                or_null(time),
                or_null(time.map(|t| now.saturating_sub(t))),
                r.since,
                data(&r.whose),
                r.posted,
                or_null(Some(r.made).filter(|b| *b > 0)),
                or_null(r.in_chain()),
                or_null(r.link.map(|l| format!("\"{}\"", l.1.name())))
            )
        };
        let ethereum = t.ethereum.map(|(n, time)| format!("{{\"block\":{n},\"time\":{time},\"by\":{}}}", text(self.word.as_deref().unwrap_or("validators"))));
        let asked = t.asked.map(|(calls, received)| format!("{{\"calls\":{calls},\"received\":{received}}}"));
        format!(
            "{{\"chain\":{},\"ethereum\":{},\"signed\":{},\"asserted\":{},\"confirmed\":{},\"linked_at\":{},\"looked\":{},\"lacks\":{},\"asked\":{{\"ethereum\":{},\"chain\":{}}}}}",
            self.chain,
            or_null(ethereum),
            or_null(signed),
            or_null(t.asserted.as_ref().map(rung)),
            or_null(t.confirmed.as_ref().map(rung)),
            or_null(Some(t.linked).filter(|n| *n > 0)),
            or_null(Some(t.looked).filter(|n| *n > 0)),
            or_null(t.lacks.as_deref().map(text)),
            asked[0],
            asked[1]
        )
    }

    /// The same in short, for the status.
    pub fn short(&self) -> String {
        let (t, now) = (self.told.lock().unwrap(), secs());
        let one = |r: &Option<Rung>| {
            let at = r.as_ref().and_then(|r| r.at);
            (or_null(at.map(|x| x.0)), or_null(at.map(|x| now.saturating_sub(x.1))))
        };
        let ((asserted, age), (confirmed, long)) = (one(&t.asserted), one(&t.confirmed));
        let (in_chain, disputed) = (t.asserted.as_ref().and_then(Rung::in_chain), t.asserted.as_ref().and_then(|r| r.disputed));
        format!(
            "{{\"asserted\":{asserted},\"age_s\":{age},\"in_chain\":{},\"disputed\":{},\"confirmed\":{confirmed},\"confirmed_age_s\":{long},\"looked_s_ago\":{}}}",
            or_null(in_chain),
            or_null(disputed),
            or_null(Some(t.looked).filter(|n| *n > 0).map(|at| now.saturating_sub(at)))
        )
    }
}

/// Who it was, and why it was no use (some words say already who it was).
fn says(far: &Far, m: Miss) -> String {
    let (who, why) = (shown(far.addr()), m.to_string());
    if why.starts_with(&who) { why } else { format!("{who}: {why}") }
}

/// Says which of Ethereum's blocks is the newest that its validators signed.
pub type Newest = Box<dyn FnMut() -> Result<Word, String> + Send>;

/// Who is asked on Ethereum's side.
pub struct Ethereum {
    /// None: which block is the newest is the JSON-RPC's word.
    newest: Option<Newest>,
    far: Far,
    /// Who is asked for events, in this order.
    events: Vec<Far>,
}

impl Ethereum {
    pub fn new(url: &str, newest: Option<Newest>, events: &[String]) -> Result<Ethereum, String> {
        let events = std::iter::once(url).chain(events.iter().map(String::as_str)).map(Far::new).collect::<Result<_, _>>()?;
        Ok(Ethereum { newest, far: Far::new(url)?, events })
    }

    fn head(&mut self) -> Result<Head, String> {
        let Some(newest) = &mut self.newest else { return self.far.latest(WAIT).map_err(|m| says(&self.far, m)) };
        let (hash, mut tries) = (newest()?, 0);
        loop {
            match self.far.prove(&hash, None, &[], &[], WAIT) {
                // (it was signed a moment ago)
                Err(Miss::NoBlock) if tries < 3 => std::thread::sleep(LATER),
                got => return got.map(|x| x.0).map_err(|m| says(&self.far, m)),
            }
            tries += 1;
        }
    }

    /// What these contracts have in these slots after a block, each proved.
    fn words(&mut self, at: &Head, asks: &[Ask]) -> Result<Vec<Vec<Word>>, String> {
        let got = self.far.prove(&at.block.hash, Some(at), asks, &[], WAIT);
        got.and_then(|(_, got, _)| got.into_iter().zip(asks).map(|(g, a)| g?.words(&a.slots)).collect()).map_err(|m| says(&self.far, m))
    }

    /// The code of the first of these contracts, and what each has in these slots, after a block, all of it proved.
    fn contract(&mut self, at: &Head, asks: &[Ask]) -> Result<(Vec<u8>, Vec<Vec<Word>>), String> {
        let got = self.far.prove(&at.block.hash, Some(at), asks, &[asks[0].address], WAIT).and_then(|(_, got, codes)| {
            let (all, code) = (got.into_iter().collect::<Result<Vec<_>, _>>()?, codes.into_iter().next().unwrap()?);
            if keccak256(&code) != all[0].account.code_hash {
                return Err(Miss::False("a code that is not the contract's"));
            }
            Ok((code, all.iter().zip(asks).map(|(p, a)| p.words(&a.slots)).collect::<Result<_, _>>()?))
        });
        got.map_err(|m| says(&self.far, m))
    }

    /// The assertions made in these blocks (the block of each by the word of who tells of it), each held to its hash; what does not
    /// hash to one is passed over. Where one must be among them by the rollup's own words (`must`), who does not tell of it is not
    /// believed; and who tells of none is not while another can be asked.
    fn made(&mut self, rollup: &Address, (from, to): (u64, u64), must: Option<&dyn Fn(&Assertion) -> bool>) -> Result<Vec<(u64, Assertion)>, String> {
        let ask = format!("{{\"address\":\"0x{}\",\"topics\":[{}],\"fromBlock\":\"0x{from:x}\",\"toBlock\":\"0x{to:x}\"}}", hex(rollup), data(&rungs::CREATED));
        let (mut none, mut why) = (false, Vec::new());
        for far in &mut self.events {
            why.push(match far.one("eth_getLogs", ask.clone(), SEARCH) {
                Ok(told) => {
                    let all: Vec<_> = Val::parse(told.as_bytes()).iter().flat_map(|(v, _)| v.items()).filter_map(|l| event(&l)).filter(|a| (from..=to).contains(&a.0)).collect();
                    if all.iter().any(|a| must.is_none_or(|m| m(&a.1))) {
                        return Ok(all);
                    }
                    none = true;
                    format!("{} does not tell of an assertion that was made there", shown(far.addr()))
                }
                Err(m) => says(far, m),
            });
        }
        if none && must.is_none() { Ok(Vec::new()) } else { Err(format!("Ethereum's events of blocks {from} to {to}: {}", why.join("; "))) }
    }

    fn all(&mut self) -> impl Iterator<Item = &mut Far> {
        self.events.iter_mut().chain([&mut self.far])
    }
}

/// An event as a JSON-RPC tells it, if it is of an assertion.
fn event(l: &Val<'_>) -> Option<(u64, Assertion)> {
    let bytes = |v: Val<'_>| {
        let mut b = Vec::new();
        v.hex(&mut b).then_some(b)
    };
    let topics: Vec<Word> = l.get("topics")?.items().take(4).map(|t| bytes(t)?.try_into().ok()).collect::<Option<_>>()?;
    Some((l.get("blockNumber")?.hex_u64()?, rungs::assertion(&topics, &bytes(l.get("data")?)?)?))
}

/// The way down the chain from a signed block whose state was proved.
struct Down {
    /// Who is asked, beside the views and over connections of its own; and who answered last.
    fars: Vec<Far>,
    first: usize,
    /// How many blocks back the chain has their hashes.
    keeps: u64,
    /// That signed block, and the hashes of others that come before it, each with what that is known by. (What is asserted today is
    /// confirmed in some days: then it is known already.)
    at: Option<Head>,
    known: BTreeMap<u64, (Word, Link)>,
    headers: VecDeque<Head>,
    /// Why no step below the first was to be had in this look.
    vain: Option<String>,
}

impl Down {
    /// Asks one after the other, who answered last first. None: none of them has the block that it is about.
    fn ask<T>(&mut self, mut f: impl FnMut(&mut Far) -> Result<T, Miss>) -> Result<Option<T>, String> {
        let (n, mut why) = (self.fars.len(), None);
        for k in (0..n).map(|i| (self.first + i) % n) {
            match f(&mut self.fars[k]) {
                Ok(x) => {
                    self.first = k;
                    return Ok(Some(x));
                }
                Err(Miss::NoBlock) => {}
                Err(m) => {
                    if matches!(m, Miss::Broken(_) | Miss::Silent | Miss::Slow | Miss::False(_)) {
                        self.fars[k].anew();
                    }
                    why = Some(says(&self.fars[k], m));
                }
            }
        }
        why.map_or(Ok(None), Err)
    }

    /// The header of the block of this hash.
    fn header(&mut self, hash: &Word) -> Result<Option<Head>, String> {
        if let Some(h) = self.headers.iter().find(|h| h.block.hash == *hash) {
            return Ok(Some(h.clone()));
        }
        let head = self.ask(|far| Ok(far.prove(hash, None, &[], &[], WAIT)?.0)).map_err(|e| format!("the header of block 0x{}: {e}", short(hash)))?;
        self.headers.extend(head.clone());
        if self.headers.len() > HEADERS {
            self.headers.pop_front();
        }
        Ok(head)
    }

    /// The hash that the chain keeps of block `number`, by the state after the block `of`: a signed one, or (`head`: None) one of some
    /// time ago.
    fn kept(&mut self, of: &Word, head: Option<&Head>, number: u64) -> Result<Word, String> {
        let slot = word(&(number % self.keeps).to_be_bytes());
        let ask = Ask { address: rungs::HISTORY, slots: vec![slot] };
        let got = match head {
            Some(h) => self.ask(|far| far.prove(of, Some(h), std::slice::from_ref(&ask), &[], WAIT)?.1.into_iter().next().unwrap()?.words(&[slot])),
            None => match self.header(of)? {
                Some(h) => self.ask(|far| far.long_ago(&h, &ask, WAIT)?.words(&[slot])),
                None => Ok(None),
            },
        };
        let got = got.and_then(|w| w.ok_or(format!("nobody who was asked has the block 0x{}", short(of))));
        let hash = got.map_err(|e| format!("the hash of block {number}, which the chain keeps: {e}"))?[0];
        if hash == [0; 32] { Err(format!("the chain keeps no hash of block {number}")) } else { Ok(hash) }
    }

    /// From now on the way begins at this signed block. What is known to come before the one that it began at stays known if that one
    /// comes before this: by what that is known is returned (None: it does not, or nobody can say). The chain itself has its hash; or,
    /// where more blocks went by than it remembers, the signature on it was heard and nothing since took it back.
    fn carry(&mut self, heads: &Heads, to: &Head) -> Result<Option<Link>, String> {
        self.vain = None;
        let (number, hash) = (to.block.number, to.block.hash);
        let same = match self.at.as_ref().map(|h| (h.block.number, h.block.hash)) {
            Some(at) if at == (number, hash) => Some(Link::History),
            Some((n, was)) if n < number && number - n <= self.keeps => (self.kept(&hash, Some(to), n)? == was).then_some(Link::History),
            Some((n, was)) if n < number => (heads.was(n) == Some(was)).then_some(Link::Heard),
            _ => None,
        };
        match same {
            None => self.known.clear(),
            Some(Link::Heard) => self.known.values_mut().for_each(|k| k.1 = Link::Heard),
            Some(_) => {}
        }
        self.at = Some(to.clone());
        Ok(same)
    }

    /// The hash of the block `number` in the chain that is signed now, and by what it is known. `steps`: how many may be made down
    /// the chain's own memory (0: only what is known already is told).
    fn find(&mut self, heads: &Heads, number: u64, steps: u64) -> Result<Option<(Word, Link)>, String> {
        let Some(from) = self.at.clone() else { return Ok(None) };
        let (mut at, mut hash, mut head) = (from.block.number, from.block.hash, Some(&from));
        if number >= at {
            return Ok((number == at).then_some((hash, Link::History)));
        }
        if let Some(known) = self.known.get(&number) {
            return Ok(Some(*known));
        }
        let far = (at - number).div_ceil(self.keeps);
        if let Some(h) = heads.was(number).filter(|_| far > 1) {
            self.know(number, h, Link::Heard);
            return Ok(Some((h, Link::Heard)));
        }
        if far > steps {
            return Ok(None);
        }
        if let Some(e) = self.vain.clone().filter(|_| far > 1) {
            return Err(e);
        }
        loop {
            let next = number.max(at.saturating_sub(self.keeps));
            let h = self.kept(&hash, head, next).inspect_err(|e| {
                if head.is_none() {
                    self.vain = Some(e.clone());
                }
            })?;
            self.know(next, h, Link::History);
            if next == number {
                return Ok(Some((h, Link::History)));
            }
            (at, hash, head) = (next, h, None);
        }
    }

    fn know(&mut self, number: u64, hash: Word, by: Link) {
        self.known.insert(number, (hash, by));
        while self.known.len() > KNOWN {
            self.known.pop_first();
        }
    }
}

/// An assertion, and what the rollup keeps of it, by which of Ethereum's blocks (0: that was not looked at yet).
#[derive(Clone, Debug)]
struct Step {
    it: Assertion,
    kept: Kept,
    looked: u64,
}

impl Step {
    fn new(made: u64, it: Assertion) -> Step {
        Step { it, kept: Kept { first: 0, second: 0, made }, looked: 0 }
    }
}

/// A game that claims what the chain has: its block, and whether anybody moved against the claim, or it does not count any more.
#[derive(Clone)]
struct Claimed {
    game: Listed,
    block: Head,
    disputed: bool,
}

/// Looks at Ethereum, and tells the ladder.
pub struct Climb {
    ladder: Arc<Ladder>,
    of: Contracts,
    heads: Arc<Heads>,
    /// The newest signed block whose state was proved.
    proved: Box<dyn Fn() -> Option<Head> + Send>,
    ethereum: Ethereum,
    down: Down,
    /// Ethereum's block of the last look; and what this one could not find out.
    last: u64,
    lacks: Option<String>,
    /// Of a rollup: the last confirmed assertion, and those that stand on it one after the other as far as they are known, the newest
    /// last; when the rest of them was last asked for (None: that is to be done at this look), and how often in vain; and so many of
    /// Ethereum's blocks are asked for their events at a time.
    confirmed: Option<Step>,
    way: VecDeque<Step>,
    asked: Option<Instant>,
    vain: u32,
    piece: u64,
    /// Of games: how long the list was; the newest that claims what the chain has, and how many after it claim something else or do
    /// not count; the last that held, its block, when it was made.
    listed: u64,
    claim: Option<Claimed>,
    others: u64,
    held: Option<(Address, Head, u64)>,
}

impl Climb {
    pub fn new(ladder: Arc<Ladder>, of: Contracts, heads: Arc<Heads>, proved: Box<dyn Fn() -> Option<Head> + Send>, fars: &[String], ethereum: Ethereum) -> Result<Climb, String> {
        let fars = fars.iter().map(|f| Far::new(f)).collect::<Result<_, _>>()?;
        let down = Down { fars, first: 0, keeps: of.keeps(), at: None, known: BTreeMap::new(), headers: VecDeque::new(), vain: None };
        Ok(Climb { ladder, of, heads, proved, ethereum, down, last: 0, lacks: None, confirmed: None, way: VecDeque::new(), asked: None, vain: 0, piece: PIECE, listed: 0, claim: None, others: 0, held: None })
    }

    /// Looks every few minutes, for as long as the process runs.
    pub fn climb(mut self, stop: &'static AtomicBool) {
        std::thread::spawn(move || {
            while (self.proved)().is_none() && !stop.load(Relaxed) {
                std::thread::sleep(PAUSE);
            }
            let mut lacked = 0;
            while !stop.load(Relaxed) {
                lacked = if self.look() { 0 } else { lacked + 1 };
                let until = Instant::now() + if (1..=SOON).contains(&lacked) { EVERY.1 } else { EVERY.0 };
                while Instant::now() < until && !stop.load(Relaxed) {
                    std::thread::sleep(PAUSE);
                }
            }
        });
    }

    /// One look: what it finds is told as soon as it is known, and what was told stays where nothing is found. Whether it lacked
    /// nothing.
    fn look(&mut self) -> bool {
        self.lacks = None;
        if let Err(e) = self.looks() {
            self.lack(e);
        }
        let sum = |all: &mut dyn Iterator<Item = &mut Far>| all.fold((0, 0), |(calls, bytes), f| (calls + f.calls, bytes + f.received()));
        let asked = [sum(&mut self.ethereum.all()), sum(&mut self.down.fars.iter_mut())];
        let mut t = self.ladder.told.lock().unwrap();
        t.asked = asked;
        match &self.lacks {
            None => t.looked = secs(),
            Some(e) if t.lacks.as_ref() != Some(e) => println!("the ladder: {e}"),
            Some(_) => {}
        }
        t.lacks = self.lacks.clone();
        t.lacks.is_none()
    }

    fn looks(&mut self) -> Result<(), String> {
        // (the looks are minutes apart: no connection is kept for so long)
        self.ethereum.all().chain(&mut self.down.fars).for_each(Far::anew);
        let v = (self.proved)().ok_or("no block of the chain is proved yet")?;
        // (before Ethereum is asked: however long that says nothing, from look to look less goes by than the chain remembers. And where
        // nobody proves the chain's own memory what Ethereum says is told all the same)
        match self.down.carry(&self.heads, &v) {
            Ok(by) => self.carried(by),
            Err(e) => self.lack(e),
        }
        let eth = self.ethereum.head()?;
        if eth.block.number < std::mem::replace(&mut self.last, eth.block.number) {
            return Err(format!("{}: its newest block is older than that of the last look", shown(self.ethereum.far.addr())));
        }
        self.ladder.told.lock().unwrap().ethereum = Some((eth.block.number, eth.block.time));
        match self.of {
            Contracts::Rollup(rollup) => self.assertions(rollup, &eth),
            Contracts::Games { factory, registry, every } => self.games(factory, registry, every, &eth, &v),
        }
    }

    /// The way begins at another signed block from now on. What was told to be in the chain, or not to be, still is as of that one if
    /// the block before comes before it (`by` this it is known); else nothing is known of it until it is looked for again.
    fn carried(&self, by: Option<Link>) {
        let mut t = self.ladder.told.lock().unwrap();
        t.linked = self.down.at.as_ref().map_or(0, |h| h.block.number);
        if by != Some(Link::History) {
            let Told { asserted, confirmed, .. } = &mut *t;
            for r in asserted.iter_mut().chain(confirmed) {
                r.link = r.link.zip(by).map(|((is, was), by)| (is, if was == Link::Assertions { was } else { by }));
            }
        }
    }

    /// Something that this look could not find out, and went on without: the first is told when it is over.
    fn lack(&mut self, e: String) {
        self.lacks = self.lacks.take().or(Some(e));
    }

    /// Whether the block is in the chain that is signed now.
    fn link(&mut self, block: &Head, steps: u64) -> Option<(bool, Link)> {
        match self.down.find(&self.heads, block.block.number, steps) {
            Ok(found) => found.map(|(hash, by)| (hash == block.block.hash, by)),
            Err(e) => {
                self.lack(e);
                None
            }
        }
    }

    /// Tells a rung (`held`: that which is confirmed), and prints it where it is another than before or what is known of it is.
    fn tell(&self, held: bool, mut r: Rung) {
        let mut t = self.ladder.told.lock().unwrap();
        let place = if held { &mut t.confirmed } else { &mut t.asserted };
        let was = place.take().filter(|w| w.hash == r.hash);
        r.since = was.as_ref().map_or_else(secs, |w| w.since);
        if was.is_none_or(|w| (w.link, w.disputed) != (r.link, r.disputed)) {
            let which = r.at.map_or("a block that nobody has who was asked".to_string(), |(n, time)| format!("block {n}, {} s old", secs().saturating_sub(time)));
            let link = match r.link {
                Some((true, Link::Assertions)) => "whether it is in the chain that is signed is not known, but the asserted one stands on it".into(),
                Some((true, by)) => format!("in the chain that is signed ({})", by.name()),
                Some((false, by)) => format!("NOT IN THE CHAIN THAT IS SIGNED ({})", by.name()),
                None => "whether it is in the chain that is signed is not known".into(),
            };
            let disputed = match r.disputed {
                Some(true) => ", AND SOMEBODY DISPUTES IT",
                Some(false) => ", and nobody disputes it",
                None => "",
            };
            println!("the ladder: {} on Ethereum: {which} ({}), {link}{disputed}", if held { "confirmed" } else { "asserted" }, short(&r.hash));
        }
        *place = Some(r);
    }

    // ---- assertions

    fn assertions(&mut self, rollup: Address, eth: &Head) -> Result<(), String> {
        // which is the last confirmed one; and what is kept of the newest, of the one it stands on, and of some of the others
        let last = self.see(rollup, eth, &self.due())?.0;
        if self.confirmed.as_ref().is_none_or(|c| c.it.hash != last || c.it.block == [0; 32]) {
            self.confirm(rollup, eth, last)?;
        }
        // (the newest is not of the chain that is signed, and something else was asserted beside it or before: that may be)
        if self.ladder.told.lock().unwrap().asserted.as_ref().is_some_and(|r| r.disputed == Some(true) && r.link.is_some_and(|l| !l.0)) {
            self.way.clear();
        }
        if !self.whole() {
            let got = if self.asked.is_none_or(|t| t.elapsed() > REFILL.1) {
                self.asked = Some(Instant::now());
                let got = self.fill(rollup, eth);
                // (who was too slow now may not be so at the next look, and what came is not asked for again)
                self.vain = if got.is_ok() { 0 } else { self.vain + 1 };
                self.asked = self.asked.filter(|_| got.is_ok() || self.vain >= REFILL.0);
                got
            } else {
                Err("not all assertions between the confirmed one and the newest are known".into())
            };
            got.unwrap_or_else(|e| self.lack(e));
        }
        loop {
            let new: Vec<Word> = self.way.iter().filter(|s| s.looked == 0).take(AT_ONCE).map(|s| s.it.hash).collect();
            if new.is_empty() {
                break;
            }
            self.see(rollup, eth, &new)?;
            std::thread::sleep(PAUSE);
        }
        // what was made since, or left out by who told of the others, stands on the newest: in which block the rollup itself says
        for _ in 0..NEWS {
            let Some(Step { it, kept, .. }) = self.way.back().cloned() else { break };
            let on = |a: &Assertion| a.parent == it.hash;
            let mut next = Vec::new();
            for block in [kept.first, kept.second].into_iter().filter(|b| *b > 0) {
                next.extend(self.ethereum.made(&rollup, (block, block), Some(&on))?.into_iter().filter(|a| on(&a.1)));
            }
            let Some((made, it)) = self.choose(next) else { break };
            let hash = it.hash;
            self.way.push_back(Step::new(made, it));
            self.see(rollup, eth, &[hash])?;
        }
        self.told_of(eth)
    }

    /// All assertions that are known, the confirmed one first if the others stand on it without a gap.
    fn steps(&self) -> impl DoubleEndedIterator<Item = &Step> + '_ {
        self.confirmed.iter().filter(move |_| self.whole()).chain(&self.way)
    }

    /// Whether every assertion between the confirmed one and the newest is known.
    fn whole(&self) -> bool {
        self.confirmed.as_ref().is_some_and(|c| self.way.front().map_or(c.kept.first == 0, |s| s.it.parent == c.it.hash))
    }

    /// Whose words are to be looked at again: the newest two, and of the others those that were not for the longest.
    fn due(&self) -> Vec<Word> {
        let mut all: Vec<(u64, Word)> = self.steps().rev().map(|s| (s.looked, s.it.hash)).collect();
        let mut rest = all.split_off(all.len().min(2));
        rest.sort_by_key(|s| s.0);
        all.into_iter().chain(rest.into_iter().take(AGAIN)).map(|s| s.1).collect()
    }

    /// Which assertion was confirmed last, and what the rollup keeps of these now.
    fn see(&mut self, rollup: Address, eth: &Head, some: &[Word]) -> Result<(Word, Vec<Kept>), String> {
        let slots: Vec<Word> = std::iter::once(word(&[rungs::CONFIRMED])).chain(some.iter().map(rungs::place)).collect();
        let got = self.ethereum.words(eth, &[Ask { address: rollup, slots }])?.remove(0);
        let mut all = Vec::new();
        for (hash, w) in some.iter().zip(&got[1..]) {
            let Some(kept) = rungs::kept(w) else {
                // somebody made it up, as anybody can: he is asked last from now on. Or the block of Ethereum's that had it is not the
                // chain's any more. What stands on it goes with it
                self.ethereum.events.rotate_left(1);
                self.way.truncate(self.way.iter().position(|s| s.it.hash == *hash).unwrap_or(0));
                self.asked = None;
                return Err(format!("the rollup has no assertion 0x{}, which was told as one of its own", short(hash)));
            };
            if let Some(s) = self.confirmed.iter_mut().chain(&mut self.way).find(|s| s.it.hash == *hash) {
                (s.kept, s.looked) = (kept, eth.block.number);
            }
            all.push(kept);
        }
        if got[0] == [0; 32] { Err(format!("0x{} is no rollup that confirmed anything", hex(&rollup))) } else { Ok((got[0], all)) }
    }

    /// Another assertion was confirmed: one of those that are known, or one that nothing is known of yet.
    fn confirm(&mut self, rollup: Address, eth: &Head, last: Word) -> Result<(), String> {
        if let Some(i) = self.way.iter().position(|s| s.it.hash == last) {
            self.confirmed = self.way.drain(..=i).next_back();
            return Ok(());
        }
        if self.confirmed.as_ref().is_none_or(|c| c.it.hash != last) {
            // (the block that it names is not known until its event is)
            self.confirmed = Some(Step::new(0, Assertion { hash: last, parent: [0; 32], block: [0; 32], sent: [0; 32] }));
            self.asked = None;
            self.way.clear();
            self.see(rollup, eth, &[last])?;
        }
        let made = self.confirmed.as_ref().map_or(0, |c| c.kept.made);
        match self.ethereum.made(&rollup, (made, made), Some(&|a| a.hash == last)) {
            Ok(all) => {
                if let (Some(c), Some((_, it))) = (&mut self.confirmed, all.into_iter().find(|a| a.1.hash == last)) {
                    c.it = it;
                }
            }
            Err(e) => self.lack(e),
        }
        Ok(())
    }

    /// The way from the newest assertion down to the confirmed one, as far as it is not known: Ethereum's events, piece by piece, and
    /// in each from an assertion to the one that it stands on. In which block that was made the rollup itself says: so whoever leaves
    /// one out is found out.
    fn fill(&mut self, rollup: Address, eth: &Head) -> Result<(), String> {
        let (last, lowest) = self.confirmed.as_ref().map_or(([0; 32], eth.block.number), |c| (c.it.hash, c.kept.made));
        let (mut to, mut dead) = (eth.block.number, BTreeSet::new());
        while !self.whole() {
            let on = self.way.front().map(|s| s.it.parent);
            if let Some(hash) = on {
                to = self.see(rollup, eth, &[hash])?.1[0].made;
                if to < lowest {
                    // their branch was given up when the confirmed one was confirmed: another is looked for, from the newest on. (The
                    // last of them has to be one that the rollup has: or somebody could make up such branches for ever)
                    let end = self.way.back().map(|s| s.it.hash);
                    self.see(rollup, eth, end.as_slice())?;
                    dead.extend(self.way.drain(..).map(|s| s.it.hash));
                    to = eth.block.number;
                    continue;
                }
            }
            let from = (to + 1).saturating_sub(self.piece).max(lowest);
            let some = match on {
                Some(hash) => self.ethereum.made(&rollup, (from, to), Some(&|a| a.hash == hash))?,
                None => self.ethereum.made(&rollup, (from, to), None)?,
            };
            if on.is_none() {
                let alive = || some.iter().filter(|a| a.1.hash != last && !dead.contains(&a.1.hash));
                let under: BTreeSet<Word> = alive().map(|a| a.1.parent).collect();
                let end = self.choose(alive().filter(|a| !under.contains(&a.1.hash)).cloned().collect());
                if end.is_none() && from == lowest {
                    return Err("nobody tells of an assertion that stands on the confirmed one".into());
                }
                self.way.extend(end.map(|(made, it)| Step::new(made, it)));
                to = from.saturating_sub(1);
            }
            let of: HashMap<Word, (u64, Assertion)> = some.into_iter().map(|a| (a.1.hash, a)).collect();
            while let Some((made, it)) = self.way.front().and_then(|s| of.get(&s.it.parent)).filter(|a| a.1.hash != last).cloned() {
                self.way.push_front(Step::new(made, it));
            }
            std::thread::sleep(PAUSE);
        }
        Ok(())
    }

    /// Of several that contradict each other the one whose block is in the chain that is signed; or else the one made last.
    fn choose(&mut self, mut some: Vec<(u64, Assertion)>) -> Option<(u64, Assertion)> {
        for i in (0..some.len()).rev().take(4).filter(|_| some.len() > 1) {
            if self.stands(&some[i].1).is_ok_and(|(_, link)| link.is_some_and(|l| l.0)) {
                return Some(some.swap_remove(i));
            }
        }
        some.pop()
    }

    /// The block that an assertion names, and whether it is in the chain that is signed now. (And with it the root of what was sent
    /// out of the chain: another one would let out what nobody sent.)
    fn stands(&mut self, a: &Assertion) -> Result<(Option<Head>, Option<(bool, Link)>), String> {
        let Some(block) = self.down.header(&a.block)? else { return Ok((None, None)) };
        let link = self.link(&block, STEPS).map(|(is, by)| (is && rungs::sent(&block) == Some(a.sent), by));
        Ok((Some(block), link))
    }

    fn told_of(&mut self, eth: &Head) -> Result<(), String> {
        let (whole, all): (bool, Vec<Step>) = (self.whole(), self.steps().cloned().collect());
        // (Ethereum's blocks come twelve seconds after each other, or more where some are missed: it was made then or before)
        let rung = |s: &Step, block: Option<Head>, link, disputed, more| {
            let posted = eth.block.time.saturating_sub(12 * eth.block.number.saturating_sub(s.kept.made));
            Rung { hash: s.it.block, at: block.map(|h| (h.block.number, h.block.time)), whose: s.it.hash.to_vec(), posted, made: s.kept.made, since: 0, link, disputed, more }
        };
        let mut in_chain = None;
        if let Some((newest, on)) = all.split_last().filter(|(s, _)| s.it.block != [0; 32]) {
            // two that stand on one contradict each other, and so does all that stands on them
            let (rivals, looked) = (on.iter().filter(|s| s.kept.second > 0).count(), on.iter().map(|s| s.looked).min().unwrap_or(eth.block.number));
            let disputed = if rivals > 0 { Some(true) } else { (whole && looked > 0).then_some(false) };
            let more = format!(",\"rivals\":{rivals},\"rivals_at_block\":{},\"pending\":{}", or_null(Some(looked).filter(|n| *n > 0)), or_null(whole.then_some(on.len())));
            let (block, link) = self.stands(&newest.it)?;
            if block.is_none() {
                self.lack(format!("nobody who was asked has the block 0x{} that the newest assertion names", short(&newest.it.block)));
            }
            in_chain = link;
            self.tell(false, rung(newest, block, link, disputed, more));
        }
        if let Some(c) = self.confirmed.clone().filter(|c| c.it.block != [0; 32]) {
            let Some(block) = self.down.header(&c.it.block)? else { return Err(format!("nobody who was asked has the confirmed block 0x{}", short(&c.it.block))) };
            let below = Some((true, Link::Assertions)).filter(|_| whole && in_chain.is_some_and(|l| l.0));
            let link = self.link(&block, 0).or(below);
            self.tell(true, rung(&c, Some(block), link, None, String::new()));
        }
        Ok(())
    }

    // ---- games

    fn games(&mut self, factory: Address, registry: Address, every: u64, eth: &Head, v: &Head) -> Result<(), String> {
        let slots = |some: &[u8]| some.iter().map(|n| word(&[*n])).collect::<Vec<_>>();
        let mut asks = vec![Ask { address: factory, slots: slots(&[rungs::LIST]) }, Ask { address: registry, slots: slots(&rungs::REGISTRY) }];
        if let Some(g) = self.claim.as_ref().map(|c| c.game) {
            asks[1].slots.push(rungs::struck(&g.game));
            asks.push(Ask { address: g.game, slots: slots(rungs::stand(g.kind).unwrap_or_default()) });
        }
        let got = self.ethereum.words(eth, &asks)?;
        let rule = rungs::registry(&got[1][..rungs::REGISTRY.len()]).filter(|r| r.factory == factory).ok_or("the registry that is known here is not that of the chain's games")?;
        let count = rungs::low(&got[0][0]);
        if let (Some(is), Some(c)) = (got.get(2), &mut self.claim) {
            // it was settled against the claim, or struck off: the newest of the others is looked for, and until one is found this one
            // is told as disputed. (Of those made up to a time none counts any more: the registry's guardian says up to which, and
            // there is none to look for then)
            let out = rungs::settled(&is[0]).1 || got[1].last() != Some(&[0; 32]);
            c.disputed = out || rungs::moved(c.game.kind, is) || c.game.made <= rule.after;
            if out {
                self.claims();
                (self.claim, self.listed) = (None, 0);
            }
        }
        // (what was found out of the one that is known is told, though no newer one could be judged)
        self.claimed(factory, registry, &rule, count, every, eth, v).unwrap_or_else(|e| {
            self.lack(e);
            self.claims()
        });
        self.holds(&rule, every, eth, v)
    }

    /// The newest game that claims what the chain has: those that were added to the list since the last look are read, the newest
    /// first.
    #[allow(clippy::too_many_arguments)]
    fn claimed(&mut self, factory: Address, registry: Address, rule: &rungs::Registry, count: u64, every: u64, eth: &Head, v: &Head) -> Result<(), String> {
        if count < self.listed {
            (self.claim, self.listed) = (None, 0);
        }
        let from = self.listed.max(count.saturating_sub(GAMES));
        if from < count {
            let lines = self.ethereum.words(eth, &[Ask { address: factory, slots: (from..count).rev().map(rungs::line_slot).collect() }])?.remove(0);
            let (mut others, mut found) = (0, None);
            for g in lines.iter().map(rungs::listed) {
                if g.kind == rule.kind && g.made > rule.after {
                    found = self.judge(g, registry, every, eth, v)?;
                }
                if found.is_some() {
                    break;
                }
                others += 1;
            }
            self.others = if found.is_some() { others } else { self.others + others };
            (self.claim, self.listed) = (found.or(self.claim.take()), count);
        }
        if self.claim.is_none() {
            return Err(format!("none of the last {GAMES} games claims what the chain has"));
        }
        self.claims();
        Ok(())
    }

    /// Tells the game that claims what the chain has.
    fn claims(&mut self) {
        let Some(Claimed { game, block, disputed }) = self.claim.clone() else { return };
        let link = self.link(&block, STEPS);
        let more = format!(",\"type\":{},\"others\":{}", game.kind, self.others);
        self.tell(false, Rung { hash: block.block.hash, at: Some((block.block.number, block.block.time)), whose: game.game.to_vec(), posted: game.made, made: 0, since: 0, link, disputed: Some(disputed), more });
    }

    /// The last game that held.
    fn holds(&mut self, rule: &rungs::Registry, every: u64, eth: &Head, v: &Head) -> Result<(), String> {
        if rule.held != [0; 20] && self.held.as_ref().is_none_or(|h| h.0 != rule.held) {
            let (code, is) = self.ethereum.contract(eth, &[Ask { address: rule.held, slots: vec![[0; 32]] }])?;
            // (it may be of a type that counted before)
            let claim = [rule.kind].iter().chain(&rungs::KINDS).find_map(|k| rungs::claim(&code, *k, self.ladder.chain)).ok_or("the last game that held does not read")?;
            let block = self.block(claim.of, every, v, 0)?.filter(|b| rungs::output_root(b) == Some(claim.root));
            self.held = Some((rule.held, block.ok_or("the last claim that held is of no block that the chain's JSON-RPC has")?, rungs::low(&is[0][0])));
        }
        if let Some((game, block, made)) = self.held.clone() {
            let link = self.link(&block, 0);
            self.tell(true, Rung { hash: block.block.hash, at: Some((block.block.number, block.block.time)), whose: game.to_vec(), posted: made, made: 0, since: 0, link, disputed: None, more: String::new() });
        }
        Ok(())
    }

    /// The game with its block, if it claims what the chain has, and was neither settled against the claim nor struck off.
    fn judge(&mut self, game: Listed, registry: Address, every: u64, eth: &Head, v: &Head) -> Result<Option<Claimed>, String> {
        let stand = rungs::stand(game.kind).ok_or(format!("games of type {} are not known here", game.kind))?;
        let asks = [Ask { address: game.game, slots: stand.iter().map(|n| word(&[*n])).collect() }, Ask { address: registry, slots: vec![rungs::struck(&game.game)] }];
        let (code, is) = self.ethereum.contract(eth, &asks)?;
        let counts = !rungs::settled(&is[0][0]).1 && is[1][0] == [0; 32];
        let Some(claim) = rungs::claim(&code, game.kind, self.ladder.chain).filter(|_| counts) else { return Ok(None) };
        let block = self.block(claim.of, every, v, STEPS)?.filter(|b| rungs::output_root(b) == Some(claim.root));
        Ok(block.map(|block| Claimed { game, block, disputed: rungs::moved(game.kind, &is[0]) }))
    }

    /// The block that a claim is about: that of the chain that is signed, or, where that is not known, the one that the chain's
    /// JSON-RPC names (the claim itself then says whether it is that). None: there is none, as anybody can claim anything.
    fn block(&mut self, of: Which, every: u64, v: &Head, steps: u64) -> Result<Option<Head>, String> {
        let mut number = match of {
            Which::Block(n) => Some(n),
            Which::Time(_) if every == 0 => return Err("a claim that names a time, on a chain with several blocks a second".into()),
            Which::Time(t) => v.block.time.checked_sub(t).and_then(|ago| v.block.number.checked_sub(ago.div_ceil(every))),
        };
        for _ in 0..3 {
            let Some(n) = number.filter(|n| *n <= v.block.number) else { return Ok(None) };
            let block = match self.down.find(&self.heads, n, steps).unwrap_or(None) {
                Some((hash, _)) => self.down.header(&hash)?,
                None => self.down.ask(|far| far.at_height(n, WAIT)).map_err(|e| format!("the header of block {n}: {e}"))?,
            };
            let Some(block) = block else { return Ok(None) };
            // (where the blocks did not come as evenly as that)
            number = match of {
                Which::Time(t) if block.block.time > t => n.checked_sub((block.block.time - t).div_ceil(every)),
                Which::Time(t) if block.block.time + every <= t => Some(n + (t - block.block.time) / every),
                _ => return Ok(Some(block)),
            };
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::far::testing::{serve, Chain, World};
    use crate::heads::Said;

    const ROLLUP: Address = [0x11; 20];
    const FACTORY: Address = [0x22; 20];
    const REGISTRY: Address = [0x33; 20];
    /// The made-up chain has the hashes of its last eight blocks, and each says that this is the root of what was sent out of it.
    const KEEPS: u64 = 8;
    const SENT: Word = [0x5e; 32];

    type Shared = Arc<Mutex<Chain>>;

    fn grow(chain: &Shared, n: usize) {
        let mut c = chain.lock().unwrap();
        for _ in 0..n {
            let mut w = c.blocks.last().map_or(World { excess: Some(0), extra: "5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e", ..World::default() }, |b| b.2.clone());
            let kept = &mut w.contracts.entry(rungs::HISTORY).or_default().1;
            kept.extend(c.blocks.last().map(|b| (number(b.0 % KEEPS), b.1)));
            c.add(w);
        }
    }

    fn number(n: u64) -> Word {
        word(&n.to_be_bytes())
    }

    fn said(number: u64, hash: Word, parent: Option<Word>) -> Said {
        Said { number, hash, parent, state_root: None, header: None, time: 0, l1_block: 0, heard: shard_base::now_ns(), txs: Vec::new() }
    }

    fn head(b: &(u64, Word, World, String)) -> Head {
        let raw = crate::far::header_rlp(&Val::parse(b.3.as_bytes()).unwrap().0).unwrap();
        Head { block: crate::chain::read(&raw).unwrap(), raw }
    }

    struct Rig {
        ethereum: Shared,
        chain: Shared,
        climb: Climb,
    }

    impl Rig {
        /// The chain has the blocks 100 to 129; `events`: who is asked for them beside this Ethereum.
        fn new(of: Contracts, events: &[String]) -> Rig {
            let (ethereum, chain) = (Shared::default(), Shared::default());
            grow(&chain, 30);
            let (newest, at) = (chain.clone(), serve(ethereum.clone()));
            let proved = Box::new(move || newest.lock().unwrap().blocks.last().map(head));
            let ladder = Arc::new(Ladder::new(10, Some("word.example".into())));
            let mut climb = Climb::new(ladder, of, Default::default(), proved, &[serve(chain.clone())], Ethereum::new(&at, None, events).unwrap()).unwrap();
            climb.down.keeps = KEEPS;
            climb.piece = 3;
            Rig { ethereum, chain, climb }
        }

        /// Ethereum's next block, with this changed in its contracts.
        fn next(&self, change: impl FnOnce(&mut World, u64)) -> u64 {
            let mut c = self.ethereum.lock().unwrap();
            let (mut w, number) = c.blocks.last().map_or((World::default(), 100), |b| (b.2.clone(), b.0 + 1));
            change(&mut w, number);
            c.add(w);
            number
        }

        fn set(&self, whose: Address, slot: Word, to: Word) {
            self.next(|w, _| w.contracts.entry(whose).or_default().1.extend([(slot, to)]));
        }

        fn block(&self, number: u64) -> Word {
            self.chain.lock().unwrap().blocks.iter().rfind(|b| b.0 == number).unwrap().1
        }

        /// Somebody asserts, on this one, that this is the chain's block.
        fn asserts(&self, on: Word, block: Word, sent: Word) -> Word {
            let (hash, topics, data) = assertion(on, block, sent);
            let number = self.next(|w, number| {
                let slots = &mut w.contracts.entry(ROLLUP).or_default().1;
                let under = slots.entry(rungs::place(&on)).or_default();
                let at = if under[24..] == [0; 8] { 24 } else { 16 };
                under[at..at + 8].copy_from_slice(&number.to_be_bytes());
                let mut own = [0; 32];
                own[6] = 1;
                own[8..16].copy_from_slice(&number.to_be_bytes());
                slots.insert(rungs::place(&hash), own);
            });
            self.ethereum.lock().unwrap().logs.push((number, ROLLUP, topics, data));
            hash
        }

        fn confirms(&self, hash: Word) {
            self.set(ROLLUP, word(&[rungs::CONFIRMED]), hash);
        }

        /// One confirmed that names the block 101, and on it one after the other for 105, 110 and 125.
        fn asserted(&self) -> Vec<Word> {
            let mut all = vec![self.asserts([0; 32], self.block(101), SENT)];
            self.confirms(all[0]);
            for n in [105, 110, 125] {
                all.push(self.asserts(all[all.len() - 1], self.block(n), SENT));
            }
            all
        }

        fn told(&self) -> Told {
            self.climb.ladder.told.lock().unwrap().clone()
        }

        /// The rungs: each one's number, by what it is in the chain; and whether the first is disputed.
        fn rungs(&self) -> (Option<(Option<u64>, Option<(bool, Link)>, Option<bool>)>, Option<(Option<u64>, Option<(bool, Link)>)>) {
            let t = self.told();
            (t.asserted.map(|r| (r.at.map(|a| a.0), r.link, r.disputed)), t.confirmed.map(|r| (r.at.map(|a| a.0), r.link)))
        }

        fn lacks(&self) -> String {
            self.told().lacks.unwrap_or_default()
        }

        /// What was asked since this was asked for last, of Ethereum's side and of the chain's: the methods.
        fn asked(&self) -> (Vec<String>, Vec<String>) {
            let of = |c: &Shared| std::mem::take(&mut c.lock().unwrap().asked);
            (of(&self.ethereum), of(&self.chain))
        }
    }

    fn assertion(on: Word, block: Word, sent: Word) -> (Word, Vec<Word>, Vec<u8>) {
        let mut w = [[0u8; 32]; 25];
        (w[13], w[14], w[17], w[19]) = (block, sent, word(&[1]), [0xba; 32]);
        let data = w.concat();
        let hash = keccak256(&[on, keccak256(&data[32 * 13..32 * 19]), w[19]].concat());
        (hash, vec![rungs::CREATED, hash, on], data)
    }

    const IN: Option<(bool, Link)> = Some((true, Link::History));
    const BY: Option<(bool, Link)> = Some((true, Link::Assertions));

    #[test]
    fn what_ethereum_says_of_a_rollups_blocks_is_told_with_what_links_it_to_the_signed_ones() {
        let mut r = Rig::new(Contracts::Rollup(ROLLUP), &[]);
        let all = r.asserted();
        assert!(r.climb.look(), "{}", r.lacks());
        assert_eq!(r.rungs(), (Some((Some(125), IN, Some(false))), Some((Some(101), BY))));
        let t = r.told();
        let (a, c) = (t.asserted.unwrap(), t.confirmed.unwrap());
        assert_eq!((a.hash, a.whose, a.made, a.posted), (r.block(125), all[3].to_vec(), 104, 1_797_000_104));
        assert_eq!((c.hash, c.whose, c.made), (r.block(101), all[0].to_vec(), 100));
        assert!(a.more == ",\"rivals\":0,\"rivals_at_block\":104,\"pending\":3" && t.linked == 129 && t.lacks.is_none() && t.looked > 0);
        // of the chain itself: one slot, and the headers of the two blocks
        let (ethereum, chain) = r.asked();
        let count = |all: &[String], what: &str| all.iter().filter(|a| a.starts_with(what)).count();
        assert_eq!((count(&chain, "eth_getProof"), count(&chain, "eth_getBlockByHash"), chain.len()), (1, 2, 3));
        assert!(count(&ethereum, "eth_getLogs") >= 2);
        // another look, with nothing new: Ethereum's newest header, one question for proofs, and of the chain nothing
        assert!(r.climb.look());
        let (ethereum, chain) = r.asked();
        assert_eq!((ethereum.len(), count(&ethereum, "eth_getProof"), chain.len()), (2, 1, 0));
        // the chain goes on, and one more is asserted: its event is asked for in its own block alone, and what was known to be in the
        // chain still is, for one slot (and one for the new one)
        grow(&r.chain, 6);
        let next = r.asserts(all[3], r.block(132), SENT);
        assert!(r.climb.look());
        assert_eq!(r.rungs(), (Some((Some(132), IN, Some(false))), Some((Some(101), BY))));
        let (ethereum, chain) = r.asked();
        let logs: Vec<&String> = ethereum.iter().filter(|a| a.starts_with("eth_getLogs")).collect();
        assert!(logs.len() == 1 && logs[0].contains("\"fromBlock\":\"0x69\",\"toBlock\":\"0x69\""), "{logs:?}");
        assert_eq!((count(&chain, "eth_getProof"), chain.len()), (2, 3));
        // the time of the first two is over: what stands on them stays, and the last one confirmed is known already
        r.confirms(all[2]);
        assert!(r.climb.look());
        assert_eq!(r.rungs(), (Some((Some(132), IN, Some(false))), Some((Some(110), BY))));
        assert!(r.told().asserted.unwrap().more.ends_with("\"pending\":2") && r.climb.way.back().unwrap().it.hash == next);
        assert_eq!(count(&r.asked().0, "eth_getLogs"), 0);
        // the newest is confirmed too: nothing waits, and it is one block
        r.confirms(next);
        assert!(r.climb.look());
        assert_eq!(r.rungs(), (Some((Some(132), IN, Some(false))), Some((Some(132), IN))));
        // and from there on
        grow(&r.chain, 3);
        r.asserts(next, r.block(137), SENT);
        r.climb.asked = None;
        assert!(r.climb.look(), "{}", r.lacks());
        assert_eq!(r.rungs(), (Some((Some(137), IN, Some(false))), Some((Some(132), IN))));
    }

    #[test]
    fn whoever_asserts_something_else_beside_it_is_seen() {
        let mut r = Rig::new(Contracts::Rollup(ROLLUP), &[]);
        let all = r.asserted();
        assert!(r.climb.look());
        // on the one before the last, and long ago as well
        r.asserts(all[2], [7; 32], SENT);
        assert!(r.climb.look());
        assert_eq!(r.rungs(), (Some((Some(125), IN, Some(true))), Some((Some(101), BY))));
        assert!(r.told().asserted.unwrap().more.starts_with(",\"rivals\":1,"));
        r.asserts(all[0], [8; 32], SENT);
        assert!(r.climb.look() && r.told().asserted.unwrap().more.starts_with(",\"rivals\":2,"));
        // of many the ones that were not looked at for the longest come first: none is left out for long
        let mut r = Rig::new(Contracts::Rollup(ROLLUP), &[]);
        let mut all = r.asserted();
        for _ in 0..AGAIN * 2 {
            all.push(r.asserts(all[all.len() - 1], r.block(125), SENT));
        }
        assert!(r.climb.look());
        r.asserts(all[1], [7; 32], SENT);
        let looks = (1..9).find(|_| {
            r.next(|_, _| {});
            assert!(r.climb.look());
            r.rungs().0.unwrap().2 == Some(true)
        });
        assert!(looks.is_some_and(|n| n <= 3), "{looks:?}");
    }

    #[test]
    fn a_block_that_is_not_in_the_signed_chain_is_told_as_such_and_the_right_one_beside_it_is_found() {
        let mut r = Rig::new(Contracts::Rollup(ROLLUP), &[]);
        let all = r.asserted();
        // the chain's JSON-RPC has a block of another branch, and that is asserted
        let mut branch = Chain { blocks: vec![(126, [1; 32], World::default(), String::new())], ..Chain::default() };
        let other = branch.add(World::default());
        r.chain.lock().unwrap().blocks.insert(0, branch.blocks.pop().unwrap());
        r.asserts(all[3], other, SENT);
        assert!(r.climb.look(), "{}", r.lacks());
        let not = Some((false, Link::History));
        assert_eq!(r.rungs(), (Some((Some(127), not, Some(false))), Some((Some(101), None))));
        // somebody says otherwise
        r.asserts(all[3], r.block(127), SENT);
        r.climb.asked = None;
        assert!(r.climb.look(), "{}", r.lacks());
        r.climb.asked = None;
        assert!(r.climb.look(), "{}", r.lacks());
        assert_eq!(r.rungs(), (Some((Some(127), IN, Some(true))), Some((Some(101), BY))));
        assert_eq!(r.told().asserted.unwrap().hash, r.block(127));
        // the right block, with another root of what was sent out of the chain: that is not the chain's either
        let mut r = Rig::new(Contracts::Rollup(ROLLUP), &[]);
        let all = r.asserted();
        r.asserts(all[3], r.block(127), [0x5d; 32]);
        assert!(r.climb.look());
        assert_eq!(r.rungs(), (Some((Some(127), not, Some(false))), Some((Some(101), None))));
        // a block that nobody has: it is told, with nothing known of it
        let mut r = Rig::new(Contracts::Rollup(ROLLUP), &[]);
        let all = r.asserted();
        assert!(r.climb.look());
        r.asserts(all[3], [7; 32], SENT);
        assert!(!r.climb.look());
        assert_eq!(r.rungs(), (Some((None, None, Some(false))), Some((Some(101), None))));
        assert!(r.told().asserted.unwrap().hash == [7; 32] && r.lacks().contains("nobody who was asked has the block 0x0707"), "{}", r.lacks());
        // the last two that were made stand on what was given up when another was confirmed: they are not followed down for ever, and
        // the newest that stands on the confirmed one is found, even where nobody tells anything of the chain
        let mut r = Rig::new(Contracts::Rollup(ROLLUP), &[]);
        let all = r.asserted();
        let beside = r.asserts(all[0], [7; 32], SENT);
        r.asserts(beside, [8; 32], SENT);
        r.confirms(all[1]);
        r.chain.lock().unwrap().too_often = true;
        assert!(!r.climb.look() && r.rungs() == (None, None) && r.lacks().contains("the header of block"), "{}", r.lacks());
        assert_eq!(r.climb.way.iter().map(|s| s.it.hash).collect::<Vec<_>>(), all[2..]);
        r.chain.lock().unwrap().too_often = false;
        assert!(r.climb.look(), "{}", r.lacks());
        assert_eq!(r.rungs(), (Some((Some(125), IN, Some(false))), Some((Some(105), BY))));
    }

    /// The newest assertion names a block of the signed chain, and stands on a confirmed one that does not: that it does is the word of
    /// whoever made it, and is not told as if the confirmed block were in the chain. Its own hash says whether it is.
    #[test]
    fn a_confirmed_block_is_told_to_be_in_the_chain_by_its_own_hash_alone() {
        let mut r = Rig::new(Contracts::Rollup(ROLLUP), &[]);
        let mut branch = Chain { blocks: vec![(109, [1; 32], World::default(), String::new())], ..Chain::default() };
        let other = branch.add(World::default());
        r.chain.lock().unwrap().blocks.insert(0, branch.blocks.pop().unwrap());
        let first = r.asserts([0; 32], other, SENT);
        r.confirms(first);
        r.asserts(first, r.block(125), SENT);
        assert!(r.climb.look(), "{}", r.lacks());
        assert_eq!((r.rungs(), r.told().confirmed.unwrap().hash), ((Some((Some(125), IN, Some(false))), Some((Some(110), BY))), other));
        let heads = r.climb.heads.clone();
        let of = |r: &Rig, rung: &str, what: &str| String::from_utf8(Val::parse(r.climb.ladder.json(&heads).as_bytes()).unwrap().0.get(rung).unwrap().get(what).unwrap().0.to_vec()).unwrap();
        assert_eq!([("asserted", "in_chain"), ("confirmed", "in_chain"), ("confirmed", "link")].map(|(rung, what)| of(&r, rung, what)), ["true", "null", "\"assertions\""]);
        // the sequencer's signature on the chain's own block of that number was heard: it is another
        heads.remember(50);
        heads.say(said(110, r.block(110), None));
        assert!(r.climb.look(), "{}", r.lacks());
        assert_eq!((of(&r, "confirmed", "in_chain"), of(&r, "confirmed", "link")), ("false".into(), "\"heard\"".into()));
    }

    /// What was told to be in the chain is told as of the signed block that the way begins at now, or it is not told.
    #[test]
    fn links_go_on_with_the_chain_while_ethereum_says_nothing_and_end_where_the_chain_is_another() {
        let mut r = Rig::new(Contracts::Rollup(ROLLUP), &[]);
        r.asserted();
        assert!(r.climb.look() && r.told().linked == 129);
        // Ethereum is silent for longer than the chain remembers its blocks, and nobody proves any but the newest state
        r.chain.lock().unwrap().newest_only = true;
        r.climb.ethereum.newest = Some(Box::new(|| Err("nobody told of one".into())));
        for linked in [134, 139, 144] {
            grow(&r.chain, 5);
            assert!(!r.climb.look() && r.told().linked == linked && r.rungs().0 == Some((Some(125), IN, Some(false))));
        }
        r.climb.ethereum.newest = None;
        assert!(r.climb.look(), "{}", r.lacks());
        assert_eq!(r.rungs(), (Some((Some(125), IN, Some(false))), Some((Some(101), BY))));
        // the chain turned meanwhile: what it was is told no more, whatever Ethereum says
        let (_, _, last, _) = r.chain.lock().unwrap().blocks.pop().unwrap();
        r.chain.lock().unwrap().add(World { extra: "00", ..last });
        grow(&r.chain, 1);
        r.climb.ethereum.newest = Some(Box::new(|| Err("nobody told of one".into())));
        assert!(!r.climb.look() && r.told().linked == 145);
        assert_eq!(r.rungs(), (Some((Some(125), None, Some(false))), Some((Some(101), None))));
        assert!(r.climb.ladder.short().contains(",\"in_chain\":null,"));
    }

    #[test]
    fn events_are_taken_from_whoever_has_them_and_only_what_the_rollup_keeps_counts() {
        // the first gives none of the older ones, the second says that there are none, the third leaves out one between and the newest,
        // the fourth has all
        let (empty, some, whole) = (Shared::default(), Shared::default(), Shared::default());
        let events = [&empty, &some, &whole].map(|c| serve(c.clone()));
        let mut r = Rig::new(Contracts::Rollup(ROLLUP), &events);
        let all = r.asserted();
        let logs = r.ethereum.lock().unwrap().logs.clone();
        r.ethereum.lock().unwrap().since = 104;
        whole.lock().unwrap().logs = logs.clone();
        some.lock().unwrap().logs = logs.iter().filter(|l| ![all[1], all[3]].contains(&l.2[1])).cloned().collect();
        assert!(r.climb.look(), "{}", r.lacks());
        assert_eq!(r.rungs(), (Some((Some(125), IN, Some(false))), Some((Some(101), BY))));
        assert_eq!(r.climb.way.iter().map(|s| s.it.hash).collect::<Vec<_>>(), all[1..]);
        // where nobody has them the newest is told all the same, and that the rest is not known: not that nobody disputes it
        let mut r = Rig::new(Contracts::Rollup(ROLLUP), &[]);
        let mut all = r.asserted();
        (126..128).for_each(|n| all.push(r.asserts(all[all.len() - 1], r.block(n), SENT)));
        r.ethereum.lock().unwrap().since = 104;
        assert!(!r.climb.look());
        assert_eq!(r.rungs(), (Some((Some(127), IN, None)), None));
        assert!(r.lacks().starts_with("Ethereum's events of blocks 100 to 100: "), "{}", r.lacks());
        // (they are asked for again at the next two looks, beside that of the confirmed one, and then not at each; and once they are
        // there all is whole)
        let logs = |r: &Rig| r.asked().0.iter().filter(|a| a.starts_with("eth_getLogs")).count();
        logs(&r);
        let asked: Vec<usize> = (0..4).map(|_| (!r.climb.look()).then(|| logs(&r)).unwrap()).collect();
        assert!(asked == [2, 2, 1, 1] && r.rungs().1.is_none(), "{asked:?}");
        r.ethereum.lock().unwrap().since = 0;
        assert!(!r.climb.look() && r.rungs().1 == Some((Some(101), None)));
        r.climb.asked = None;
        assert!(r.climb.look(), "{}", r.lacks());
        assert_eq!(r.rungs(), (Some((Some(127), IN, Some(false))), Some((Some(101), BY))));
        // an event of an assertion that the rollup does not have: anybody can make one up that hashes to itself. Nothing is told of
        // it, and who told it is asked last from then on
        let whole = Shared::default();
        let mut r = Rig::new(Contracts::Rollup(ROLLUP), &[serve(whole.clone())]);
        let mut all = r.asserted();
        whole.lock().unwrap().logs = r.ethereum.lock().unwrap().logs.clone();
        let (_, topics, data) = assertion(all[3], r.block(127), SENT);
        r.ethereum.lock().unwrap().logs.push((104, ROLLUP, topics, data));
        assert!(!r.climb.look() && r.told().asserted.is_none(), "{}", r.lacks());
        assert!(r.climb.look(), "{}", r.lacks());
        assert_eq!(r.rungs(), (Some((Some(125), IN, Some(false))), Some((Some(101), BY))));
        // nor are many followed that are made up on one which the rollup has, from before the confirmed one: the first is enough
        let mut old = Rig::new(Contracts::Rollup(ROLLUP), &[serve(whole.clone())]);
        let have = old.asserted();
        old.confirms(have[1]);
        whole.lock().unwrap().logs = old.ethereum.lock().unwrap().logs.clone();
        old.ethereum.lock().unwrap().logs.extend((1..50).map(|n| {
            let (_, topics, data) = assertion(have[0], [n; 32], SENT);
            (104, ROLLUP, topics, data)
        }));
        assert!(!old.climb.look() && old.lacks().contains("the rollup has no assertion"), "{}", old.lacks());
        assert!(old.asked().0.iter().filter(|a| a.starts_with("eth_getLogs")).count() < 4);
        assert!(old.climb.look(), "{}", old.lacks());
        assert_eq!(old.rungs(), (Some((Some(125), IN, Some(false))), Some((Some(105), BY))));
        // Ethereum itself takes one back: the one before it is the newest again
        all.push(r.asserts(all[3], r.block(127), SENT));
        whole.lock().unwrap().logs = r.ethereum.lock().unwrap().logs.clone();
        assert!(r.climb.look() && r.rungs().0.unwrap().0 == Some(127), "{}", r.lacks());
        let before = {
            let c = r.ethereum.lock().unwrap();
            c.blocks[c.blocks.len() - 2].2.clone()
        };
        r.next(|w, _| *w = before);
        assert!(!r.climb.look() && r.lacks().contains("the rollup has no assertion"));
        assert!(r.climb.look() && r.rungs().0 == Some((Some(125), IN, Some(false))), "{}", r.lacks());
    }

    #[test]
    fn one_wrong_byte_from_anybody_and_nothing_is_told_by_it() {
        fn other(text: String, at: usize) -> String {
            let mut b = text.into_bytes();
            b[at] = if b[at] == b'1' { b'2' } else { b'1' };
            String::from_utf8(b).unwrap()
        }
        fn each(text: String, what: &str, on: usize) -> String {
            let all: Vec<usize> = text.match_indices(what).map(|m| m.0 + on).collect();
            all.into_iter().fold(text, other)
        }
        // Ethereum's header, a node of its proofs, an event; a node of the chain's proof, a header of its
        let header: fn(String) -> String = |t| if let Some(i) = t.find("\"stateRoot\":\"0x") { other(t, i + 20) } else { t };
        let node: fn(String) -> String = |t| if let Some(i) = t.find("\"storageProof\":").and_then(|i| Some(i + t[i..].find("\"proof\":[\"0x")? + 60)) { other(t, i) } else { t };
        let account: fn(String) -> String = |t| if let Some(i) = t.find("\"accountProof\":[\"0x") { other(t, i + 60) } else { t };
        let event: fn(String) -> String = |t| each(t, "\"data\":\"0x", 10 + 64 * 14 + 3);
        let told = |ethereum: Option<fn(String) -> String>, chain: Option<fn(String) -> String>| {
            let mut r = Rig::new(Contracts::Rollup(ROLLUP), &[]);
            r.asserted();
            (r.ethereum.lock().unwrap().twist, r.chain.lock().unwrap().twist) = (ethereum, chain);
            assert!(!r.climb.look());
            (r.rungs(), r.lacks())
        };
        for (twist, says) in [(header, "a header"), (node, "false: "), (account, "false: "), (event, "does not tell of an assertion")] {
            let (rungs, lacks) = told(Some(twist), None);
            assert!(rungs == (None, None) && lacks.contains(says), "{lacks}");
        }
        for (twist, asserted) in [(node, Some((Some(125), None, Some(false)))), (account, Some((Some(125), None, Some(false)))), (header, None)] {
            let (rungs, lacks) = told(None, Some(twist));
            assert!(rungs.0 == asserted && lacks.contains("false: ") && rungs.1.is_none_or(|c| c.1.is_none()), "{rungs:?} {lacks}");
        }
    }

    #[test]
    fn what_is_further_back_than_the_chain_remembers_is_reached_by_steps_or_known_by_what_was_heard() {
        let mut r = Rig::new(Contracts::Rollup(ROLLUP), &[]);
        let heads = r.climb.heads.clone();
        let at = |r: &mut Rig| {
            let (v, heads) = ((r.climb.proved)().unwrap(), r.climb.heads.clone());
            let by = r.climb.down.carry(&heads, &v).unwrap();
            r.asked();
            by
        };
        assert_eq!(at(&mut r), None);
        // from 129 down to 110 there are three steps (121, 113), each at a block that the one before gave
        assert_eq!(r.climb.down.find(&heads, 110, 2), Ok(None));
        assert!(r.asked().1.is_empty());
        assert_eq!(r.climb.down.find(&heads, 110, 3), Ok(Some((r.block(110), Link::History))));
        // (the signed one is named by its hash, and those of some time ago by their number)
        let steps: Vec<String> = r.asked().1.into_iter().filter(|a| a.starts_with("eth_getProof")).collect();
        assert!(steps.len() == 3 && steps[0].contains("blockHash") && steps[1].ends_with("],\"0x79\"]") && steps[2].ends_with("],\"0x71\"]"), "{steps:?}");
        // what was found on the way is known, and stays so while the chain goes on: for one slot
        assert_eq!(r.climb.down.find(&heads, 113, 0), Ok(Some((r.block(113), Link::History))));
        grow(&r.chain, 5);
        let v = (r.climb.proved)().unwrap();
        assert_eq!(r.climb.down.carry(&heads, &v), Ok(Some(Link::History)));
        assert_eq!(r.asked().1.len(), 1);
        assert_eq!(r.climb.down.find(&heads, 110, 0), Ok(Some((r.block(110), Link::History))));
        assert!(r.asked().1.is_empty());
        // of what is not below it nothing is known, and of the block itself all
        assert_eq!((r.climb.down.find(&heads, 135, 9), r.climb.down.find(&heads, 134, 0)), (Ok(None), Ok(Some((v.block.hash, Link::History)))));
        // the chain turned: another block stands where the way began, and nothing of what was known counts any more
        let (_, _, last, _) = r.chain.lock().unwrap().blocks.pop().unwrap();
        r.chain.lock().unwrap().add(World { extra: "00", ..last });
        grow(&r.chain, 2);
        assert_eq!((at(&mut r), r.climb.down.find(&heads, 110, 0)), (None, Ok(None)));
        // nobody has the older states: one asks for them once in a look, and not again until the next
        r.chain.lock().unwrap().newest_only = true;
        assert_eq!(r.climb.down.find(&heads, 130, 1), Ok(Some((r.block(130), Link::History))));
        assert!(r.climb.down.find(&heads, 110, 9).unwrap_err().contains("it has the block's state no more"));
        r.asked();
        assert!(r.climb.down.find(&heads, 109, 9).is_err() && r.asked().1.is_empty());
        // but its maker's signature on it was heard: that is told as what it is
        heads.remember(100);
        heads.say(said(111, r.block(111), Some(r.block(110))));
        let heard = Ok(Some((r.block(110), Link::Heard)));
        assert_eq!(r.climb.down.find(&heads, 110, 9), heard);
        assert!(r.climb.down.find(&heads, 109, 9).is_err());
        // (and stays known, when that was long ago, for as long as the chain goes on from there)
        heads.remember(1);
        heads.say(said(112, r.block(112), None));
        assert!(heads.was(110).is_none() && r.climb.down.find(&heads, 110, 0) == heard);
        r.chain.lock().unwrap().newest_only = false;
        grow(&r.chain, 1);
        assert_eq!((at(&mut r), r.climb.down.find(&heads, 110, 0)), (Some(Link::History), heard));
        // more blocks than the chain remembers went by between two looks: nothing says that it is the same chain still ..
        grow(&r.chain, KEEPS as usize + 1);
        assert_eq!((at(&mut r), r.climb.down.find(&heads, 110, 0)), (None, Ok(None)));
        // .. but the signature on the block at which the way began, if it was heard and nothing took it back
        heads.remember(100);
        let began = r.climb.down.at.as_ref().unwrap().block.number;
        heads.say(said(began, r.block(began), None));
        assert_eq!(r.climb.down.find(&heads, began - 5, 1), Ok(Some((r.block(began - 5), Link::History))));
        grow(&r.chain, KEEPS as usize + 1);
        assert_eq!((at(&mut r), r.climb.down.find(&heads, began - 5, 0)), (Some(Link::Heard), Ok(Some((r.block(began - 5), Link::Heard)))));
        heads.say(said(began + KEEPS + 1, [7; 32], None));
        grow(&r.chain, KEEPS as usize + 1);
        assert_eq!((at(&mut r), r.climb.down.find(&heads, began - 5, 0)), (None, Ok(None)));
    }

    /// The code of a game of this type for this claim: `more` is what it has beside it.
    fn code(kind: u32, root: Word, more: &[u8]) -> Vec<u8> {
        let typed = if kind == 621 { vec![] } else { kind.to_be_bytes().to_vec() };
        let args = [&[9; 20][..], &root, &[8; 32], &typed, more].concat();
        [&[0x36; 98][..], &args, &((args.len() + 2) as u16).to_be_bytes()].concat()
    }

    /// Slot 7 of a game of Base's with a proof, or none.
    fn proofs(any: bool) -> Word {
        let mut w = [0; 32];
        w[23] = any as u8;
        w
    }

    impl Rig {
        fn root(&self, number: u64) -> Word {
            rungs::output_root(&head(self.chain.lock().unwrap().blocks.iter().rfind(|b| b.0 == number).unwrap())).unwrap()
        }

        /// Somebody makes a game: the factory's list has it from the next block on.
        fn plays(&self, kind: u32, code: Vec<u8>) -> Address {
            let mut game = [0; 20];
            self.next(|w, number| {
                let list = &mut w.contracts.entry(FACTORY).or_default().1;
                let count = rungs::low(list.get(&word(&[rungs::LIST])).unwrap_or(&[0; 32]));
                game = [0x40 + count as u8; 20];
                list.insert(word(&[rungs::LIST]), word(&(count + 1).to_be_bytes()));
                let mut line = [0; 32];
                (line[..4].copy_from_slice(&kind.to_be_bytes()), line[4..12].copy_from_slice(&(1_797_000_000 + number).to_be_bytes()), line[12..].copy_from_slice(&game));
                list.insert(rungs::line_slot(count), line);
                let own = w.contracts.entry(game).or_default();
                own.2 = code;
                own.1.insert([0; 32], word(&(1_797_000_000 + number).to_be_bytes()));
                // (nobody moved against it: the claim alone is in the list; or nobody countered it, and one proof stands behind it)
                let rest = rungs::stand(kind).map_or(&[][..], |s| &s[1..]);
                own.1.extend(rest.iter().map(|n| (word(&[*n]), if kind == 621 { proofs(*n == 7) } else { word(&[1]) })));
            });
            game
        }

        /// The registry says which game held last, and that this type counts.
        fn rules(&self, held: Address, kind: u32) {
            self.next(|w, _| {
                let own = &mut w.contracts.entry(REGISTRY).or_default().1;
                (own.insert(word(&[1]), word(&FACTORY)), own.insert(word(&[2]), word(&held)), own.insert(word(&[6]), word(&kind.to_be_bytes())));
            });
        }
    }

    #[test]
    fn of_the_games_the_newest_counts_that_claims_what_the_chain_has() {
        let mut r = Rig::new(Contracts::Games { factory: FACTORY, registry: REGISTRY, every: 1 }, &[]);
        let good = |r: &Rig, n: u64| r.plays(1, code(1, r.root(n), &number(n)));
        let first = good(&r, 101);
        r.rules(first, 1);
        let second = good(&r, 123);
        // a claim of something else, one of a block that is not there yet, one of none that there ever was, one of another type, one
        // that does not read
        (r.plays(1, code(1, [0xde; 32], &number(124))), r.plays(1, code(1, r.root(125), &number(1 << 40))));
        (r.plays(1, code(1, r.root(125), &number(3))), r.plays(621, code(621, r.root(125), &number(125))), r.plays(1, vec![1, 2, 3]));
        assert!(r.climb.look(), "{}", r.lacks());
        assert_eq!(r.rungs(), (Some((Some(123), IN, Some(false))), Some((Some(101), None))));
        let t = r.told();
        let (a, c) = (t.asserted.unwrap(), t.confirmed.unwrap());
        assert_eq!((a.hash, a.whose, a.posted, a.made, a.more.as_str()), (r.block(123), second.to_vec(), 1_797_000_102, 0, ",\"type\":1,\"others\":5"));
        assert_eq!((c.hash, c.whose, c.posted), (r.block(101), first.to_vec(), 1_797_000_100));
        // nothing new: Ethereum's newest header, one question for the three contracts, and of the chain nothing
        r.asked();
        assert!(r.climb.look());
        let (ethereum, chain) = r.asked();
        assert_eq!((ethereum.len(), chain.len()), (4, 0), "{ethereum:?}");
        // one more, and somebody moves against it
        let third = good(&r, 127);
        assert!(r.climb.look() && r.rungs().0 == Some((Some(127), IN, Some(false))) && r.told().asserted.unwrap().more.ends_with("\"others\":0"));
        r.set(third, word(&[2]), word(&[2]));
        assert!(r.climb.look() && r.rungs().0 == Some((Some(127), IN, Some(true))));
        // it is settled against the claim: the one before it is the newest again
        let mut lost = number(1_797_000_110);
        lost[15] = 1;
        r.set(third, [0; 32], lost);
        assert!(r.climb.look(), "{}", r.lacks());
        assert_eq!(r.rungs().0, Some((Some(123), IN, Some(false))));
        // another one held
        r.rules(second, 1);
        assert!(r.climb.look() && r.rungs().1 == Some((Some(123), IN)));
        // another type counts from now on, and nobody here can read it: what is known stays told, and that this is lacked
        r.rules(second, 77);
        r.plays(77, vec![]);
        assert!(!r.climb.look() && r.lacks() == "games of type 77 are not known here" && r.rungs().0 == Some((Some(123), IN, Some(false))));
        // and the registry lets none of its time count any more: that is told, whatever else is lacked
        let mut rule = word(&77u32.to_be_bytes());
        rule[20..28].copy_from_slice(&1_797_000_102u64.to_be_bytes());
        r.set(REGISTRY, word(&[6]), rule);
        assert!(!r.climb.look() && r.lacks() == "games of type 77 are not known here" && r.rungs().0 == Some((Some(123), IN, Some(true))));
        // a registry of other games says nothing of these
        r.set(REGISTRY, word(&[1]), word(&[0x23; 20]));
        assert!(!r.climb.look() && r.lacks().contains("is not that of the chain's games"));
    }

    /// Nobody moved against the claim itself, and it does not hold: its proof was taken away, the registry struck it off, or lets none
    /// of its time count any more.
    #[test]
    fn a_game_that_does_not_count_any_more_is_told_as_disputed_or_not_at_all() {
        let mut r = Rig::new(Contracts::Games { factory: FACTORY, registry: REGISTRY, every: 0 }, &[]);
        r.rules([0; 20], 621);
        let [first, second] = [123, 126].map(|n| r.plays(621, code(621, r.root(n), &number(n))));
        let is = |r: &mut Rig| {
            let whole = r.climb.look();
            let t = r.told().asserted.unwrap();
            (whole, t.at.unwrap().0, t.disputed.unwrap(), t.more.rsplit(':').next().unwrap().to_string())
        };
        assert_eq!(is(&mut r), (true, 126, false, "0".into()), "{}", r.lacks());
        r.set(second, word(&[7]), proofs(false));
        assert_eq!(is(&mut r), (true, 126, true, "0".into()));
        // (somebody brought another one; and somebody showed the claim to be wrong)
        r.set(second, word(&[7]), proofs(true));
        assert_eq!(is(&mut r), (true, 126, false, "0".into()));
        r.set(second, word(&[5]), word(&[3]));
        assert_eq!(is(&mut r), (true, 126, true, "0".into()));
        // struck off: the one before it is the newest that counts, and it is not taken for one again
        r.set(REGISTRY, rungs::struck(&second), word(&[1]));
        assert_eq!([is(&mut r), is(&mut r)], [(); 2].map(|_| (true, 123, false, "1".into())), "{}", r.lacks());
        // none counts any more that was made until now
        let mut rule = word(&621u32.to_be_bytes());
        rule[20..28].copy_from_slice(&1_797_000_200u64.to_be_bytes());
        r.set(REGISTRY, word(&[6]), rule);
        assert_eq!(is(&mut r), (true, 123, true, "1".into()));
        // that one is struck off as well, and there is no other: it is told as it was, and as disputed
        r.set(REGISTRY, rungs::struck(&first), word(&[1]));
        assert!(is(&mut r) == (false, 123, true, "1".into()) && r.lacks().starts_with("none of the last 8 games"), "{}", r.lacks());
    }

    #[test]
    fn a_claim_that_names_a_time_is_of_the_last_block_up_to_it() {
        // (the made-up chain's blocks are a second apart: with two seconds between them the first guess is wrong, and is mended)
        for every in [1, 2] {
            let mut r = Rig::new(Contracts::Games { factory: FACTORY, registry: REGISTRY, every }, &[]);
            let list = |time: u64, roots: &[(u64, Word)]| [&[1][..], &time.to_be_bytes(), &roots.iter().flat_map(|(c, root)| [number(*c), *root]).collect::<Vec<_>>().concat()].concat();
            let game = |r: &Rig, time: u64, of: &[(u64, Word)]| {
                let l = list(time, of);
                r.plays(9, code(9, keccak256(&l), &l))
            };
            let held = game(&r, 1_797_000_125, &[(10, r.root(125))]);
            r.rules(held, 9);
            game(&r, 1_797_000_126, &[(10, r.root(126)), (130, [7; 32])]);
            // another chain's alone, one of a time that is not there yet, one of a time before the chain's first block
            (game(&r, 1_797_000_126, &[(130, r.root(126))]), game(&r, 1_797_000_200, &[(10, r.root(129))]), game(&r, 1, &[(10, r.root(129))]));
            assert!(r.climb.look(), "{}", r.lacks());
            assert_eq!(r.rungs(), (Some((Some(126), IN, Some(false))), Some((Some(125), None))));
            assert!(r.told().asserted.unwrap().more == ",\"type\":9,\"others\":3");
        }
        // blocks that come several a second have no last one of a time that could be counted
        let mut r = Rig::new(Contracts::Games { factory: FACTORY, registry: REGISTRY, every: 0 }, &[]);
        let l = [&[1][..], &1_797_000_126u64.to_be_bytes(), &number(10), &r.root(126)].concat();
        r.plays(9, code(9, keccak256(&l), &l));
        r.rules([0; 20], 9);
        assert!(!r.climb.look() && r.rungs() == (None, None) && r.lacks().starts_with("a claim that names a time"));
    }

    #[test]
    fn a_claim_that_is_further_back_than_the_chain_remembers_is_held_to_what_was_signed_then() {
        let mut r = Rig::new(Contracts::Games { factory: FACTORY, registry: REGISTRY, every: 0 }, &[]);
        r.rules([0; 20], 621);
        r.plays(621, code(621, r.root(110), &number(110)));
        r.chain.lock().unwrap().newest_only = true;
        // nobody proves the older states, and nothing was heard: the claim is the chain's by its JSON-RPC's word alone
        assert!(!r.climb.look());
        assert_eq!(r.rungs(), (Some((Some(110), None, Some(false))), None));
        assert!(r.lacks().contains("the hash of block 113, which the chain keeps"), "{}", r.lacks());
        // its signature was heard
        r.climb.heads.remember(50);
        r.climb.heads.say(said(110, r.block(110), None));
        assert!(r.climb.look(), "{}", r.lacks());
        assert_eq!(r.rungs().0, Some((Some(110), Some((true, Link::Heard)), Some(false))));
        // another block was signed there: what is claimed is not the chain's
        let mut r = Rig::new(Contracts::Games { factory: FACTORY, registry: REGISTRY, every: 0 }, &[]);
        r.rules([0; 20], 621);
        r.plays(621, code(621, r.root(110), &number(110)));
        r.climb.heads.remember(50);
        r.climb.heads.say(said(110, r.block(111), None));
        assert!(!r.climb.look() && r.rungs().0.is_none() && r.lacks().starts_with("none of the last 8 games"), "{}", r.lacks());
    }

    #[test]
    fn whose_word_the_newest_block_of_ethereum_is_is_told_and_an_older_one_is_not_taken_at_once() {
        let mut r = Rig::new(Contracts::Rollup(ROLLUP), &[]);
        r.asserted();
        // the validators signed the block before the last assertion: what came after it is not looked at
        let signed = r.ethereum.lock().unwrap().blocks[3].1;
        r.climb.ethereum.newest = Some(Box::new(move || Ok(signed)));
        assert!(r.climb.look(), "{}", r.lacks());
        assert_eq!((r.rungs().0.unwrap().0, r.told().ethereum), (Some(110), Some((103, 1_797_000_103))));
        assert!(!r.asked().0.iter().any(|a| a.contains("latest")));
        // they signed one that the JSON-RPC does not have (yet): that is asked for a few times, and then said
        r.climb.ethereum.newest = Some(Box::new(|| Ok([9; 32])));
        assert!(!r.climb.look() && r.lacks().ends_with("it does not have the block") && r.asked().0.len() == 4);
        // an older one than was looked at: not at once, but if that is how it is, it is so
        let older = r.ethereum.lock().unwrap().blocks[2].1;
        r.climb.ethereum.newest = Some(Box::new(move || Ok(older)));
        assert!(!r.climb.look() && r.lacks().ends_with("is older than that of the last look") && r.rungs().0.unwrap().0 == Some(110));
        assert!(!r.climb.look() && r.lacks().contains("the rollup has no assertion"));
        assert!(r.climb.look() && r.rungs().0.unwrap().0 == Some(105), "{}", r.lacks());
        // none was signed that can be told
        r.climb.ethereum.newest = Some(Box::new(|| Err("nobody told of one".into())));
        assert!(!r.climb.look() && r.lacks() == "nobody told of one" && r.rungs().0.unwrap().0 == Some(105));
    }

    #[test]
    fn the_door_and_the_status_tell_each_rung() {
        let mut r = Rig::new(Contracts::Rollup(ROLLUP), &[]);
        let all = r.asserted();
        let heads = r.climb.heads.clone();
        assert_eq!(
            r.climb.ladder.json(&heads),
            "{\"chain\":10,\"ethereum\":null,\"signed\":null,\"asserted\":null,\"confirmed\":null,\"linked_at\":null,\"looked\":null,\"lacks\":null,\"asked\":{\"ethereum\":{\"calls\":0,\"received\":0},\"chain\":{\"calls\":0,\"received\":0}}}"
        );
        assert_eq!(r.climb.ladder.short(), "{\"asserted\":null,\"age_s\":null,\"in_chain\":null,\"disputed\":null,\"confirmed\":null,\"confirmed_age_s\":null,\"looked_s_ago\":null}");
        heads.say(Said { time: 1_797_000_129, heard: 5_000_000_000, ..said(129, r.block(129), None) });
        assert!(r.climb.look());
        let told = r.climb.ladder.json(&heads);
        let v = Val::parse(told.as_bytes()).unwrap().0;
        let is = |of: &str, what: &str| String::from_utf8(v.get(of).unwrap().get(what).unwrap().0.to_vec()).unwrap();
        let of = |rung: &str, some: &[&str]| some.iter().map(|k| is(rung, k)).collect::<Vec<_>>().join(" ");
        assert_eq!(of("ethereum", &["block", "time", "by"]), "104 1797000104 \"word.example\"");
        assert_eq!(of("signed", &["number", "hash", "time", "since", "by", "key_checked"]), format!("129 {} 1797000129 5 \"signature\" null", data(&r.block(129))));
        assert_eq!(of("asserted", &["number", "hash", "time", "by", "assertion", "posted", "posted_block", "in_chain", "link", "disputed", "rivals", "rivals_at_block", "pending"]), format!("125 {} 1797000125 \"word\" {} 1797000104 104 true \"history\" false 0 104 3", data(&r.block(125)), data(&all[3])));
        assert_eq!(of("confirmed", &["number", "hash", "by", "assertion", "posted_block", "in_chain", "link"]), format!("101 {} \"word\" {} 100 null \"assertions\"", data(&r.block(101)), data(&all[0])));
        assert!(told.contains("\"linked_at\":129,") && told.contains("\"lacks\":null,") && is("asked", "chain").starts_with("{\"calls\":3,"), "{told}");
        assert!(is("signed", "age_s").parse::<u64>().unwrap() + 4 == is("asserted", "age_s").parse::<u64>().unwrap());
        let short = r.climb.ladder.short();
        assert!(short.starts_with("{\"asserted\":125,\"age_s\":") && short.contains(",\"in_chain\":true,\"disputed\":false,\"confirmed\":101,") && short.contains(",\"looked_s_ago\":"), "{short}");
        // what the validators signed is told as that
        let l = Ladder::new(10, None);
        l.told.lock().unwrap().clone_from(&r.told());
        let told = l.json(&heads);
        assert!(told.contains("\"by\":\"validators\"}") && told.contains("\"by\":\"proof\",\"assertion\":") && !told.contains("\"by\":\"word\""), "{told}");
    }
}
