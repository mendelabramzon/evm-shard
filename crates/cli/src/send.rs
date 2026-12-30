//! Transactions sent from the door of the node that holds whole contracts (`run --send`): `eth_sendRawTransaction`, and
//! `shard_tx`, which tells what became of one.
//!
//! **It is looked at here first** ([`crate::offer`]): by itself, by the rules of the head, and by its sender's account, proved
//! against the head's state root as any other ([`Calls::sender`]). What is refused has not left this machine. A head that is not
//! of the present -- this node has just begun, or was cut off -- says nothing of the next block: then nothing is taken.
//!
//! **Then it goes out**, whole and at once, to the nodes that this one has sessions with, and to whoever was named with
//! `--send-to` (builders, relays). Of three sessions or more, one or two are kept silent: they are not given it. A node tells its
//! neighbours of each transaction that comes to it, but not the neighbour it came from; so when one that was kept silent tells
//! of this one, it has come round by the network. With each new block it goes to the sessions that have not had it: new ones, and
//! a silent one that has told nothing. No node is given one a second time over one session: some count that against whoever does it.
//! (In a new one it is: what was written to a session that had just ended nobody has read.)
//!
//! **Then it is followed**, on a thread of its own. Its sender's number says whether something of his came into a block; that
//! block is asked for its transactions, which are held to the root in its header, and there it is, with its place -- or the one
//! that used its number instead. A block that the chain leaves again has nothing of it any more, and it is out as before.
//!
//! **"Refused" is said only where it is certain**, for whoever is told so signs another in its place, and pays twice if the first
//! comes into a block all the same: where this one has not left this machine, or everybody to whom it went said no, in words that are
//! known to say that; and where nobody can have it of an earlier time. A number that is used was perhaps used by this very one.
//! Everything else is told as not known (-32007). And what was told so goes to nobody afterwards: not from here, not from another who
//! sent the same before that and waits still, unless it is sent anew.
//!
//! What is given to nodes is public from then on: whoever listens sees it before a block has it. What is given to a builder is as
//! private as he keeps it.
//!
//! The blocks come first here too: what is asked for goes beside what a block asks of a session ([`Crew::aside`]), and what is
//! given is written behind it.

use crate::calls::{laid, Calls};
use crate::chain::Block;
use crate::crew::Crew;
use crate::gloas::{ordered_root, TRANSACTIONS};
use crate::hex::{hex, unhex};
use crate::keep::{address_of, one_object};
use crate::lp::{json_whole, text_of};
use crate::node::refuse;
use crate::offer::{self, Offer, Rules, Wei};
use crate::part::{Address, Word};
use crate::rpc::{self, data, quantity, text, word_of, Answers, Refusal, Request};
use crate::sent::Told;
use crate::sync::Miss;
use crate::{txs, web};
use secp256k1::{Message, Secp256k1, SecretKey};
use shard_base::header::{first_items, Header};
use shard_base::keccak::keccak256;
use shard_base::rlp;
use shard_evm::Acct;
use shard_net::peer::{Lookout, Start};
use shard_net::Peer;
use shard_p2p::ecies::new_key;
use shard_trie::EMPTY_ROOT;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

/// For so many blocks after the one it went out at a transaction is given to whoever has not had it.
const BLOCKS: u64 = 25;
/// One that was kept silent and has told nothing for this long is given it with the next block.
const SILENCE: Duration = Duration::from_secs(4);
/// So many blocks after the one that has it, it is no longer looked whether the chain still stands on that one.
const DEEP: u64 = 32;
/// Where the chain left the last block at which one was known to be out, so many before that are looked at as well.
const TURN: u64 = 8;
/// Blocks remembered on the way back from the head, at the most.
const LINE: usize = 192;
/// Out at the same time at the most: of one sender (a node's pool is sure to keep no more of one), and in all.
const OF_ONE: usize = 16;
const OF_ALL: usize = 64;
/// So many are remembered, and past that those of the last hour; and one that comes into no block is looked for so long.
const MANY: usize = 10_000;
const HOUR: Duration = Duration::from_secs(3600);
/// Callers who wait here for a block at the same time, so that the door has room for others; and how long one waits at the most (ms).
const WAITING: u64 = 8;
const WAIT_MS: u64 = 30_000;
/// Places among those that wait for the network ([`Calls::place`]) that only whoever sends may take: calls do not keep him waiting.
const SENDING: u64 = 4;
/// Where a block has just used the number of one that went from here, so long is waited for which one it was. (The tests ask made-up
/// nodes meanwhile, on a machine that may be busy.)
const SOON: Duration = Duration::from_secs(if cfg!(test) { 5 } else { 1 });
/// By a head that is so many seconds old nothing is judged that is to come into the next block.
const OLD: u64 = 120;
/// How long a builder's answer is waited for, and how long it may be; and how many of them are waited for at the same time, each
/// on a thread of its own (a process may have only so many).
const ANSWER: (Duration, usize) = (Duration::from_secs(10), 1 << 20);
const AT_ONCE: usize = 8;
/// What is asked of the network at a new block has so long; what could not be found out is looked for again after that.
const PASS: Duration = Duration::from_secs(9);
const AGAIN: Duration = Duration::from_secs(1);
/// Who says one of these of a transaction goes by another block than this node, whose newest one has just proved that it is not so. And
/// that may be one which has this very transaction, sent another way: Nethermind looks at the money before the number, revm at the price.
const BY_ANOTHER_BLOCK: [&str; 2] = ["insufficient funds", "less than block base fee"];
/// Bytes of blocks' bodies that are kept while one head is looked at, at the most.
const BODIES: usize = 32 << 20;

/// Refused where the head is not of the present: what is told by it of the next block is not so.
fn fresh(head: &Block) -> Result<(), Refusal> {
    match (shard_base::now_ns() / 1_000_000_000).checked_sub(head.time) {
        Some(old) if old > OLD => refuse(-32002, format!("the newest block here, {}, is {old} s old: ask again when this node has come to the present", head.number)),
        _ => Ok(()),
    }
}

/// Of so many sessions, how many are kept silent.
fn silent(sessions: usize) -> usize {
    match sessions {
        0..=2 => 0,
        3 | 4 => 1,
        _ => 2,
    }
}

/// Whom a transaction goes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum To {
    /// The node at this address (the same one when it is dialled again).
    Node(SocketAddr),
    /// One of those named with `--send-to`.
    Named(usize),
}

/// What came of giving it to one.
#[derive(Clone, Debug, PartialEq)]
enum Is {
    /// Not given to it, to hear whether it comes to have it from others.
    Silent,
    Going,
    /// Written to the node, or the builder says that he takes it: so many ms after it went out.
    Took(f64),
    /// It did not come to that: the session ended before.
    Lost,
    /// The builder's no.
    Refused(String),
    /// No answer of his, or none that says whether he takes it.
    Unsure(String),
}

/// One who was given a transaction, or told of it.
#[derive(Clone, Debug)]
struct Place {
    to: To,
    /// As it may be shown, and as a node names itself.
    name: String,
    client: Option<String>,
    is: Is,
    /// The session over which it was given it ([`crate::crew::Seen::id`]).
    session: u64,
    /// Whether it was given it once and did not say what came of that; or was, over a session that has ended since. What it says of it
    /// another time is not said of that one.
    doubt: bool,
    /// When the node told of it: so many ms after it went out.
    told: Option<f64>,
}

impl Place {
    /// Whether it has it, or is just being given it.
    fn has(&self) -> bool {
        matches!(self.is, Is::Took(_) | Is::Going) || self.told.is_some()
    }

    /// Whether nothing is left to be done for the node, with which this is the session now: it told of it, or was given it over this one.
    fn had(&self, session: u64) -> bool {
        self.told.is_some() || self.has() && self.session == session
    }

    /// It is given it over this session. (What went over another may have come to nobody, or to it all the same.)
    fn given(&mut self, session: u64) {
        self.doubt |= self.session != session && matches!(self.is, Is::Took(_) | Is::Going);
        (self.is, self.session) = (Is::Going, session);
    }

    /// Whether it may have it, for all that is known here.
    fn may_have(&self) -> bool {
        self.has() || self.doubt
    }
}

/// Not known whether somebody has it. (What was said stands apart: programs look for words in an error's message, and sign another
/// where they find "nonce too low" or its like. That one is not said there either: [`txs::quiet`].)
fn not_known(hash: &Word, said: &str) -> Refusal {
    let why = format!("it may have been taken all the same: shard_tx tells when a block has {}", data(hash));
    Refusal { code: -32007, why, data: Some(format!("{{\"hash\":{},\"said\":{}}}", data(hash), text(&txs::quiet(said)))) }
}

/// Where a transaction is, as far as it is known.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Where {
    /// In no block.
    Out,
    In { block: u64, hash: Word, index: usize },
    /// Something else used its number, in this block or before it: another transaction, if one was found.
    Passed { block: u64, hash: Word, by: Option<Word> },
}

/// What it takes to give one to somebody, and to look at it again.
struct Goods {
    raw: Vec<u8>,
    offer: Offer,
    /// How many of its sender's numbers it uses: one, and one more for each authorization that he gave it himself (EIP-7702), if its number is
    /// the next as it runs. And whether it brings any of his at all.
    uses: u64,
    lets: bool,
}

impl Goods {
    fn new(raw: Vec<u8>, offer: Offer, chain: u64) -> Goods {
        let (mut uses, mut lets) = (1, false);
        for x in txs::authorizations(&raw, chain) {
            if x.by() == Some(offer.tx.from) {
                lets = true;
                uses += (offer.tx.nonce.checked_add(uses) == Some(x.number)) as u64;
            }
        }
        Goods { raw, offer, uses, lets }
    }
}

/// Told to whoever sent one before the same was refused, and waited until after that.
const LATELY: &str = "it was refused a moment ago where it was sent, for another who sent the same: ask again";

/// Why it is not known whether somebody has one that nobody took this time.
const BEFORE: &str = "it went out before";

/// Of one that is not on its way, and may be in a moment.
const SENDS: &str = "it is being sent at this moment, and has not gone out yet: whether it will is not known: ask again";

/// Why one is given to nobody any more that had come to its end before another used its number.
const ENDED: &str = "it had come to its end before: it is given to nobody any more, and whoever has it may keep it";

/// Why one is given to nobody any more that was told as refused.
const REFUSED: &str = "it was refused when it was sent again: it is given to nobody any more";

/// A transaction that went out from here.
struct Sent {
    from: Address,
    nonce: u64,
    /// When it went (nanoseconds since 1970), and by the clock that is never set.
    at: u64,
    t0: Instant,
    /// So many ms after it went somebody had it.
    took: Option<f64>,
    /// The head it went out at, by its number; and the last at which it was given to those who had not had it.
    since: u64,
    gave: Word,
    /// The newest head at which its number was still to be used.
    clear: (u64, Word),
    places: Vec<Place>,
    is: Where,
    /// So many ms after it went it was found in a block.
    found: Option<f64>,
    /// None: nothing is done for it any more, and what is known of it stays as it is.
    goods: Option<Arc<Goods>>,
    /// It is given to nobody any more: too many blocks came without it, or the rules are such by now that none can have it.
    over: bool,
    /// It was told as refused for certain, or as not gone. Whoever hears that signs another in its place: so from here it goes to nobody
    /// any more, whatever block the chain leaves, before it is sent anew.
    refused: bool,
    /// Why it is given to nobody: for good, or at this block.
    why: Option<String>,
    /// Another with the same number is out, and is to come in its place ([`Book::tidy`]).
    by: Option<Word>,
    /// What it took the place of, until somebody has it: itself as it went out an earlier time.
    before: Option<Box<Sent>>,
    /// Somebody may have it of an earlier time that it went out; or a block had it that the chain left.
    once: bool,
}

impl Sent {
    /// Whether it is on its way still, as far as anybody can tell.
    fn counts(&self) -> bool {
        self.goes() && self.by.is_none()
    }

    /// Whether it is out, and nothing but another of its number keeps it from being given to whoever comes.
    fn goes(&self) -> bool {
        self.is == Where::Out && self.goods.is_some() && !self.over
    }

    /// Whether somebody may have it, of whatever time that it went out.
    fn may_have(&self) -> bool {
        self.once || self.took.is_some() || self.places.iter().any(Place::may_have)
    }

    /// Whether it may come into a block yet: somebody may have it, or it is out and is given to whoever comes.
    fn may_come(&self) -> bool {
        self.may_have() || self.goes()
    }

    /// Whether nodes may hold its number by it, whether it counts here or not.
    fn may_stay(&self) -> bool {
        self.is == Where::Out && self.goods.is_some() && self.may_come()
    }

    /// It is told as refused for certain, or as not gone.
    fn refuse(&mut self) {
        (self.refused, self.over) = (true, true);
        self.why = self.why.take().filter(|w| w != ENDED).or_else(|| Some(REFUSED.to_string()));
    }

    /// The chain has left the block that had it, or that had another of its number: it is out again at this head. (Whether it was in one.)
    fn left(&mut self, block: u64, head: u64) -> bool {
        let was_in = matches!(self.is, Where::In { .. });
        if was_in {
            // (whoever had that block has it: so its going out is not taken back any more. And that so many had come without it says nothing any more)
            (self.once, self.before, self.over) = (true, None, false);
        }
        // (one that had come to its end before another passed it stays there: whoever sent the other had been told so)
        self.over |= self.refused;
        self.why = self.over.then(|| if self.refused { REFUSED } else { ENDED }.to_string());
        // (the block before it may have been left as well: it is looked at from further back)
        (self.is, self.found, self.since, self.clear) = (Where::Out, None, head, (block.saturating_sub(1), [0; 32]));
        was_in
    }

    /// Why it does not come into a block, as far as that is known.
    fn why(&self) -> Option<String> {
        match self.by.filter(|_| self.is == Where::Out && !self.refused) {
            Some(h) => Some(format!("0x{} is out with the same number, and is to come in its place", hex(&h))),
            None => self.why.clone(),
        }
    }

    fn after(&self, t: Instant) -> f64 {
        t.saturating_duration_since(self.t0).as_secs_f64() * 1e3
    }

    fn had(&self, to: To, session: u64) -> bool {
        self.places.iter().any(|p| p.to == to && p.had(session))
    }

    /// The place of one, made if there is none.
    fn place(&mut self, to: To, name: impl FnOnce() -> String) -> &mut Place {
        let i = self.places.iter().position(|p| p.to == to).unwrap_or_else(|| {
            self.places.push(Place { to, name: name(), client: None, is: Is::Lost, session: 0, doubt: false, told: None });
            self.places.len() - 1
        });
        &mut self.places[i]
    }

    /// What the nodes told of it, written down. (One that comes to tell of it before it was given it has it from the network.)
    fn hear(&mut self, told: Vec<(SocketAddr, Instant)>) {
        for (by, t) in told {
            let (ms, new) = (self.after(t), self.places.iter().all(|p| p.to != To::Node(by)));
            let p = self.place(To::Node(by), || by.to_string());
            if new {
                p.is = Is::Silent;
            }
            p.told.get_or_insert(ms);
        }
    }

    /// How long after it went out one told of it that did not have it from here.
    fn spread(&self) -> Option<f64> {
        let round = |p: &Place| p.told.filter(|t| !matches!(p.is, Is::Took(ms) if ms <= *t));
        self.places.iter().filter_map(round).min_by(f64::total_cmp)
    }

    /// The block after which it can have come into one.
    fn clear(&self, line: &Line) -> u64 {
        if line.has(self.clear.0, &self.clear.1) == Some(false) { self.clear.0.saturating_sub(TURN) } else { self.clear.0 }
    }

    /// The oldest block that has to be on the line to say where it is.
    fn needs(&self, line: &Line) -> u64 {
        match self.is {
            Where::Out => self.clear(line) + 1,
            Where::In { block, .. } | Where::Passed { block, .. } => block + 1,
        }
    }
}

/// The transactions that went from here.
#[derive(Default)]
struct Book {
    /// As far as they are remembered, by their hashes.
    all: HashMap<Word, Sent>,
    /// The head by which they were looked at last, by its time, number and hash: none of them is said to be in a block that the chain had left by then.
    seen: (u64, u64, Word),
    /// Those that are being sent at this moment, by how many callers: they may go out yet.
    sends: HashMap<Word, u32>,
    /// Those that were refused, whether they had gone out or not.
    told: Told,
}

impl Book {
    /// Whether they were looked at by this head, or by one after it: a later one with a higher number. (Where the chain leaves blocks the next may have
    /// the same number, and one with a higher number may be older than what was left: by such a one they were not looked at.)
    fn at(&self, head: &Block) -> bool {
        self.seen.2 == head.hash || self.seen.0 > head.time && self.seen.1 > head.number
    }

    /// Those that are followed still.
    fn followed(&self) -> impl Iterator<Item = (&Word, &Sent)> {
        self.all.iter().filter(|(_, s)| s.goods.is_some())
    }

    fn counted(&self) -> usize {
        self.all.values().filter(|s| s.counts()).count()
    }

    /// Whether nothing is left to be done for one: a block has it (also one that went another way, if it used the number of one that
    /// went from here), or it is on its way and somebody has it.
    fn there(&self, hash: &Word) -> bool {
        let is = |s: &Sent| matches!(s.is, Where::In { .. }) || s.counts() && s.took.is_some();
        self.all.get(hash).is_some_and(is) || self.all.values().any(|s| matches!(s.is, Where::Passed { by: Some(b), .. } if b == *hash))
    }

    /// Whether one is on its way still, as it went out then: no block has come that has it, not too many without it, and it was not refused.
    fn wants(&self, (hash, at): &(Word, u64)) -> bool {
        self.all.get(hash).is_some_and(|s| s.at == *at && s.counts())
    }

    /// Whether it is on its way, or may be in a moment: somebody is sending it, for the first time or anew.
    fn goes(&self, hash: &Word) -> bool {
        self.all.get(hash).is_some_and(Sent::counts) || self.sends.contains_key(hash)
    }

    /// Whether one that went from here with this number is still being looked for in the blocks up to this head.
    fn looks_for(&self, from: &Address, nonce: u64, head: &Block) -> bool {
        self.followed().any(|(_, s)| s.from == *from && s.nonce == nonce && (s.is == Where::Out || !self.at(head)))
    }

    /// Those of one sender that are on their way, from this number on, the lowest first.
    fn of(&self, a: &Address, from: u64) -> Vec<(u64, Word)> {
        let mut all: Vec<(u64, Word)> = self.all.iter().filter(|(_, s)| s.from == *a && s.nonce >= from && s.counts()).map(|(h, s)| (s.nonce, *h)).collect();
        all.sort_unstable();
        all
    }

    /// The first number of a sender's that no block has used, where the head says `next`. (One that went from here with a later number may be known to be
    /// in a block, or to be passed by another: that is a block after that head, or the number would not be free there: [`Out::free`].)
    fn unused(&self, a: &Address, next: u64) -> u64 {
        let after = |s: &Sent| match (s.is, &s.goods) {
            (Where::In { .. }, Some(g)) => Some(s.nonce.saturating_add(g.uses)),
            (Where::Passed { .. }, Some(_)) => Some(s.nonce.saturating_add(1)),
            _ => None,
        };
        self.all.values().filter(|s| s.from == *a && s.nonce >= next).filter_map(after).max().unwrap_or(next)
    }

    /// The number of a sender's next transaction, where the head says `next`: those that went from here come before it, one after
    /// the other, each with as many numbers as it uses.
    fn next(&self, a: &Address, next: u64) -> u64 {
        let next = self.unused(a, next);
        let uses = |h: &Word| self.all[h].goods.as_ref().map_or(1, |g| g.uses);
        self.of(a, next).iter().fold(next, |n, x| if x.0 == n { n.saturating_add(uses(&x.1)) } else { n })
    }

    /// Of several with one number a block can have one, and the nodes keep the one that pays the most. So of those that are given to
    /// whoever comes that one counts, and stands in the place of the others: for as long as it is among them. (To be called after whatever
    /// changes who is.)
    fn tidy(&mut self) {
        let mut first: HashMap<(Address, u64), ((u128, u128, u64), Word)> = HashMap::new();
        for (h, s) in self.all.iter().filter(|(_, s)| s.goes()) {
            let pays = s.goods.as_ref().map_or((0, 0), |g| (g.offer.tx.max_fee, g.offer.tx.tip));
            let it = ((pays.0, pays.1, s.at), *h);
            let best = first.entry((s.from, s.nonce)).or_insert(it);
            *best = it.max(*best);
        }
        for (h, s) in self.all.iter_mut().filter(|(_, s)| s.goods.is_some()) {
            s.by = first.get(&(s.from, s.nonce)).map(|x| x.1).filter(|x| x != h);
        }
    }

    /// What the nodes told of those with this number, written down.
    fn hear(&mut self, looked: &Lookout, from: &Address, nonce: u64) {
        for (h, s) in self.all.iter_mut().filter(|(_, s)| s.goods.is_some() && s.from == *from && s.nonce == nonce) {
            s.hear(looked.told(h));
        }
    }

    /// It is told as refused for certain, or as not gone.
    fn refuse(&mut self, hash: &Word) {
        self.told.now(hash);
        if let Some(s) = self.all.get_mut(hash) {
            s.refuse();
        }
        self.tidy();
    }

    /// A block that the chain has left has nothing in it any more: each that was found in one, or passed by one, is out again, if that block is `gone`.
    /// (How many were in one, and how many had been passed by one.)
    fn left(&mut self, head: u64, gone: impl Fn(&Sent, u64, &Word) -> bool) -> (u64, u64) {
        let mut n = (0, 0);
        for s in self.all.values_mut().filter(|s| s.goods.is_some()) {
            let (Where::In { block, hash, .. } | Where::Passed { block, hash, .. }) = s.is else { continue };
            if gone(s, block, &hash) {
                *(if s.left(block, head) { &mut n.0 } else { &mut n.1 }) += 1;
            }
        }
        self.tidy();
        n
    }

    /// The other transaction that is known to have used this number of its sender's.
    fn used_by(&self, hash: &Word, from: &Address, nonce: u64, head: &Block) -> Option<Word> {
        let another = |(h, s): (&Word, &Sent)| match s.is {
            _ if s.from != *from || s.nonce != nonce => None,
            // (the block that is named there may be one that the chain has left)
            _ if s.goods.is_some() && !self.at(head) => None,
            Where::In { .. } => Some(*h),
            Where::Passed { by, .. } => by,
            Where::Out => None,
        };
        self.all.iter().filter_map(another).find(|h| h != hash)
    }

    /// The others with this number that nodes may have, whether they count here or not, the one that pays the most first. (Not one that nobody had,
    /// and that nobody is given any more.)
    fn rivals(&self, hash: &Word, from: &Address, nonce: u64) -> Vec<Word> {
        let others = self.all.iter().filter(|(h, s)| *h != hash && s.from == *from && s.nonce == nonce && s.may_stay());
        let mut all: Vec<_> = others.map(|(h, s)| (s.goods.as_ref().map(|g| g.offer.tx.max_fee), *h)).collect();
        all.sort_unstable_by(|a, b| b.cmp(a));
        all.into_iter().map(|x| x.1).collect()
    }

    /// The numbers of a sender's, from this one on, that nodes may hold a transaction of.
    fn numbers(&self, from: &Address, next: u64) -> BTreeSet<u64> {
        self.all.values().filter(|s| s.from == *from && s.nonce >= next && s.may_stay()).map(|s| s.nonce).collect()
    }

    /// Another one with this number, for whoever is refused: the one that used it, or one that is out and may come into a block yet. If that was for the
    /// same payment, one with a later number would pay twice.
    fn beside(&self, hash: &Word, from: &Address, nonce: u64, next: u64, head: &Block) -> Option<(&'static str, Word)> {
        match nonce < self.unused(from, next) {
            true => self.used_by(hash, from, nonce, head).map(|h| ("used_by", h)),
            false => self.rivals(hash, from, nonce).first().map(|h| ("out", *h)),
        }
    }

    /// By which block a number is used that is used by the blocks looked at: he is judged by the head, and it may have been one after it. (Found by a review:
    /// whoever has to ask somebody else whether it was by his goes by this one, and at an earlier one there is no receipt of it yet: he would pay again.)
    fn by(&self, head: &Block) -> u64 {
        head.number.max(self.seen.1)
    }

    /// The refusal of one whose number is used already. That is certain only where another transaction is known to have used it. Else it
    /// may have been this very one: it may have gone another way, or from here before this process began, or so long ago that it is
    /// remembered no more.
    fn used(&self, hash: &Word, from: &Address, nonce: u64, next: u64, head: &Block) -> Refusal {
        if self.used_by(hash, from, nonce, head).is_some() {
            return (-32000, format!("nonce too low: next nonce {next}, tx nonce {nonce}")).into();
        }
        // (in no words that programs know. A node that stands still has no receipt however long it is asked: so by its own newest block)
        (-32007, format!("its number, {nonce}, is used, and whether by this very one is not known here: a node that has receipts tells, by that of {}, or by still having none a minute after it came to block {}", data(hash), self.by(head))).into()
    }

