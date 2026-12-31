//! Which of the watched pools a block touched, known from what its maker signed, before anybody is asked for a proof.
//!
//! A pool's words are changed by its own functions alone, and each of these logs what it did: a swap, liquidity put in or taken
//! out. The header of a block, which is signed and comes with it ([`crate::payload`]), has the bloom of all that was logged in the
//! block. A pool whose address (v3), or whose id in the one contract that has them all (v4), is not in the bloom logged nothing:
//! its words are what they were. So it is with most blocks, and it costs nothing to know. A bloom that has them may have them by
//! chance: then the block's receipts say, held to the root of them in the header ([`crate::receipts`]). And these say more: what
//! a swap left (the price, the tick, the liquidity in range), and so which words it wrote.
//!
//! So a view of the next block needs a proof of those words alone, and of none where no pool was touched ([`Known`]).
//!
//! What this rests on beside the header is how the contracts' code is written, which is proved with them and which nobody can
//! change. So it is held to the codes that are known to log whatever they write ([`CODES`]), whatever the list calls a pool. Of v3
//! no word changes without a log. Of v4 one does: the fee of a pool whose hooks set it. So the first word of each pool that may have
//! hooks is asked for each time: only an id that comes of a key without any shows that there are none, whatever fee the list's name for
//! the pool says. A contract that has no way to write at all (one that quotes, say) is as it was as well. Of any other nothing is known
//! here, and it is asked for each time.
//!
//! All the same nothing is taken for granted for long: each contract is proved again now and then though it is known to be as it
//! was, and a pool that is found to have changed unsaid is not taken to be as it was from then on.

use crate::heads::{Heads, Said};
use crate::hex::unhex;
use crate::part::{Address, Known, Moved, Piece, View, Word};
use crate::receipts::{Got, Receipts};
use crate::uni::{i24, Def, Pools, Tokens};
use shard_base::header::Header;
use shard_base::keccak::keccak256;
use shard_net::receipts::{self, Log, Mark};
use shard_state::bal::word;
use shard_state::Contract;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Those codes: Uniswap's v3 pool, PancakeSwap's, and Uniswap's manager of all v4 pools; each by its [`likeness`].
const CODES: [&str; 3] = [
    "625b6d8f5997d0c283ff977419660c618cb36c48553129d0ecbb8c7bcde0c9ca",
    "4ef16dfd4d3a1481e945e15d2579e8fb74f78cc27678875fdee9b06eed2e86ac",
    "a1d857ebc4a1ec6c1d33662732f3a056378b71c5a82a84cb42c692323bbebb48",
];
/// Blocks that are remembered.
const KEPT: usize = 1024;
/// A swap that crosses more places for ticks than this is not followed tick by tick: all that is held of the pool is asked for.
const FAR: i32 = 2000;
/// Nor is a pool that logged more things than this in one block, or of which more words than this are to be asked for by what it logged. (For
/// 0.0002 ETH of gas anybody has a v3 pool say three thousand times that somebody was paid nothing for what he never had, and each time
/// that is five words of which none is held: so many proofs no far side gives, and there would be no view until the block is forgotten.)
const MANY: usize = 1000;
/// Receipts that are on their way are waited for as long after their block was heard as half of them took of late, and so many ms
/// more; and no longer than so. (In the tests who gives them may be slow to wake.)
const MOST: Duration = Duration::from_millis(if cfg!(test) { 5000 } else { 300 });
const MORE: f64 = 40.0;
/// Where a view stands behind blocks whose receipts nobody gave in time they are asked for once more, if it is no more than so many. (More would not all come in the
/// time there is, and those of newer blocks would wait behind them. Then it is only the one right after the view, if that is one of them.)
pub const ONCE_MORE: usize = 5;
/// The receipts of a block that was heard longer ago are not asked for any more.
const LATE: Duration = Duration::from_secs(2);
/// Among so many of the newest blocks it is looked for ones that came after those that follow them.
const BACK: u64 = 64;

/// Each operation of a code: where it is, and what it is. (What a push has behind it is passed over.)
fn operations(code: &[u8]) -> impl Iterator<Item = (usize, u8)> + '_ {
    let mut next = 0;
    std::iter::from_fn(move || {
        let (i, op) = (next, *code.get(next)?);
        next += 1 + if (0x60..=0x7f).contains(&op) { op as usize - 0x5f } else { 0 };
        Some((i, op))
    })
}

/// The hash of a contract's code without what was put into it when it was made: the words of 32 bytes it pushes that begin with
/// twelve zeros (its tokens, its fee, its own address). So the pools of one maker are all alike, on every chain.
pub fn likeness(code: &[u8]) -> Word {
    let mut bare = code.to_vec();
    for (i, _) in operations(code).filter(|x| x.1 == 0x7f) {
        if let Some(w) = bare.get_mut(i + 1..i + 33).filter(|w| w[..12] == [0; 12]) {
            w.fill(0);
        }
    }
    keccak256(&bare)
}

/// Whether a contract has no way to write to its storage, nor to run another's code in its own place: then what it stores is what it
/// stored when it was made. (What nothing leads to is not looked at: after a stop, up to the next place that may be jumped to.)
fn never_writes(code: &[u8]) -> bool {
    let mut dead = false;
    let writes = |(_, op): (usize, u8)| {
        dead = match op {
            0x5b => false,
            0x00 | 0x56 | 0xf3 | 0xfd..=0xff => true,
            _ => dead,
        };
        !dead && matches!(op, 0x55 | 0xf2 | 0xf4)
    };
    // (an account without code may be given one; and what begins so is a mark, not a code)
    code.first().is_some_and(|b| *b != 0xef) && !operations(code).any(writes)
}

/// What a pool's log says of its words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A swap: what the price, the tick and the liquidity in range are after it; and which of its tokens was paid in.
    Swap { sqrt_price: [u8; 20], tick: i32, liquidity: u128, paid: [bool; 2] },
    /// So much liquidity was put between two ticks, or taken from there (less than nothing). (Whose it is: v3.)
    Range { owner: Address, lower: i32, upper: i32, amount: i128 },
    /// Somebody was paid what his liquidity had earned (v3).
    Paid { owner: Address, lower: i32, upper: i32 },
    /// Its fee counters grew without a swap: a loan, a gift.
    Grew,
    /// Its first word was set anew: a share for the protocol; its price at the beginning (v4).
    Set,
    /// What the protocol had earned was paid out (v3).
    Earned,
    /// A log of a kind that is not known here, or says too little: its oracle's memory was made longer, say (v3).
    Other,
}

/// The logs' first topics.
struct Kinds {
    v3: [([u8; 32], Kind); 9],
    v4: [([u8; 32], Kind); 5],
}

#[derive(Clone, Copy)]
enum Kind {
    Swap,
    /// Which word of its data says how much it was; and whether that was taken out.
    Range(usize, bool),
    Paid,
    Grew,
    Set,
    Earned,
}

fn kinds() -> &'static Kinds {
    static KINDS: OnceLock<Kinds> = OnceLock::new();
    let of = |(s, k): (&str, Kind)| (keccak256(s.as_bytes()), k);
    KINDS.get_or_init(|| Kinds {
        v3: [
            ("Swap(address,address,int256,int256,uint160,uint128,int24)", Kind::Swap),
            // (PancakeSwap's says the protocol's share of the fees too)
            ("Swap(address,address,int256,int256,uint160,uint128,int24,uint128,uint128)", Kind::Swap),
            ("Mint(address,address,int24,int24,uint128,uint256,uint256)", Kind::Range(1, false)),
            ("Burn(address,int24,int24,uint128,uint256,uint256)", Kind::Range(0, true)),
            ("Collect(address,address,int24,int24,uint128,uint128)", Kind::Paid),
            ("Flash(address,address,uint256,uint256,uint256,uint256)", Kind::Grew),
            ("SetFeeProtocol(uint8,uint8,uint8,uint8)", Kind::Set),
            ("SetFeeProtocol(uint32,uint32,uint32,uint32)", Kind::Set),
            ("CollectProtocol(address,address,uint128,uint128)", Kind::Earned),
        ]
        .map(of),
        v4: [
            ("Swap(bytes32,address,int128,int128,uint160,uint128,int24,uint24)", Kind::Swap),
            ("ModifyLiquidity(bytes32,address,int24,int24,int256,bytes32)", Kind::Range(2, false)),
            ("Donate(bytes32,address,uint256,uint256)", Kind::Grew),
            ("Initialize(bytes32,address,address,uint24,int24,address,uint160,int24)", Kind::Set),
            ("ProtocolFeeUpdated(bytes32,uint24)", Kind::Set),
        ]
        .map(of),
    })
}