    /// It goes out at this head, if nothing speaks against it: when ([`Sent::at`]), and whether it does so now, or is out already. `came`:
    /// when it came to the door.
    fn enter(&mut self, hash: Word, goods: Goods, head: &Block, rules: &Rules, who: &Acct, came: Instant) -> Result<(u64, bool), Refusal> {
        self.tidy();
        let got = self.enters(hash, goods, head, rules, who, came);
        match got {
            Err(Refusal { code: -32000, .. }) => self.refuse(&hash),
            _ => self.tidy(),
        }
        got
    }

    fn enters(&mut self, hash: Word, goods: Goods, head: &Block, rules: &Rules, who: &Acct, came: Instant) -> Result<(u64, bool), Refusal> {
        let (o, from, nonce) = (&goods.offer, goods.offer.tx.from, goods.offer.tx.nonce);
        // (looked at first: whatever else speaks against it, a block may have it. That may be one after the head that he is judged by)
        let unused = self.unused(&from, who.nonce);
        if nonce < unused {
            return Err(self.used(&hash, &from, nonce, unused, head));
        }
        // what speaks against it now is no word on what came of it when it went from here before; nor on what will, if it is out still
        let may_come = self.all.get(&hash).is_some_and(Sent::may_come);
        let no = |why: String| if may_come { not_known(&hash, &why) } else { (-32000, why).into() };
        o.fits(rules).map_err(no)?;
        let mine = self.of(&from, who.nonce);
        let too_much = (u128::MAX, u128::MAX);
        let cost = |h: &Word| self.all[h].goods.as_ref().and_then(|g| g.offer.cost()).unwrap_or(too_much);
        let spent = mine.iter().filter(|x| x.0 != nonce).try_fold((0, 0), |all, x| offer::sum(all, cost(&x.1))).unwrap_or(too_much);
        o.payable(rules, who, self.next(&from, who.nonce), spent).map_err(no)?;
        // (it is out, and nobody has it yet: whoever sent it first waits still, or it is tried again)
        if let Some(s) = self.all.get(&hash).filter(|s| s.counts()) {
            return Ok((s.at, false));
        }
        // the one whose place it takes: the nodes keep that one if this pays too little more. (Of several one node may have this and another that)
        let rivals = self.rivals(&hash, &from, nonce);
        for old in rivals.iter().filter_map(|h| self.all[h].goods.as_ref()) {
            o.outbids(&old.offer.tx).map_err(no)?;
        }
        // (Geth takes none that brings an authorization of somebody's of whom it has two already, the one whose place it takes among them)
        let theirs = if goods.lets { self.numbers(&from, who.nonce).len() } else { 0 };
        if theirs > 1 {
            return refuse(-32010, format!("authority already reserved: it brings an authorization of its own sender's, of whom nodes may have {theirs} that are in no block yet: ask again when all but one are"));
        }
        // (an account that has taken on code, or does so by one that is out, can lose its money at any moment: the nodes keep one of its at a time, and
        // take another in its place)
        let lets = |h: &Word| self.all[h].goods.as_ref().is_some_and(|g| g.lets);
        if !may_come && rivals.is_empty() && !mine.is_empty() && (who.has_code() || mine.iter().any(|x| lets(&x.1))) {
            return refuse(-32010, "in-flight transaction limit reached for delegated accounts: one of this sender's went from here and is in no block yet: ask again when it is");
        }
        // (in the place of another: no more are out than before)
        if mine.iter().all(|x| x.0 != nonce) {
            if mine.len() >= OF_ONE {
                return refuse(-32010, format!("account limit exceeded: {OF_ONE} of this sender's went from here and are in no block yet: ask again when one is"));
            }
            if self.counted() >= OF_ALL {
                return refuse(-32010, format!("{OF_ALL} transactions went from here and are in no block yet: ask again when one is"));
            }
        }
        // another who sent the same was told that it is refused since this one came here: he may have signed another by now
        if self.told.since(&hash, came) {
            return refuse(-32010, LATELY);
        }
        // (one that nothing is done for any more is not put back: nobody would look for it in the blocks)
        let old = self.all.remove(&hash);
        let once = old.as_ref().is_some_and(Sent::may_have);
        let (at, before) = (shard_base::now_ns(), old.filter(|b| b.goods.is_some()).map(|b| Box::new(Sent { before: None, ..b })));
        let s = Sent {
            from,
            nonce,
            at,
            t0: Instant::now(),
            took: None,
            since: head.number,
            gave: head.hash,
            clear: (head.number, head.hash),
            places: Vec::new(),
            is: Where::Out,
            found: None,
            goods: Some(Arc::new(goods)),
            over: false,
            refused: false,
            why: None,
            by: None,
            before,
            once,
        };
        self.all.insert(hash, s);
        Ok((at, true))
    }

    /// Nobody took it: it is as if it had not gone. (But the blocks since were looked at for it alone: they have not what it was before either.)
    fn undo(&mut self, hash: &Word) {
        let Some(s) = self.all.remove(hash) else { return };
        if let Some(b) = s.before {
            self.all.insert(*hash, Sent { clear: s.clear, ..*b });
        }
        self.tidy();
    }
}

/// What went from here, shared with the threads that give it to somebody and say when they have.
#[derive(Default)]
struct Out {
    book: Mutex<Book>,
    /// Something became of one of them: whoever waits for it looks.
    news: Condvar,
    /// On their way now; and since the start: taken by somebody, refused, found in a block, and passed by another.
    out: AtomicU64,
    taken: AtomicU64,
    refused: AtomicU64,
    in_blocks: AtomicU64,
    passed: AtomicU64,
}

/// One that somebody is sending: until it is known what comes of that, nobody is told that it has not gone. (Whoever sent it may be told
/// nothing: programs wait for some seconds, and it goes out though they have gone.)
struct Sends<'a>(&'a Out, Word);

impl Sends<'_> {
    fn new(out: &Out, hash: Word) -> Sends<'_> {
        *out.book.lock().unwrap().sends.entry(hash).or_default() += 1;
        Sends(out, hash)
    }
}

impl Drop for Sends<'_> {
    fn drop(&mut self) {
        let mut g = self.0.book.lock().unwrap();
        let left = g.sends.get_mut(&self.1).map_or(0, |n| { *n -= 1; *n });
        if left == 0 {
            g.sends.remove(&self.1);
        }
        drop(g);
        self.0.news.notify_all();
    }
}

impl Out {
    /// Those that were found in a block that the chain has left, or passed by one, are out again ([`Book::left`]).
    fn left(&self, g: &mut Book, head: u64, gone: impl Fn(&Sent, u64, &Word) -> bool) {
        let (found, passed) = g.left(head, gone);
        self.in_blocks.fetch_sub(found, Relaxed);
        self.passed.fetch_sub(passed, Relaxed);
        self.out.store(g.counted() as u64, Relaxed);
    }

    /// Where a head says that a number is still to be used, no block of its chain has one with that number. The thread that follows them comes to that head
    /// a moment later than whoever asks at the door, and until then he would be told the number of one that a block had which the chain has left.
    fn free(&self, g: &mut Book, from: &Address, next: u64, head: &Block) {
        if !g.at(head) {
            self.left(g, head.number, |s, _, _| s.from == *from && s.nonce >= next);
        }
    }

    /// What came of giving one to somebody over this session, which went out at that time.
    fn said(&self, (hash, at): &(Word, u64), (to, session): (To, u64), is: Is) {
        if let Some(s) = self.book.lock().unwrap().all.get_mut(hash) {
            let (ms, took) = (s.after(Instant::now()), matches!(is, Is::Took(_)));
            // (it went out again since, and he was asked anew: what he says against the earlier time is not said of this one)
            if s.at != *at && !took {
                s.once |= matches!(is, Is::Unsure(_));
                return;
            }
            if took && s.took.is_none() {
                (s.took, s.before) = (Some(ms), None);
                self.taken.fetch_add(1, Relaxed);
            }
            // (one that has no such place was refused by all meanwhile, and went out again since)
            if let Some(p) = s.places.iter_mut().find(|p| p.to == to) {
                if p.session == session {
                    p.doubt |= matches!(is, Is::Unsure(_));
                    p.is = if took { Is::Took(ms) } else { is };
                } else {
                    // (it is given it anew over another session by now)
                    p.doubt |= took;
                }
            }
        }
        self.news.notify_all();
    }

    /// It is in a block, or its number was used: `looked` blocks were looked at for it. (Any other with its number is found so in the same look,
    /// and does not count until then.)
    fn found(&self, hash: &Word, is: Where, looked: usize) {
        let mut g = self.book.lock().unwrap();
        if let Some(s) = g.all.get_mut(hash) {
            let ms = s.after(Instant::now());
            s.is = is;
            let what = match is {
                Where::Out => return,
                Where::In { block, index, .. } => {
                    (s.found, s.why) = (Some(ms), None);
                    self.in_blocks.fetch_add(1, Relaxed);
                    format!("in block {block} at place {index}")
                }
                Where::Passed { by, .. } => {
                    self.passed.fetch_add(1, Relaxed);
                    let why = match by {
                        Some(h) => format!("its sender's number {} was used by 0x{}", s.nonce, hex(&h)),
                        None if looked >= LINE => format!("its sender's number {} is used, and by no transaction of the last {looked} blocks. Older ones were not looked at, and it may be in one of them itself: its receipt tells", s.nonce),
                        None => format!("its sender's number {} is used, and by no transaction of the {looked} blocks looked at (an authorization uses one too, and a contract that the account's own code makes)", s.nonce),
                    };
                    s.why = Some(why.clone());
                    why
                }
            };
            println!("sending: 0x{} (0x{}, number {}): {what}, {:.1} s after it went out", hex(hash), hex(&s.from), s.nonce, ms / 1e3);
        }
        self.out.store(g.counted() as u64, Relaxed);
        drop(g);
        self.news.notify_all();
    }
}

/// Transactions on their way to one: whatever comes of it is written down, also if the session ends before it comes to it.
struct Hand {
    out: Arc<Out>,
    /// Which, and when each went out ([`Sent::at`]).
    of: Vec<(Word, u64)>,
    /// To whom, and over which session.
    to: (To, u64),
    is: Is,
}

impl Hand {
    fn of(out: &Arc<Out>, of: Vec<(Word, u64)>, to: To, session: u64) -> Hand {
        Hand { out: out.clone(), of, to: (to, session), is: Is::Lost }
    }

    fn says(&mut self, is: Is) {
        self.is = is;
    }

    /// Whether any of them is on its way still.
    fn wants(&self) -> bool {
        let g = self.out.book.lock().unwrap();
        self.of.iter().any(|x| g.wants(x))
    }

    /// Those that are on their way still. The others have come to their end while they waited here: nobody is given them.
    fn wanted(&mut self) -> &[(Word, u64)] {
        let ended;
        (self.of, ended) = {
            let g = self.out.book.lock().unwrap();
            std::mem::take(&mut self.of).into_iter().partition(|x| g.wants(x))
        };
        drop(Hand::of(&self.out, ended, self.to.0, self.to.1));
        &self.of
    }
}

impl Drop for Hand {
    fn drop(&mut self) {
        self.of.iter().for_each(|x| self.out.said(x, self.to, self.is.clone()));
    }
}

/// A block of the chain that the head stands on.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Link {
    number: u64,
    hash: Word,
    parent: Word,
    /// The root of its transactions.
    txs: Word,
}

fn link(raw: &[u8]) -> Option<Link> {
    let h = Header::read(raw)?;
    Some(Link { number: h.number()?, hash: h.hash(), parent: h.parent(), txs: h.word(4)? })
}

/// The chain that the head stands on, as far as one look at it leaves it to the next.
#[derive(Default)]
struct Line {
    /// The oldest block first, as far back as somebody needed it.
    blocks: VecDeque<Link>,
    /// Blocks with nothing of a sender's under a number, while it is not known yet who used that: not to be looked through again.
    without: HashMap<(Address, u64), HashSet<Word>>,
}

impl Line {
    /// Whether the chain has this block. None: it goes back further than is known here.
    fn has(&self, number: u64, hash: &Word) -> Option<bool> {
        let first = self.blocks.front()?;
        if number + 1 == first.number {
            return Some(first.parent == *hash);
        }
        let i = number.checked_sub(first.number)?;
        Some(self.blocks.get(i as usize).is_some_and(|l| l.hash == *hash))
    }
}

/// The body of a block without transactions.
const NO_BODY: &[u8] = &[0xc1, 0xc0];

/// A block's transactions by its body (`[transactions, uncles, withdrawals]`), each as its hash is taken of it. None: it does not
/// read, or has more than a block can have. (They lie in the body and are not copied: sixteen megabytes of one byte each, which
/// anybody can send for a body, would be nine hundred.)
fn transactions(body: &[u8]) -> Option<Vec<&[u8]>> {
    let (b, _) = rlp::item(body)?;
    let list = rlp::take(&mut b.list.then_some(b.body)?)?;
    let (mut rest, mut out) = (list.list.then_some(list.body)?, Vec::new());
    while !rest.is_empty() {
        let t = rlp::take(&mut rest)?;
        out.push(if t.list { t.raw } else { t.body });
        (out.len() <= TRANSACTIONS).then_some(())?;
    }
    Some(out)
}

/// Who asks, as builders want it said (`X-Flashbots-Signature`): the hash of the body in hex, signed as a message is (EIP-191).
/// BuilderNet takes nothing without it, and Quasar likes to see the same key again. It is made when the node begins, and nobody's.
fn signature(key: &SecretKey, body: &str) -> String {
    let said = format!("0x{}", hex(&keccak256(body.as_bytes())));
    let digest = keccak256(format!("\x19Ethereum Signed Message:\n{}{said}", said.len()).as_bytes());
    let (id, sig) = Secp256k1::signing_only().sign_ecdsa_recoverable(&Message::from_digest(digest), key).serialize_compact();
    format!("0x{}:0x{}{:02x}", hex(&address_of(key)), hex(&sig), 27 + id.to_i32())
}

/// A builder is asked to take it, if it is `wanted` still when he is reached (that may take seconds). What he says to that; None: he was not
/// given it.
fn offered(url: &str, line: &mut web::InTurn, raw: &[u8], key: &SecretKey, wanted: &dyn Fn() -> bool) -> Option<Is> {
    let body = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_sendRawTransaction\",\"params\":[{}]}}", data(raw));
    let (who, until) = (format!("x-flashbots-signature: {}\r\n", signature(key, &body)), Instant::now() + ANSWER.0);
    let left = || until.saturating_duration_since(Instant::now());
    let ask = |line: &mut web::InTurn| {
        let reached = line.ready(left());
        wanted().then(|| {
            let answer = reached.and_then(|()| line.post(&body, &who, left(), ANSWER.1));
            answer.map(|a| verdict(url, a.status, a.body.trim())).map_err(Is::Unsure)
        })
    };
    let stood = line.stands();
    Some(match ask(line)? {
        // the connection was there from the one before, and it may have ended with that: so it goes once more, over a new one. Whether
        // he read it the first time nobody knows: a no is not certain then
        Err(first) if stood && left() > Duration::from_millis(200) => match ask(line) {
            None => first,
            Some(Ok(Is::Refused(why))) => Is::Unsure(why),
            Some(Ok(is) | Err(is)) => is,
        },
        Ok(is) | Err(is) => is,
    })
}

/// What a builder's answer says. (They answer nearly as a JSON-RPC does: Titan and Quasar tell no version and an `error` of null
/// beside the result, and BuilderNet's no has HTTP 400 or 403.) A no that comes as an answer is one only in words that are known to say
/// it ([`txs::REFUSALS`]): with the same code others tell that they broke, or did not reach whom they pass it on to.
fn verdict(url: &str, status: u16, body: &str) -> Is {
    let whole = json_whole(body) && one_object(body);
    let part = |k: &str| whole.then(|| rpc::member(body, k)).flatten();
    let (error, result) = (part("error").filter(|e| *e != "null"), part("result"));
    if error.is_none() && status == 200 && result.is_some() {
        return Is::Took(0.0);
    }
    let said = error.map(|e| text_of(rpc::member(e, "message").unwrap_or(e)));
    let why = said.as_ref().map_or_else(|| format!("HTTP {status}: {}", web::words(url, body, 200)), |w| web::words(url, w, 300));
    // (some say it in plain words, with the status of a no)
    let refuses = (400..500).contains(&status);
    let (low, all) = (txs::words_of(&said.unwrap_or_else(|| if refuses { body.to_string() } else { String::new() })), txs::words_of(body));
    let has = |all: &str, words: &[&str]| words.iter().any(|w| all.contains(w));
    if has(&low, &["already known", "known transaction", "already imported"]) {
        return Is::Took(0.0);
    }
    // his own failure, or too much asked of him at this moment: that is no no
    let code = error.and_then(|e| rpc::member(e, "code")).map_or("", str::trim);
    let his = ["-32603", "-32005"].contains(&code) || [408, 409, 425, 429, 499].contains(&status);
    // nor is what cannot be read as one answer: half of one, a list of them, or one that says both
    let odd = !whole && body.starts_with(['{', '[']) || error.is_some() && result.is_some_and(|r| r != "null");
    // (that the question does not read is said before anything is done with it)
    let not_read = ["-32700", "-32600", "-32601", "-32602"].contains(&code);
    // a status alone is none, for whoever passes it on may say one afterwards. Nor are words that say more beside: he may know a newer
    // block than this node, which has its number by this very one, sent another way
    let no = (status == 200 || refuses) && !his && !odd && !has(&all, &txs::MAY_HAVE) && !has(&low, &BY_ANOTHER_BLOCK) && (not_read || has(&low, &txs::REFUSALS));
    if no { Is::Refused(why) } else { Is::Unsure(why) }
}

/// To whom one goes now, of those who have not had it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Round {
    /// It goes out: one or two are kept silent.
    First,
    /// Those it went to are gone: it goes to the ones kept silent as well.
    All,
    /// A new block came: to whoever is new, and to one kept silent that has told nothing for a while.
    Block,
}

/// One of those who wait here at this moment.
struct Waits<'a>(&'a AtomicU64);

impl Drop for Waits<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

/// Blocks' bodies, for as long as one new head is looked at.
#[derive(Default)]
struct Bodies {
    of: HashMap<Word, Arc<Vec<u8>>>,
    bytes: usize,
}

impl Bodies {
    fn keep(&mut self, block: Word, body: &Arc<Vec<u8>>) {
        if self.bytes + body.len() > BODIES {
            *self = Bodies::default();
        }
        self.bytes += body.len();
        self.of.insert(block, body.clone());
    }
}

/// What is to be given to one of those named with `--send-to`, the first the next: those that go to him for the first time, then those
/// that he is asked for again. And how many threads are at that.
#[derive(Default)]
struct Queue {
    new: VecDeque<(Arc<Goods>, Hand)>,
    again: VecDeque<(Arc<Goods>, Hand)>,
    at: usize,
}

impl Queue {
    fn next(&mut self) -> Option<(Arc<Goods>, Hand)> {
        self.new.pop_front().or_else(|| self.again.pop_front())
    }
}

pub struct Sending {
    chain: u64,
    crew: Arc<Crew<Peer>>,
    calls: Arc<Calls>,
    /// Whoever answers all that is not of sending.
    rest: Arc<dyn Answers>,
    to: Vec<(String, Arc<Mutex<Queue>>)>,
    key: SecretKey,
    looked: Arc<Lookout>,
    out: Arc<Out>,
    waiting: AtomicU64,
    bell: Sender<()>,
}

impl Sending {
    /// `calls`: proves who sends, and knows the head. `rest`: whoever answers everything else at this door. `to`: builders and
    /// relays. `looked`: what the sessions of `crew` hear by ([`Peer::look_out`]).
    pub(crate) fn new(chain: u64, calls: Arc<Calls>, crew: Arc<Crew<Peer>>, rest: Arc<dyn Answers>, to: Vec<String>, looked: Arc<Lookout>) -> Arc<Sending> {
        let (bell, rings) = channel();
        let to = to.into_iter().map(|url| (url, Arc::default())).collect();
        let s = Arc::new(Sending { chain, crew, calls, rest, to, key: new_key(), looked, out: Default::default(), waiting: AtomicU64::new(0), bell });
        let me = Arc::downgrade(&s);
        let started = std::thread::Builder::new().name("sending".into()).spawn(move || Sending::follow(&me, &rings));
        if started.is_err() {
            crate::die("no thread for --send");
        }
        s
    }

    /// There is a new head. (Nothing is waited for: whoever says it applies blocks.)
    pub fn wake(&self) {
        let _ = self.bell.send(());
    }

    /// For the status line. (Nothing is locked for it.)
    pub fn say(&self) -> String {
        let o = &self.out;
        let all = [("out", &o.out), ("taken", &o.taken), ("refused", &o.refused), ("in_blocks", &o.in_blocks), ("passed_by", &o.passed)];
        format!("{{{}}}", all.map(|(k, n)| format!("\"{k}\":{}", n.load(Relaxed))).join(","))
    }

    // -------------------------------------------------------------------------------------------------- it goes out

    /// A signed transaction, looked at and given to all who are to have it. The answer is its hash, once one has it. `came`: when it came to
    /// the door.
    fn take(&self, written: &str, came: Instant, until: Instant) -> Result<String, Refusal> {
        let mut raw = Vec::new();
        if !written.starts_with("0x") || !shard_base::put::unhex(written.as_bytes(), &mut raw) {
            return refuse(-32602, "a signed transaction's bytes are asked for");
        }
        let hash = keccak256(&raw);
        // (it went before, and somebody has it: nobody is given it twice)
        if self.out.book.lock().unwrap().there(&hash) {
            return Ok(data(&hash));
        }
        let offer = offer::read(&raw, self.chain)?;
        let _sends = Sends::new(&self.out, hash);
        let place = self.calls.place(SENDING)?;
        let (from, nonce, goods) = (offer.tx.from, offer.tx.nonce, Goods::new(raw, offer, self.chain));
        let (head, who) = self.sender(&from, nonce, until)?;
        fresh(&head)?;
        let Some(rules) = Rules::after(&head) else { return refuse(-32010, "the head's header does not read: ask again at the next") };
        let at = {
            let mut g = self.out.book.lock().unwrap();
            if g.there(&hash) {
                return Ok(data(&hash));
            }
            g.hear(&self.looked, &from, nonce);
            self.out.free(&mut g, &from, who.nonce, &head);
            let (next, got) = (g.next(&from, who.nonce), g.enter(hash, goods, &head, &rules, &who, came));
            self.out.out.store(g.counted() as u64, Relaxed);
            match got {
                Err(r) => {
                    let by = if nonce < g.unused(&from, who.nonce) { g.by(&head) } else { head.number };
                    let known = || offer::known(by, &who, next, &rules, g.beside(&hash, &from, nonce, who.nonce, &head));
                    return Err(Refusal { data: r.data.or_else(|| Some(known())), ..r });
                }
                // (what was told of it when it went out an earlier time says nothing of this one)
                Ok((at, true)) => {
                    self.looked.leave(&hash);
                    self.looked.look(hash);
                    at
                }
                Ok((at, false)) => at,
            }
        };
        println!("sending: 0x{} (0x{}, number {nonce}): it goes out at block {}", hex(&hash), hex(&from), head.number);
        self.give(&hash, at, who.nonce, Round::First);
        let told = self.took(&hash, at, who.nonce, until).map_err(|r| {
            // (it was counted itself until now, if it was sent by somebody else as well)
            let mut g = self.out.book.lock().unwrap();
            self.out.free(&mut g, &from, who.nonce, &head);
            let known = || offer::known(head.number, &who, g.next(&from, who.nonce), &rules, g.beside(&hash, &from, nonce, who.nonce, &head));
            Refusal { data: r.data.or_else(|| Some(known())), ..r }
        })?;
        if let Some(told) = told {
            return Ok(told);
        }
        // (judged by the block that used its number, it is told by which)
        drop(place);
        self.take(written, came, until)
    }

    /// Whoever sends one with this number, and the block that he is judged by: the newest. Where the number is used, a block has perhaps just
    /// come that did it, and one that went from here had the same: whether it was that one is being looked for in this block at the same
    /// moment, and then it is known what to say. (While that is waited for the chain may turn: the number may be free again then, or
    /// used by another.)
    fn sender(&self, from: &Address, nonce: u64, until: Instant) -> Result<(Block, Acct), Refusal> {
        let (mut head, mut who) = self.calls.sender(from, until)?;
        let (soon, mut late) = (until.min(Instant::now() + SOON), false);
        while nonce < who.nonce {
            {
                let mut g = self.out.book.lock().unwrap();
                while !late && g.looks_for(from, nonce, &head) {
                    let left = soon.saturating_duration_since(Instant::now());
                    late = left.is_zero();
                    g = self.out.news.wait_timeout(g, left).unwrap().0;
                }
            }
            if self.calls.header(until)?.hash == head.hash {
                break;
            }
            (head, who) = self.calls.sender(from, until)?;
            if late {
                break;
            }
        }
        Ok((head, who))
    }

    /// Waits until somebody has the one that went out at `at`, or nobody will. `next`: as [`Sending::give`] takes it. None: a block used its number
    /// before that, and it is to be judged anew.
    fn took(&self, hash: &Word, at: u64, next: u64, until: Instant) -> Result<Option<String>, Refusal> {
        let (mut g, mut all) = (self.out.book.lock().unwrap(), false);
        loop {
            // (a node that came into session meanwhile may tell of it: then it has it from somebody)
            let told = self.looked.told(hash);
            if let Some(s) = g.all.get_mut(hash) {
                s.hear(told);
            }
            // (another who sent the same was told what came of this time: that it is refused, or that somebody may have it of an earlier one. What came of
            // it since is of another time that it was sent)
            let now = g.all.get(hash);
            let Some(s) = now.filter(|s| matches!(s.is, Where::In { .. }) || s.at == at && !s.refused) else {
                return if now.is_some_and(|s| !s.refused && s.may_come()) { Err(not_known(hash, BEFORE)) } else { refuse(-32010, LATELY) };
            };
            let going = s.places.iter().any(|p| p.is == Is::Going);
            if s.took.is_some() || matches!(s.is, Where::In { .. }) || !going && s.places.iter().any(Place::has) {
                return Ok(Some(data(hash)));
            }
            let left = until.saturating_duration_since(Instant::now());
            if going && !left.is_zero() {
                g = self.out.news.wait_timeout(g, left).unwrap().0;
            } else if !going && !all && s.places.iter().any(|p| p.is == Is::Silent) {
                all = true;
                drop(g);
                self.give(hash, at, next, Round::All);
                g = self.out.book.lock().unwrap();
            } else {
                break;
            }
        }
        let s = &g.all[hash];
        if let Where::Passed { .. } = s.is {
            return Ok(None);
        }
        let (mut no, mut unsure) = (Vec::new(), Vec::new());
        for p in &s.places {
            let w = match &p.is {
                Is::Refused(w) | Is::Unsure(w) => &w[..],
                Is::Going => "no answer yet",
                _ if p.doubt => "it did not say what came of it",
                _ => continue,
            };
            let w = if w.starts_with(&p.name) { w.to_string() } else { format!("{}: {w}", p.name) };
            if p.may_have() { unsure.push(w) } else { no.push(w) }
        }
        // (nothing is remembered of the earlier time but that it was: so it is not taken back)
        if s.once && s.before.is_none() {
            unsure.push(BEFORE.to_string());
        }
        if !unsure.is_empty() {
            unsure.extend(no);
            return Err(not_known(hash, &unsure.join("; ")));
        }
        // nobody has it of this time, and that is certain
        let (lost, by) = (s.places.iter().any(|p| matches!(p.to, To::Named(_)) && p.is == Is::Lost), s.by);
        g.undo(hash);
        let may_come = g.all.get(hash).is_some_and(Sent::may_come);
        if !may_come {
            g.refuse(hash);
        }
        self.out.out.store(g.counted() as u64, Relaxed);
        match g.all.get(hash).is_none_or(|s| s.goods.is_none()) {
            true => self.looked.leave(hash),
            // (where that one is may be known no more)
            false => self.wake(),
        }
        drop(g);
        self.out.news.notify_all();
        println!("sending: 0x{}: nobody took it this time", hex(hash));
        // (another of its number was sent at the same moment)
        let instead = by.filter(|_| no.is_empty()).map(|h| format!("another with its number went out in its place, 0x{}, and this one went to nobody", hex(&h)));
        if no.is_empty() && lost && !may_come && instead.is_none() {
            return refuse(-32010, "it went nowhere: there is no session with a node of the network, and this machine has no thread to send it to a builder with: ask again");
        }
        let (code, why) = match (instead, &no[..]) {
            (Some(why), _) => (-32000, why),
            (None, []) => (-32006, "nowhere to send it: there is no session with a node of the network at this moment".to_string()),
            _ => (-32000, no.join("; ")),
        };
        // (somebody may have it of an earlier time)
        Err(if may_come { not_known(hash, &why) } else { (code, why).into() })
    }

    /// Gives the one that went out at `at`, if it is on its way still, to those who have not had it: to each session behind those of the same
    /// sender that come before it, should it not have had these either. `next`: the sender's number by the head (what comes before
    /// that is in a block).
    fn give(&self, hash: &Word, at: u64, next: u64, round: Round) {
        let mut seen: Vec<(u64, SocketAddr, String)> = self.crew.seen().into_iter().filter_map(|s| Some((s.id, s.tag.addr.parse().ok()?, s.tag.client))).collect();
        let (mut nodes, mut named) = (Vec::new(), Vec::new());
        let goods = {
            let mut g = self.out.book.lock().unwrap();
            let Some((from, nonce, goods)) = g.all.get(hash).filter(|s| s.at == at && s.counts()).and_then(|s| Some((s.from, s.nonce, s.goods.clone()?))) else { return };
            let before: Vec<Word> = g.of(&from, next).into_iter().filter(|x| x.0 < nonce).map(|x| x.1).collect();
            for h in before.iter().chain([hash]) {
                let told = self.looked.told(h);
                g.all.get_mut(h).unwrap().hear(told);
            }
            let lacks = |g: &Book, a: SocketAddr, id: u64| -> Vec<Word> { before.iter().filter(|h| !g.all[*h].had(To::Node(a), id)).copied().collect() };
            // kept silent: first whoever was so for those before it, then whoever is farthest
            seen.sort_by_key(|x| !lacks(&g, x.1, x.0).is_empty());
            let speak = seen.len() - if round == Round::First { silent(seen.len()) } else { 0 };
            for (i, (id, a, client)) in seen.into_iter().enumerate() {
                let (to, mut all) = (To::Node(a), lacks(&g, a, id));
                let s = g.all.get_mut(hash).unwrap();
                let young = s.t0.elapsed() < SILENCE;
                let p = s.place(to, || a.to_string());
                p.client = Some(client);
                if p.had(id) {
                    continue;
                }
                if i >= speak || round == Round::Block && young && p.is == Is::Silent {
                    // (what was written to it over a session before this one it may have)
                    if !p.has() {
                        p.is = Is::Silent;
                    }
                    continue;
                }
                all.push(*hash);
                let all: Vec<((Word, u64), Arc<Goods>)> = all.into_iter().filter_map(|h| Some(((h, g.all[&h].at), g.all[&h].goods.clone()?))).collect();
                all.iter().for_each(|((h, _), _)| g.all.get_mut(h).unwrap().place(to, || a.to_string()).given(id));
                nodes.push((id, to, all));
            }
            for (i, (url, _)) in self.to.iter().enumerate().filter(|_| round != Round::All) {
                let p = g.all.get_mut(hash).unwrap().place(To::Named(i), || web::shown(url));
                if matches!(p.is, Is::Lost | Is::Unsure(_)) {
                    p.is = Is::Going;
                    named.push(i);
                }
            }
            goods
        };
        // (with no lock held: one that cannot be handed over says so at once)
        for (id, to, all) in nodes {
            let mut hand = Hand::of(&self.out, all.iter().map(|x| x.0).collect(), to, id);
            self.crew.hand(id, move |p: &mut Peer| {
                // (it may have waited behind what this session was asked, for seconds)
                let wanted = hand.wanted();
                let raws: Vec<&[u8]> = all.iter().filter(|x| wanted.contains(&x.0)).map(|x| &x.1.raw[..]).collect();
                let good = raws.is_empty() || p.push(&raws).is_ok();
                if good {
                    hand.says(Is::Took(0.0));
                }
                good
            });
        }
        for i in named {
            self.offer(i, goods.clone(), Hand::of(&self.out, vec![(*hash, at)], To::Named(i), 0), round == Round::Block);
        }
    }

    /// One more for a builder: he is given it by one of a few threads, after those that wait for him already; those that he is asked for
    /// `again` with a new block come last.
    fn offer(&self, i: usize, goods: Arc<Goods>, hand: Hand, again: bool) {
        let (url, queue) = &self.to[i];
        {
            let mut g = queue.lock().unwrap();
            if again { g.again.push_back((goods, hand)) } else { g.new.push_back((goods, hand)) }
            if g.at == AT_ONCE {
                return;
            }
            g.at += 1;
        }
        let (url, mine, key) = (url.clone(), queue.clone(), self.key);
        let gives = std::thread::Builder::new().name("send-to".into()).spawn(move || {
            // (all that this thread gives him goes over one connection, if he keeps it: BuilderNet lets one machine open ten a second)
            let mut line = web::InTurn::new(&url);
            loop {
                let next = {
                    let mut g = mine.lock().unwrap();
                    let next = g.next();
                    g.at -= next.is_none() as usize;
                    next
                };
                let Some((goods, mut hand)) = next else { return };
                // (he may have been silent for an hour: what has come to its end meanwhile is of no use to him, and he has no more waiting for
                // him than may be out at once)
                let is = hand.wants().then(|| offered(&url, &mut line, &goods.raw, &key, &|| hand.wants())).flatten();
                is.into_iter().for_each(|is| hand.says(is));
            }
        });
        if gives.is_err() {
            // (no thread is to be had. Another that is at it takes this one too; if there is none all that wait are lost to him, and
            // go to him with the next block. With no lock held: each says so itself)
            let left = {
                let mut g = queue.lock().unwrap();
                g.at -= 1;
                if g.at == 0 { (std::mem::take(&mut g.new), std::mem::take(&mut g.again)) } else { Default::default() }
            };
            drop(left);
        }
    }

    // -------------------------------------------------------------------------------------------------- what became of it

    /// The thread that follows them: at each new head, and again soon where something could not be found out.
    fn follow(me: &Weak<Sending>, rings: &Receiver<()>) {
        let (mut line, mut again) = (Line::default(), false);
        loop {
            match rings.recv_timeout(if again { AGAIN } else { HOUR }) {
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) if !again => continue,
                _ => while rings.try_recv().is_ok() {},
            }
            let Some(s) = me.upgrade() else { return };
            again = !s.pass(&mut line);
        }
    }

    /// Where each of them is by the newest block; and those that are out are given to whoever has not had them. False: something
    /// could not be found out.
    fn pass(&self, line: &mut Line) -> bool {
        let until = Instant::now() + PASS;
        if self.out.book.lock().unwrap().followed().next().is_none() {
            *line = Line::default();
            return true;
        }
        let Ok(head) = self.calls.header(until) else { return false };
        if self.along(line, &head, until).is_err() {
            return false;
        }
        let senders: BTreeSet<Address> = self.out.book.lock().unwrap().followed().filter(|(_, s)| s.is == Where::Out).map(|(_, s)| s.from).collect();
        // (each is looked at, whatever became of the one before)
        let (mut bodies, mut good) = (Bodies::default(), true);
        for a in senders {
            good &= self.of(line, &a, &mut bodies, until);
        }
        self.settle(head.number);
        // (what was found out, or came to its end, is not looked for any more)
        let g = self.out.book.lock().unwrap();
        line.without.retain(|(a, nonce), _| g.followed().any(|(_, s)| s.is == Where::Out && s.from == *a && s.nonce == *nonce));
        good
    }

    /// The transactions of one sender that are out.
    fn of(&self, line: &mut Line, a: &Address, bodies: &mut Bodies, until: Instant) -> bool {
        let Ok((head, who)) = self.calls.sender(a, until) else { return false };
        if self.along(line, &head, until).is_err() {
            return false;
        }
        let Some(rules) = Rules::after(&head) else { return false };
        let mut mine: Vec<(u64, Word, u64)> = self.out.book.lock().unwrap().followed().filter(|(_, s)| s.from == *a && s.is == Where::Out).map(|(h, s)| (s.nonce, *h, s.clear(line))).collect();
        mine.sort_unstable();
        let (mut good, mut next, mut spent): (bool, u64, Wei) = (true, who.nonce, (0, 0));
        for (nonce, hash, after) in mine {
            if nonce < who.nonce {
                match self.find(line, bodies, (a, nonce, &hash), after, until) {
                    Ok((is, looked)) => self.out.found(&hash, is, looked),
                    Err(_) => good = false,
                }
                continue;
            }
            let goes = {
                let mut g = self.out.book.lock().unwrap();
                let Some(s) = g.all.get_mut(&hash).filter(|s| s.is == Where::Out) else { continue };
                s.clear = (head.number, head.hash);
                let Some(goods) = s.goods.clone().filter(|_| s.goes()) else { continue };
                // (what a block's gas is not enough for today it may be tomorrow. All else that the rules have against it is for good:
                // they are others than when it went out)
                let never = goods.offer.fits(&Rules { gas_limit: u64::MAX, ..rules }).err();
                let late = head.number >= s.since + BLOCKS;
                if let Some(why) = never.or(late.then(|| format!("{BLOCKS} blocks came without it: it is given to nobody any more, and whoever has it may keep it"))) {
                    println!("sending: 0x{} (0x{}, number {nonce}): {why}", hex(&hash), hex(a));
                    (s.over, s.why) = (true, Some(why));
                    g.tidy();
                    self.out.news.notify_all();
                    continue;
                }
                if !s.counts() {
                    continue;
                }
                // what the rules or its sender's account speak against by now is given to nobody new; nor what comes behind it
                s.why = goods.offer.fits(&rules).and_then(|_| goods.offer.payable(&rules, &who, next, spent)).err();
                spent = goods.offer.cost().and_then(|c| offer::sum(spent, c)).unwrap_or((u128::MAX, u128::MAX));
                next = if s.why.is_none() { next.max(nonce.saturating_add(goods.uses)) } else { next };
                (s.why.is_none() && std::mem::replace(&mut s.gave, head.hash) != head.hash).then_some(s.at)
            };
            if let Some(at) = goes {
                self.give(&hash, at, who.nonce, Round::Block);
            }
        }
        good
    }

    /// The line brought to this head, and as far back as those that are followed need it.
    fn along(&self, line: &mut Line, head: &Block, until: Instant) -> Result<(), Miss> {
        let new = link(&head.raw).ok_or(Miss::NoState)?;
        match line.blocks.back().copied() {
            Some(l) if l.hash == new.hash => {}
            Some(l) if l.hash == new.parent => line.blocks.push_back(new),
            _ => line.blocks = [new].into(),
        }
        while line.blocks.len() > LINE {
            line.blocks.pop_front();
        }
        loop {
            let oldest = {
                let mut g = self.out.book.lock().unwrap();
                // (where the line is as long as may be and does not reach that block, this machine was cut off: nobody knows whether the chain has it still)
                self.out.left(&mut g, head.number, |_, block, hash| line.has(block, hash).map_or(line.blocks.len() >= LINE, |there| !there));
                g.followed().map(|(_, s)| s.needs(line)).min().unwrap_or(u64::MAX)
            };
            let first = line.blocks[0];
            let lacks = first.number.saturating_sub(oldest.max(1)).min((LINE - line.blocks.len()) as u64);
            if lacks == 0 {
                self.out.book.lock().unwrap().seen = (head.time, head.number, head.hash);
                self.out.news.notify_all();
                return Ok(());
            }
            for l in self.headers(first, lacks, until)? {
                line.blocks.push_front(l);
            }
        }
    }

    /// The blocks before this one, the nearest first: so many, or fewer.
    fn headers(&self, before: Link, many: u64, until: Instant) -> Result<Vec<Link>, Miss> {
        let ask = |_: u32| laid(move |p| Ok(vec![p.begin_headers(Start::Hash(before.parent), many, true)?]));
        self.crew.aside(until, &|_| true, &|| true, &ask, &mut |answers| {
            let raws = answers.first().and_then(|a| first_items(a, many as usize)).ok_or(Miss::Bad("headers that do not read"))?;
            let (mut all, mut after) = (Vec::new(), before);
            for raw in raws {
                let l = link(raw).filter(|l| l.hash == after.parent && l.number + 1 == after.number).ok_or(Miss::Bad("a header that is not the one before"))?;
                all.push(l);
                after = l;
            }
            if all.is_empty() { Err(Miss::NoState) } else { Ok(all) }
        })
    }

    /// A block's body, its transactions held to the root in its header.
    fn body(&self, l: Link, until: Instant) -> Result<Arc<Vec<u8>>, Miss> {
        if l.txs == EMPTY_ROOT {
            return Ok(Arc::new(NO_BODY.to_vec()));
        }
        let ask = |_: u32| laid(move |p| Ok(vec![p.begin_bodies(&[l.hash])?]));
        self.crew.aside(until, &|_| true, &|| true, &ask, &mut |answers| {
            let bodies = answers.first().and_then(|a| first_items(a, 1)).ok_or(Miss::Bad("bodies that do not read"))?;
            let body = *bodies.first().ok_or(Miss::NoState)?;
            let txs = transactions(body).ok_or(Miss::Bad("a body that does not read"))?;
            if ordered_root(txs.into_iter()) != Some(l.txs) {
                return Err(Miss::Bad("a body that is not the block's"));
            }
            Ok(Arc::new(body.to_vec()))
        })
    }

    /// In which of the blocks after `after` it is, or who used its number there: looked for from the newest back. And how many
    /// blocks that were. (Err: one was not to be had in time. Those before it are not looked through again.)
    fn find(&self, line: &mut Line, bodies: &mut Bodies, (from, nonce, hash): (&Address, u64, &Word), after: u64, until: Instant) -> Result<(Where, usize), Miss> {
        let (without, mut looked) = (line.without.entry((*from, nonce)).or_default(), 0);
        for l in line.blocks.iter().rev().take_while(|l| l.number > after) {
            looked += 1;
            if without.contains(&l.hash) {
                continue;
            }
            let body = match bodies.of.get(&l.hash) {
                Some(b) => b.clone(),
                None => {
                    let b = self.body(*l, until)?;
                    bodies.keep(l.hash, &b);
                    b
                }
            };
            let txs = transactions(&body).unwrap_or_default();
            if let Some(index) = txs.iter().position(|t| keccak256(t) == *hash) {
                return Ok((Where::In { block: l.number, hash: l.hash, index }, looked));
            }
            let other = txs.iter().filter(|t| txs::nonce_of(t) == Some(nonce)).filter_map(|t| txs::of_any_kind(t, self.chain)).find(|t| t.from == *from);
            if let Some(t) = other {
                return Ok((Where::Passed { block: l.number, hash: l.hash, by: Some(t.hash) }, looked));
            }
            without.insert(l.hash);
        }
        let head = line.blocks.back().ok_or(Miss::NoState)?;
        Ok((Where::Passed { block: head.number, hash: head.hash, by: None }, looked))
    }

    /// Those that need not be looked after any more are let go, and the oldest are forgotten.
    fn settle(&self, head: u64) {
        let mut g = self.out.book.lock().unwrap();
        for (h, s) in g.all.iter_mut().filter(|(_, s)| s.goods.is_some()) {
            let done = match s.is {
                Where::Out => s.t0.elapsed() >= HOUR,
                Where::In { block, .. } | Where::Passed { block, .. } => head >= block + DEEP,
            };
            if done {
                s.hear(self.looked.told(h));
                // (nor is it said for good that another is to come in its place)
                (s.goods, s.before, s.by) = (None, None, None);
                self.looked.leave(h);
            }
        }
        g.tidy();
        if g.all.len() >= MANY {
            g.all.retain(|_, s| s.goods.is_some() || s.t0.elapsed() < HOUR);
        }
        self.out.out.store(g.counted() as u64, Relaxed);
    }

    // -------------------------------------------------------------------------------------------------- what is told

    /// Where a transaction stands. With `wait_ms` it is waited for until it is on its way no longer: a block has it, or its number is used, or it is over.
    fn tell(&self, hash: Word, wait_ms: u64, until: Instant) -> Result<String, Refusal> {
        let until = until.min(Instant::now() + Duration::from_millis(wait_ms.min(WAIT_MS)));
        let mut g = self.out.book.lock().unwrap();
        if wait_ms > 0 && g.goes(&hash) {
            let (others, _turn) = (self.waiting.fetch_add(1, Relaxed), Waits(&self.waiting));
            if others >= WAITING {
                // (not "in no block after so long": that would be taken for an answer)
                return refuse(-32010, format!("no block has it yet, and {WAITING} others wait for theirs: ask again"));
            }
            while g.goes(&hash) {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                g = self.out.news.wait_timeout(g, left).unwrap().0;
            }
        }
        let null = || "null".to_string();
        let ms = |t: Option<f64>| t.map_or_else(null, |t| format!("{t:.1}"));
        let words = |w: Option<&String>| w.map_or_else(null, |w| text(w));
        let sending = g.sends.contains_key(&hash);
        let Some(s) = g.all.get_mut(&hash) else {
            let nothing = |keys: &[&str]| keys.iter().map(|k| format!(",\"{k}\":null")).collect::<String>();
            return Ok(format!(
                "{{\"hash\":{}{},\"counted\":false{},\"why\":{},\"places\":[]}}",
                data(&hash),
                nothing(&["sent", "taken_after_ms", "block", "index", "heard_after_ms"]),
                nothing(&["from", "nonce", "block_hash", "spread_after_ms", "replaced_by"]),
                if sending { text(SENDS) } else { null() }
            ));
        };
        s.hear(self.looked.told(&hash));
        // (what came of it an earlier time stands at no place of this one)
        let once = s.once;
        let (block, index, block_hash, by) = match s.is {
            Where::Out => (null(), null(), null(), null()),
            Where::In { block, hash, index } => (block.to_string(), index.to_string(), data(&hash), null()),
            Where::Passed { by, .. } => (null(), null(), null(), by.map_or_else(null, |h| data(&h))),
        };
        let place = |p: &Place| {
            let (is, after, said) = match &p.is {
                Is::Silent => ("silent", None, None),
                Is::Going => ("going", None, None),
                Is::Took(ms) => ("taken", Some(*ms), None),
                // (what came of it once is not known: whatever came of it another time, he may have it)
                Is::Lost if p.doubt || once && matches!(p.to, To::Named(_)) => ("unsure", None, None),
                Is::Refused(w) if p.doubt || once => ("unsure", None, Some(w)),
                Is::Lost => ("lost", None, None),
                Is::Refused(w) => ("refused", None, Some(w)),
                Is::Unsure(w) => ("unsure", None, Some(w)),
            };
            format!("{{\"to\":{},\"client\":{},\"is\":\"{is}\",\"after_ms\":{},\"told_after_ms\":{},\"said\":{}}}", text(&p.name), words(p.client.as_ref()), ms(after), ms(p.told), words(said))
        };
        Ok(format!(
            "{{\"hash\":{},\"sent\":{},\"taken_after_ms\":{},\"block\":{block},\"index\":{index},\"heard_after_ms\":{},\"counted\":{},\"from\":{},\"nonce\":{},\"block_hash\":{block_hash},\"spread_after_ms\":{},\"replaced_by\":{by},\"why\":{},\"places\":[{}]}}",
            data(&hash),
            s.at,
            ms(s.took),
            ms(s.found),
            s.counts(),
            data(&s.from),
            s.nonce,
            ms(s.spread()),
            if sending && s.is == Where::Out && !s.counts() { text(SENDS) } else { words(s.why().as_ref()) },
            s.places.iter().map(place).collect::<Vec<_>>().join(",")
        ))
    }
}