impl Event {
    /// What a log says of the pool `d`. None: it is not of this pool.
    pub fn of(d: &Def, l: &Log) -> Option<Event> {
        if *l.address != d.holder || d.v4 && l.topics.get(1) != Some(&&d.id) {
            return None;
        }
        let all: &[([u8; 32], Kind)] = if d.v4 { &kinds().v4 } else { &kinds().v3 };
        let kind = l.topics.first().and_then(|t| all.iter().find(|k| k.0 == **t)).map(|k| k.1);
        Some(kind.and_then(|k| Event::read(d.v4, k, l)).unwrap_or(Event::Other))
    }

    /// Whether it is one after which the price, the tick, or the liquidity may be another. (Who takes out nothing only has his fees
    /// counted.)
    fn moves(&self) -> bool {
        matches!(self, Event::Swap { .. }) || matches!(self, Event::Range { amount, .. } if *amount != 0)
    }

    /// A pool's words with what this left in them of the price, the tick, the liquidity in range. (Not its fee counters: no log says
    /// these.) What was put into it since the last swap counts, or was taken out: a swap's log says only what there was at that time.
    pub fn put(&self, d: &Def, c: &mut Contract) {
        let mut first = c.slot(&d.words[0]);
        match self {
            Event::Swap { sqrt_price, tick, liquidity, .. } => {
                first[9..12].copy_from_slice(&tick.to_be_bytes()[1..]);
                first[12..].copy_from_slice(sqrt_price);
                c.set_slot(&d.words[0], &first);
                c.set_slot(&d.words[3], &word(&liquidity.to_be_bytes()));
            }
            // (it counts from its lower tick on, and up to its upper one, which is not of it)
            Event::Range { lower, upper, amount, .. } if (*lower..*upper).contains(&i24(&first[9..12])) => {
                let has = u128::from_be_bytes(c.slot(&d.words[3])[16..].try_into().unwrap());
                if let Some(has) = has.checked_add_signed(*amount) {
                    c.set_slot(&d.words[3], &word(&has.to_be_bytes()));
                }
            }
            _ => {}
        }
    }

    fn read(v4: bool, kind: Kind, l: &Log) -> Option<Event> {
        let word = |i: usize| -> Option<Word> { l.data.get(32 * i..32 * (i + 1))?.try_into().ok() };
        let topic = |i: usize| l.topics.get(i).map(|t| **t);
        let tick = |w: Word| i24(&w[29..]);
        // (no pool has more than this has room for)
        let signed = |w: Word| {
            let x = i128::from_be_bytes(w[16..].try_into().unwrap());
            w[..16].iter().all(|b| *b == if x < 0 { 0xff } else { 0 }).then_some(x)
        };
        Some(match kind {
            Kind::Swap => {
                let (a, b, l) = (word(0)?, word(1)?, word(3)?);
                // (v3 says what the pool got; v4 what who swapped got)
                let paid = |w: Word| w != [0; 32] && (w[0] & 0x80 != 0) == v4;
                Event::Swap { sqrt_price: word(2)?[12..].try_into().unwrap(), tick: tick(word(4)?), liquidity: u128::from_be_bytes(l[16..].try_into().unwrap()), paid: [paid(a), paid(b)] }
            }
            // (v4's position is of whoever sent it, and of a word he chose; no such word is taken for one of the pool's own)
            Kind::Range(at, _) if v4 => Event::Range { owner: [0; 20], lower: tick(word(0)?), upper: tick(word(1)?), amount: signed(word(at)?)? },
            Kind::Range(..) | Kind::Paid => {
                let (owner, lower, upper) = (topic(1)?[12..].try_into().unwrap(), tick(topic(2)?), tick(topic(3)?));
                let Kind::Range(at, out) = kind else { return Some(Event::Paid { owner, lower, upper }) };
                let amount = signed(word(at)?)?;
                Event::Range { owner, lower, upper, amount: if out { amount.checked_neg()? } else { amount } }
            }
            Kind::Grew => Event::Grew,
            Kind::Set => Event::Set,
            Kind::Earned => Event::Earned,
        })
    }
}

/// Whether the protocol has a share of a v3 pool's fees, as far as is known: the first word of Uniswap's pool says it, the second of
/// PancakeSwap's.
fn shares(d: &Def, get: &dyn Fn(&Word) -> Option<Word>) -> bool {
    !d.v4 && if d.pancake { get(&word(&[1])).is_none_or(|w| w != [0; 32]) } else { get(&d.words[0]).is_none_or(|w| w[2] != 0) }
}

/// What a swap most likely writes that crosses no tick: for a question that goes out before it is known what there was.
fn guess(d: &Def, get: &dyn Fn(&Word) -> Option<Word>) -> BTreeSet<Word> {
    let mut out: BTreeSet<Word> = d.words.into();
    out.extend(shares(d, get).then(|| d.earned_word()));
    if let Some(first) = get(&d.words[0]).filter(|_| !d.v4) {
        out.extend(d.observations(&first, 1));
    }
    out
}

/// The slots that these events of a pool wrote, one after another, each with the time of its block in seconds; `get`: what is held
/// of the pool before them. None: it may have been any.
///
/// Of a v3 pool there are words among them that are not held: their proofs show the way that changed, and so that nothing
/// beside it did. Of a v4 pool it matters that none is missing that is held.
pub fn written(d: &Def, get: &dyn Fn(&Word) -> Option<Word>, events: &[(u64, Event)]) -> Option<BTreeSet<Word>> {
    let first = get(&d.words[0])?;
    let tick = i24(&first[9..12]);
    let had = get(&d.words[3]).map(|w| u128::from_be_bytes(w[16..].try_into().unwrap()));
    let mut shares = shares(d, get);
    let (mut lo, mut hi, mut out) = (tick, tick, BTreeSet::new());
    // the seconds in which its oracle wrote
    let mut seconds = BTreeSet::new();
    for (time, e) in events {
        match e {
            Event::Swap { tick: t, liquidity, paid, .. } => {
                out.insert(d.words[0]);
                // (v4: both. One word more is asked for, and none is missed)
                out.extend((0..2).filter(|i| d.v4 || paid[*i]).map(|i| d.words[1 + i]));
                out.extend((had != Some(*liquidity)).then_some(d.words[3]));
                out.extend(shares.then(|| d.earned_word()));
                if *t != tick || lo != hi {
                    seconds.insert(*time);
                }
                (lo, hi) = (lo.min(*t), hi.max(*t));
            }
            Event::Range { owner, lower, upper, .. } => {
                out.extend([d.words[0], d.words[3]]);
                for t in [*lower, *upper] {
                    out.extend(d.tick_words(t));
                    out.insert(d.mark_of(t)?.0);
                }
                if !d.v4 {
                    out.extend(d.position_words(owner, *lower, *upper));
                }
                seconds.insert(*time);
            }
            Event::Paid { owner, lower, upper } => out.extend(d.position_words(owner, *lower, *upper)),
            Event::Grew => {
                out.extend([d.words[1], d.words[2]]);
                out.extend(shares.then(|| d.earned_word()));
            }
            Event::Set => {
                out.insert(d.words[0]);
                out.extend(d.pancake.then(|| word(&[1])));
                // (from now on the protocol may have a share)
                shares = !d.v4;
            }
            Event::Earned => drop(out.insert(d.earned_word())),
            Event::Other => return None,
        }
        if out.len() > MANY {
            return None;
        }
    }
    if lo < hi {
        // every tick in use above the lowest and up to the highest was crossed. (One that was put in use or out of it between is
        // among them already, by the log of that)
        let s = d.known_spacing().filter(|s| *s > 0)?;
        let (from, to) = (lo.div_euclid(s) + 1, hi.div_euclid(s));
        if to - from > FAR {
            return None;
        }
        for t in (from..=to).map(|c| c * s) {
            let (at, bit) = d.mark_of(t)?;
            if get(&at).map_or(d.v4, |w| w[31 - bit as usize / 8] >> (bit % 8) & 1 == 1) {
                out.extend(d.tick_words(t));
            }
        }
    }
    if !d.v4 && !seconds.is_empty() {
        out.extend(d.observations(&first, seconds.len() as u64));
    }
    Some(out)
}

/// One block, as far as the pools go.
struct Block {
    number: u64,
    parent: Word,
    /// Seconds; and when it was heard (nanoseconds since 1970).
    time: u64,
    heard: u64,
    receipts: Word,
    /// How many transactions it has.
    many: u64,
    bloom: Box<[u8; 256]>,
    /// The pools that it may have touched, by their places in the list: by the bloom (None), or what they logged.
    did: BTreeMap<usize, Option<Vec<Event>>>,
}

impl Block {
    fn by_bloom(&mut self, marks: &[(Mark, Option<Mark>)]) {
        let may = |m: &(Mark, Option<Mark>)| m.0.is_in(&self.bloom) && m.1.is_none_or(|x| x.is_in(&self.bloom));
        self.did = marks.iter().enumerate().filter(|(_, m)| may(m)).map(|(i, _)| (i, None)).collect();
    }
}

/// What came of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Told {
    pub blocks: u64,
    /// Blocks of which the bloom said that no pool was touched; those of which only the receipts did; and those that touched one.
    pub clear: u64,
    pub by_chance: u64,
    pub touched: u64,
    /// Views made without asking anybody.
    pub carried: u64,
    /// Contracts that were proved though they were known to be as they were; and how often one was not.
    pub checked: u64,
    pub unsaid: u64,
}

#[derive(Default)]
struct Inner {
    pools: Option<Arc<(Pools, Tokens)>>,
    marks: Vec<(Mark, Option<Mark>)>,
    /// Contracts whose code is one of those known.
    sure: HashSet<Address>,
    blocks: HashMap<Word, Block>,
    order: VecDeque<Word>,
    /// Which pool a slot of the one contract is of (v4), by the pool's id.
    whose: HashMap<Word, Word>,
    /// Pools that changed without a word (the holder, the id): nothing is believed of these.
    odd: HashSet<(Address, Word)>,
    /// Whether contracts that are no pools never write, by their codes' hashes.
    fixed: HashMap<Word, bool>,
    told: Told,
}

/// What the last blocks did to the watched pools.
pub struct Touched {
    inner: Mutex<Inner>,
    receipts: Arc<Receipts>,
    /// The codes that are known, by their likeness.
    codes: Vec<Word>,
}

/// What the blocks after a view did.
#[derive(Default)]
struct Span {
    /// Of each pool that they touched what it logged, as far as that is known, with the time of each; and which they may have
    /// touched, for all that their blooms say.
    did: BTreeMap<usize, Vec<(u64, Event)>>,
    may: BTreeSet<usize>,
    /// Blocks whose receipts say more, if they come.
    open: Vec<Word>,
}

impl Touched {
    pub fn new(receipts: Arc<Receipts>) -> Arc<Touched> {
        Touched::with(receipts, CODES.iter().map(|c| unhex(c).unwrap()).collect())
    }

    /// The same, with other codes that are known to log what they write.
    pub fn with(receipts: Arc<Receipts>, codes: Vec<Word>) -> Arc<Touched> {
        let t = Arc::new(Touched { inner: Mutex::default(), receipts, codes });
        let to = Arc::downgrade(&t);
        t.receipts.tell(Box::new(move |hash, list| {
            if let Some(t) = to.upgrade() {
                t.read(hash, list);
            }
        }));
        t
    }

    /// The pools that are watched from now on, and the codes of the contracts that have them. Returns how many of these contracts have
    /// a code that is not known here.
    pub fn watch(&self, pools: Arc<(Pools, Tokens)>, code: &dyn Fn(&Address) -> Option<Arc<Vec<u8>>>) -> usize {
        let holders: HashSet<Address> = pools.0.defs.iter().map(|d| d.holder).collect();
        let sure: HashSet<Address> = holders.iter().filter(|a| code(a).is_some_and(|c| self.codes.contains(&likeness(&c)))).copied().collect();
        let odd = holders.iter().filter(|a| !sure.contains(*a) && code(a).is_some()).count();
        let may: Vec<(Word, Word, u64, u64)> = {
            let mut guard = self.inner.lock().unwrap();
            let g = &mut *guard;
            g.marks = pools.0.defs.iter().map(|d| (Mark::of(&d.holder), d.v4.then(|| Mark::of(&d.id)))).collect();
            (g.pools, g.sure) = (Some(pools), sure);
            // (their places in the list may be other ones now)
            g.blocks.values_mut().for_each(|b| b.by_bloom(&g.marks));
            let of = |h: &Word| g.blocks.get(h).filter(|b| !b.did.is_empty()).map(|b| (*h, b.receipts, b.many, b.heard));
            g.order.iter().filter_map(of).collect()
        };
        let now = shard_base::now_ns();
        for (hash, root, many, heard) in may {
            match self.receipts.of(&hash) {
                Got::Here(list) => self.read(&hash, &list),
                Got::Not if now.saturating_sub(heard) < LATE.as_nanos() as u64 => self.receipts.want(hash, root, many, heard),
                _ => {}
            }
        }
        odd
    }

    /// These slots of the one contract that has all v4 pools are this pool's. (Of a slot that is held and is nobody's, as far as is
    /// known here, nothing is known.)
    pub fn whose(&self, d: &Def, slots: &[Word]) {
        self.inner.lock().unwrap().whose.extend(slots.iter().map(|s| (*s, d.id)));
    }

    /// Whether each slot of this pool can be held: not while nobody gives receipts, nor where its logs do not say all. Each block that touches it would cost
    /// all of them.
    pub fn follows(&self, d: &Def) -> bool {
        self.receipts.gives() && !self.inner.lock().unwrap().odd.contains(&(d.holder, d.id))
    }

    /// The slots of the one contract that are of the pools with these ids.
    pub fn of_pools(&self, ids: &BTreeSet<Word>) -> HashSet<Word> {
        self.inner.lock().unwrap().whose.iter().filter(|x| ids.contains(x.1)).map(|x| *x.0).collect()
    }

    /// Of these no more is to be remembered than those that `held` says.
    pub fn forget(&self, held: impl Fn(&Word) -> bool) {
        self.inner.lock().unwrap().whose.retain(|s, _| held(s));
    }

    /// A block was heard. Where its bloom does not rule out that it touched a pool its receipts are asked for.
    pub fn hear(&self, b: &Said) {
        let head = b.header.as_ref().and_then(|raw| {
            let h = Header::read(raw)?;
            let word = |i: usize| -> Option<Word> { h.fields.get(i)?.bytes()?.try_into().ok() };
            let bloom: [u8; 256] = h.fields.get(6)?.bytes()?.try_into().ok()?;
            Some((word(0)?, word(5)?, Box::new(bloom)))
        });
        // (a block whose header is not known here is one of which nothing is known. And without its transactions, which it has always, it is not known how many
        // receipts it has)
        let Some((parent, root, bloom)) = head.filter(|_| !b.txs.is_empty()) else { return };
        let mut guard = self.inner.lock().unwrap();
        let g = &mut *guard;
        if g.blocks.contains_key(&b.hash) {
            return;
        }
        // (its hash covers its transactions, and whoever brought it held them to that)
        let many = b.txs.len() as u64;
        let mut one = Block { number: b.number, parent, time: b.time, heard: b.heard, receipts: root, many, bloom, did: BTreeMap::new() };
        one.by_bloom(&g.marks);
        let clear = one.did.is_empty();
        (g.told.blocks, g.told.clear) = (g.told.blocks + 1, g.told.clear + clear as u64);
        g.blocks.insert(b.hash, one);
        g.order.push_back(b.hash);
        while g.order.len() > KEPT {
            let old = g.order.pop_front().unwrap();
            g.blocks.remove(&old);
        }
        drop(guard);
        if !clear {
            self.receipts.want(b.hash, root, many, b.heard);
        }
    }