impl Answers for Sending {
    fn answer(&self, r: &Request, until: Instant) -> Result<String, Refusal> {
        let param = |i: usize| r.params.get(i).map(String::as_str);
        match r.method.as_str() {
            "eth_sendRawTransaction" => {
                let got = self.take(param(0).unwrap_or(""), rpc::came(until), until);
                self.out.refused.fetch_add(got.as_ref().is_err_and(|e| e.code != -32007) as u64, Relaxed);
                got
            }
            "shard_tx" => match param(0).filter(|h| h.len() == 66).and_then(word_of) {
                Some(h) => self.tell(h, param(1).and_then(|w| w.parse().ok()).unwrap_or(0), until),
                None => refuse(-32602, "a transaction's hash is asked for"),
            },
            // those that went from here counted: without that nobody could sign his next one before the last is in a block
            "eth_getTransactionCount" if param(1) == Some("pending") => {
                let Some(a) = param(0).and_then(unhex) else { return refuse(-32602, "an address is asked for") };
                let _place = self.calls.place(SENDING)?;
                let (head, who) = self.calls.account(None, &a, false, until)?;
                fresh(&head)?;
                let mut g = self.out.book.lock().unwrap();
                self.out.free(&mut g, &a, who.nonce, &head);
                Ok(quantity(g.next(&a, who.nonce)))
            }
            // (asked for in one body with a transaction, it waits for a block that is being applied as that does, whoever answers the rest)
            "eth_blockNumber" => self.calls.answer(r, until),
            _ => self.rest.answer(r, until),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::far::testing::World;
    use crate::madeup::{crew_that_looks, Asked, Chain, Lie, Node as Far};
    use crate::offer::draft::{key, Draft};
    use crate::run::Held;
    use shard_state::Account;
    use std::io::{Read, Write};
    use std::sync::atomic::AtomicBool;
    use std::sync::RwLock;

    /// Held whole.
    const POOL: Address = [0xa1; 20];
    /// Who sends, by the number of his key; the second has taken on code (EIP-7702).
    const ME: u8 = 7;
    const CODED: u8 = 8;

    /// The state in which the next transactions of these have these numbers (9, if nothing is said). Each has an ether.
    fn world(next: &[(u8, u64)]) -> World {
        let mut w = World { excess: Some(0), ..World::default() };
        w.contracts.insert(POOL, (Account { nonce: 1, ..Account::default() }, [([0; 32], [1; 32])].into(), vec![0x60, 0]));
        for who in [ME, CODED] {
            let nonce = next.iter().find(|x| x.0 == who).map_or(9, |x| x.1);
            let code = if who == CODED { [&[0xef, 1, 0][..], &[5; 20]].concat() } else { vec![] };
            w.contracts.insert(address_of(&key(who)), (Account { nonce, balance: 1_000_000_000_000_000_000u64.to_be_bytes().to_vec(), ..Account::default() }, Default::default(), code));
        }
        w
    }

    fn mine(nonce: u64) -> Vec<u8> {
        Draft { nonce, ..Draft::default() }.signed(&key(ME))
    }

    fn until(mut f: impl FnMut() -> bool) {
        let t = Instant::now();
        while !f() {
            assert!(t.elapsed() < Duration::from_secs(20), "it did not come to that");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// A field of what is told of one, as written; and a field of each of its places.
    fn f<'a>(told: &'a str, key: &str) -> &'a str {
        rpc::member(told, key).unwrap()
    }

    fn each(told: &str, key: &str) -> Vec<String> {
        rpc::elements(f(told, "places")).iter().map(|p| f(p, key).trim_matches('"').to_string()).collect()
    }

    /// A chain, nodes that have it, and a node that holds the pool of it and sends.
    struct Net {
        chain: Arc<Mutex<Chain>>,
        nodes: Vec<Arc<Far>>,
        held: Arc<RwLock<Held>>,
        s: Arc<Sending>,
        line: Mutex<Line>,
        stop: &'static AtomicBool,
    }

    impl Drop for Net {
        fn drop(&mut self) {
            self.stop.store(true, Relaxed);
        }
    }

    /// With nodes that speak these versions of `eth`, the first the nearest, and these builders.
    fn net(eths: &[u64], to: &[String]) -> Net {
        let mut chain = Chain::default();
        chain.add(&world(&[]), None);
        let chain = Arc::new(Mutex::new(chain));
        let nodes: Vec<_> = eths.iter().map(|v| Far::of(&chain, *v)).collect();
        let (held, looked) = (chain.lock().unwrap().held(&[POOL]), Arc::new(Lookout::default()));
        let (crew, stop) = crew_that_looks(&nodes, &looked);
        let calls = Calls::new(held.clone(), crew.clone());
        Net { s: Sending::new(1, calls, crew, held.clone(), to.to_vec(), looked), chain, nodes, held, line: Mutex::default(), stop }
    }

    impl Net {
        /// The next block, with these transactions: applied, and what went from here looked at.
        fn next(&self, next: &[(u8, u64)], txs: &[&[u8]]) -> Block {
            self.add(next, txs);
            self.apply()
        }

        fn add(&self, next: &[(u8, u64)], txs: &[&[u8]]) {
            self.chain.lock().unwrap().add_with(&world(next), None, &txs.iter().map(|t| t.to_vec()).collect::<Vec<_>>());
        }

        /// The chain leaves its newest blocks, so many.
        fn leave(&self, n: usize) {
            let mut c = self.chain.lock().unwrap();
            let left = c.blocks.len() - n;
            c.blocks.truncate(left);
        }

        /// The newest block becomes the head, as `run` makes it that.
        fn head(&self) -> Block {
            let c = self.chain.lock().unwrap();
            let (mut g, b) = (self.held.write().unwrap(), c.head());
            let from = g.head.as_ref().unwrap().hash;
            self.s.calls.applied(&from, &b, None);
            c.apply(&mut g);
            b
        }

        fn apply(&self) -> Block {
            let b = self.head();
            self.s.calls.wake();
            assert!(self.s.pass(&mut self.line.lock().unwrap()), "something was not found out");
            b
        }

        fn ask(&self, method: &str, params: &str) -> Result<String, Refusal> {
            let list = format!("[{params}]");
            let params = rpc::elements(&list).iter().map(|p| p.trim_matches('"').to_string()).collect();
            self.s.answer(&Request { id: "1".into(), method: method.into(), params, written: String::new() }, Instant::now() + rpc::LONGEST)
        }

        /// (What is told of one that somebody may have holds none of the words by which programs take one for dead: ethers and viem look
        /// for them in the message, others in all that comes with it.)
        fn send(&self, raw: &[u8]) -> Result<String, (i32, String)> {
            self.ask("eth_sendRawTransaction", &data(raw)).map_err(|e| {
                let (why, with) = (e.why.to_ascii_lowercase(), e.data.unwrap_or_default().to_ascii_lowercase());
                let words = ["nonce", "too low", "already", "insufficient", "underpriced", "less than", "replay", "http"];
                assert!(e.code != -32007 || !words.iter().any(|w| why.contains(w)) && !with.contains("nonce too low"), "{why} {with}");
                (e.code, e.why)
            })
        }

        /// What is told of it.
        fn tx(&self, raw: &[u8]) -> String {
            self.ask("shard_tx", &data(&keccak256(raw))).unwrap()
        }

        /// The number of my next one.
        fn pending(&self) -> String {
            self.ask("eth_getTransactionCount", &format!("{},\"pending\"", data(&address_of(&key(ME))))).unwrap()
        }

        /// What each node was given since this was last looked at: so many each, and no more a moment later.
        fn given(&self, want: &[usize]) -> Vec<Vec<Vec<u8>>> {
            let mut got = vec![Vec::new(); self.nodes.len()];
            let mut look = || got.iter_mut().zip(&self.nodes).map(|(g, n)| { g.extend(n.given().concat()); g.len() }).collect::<Vec<_>>();
            until(|| look().iter().zip(want).all(|(g, w)| g >= w));
            std::thread::sleep(Duration::from_millis(50));
            assert_eq!(look(), want);
            got
        }

        fn sessions(&self, n: usize) {
            until(|| self.s.crew.seen().len() == n);
        }

        /// Until nothing of it is on its way to anybody.
        fn said(&self, raw: &[u8]) -> String {
            until(|| !each(&self.tx(raw), "is").contains(&"going".to_string()));
            self.tx(raw)
        }

        /// The first node goes, and what is to be known of me was asked of it before; and it comes back.
        fn alone(&self) {
            self.pending();
            self.nodes[0].hang_up();
            self.sessions(self.nodes.len() - 1);
        }

        fn back(&self) {
            self.nodes[0].back();
            self.sessions(self.nodes.len());
        }

        /// The next block, after which I can pay for nothing.
        fn poor(&self) {
            self.broke();
            self.apply();
        }

        /// (It is not applied yet.)
        fn broke(&self) {
            let mut w = world(&[]);
            w.contracts.get_mut(&address_of(&key(ME))).unwrap().0.balance = vec![1];
            self.chain.lock().unwrap().add(&w, None);
        }

        /// The code that whoever waits for so short a time is told.
        fn brief(&self, raw: &[u8], ms: u64) -> i32 {
            let now = Instant::now();
            self.s.take(data(raw).trim_matches('"'), now, now + Duration::from_millis(ms)).unwrap_err().code
        }

        fn book(&self) -> std::sync::MutexGuard<'_, Book> {
            self.s.out.book.lock().unwrap()
        }

        /// When it went out that is there now.
        fn at(&self, raw: &[u8]) -> u64 {
            self.book().all[&keccak256(raw)].at
        }

        /// Until so many callers are sending it.
        fn callers(&self, raw: &[u8], n: u32) {
            until(|| self.book().sends.get(&keccak256(raw)) == Some(&n));
        }

        /// The only session is asked something until `over`, as for a block: other questions go to other sessions meanwhile.
        fn busy(&self, over: &Arc<AtomicBool>) {
            let (crew, over, begun) = (self.s.crew.clone(), over.clone(), Arc::new(AtomicBool::new(false)));
            let asked = begun.clone();
            std::thread::spawn(move || {
                let asks = move |_: &mut Peer| {
                    asked.store(true, Relaxed);
                    let t = Instant::now();
                    while !over.load(Relaxed) && t.elapsed() < Duration::from_secs(30) {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Ok(())
                };
                crew.race(1, false, Arc::new(asks), &mut |_: ()| Ok(())).is_ok()
            });
            until(|| begun.load(Relaxed));
        }

        /// Those of my number 9 at these prices, whether each counts.
        fn counted(&self, percents: &[u128]) -> Vec<bool> {
            percents.iter().map(|p| f(&self.tx(&at(*p)), "counted") == "true").collect()
        }
    }

    /// One with my number 9, at so many percent of a price.
    fn at(percent: u128) -> Vec<u8> {
        Draft { max_fee: 20_000_000 * percent, tip: 10_000_000 * percent, ..Draft::default() }.signed(&key(ME))
    }

    /// One of mine that brings authorizations of my own, with these numbers.
    fn lets(nonce: u64, percent: u128, numbers: &[u64]) -> Vec<u8> {
        let all: Vec<_> = numbers.iter().map(|m| crate::txs::testing::authorizes(&key(ME), 1, *m)).collect();
        Draft { kind: 4, nonce, max_fee: 20_000_000 * percent, tip: 10_000_000 * percent, gas: 200_000, sets: offer::draft::list(&all), ..Draft::default() }.signed(&key(ME))
    }

    /// What another is told whose number is out already, and who pays no tenth more than this one.
    fn too_little(raw: &[u8]) -> String {
        format!("replacement transaction underpriced: 0x{}", hex(&keccak256(raw)))
    }

    #[test]
    fn one_goes_to_all_but_a_few_and_whoever_was_kept_silent_tells_that_it_spreads() {
        for (eths, kept) in [(&[69][..], 0), (&[68, 72], 0), (&[69, 70, 71], 1), (&[72, 71, 70, 69, 68], 2)] {
            let (n, raw, speak) = (net(eths, &[]), mine(9), eths.len() - kept);
            let hash = keccak256(&raw);
            assert_eq!(f(&n.tx(&raw), "sent"), "null");
            assert_eq!(n.send(&raw), Ok(data(&hash)));
            let want: Vec<usize> = (0..eths.len()).map(|i| (i < speak) as usize).collect();
            assert!(n.given(&want).iter().flatten().all(|t| *t == raw));
            let told = n.said(&raw);
            assert_eq!(each(&told, "is"), want.iter().map(|w| ["silent", "taken"][*w]).collect::<Vec<_>>(), "{told}");
            assert_eq!(each(&told, "to"), n.nodes.iter().map(|x| x.at.addr.to_string()).collect::<Vec<_>>());
            assert!(each(&told, "client").iter().all(|c| c == "made-up/v1") && f(&told, "taken_after_ms").parse::<f64>().unwrap() < 5000.0);
            assert_eq!([f(&told, "hash"), f(&told, "from"), f(&told, "nonce"), f(&told, "counted"), f(&told, "block"), f(&told, "spread_after_ms")], [&data(&hash), &data(&address_of(&key(ME))), "9", "true", "null", "null"]);
            // sent again it is the same one, and nobody is given it twice
            assert_eq!(n.send(&raw), Ok(data(&hash)));
            // whoever was given it may tell of it: that says nothing. One that was not says that it came round
            n.nodes[0].tell(&[hash]);
            until(|| each(&n.tx(&raw), "told_after_ms")[0] != "null");
            assert_eq!(f(&n.tx(&raw), "spread_after_ms"), "null");
            if kept > 0 {
                n.nodes.last().unwrap().tell(&[[9; 32], hash]);
                until(|| f(&n.tx(&raw), "spread_after_ms") != "null");
                assert_eq!(each(&n.tx(&raw), "is").last().unwrap(), "silent");
            }
            // a block comes without it: whoever has it is not given it, nor so soon one that was kept silent
            n.next(&[], &[]);
            n.given(&vec![0; eths.len()]);
            assert_eq!(n.s.say(), "{\"out\":1,\"taken\":1,\"refused\":0,\"in_blocks\":0,\"passed_by\":0}");
        }
    }

    #[test]
    fn with_a_new_block_it_goes_to_a_new_session_and_to_nobody_twice() {
        let (n, raw) = (net(&[69, 71, 72], &[]), mine(9));
        n.nodes[2].hang_up();
        n.sessions(2);
        assert!(n.send(&raw).is_ok());
        n.given(&[1, 1, 0]);
        // one comes that has had it, under the same address, and one that has not
        n.nodes[0].hang_up();
        n.sessions(1);
        [0, 2].iter().for_each(|i| n.nodes[*i].back());
        n.sessions(3);
        n.next(&[], &[]);
        // (found by a review: what is written to a session that has just ended nobody reads, and it was told as taken, and the same node was never
        // given it again)
        assert_eq!(n.given(&[1, 0, 1]), [vec![raw.clone()], vec![], vec![raw.clone()]]);
        // looked at again at the same head, and at the next: nobody is given it again
        assert!(n.s.pass(&mut n.line.lock().unwrap()));
        n.next(&[], &[]);
        n.given(&[0, 0, 0]);
        // (one that has it by others need not be given it)
        let two = mine(10);
        n.nodes[1].hang_up();
        n.sessions(2);
        assert!(n.send(&two).is_ok());
        n.given(&[1, 0, 1]);
        n.nodes[1].back();
        n.sessions(3);
        n.nodes[1].tell(&[keccak256(&two)]);
        until(|| f(&n.tx(&two), "spread_after_ms") != "null");
        n.next(&[], &[]);
        assert_eq!(n.given(&[0, 1, 0])[1], [raw], "of the one before it that node has told nothing");
    }

    #[test]
    fn several_of_one_sender_go_out_one_after_the_other() {
        let n = net(&[69, 70, 71], &[]);
        assert!(n.send(&mine(10)).unwrap_err().1.starts_with("nonce too high: next nonce 9, tx nonce 10"));
        assert_eq!(n.pending(), "\"0x9\"");
        assert!(n.send(&mine(9)).is_ok() && n.send(&mine(10)).is_ok());
        assert_eq!(n.given(&[2, 2, 0])[0], [mine(9), mine(10)], "the same one is kept silent for both");
        assert_eq!(n.pending(), "\"0xb\"");
        assert_eq!(n.ask("eth_getTransactionCount", &data(&address_of(&key(ME)))).unwrap_err().code, -32001, "without --calls the door knows what is held");
        // of two sessions none is kept silent: the one that was is given all three, each after those before it
        n.nodes[0].hang_up();
        n.sessions(2);
        assert!(n.send(&mine(11)).is_ok());
        until(|| each(&n.tx(&mine(11)), "is") == ["taken", "taken"]);
        // (taken: written to the session; the node reads it a moment later)
        let mut got = (Vec::new(), Vec::new());
        until(|| {
            got.0.extend(n.nodes[1].given());
            got.1.extend(n.nodes[2].given());
            !got.0.is_empty() && !got.1.is_empty()
        });
        assert_eq!(got, (vec![vec![mine(11)]], vec![vec![mine(9), mine(10), mine(11)]]));
        // no more of one than a node's pool is sure to keep
        assert!((12..25).all(|i| n.send(&mine(i)).is_ok()));
        let e = n.send(&mine(25)).unwrap_err();
        assert!(e.0 == -32010 && e.1.starts_with("account limit exceeded"), "{e:?}");
        // three come into a block, asked for once; there is room for three
        n.nodes.iter().for_each(|x| _ = x.told());
        n.next(&[(ME, 12)], &[&mine(9), &mine(10), &mine(11)]);
        assert_eq!([9, 10, 11].map(|i| f(&n.tx(&mine(i)), "index").to_string()), ["0", "1", "2"]);
        assert_eq!(n.nodes.iter().flat_map(|x| x.told()).filter(|a| matches!(a, Asked::Body(_))).count(), 1);
        assert_eq!(n.pending(), "\"0x19\"");
        assert!((25..28).all(|i| n.send(&mine(i)).is_ok()) && n.send(&mine(28)).is_err());
        // of an account that has taken on code the nodes keep one at a time
        let coded = |nonce| Draft { nonce, ..Draft::default() }.signed(&key(CODED));
        assert!(n.send(&coded(9)).is_ok());
        let e = n.send(&coded(10)).unwrap_err();
        assert!(e.0 == -32010 && e.1.starts_with("in-flight transaction limit reached for delegated accounts"), "{e:?}");
    }

    /// (It takes as long as one is kept silent for.)
    #[test]
    fn one_kept_silent_that_tells_nothing_is_given_it_after_a_while() {
        let n = net(&[69, 70, 71], &[]);
        assert!(n.send(&mine(9)).is_ok() && n.send(&mine(10)).is_ok());
        n.given(&[2, 2, 0]);
        n.next(&[], &[]);
        n.given(&[0, 0, 0]);
        std::thread::sleep(SILENCE);
        n.next(&[], &[]);
        assert_eq!(n.given(&[0, 0, 2])[2], [mine(9), mine(10)]);
        // its word would say nothing any more: it has it from here
        n.nodes[2].tell(&[keccak256(&mine(9))]);
        until(|| each(&n.tx(&mine(9)), "told_after_ms")[2] != "null");
        assert_eq!(f(&n.tx(&mine(9)), "spread_after_ms"), "null");
    }

    #[test]
    fn it_is_found_in_its_block_by_the_blocks_own_transactions() {
        let (n, raw) = (net(&[69, 72], &[]), mine(9));
        let hash = keccak256(&raw);
        // before it: one of the oldest kind, one with blobs; after it: one of another with the same number
        let txs = [Draft { kind: 0, ..Draft::default() }.signed(&key(9)), [&[3], &raw[1..]].concat(), raw.clone(), Draft::default().signed(&key(CODED))];
        *n.nodes[0].lies.lock().unwrap() = Some(Lie::Body);
        assert!(n.send(&raw).is_ok());
        n.given(&[1, 1]);
        n.nodes.iter().for_each(|x| _ = x.told());
        std::thread::scope(|s| {
            let waits = s.spawn(|| n.ask("shard_tx", &format!("{},20000", data(&hash))).unwrap());
            until(|| n.s.waiting.load(Relaxed) == 1);
            let b = n.next(&[(ME, 10)], &[&txs[0], &txs[1], &txs[2], &txs[3]]);
            let told = waits.join().unwrap();
            assert_eq!([f(&told, "block"), f(&told, "index"), f(&told, "block_hash"), f(&told, "counted"), f(&told, "replaced_by"), f(&told, "why")], ["1001", "2", &data(&b.hash), "false", "null", "null"]);
            assert!(f(&told, "heard_after_ms").parse::<f64>().unwrap() >= f(&told, "taken_after_ms").parse::<f64>().unwrap());
        });
        // the first gave transactions that are not the block's: it is let go, and the second asked
        let bodies = |x: &Far| x.told().iter().filter(|a| matches!(a, Asked::Body(_) | Asked::Header)).count();
        assert_eq!((bodies(&n.nodes[0]), bodies(&n.nodes[1]), n.s.crew.counts().1), (1, 1, 1));
        assert_eq!(n.s.say(), "{\"out\":0,\"taken\":1,\"refused\":0,\"in_blocks\":1,\"passed_by\":0}");
        // it is there: sent again it goes nowhere, and what follows is looked at no more than the chain. Another with its number is in none
        assert_eq!(n.send(&raw), Ok(data(&hash)));
        assert_eq!(n.send(&Draft { value: 6, ..Draft::default() }.signed(&key(ME))).unwrap_err(), (-32000, "nonce too low: next nonce 10, tx nonce 9".into()));
        n.next(&[(ME, 10)], &[]);
        n.given(&[0, 0]);
        assert_eq!((bodies(&n.nodes[1]), f(&n.tx(&raw), "block")), (0, "1001"));
    }

    #[test]
    fn a_number_that_was_used_is_told_with_who_used_it() {
        let (n, raw, other) = (net(&[70], &[]), mine(9), Draft { value: 6, ..Draft::default() }.signed(&key(ME)));
        assert!(n.send(&raw).is_ok());
        n.next(&[(ME, 10)], &[&mine(8), &other]);
        let told = n.tx(&raw);
        assert_eq!([f(&told, "block"), f(&told, "counted"), f(&told, "replaced_by")], ["null", "false", &data(&keccak256(&other))]);
        assert_eq!(f(&told, "why"), format!("\"its sender's number 9 was used by 0x{}\"", hex(&keccak256(&other))));
        assert_eq!(n.send(&raw).unwrap_err(), (-32000, "nonce too low: next nonce 10, tx nonce 9".into()));
        // the one that used it went another way, and is in a block
        assert_eq!(n.send(&other), Ok(data(&keccak256(&other))));
        // where nobody here knows by what a number was used it may have been by this very one, sent another way or before a restart: it
        // was, for this one (found by a review: it was told as refused, and whoever signs another for that pays twice)
        let e = n.ask("eth_sendRawTransaction", &data(&mine(8))).unwrap_err();
        assert!(e.code == -32007 && e.why.starts_with("its number, 8, is used, and whether by this very one is not known here"), "{e:?}");
        assert!(e.data.unwrap().starts_with("{\"next_nonce\":10,") && n.send(&mine(8)).is_err());
        // by no transaction of his: an authorization, or what his code made
        assert!(n.send(&mine(10)).is_ok());
        n.add(&[(ME, 10)], &[&other]);
        n.next(&[(ME, 11)], &[]);
        let told = n.tx(&mine(10));
        assert!(f(&told, "replaced_by") == "null" && f(&told, "why").contains("number 10 is used, and by no transaction of the 2 blocks looked at"), "{told}");
        assert_eq!(n.send(&mine(10)).unwrap_err().0, -32007);
        // by one with blobs, which goes to the nodes in another way than through here (found by a review: it was told as nobody's)
        let blobs = Draft { kind: 3, nonce: 11, ..Draft::default() }.signed(&key(ME));
        assert!(n.send(&mine(11)).is_ok());
        n.next(&[(ME, 12)], &[&other, &blobs]);
        assert_eq!(f(&n.tx(&mine(11)), "replaced_by"), data(&keccak256(&blobs)));
        assert_eq!(n.s.say(), "{\"out\":0,\"taken\":3,\"refused\":1,\"in_blocks\":0,\"passed_by\":3}", "what is not known is not counted as refused");
    }

    /// (Found by a review: whoever raises his price with each new block met the moment in which the block was not looked through yet, and
    /// was told that his last one may be in it.)
    #[test]
    fn a_number_used_a_moment_ago_is_judged_when_it_is_known_by_what() {
        let (n, dearer) = (net(&[69], &[]), Draft { max_fee: 3_000_000_000, tip: 2_000_000_000, ..Draft::default() }.signed(&key(ME)));
        assert!(n.send(&mine(9)).is_ok());
        n.add(&[(ME, 10)], &[&mine(9)]);
        n.head();
        n.s.calls.wake();
        std::thread::scope(|s| {
            let (t, late) = (Instant::now(), s.spawn(|| n.send(&dearer)));
            std::thread::sleep(Duration::from_millis(100));
            assert!(!late.is_finished() && n.s.pass(&mut n.line.lock().unwrap()));
            assert_eq!(late.join().unwrap(), Err((-32000, "nonce too low: next nonce 10, tx nonce 9".into())));
            assert!(t.elapsed() < SOON);
        });
        // (found by a review: `next_nonce` alone had whoever raises the price of a payment pay it once more. It is told who used the number)
        let known = n.ask("eth_sendRawTransaction", &data(&dearer)).unwrap_err().data.unwrap();
        assert_eq!((f(&known, "next_nonce"), f(&known, "used_by"), known.contains("\"out\"")), ("10", &data(&keccak256(&mine(9)))[..], false));
        // where that is not found out in time it is not known
        assert!(n.send(&mine(10)).is_ok());
        n.add(&[(ME, 11)], &[&mine(10)]);
        n.head();
        n.s.calls.wake();
        let t = Instant::now();
        assert_eq!((n.send(&Draft { nonce: 10, value: 6, ..Draft::default() }.signed(&key(ME))).unwrap_err().0, t.elapsed() >= SOON), (-32007, true));
    }

    #[test]
    fn a_block_that_the_chain_leaves_has_nothing_of_it_any_more() {
        let (n, raw, other) = (net(&[69, 71], &[]), mine(9), Draft::default().signed(&key(CODED)));
        // (where the chain leaves a block, some before it are looked at as well: here they are)
        (0..10).for_each(|_| _ = n.next(&[], &[]));
        let is = || {
            let told = n.tx(&raw);
            [f(&told, "block").to_string(), f(&told, "index").to_string(), f(&told, "counted").to_string()]
        };
        assert!(n.send(&raw).is_ok());
        n.next(&[(ME, 10)], &[&raw]);
        assert_eq!(is(), ["1011", "0", "false"]);
        // another in its place has it not: it is out as before, and whoever had it is not given it
        n.leave(1);
        n.next(&[], &[&other]);
        assert_eq!(is(), ["null", "null", "true"]);
        assert_eq!(n.pending(), "\"0xa\"");
        // three blocks at once: it is in the second
        n.add(&[], &[]);
        n.add(&[(ME, 10)], &[&other, &raw]);
        n.next(&[(ME, 10)], &[]);
        assert_eq!(is(), ["1013", "1", "false"]);
        // the last two are left, and it is in the first of those that come for them
        n.leave(2);
        n.add(&[(ME, 10)], &[&raw]);
        n.next(&[(ME, 10)], &[&other]);
        assert_eq!(is(), ["1013", "0", "false"]);
        // and once more, with his number used by another there
        n.leave(3);
        let instead = Draft { value: 6, ..Draft::default() }.signed(&key(ME));
        n.add(&[(ME, 10)], &[&instead]);
        n.next(&[(ME, 10)], &[]);
        assert_eq!((is(), f(&n.tx(&raw), "replaced_by")), (["null", "null", "false"].map(String::from), &data(&keccak256(&instead))[..]));
        n.leave(2);
        n.next(&[(ME, 10)], &[&other, &other, &raw]);
        assert_eq!((is(), f(&n.tx(&raw), "replaced_by")), (["1012", "2", "false"].map(String::from), "null"));
        n.given(&[1, 1]);
        assert_eq!(n.s.say(), "{\"out\":0,\"taken\":1,\"refused\":0,\"in_blocks\":1,\"passed_by\":0}");
        // so many blocks after it nothing is done for it any more, and what is known is told
        (1..DEEP).for_each(|_| _ = n.next(&[(ME, 10)], &[]));
        assert!(n.book().all[&keccak256(&raw)].goods.is_some());
        n.next(&[(ME, 10)], &[]);
        assert!(n.book().all[&keccak256(&raw)].goods.is_none());
        assert_eq!(is(), ["1012", "2", "false"]);
    }

    #[test]
    fn after_many_blocks_without_it_it_goes_to_nobody_new_and_is_looked_for_still() {
        let (n, raw) = (net(&[69, 70], &[]), mine(9));
        n.nodes[1].hang_up();
        n.sessions(1);
        assert!(n.send(&raw).is_ok());
        n.given(&[1, 0]);
        (1..BLOCKS).for_each(|_| _ = n.next(&[], &[]));
        assert_eq!((f(&n.tx(&raw), "counted"), n.pending()), ("true", "\"0xa\"".into()));
        n.nodes[1].back();
        n.sessions(2);
        std::thread::scope(|s| {
            let waits = s.spawn(|| n.ask("shard_tx", &format!("{},20000", data(&keccak256(&raw)))).unwrap());
            until(|| n.s.waiting.load(Relaxed) == 1);
            n.next(&[], &[]);
            let told = waits.join().unwrap();
            assert!(f(&told, "counted") == "false" && f(&told, "why").starts_with("\"25 blocks came without it"), "{told}");
        });
        n.given(&[0, 0]);
        assert_eq!(n.pending(), "\"0x9\"");
        // sent again it goes out anew: whoever had it may have let it go. (What they told of it before says nothing of that.)
        n.nodes.iter().for_each(|x| x.tell(&[keccak256(&raw)]));
        until(|| each(&n.tx(&raw), "told_after_ms").iter().filter(|t| *t != "null").count() == 2);
        assert_ne!(f(&n.tx(&raw), "spread_after_ms"), "null");
        assert!(n.send(&raw).is_ok());
        n.given(&[1, 1]);
        assert_eq!((each(&n.tx(&raw), "told_after_ms"), f(&n.tx(&raw), "spread_after_ms")), (vec!["null".to_string(); 2], "null"));
        (0..BLOCKS).for_each(|_| _ = n.next(&[], &[]));
        assert_eq!(f(&n.tx(&raw), "counted"), "false");
        n.next(&[(ME, 10)], &[&raw]);
        assert_eq!((f(&n.tx(&raw), "block"), f(&n.tx(&raw), "why")), ("1051", "null"));
        // the chain leaves that block: it is out as one that has just gone, however long it was out before (found by a review: it was
        // given to nobody, and no reason told)
        n.leave(1);
        n.next(&[], &[]);
        assert_eq!((f(&n.tx(&raw), "block"), f(&n.tx(&raw), "counted"), f(&n.tx(&raw), "why"), &n.pending()[..]), ("null", "true", "null", "\"0xa\""));
        (1..BLOCKS).for_each(|_| _ = n.next(&[], &[]));
        assert_eq!(f(&n.tx(&raw), "counted"), "true");
        n.next(&[], &[]);
        assert_eq!(f(&n.tx(&raw), "counted"), "false");
        // sent again when nobody is there it goes nowhere: but the two that were given it have it still, for all that is known
        n.nodes.iter().for_each(|x| x.hang_up());
        n.sessions(0);
        let e = n.ask("eth_sendRawTransaction", &data(&raw)).unwrap_err();
        assert!(e.code == -32007 && f(&e.data.unwrap(), "said").starts_with("\"nowhere to send it"), "{}", e.why);
        assert!(f(&n.tx(&raw), "why").starts_with("\"25 blocks came without it"));
    }

    /// (Found by a review: a new one with the old one's price was given out, the nodes kept the old one, and the door told it as
    /// taken.)
    #[test]
    fn one_that_no_block_took_for_long_is_outbid_all_the_same() {
        let n = net(&[69], &[]);
        assert!(n.send(&at(100)).is_ok());
        (0..BLOCKS).for_each(|_| _ = n.next(&[], &[]));
        assert_eq!((f(&n.tx(&at(100)), "counted"), &n.pending()[..]), ("false", "\"0x9\""));
        n.given(&[1]);
        let e = n.send(&at(109)).unwrap_err();
        assert!(e.0 == -32000 && e.1.starts_with(&too_little(&at(100))), "{e:?}");
        assert!(n.send(&at(110)).is_ok());
        n.given(&[1]);
        assert_eq!(f(&n.tx(&at(100)), "why"), text(&format!("0x{} is out with the same number, and is to come in its place", hex(&keccak256(&at(110))))));
        // that one is refused by all: the old one is again what it was
        n.book().undo(&keccak256(&at(110)));
        let told = n.tx(&at(100));
        assert!(f(&told, "counted") == "false" && f(&told, "why").starts_with("\"25 blocks came without it"), "{told}");
        assert!(n.send(&at(105)).is_err() && n.send(&at(100)).is_ok(), "the same one may go once more");
    }

    /// (Found by a review: the sender's next one was taken, and went to the nodes with the one before it, which none of them takes.)
    #[test]
    fn one_that_new_rules_do_not_take_goes_to_nobody_nor_what_would_come_after_it() {
        let n = net(&[69, 70], &[]);
        let long = Draft { data: vec![1; 3_000], gas: 150_000, ..Draft::default() }.signed(&key(ME));
        n.nodes[1].hang_up();
        n.sessions(1);
        assert!(n.send(&long).is_ok());
        n.given(&[1, 0]);
        let list = shard_state::bal::write::list(&[]);
        let next = || {
            n.chain.lock().unwrap().add_with(&world(&[]), Some(&list), &[]);
            n.apply();
        };
        next();
        let told = n.tx(&long);
        assert!(f(&told, "counted") == "false" && f(&told, "why").starts_with("\"insufficient gas for floor data gas cost: have 150000, want 213000"), "{told}");
        assert_eq!(n.pending(), "\"0x9\"");
        // (the node that was given it keeps its own rules: that it is refused here now does not say that no block takes it)
        let e = n.ask("eth_sendRawTransaction", &data(&long)).unwrap_err();
        assert!(e.code == -32007 && f(&e.data.unwrap(), "said").starts_with("\"insufficient gas for floor data gas cost"), "{}", e.why);
        assert!(n.send(&mine(10)).unwrap_err().1.starts_with("nonce too high: next nonce 9, tx nonce 10"));
        n.nodes[1].back();
        n.sessions(2);
        next();
        n.given(&[0, 0]);
        // another in its place goes, and what comes after that
        let dear = Draft { max_fee: 3_000_000_000, tip: 2_000_000_000, ..Draft::default() }.signed(&key(ME));
        assert!(n.send(&dear).is_ok() && n.send(&mine(10)).is_ok());
        assert_eq!(n.given(&[2, 2])[1], [dear, mine(10)]);
    }

    /// (Found by a review: what was read of the blocks was thrown away when the time was over, and read again from the newest on.)
    #[test]
    fn blocks_that_were_looked_through_are_not_asked_for_again() {
        let (n, other) = (net(&[69], &[]), Draft::default().signed(&key(CODED)));
        assert!(n.send(&mine(9)).is_ok());
        (0..5).for_each(|_| n.add(&[], &[&other]));
        n.add(&[(ME, 10)], &[&other]);
        let (soon, late) = (Instant::now() + Duration::from_secs(20), || Instant::now() + Duration::from_millis(500));
        n.head();
        let mut line = Line::default();
        n.s.along(&mut line, &n.s.calls.header(soon).unwrap(), soon).unwrap();
        // block 1003 is nobody's for a while
        let gone = n.chain.lock().unwrap().blocks.remove(3);
        let (me, hash) = (address_of(&key(ME)), keccak256(&mine(9)));
        let mut find = |until: Instant| n.s.find(&mut line, &mut Bodies::default(), (&me, 9, &hash), 1000, until);
        let bodies = || -> Vec<Word> { n.nodes[0].told().into_iter().filter_map(|a| if let Asked::Body(b) = a { Some(b) } else { None }).collect() };
        assert!(find(late()).is_err());
        let (first, at) = (bodies(), |i: usize| n.chain.lock().unwrap().blocks[i].b.hash);
        assert_eq!(first[..3], [at(5), at(4), at(3)], "from the newest back");
        assert!(first[3..].iter().all(|b| *b == gone.b.hash));
        n.chain.lock().unwrap().blocks.insert(3, gone);
        assert_eq!(find(soon), Ok((Where::Passed { block: 1006, hash: at(6), by: None }, 6)));
        assert_eq!(bodies(), [at(3), at(2), at(1)]);
    }

    /// (Found by a review: sixteen megabytes of one-byte transactions were nine hundred here before they were held to the root.)
    #[test]
    fn a_body_of_more_transactions_than_a_block_can_have_is_not_read() {
        let body = |txs: &[u8]| {
            let (mut all, mut out) = (Vec::new(), Vec::new());
            rlp::put_list(txs, &mut all);
            all.extend([0xc0, 0xc0]);
            rlp::put_list(&all, &mut out);
            out
        };
        assert_eq!([0, 5, TRANSACTIONS, TRANSACTIONS + 1].map(|n| transactions(&body(&vec![1; n])).map(|t| t.len())), [Some(0), Some(5), Some(TRANSACTIONS), None]);
        assert_eq!(transactions(NO_BODY), Some(vec![]));
        // one may be short all the same: whoever chooses a signature's two numbers has a sender for them, whom nobody has the key of
        let short = [vec![1], crate::offer::draft::list(&[vec![1], vec![0x80], vec![0x80], vec![0x80], vec![0x80], vec![0x80], vec![0x80], vec![0xc0], vec![0x80], vec![1], vec![1]])].concat();
        assert!(short.len() == 13 && txs::read(&short, 1).is_some());
        let mut listed = Vec::new();
        rlp::put_bytes(&short, &mut listed);
        assert_eq!(transactions(&body(&listed)), Some(vec![&short[..]]));
    }

    #[test]
    fn what_is_refused_has_not_left_this_machine() {
        let (n, d) = (net(&[69], &[]), Draft::default());
        let by = |d: Draft| d.signed(&key(ME));
        let cases = [
            (by(Draft { nonce: 10, ..d.clone() }), -32000, "nonce too high: next nonce 9, tx nonce 10"),
            (by(Draft { value: 1_000_000_000_000_000_000, ..d.clone() }), -32000, "insufficient funds for gas * price + value: balance 1000000000000000000, tx cost 1000120000000000000"),
            (d.signed(&key(33)), -32000, "nonce too high: next nonce 0, tx nonce 9"),
            (by(Draft { max_fee: 17_501_749, tip: 1, ..d.clone() }), -32000, "max fee per gas less than block base fee: 17501749 and 17501750"),
            (by(Draft { gas: 20_999, ..d.clone() }), -32000, "intrinsic gas too low"),
            (by(Draft { tip: 0, ..d.clone() }), -32000, "transaction gas price below minimum"),
            (by(Draft { chain: 5, ..d.clone() }), -32602, "invalid sender: invalid chain id for signer: have 5 want 1"),
            ([&[3], &mine(9)[1..]].concat(), -32602, "transaction type not supported: 3"),
            (d.sign(&key(ME), true), -32602, "invalid sender"),
            (mine(9)[..50].to_vec(), -32602, "not a signed transaction"),
            (vec![], -32602, "a signed transaction's bytes are asked for"),
        ];
        for (raw, code, says) in &cases {
            let e = n.ask("eth_sendRawTransaction", &data(raw)).unwrap_err();
            assert!(e.code == *code && e.why.starts_with(says), "{says}: {e:?}");
            // (what whoever has to sign another in its place would ask next)
            assert_eq!(e.data.is_some(), *code == -32000);
            assert_eq!(f(&n.tx(raw), "sent"), "null");
        }
        let e = n.ask("eth_sendRawTransaction", &data(&cases[0].0)).unwrap_err();
        assert_eq!(e.data.unwrap(), "{\"next_nonce\":9,\"block\":1000,\"nonce\":9,\"balance\":\"1000000000000000000\",\"base_fee\":17501750}");
        // (one whose number is used may be in a block, whatever else is wrong with it)
        assert!([20_999, 60_000].iter().all(|gas| n.send(&by(Draft { nonce: 8, gas: *gas, ..d.clone() })).unwrap_err().0 == -32007));
        assert!(["", "\"02f8\"", "\"0xzz\"", "7"].iter().all(|p| n.ask("eth_sendRawTransaction", p).unwrap_err().code == -32602));
        assert!(["", "\"0x12\"", "\"latest\""].iter().all(|p| n.ask("shard_tx", p).unwrap_err().code == -32602));
        assert_eq!(n.ask("eth_getTransactionCount", "\"0x12\",\"pending\"").unwrap_err().code, -32602);
        n.given(&[0]);
        assert_eq!(n.s.say(), format!("{{\"out\":0,\"taken\":0,\"refused\":{},\"in_blocks\":0,\"passed_by\":0}}", cases.len() + 5));
        // at the very least that is asked it goes
        assert!(n.send(&by(Draft { max_fee: 17_501_750, tip: 1, gas: 21_000, ..d })).is_ok());
        // everything else is answered as before; and without --send nothing of this is
        assert_eq!(n.ask("eth_blockNumber", "").unwrap(), "\"0x3e8\"");
        // (found by a review: while a block is applied that waits, though everything else be answered by what is held alone, which waits for a moment at the most)
        let head = n.held.write().unwrap().let_go();
        std::thread::scope(|s| {
            let asked = s.spawn(|| n.ask("eth_blockNumber", ""));
            // (longer than what is held alone waits: 200 ms)
            std::thread::sleep(Duration::from_millis(300));
            assert!(!asked.is_finished() && n.ask("eth_getBalance", &data(&POOL)).unwrap_err().code == -32002);
            n.held.write().unwrap().head = head;
            assert_eq!(asked.join().unwrap().unwrap(), "\"0x3e8\"");
        });
        let r = |m: &str| Request { id: "1".into(), method: m.into(), params: vec![data(&mine(9)).trim_matches('"').into()], written: String::new() };
        for m in ["eth_sendRawTransaction", "shard_tx"] {
            assert!([n.held.answer(&r(m), Instant::now()), n.s.calls.answer(&r(m), Instant::now())].iter().all(|a| a.as_ref().unwrap_err().code == -32601));
        }
    }

    #[test]
    fn one_that_pays_more_takes_the_place_of_one_with_the_same_number() {
        let n = net(&[69, 70], &[]);
        assert!(n.send(&at(100)).is_ok() && n.send(&mine(10)).is_ok());
        n.given(&[2, 2]);
        let e = n.send(&at(109)).unwrap_err();
        assert!(e.0 == -32000 && e.1.starts_with("replacement transaction underpriced"), "{e:?}");
        // (found by a review: the next number is the one after all that are out. So it is told that one of this number is, whatever this one is refused for)
        let dear = Draft { max_fee: 3_000_000_000, tip: 2_000_000_000, value: 1_000_000_000_000_000_000, ..Draft::default() }.signed(&key(ME));
        for (raw, says) in [(at(109), "replacement"), (dear, "insufficient funds")] {
            let e = n.ask("eth_sendRawTransaction", &data(&raw)).unwrap_err();
            let known = e.data.unwrap();
            assert!(e.code == -32000 && e.why.starts_with(says) && (f(&known, "next_nonce"), f(&known, "out")) == ("11", &data(&keccak256(&at(100)))[..]), "{} {known}", e.why);
        }
        n.given(&[0, 0]);
        n.nodes[1].hang_up();
        n.sessions(1);
        assert!(n.send(&at(110)).is_ok());
        n.given(&[1, 0]);
        let told = n.tx(&at(100));
        assert_eq!((f(&told, "counted"), f(&told, "why")), ("false", &text(&format!("0x{} is out with the same number, and is to come in its place", hex(&keccak256(&at(110)))))[..]));
        // whoever comes is given the new one, and not the old; what comes after them both counts still, and goes with it (the node had that over
        // a session which has ended, and tells nothing of it)
        n.nodes[1].back();
        n.sessions(2);
        n.next(&[], &[]);
        assert_eq!(n.given(&[0, 2])[1], [at(110), mine(10)]);
        assert_eq!(n.pending(), "\"0xb\"");
        // the old one comes into a block all the same
        n.next(&[(ME, 10)], &[&at(100)]);
        assert_eq!((f(&n.tx(&at(100)), "block"), f(&n.tx(&at(110)), "replaced_by")), ("1002", &data(&keccak256(&at(100)))[..]));
    }

    #[test]
    fn what_its_sender_can_no_longer_pay_for_goes_to_nobody_new_nor_what_comes_after_it() {
        let n = net(&[69, 70], &[]);
        n.nodes[1].hang_up();
        n.sessions(1);
        assert!(n.send(&mine(9)).is_ok() && n.send(&mine(10)).is_ok());
        n.given(&[2, 0]);
        n.nodes[1].back();
        n.sessions(2);
        let mut poor = world(&[]);
        poor.contracts.get_mut(&address_of(&key(ME))).unwrap().0.balance = vec![1];
        n.chain.lock().unwrap().add(&poor, None);
        n.apply();
        n.given(&[0, 0]);
        assert!(f(&n.tx(&mine(9)), "why").starts_with("\"insufficient funds") && f(&n.tx(&mine(10)), "why").starts_with("\"nonce too high"));
        n.next(&[], &[]);
        assert_eq!(n.given(&[0, 2])[1], [mine(9), mine(10)]);
        assert_eq!((f(&n.tx(&mine(9)), "why"), f(&n.tx(&mine(10)), "why")), ("null", "null"));
    }

    /// What a builder made up was asked: each question's head, with a line more that says from where it came, and its body.
    type Heard = Arc<Mutex<Vec<(String, String)>>>;

    /// A builder made up: this status and this answer to everybody.
    fn builder(status: u16, says: &str) -> (String, Heard) {
        builder_who_waits(status, says, Arc::new(AtomicBool::new(true)))
    }

    /// The same, but nobody has his answer before `go`. Of several answers, each on a line, the first who asks has the first, and so on;
    /// after that the last is said for good.
    fn builder_who_waits(status: u16, says: &str, go: Arc<AtomicBool>) -> (String, Heard) {
        let (l, heard, says) = (std::net::TcpListener::bind("127.0.0.1:0").unwrap(), Heard::default(), says.to_string());
        let (at, all) = (l.local_addr().unwrap(), heard.clone());
        let answer = move |mut s: std::net::TcpStream| {
            let (from, mut b) = (s.peer_addr().unwrap(), Vec::new());
            while let Some((head, body)) = question(&mut s, &mut b) {
                let nth = {
                    let mut g = all.lock().unwrap();
                    g.push((format!("{head}\r\nfrom: {from}"), body));
                    g.len() - 1
                };
                while !go.load(Relaxed) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                let says = says.lines().take(nth + 1).last().unwrap_or("");
                let _ = s.write_all(format!("HTTP/1.1 {status} so\r\ncontent-length: {}\r\n\r\n{says}", says.len()).as_bytes());
            }
        };
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let answer = answer.clone();
                std::thread::spawn(move || answer(s));
            }
        });
        (format!("http://{at}/key/0123456789abcdef"), heard)
    }

    /// The next question on a connection, its head and its body; none if it ended. `b`: what was read of it and not looked at yet.
    fn question(s: &mut std::net::TcpStream, b: &mut Vec<u8>) -> Option<(String, String)> {
        loop {
            let t = String::from_utf8(b.clone()).unwrap();
            if let Some((head, rest)) = t.split_once("\r\n\r\n") {
                let long: usize = head.lines().find_map(|l| l.strip_prefix("content-length: ")).unwrap().parse().unwrap();
                if rest.len() >= long {
                    b.drain(..head.len() + 4 + long);
                    return Some((head.to_string(), rest[..long].to_string()));
                }
            }
            let mut some = [0; 4096];
            let n = s.read(&mut some).ok().filter(|n| *n > 0)?;
            b.extend_from_slice(&some[..n]);
        }
    }

    /// A no that is known to be one.
    const NO: &str = "{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-32000,\"message\":\"transaction type not supported\"}}";

    /// A node, and a builder who says no as soon as he may.
    fn net_and_no() -> (Net, Heard, Arc<AtomicBool>) {
        let go = Arc::new(AtomicBool::new(false));
        let (url, heard) = builder_who_waits(200, NO, go.clone());
        (net(&[69], &[url]), heard, go)
    }

    /// Nobody answers there.
    fn nobody() -> String {
        format!("http://{}/key/0123456789abcdef", std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap())
    }

    #[test]
    fn builders_are_given_it_too_and_what_each_says_is_kept() {
        let yes = builder(200, "{\"result\":200,\"error\":null,\"id\":1}");
        let no = builder(400, NO);
        let known = builder(200, "{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-32000,\"message\":\"already known\"}}");
        let other = builder(200, "{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-32000,\"message\":\"not accepted\"}}");
        let (n, raw) = (net(&[69], &[yes.0.clone(), no.0.clone(), known.0.clone(), nobody(), other.0.clone()]), mine(9));
        assert!(n.send(&raw).is_ok());
        let told = n.said(&raw);
        assert_eq!(each(&told, "is"), ["taken", "taken", "refused", "taken", "unsure", "unsure"], "{told}");
        assert_eq!(each(&told, "said")[2], "transaction type not supported");
        // (what comes after the host may be a key)
        assert!(told.contains(&format!("\"to\":\"{}/..\"", yes.0.trim_end_matches("/key/0123456789abcdef"))) && !told.contains("0123456789abcdef"), "{told}");
        let (head, body) = yes.1.lock().unwrap()[0].clone();
        assert_eq!(body, format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_sendRawTransaction\",\"params\":[{}]}}", data(&raw)));
        // (signed by the same key for everybody, and for each question)
        let signed = head.lines().find_map(|l| l.strip_prefix("x-flashbots-signature: ")).unwrap();
        assert_eq!(signed, signature(&n.s.key, &body));
        assert!(no.1.lock().unwrap()[0].0.contains(signed));
        // at the next block whoever gave no answer, or none that says it, is asked again, and nobody else
        n.next(&[], &[]);
        n.said(&raw);
        assert_eq!([&yes, &no, &known, &other].map(|b| b.1.lock().unwrap().len()), [1, 1, 1, 2]);
    }

    /// Whoever ends a connection after something was written to it may have read that.
    #[test]
    fn a_no_to_one_that_went_twice_is_not_certain() {
        let (l, says) = (std::net::TcpListener::bind("127.0.0.1:0").unwrap(), "{\"error\":{\"code\":-32000,\"message\":\"intrinsic gas too low\"}}");
        let url = format!("http://{}", l.local_addr().unwrap());
        // (each connection: one question answered, one more read, and it ends)
        let served = std::thread::spawn(move || {
            [(); 2].map(|_| {
                let (mut s, mut b) = (l.accept().unwrap().0, Vec::new());
                let first = question(&mut s, &mut b).unwrap().1;
                s.write_all(format!("HTTP/1.1 200 so\r\ncontent-length: {}\r\n\r\n{says}", says.len()).as_bytes()).unwrap();
                (first, question(&mut s, &mut b).map(|q| q.1))
            })
        });
        let mut line = web::InTurn::new(&url);
        let mut give = |raw: &[u8]| offered(&url, &mut line, raw, &key(ME), &|| true).unwrap();
        let why = "intrinsic gas too low".to_string();
        assert_eq!((give(&[1]), give(&[2])), (Is::Refused(why.clone()), Is::Unsure(why)));
        drop(line);
        let [(a, b), (c, none)] = served.join().unwrap();
        assert!(a.contains("0x01") && b.as_ref() == Some(&c) && c.contains("0x02") && none.is_none(), "the same bytes, over a new connection");
    }

    /// (Found by a review: he was given it once more, though it had been told as refused while he was silent.)
    #[test]
    fn what_came_to_its_end_while_a_builder_was_silent_does_not_go_to_him_again() {
        let (l, over) = (std::net::TcpListener::bind("127.0.0.1:0").unwrap(), Arc::new(AtomicBool::new(false)));
        let (url, ends) = (format!("http://{}", l.local_addr().unwrap()), over.clone());
        let served = std::thread::spawn(move || {
            let (mut s, mut b) = (l.accept().unwrap().0, Vec::new());
            question(&mut s, &mut b).unwrap();
            let yes = "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":\"0x00\"}";
            s.write_all(format!("HTTP/1.1 200 so\r\ncontent-length: {}\r\n\r\n{yes}", yes.len()).as_bytes()).unwrap();
            // (he reads the second, and ends the connection when a block has come)
            let second = question(&mut s, &mut b).unwrap().1;
            ends.store(true, Relaxed);
            drop(s);
            (second, question(&mut l.accept().unwrap().0, &mut Vec::new()).is_none())
        });
        let mut line = web::InTurn::new(&url);
        let mut give = |raw: &[u8]| offered(&url, &mut line, raw, &key(ME), &|| !over.load(Relaxed));
        assert_eq!(give(&[1]), Some(Is::Took(0.0)));
        let second = give(&[2]);
        assert!(matches!(second, Some(Is::Unsure(_))), "he may have it: {second:?}");
        assert_eq!(give(&[3]), None);
        drop(line);
        let (second, silent) = served.join().unwrap();
        assert!(second.contains("0x02") && silent);
    }

    /// (Found by a review: it was told as refused; and at the next block at which its sender could pay, the door gave it to a node.)
    #[test]
    fn one_that_is_out_still_is_not_told_as_refused() {
        let (n, _heard, go) = net_and_no();
        n.alone();
        assert_eq!(n.brief(&mine(9), 300), -32007);
        go.store(true, Relaxed);
        assert_eq!(each(&n.said(&mine(9)), "is"), ["refused"]);
        n.back();
        n.poor();
        let e = n.ask("eth_sendRawTransaction", &data(&mine(9))).unwrap_err();
        assert!(e.code == -32007 && f(&e.data.unwrap(), "said").contains("insufficient funds") && n.pending() == "\"0xa\"", "{}", e.why);
        n.given(&[0]);
        n.next(&[], &[]);
        assert_eq!(n.given(&[1])[0], [mine(9)]);
        // where nobody is given it, and all said no, it is refused: and the number that is told then is its own
        let (n, _heard, go) = net_and_no();
        n.alone();
        assert_eq!(n.brief(&mine(9), 300), -32007);
        go.store(true, Relaxed);
        n.said(&mine(9));
        let e = n.ask("eth_sendRawTransaction", &data(&mine(9))).unwrap_err();
        assert!(e.code == -32000 && e.data.as_ref().unwrap().starts_with("{\"next_nonce\":9,"), "{e:?}");
        assert_eq!((f(&n.tx(&mine(9)), "sent"), &n.pending()[..]), ("null", "\"0x9\""));
    }

    /// (Found by a review: only the last of its earlier times was remembered.)
    #[test]
    fn whoever_was_given_it_once_may_have_it_however_often_it_went_since() {
        let ((n, _heard, go), raw) = (net_and_no(), mine(9));
        go.store(true, Relaxed);
        assert!(n.send(&raw).is_ok());
        n.given(&[1]);
        n.said(&raw);
        (0..BLOCKS).for_each(|_| _ = n.next(&[], &[]));
        // 25 blocks later it goes a second time. Nobody is there but the builder, who thinks until nobody waits, and says no
        n.alone();
        go.store(false, Relaxed);
        assert_eq!(n.brief(&raw, 300), -32007);
        go.store(true, Relaxed);
        assert_eq!(each(&n.said(&raw), "is"), ["unsure"], "his no is of this time");
        n.back();
        (0..BLOCKS).for_each(|_| n.poor());
        assert_eq!((f(&n.tx(&raw), "counted"), n.given(&[0]).len()), ("false", 1));
        // and a third: where it cannot be paid for, where nobody is there but him, and where no thread is to be had for him either
        assert_eq!(n.send(&raw).unwrap_err().0, -32007);
        n.next(&[], &[]);
        n.alone();
        assert_eq!(n.send(&raw).unwrap_err().0, -32007);
        go.store(false, Relaxed);
        assert_eq!(n.brief(&raw, 300), -32007);
        n.book().all.get_mut(&keccak256(&raw)).unwrap().places.iter_mut().for_each(|p| p.is = Is::Lost);
        assert_eq!(n.s.took(&keccak256(&raw), n.at(&raw), 9, Instant::now()).unwrap_err().code, -32007);
        go.store(true, Relaxed);
        // the node had it all the time
        n.back();
        let b = n.next(&[(ME, 10)], &[&raw]);
        assert_eq!(f(&n.tx(&raw), "block"), b.number.to_string());
    }

    /// (Found by a review.)
    #[test]
    fn one_that_was_in_a_block_which_the_chain_left_may_come_again() {
        // (also where it went out an earlier time, of which nobody had it)
        for earlier in [false, true] {
            let ((n, _heard, go), raw) = (net_and_no(), mine(9));
            (0..10).for_each(|_| _ = n.next(&[], &[]));
            if earlier {
                nobody_had(&n, &go, &raw);
                n.next(&[], &[]);
                go.store(false, Relaxed);
            }
            n.alone();
            assert_eq!(n.brief(&raw, 300), -32007);
            go.store(true, Relaxed);
            assert_eq!(each(&n.said(&raw), "is"), ["refused"]);
            n.back();
            // (it went another way as well)
            let b = n.next(&[(ME, 10)], &[&raw]);
            assert_eq!(f(&n.tx(&raw), "block"), b.number.to_string());
            n.leave(1);
            n.poor();
            n.add(&[], &[]);
            n.head();
            n.alone();
            assert_eq!((n.send(&raw).unwrap_err().0, &each(&n.tx(&raw), "is")[..]), (-32007, &["unsure".to_string()][..]));
        }
    }

    /// It goes out while nobody is there but a builder, who says no when nobody waits any more; and 25 blocks come without it.
    fn nobody_had(n: &Net, go: &AtomicBool, raw: &[u8]) {
        n.alone();
        assert_eq!(n.brief(raw, 300), -32007);
        go.store(true, Relaxed);
        n.said(raw);
        n.back();
        (0..BLOCKS).for_each(|_| n.poor());
        assert_eq!((f(&n.tx(raw), "counted"), n.given(&[0]).len()), ("false", 1));
    }

    /// (Found by a review: when the chain left the block that had another of its number, the door itself gave it to all nodes. Whoever had
    /// been told that it is refused had signed another by then, with the next number: both could come into a block.)
    #[test]
    fn one_that_was_told_as_refused_goes_to_nobody_before_it_is_sent_anew() {
        let (raw, other) = (mine(9), Draft { value: 6, ..Draft::default() }.signed(&key(ME)));
        let is = |n: &Net| {
            let told = n.tx(&raw);
            (f(&told, "counted").to_string(), f(&told, "why").contains("it was refused"), n.pending())
        };
        // refused after 25 blocks without it, since it cannot be paid for; or since whoever is there does not take it; or before it was looked
        // at by the head at which the chain has left the block that had the other
        for how in ["poor", "by all", "early"] {
            let (n, _heard, go) = net_and_no();
            (0..10).for_each(|_| _ = n.next(&[], &[]));
            if how != "early" {
                nobody_had(&n, &go, &raw);
                if how == "by all" {
                    n.next(&[], &[]);
                    n.alone();
                }
                assert_eq!(n.send(&raw).unwrap_err().0, -32000);
                if how == "by all" {
                    n.back();
                }
                n.next(&[(ME, 10)], &[&other]);
            } else {
                nobody_had(&n, &go, &raw);
                n.next(&[(ME, 10)], &[&other]);
                n.leave(1);
                n.broke();
                n.head();
                n.s.calls.wake();
                assert_eq!(n.send(&raw).unwrap_err().0, -32000);
                assert!(n.s.pass(&mut n.line.lock().unwrap()));
                n.add(&[], &[]);
            }
            n.leave(1);
            n.next(&[], &[]);
            n.next(&[], &[]);
            n.given(&[0]);
            assert_eq!(is(&n), ("false".into(), true, "\"0x9\"".into()), "{how}");
            // another with its number needs to pay no more than it, and it can be sent anew itself
            assert!(n.send(&Draft { max_fee: 1_000_000_000, tip: 1, ..Draft::default() }.signed(&key(ME))).is_ok());
            assert!(n.send(&raw).is_ok());
            assert_eq!((n.given(&[2])[0][1].clone(), is(&n)), (raw.clone(), ("true".into(), false, "\"0xa\"".into())));
        }
    }

    /// (Found by a review: until the thread that follows them had looked by the new head, its number was told as free, and another with that number
    /// went out beside it that no node takes.)
    #[test]
    fn what_a_block_had_that_the_chain_has_left_counts_again_at_once() {
        for asks in [true, false] {
            let n = net(&[69], &[]);
            (0..10).for_each(|_| _ = n.next(&[], &[]));
            assert!(n.send(&at(100)).is_ok());
            n.next(&[(ME, 10)], &[&at(100)]);
            assert!(f(&n.tx(&at(100)), "block") != "null" && n.s.say().contains("\"in_blocks\":1,"));
            n.leave(1);
            (0..2).for_each(|_| n.add(&[], &[]));
            n.head();
            n.s.calls.wake();
            if asks {
                assert_eq!(n.pending(), "\"0xa\"");
            }
            let e = n.send(&Draft { value: 77, max_fee: 20_000_000 * 101, tip: 10_000_000 * 101, ..Draft::default() }.signed(&key(ME))).unwrap_err();
            assert!(e.0 == -32000 && e.1.starts_with(&too_little(&at(100))), "{e:?}");
            assert!(n.send(&mine(10)).is_ok());
            for _ in 0..2 {
                assert_eq!((n.counted(&[100]), &n.pending()[..]), (vec![true], "\"0xb\""));
                assert!(n.s.say().contains("\"out\":2,") && n.s.say().contains("\"in_blocks\":0,"), "{}", n.s.say());
                assert!(n.s.pass(&mut n.line.lock().unwrap()));
            }
        }
    }

    /// (Found by a review: the door gave it to all, and hid the one that had been sent in its place since it pays less.)
    #[test]
    fn one_that_had_come_to_its_end_stays_there_when_the_chain_leaves_the_block_of_another() {
        let (n, _heard, go) = net_and_no();
        let (old, new) = (at(110), Draft { value: 77, ..Draft::default() }.signed(&key(ME)));
        nobody_had(&n, &go, &old);
        n.next(&[], &[]);
        assert!(n.send(&new).is_ok());
        n.given(&[1]);
        n.next(&[(ME, 10)], &[&new]);
        assert_eq!(f(&n.tx(&old), "replaced_by"), data(&keccak256(&new)));
        n.leave(1);
        (0..3).for_each(|_| _ = n.next(&[], &[]));
        n.given(&[0]);
        assert_eq!([&old, &new].map(|raw| f(&n.tx(raw), "counted") == "true"), [false, true]);
        assert!(f(&n.tx(&old), "why").contains("is out with the same number") && n.pending() == "\"0xa\"");
        // (and by itself, when the other has come to its end as well)
        (0..BLOCKS).for_each(|_| _ = n.next(&[], &[]));
        assert_eq!((f(&n.tx(&old), "why"), &n.pending()[..]), (&text(ENDED)[..], "\"0x9\""));
    }

    /// (Found by reviews: it went out anew, and was counted twice as passed; or it was put back as passed by the one of a block that the chain had left
    /// meanwhile, and whoever had sent the one that the newest block has was told that his is refused.) A thread is held up between the proof of
    /// its sender's account and the book, and the blocks were looked at up to a later one since.
    #[test]
    fn whoever_is_judged_by_a_block_before_the_last_that_was_looked_at_is_told_what_that_one_has() {
        let ((n, _heard, go), h, until) = (net_and_no(), mine(9), Instant::now() + Duration::from_secs(60));
        let ([x, y], me) = ([6, 7].map(|value| Draft { value, ..Draft::default() }.signed(&key(ME))), address_of(&key(ME)));
        // (the one after these is of a later second, however soon it comes: that is what a later block is known by)
        n.chain.lock().unwrap().late = 12;
        (0..10).for_each(|_| _ = n.next(&[], &[]));
        n.chain.lock().unwrap().late = 0;
        // nobody has it: the only one who was asked says no when nobody waits any more
        n.alone();
        assert_eq!(n.brief(&h, 300), -32007);
        go.store(true, Relaxed);
        n.said(&h);
        n.back();
        let (head, who) = n.s.calls.sender(&me, until).unwrap();
        n.next(&[(ME, 10)], &[&x]);
        let enters = |raw: &[u8]| {
            let (hash, goods) = (keccak256(raw), Goods::new(raw.to_vec(), offer::read(raw, 1).unwrap(), 1));
            let mut g = n.book();
            n.s.out.free(&mut g, &me, who.nonce, &head);
            let nonce = goods.offer.tx.nonce;
            let got = g.enter(hash, goods, &head, &Rules::after(&head).unwrap(), &who, Instant::now()).map_err(|e| (e.code, e.why));
            (got, g.next(&me, who.nonce), g.beside(&hash, &me, nonce, who.nonce, &head))
        };
        let passed = |by: &[u8]| (f(&n.tx(&h), "replaced_by") == data(&keccak256(by)), n.s.say());
        let once = "{\"out\":0,\"taken\":0,\"refused\":0,\"in_blocks\":0,\"passed_by\":1}".to_string();
        for raw in [&h, &y] {
            assert_eq!(enters(raw), (Err((-32000, "nonce too low: next nonce 10, tx nonce 9".into())), 10, Some(("used_by", keccak256(&x)))));
        }
        assert_eq!(passed(&x), (true, once.clone()));
        // the chain leaves that block for one that has a third
        n.leave(1);
        n.next(&[(ME, 10)], &[&y]);
        assert_eq!((n.send(&y), passed(&y)), (Ok(data(&keccak256(&y))), (true, once)));
    }

    /// (The one of an earlier time is not followed any more: put back, it would never be found in a block.)
    #[test]
    fn what_was_let_go_after_an_hour_is_followed_if_it_is_sent_again() {
        let ((n, _heard, go), raw) = (net_and_no(), mine(9));
        go.store(true, Relaxed);
        assert!(n.send(&raw).is_ok());
        n.given(&[1]);
        n.said(&raw);
        let hour = |raw: &[u8]| {
            let (mut g, h) = (n.book(), keccak256(raw));
            let s = g.all.get_mut(&h).unwrap();
            s.t0.checked_sub(HOUR).map(|t| s.t0 = t).is_some()
        };
        // (not to be tried on a machine that has not run for an hour)
        if !hour(&raw) {
            return;
        }
        n.next(&[], &[]);
        assert_eq!(n.pending(), "\"0x9\"");
        n.alone();
        assert_eq!(n.send(&raw).unwrap_err().0, -32007);
        assert_eq!(n.pending(), "\"0xa\"");
        n.back();
        n.next(&[(ME, 10)], &[&raw]);
        assert_eq!(f(&n.tx(&raw), "index"), "0");
        // nor is it said of one for good that another is to come in its place
        let n = net(&[69], &[]);
        assert!(n.send(&at(100)).is_ok() && n.send(&at(110)).is_ok());
        assert!(f(&n.tx(&at(100)), "why").contains("is out with the same number"));
        n.book().all.values_mut().for_each(|s| s.t0 = s.t0.checked_sub(HOUR).unwrap());
        n.next(&[], &[]);
        assert_eq!([100, 110].map(|p| f(&n.tx(&at(p)), "why").to_string()), ["null", "null"]);
    }

    #[test]
    fn a_head_comes_after_another_by_its_time() {
        let of = |time, number, hash| Block { time, number, hash: [hash; 32], ..Block::default() };
        let b = Book { seen: (100, 13, [1; 32]), ..Book::default() };
        // (the first: the chain has left two blocks for one)
        assert_eq!([of(112, 12, 2), of(100, 13, 2), of(100, 13, 1), of(88, 12, 3)].map(|x| b.at(&x)), [false, false, true, true]);
        // (found by a review: the last: a higher one of another chain that is older than what was left for it)
        assert!(!b.at(&of(88, 14, 4)));
    }

    /// (Found by a review: he was told the number that a block had used while his question waited.)
    #[test]
    fn the_next_number_is_told_as_the_blocks_have_it_that_came_while_one_waited() {
        let (n, _heard, go) = net_and_no();
        go.store(true, Relaxed);
        assert!(n.send(&mine(9)).is_ok());
        n.said(&mine(9));
        go.store(false, Relaxed);
        n.alone();
        std::thread::scope(|s| {
            let asked = s.spawn(|| n.ask("eth_sendRawTransaction", &data(&mine(10))).unwrap_err());
            n.callers(&mine(10), 1);
            until(|| each(&n.tx(&mine(10)), "is").contains(&"going".to_string()));
            // a block has the one before it, and leaves nothing to pay this one with
            n.back();
            let mut w = world(&[(ME, 10)]);
            w.contracts.get_mut(&address_of(&key(ME))).unwrap().0.balance = vec![1];
            n.chain.lock().unwrap().add_with(&w, None, &[mine(9)]);
            n.apply();
            go.store(true, Relaxed);
            let e = asked.join().unwrap();
            let known = e.data.unwrap();
            assert!(e.code == -32000 && (f(&known, "next_nonce"), f(&known, "nonce")) == ("10", "9"), "{} {known}", e.why);
        });
    }

    /// A block can have none of a sender's without those before it: whoever sent these.
    #[test]
    fn the_next_number_comes_after_all_that_a_block_has() {
        let (n, me) = (net(&[69], &[]), address_of(&key(ME)));
        for nonce in 9..13 {
            assert!(n.send(&mine(nonce)).is_ok());
        }
        let mut g = n.book();
        assert_eq!([9, 11, 14].map(|next| (g.unused(&me, next), g.next(&me, next))), [(9, 13), (11, 13), (14, 14)]);
        // (the first is not known here: it went another way)
        g.all.remove(&keccak256(&mine(9)));
        assert_eq!((g.unused(&me, 9), g.next(&me, 9)), (9, 9));
        let is = |by| Where::Passed { block: 1001, hash: [1; 32], by };
        g.all.get_mut(&keccak256(&mine(10))).unwrap().is = is(None);
        assert_eq!([9, 11].map(|next| (g.unused(&me, next), g.next(&me, next))), [(11, 13), (11, 13)]);
        g.all.get_mut(&keccak256(&mine(12))).unwrap().is = Where::In { block: 1001, hash: [1; 32], index: 0 };
        assert_eq!([9, 11, 13].map(|next| (g.unused(&me, next), g.next(&me, next))), [(13, 13); 3]);
        // whoever sends that first one here now, and is judged by a block in which its number is free, is told of the block that used it: a node that has not
        // come to that one has no receipt of it
        g.seen = (u64::MAX, 2000, [1; 32]);
        drop(g);
        let e = n.ask("eth_sendRawTransaction", &data(&mine(9))).unwrap_err();
        let known = e.data.unwrap();
        assert!(e.code == -32007 && e.why.ends_with("came to block 2000"), "{} {}", e.code, e.why);
        assert_eq!(["block", "next_nonce", "nonce"].map(|k| f(&known, k)), ["2000", "13", "9"], "{known}");
    }

    /// The threads of the sessions with these nodes stand at something until `over`, and the sessions end with it.
    fn held_up(n: &Net, which: &[usize], over: &Arc<AtomicBool>) {
        for i in which {
            let (at, over) = (n.nodes[*i].at.addr.to_string(), over.clone());
            let id = n.s.crew.seen().into_iter().find(|s| s.tag.addr == at).unwrap().id;
            let stands = move |_: &mut Peer| {
                while !over.load(Relaxed) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                false
            };
            assert!(n.s.crew.hand(id, stands));
        }
    }

    /// (Found by a review: one of two who sent the same was told that it is refused; the other took what stands there of an earlier time for his
    /// own, and gave that to a node that had been kept silent then.)
    #[test]
    fn of_two_who_send_the_same_none_gives_it_on_after_the_other_was_refused() {
        let (go, over, raw) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)), mine(9));
        let (url, heard) = builder_who_waits(200, NO, go.clone());
        let n = net(&[69, 70, 71], &[url]);
        n.pending();
        // the first time: two sessions end before they come to it, the third is kept silent, and the builder says no when nobody waits any more
        held_up(&n, &[0, 1], &over);
        assert_eq!(n.brief(&raw, 300), -32007);
        over.store(true, Relaxed);
        n.sessions(1);
        go.store(true, Relaxed);
        assert_eq!(each(&n.said(&raw), "is"), ["lost", "lost", "silent", "refused"]);
        (0..BLOCKS).for_each(|_| n.poor());
        n.next(&[], &[]);
        n.given(&[0, 0, 0]);
        // the second time nobody is there but him, and two send it
        n.pending();
        n.nodes[2].hang_up();
        n.sessions(0);
        go.store(false, Relaxed);
        std::thread::scope(|s| {
            let a = s.spawn(|| n.send(&raw));
            until(|| heard.lock().unwrap().len() == 2);
            let b = s.spawn(|| n.send(&raw));
            n.callers(&raw, 2);
            n.nodes[2].back();
            n.sessions(1);
            go.store(true, Relaxed);
            let mut told = [a.join().unwrap().unwrap_err(), b.join().unwrap().unwrap_err()];
            told.sort();
            assert!(told[0] == (-32010, LATELY.into()) && told[1].0 == -32000 && told[1].1.ends_with("transaction type not supported"), "{told:?}");
        });
        n.given(&[0, 0, 0]);
        assert_eq!((f(&n.tx(&raw), "counted"), &n.pending()[..]), ("false", "\"0x9\""));
    }

    /// (Found by a review: the second was told that it was refused a moment ago. Nobody had been told so, and a node may have it.)
    #[test]
    fn of_two_who_send_again_what_a_node_may_have_neither_hears_that_it_was_refused() {
        let ((n, heard, go), raw) = (net_and_no(), mine(9));
        go.store(true, Relaxed);
        assert!(n.send(&raw).is_ok());
        n.given(&[1]);
        n.said(&raw);
        (0..BLOCKS).for_each(|_| _ = n.next(&[], &[]));
        n.alone();
        go.store(false, Relaxed);
        std::thread::scope(|s| {
            let a = s.spawn(|| n.send(&raw));
            until(|| heard.lock().unwrap().len() == 2);
            let b = s.spawn(|| n.send(&raw));
            n.callers(&raw, 2);
            // (he is waiting for the same by then, or finds what became of it)
            go.store(true, Relaxed);
            assert_eq!([a, b].map(|x| x.join().unwrap().unwrap_err().0), [-32007, -32007]);
        });
    }

    /// (Found by a review: whoever had found before that that it goes gave it to a node afterwards.)
    #[test]
    fn what_was_decided_before_it_was_refused_is_not_done_after_that() {
        let ((n, _heard, go), raw) = (net_and_no(), mine(9));
        nobody_had(&n, &go, &raw);
        n.next(&[], &[]);
        let before = n.at(&raw);
        n.alone();
        assert_eq!(n.send(&raw).unwrap_err().0, -32000);
        n.back();
        n.s.give(&keccak256(&raw), before, 9, Round::Block);
        n.given(&[0]);
        // (nor is an earlier time taken for one that it was sent anew)
        assert!(n.send(&raw).is_ok() && n.at(&raw) != before);
        n.given(&[1]);
        let e = n.s.took(&keccak256(&raw), before, 9, Instant::now()).unwrap_err();
        assert!(e.code == -32007 && f(&e.data.unwrap(), "said") == format!("\"{BEFORE}\""), "it is out anew: {}", e.why);
    }

    /// (Found by a review: a payment for a tenth less than nodes ask was told as taken, while they had the one before it and kept that.)
    #[test]
    fn one_that_nobody_had_stands_in_nobodys_way() {
        let (n, _heard, go) = net_and_no();
        go.store(true, Relaxed);
        assert!(n.send(&at(100)).is_ok());
        n.given(&[1]);
        n.said(&at(100));
        go.store(false, Relaxed);
        // one that pays more goes to the builder alone, who says no
        nobody_had(&n, &go, &at(110));
        assert_eq!((n.counted(&[100, 110]), n.pending()), (vec![false, false], "\"0x9\"".into()));
        assert!(f(&n.tx(&at(100)), "why").starts_with("\"25 blocks came without it"), "it is not told as behind the other any more");
        n.next(&[], &[]);
        let e = n.send(&at(101)).unwrap_err();
        assert!(e.0 == -32000 && e.1.starts_with(&too_little(&at(100))), "{e:?}");
    }

    /// (Found by a review: of two that nodes may both have only the one with the higher fee was looked at, and a third was told as taken though it pays less
    /// of a tip than who has the other asks for.) The first went to nobody but the builder, who says no, so the second had not to pay more than it.
    /// Then a block had the first all the same, and the chain has left that block.
    #[test]
    fn a_new_one_pays_more_than_each_that_nodes_may_have() {
        let (n, _heard, go) = net_and_no();
        let by = |fee: u128, tip: u128| Draft { max_fee: 20_000_000 * fee, tip: 10_000_000 * tip, ..Draft::default() }.signed(&key(ME));
        let (first, second) = (by(200, 10), by(100, 50));
        nobody_had(&n, &go, &first);
        n.next(&[], &[]);
        assert!(n.send(&second).is_ok());
        n.given(&[1]);
        n.next(&[(ME, 10)], &[&first]);
        assert_eq!(f(&n.tx(&second), "replaced_by"), data(&keccak256(&first)));
        n.leave(1);
        (0..2).for_each(|_| _ = n.next(&[], &[]));
        for (fee, tip, by_whom) in [(220, 11, &second), (110, 55, &first), (220, 54, &second), (219, 55, &first)] {
            let e = n.send(&by(fee, tip)).unwrap_err();
            assert!(e.0 == -32000 && e.1.starts_with(&too_little(by_whom)), "{fee} {tip}: {e:?}");
        }
        assert!(n.send(&by(220, 55)).is_ok());
    }

    /// (Found by a review: neither was given to anybody, and `pending` said that number 9 is free.)
    #[test]
    fn when_the_chain_leaves_a_block_the_one_that_it_had_is_out_again() {
        for refused in [false, true] {
            let n = net(&[69, 70], &[]);
            (0..10).for_each(|_| _ = n.next(&[], &[]));
            n.nodes[1].hang_up();
            n.sessions(1);
            assert!(n.send(&at(100)).is_ok() && n.send(&at(110)).is_ok());
            n.given(&[2, 0]);
            assert_eq!(n.counted(&[100, 110]), [false, true]);
            n.next(&[(ME, 10)], &[&at(100)]);
            if refused {
                assert_eq!(n.send(&at(110)).unwrap_err(), (-32000, "nonce too low: next nonce 10, tx nonce 9".into()));
            }
            n.leave(1);
            n.nodes[1].back();
            n.sessions(2);
            n.next(&[], &[]);
            n.next(&[], &[]);
            // the one that was refused goes to nobody. Nodes may have it still: so another has to pay more than it
            assert_eq!(n.given(&[0, 1])[1], [at(if refused { 100 } else { 110 })]);
            assert_eq!((n.counted(&[100, 110]), n.pending()), (vec![refused, !refused], "\"0xa\"".into()));
            assert!(n.send(&at(115)).unwrap_err().1.starts_with(&too_little(&at(110))));
            assert!(n.send(&at(121)).is_ok());
            assert_eq!(n.counted(&[100, 110, 121]), [false, false, true]);
        }
    }

    /// (Found by a review: a new session was given two of one number.)
    #[test]
    fn of_one_number_one_counts_whatever_becomes_of_those_between() {
        let go = Arc::new(AtomicBool::new(true));
        let (url, heard) = builder_who_waits(200, NO, go.clone());
        let n = net(&[69, 70], &[url]);
        n.nodes[1].hang_up();
        n.sessions(1);
        assert!(n.send(&at(100)).is_ok());
        n.given(&[1, 0]);
        n.said(&at(100));
        n.pending();
        n.nodes[0].hang_up();
        n.sessions(0);
        go.store(false, Relaxed);
        std::thread::scope(|s| {
            let second = s.spawn(|| n.send(&at(110)));
            until(|| heard.lock().unwrap().len() == 2);
            n.nodes[0].back();
            n.sessions(1);
            assert!(n.send(&at(121)).is_ok());
            // (the first went to the same node over a session that has ended; it is not the one of its number any more)
            assert_eq!(n.given(&[1, 0])[0], [at(121)]);
            assert_eq!(n.counted(&[100, 110, 121]), [false, false, true]);
            // the one between is refused by the only one who was asked
            go.store(true, Relaxed);
            assert_eq!(second.join().unwrap().unwrap_err().0, -32000);
            n.said(&at(121));
        });
        assert_eq!(n.counted(&[100, 110, 121]), [false, false, true]);
        n.nodes[1].back();
        n.sessions(2);
        n.next(&[], &[]);
        assert_eq!(n.given(&[0, 1])[1], [at(121)]);
        assert_eq!(n.pending(), "\"0xa\"");
    }

    /// (Found by a review: it was told that there is no session with a node.)
    #[test]
    fn one_whose_place_is_taken_before_it_goes_is_told_so() {
        let (n, hash) = (net(&[69], &[]), keccak256(&at(100)));
        let (head, who) = n.s.calls.sender(&address_of(&key(ME)), Instant::now() + SOON).unwrap();
        let goods = Goods::new(at(100), offer::read(&at(100), 1).unwrap(), 1);
        let (went, new) = n.book().enter(hash, goods, &head, &Rules::after(&head).unwrap(), &who, Instant::now()).unwrap();
        assert!(new && n.send(&at(110)).is_ok());
        // now whoever sent the first comes to give it
        n.s.give(&hash, went, 9, Round::First);
        let e = n.s.took(&hash, went, 9, Instant::now() + SOON).unwrap_err();
        assert!(e.code == -32000 && e.why == format!("another with its number went out in its place, 0x{}, and this one went to nobody", hex(&keccak256(&at(110)))), "{e:?}");
        assert_eq!(n.given(&[1])[0], [at(110)]);
        assert_eq!((f(&n.tx(&at(100)), "sent"), n.counted(&[110])), ("null", vec![true]));
    }

    /// (Found by a review: a node was given it when the session had time for it again, by then it had been told as refused.)
    #[test]
    fn what_waits_behind_a_question_does_not_go_after_it_was_refused() {
        let (n, raw, over) = (net(&[69, 70], &[]), mine(9), Arc::new(AtomicBool::new(false)));
        let other = Draft { value: 6, ..Draft::default() }.signed(&key(ME));
        (0..10).for_each(|_| _ = n.next(&[], &[]));
        n.pending();
        n.nodes[1].hang_up();
        n.sessions(1);
        n.busy(&over);
        std::thread::scope(|s| {
            let first = s.spawn(|| n.send(&raw));
            until(|| each(&n.tx(&raw), "is") == ["going"]);
            // (the other session is asked for the block)
            n.nodes[1].back();
            n.sessions(2);
            n.next(&[(ME, 10)], &[&other]);
            assert_eq!(n.send(&raw).unwrap_err().0, -32000);
            over.store(true, Relaxed);
            assert_eq!(first.join().unwrap().unwrap_err(), (-32010, LATELY.into()));
        });
        n.given(&[0, 0]);
        assert_eq!(each(&n.said(&raw), "is")[0], "lost");
    }

    /// (Found by a review: it was told that there is no session with a node; and which one had used its number was forgotten.)
    #[test]
    fn one_whose_number_a_block_uses_while_it_waits_for_its_turn_is_told_by_which() {
        for raised in [false, true] {
            let (n, over) = (net(&[69, 70], &[]), Arc::new(AtomicBool::new(false)));
            n.pending();
            n.nodes[1].hang_up();
            n.sessions(1);
            let other = if raised { at(100) } else { Draft { value: 6, ..Draft::default() }.signed(&key(ME)) };
            if raised {
                assert!(n.send(&other).is_ok());
            }
            n.busy(&over);
            std::thread::scope(|s| {
                let sent = s.spawn(|| n.ask("eth_sendRawTransaction", &data(&at(110))));
                until(|| each(&n.tx(&at(110)), "is") == ["going"]);
                n.nodes[1].back();
                n.sessions(2);
                n.next(&[(ME, 10)], &[&other]);
                over.store(true, Relaxed);
                let e = sent.join().unwrap().unwrap_err();
                let known = e.data.unwrap();
                assert_eq!((e.code, &e.why[..]), (-32000, "nonce too low: next nonce 10, tx nonce 9"));
                assert_eq!([f(&known, "next_nonce"), f(&known, "used_by")], ["10", &data(&keccak256(&other))]);
            });
            n.given(&[raised as usize, 0]);
            assert_eq!(f(&n.tx(&at(110)), "replaced_by"), data(&keccak256(&other)));
        }
    }

    /// (Found by a review: `pending` said 10, and what was signed with that never came into a block.)
    #[test]
    fn whoever_lets_his_own_account_take_on_code_uses_one_number_more_and_has_one_out_at_a_time() {
        let n = net(&[69], &[]);
        assert!(n.send(&lets(9, 100, &[10])).is_ok());
        assert_eq!(n.pending(), "\"0xb\"");
        for raw in [mine(10), mine(11)] {
            let e = n.send(&raw).unwrap_err();
            assert!(e.0 == -32010 && e.1.starts_with("in-flight transaction limit reached for delegated accounts"), "{e:?}");
        }
        // another in its place goes; and of its authorizations those count whose number is the next as it runs
        assert!(n.send(&lets(9, 110, &[9, 10, 12, 11])).is_ok());
        assert_eq!(n.pending(), "\"0xc\"");
        n.next(&[(ME, 12)], &[&lets(9, 110, &[9, 10, 12, 11])]);
        // beside one other of his it goes, and beside two it does not
        assert!(n.send(&mine(12)).is_ok() && n.send(&lets(13, 100, &[14])).is_ok());
        assert_eq!((n.pending(), n.send(&mine(15)).unwrap_err().0), ("\"0xf\"".into(), -32010));
        n.next(&[(ME, 15)], &[&mine(12), &lets(13, 100, &[14])]);
        assert!(n.send(&mine(15)).is_ok() && n.send(&mine(16)).is_ok());
        let e = n.send(&lets(17, 100, &[18])).unwrap_err();
        assert!(e.0 == -32010 && e.1.starts_with("authority already reserved: "), "{e:?}");
        // (somebody else's authorization is none of his)
        let others = Draft { kind: 4, nonce: 17, gas: 200_000, sets: offer::draft::list(&[crate::txs::testing::authorizes(&key(33), 1, 18)]), ..Draft::default() }.signed(&key(ME));
        assert!(n.send(&others).is_ok() && n.pending() == "\"0x12\"");
    }

    /// (Found by a review: he was told to wait until the later one is in a block, which waits for this.)
    #[test]
    fn one_whose_blocks_are_over_goes_again_beside_one_that_brings_an_authorization() {
        let n = net(&[69], &[]);
        assert!(n.send(&at(100)).is_ok());
        (0..5).for_each(|_| _ = n.next(&[], &[]));
        assert!(n.send(&lets(10, 100, &[11])).is_ok());
        (5..BLOCKS).for_each(|_| _ = n.next(&[], &[]));
        assert_eq!((f(&n.tx(&at(100)), "counted"), &n.pending()[..]), ("false", "\"0x9\""));
        assert!(n.send(&at(110)).is_ok());
        assert_eq!(n.pending(), "\"0xc\"");
        // (one more is one too many)
        assert!(n.send(&mine(12)).unwrap_err().1.starts_with("in-flight transaction limit reached"));
        // the same again, too
        let n = net(&[69], &[]);
        assert!(n.send(&at(100)).is_ok());
        (0..5).for_each(|_| _ = n.next(&[], &[]));
        assert!(n.send(&lets(10, 100, &[11])).is_ok());
        (5..BLOCKS).for_each(|_| _ = n.next(&[], &[]));
        assert!(n.send(&at(100)).is_ok() && n.pending() == "\"0xc\"");
    }

    /// (Found by a review: it was told as taken, and Geth takes none beside two that it has.)
    #[test]
    fn what_nodes_may_have_of_a_sender_stands_against_his_authorization_though_it_counts_no_more() {
        let n = net(&[69], &[]);
        assert!(n.send(&at(100)).is_ok() && n.send(&mine(10)).is_ok());
        (0..BLOCKS).for_each(|_| _ = n.next(&[], &[]));
        assert_eq!(n.pending(), "\"0x9\"");
        let e = n.send(&lets(9, 110, &[10])).unwrap_err();
        assert!(e.0 == -32010 && e.1.starts_with("authority already reserved: "), "{e:?}");
        assert!(n.send(&at(110)).is_ok());
        // where it is the only one of his it takes its place
        let n = net(&[69], &[]);
        assert!(n.send(&at(100)).is_ok());
        (0..BLOCKS).for_each(|_| _ = n.next(&[], &[]));
        assert!(n.send(&lets(9, 110, &[10])).is_ok() && n.pending() == "\"0xb\"");
    }

    /// (Found by a review: it was judged by the block that was the newest when it came. While that was waited for the chain had turned, and the
    /// newest block stood on one that has it.)
    #[test]
    fn one_that_waits_while_the_chain_turns_is_judged_by_the_newest_block() {
        let n = net(&[69], &[]);
        (0..10).for_each(|_| _ = n.next(&[], &[]));
        assert!(n.send(&at(100)).is_ok() && n.send(&at(110)).is_ok());
        n.add(&[(ME, 10)], &[&at(110)]);
        n.head();
        n.s.calls.wake();
        n.pending();
        n.nodes[0].told();
        n.nodes[0].away.store(2000, Relaxed);
        std::thread::scope(|s| {
            let pass = s.spawn(|| n.s.pass(&mut n.line.lock().unwrap()));
            until(|| n.nodes[0].told().iter().any(|a| matches!(a, Asked::Body(_))));
            // (the other counts in its place, so it is looked at anew)
            let sent = s.spawn(|| n.send(&at(100)));
            n.callers(&at(100), 1);
            std::thread::sleep(Duration::from_millis(100));
            assert!(!sent.is_finished() && !pass.is_finished());
            n.leave(1);
            n.add(&[(ME, 10)], &[&at(100)]);
            n.add(&[(ME, 10)], &[]);
            n.head();
            n.s.calls.wake();
            pass.join().unwrap();
            n.nodes[0].away.store(0, Relaxed);
            until(|| n.s.pass(&mut n.line.lock().unwrap()));
            assert_eq!(sent.join().unwrap(), Ok(data(&keccak256(&at(100)))));
        });
        assert_eq!((f(&n.tx(&at(100)), "block"), n.send(&at(110)).unwrap_err().0), ("1011", -32000));
    }

    /// (Found by a review, in the three tests that follow. Whoever is told that it is refused may have sent it before, and given up waiting: what
    /// came of that went out when its turn had come.)
    #[test]
    fn one_that_waited_for_a_proof_while_the_same_was_refused_goes_out_no_more() {
        let ((n, heard, go), raw) = (net_and_no(), mine(9));
        n.alone();
        std::thread::scope(|s| {
            let first = s.spawn(|| n.send(&raw));
            until(|| heard.lock().unwrap().len() == 1);
            n.add(&[], &[]);
            n.head();
            n.s.calls.wake();
            // (his account by the newest block is asked of nodes, and there is none)
            let second = s.spawn(|| n.send(&raw));
            n.callers(&raw, 2);
            assert!(!second.is_finished() && !first.is_finished());
            go.store(true, Relaxed);
            assert_eq!(first.join().unwrap().unwrap_err().0, -32000);
            assert!(!second.is_finished());
            n.back();
            assert_eq!(second.join().unwrap().unwrap_err(), (-32010, LATELY.into()));
        });
        n.given(&[0]);
        assert_eq!((f(&n.tx(&raw), "sent"), &n.pending()[..]), ("null", "\"0x9\""));
        // sent anew it goes
        assert!(n.send(&raw).is_ok());
        n.given(&[1]);
    }

    #[test]
    fn what_comes_later_in_a_list_goes_out_no_more_if_it_was_refused_meanwhile() {
        one_behind_another(|n, first, second| rpc::reply(&format!("[{first},{second}]"), &*n.s));
    }

    /// (Found by a review: it counted as having come when the one before it was answered, for it was read only then.)
    #[test]
    fn nor_does_what_was_written_behind_another_over_the_same_connection() {
        one_behind_another(|n, first, second| {
            let door = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().to_string();
            rpc::serve(&door, n.s.clone());
            let (mut c, mut got, mut some) = (std::net::TcpStream::connect(&door).unwrap(), String::new(), [0u8; 4096]);
            c.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
            let of = |b: &str| format!("POST / HTTP/1.1\r\nhost: 127.0.0.1\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{b}", b.len());
            c.write_all((of(first) + &of(second)).as_bytes()).unwrap();
            while got.matches("\"jsonrpc\"").count() < 2 || !got.ends_with('}') {
                let k = c.read(&mut some).unwrap();
                assert!(k > 0, "{got}");
                got += std::str::from_utf8(&some[..k]).unwrap();
            }
            let bodies: Vec<&str> = got.split("\r\n\r\n").skip(1).map(|b| b.split("HTTP/1.1").next().unwrap()).collect();
            format!("[{}]", bodies.join(","))
        });
    }

    /// Two are sent, the second behind the first, as `both` has it, and it is told what comes back as a list. While the first waits whoever wrote them
    /// gives up, sends the second by itself, and is told that it is refused.
    fn one_behind_another(both: impl Fn(&Net, &str, &str) -> String + Sync) {
        // (a builder who says no to the second at once, and yes to the first when he may)
        let go = Arc::new(AtomicBool::new(false));
        let (l, no, may) = (std::net::TcpListener::bind("127.0.0.1:0").unwrap(), data(&mine(10)), go.clone());
        let url = format!("http://{}", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                let (no, may) = (no.clone(), may.clone());
                std::thread::spawn(move || {
                    let mut b = Vec::new();
                    while let Some((_, body)) = question(&mut s, &mut b) {
                        let refuses = body.contains(&no);
                        while !refuses && !may.load(Relaxed) {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        let says = if refuses { NO } else { "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":\"0x00\"}" };
                        let _ = s.write_all(format!("HTTP/1.1 200 so\r\ncontent-length: {}\r\n\r\n{says}", says.len()).as_bytes());
                    }
                });
            }
        });
        let n = net(&[69], &[url]);
        n.alone();
        let ask = |raw: &[u8]| format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"eth_sendRawTransaction\",\"params\":[{}]}}", data(raw));
        std::thread::scope(|s| {
            let list = s.spawn(|| both(&n, &ask(&mine(9)), &ask(&mine(10))));
            until(|| each(&n.tx(&mine(9)), "is") == ["going"]);
            assert_eq!(n.send(&mine(10)).unwrap_err().0, -32000);
            n.back();
            go.store(true, Relaxed);
            let told = list.join().unwrap();
            let [first, second] = &rpc::elements(&told)[..] else { panic!("{told}") };
            assert!(rpc::member(first, "result").is_some() && f(f(second, "error"), "code") == "-32010", "{told}");
        });
        assert_eq!((f(&n.tx(&mine(10)), "sent"), &n.pending()[..]), ("null", "\"0xa\""));
        n.next(&[], &[]);
        assert_eq!(n.given(&[1])[0], [mine(9)]);
    }

    /// Two of one sender, the second of them twice, all while his account is being proved.
    #[test]
    fn whatever_order_they_come_in_one_that_is_told_as_refused_does_not_go_out_for_another() {
        for _ in 0..12 {
            let n = net(&[69], &[]);
            n.nodes[0].away.store(60, Relaxed);
            std::thread::scope(|s| {
                let later = |ms: u64| std::thread::sleep(Duration::from_millis(ms));
                let old = s.spawn(|| n.send(&mine(10)));
                later(10);
                let before = s.spawn(|| n.send(&mine(9)));
                later(10);
                let again = s.spawn(|| n.send(&mine(10)));
                let (old, before, again) = (old.join().unwrap(), before.join().unwrap(), again.join().unwrap());
                assert!(before.is_ok() && !(old.is_ok() && again.as_ref().is_err_and(|e| e.0 == -32000)), "{old:?} {again:?}");
            });
        }
    }

    /// (Found by a review: the chain had another block by then, and that had the one that was told as refused.)
    #[test]
    fn who_used_a_number_is_told_by_the_chain_as_it_is_now() {
        let n = net(&[69], &[]);
        (0..10).for_each(|_| _ = n.next(&[], &[]));
        assert!(n.send(&at(100)).is_ok() && n.send(&at(110)).is_ok());
        n.next(&[(ME, 10)], &[&at(110)]);
        assert_eq!(n.send(&at(100)).unwrap_err(), (-32000, "nonce too low: next nonce 10, tx nonce 9".into()));
        n.leave(1);
        n.add(&[(ME, 10)], &[&at(100)]);
        n.head();
        // (it is waited for a moment whether that is found out)
        let t = Instant::now();
        assert_eq!((n.send(&at(100)).unwrap_err().0, t.elapsed() >= SOON), (-32007, true));
        n.s.calls.wake();
        assert!(n.s.pass(&mut n.line.lock().unwrap()));
        assert_eq!((n.send(&at(100)), f(&n.tx(&at(100)), "block")), (Ok(data(&keccak256(&at(100)))), "1011"));
        assert_eq!(n.send(&at(110)).unwrap_err().0, -32000);
    }

    /// (Found by a review: it was told as if somebody else had used the number for certain.)
    #[test]
    fn where_older_blocks_were_not_looked_at_that_is_told() {
        let (n, raw) = (net(&[69], &[]), mine(9));
        assert!(n.send(&raw).is_ok());
        n.add(&[(ME, 10)], &[&raw]);
        (0..LINE).for_each(|_| n.add(&[(ME, 10)], &[]));
        n.apply();
        let told = n.tx(&raw);
        assert_eq!([f(&told, "block"), f(&told, "counted"), f(&told, "replaced_by")], ["null", "false", "null"]);
        assert!(f(&told, "why").contains("Older ones were not looked at, and it may be in one of them itself"), "{told}");
        assert_eq!(n.send(&raw).unwrap_err().0, -32007);
        // nor is it known where the last block that was looked at had another, or itself: the chain may have left that one. (Here it has,
        // and the one in its place has the other of the two. The oldest block that is looked at names the one before it, or one between)
        for more in [LINE, LINE + 1] {
            let n = net(&[69], &[]);
            assert!(n.send(&at(100)).is_ok() && n.send(&at(110)).is_ok());
            n.next(&[(ME, 10)], &[&at(110)]);
            assert_eq!((f(&n.tx(&at(110)), "block"), n.send(&at(100)).unwrap_err().0), ("1001", -32000));
            n.leave(1);
            n.add(&[(ME, 10)], &[&at(100)]);
            (0..more).for_each(|_| n.add(&[(ME, 10)], &[]));
            n.apply();
            for raw in [at(100), at(110)] {
                let told = n.tx(&raw);
                assert!(f(&told, "why").contains("Older ones were not looked at") && [f(&told, "block"), f(&told, "replaced_by")] == ["null"; 2], "{more}: {told}");
                assert_eq!(n.send(&raw).unwrap_err().0, -32007);
            }
        }
    }

    /// (Found by a review: a relay may pass it on first, and say no afterwards.)
    #[test]
    fn a_node_that_tells_of_it_while_a_builder_thinks_has_it() {
        let ((n, heard, go), raw) = (net_and_no(), mine(9));
        n.alone();
        std::thread::scope(|s| {
            let sent = s.spawn(|| n.send(&raw));
            until(|| heard.lock().unwrap().len() == 1);
            n.back();
            n.nodes[0].tell(&[keccak256(&raw)]);
            until(|| !n.s.looked.told(&keccak256(&raw)).is_empty());
            go.store(true, Relaxed);
            assert_eq!(sent.join().unwrap(), Ok(data(&keccak256(&raw))));
        });
        assert_eq!((each(&n.tx(&raw), "is"), &n.pending()[..]), (vec!["refused".to_string(), "silent".into()], "\"0xa\""));
    }

    /// (Found by a review: he is asked once more where it goes out again, and the first question may be with him still.)
    #[test]
    fn an_answer_that_comes_late_is_of_the_time_that_it_was_asked_for() {
        let (n, raw) = (net(&[69], &[nobody()]), mine(9));
        assert!(n.send(&raw).is_ok());
        n.said(&raw);
        let (hash, at) = (keccak256(&raw), n.at(&raw));
        let says = |at: u64, is: Is| {
            Hand::of(&n.s.out, vec![(hash, at)], To::Named(0), 0).says(is);
            let once = n.book().all[&hash].once;
            (each(&n.tx(&raw), "is")[1].clone(), once)
        };
        n.book().all.get_mut(&hash).unwrap().places[1].is = Is::Going;
        assert_eq!(says(at - 1, Is::Refused("no".into())), ("going".into(), false));
        assert_eq!(says(at - 1, Is::Unsure("so".into())), ("going".into(), true));
        assert_eq!(says(at, Is::Unsure("so".into())), ("unsure".into(), true));
        assert_eq!(says(at - 1, Is::Took(0.0)), ("taken".into(), true));
    }

    /// The example that Flashbots' library is held to (its key is printed in a book).
    #[test]
    fn who_asks_is_said_as_flashbots_library_says_it() {
        let key = SecretKey::from_slice(&unhex::<32>("0xfad9c8855b740a0b7ed4c221dbad0f33a83a49cad6b3fe8d5817ac83d38b6a19").unwrap()).unwrap();
        let says = "0x96216849c49358b10257cb55b28ea603c874b05e:0x1446053488f02d460c012c84c4091cd5054d98c6cfca01b65f6c1a72773e80e60b8a4931aeee7ed18ce3adb45b2107e8c59e25556c1f871a8334e30e5bddbed21c";
        assert_eq!(signature(&key, "Hello"), says);
    }

    #[test]
    fn one_that_nobody_takes_is_as_if_it_had_not_gone() {
        let no = builder(200, NO);
        let alone = |to: &[String]| {
            // (one of the same number goes first; then every session ends)
            let n = net(&[69], to);
            assert!(n.send(&at(100)).is_ok());
            n.said(&at(100));
            n.nodes[0].hang_up();
            n.sessions(0);
            n
        };
        let n = alone(&[]);
        assert_eq!(n.send(&at(110)).unwrap_err().0, -32006);
        assert_eq!((f(&n.tx(&at(110)), "sent"), f(&n.tx(&at(100)), "counted"), f(&n.tx(&at(100)), "why")), ("null", "true", "null"), "the one before it goes on");
        let n = alone(std::slice::from_ref(&no.0));
        let e = n.send(&at(110)).unwrap_err();
        assert!(e.0 == -32000 && e.1.ends_with("/..: transaction type not supported"), "{e:?}");
        assert_eq!((f(&n.tx(&at(110)), "sent"), f(&n.tx(&at(100)), "counted")), ("null", "true"));
        // where one gave no answer it may be out: it is followed, and tried again when it is sent again
        let n = alone(&[no.0.clone(), nobody()]);
        for _ in 0..2 {
            let e = n.ask("eth_sendRawTransaction", &data(&at(110))).unwrap_err();
            let said = e.data.unwrap();
            assert!(e.code == -32007 && !e.why.contains("not supported") && said.contains("/..: transaction type not supported") && !said.contains("0123456789abcdef"), "{} {said}", e.why);
            assert_eq!(f(&said, "hash"), data(&keccak256(&at(110))));
            assert_eq!((f(&n.tx(&at(110)), "counted"), f(&n.tx(&at(110)), "taken_after_ms"), f(&n.tx(&at(100)), "counted")), ("true", "null", "false"));
        }
        assert!(n.s.say().starts_with("{\"out\":1,\"taken\":1,\"refused\":0,"), "{}", n.s.say());
        // whoever was kept silent is given it, should those that were to have it be gone
        let n = net(&[69, 70, 71], &[]);
        assert!(n.send(&mine(9)).is_ok());
        n.given(&[1, 1, 0]);
        let hash = keccak256(&at(110));
        assert!(n.send(&at(110)).is_ok());
        n.said(&at(110));
        for p in n.book().all.get_mut(&hash).unwrap().places.iter_mut().filter(|p| p.is != Is::Silent) {
            p.is = Is::Lost;
        }
        n.book().all.get_mut(&hash).unwrap().took = None;
        n.nodes[..2].iter().for_each(|x| x.hang_up());
        n.sessions(1);
        assert!(n.s.took(&hash, n.at(&at(110)), 9, Instant::now() + Duration::from_secs(5)).is_ok());
        n.given(&[1, 1, 1]);
    }

    /// (Found by a review: programs wait for ten seconds, and the door goes on for thirty. Whoever asked in between was told that it did not go, and
    /// paid once more; and then it went.)
    #[test]
    fn one_that_is_being_sent_is_not_told_as_one_that_did_not_go() {
        let n = net(&[69], &[]);
        // (without a session its sender's account is not to be had: it is waited for)
        n.nodes[0].hang_up();
        n.sessions(0);
        assert_eq!((f(&n.tx(&mine(9)), "sent"), f(&n.tx(&mine(9)), "why")), ("null", "null"));
        std::thread::scope(|s| {
            let sent = s.spawn(|| n.send(&mine(9)));
            until(|| f(&n.tx(&mine(9)), "why") == text(SENDS));
            assert_eq!((f(&n.tx(&mine(9)), "sent"), f(&n.tx(&mine(9)), "counted")), ("null", "false"));
            // whoever waits for what becomes of it waits for this too
            let waits = s.spawn(|| n.ask("shard_tx", &format!("{},15000", data(&keccak256(&mine(9))))).unwrap());
            std::thread::sleep(Duration::from_millis(50));
            assert!(!waits.is_finished() && !sent.is_finished());
            n.back();
            assert!(sent.join().unwrap().is_ok());
            n.next(&[(ME, 10)], &[&mine(9)]);
            assert_eq!(f(&waits.join().unwrap(), "block"), "1001");
        });
        // one that is refused then is as any that did not go: nothing of its being sent is left
        assert!(n.send(&mine(12)).is_err() && n.book().sends.is_empty());
        assert_eq!((f(&n.tx(&mine(12)), "sent"), f(&n.tx(&mine(12)), "why")), ("null", "null"));
    }

    /// (Found by a review, at the door of the rollups: whoever is told that one is refused signs another in its place, and pays twice
    /// if the first comes into a block after all.)
    #[test]
    fn what_may_have_been_taken_once_is_not_told_as_refused_whatever_is_said_of_it_later() {
        let no = |m: &str| format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{{\"code\":-32000,\"message\":\"{m}\"}}}}");
        let nobody_but = |says: &[String]| {
            let b = builder(200, &says.join("\n"));
            let n = net(&[69], std::slice::from_ref(&b.0));
            // (what is to be known of me is proved while there is a node to ask)
            assert_eq!(n.pending(), "\"0x9\"");
            n.nodes[0].hang_up();
            n.sessions(0);
            (n, b.1)
        };
        // refused in words that are known to say so: it has not gone, and its number is free
        let (n, _heard) = nobody_but(&[no("intrinsic gas too low")]);
        assert_eq!(n.send(&mine(9)).unwrap_err().0, -32000);
        assert_eq!((f(&n.tx(&mine(9)), "sent"), &n.pending()[..]), ("null", "\"0x9\""));
        // in words that may say anything, with the same code; then, sent again, in known ones: they are said of the second time
        let (n, heard) = nobody_but(&[no("upstream closed the connection"), no("intrinsic gas too low")]);
        for (words, times) in [("upstream closed the connection", 1), ("intrinsic gas too low", 2), ("intrinsic gas too low", 2)] {
            let e = n.ask("eth_sendRawTransaction", &data(&mine(9))).unwrap_err();
            assert!(e.code == -32007 && e.data.as_ref().unwrap().contains(words) && !e.why.contains(words), "{e:?}");
            assert_eq!((f(&n.tx(&mine(9)), "counted"), &n.pending()[..], heard.lock().unwrap().len()), ("true", "\"0xa\"", times), "it is on its way, and who said no is asked no more");
        }
        // (nor is his place told as one that has it not)
        let told = n.tx(&mine(9));
        assert_eq!((each(&told, "is"), each(&told, "said")), (vec!["unsure".to_string()], vec!["intrinsic gas too low".to_string()]));
        // he knows a block that has its number. (That is not handed on in his words: programs would sign another for them)
        let (n, _heard) = nobody_but(&[no("Nonce too low: next nonce 10, tx nonce 9")]);
        assert_eq!(n.send(&mine(9)).unwrap_err().0, -32007);
        let e = n.ask("eth_sendRawTransaction", &data(&mine(9))).unwrap_err();
        assert!(f(e.data.as_ref().unwrap(), "said").contains("/..: its number is used: next nonce 10, tx nonce 9"), "{e:?}");
    }

    /// (Found by a review: a node that begins has the last block of its ring for its head, however old that is.)
    #[test]
    fn while_the_head_is_not_of_the_present_nothing_is_taken() {
        let n = net(&[69], &[]);
        let next = |late: u64| {
            n.chain.lock().unwrap().late = late;
            n.next(&[], &[]);
        };
        next(OLD + 60);
        let pending = || n.ask("eth_getTransactionCount", &format!("{},\"pending\"", data(&address_of(&key(ME))))).map_err(|e| (e.code, e.why));
        for e in [n.send(&mine(9)).unwrap_err(), pending().unwrap_err()] {
            assert!(e.0 == -32002 && e.1.starts_with("the newest block here, 1001, is 1"), "{e:?}");
        }
        n.given(&[0]);
        next(0);
        assert_eq!(pending(), Ok("\"0x9\"".into()));
        assert!(n.send(&mine(9)).is_ok());
    }

    /// (Found by a review: whoever sends waited for the network without being counted among those who do.)
    #[test]
    fn who_sends_is_counted_among_those_who_wait_and_finds_a_place_when_calls_have_the_others() {
        let n = net(&[69], &[]);
        let pending = || n.ask("eth_getTransactionCount", &format!("{},\"pending\"", data(&address_of(&key(ME))))).map_err(|e| e.code);
        // as many as may wait for calls
        let mut all: Vec<_> = std::iter::from_fn(|| n.s.calls.place(0).ok()).collect();
        assert!(all.len() == 16 && n.s.calls.place(0).is_err() && pending().is_ok() && n.send(&mine(9)).is_ok());
        all.extend((0..SENDING).map(|_| n.s.calls.place(SENDING).ok().unwrap()));
        assert_eq!((pending(), n.send(&mine(10)).unwrap_err().0), (Err(-32010), -32010));
        // (what needs no proof is told as ever)
        assert_eq!((n.send(&mine(9)), f(&n.tx(&mine(9)), "counted")), (Ok(data(&keccak256(&mine(9)))), "true"));
        all.pop();
        assert!(pending().is_ok() && n.send(&mine(10)).is_ok());
        drop(all);
        assert!(n.s.calls.place(0).is_ok(), "each gives its place back");
    }

    /// (Found by a review: each transaction had a thread of its own for each builder, and a process may have only so many.)
    #[test]
    fn a_builder_who_takes_his_time_is_given_a_few_at_a_time_and_all_of_them() {
        let go = Arc::new(AtomicBool::new(false));
        let slow = builder_who_waits(200, "{\"result\":1}", go.clone());
        let (n, last) = (net(&[69], &[slow.0]), 9 + OF_ONE as u64);
        // (a node takes each at once: nobody waits for the builder)
        assert!((9..last).all(|i| n.send(&mine(i)).is_ok()));
        let asked = || slow.1.lock().unwrap().len();
        until(|| asked() == AT_ONCE);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!((asked(), n.s.to[0].1.lock().unwrap().new.len()), (AT_ONCE, OF_ONE - AT_ONCE));
        assert!((9..last).all(|i| each(&n.tx(&mine(i)), "is") == ["taken", "going"]));
        // (what he is asked for again waits behind all that he has not heard of)
        let old = n.book().all[&keccak256(&mine(9))].goods.clone().unwrap();
        for again in [true, false] {
            n.s.offer(0, old.clone(), Hand::of(&n.s.out, vec![(keccak256(&mine(9)), n.at(&mine(9)))], To::Named(0), 0), again);
            let g = n.s.to[0].1.lock().unwrap();
            assert_eq!((g.new.len(), g.again.len()), (OF_ONE - AT_ONCE + !again as usize, 1));
        }
        go.store(true, Relaxed);
        until(|| (9..last).all(|i| each(&n.tx(&mine(i)), "is") == ["taken", "taken"]));
        until(|| asked() == OF_ONE + 2);
        // over no more connections than there are threads
        let from: std::collections::HashSet<String> = slow.1.lock().unwrap().iter().map(|q| q.0.lines().last().unwrap().to_string()).collect();
        assert_eq!(from.len(), AT_ONCE);
        // whoever gave them has gone, and the next is given by another
        until(|| n.s.to[0].1.lock().unwrap().at == 0);
        n.next(&[(ME, last)], &[]);
        assert!(n.send(&mine(last)).is_ok());
        until(|| each(&n.tx(&mine(last)), "is") == ["taken", "taken"]);
    }

    /// (Found by a review: a builder who was silent for an hour was asked for all that had waited for him since, before anything new.)
    #[test]
    fn what_has_come_to_its_end_while_it_waited_for_a_builder_does_not_go_to_him() {
        let go = Arc::new(AtomicBool::new(false));
        let slow = builder_who_waits(200, "{\"result\":1}", go.clone());
        let (n, last) = (net(&[69], &[slow.0]), 9 + AT_ONCE as u64 + 2);
        assert!((9..=last).all(|i| n.send(&mine(i)).is_ok()));
        let asked = || slow.1.lock().unwrap().len();
        until(|| asked() == AT_ONCE);
        // all but the last are in the next block: two of them wait for him, and so does the last
        let had: Vec<Vec<u8>> = (9..last).map(mine).collect();
        n.next(&[(ME, last)], &had.iter().map(|t| &t[..]).collect::<Vec<_>>());
        go.store(true, Relaxed);
        assert_eq!(each(&n.said(&mine(last)), "is"), ["taken", "taken"]);
        assert_eq!((each(&n.said(&mine(last - 1)), "is"), asked()), (vec!["taken".to_string(), "lost".into()], AT_ONCE + 1));
        // (and what goes to him for the first time goes before what he is asked for again)
        let (goods, mut q) = (n.book().all[&keccak256(&mine(last))].goods.clone().unwrap(), Queue::default());
        q.again.push_back((goods.clone(), Hand::of(&n.s.out, vec![], To::Named(1), 0)));
        q.new.push_back((goods, Hand::of(&n.s.out, vec![], To::Named(2), 0)));
        assert_eq!([(); 3].map(|_| q.next().map(|x| x.1.to.0)), [Some(To::Named(2)), Some(To::Named(1)), None]);
    }

    #[test]
    fn many_who_send_the_same_at_once_send_it_once() {
        let (n, raw) = (net(&[69, 72], &[]), mine(9));
        std::thread::scope(|s| (0..8).for_each(|_| _ = s.spawn(|| assert_eq!(n.send(&raw), Ok(data(&keccak256(&raw)))))));
        n.given(&[1, 1]);
        // only so many wait for a block; whoever does not wait is told how it stands
        std::thread::scope(|s| {
            (0..WAITING).for_each(|_| _ = s.spawn(|| assert_eq!(f(&n.ask("shard_tx", &format!("{},1500", data(&keccak256(&raw)))).unwrap(), "block"), "null")));
            until(|| n.s.waiting.load(Relaxed) == WAITING);
            assert_eq!(n.ask("shard_tx", &format!("{},1500", data(&keccak256(&raw)))).unwrap_err().code, -32010);
            assert_eq!(f(&n.tx(&raw), "counted"), "true");
            assert!(n.send(&mine(10)).is_ok(), "who sends does not wait for them");
        });
        assert_eq!(n.s.waiting.load(Relaxed), 0);
    }

    /// The rules are the head's: from the first block that names its access list on they are Amsterdam's.
    #[test]
    fn under_the_next_rules_it_is_held_to_these_and_followed_as_before() {
        let n = net(&[70, 71], &[]);
        let raw = Draft { value: 0, gas: 15_000, ..Draft::default() }.signed(&key(ME));
        assert!(n.send(&raw).unwrap_err().1.starts_with("intrinsic gas too low: have 15000, want 21000"));
        let list = shard_state::bal::write::list(&[]);
        let next = |mine: u64, txs: &[Vec<u8>]| {
            n.chain.lock().unwrap().add_with(&world(&[(ME, mine)]), Some(&list), txs);
            n.apply()
        };
        assert!(next(9, &[]).bal_hash.is_some());
        assert!(n.send(&raw).is_ok());
        n.given(&[1, 1]);
        next(10, &[Draft::default().signed(&key(CODED)), raw.clone()]);
        assert_eq!((f(&n.tx(&raw), "block"), f(&n.tx(&raw), "index")), ("1002", "1"));
    }

    #[test]
    fn the_thread_that_follows_them_is_woken_by_a_new_head() {
        let (n, raw) = (net(&[69], &[]), mine(9));
        assert!(n.send(&raw).is_ok());
        n.add(&[(ME, 10)], &[&raw]);
        // (nobody has the block's transactions yet: they are asked for again)
        n.nodes[0].knows.store(1000, Relaxed);
        n.head();
        n.s.wake();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(f(&n.tx(&raw), "block"), "null");
        n.nodes[0].knows.store(u64::MAX, Relaxed);
        until(|| f(&n.tx(&raw), "block") == "1001");
    }

    #[test]
    fn what_a_builder_says_is_a_yes_a_no_or_neither() {
        let url = "https://a.example/0123456789abcdef";
        let at = |status: u16, code: i32, m: &str| verdict(url, status, &format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{{\"code\":{code},\"message\":{}}}}}", text(m)));
        let of = |code: i32, m: &str| at(200, code, m);
        for yes in ["{\"result\":200,\"error\":null,\"id\":1}", "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":\"0x01\"}", "{\"result\":null}"] {
            assert_eq!(verdict(url, 200, yes), Is::Took(0.0), "{yes}");
        }
        for m in ["already known", "ALREADY_EXISTS: already known", "known transaction: 0x12", "transaction already imported"] {
            assert_eq!(of(-32000, m), Is::Took(0.0), "{m}");
        }
        for (code, m) in [(-32603, "internal error"), (-32005, "rate limited"), (-32000, "context deadline exceeded"), (-32000, "request timed out"), (-32000, "context canceled")] {
            assert_eq!(of(code, m), Is::Unsure(m.into()));
        }
        // (BuilderNet's no's have the code of a failure of its own. A status says nothing of who had it before that)
        for (status, m) in [(400, "Invalid signature"), (403, "Filtered: so"), (500, "Disk full"), (400, "context deadline exceeded")] {
            assert_eq!(at(status, -32603, m), Is::Unsure(m.into()));
        }
        assert!([408, 409, 425, 429, 499, 503].iter().all(|status| at(*status, -32000, "intrinsic gas too low") == Is::Unsure("intrinsic gas too low".into())));
        assert_eq!((at(400, -32000, "intrinsic gas too low"), at(404, -32601, "no")), (Is::Refused("intrinsic gas too low".into()), Is::Refused("no".into())));
        // (some say it in plain words)
        assert_eq!((verdict(url, 400, "already known"), verdict(url, 400, "Nonce too low")), (Is::Took(0.0), Is::Unsure("HTTP 400: Nonce too low".into())));
        assert_eq!((verdict(url, 400, "Intrinsic gas too low"), verdict(url, 200, "intrinsic gas too low")), (Is::Refused("HTTP 400: Intrinsic gas too low".into()), Is::Unsure("HTTP 200: intrinsic gas too low".into())));
        // (found by a review: what takes the certainty away may stand beside the message, in JSON of another shape, or in half of an answer)
        for status in [200, 400] {
            for (with, m) in [("nonce too low", "intrinsic gas too low"), ("already known", "Invalid params"), ("existing txn with same hash", "Invalid params")] {
                let body = format!("{{\"error\":{{\"code\":-32602,\"message\":\"{m}\",\"data\":\"failed: {with}\"}}}}");
                assert_eq!((verdict(url, status, &body), verdict(url, status, &body.replace(with, "so"))), (Is::Unsure(m.into()), Is::Refused(m.into())), "{body}");
            }
            for body in ["{\"message\":\"nonce too low\"}", "{\"success\":false,\"reason\":\"duplicate\"}", "{\"error\":{\"code\":-32000,\"message\":\"intrinsic gas too low, or nonce too low"] {
                assert_eq!(verdict(url, status, body), Is::Unsure(format!("HTTP {status}: {body}")));
            }
            // (nor is one read that is not whole, a list, or says both)
            let whole = "{\"error\":{\"code\":-32602,\"message\":\"intrinsic gas too low\"}}";
            for body in [whole.strip_suffix('}').unwrap().to_string(), format!("[{whole}]"), whole.replacen('{', "{\"result\":\"0x01\",", 1)] {
                assert!(matches!(verdict(url, status, &body), Is::Unsure(_)), "{body}");
            }
            assert!(matches!(verdict(url, status, &whole.replacen('{', "{\"result\":null,", 1)), Is::Refused(_)));
        }
        for (code, m) in [(-32000, "transaction underpriced"), (-32000, "transaction type not supported"), (-32003, "exceeds block gas limit"), (-32601, "no such method")] {
            assert_eq!(of(code, m), Is::Refused(m.into()));
        }
        // with the code of a refusal, and in no words that are known to be one; or its number is used, perhaps by itself; or he goes by
        // another block, which may have it; or others were shown it before he let go of it
        for m in ["invalid signature", "unknown transaction type", "write: broken pipe", "nonce too low", "insufficient funds for transfer", "max fee per gas less than block base fee", "txpool is full"] {
            assert_eq!(of(-32000, m), Is::Unsure(m.into()));
        }
        assert_eq!((at(400, -32603, "nonce too low"), of(-32000, "no /0123456789abcdef here")), (Is::Unsure("nonce too low".into()), Is::Unsure("no .. here".into())));
        // no JSON, or none that says it
        assert_eq!(verdict(url, 401, "who is /0123456789abcdef"), Is::Unsure("HTTP 401: who is ..".into()));
        for (status, body) in [(502, "<html>"), (403, "<html>"), (429, ""), (200, "ok"), (200, "{\"id\":1}"), (200, "{\"result\":1} {}")] {
            assert_eq!(verdict(url, status, body), Is::Unsure(format!("HTTP {status}: {body}")));
        }
        assert_eq!(verdict(url, 200, "{\"error\":\"no such thing\"}"), Is::Unsure("no such thing".into()));
    }

    #[test]
    fn a_line_of_blocks_knows_what_is_on_it_and_what_is_before_it() {
        let l = |n: u8| Link { number: n as u64, hash: [n; 32], parent: [n - 1; 32], txs: EMPTY_ROOT };
        let line = Line { blocks: [l(5), l(6), l(7)].into(), ..Line::default() };
        let has = |n: u8, h: u8| line.has(n as u64, &[h; 32]);
        assert_eq!([has(5, 5), has(7, 7), has(4, 4), has(6, 9), has(4, 9), has(8, 8), has(3, 3)], [Some(true), Some(true), Some(true), Some(false), Some(false), Some(false), None]);
        assert_eq!(Line::default().has(5, &[5; 32]), None);
        assert_eq!([0, 1, 2, 3, 4, 5, 50].map(silent), [0, 0, 0, 1, 1, 2, 2]);
    }
}