    /// Hears each block above one number and up to another that is remembered and is not known here: one that came late, after those
    /// that follow it, or in the place of another.
    pub fn catch_up(&self, heads: &Heads, above: u64, to: u64) {
        for n in above.max(to.saturating_sub(KEPT as u64)) + 1..=to {
            if heads.hash_of(n).is_some_and(|h| !self.knows(&h)) {
                heads.of(n).iter().for_each(|b| self.hear(b));
            }
        }
    }

    /// Whether there is somebody to ask for receipts, and for a block that did not come.
    pub fn asks(&self) -> bool {
        self.receipts.usual().is_some()
    }

    /// The receipts of a block, held to its header by whoever brings them: what the pools logged.
    fn read(&self, hash: &Word, list: &[u8]) {
        let Some(all) = receipts::read(list) else { return };
        let mut guard = self.inner.lock().unwrap();
        let g = &mut *guard;
        let (Some(pools), Some(b)) = (g.pools.clone(), g.blocks.get_mut(hash)) else { return };
        if b.did.values().all(|d| d.is_some()) {
            return;
        }
        for i in b.did.keys().copied().collect::<Vec<_>>() {
            let mut events: Vec<Event> = all.iter().flat_map(|r| &r.logs).filter_map(|l| Event::of(&pools.0.defs[i], l)).collect();
            // (what says how its price and its liquidity are is kept, and that there was more)
            if events.len() > MANY {
                events.retain(Event::moves);
                events.push(Event::Other);
            }
            if events.is_empty() {
                b.did.remove(&i);
            } else {
                b.did.insert(i, Some(events));
            }
        }
        (g.told.by_chance, g.told.touched) = (g.told.by_chance + b.did.is_empty() as u64, g.told.touched + !b.did.is_empty() as u64);
    }

    /// Whether what this block did is known, as far as its bloom says it.
    pub fn knows(&self, hash: &Word) -> bool {
        self.inner.lock().unwrap().blocks.contains_key(hash)
    }

    /// Whether all of it is known that there is to know: its receipts are here, or it needs none.
    pub fn knows_all(&self, hash: &Word) -> bool {
        self.inner.lock().unwrap().blocks.get(hash).is_some_and(|b| b.did.values().all(|d| d.is_some()))
    }

    /// The blocks after `from` up to `to` of which receipts say more, if they come, the first of them first. (None of them, if not all of these blocks are known, or
    /// `from` is not one that `to` follows.)
    fn open(&self, from: &Word, to: &Word) -> Vec<Word> {
        let g = self.inner.lock().unwrap();
        let (mut open, mut at) = (Vec::new(), *to);
        while at != *from {
            let Some(b) = g.blocks.get(&at) else { return Vec::new() };
            if b.did.values().any(|d| d.is_none()) {
                open.push(at);
            }
            at = b.parent;
        }
        open.reverse();
        open
    }

    /// What the blocks after `from` up to `to` did. None: not all of them are known, or `from` is not one that `to` follows.
    fn span(&self, from: &Word, to: &Word) -> Option<Span> {
        let g = self.inner.lock().unwrap();
        let (mut way, mut at) = (Vec::new(), *to);
        while at != *from {
            let b = g.blocks.get(&at)?;
            way.push((at, b));
            at = b.parent;
        }
        let mut s = Span::default();
        for (hash, b) in way.into_iter().rev() {
            for (i, events) in &b.did {
                match events {
                    Some(e) => s.did.entry(*i).or_default().extend(e.iter().map(|e| (b.time, e.clone()))),
                    None => drop(s.may.insert(*i)),
                }
            }
            if b.did.values().any(|d| d.is_none()) {
                s.open.push(hash);
            }
        }
        Some(s)
    }

    /// Waits for receipts that are on their way, of the blocks after `from` up to `to`: for `most` at the most, and not longer than
    /// they usually take. `again`: what nobody gave of them is asked for once more ([`ONCE_MORE`]), for a view stands behind these blocks. Returns whether there was
    /// anything to wait for: then more may be known now.
    pub fn wait(&self, from: &Word, to: &Word, most: Duration, again: bool) -> bool {
        let Some(usual) = self.receipts.usual() else { return false };
        let long = Duration::from_secs_f64((usual + MORE) / 1e3).min(MOST);
        let left = |since: u64| long.checked_sub(Duration::from_nanos(shard_base::now_ns().saturating_sub(since))).filter(|d| !d.is_zero());
        let open = self.open(from, to);
        let again = again && open.iter().filter(|h| !self.receipts.waits(h)).count() <= ONCE_MORE;
        // (all of them are looked at: each may have to be asked for again)
        let waits: Vec<(Word, u64)> = open.into_iter().filter_map(|h| Some((h, self.receipts.needs(&h, again)?))).collect();
        let Some((hash, left)) = waits.into_iter().find_map(|(h, since)| Some((h, left(since)?))) else { return false };
        self.receipts.wait(&hash, Instant::now() + left.min(most));
        true
    }

    /// What is known of what a view holds after the block `to`. `ahead`: this is for a question that is asked before that is known for
    /// sure, and it is looked at again before the answer is relied on: a pool that a block may have touched whose receipts are on their way for
    /// the first time is taken to have had a swap. (Where nobody gave those of one of these blocks in time nothing is guessed, also while they are
    /// asked for again: any slot of a pool that may have been touched may have changed. What was guessed wrong needs a second round, and that is often
    /// too late.)
    pub fn known(&self, v: &View, to: &Word, ahead: bool) -> Known {
        let mut known = Known::default();
        let span = self.span(&v.hash(), to);
        let ahead = ahead && span.iter().flat_map(|s| &s.open).all(|h| self.receipts.waits(h));
        known.guess = ahead && span.iter().any(|s| !s.open.is_empty());
        let mut guard = self.inner.lock().unwrap();
        let g = &mut *guard;
        let Some(pools) = g.pools.clone() else { return known };
        let pools = &pools.0;
        if g.sure.contains(&pools.manager) {
            known.loose.insert(pools.manager);
        }
        let Some(span) = span else { return known };
        for (a, p) in &v.pieces {
            // (of a pool that is held whole beside the views all of its bitmap is known, and so each tick that a swap crossed)
            let get = |k: &Word| p.slot(k).or_else(|| v.copied(a, k));
            // the slots that the blocks between wrote of a pool; None: any may be
            let of = |i: usize| {
                let d = &pools.defs[i];
                let may = span.may.contains(&i);
                if g.odd.contains(&(d.holder, d.id)) || may && !ahead {
                    return None;
                }
                let mut wrote = span.did.get(&i).map_or(Some(BTreeSet::new()), |events| written(d, &get, events))?;
                wrote.extend(may.then(|| guess(d, &get)).into_iter().flatten());
                Some(wrote)
            };
            let moves = match pools.v3.get(a) {
                _ if g.sure.contains(a) && *a == pools.manager => Some(of_all(p, &g.whose, pools, &of)),
                Some(i) if g.sure.contains(a) => of(*i),
                Some(_) => None,
                // (nobody has a key to the address of noughts, from which calls come that name no sender: only what it has can change)
                None if *a == [0; 20] => Some(BTreeSet::new()),
                None => p.code.as_ref().filter(|c| *g.fixed.entry(p.account.code_hash).or_insert_with(|| never_writes(c))).map(|_| BTreeSet::new()),
            };
            known.moves.extend(moves.map(|m| (*a, m)));
        }
        known
    }

    /// A view was brought from `before` by proofs, and `was` is what is known of the blocks between: whether anything changed of
    /// what was known to be as it was. The pools it is of are named, and nothing is believed of them from then on. (`checked`: so many
    /// contracts were proved to know that.)
    pub fn held_to(&self, before: &View, was: &Known, moved: &[Moved], checked: usize) -> Vec<String> {
        let mut guard = self.inner.lock().unwrap();
        let g = &mut *guard;
        g.told.checked += checked as u64;
        let Some(pools) = g.pools.clone() else { return Vec::new() };
        let mut odd: BTreeSet<(Address, Word)> = BTreeSet::new();
        for m in moved {
            let (Some(moves), Some(p)) = (was.moves.get(&m.address), before.pieces.get(&m.address)) else { continue };
            let said: HashSet<Word> = moves.iter().map(|s| keccak256(s)).collect();
            // (one that was let go and is held anew at the same moment is among them too, and has what it had)
            let other = |k: &Word, is: &Word| !said.contains(k) && p.keyed(k).is_some_and(|was| was != *is);
            let mut unsaid = m.slots.iter().filter(|(k, is)| other(k, is)).filter_map(|(k, _)| p.number_of(k));
            if m.address == pools.0.manager {
                odd.extend(unsaid.filter_map(|s| g.whose.get(&s)).map(|id| (m.address, *id)));
            } else if moves.is_empty() && unsaid.next().is_some() {
                odd.insert((m.address, [0; 32]));
            }
        }
        g.told.unsaid += odd.len() as u64;
        g.odd.extend(&odd);
        pools.0.defs.iter().filter(|d| odd.contains(&(d.holder, d.id))).map(|d| d.name.clone()).collect()
    }

    /// What each pool logged after a view's block that says how its price, its tick and its liquidity in range are now ([`Event::put`]),
    /// by the logs of the blocks up to `to` as far as all of them are known: by the pool's place in the list, one after another, each
    /// with its block. And up to which block that is.
    pub fn since(&self, from: &Word, to: &Word) -> Option<(u64, BTreeMap<usize, Vec<(u64, Event)>>)> {
        let g = self.inner.lock().unwrap();
        let (mut way, mut at) = (Vec::new(), *to);
        while at != *from {
            let b = g.blocks.get(&at)?;
            way.push(b);
            at = b.parent;
        }
        let (mut out, mut upto) = (BTreeMap::<usize, Vec<(u64, Event)>>::new(), None);
        for b in way.into_iter().rev().take_while(|b| b.did.values().all(|d| d.is_some())) {
            for (i, e) in b.did.iter().flat_map(|(i, events)| events.iter().flatten().filter(|e| e.moves()).map(move |e| (*i, e))) {
                out.entry(i).or_default().push((b.number, e.clone()));
            }
            upto = Some(b.number);
        }
        Some((upto?, out))
    }

    /// A block's receipts, for one who looks for logs that `may` be in it as far as its bloom says; Some(None): they are not. None: it
    /// is not known here whether they are.
    pub fn list(&self, hash: &Word, may: &dyn Fn(&[u8; 256]) -> bool) -> Option<Option<Arc<Vec<u8>>>> {
        if !may(&self.inner.lock().unwrap().blocks.get(hash)?.bloom) {
            return Some(None);
        }
        match self.receipts.of(hash) {
            Got::Here(list) => Some(Some(list)),
            _ => None,
        }
    }

    /// Which transactions of the blocks from one number to another logged anything at this contract, by their receipts: each by its block
    /// and its place there. None: not all of these are here.
    pub fn logged(&self, a: &Address, from: u64, to: u64, heads: &Heads) -> Option<Vec<(u64, usize)>> {
        let (mark, mut out) = (Mark::of(a), Vec::new());
        for n in from.max(to.saturating_sub(KEPT as u64))..=to {
            let Some(list) = self.list(&heads.hash_of(n)?, &|bloom| mark.is_in(bloom))? else { continue };
            let all = receipts::read(&list)?;
            out.extend(all.iter().enumerate().filter(|(_, r)| r.logs.iter().any(|l| l.address == a)).map(|(i, _)| (n, i)));
        }
        Some(out)
    }

    pub fn carried(&self) {
        self.inner.lock().unwrap().told.carried += 1;
    }

    pub fn told(&self) -> Told {
        self.inner.lock().unwrap().told
    }

    /// For the status.
    pub fn json(&self) -> String {
        let t = self.told();
        format!(
            "{{\"blocks\":{},\"clear\":{},\"by_chance\":{},\"touched\":{},\"carried\":{},\"checked\":{},\"unsaid\":{},\"peers\":{}}}",
            t.blocks,
            t.clear,
            t.by_chance,
            t.touched,
            t.carried,
            t.checked,
            t.unsaid,
            self.receipts.json()
        )
    }
}

/// The slots of the one contract that may have changed: those that a pool's logs say, all of a pool whose logs are not known, and
/// those that are of no pool.
fn of_all(p: &Piece, whose: &HashMap<Word, Word>, pools: &Pools, of: &dyn Fn(usize) -> Option<BTreeSet<Word>>) -> BTreeSet<Word> {
    let each: HashMap<Word, (&Def, Option<BTreeSet<Word>>)> = pools.defs.iter().enumerate().filter(|(_, d)| d.v4).map(|(i, d)| (d.id, (d, of(i)))).collect();
    let may = |s: &Word| match whose.get(s).and_then(|id| each.get(id)) {
        // (its hooks, if it may have some, set its fee there without a word)
        Some((d, _)) if !d.proved && *s == d.words[0] => true,
        Some((_, Some(wrote))) => wrote.contains(s),
        _ => true,
    };
    // (this is asked for with each block, and there may be thousands)
    p.numbers().filter(|s| may(s)).copied().collect()
}

/// Hears each block as it comes, for as long as the process runs: whoever makes the views may be waiting for a proof meanwhile, and
/// the receipts are to be asked for at once.
pub fn listen(touched: Arc<Touched>, heads: Arc<Heads>, stop: &'static AtomicBool) {
    std::thread::Builder::new()
        .name("touched".into())
        .spawn(move || {
            let mut last = 0;
            while !stop.load(Relaxed) {
                heads.wait_news(last, Duration::from_millis(500));
                last = heads.newest().map_or(0, |b| b.0);
                touched.catch_up(&heads, last.saturating_sub(BACK), last);
            }
        })
        .expect("a thread");
}

#[cfg(test)]
pub mod testing {
    //! Pools that do to their storage what the code of Uniswap's does, as far as it matters which slots are written, and say what
    //! they did as these say it.

    use super::*;
    use crate::pools::{after, map_slot, v4_state};
    use crate::uni::int_word;
    use shard_base::rlp;

    /// What a contract says: who it is, the topics, the data.
    pub type Says = (Address, Vec<Word>, Vec<u8>);

    /// Receipts as they travel, each of a transaction in which this was said.
    pub fn receipts(all: &[Vec<Says>]) -> Vec<u8> {
        let list = |items: &[u8]| {
            let mut o = Vec::new();
            rlp::put_list(items, &mut o);
            o
        };
        let log = |(a, topics, data): &Says| {
            let (mut l, mut t) = (Vec::new(), Vec::new());
            rlp::put_bytes(a, &mut l);
            topics.iter().for_each(|x| rlp::put_bytes(x, &mut t));
            rlp::put_list(&t, &mut l);
            rlp::put_bytes(data, &mut l);
            list(&l)
        };
        // (its type, that it went well, the gas)
        let one = |logs: &Vec<Says>| list(&[&[2, 1, 0x82, 0x52, 0x08][..], &list(&logs.iter().flat_map(log).collect::<Vec<u8>>())].concat());
        all.iter().flat_map(one).collect()
    }

    pub struct Dice(pub u64);

    impl Dice {
        pub fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }

    fn n(i: u64) -> Word {
        word(&i.to_be_bytes())
    }

    /// Whose all that is put into the pools here is.
    const OWNER: Address = [0x77; 20];
    const SPACING: i32 = 10;

    pub struct Made {
        pub d: Def,
        /// All that it stores, and what it said since that was last taken.
        pub all: HashMap<Word, Word>,
        pub said: Vec<Says>,
        /// Which ticks positions end at, how many at each; and the positions.
        ends: BTreeMap<i32, u32>,
        ranges: Vec<(i32, i32)>,
        /// Where the ticks are, their bitmap, the positions (v3).
        at: [Word; 3],
        price: Word,
        pub tick: i32,
        /// What is in range: seven for each position that has the tick in it.
        pub liquidity: u128,
        /// The protocol's share, and whether there is one at all.
        share: u8,
        /// Its oracle (v3): the newest observation's place and second, how many there are, how many there are to be.
        oracle: (u16, u64, u16, u16),
        /// (what is written is never the same twice)
        count: u64,
    }

    impl Made {
        /// The pool of a list's line, of a tick spacing of ten.
        pub fn new(line: &str, manager: &Address, tokens: &Tokens, share: u8) -> Made {
            let d = Def::of_line(line, manager, tokens, &|_| None).unwrap();
            assert_eq!(d.known_spacing(), Some(SPACING), "{line}");
            let base = v4_state(&d.id, 6);
            let v3 = |i: u64| n(i + d.pancake as u64);
            let at = if d.v4 { [after(&base, 4), after(&base, 5), [0; 32]] } else { [v3(5), v3(6), v3(7)] };
            let mut m = Made { d, all: HashMap::new(), said: Vec::new(), ends: BTreeMap::new(), ranges: Vec::new(), at, price: n(1 << 40), tick: 5, liquidity: 0, share, oracle: (0, 0, 3, 3), count: 0 };
            m.first();
            for (lower, upper) in [(-900, 900), (-30, 20), (0, 40), (10, 60)] {
                m.range(0, lower, upper, true);
            }
            m.said.clear();
            m
        }

        fn new_word(&mut self) -> Word {
            self.count += 1;
            n(self.count << 8 | 1)
        }

        fn bump(&mut self, slot: Word) {
            let w = self.new_word();
            self.all.insert(slot, w);
        }

        fn say(&mut self, name: &str, topics: &[Word], data: &[Word]) {
            let id = self.d.v4.then_some(self.d.id);
            self.said.push((self.d.holder, [keccak256(name.as_bytes())].into_iter().chain(id).chain(topics.iter().copied()).collect(), data.concat()));
        }

        /// The first word, as all that is in it stands. (PancakeSwap's says the share in the second.)
        fn first(&mut self) {
            let mut w = self.price;
            w[9..12].copy_from_slice(&self.tick.to_be_bytes()[1..]);
            let (index, _, many, soon) = self.oracle;
            if self.d.v4 {
                (w[4], w[5], w[8]) = (1, 0xf4, self.share);
            } else {
                w[7..9].copy_from_slice(&index.to_be_bytes());
                w[5..7].copy_from_slice(&many.to_be_bytes());
                w[3..5].copy_from_slice(&soon.to_be_bytes());
                (w[1], w[2]) = (1, if self.d.pancake { 0 } else { self.share });
            }
            self.all.insert(self.d.words[0], w);
            if self.d.pancake {
                self.all.insert(n(1), n(self.share as u64));
            }
        }

        fn observation(&self, i: u16) -> Word {
            n(8 + self.d.pancake as u64 + i as u64)
        }

        fn observe(&mut self, time: u64) {
            let (index, last, many, soon) = self.oracle;
            if self.d.v4 || last == time {
                return;
            }
            let many = if soon > many && index == many - 1 { soon } else { many };
            self.oracle = ((index + 1) % many, time, many, soon);
            self.bump(self.observation(self.oracle.0));
        }

        fn tick_word(&self, t: i32, i: u8) -> Word {
            after(&map_slot(&int_word(t as i64), &self.at[0]), i)
        }

        /// One position more ends at this tick, or one less.
        fn end(&mut self, t: i32, more: bool) {
            let words = if self.d.v4 { 3 } else { 4 };
            let was = self.ends.get(&t).copied().unwrap_or(0);
            let is = if more { was + 1 } else { was - 1 };
            self.ends.insert(t, is);
            self.bump(self.tick_word(t, 0));
            if was == 0 {
                let below = t <= self.tick;
                (1..words).filter(|i| *i == 3 || below).for_each(|i| self.bump(self.tick_word(t, i)));
            }
            if is == 0 {
                self.ends.remove(&t);
                for i in 0..words {
                    self.all.remove(&self.tick_word(t, i));
                }
            }
            if was == 0 || is == 0 {
                let c = t.div_euclid(SPACING);
                let word = self.all.entry(map_slot(&int_word((c >> 8) as i64), &self.at[1])).or_insert([0; 32]);
                word[31 - (c & 255) as usize / 8] ^= 1 << (c & 7);
            }
        }

        /// The words of what the owner has there. (v4 keeps these where nobody here looks.)
        fn position(&self, lower: i32, upper: i32) -> Vec<Word> {
            let key = keccak256(&[&OWNER[..], &lower.to_be_bytes()[1..], &upper.to_be_bytes()[1..]].concat());
            (0..4).filter(|_| !self.d.v4).map(|i| after(&map_slot(&key, &self.at[2]), i)).collect()
        }

        /// Somebody puts liquidity between two ticks, or takes it from there.
        pub fn range(&mut self, time: u64, lower: i32, upper: i32, more: bool) {
            self.end(lower, more);
            self.end(upper, more);
            self.position(lower, upper).into_iter().for_each(|w| self.bump(w));
            if (lower..upper).contains(&self.tick) {
                self.observe(time);
                self.first();
                self.liquidity = self.liquidity.checked_add_signed(if more { 7 } else { -7 }).unwrap();
                self.all.insert(self.d.words[3], word(&self.liquidity.to_be_bytes()));
            }
            let whose = [word(&OWNER), int_word(lower as i64), int_word(upper as i64)];
            match (self.d.v4, more) {
                (true, _) => self.say("ModifyLiquidity(bytes32,address,int24,int24,int256,bytes32)", &whose[..1], &[whose[1], whose[2], int_word(if more { 7 } else { -7 }), n(0)]),
                (_, true) => self.say("Mint(address,address,int24,int24,uint128,uint256,uint256)", &whose, &[n(1), n(7), n(1), n(1)]),
                (_, false) => self.say("Burn(address,int24,int24,uint128,uint256,uint256)", &whose, &[n(7), n(1), n(1)]),
            }
            self.ranges.extend(more.then_some((lower, upper)));
        }

        /// Somebody swaps, and the price ends at this tick; `up`: the second token was paid in.
        pub fn swap(&mut self, time: u64, to: i32, up: bool) {
            let (lo, hi) = (self.tick.min(to), self.tick.max(to));
            let crossed: Vec<i32> = self.ends.keys().copied().filter(|t| lo < *t && *t <= hi).collect();
            let words = if self.d.v4 { 3 } else { 4 };
            crossed.iter().flat_map(|t| (1..words).map(|i| self.tick_word(*t, i)).collect::<Vec<_>>()).collect::<Vec<_>>().into_iter().for_each(|w| self.bump(w));
            if !crossed.is_empty() {
                // (another number each time, as it mostly is: more than all that is ever taken out)
                self.count += 1;
                self.liquidity = (self.count as u128) << 40;
                self.all.insert(self.d.words[3], word(&self.liquidity.to_be_bytes()));
            }
            if to != self.tick {
                self.observe(time);
            }
            (self.tick, self.price) = (to, self.new_word());
            self.first();
            self.bump(self.d.words[1 + up as usize]);
            if self.share > 0 && !self.d.v4 {
                self.bump(n(3 + self.d.pancake as u64));
            }
            // (v3 says what it got, v4 what the other did)
            let amount = |of: bool| int_word(if of != self.d.v4 { 1000 } else { -900 });
            let mut data = vec![amount(!up), amount(up), word(&self.price[12..]), self.all[&self.d.words[3]], int_word(to as i64)];
            let (who, share) = ([1; 20], n(0));
            match (self.d.v4, self.d.pancake) {
                (true, _) => {
                    data.push(n(500));
                    self.say("Swap(bytes32,address,int128,int128,uint160,uint128,int24,uint24)", &[word(&who)], &data)
                }
                (_, true) => {
                    data.extend([share, share]);
                    self.say("Swap(address,address,int256,int256,uint160,uint128,int24,uint128,uint128)", &[word(&who); 2], &data)
                }
                _ => self.say("Swap(address,address,int256,int256,uint160,uint128,int24)", &[word(&who); 2], &data),
            }
        }

        /// Something that is done to a pool: mostly a swap, and mostly a small one.
        pub fn act(&mut self, r: &mut Dice, time: u64) {
            match r.below(16) {
                0..=8 => {
                    let far = if r.below(8) == 0 { 250 } else { 4 };
                    let to = (self.tick + r.below(2 * far + 1) as i32 - far as i32).clamp(-600, 600);
                    let up = if to == self.tick { r.below(2) == 0 } else { to > self.tick };
                    self.swap(time, to, up);
                }
                9 | 10 => {
                    let lower = SPACING * (r.below(60) as i32 - 30);
                    let upper = lower + SPACING * (1 + r.below(12) as i32);
                    self.range(time, lower, upper, true);
                }
                11 | 12 if self.ranges.len() > 1 => {
                    let (lower, upper) = self.ranges.remove(1 + r.below(self.ranges.len() as u64 - 1) as usize);
                    self.range(time, lower, upper, false);
                    if !self.d.v4 {
                        self.bump(self.position(lower, upper)[3]);
                        self.say("Collect(address,address,int24,int24,uint128,uint128)", &[word(&OWNER), int_word(lower as i64), int_word(upper as i64)], &[n(1), n(1), n(1)]);
                    }
                }
                13 => {
                    self.bump(self.d.words[1]);
                    self.bump(self.d.words[2]);
                    if self.share > 0 && !self.d.v4 {
                        self.bump(n(3 + self.d.pancake as u64));
                    }
                    if self.d.v4 { self.say("Donate(bytes32,address,uint256,uint256)", &[n(1)], &[n(1), n(1)]) } else { self.say("Flash(address,address,uint256,uint256,uint256,uint256)", &[n(1), n(1)], &[n(1); 4]) }
                }
                14 => {
                    self.share = r.below(3) as u8;
                    self.first();
                    match (self.d.v4, self.d.pancake) {
                        (true, _) => self.say("ProtocolFeeUpdated(bytes32,uint24)", &[], &[n(1)]),
                        (_, true) => self.say("SetFeeProtocol(uint32,uint32,uint32,uint32)", &[], &[n(1); 4]),
                        _ => self.say("SetFeeProtocol(uint8,uint8,uint8,uint8)", &[], &[n(1); 4]),
                    }
                }
                15 if !self.d.v4 => {
                    // its oracle is to remember more: the places are written at once
                    let (_, _, _, soon) = self.oracle;
                    (soon..soon + 2).for_each(|i| self.bump(self.observation(i)));
                    self.oracle.3 += 2;
                    self.first();
                    self.say("IncreaseObservationCardinalityNext(uint16,uint16)", &[], &[n(1), n(2)]);
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use crate::payload::testing::base;

    const MANAGER: Address = [9; 20];

    fn tokens() -> Tokens {
        Tokens::read_text(&format!("A 0x{} 18 USD\nB 0x{} 18 USD\n", "aa".repeat(20), "bb".repeat(20))).unwrap()
    }

    /// One pool of each make.
    fn made() -> [Made; 3] {
        let id = crate::pools::v4_id(&[0xaa; 20], &[0xbb; 20], 500, 10, &[0; 20]);
        let lines = [format!("0x{}=v3-A-B-500", "07".repeat(20)), format!("0x{}=pancake3-A-B-500", "08".repeat(20)), format!("v4:0x{}=v4-A-B-500-10", crate::hex::hex(&id))];
        lines.map(|l| Made::new(&l, &MANAGER, &tokens(), 1))
    }

    /// Whatever is done to a pool, in one block or a few, of one second or of several: each slot that is held and has changed is among
    /// those that the logs are read to have written. And after a small swap these are hardly more than it wrote.
    #[test]
    fn what_a_pools_logs_say_it_wrote_is_all_that_it_wrote() {
        let mut r = Dice(88172645463325252);
        for mut m in made() {
            let (mut time, mut any) = (100, 0);
            for round in 0..1500 {
                let before = m.all.clone();
                let held: HashSet<Word> = m.d.window(&|k| Some(before.get(k).copied().unwrap_or_default()), 300).into_iter().collect();
                let get = |k: &Word| held.contains(k).then(|| before.get(k).copied().unwrap_or_default());
                let mut events = Vec::new();
                for _ in 0..1 + r.below(3) {
                    time += r.below(2);
                    (0..1 + r.below(3)).for_each(|_| m.act(&mut r, time));
                    let list = receipts(&[std::mem::take(&mut m.said)]);
                    let all = receipts::read(&list).unwrap();
                    events.extend(all[0].logs.iter().map(|l| (time, Event::of(&m.d, l).unwrap())));
                }
                let moved: Vec<Word> = held.iter().filter(|k| before.get(*k).copied().unwrap_or_default() != m.all.get(*k).copied().unwrap_or_default()).copied().collect();
                // the price, the tick and the liquidity in range, as the logs leave them of what these were
                let (first, fourth) = (m.d.words[0], m.d.words[3]);
                let mut c = Contract::new(m.d.holder);
                for k in [&first, &fourth] {
                    c.set_slot(k, &before[k]);
                }
                events.iter().for_each(|(_, e)| e.put(&m.d, &mut c));
                assert_eq!((&c.slot(&first)[9..], c.slot(&fourth)), (&m.all[&first][9..], m.all[&fourth]), "{} {round}: {events:?}", m.d.name);
                match written(&m.d, &get, &events) {
                    None => {
                        assert!(events.iter().any(|e| e.1 == Event::Other), "{} {round}: {events:?}", m.d.name);
                        any += 1;
                    }
                    Some(w) => {
                        let lacks: Vec<&Word> = moved.iter().filter(|k| !w.contains(*k)).collect();
                        assert!(lacks.is_empty(), "{} {round}: {lacks:?} of {events:?}", m.d.name);
                    }
                }
            }
            assert!(any < 500, "{}: {any} of 1500 may have written any slot", m.d.name);
            // (from 101 up to 103, where no tick can be in use, and back to where it is; the second token paid, the first)
            m.swap(time, 101, true);
            for (to, up) in [(103, true), (103, false), (102, false)] {
                (m.said, time) = (Vec::new(), time + 1);
                let before = m.all.clone();
                m.swap(time, to, up);
                let list = receipts(&[std::mem::take(&mut m.said)]);
                let event = Event::of(&m.d, &receipts::read(&list).unwrap()[0].logs[0]).unwrap();
                let moved: BTreeSet<Word> = m.all.iter().filter(|(k, v)| before.get(*k) != Some(*v)).map(|x| *x.0).collect();
                let get = |k: &Word| Some(before.get(k).copied().unwrap_or_default());
                // (of v4's pool both its counters of fees: there it matters that none is missing)
                let mut says = moved.clone();
                says.extend([m.d.words[1], m.d.words[2]].into_iter().filter(|_| m.d.v4));
                assert_eq!(written(&m.d, &get, &[(time, event)]), Some(says), "{} to {to}", m.d.name);
                // and before anything is known of the block: some more, and none less
                assert!(guess(&m.d, &get).is_superset(&moved), "{} to {to}", m.d.name);
            }
        }
    }

    /// The events of real blocks: which pool of the list was swapped in, what that left; and that the others were not.
    #[test]
    fn a_real_blocks_logs_say_what_its_swaps_left() {
        let manager = unhex("0x498581ff718922c3f8e6a244956af099b2652b2b").unwrap();
        let tokens = Tokens::read_text(include_str!("../../../data/tokens-base.txt")).unwrap();
        let pools = Arc::new((Pools::of_list(include_str!("../../../data/pools-base.txt"), manager, &tokens, &|_| None), tokens));
        // (as they were read by other means)
        let swap = |price: &str, tick: i32, liquidity: u128, paid: [bool; 2]| Event::Swap { sqrt_price: unhex(price).unwrap(), tick, liquidity, paid };
        let left = [
            (74_720_961, "v3-WETH-cbBTC-500", swap("0x000000000000000000001de40b397986dfdbfb23", -264_773, 279_230_137_836_591_394, [false, true])),
            (74_720_634, "v4-ETH-USDC-500-10", swap("0x000000000000000000029a6ebc19977abaa1d77e", -202_683, 4_288_449_863_295_028, [false, true])),
        ];
        for (number, name, event) in left {
            let (b, list) = base(number);
            let b = Said { heard: shard_base::now_ns(), ..b };
            let i = pools.0.defs.iter().position(|d| d.name == name).unwrap();
            let rec = Receipts::of_sessions(1);
            let t = Touched::new(rec.clone());
            assert_eq!(t.watch(pools.clone(), &|_| None), 0, "of no contract the code is known: nothing is said of it");
            t.hear(&b);
            let (from, to) = (b.parent.unwrap(), b.hash);
            assert!(t.knows(&to) && t.span(&from, &to).unwrap().may.contains(&i) && t.since(&from, &to).is_none(), "the bloom says that it may have been");
            assert!(t.wait(&from, &to, Duration::from_millis(1), true), "and there is something to wait for");
            assert!(rec.give(&to, list));
            assert_eq!(t.since(&from, &to), Some((number, BTreeMap::from([(i, vec![(number, event.clone())])]))));
            let s = t.span(&from, &to).unwrap();
            assert_eq!((s.did, s.may.len(), s.open.len()), (BTreeMap::from([(i, vec![(b.time, event.clone())])]), 0, 0));
            assert_eq!(t.told(), Told { blocks: 1, touched: 1, ..Told::default() });
            // the pool's words with that in them
            let (d, mut c) = (&pools.0.defs[i], Contract::new(manager));
            let mut first = [0x11; 32];
            first[..9].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9]);
            c.set_slot(&d.words[0], &first);
            event.put(d, &mut c);
            let is = d.state(&c);
            let Event::Swap { sqrt_price, tick, liquidity, .. } = event else { unreachable!() };
            assert_eq!((is.sqrt_price, is.tick, is.liquidity, &c.slot(&d.words[0])[..9]), (sqrt_price, tick, liquidity, &first[..9]));
        }
    }

    /// Liquidity that is put between two ticks is in range from the lower one on and up to the upper one, which is not of it; what a log
    /// says that no pool can mean is not taken for anything.
    #[test]
    fn what_is_put_into_a_pool_counts_where_its_price_is() {
        for m in made() {
            let log = |name: &str, topics: &[Word], data: &[Word]| {
                let id = m.d.v4.then_some(m.d.id);
                let says: Says = (m.d.holder, [keccak256(name.as_bytes())].into_iter().chain(id).chain(topics.iter().copied()).collect(), data.concat());
                let list = receipts(&[vec![says]]);
                Event::of(&m.d, &receipts::read(&list).unwrap()[0].logs[0]).unwrap()
            };
            let int = |i: i64| crate::uni::int_word(i);
            // so much of it between these ticks (less than nothing: taken out), as this pool's contract says it
            let range = |lower: i64, upper: i64, amount: Word, out: bool| match m.d.v4 {
                true => log("ModifyLiquidity(bytes32,address,int24,int24,int256,bytes32)", &[int(1)], &[int(lower), int(upper), amount, int(0)]),
                false if out => log("Burn(address,int24,int24,uint128,uint256,uint256)", &[int(1), int(lower), int(upper)], &[amount, int(3), int(4)]),
                false => log("Mint(address,address,int24,int24,uint128,uint256,uint256)", &[int(1), int(lower), int(upper)], &[int(9), amount, int(3), int(4)]),
            };
            let mut c = Contract::new(m.d.holder);
            let mut first = [0x11; 32];
            first[9..12].copy_from_slice(&(-200i32).to_be_bytes()[1..]);
            c.set_slot(&m.d.words[0], &first);
            c.set_slot(&m.d.words[3], &word(&1000u128.to_be_bytes()));
            let mut after = |e: Event| {
                e.put(&m.d, &mut c);
                assert_eq!(c.slot(&m.d.words[0]), first, "{e:?}");
                u128::from_be_bytes(c.slot(&m.d.words[3])[16..].try_into().unwrap())
            };
            let less = if m.d.v4 { int(-300) } else { int(300) };
            let all = [range(-200, -190, int(5), false), range(-210, -200, int(70), false), range(-190, 0, int(70), false), range(-210, -190, less, true), range(-210, -190, int(0), true)];
            assert_eq!(all.map(&mut after), [1005, 1005, 1005, 705, 705], "{}", m.d.name);
            // more than there is cannot be taken out, and more than any number of these cannot be put in
            assert_eq!(after(range(-210, -190, if m.d.v4 { int(-706) } else { int(706) }, true)), 705);
            let mut large = [0; 32];
            large[16] = 0x80;
            assert_eq!([range(-210, -190, large, false), range(-210, -190, [0x7f; 32], true)], [Event::Other, Event::Other]);
        }
    }

    /// The pools of one maker have one code but for what was put into it when each was made; and a contract that cannot write is known
    /// by its code.
    #[test]
    fn a_code_is_known_by_all_of_it_but_what_was_put_into_it() {
        let code = |tokens: [u8; 2], op: u8| [&[0x60, 0x7f, 0x7f][..], &[0; 12], &[tokens[0]; 20], &[0x7f], &[0; 12], &[tokens[1]; 20], &[0x7f], &[0xff; 32], &[op, 0x00]].concat();
        assert_eq!(likeness(&code([1, 2], 0x55)), likeness(&code([3, 4], 0x55)));
        assert_ne!(likeness(&code([1, 2], 0x55)), likeness(&code([1, 2], 0x54)));
        let mut other = code([1, 2], 0x55);
        *other.get_mut(3 + 32 + 1 + 32 + 1).unwrap() = 0xfe; // (a constant that is no address)
        assert_ne!(likeness(&other), likeness(&code([1, 2], 0x55)));
        // cut in the middle of a word
        assert_eq!(likeness(&[0x7f, 0, 0]), keccak256(&[0x7f, 0, 0]));
        // reads and returns; writes; what stands behind a push or a stop is not run, but what may be jumped to is
        let writes: [(&[u8], bool); 9] = [
            (&[0x5f, 0x54, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3], false),
            (&[0x5f, 0x5f, 0x55, 0x00], true),
            (&[0x60, 0x55, 0x00], false),
            (&[0x5f, 0x5f, 0xf3, 0x55, 0xf4], false),
            (&[0x5f, 0x5f, 0xf3, 0x5b, 0xf4], true),
            (&[0x36, 0x5f, 0x5f, 0xf4], true),
            (&[0xfe, 0x5b, 0xf2], true),
            (&[0xef, 0x01, 0x00], true),
            (&[], true),
        ];
        for (code, may) in writes {
            assert_eq!(never_writes(code), !may, "{code:?}");
        }
    }
}
