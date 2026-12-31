//! What a node of a part holds when nobody gives it whole contracts: chosen slots of chosen contracts, each proved
//! against a block whose maker signed it, and brought from block to block by proofs.
//!
//! A [`View`] is the part as it is after one block, all of it of that block, never changed once made: whoever reads
//! it goes on reading that block while the next is made. The next is made by [`bring`]: the slots that lately
//! changed are asked for with their proofs, and the hashes in those proofs show of every other slot held that it did
//! not change -- or that this is not shown, and then its proof is asked for as well. Blocks may be passed over: a
//! view goes from any block to any later one.
//!
//! Where the block's transactions were run here ([`crate::ahead`]) there is a belief of what they wrote ([`Written`]). Of
//! a contract whose beliefs come true ([`Habit`]) the account alone is asked for, with the slots that were written and
//! are not held: if the storage root is what the belief makes it, every slot held is proved by that. If not, the slots
//! are asked for as above.
//!
//! Where it is known what the blocks between did to a contract ([`crate::touched`]: by its logs), a contract that they left as it was
//! is not asked for, and of another the slots that they wrote, and no others ([`Known`]). A contract whose storage root says
//! nothing of what is held, because it moves with every block for the sake of others, is held slot by slot then, each a
//! value proved at some block and known to be the same since (a loose [`Piece`]).
//!
//! What is asked for and not held is fetched with its proof at the view's own block, answered, and held from then on:
//! the part is what its users read.
//!
//! Of a contract that is held whole beside the views ([`crate::wholes`]) a view tells every slot, as far as the copy knows what it is after the
//! view's own block.

use crate::far::{Ask, Far, Head, Miss, Which};
use crate::heads::Said;
use crate::wholes::Wholes;
use shard_base::header::Header;
use shard_base::keccak::keccak256;
use shard_evm::{Acct, BlobFee, Env, Keys};
use shard_state::contract::{slot_rlp, slot_word};
use shard_state::Account;
use shard_trie::part::{Change, Cut, Nodes};
use shard_trie::{Part, EMPTY_ROOT};
use std::cell::{Cell, OnceCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

pub type Address = [u8; 20];
pub type Word = [u8; 32];
/// Slots by their contract (none: the account alone).
pub type Wanted = BTreeMap<Address, BTreeSet<Word>>;
/// What the transactions up to some block are believed to have written since a view: slots by their numbers.
pub type Written = BTreeMap<Address, BTreeMap<Word, Word>>;

/// A slot that changed within this many views is asked for with the first proofs of the next.
const HOT: u64 = 200;
/// Slots asked for at the most in a first and in a further round of one contract.
const FIRST: usize = 48;
const FURTHER: usize = 120;
/// Rounds to bring one view: each shows at least one node more on every way still open.
const ROUNDS: u32 = 12;
/// How often one contract is asked for in a view before that is made without it, or not at all.
const TRIES: u32 = 3;
/// A belief is relied on alone -- no slot asked for beside it -- while it comes true this often: a wrong one costs all
/// the view a round.
const ALONE: f32 = 0.8;
/// Where the slots that lately changed are not enough this often, one of each branch at the top is asked for beside
/// them.
const SHORT: f32 = 0.3;

/// One contract as far as it is held.
#[derive(Clone)]
pub struct Piece {
    pub address: Address,
    pub account: Account,
    pub storage: Part,
    /// None: it has code and it is not held.
    pub code: Option<Arc<Vec<u8>>>,
    /// The slots held by their keys in the trie: a proof is asked for by the slot's number.
    numbers: Arc<BTreeMap<Word, Word>>,
    /// Of a contract that is held slot by slot: what each has, and the block where that was proved. (Then `storage` has nothing.)
    loose: Option<Arc<BTreeMap<Word, (Word, u64)>>>,
    /// The view each slot last changed in (those that did since they are held).
    heat: BTreeMap<Word, u64>,
    habit: Arc<Mutex<Habit>>,
}

/// How it lately went with a contract, for asking no more than is needed and no less. (No part of the state: shared by
/// all views.)
#[derive(Clone, Debug, PartialEq)]
struct Habit {
    /// How often what was believed was all that changed: where writes were told, and where none were.
    faith: [f32; 2],
    /// How often the proofs of the slots that lately changed were not enough.
    short: f32,
    /// What a view that came to nothing had found to be needed beside the first proofs. The next one asks for that at once: of a
    /// far side that bears only the first questions of a view, or proves a block only for a moment, none would ever come else.
    owed: BTreeSet<Word>,
}

impl Habit {
    /// These are needed as well: they are remembered until a view is made, the last ones if there are many.
    fn owes(&mut self, slots: &[Word]) {
        if self.owed.len() + slots.len() > FURTHER {
            self.owed.clear();
        }
        self.owed.extend(slots);
    }
}

fn lately(x: &mut f32, is: bool) {
    *x = 0.9 * *x + if is { 0.1 } else { 0.0 };
}

impl Piece {
    fn new(address: Address) -> Piece {
        Piece { address, account: Account::default(), storage: Part::default(), code: None, numbers: Arc::default(), loose: None, heat: BTreeMap::new(), habit: Arc::new(Mutex::new(Habit { faith: [0.5; 2], short: 0.0, owed: BTreeSet::new() })) }
    }

    /// A slot's value. None: not held.
    pub fn slot(&self, slot: &Word) -> Option<Word> {
        if self.account.storage_root == EMPTY_ROOT {
            return Some([0; 32]);
        }
        self.keyed(&keccak256(slot))
    }

    /// The same by its key.
    pub fn keyed(&self, key: &Word) -> Option<Word> {
        match &self.loose {
            Some(l) => l.get(key).map(|x| x.0),
            None => self.storage.get(key).map(value),
        }
    }

    /// The same contract, held slot by slot from here on: what is held was proved at the block `number`, or is known to be the
    /// same there.
    fn loosened(&self, number: u64) -> Piece {
        let is = self.numbers.keys().filter_map(|k| Some((*k, (self.keyed(k)?, number)))).collect();
        Piece { storage: Part::default(), loose: Some(Arc::new(is)), ..self.clone() }
    }

    /// Of a contract held slot by slot, those whose proofs are needed where these may have changed (none said: any may have), but
    /// for what was proved already.
    fn lacks<'a>(&'a self, moves: Option<&'a BTreeSet<Word>>, had: &'a BTreeMap<Word, Word>) -> impl Iterator<Item = Word> + 'a {
        self.numbers.values().filter(move |n| moves.is_none_or(|m| m.contains(*n)) && !had.contains_key(*n)).copied()
    }

    /// The number of a slot that is held, by its key.
    pub fn number_of(&self, key: &Word) -> Option<Word> {
        self.numbers.get(key).copied()
    }

    /// Of a contract held slot by slot, so many of those that were not proved after the block `until`, the eldest first.
    pub fn eldest(&self, until: u64, most: usize) -> Vec<Word> {
        let mut all: Vec<(u64, &Word)> = self.loose.iter().flat_map(|l| l.iter()).map(|(k, x)| (x.1, k)).filter(|x| x.0 <= until).collect();
        all.sort_unstable();
        all.into_iter().take(most).filter_map(|(_, k)| self.numbers.get(k).copied()).collect()
    }

    /// Whether it is held slot by slot.
    pub fn is_loose(&self) -> bool {
        self.loose.is_some()
    }

    /// Whether the slot is followed: of a contract that stores nothing at all every slot is known, and none may be.
    pub fn follows(&self, slot: &Word) -> bool {
        self.numbers.contains_key(&keccak256(slot))
    }

    /// The slots held: (number, value).
    pub fn slots(&self) -> impl Iterator<Item = (Word, Word)> + '_ {
        self.numbers.iter().filter_map(|(k, n)| Some((*n, self.keyed(k)?)))
    }

    /// Their numbers alone.
    pub fn numbers(&self) -> impl Iterator<Item = &Word> {
        self.numbers.values()
    }

    pub fn len(&self) -> usize {
        self.numbers.len()
    }

    /// What its storage is if `told` is all that changed: the nodes on the ways to that, and the slots whose proofs are
    /// needed beside them.
    fn after(&self, told: &BTreeMap<Word, Word>) -> (Nodes, Vec<Word>) {
        let numbers: HashMap<Word, Word> = told.keys().map(|n| (keccak256(n), *n)).collect();
        let writes = numbers.iter().map(|(k, n)| (*k, told[n].iter().position(|b| *b != 0).map_or(Vec::new(), |i| slot_rlp(&told[n][i..])))).collect();
        let (nodes, open) = self.storage.after(&writes);
        (nodes, open.iter().map(|k| numbers[k]).collect())
    }

    /// The slots most likely changed by the next block, by their keys: those that lately were, the latest first.
    fn hot(&self, round: u64) -> Vec<Word> {
        let mut h: Vec<(u64, Word)> = self.heat.iter().filter(|(_, r)| **r + HOT > round).map(|(k, r)| (*r, *k)).collect();
        h.sort_unstable_by(|a, b| b.cmp(a));
        h.into_iter().take(FIRST).map(|(_, k)| k).collect()
    }

    /// The slots to ask for in the first round where no belief is relied on: the hot ones -- and, where these are often
    /// not enough (what is not held changes too, and moves the nodes above what is), one of each branch at the top.
    fn first(&self, hot: &[Word]) -> impl Iterator<Item = Word> + '_ {
        let short = self.habit.lock().unwrap().short > SHORT;
        let bare = |n: &u8| short && hot.iter().all(|k| k[0] >> 4 != *n);
        let one = |n: u8| self.numbers.range([n << 4; 32]..).next().map(|(k, _)| *k).filter(|k| k[0] >> 4 == n);
        let keys: Vec<Word> = hot.iter().copied().chain((0..16).filter(bare).filter_map(one)).collect();
        keys.into_iter().filter_map(|k| self.numbers.get(&k).copied())
    }
}

/// The codes in memory, each by its hash, once, however many views and contracts have it.
static CODES: OnceLock<Mutex<HashMap<Word, Weak<Vec<u8>>>>> = OnceLock::new();

/// The code of this hash, if anything here holds it: an account's hash names its code, whoever it was fetched for.
fn kept(hash: &Word) -> Option<Arc<Vec<u8>>> {
    CODES.get_or_init(Default::default).lock().unwrap().get(hash).and_then(|w| w.upgrade())
}

/// A code held to its hash, to be found by it from then on.
fn shared(hash: Word, code: Vec<u8>) -> Result<Arc<Vec<u8>>, Miss> {
    if keccak256(&code) != hash {
        return Err(Miss::False("a code that is not the account's"));
    }
    if let Some(c) = kept(&hash) {
        return Ok(c);
    }
    let mut g = CODES.get_or_init(Default::default).lock().unwrap();
    if g.len() > 1024 {
        g.retain(|_, w| w.strong_count() > 0);
    }
    let code = Arc::new(code);
    g.insert(hash, Arc::downgrade(&code));
    Ok(code)
}

pub(crate) fn value(v: &[u8]) -> Word {
    if v.is_empty() {
        [0; 32]
    } else {
        slot_word(v).unwrap_or([0; 32]) // (held only where it reads: `bring` sees to it)
    }
}

/// What was proved of a view's block after the view was made: asked for at the door, and not of the part (yet).
#[derive(Default)]
struct Extra {
    accounts: HashMap<Address, Account>,
    slots: HashMap<(Address, Word), Word>,
    codes: HashMap<Word, Arc<Vec<u8>>>,
}

/// The part after one block.
pub struct View {
    pub head: Head,
    /// When the block was heard and when the view was whole (nanoseconds since 1970).
    pub heard: u64,
    pub held: u64,
    pub round: u64,
    /// How many of the views up to this one somebody was asked for.
    pub asked: u64,
    /// Contracts that nobody was asked for, because they are known to be as they were: each with the block where it was proved the
    /// last time. What is held of its storage is as it is after this view's block; what its account has may not be, as money can
    /// be sent to it without a word of its own.
    pub since: BTreeMap<Address, u64>,
    pub pieces: BTreeMap<Address, Arc<Piece>>,
    /// The contracts that are held whole beside the views, if any are.
    pub whole: Option<Arc<Wholes>>,
    extra: Mutex<Extra>,
}

/// What bringing a view cost.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cost {
    pub rounds: u32,
    /// Slots asked for in the first round, and in those after it.
    pub first: u32,
    pub further: u32,
    /// Contracts held before whose storage changed; of those, the ones that changed just as it was believed.
    pub moved: u32,
    pub believed: u32,
}

/// What a view changed of one contract: its account and the slots that changed, by their trie keys, with their values
/// after. A slot newly held is told too.
pub struct Moved {
    pub address: Address,
    pub slots: Vec<(Word, Word)>,
    /// The nodes of the proofs that came for it: they show slots that the view does not hold as well, where these were asked for
    /// because they were written ([`Known::moves`]).
    pub nodes: Nodes,
}

/// What is known of the blocks after a view before anybody is asked for the next one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Known {
    /// Which slots of a contract that is held may have changed, those that are not held among them where they are known: no other
    /// did. (None at all: it is as it was.) Of a contract that is not named here anything may have.
    pub moves: BTreeMap<Address, BTreeSet<Word>>,
    /// Contracts that are to be proved though they are known to be as they were: the account at the least, and these slots.
    pub check: BTreeMap<Address, Vec<Word>>,
    /// Contracts that are held slot by slot.
    pub loose: BTreeSet<Address>,
    /// Some of it is guessed: it is looked at again before an answer is relied on.
    pub guess: bool,
}

/// The same up to this block; or, where it is not known yet which one the next view is of, up to the newest that was heard.
pub type Knows<'a> = &'a dyn Fn(Option<&Said>) -> Known;

struct Job {
    old: Arc<Piece>,
    /// Nobody is asked for it: it is as it was, as far as is known.
    still: bool,
    /// Of one that is held slot by slot: what was proved of it at the view's block so far.
    had: BTreeMap<Word, Word>,
    new: Vec<Word>,
    ask: Vec<Word>,
    /// The belief is relied on alone (until it was not enough).
    alone: bool,
    /// The nodes made of what was told; the keys told of that are proved beside them; and the hot ones.
    made: HashSet<Word>,
    open: Vec<Word>,
    hot: Vec<Word>,
    nodes: Nodes,
    account: Account,
    done: Option<Arc<Piece>>,
    changes: Vec<Change>,
    /// The same of one held slot by slot: their keys, and what they have now.
    changed: Vec<(Word, Word)>,
    /// Why it was not given the last time, if it was not; and how often it was not: any call may fail for once, so it is asked
    /// for again in the next rounds, `TRIES` times in all.
    ill: Option<Miss>,
    tries: u32,
}

impl Job {
    fn fails(&mut self, m: Miss) {
        (self.ill, self.tries) = (Some(m), self.tries + 1);
    }

    fn lost(&self) -> bool {
        self.ill.is_some() && self.tries >= TRIES
    }

    fn open(&self) -> bool {
        self.done.is_none() && !self.lost()
    }

    /// Of a contract held slot by slot: it as it is after the block `number`, where all that it lacked was proved. Whether
    /// anything that was held changed.
    fn take(&mut self, number: u64, asked: u64) -> bool {
        let mut moved = false;
        let mut p = Piece { account: self.account.clone(), ..(*self.old).clone() };
        if p.account.code_hash != self.old.account.code_hash {
            p.code = None;
        }
        let is = Arc::make_mut(p.loose.get_or_insert_default());
        for (slot, new) in &self.had {
            let key = keccak256(slot);
            let old = is.insert(key, (*new, number)).map(|x| x.0);
            if old != Some(*new) {
                if old.is_some() {
                    p.heat.insert(key, asked);
                    moved = true;
                } else {
                    Arc::make_mut(&mut p.numbers).insert(key, *slot);
                }
                self.changed.push((key, *new));
            }
        }
        self.done = Some(Arc::new(p));
        moved
    }
}

impl View {
    pub fn number(&self) -> u64 {
        self.head.block.number
    }

    pub fn hash(&self) -> Word {
        self.head.block.hash
    }

    /// An account as it is after the block. None: not held.
    pub fn account(&self, a: &Address) -> Option<Account> {
        self.pieces.get(a).map(|p| p.account.clone()).or_else(|| self.extra.lock().unwrap().accounts.get(a).cloned())
    }

    pub fn slot(&self, a: &Address, k: &Word) -> Option<Word> {
        if let Some(v) = self.pieces.get(a).and_then(|p| p.slot(k)).or_else(|| self.copied(a, k)) {
            return Some(v);
        }
        let g = self.extra.lock().unwrap();
        g.slots.get(&(*a, *k)).copied().or_else(|| g.accounts.get(a).filter(|x| x.storage_root == EMPTY_ROOT).map(|_| [0; 32]))
    }

    /// What a contract that is held whole has in the slot after this block. None: it is none of these, or that is not known.
    pub fn copied(&self, a: &Address, k: &Word) -> Option<Word> {
        self.whole.as_ref()?.slot(&self.hash(), a, k)
    }

    /// The code of an account. None: not held. (Nothing, for an account known to have none.)
    pub fn code(&self, a: &Address) -> Option<Arc<Vec<u8>>> {
        let acct = self.account(a)?;
        if !acct.has_code() {
            return Some(Arc::default());
        }
        let here = self.pieces.get(a).and_then(|p| p.code.clone()).or_else(|| self.extra.lock().unwrap().codes.get(&acct.code_hash).cloned());
        here.or_else(|| kept(&acct.code_hash))
    }

    pub fn slots(&self) -> usize {
        self.pieces.values().map(|p| p.len()).sum()
    }

    /// The same with some slots not held any more: for the next view to be made from.
    pub fn without(&self, slots: &Wanted) -> View {
        let mut pieces = self.pieces.clone();
        for (a, s) in slots {
            if let Some(p) = pieces.get_mut(a) {
                let p = Arc::make_mut(p);
                for k in s.iter().map(|s| keccak256(s)) {
                    match &mut p.loose {
                        Some(l) => drop(Arc::make_mut(l).remove(&k)),
                        None => p.storage.forget(&k),
                    }
                    Arc::make_mut(&mut p.numbers).remove(&k);
                    p.heat.remove(&k);
                }
            }
        }
        View { head: self.head.clone(), heard: self.heard, held: self.held, round: self.round, asked: self.asked, since: self.since.clone(), pieces, whole: self.whole.clone(), extra: Mutex::default() }
    }

    /// The block where a contract was proved the last time.
    pub fn proved(&self, a: &Address) -> u64 {
        self.since.get(a).copied().unwrap_or(self.number())
    }

    /// The same of these slots of it: of the one where that is the longest ago.
    pub fn proved_of(&self, a: &Address, slots: &[Word]) -> u64 {
        let loose = self.pieces.get(a).and_then(|p| p.loose.as_ref());
        let eldest = |l: &Arc<BTreeMap<Word, (Word, u64)>>| slots.iter().filter_map(|s| l.get(&keccak256(s))).map(|x| x.1).min();
        loose.map_or_else(|| self.proved(a), |l| eldest(l).unwrap_or(self.number()))
    }

    /// The view after a block that left all that is held as it was, made of this one and the block's header alone.
    pub fn carried(&self, head: Head, heard: u64) -> View {
        let since = self.pieces.keys().map(|a| (*a, self.proved(a))).collect();
        View { head, heard, held: shard_base::now_ns(), round: self.round + 1, asked: self.asked, since, pieces: self.pieces.clone(), whole: self.whole.clone(), extra: Mutex::default() }
    }

    /// The same view of the same block with nothing held: what is read of it is fetched, with a proof at that block.
    pub fn bare(&self) -> View {
        View { head: self.head.clone(), heard: self.heard, held: self.held, round: self.round, asked: self.asked, since: BTreeMap::new(), pieces: BTreeMap::new(), whole: None, extra: Mutex::default() }
    }

    /// Fetches what is missing, each piece proved against this view's block, and keeps it beside the view: all that is given,
    /// and why the first was not that is not. (Another far side is then asked for the rest alone.)
    pub fn fetch(&self, far: &mut Far, missing: &Keys, wait: Duration) -> Result<(), Miss> {
        let mut asks: BTreeMap<Address, Vec<Word>> = BTreeMap::new();
        for (a, s) in missing.slots.iter().flat_map(|(a, s)| s.iter().map(move |s| (a, s))).filter(|(a, s)| self.slot(a, s).is_none()) {
            asks.entry(*a).or_default().push(*s);
        }
        for a in missing.accounts.iter().filter(|a| self.account(a).is_none()).chain(missing.codes.iter().filter(|a| self.code(a).is_none())) {
            asks.entry(*a).or_default();
        }
        let asks: Vec<Ask> = asks.into_iter().map(|(address, slots)| Ask { address, slots }).collect();
        // (an account not known yet may have code: asked for in the same breath; one of which slots alone are missing is
        // known to whoever asks)
        let codes: Vec<Address> = asks.iter().map(|a| a.address).filter(|a| (missing.accounts.contains(a) || missing.codes.contains(a)) && self.code(a).is_none()).collect();
        if asks.is_empty() {
            return Ok(());
        }
        let (_, got, given) = far.prove(&self.hash(), Some(&self.head), &asks, &codes, wait)?;
        let mut given: BTreeMap<Address, Result<Vec<u8>, Miss>> = codes.into_iter().zip(given).collect();
        let (mut g, mut why) = (self.extra.lock().unwrap(), None);
        for (ask, p) in asks.iter().zip(got) {
            let one = p.and_then(|p| {
                let keys: Vec<Word> = ask.slots.iter().map(|s| keccak256(s)).collect();
                let mut part = Part::default();
                part.follow(p.account.storage_root, &keys, &p.nodes).map_err(|_| Miss::False("slots' proofs that do not lead to the account's storage root"))?;
                let is: Vec<&[u8]> = keys.iter().map(|k| part.get(k).unwrap_or(&[])).collect();
                if is.iter().any(|v| !v.is_empty() && slot_word(v).is_none()) {
                    return Err(Miss::False("a slot's value that does not read"));
                }
                let code = given.remove(&ask.address).transpose()?.map(|c| shared(p.account.code_hash, c)).transpose()?;
                Ok((ask.slots.iter().zip(is).map(|(s, v)| (*s, value(v))).collect::<Vec<_>>(), code, p.account))
            });
            match one {
                Ok((slots, code, account)) => {
                    g.slots.extend(slots.into_iter().map(|(s, v)| ((ask.address, s), v)));
                    g.codes.extend(code.map(|c| (account.code_hash, c)));
                    g.accounts.insert(ask.address, account);
                }
                Err(m) => {
                    why.get_or_insert(m);
                }
            }
        }
        why.map_or(Ok(()), Err)
    }

    /// The header's own fields a call can ask for.
    pub fn env(&self, chain: u64, nitro: bool) -> Env {
        env_of(&self.head.raw, &self.head.block, chain, nitro)
    }
}

/// What a call can ask for of the block it runs in, by its header (`raw`, that `block` was read from).
pub(crate) fn env_of(raw: &[u8], block: &crate::chain::Block, chain: u64, nitro: bool) -> Env {
    let h = Header::read(raw).expect("a header that was read");
    let word = |i: usize| -> Word { h.fields[i].bytes().and_then(|b| b.try_into().ok()).unwrap_or([0; 32]) };
    let mix = word(13);
    Env {
        chain,
        // on a Nitro chain NUMBER is Ethereum's block, as the header carries it, and PREVRANDAO is 1
        number: if nitro { crate::nitro::l1_block_of(&mix).0 } else { block.number },
        time: block.time,
        base_fee: block.base_fee,
        coinbase: h.fields[2].body.try_into().unwrap_or([0; 20]),
        gas_limit: h.fields[9].uint().unwrap_or(u64::MAX),
        prevrandao: if nitro { shard_state::bal::word(&[1]) } else { mix },
        // (a header that names the block's access list is one of Amsterdam's; a Nitro chain has none)
        amsterdam: !nitro && h.fields.len() > 21,
        slot: h.fields.get(22).and_then(|f| f.uint()).unwrap_or(0),
        floor: true,
        tips: true,
        // (by what rule an excess is priced changes with the chain's forks, and no header says it)
        blob_fee: match h.fields.get(18).filter(|_| !nitro).map(|f| f.uint()) {
            None => BlobFee::Not,
            Some(Some(0)) => BlobFee::Least,
            Some(_) => BlobFee::Unknown,
        },
        // (code is as long as on Ethereum there, and on the OP Stack. Robinhood Chain allows more, and how much no header says: their
        // nodes were asked on 2026-12-24)
        sizes: !nitro || chain == 42161,
        most: None,
    }
}

/// What a view may be made without.
pub struct Left<'a> {
    /// Whether it may be without this contract, if so many are not given, this one among them.
    pub may: &'a dyn Fn(&Address, usize) -> bool,
    /// The contracts that were not given, or not truly, each with why: those the view was made without -- or for which it was
    /// not made, one of them being one it may not be without. None where none at all was given, or the answer was no use as a
    /// whole: that is about the far side.
    pub out: BTreeMap<Address, Miss>,
    /// How many rounds of questions it was, the one that was not answered among them; and of which block, where that was
    /// whichever is the far side's newest, as far as it said.
    pub rounds: u32,
    pub number: Option<u64>,
}

impl Left<'_> {
    /// Nothing is left out.
    #[cfg(test)]
    pub fn none() -> Left<'static> {
        Left { may: &|_, _| false, out: BTreeMap::new(), rounds: 0, number: None }
    }

    /// Whether the view can be made of those `jobs` that are not lost; or why not.
    fn of(&mut self, jobs: &[Job]) -> Result<(), Miss> {
        // (nothing at all came: that is no matter of one contract, and nothing to ask for again. But where one or two are all
        // there is to ask for, these may have failed for once)
        let asked: Vec<&Job> = jobs.iter().filter(|j| !j.still).collect();
        let none = asked.iter().all(|j| j.ill.is_some()) && (asked.len() > 2 || asked.iter().all(|j| j.lost()));
        if let Some(m) = asked.first().and_then(|j| j.ill.clone()).filter(|_| none) {
            return Err(m);
        }
        let ill: BTreeMap<Address, Miss> = jobs.iter().filter(|j| j.lost()).filter_map(|j| Some((j.old.address, j.ill.clone()?))).collect();
        let Some(m) = ill.iter().find(|(a, _)| !(self.may)(a, ill.len())).map(|x| x.1.clone()) else { return Ok(()) };
        self.out = ill;
        Err(m)
    }
}

/// Of which block a view is asked for: this one; or whichever is the far side's newest, if it is one that is wanted.
#[derive(Clone, Copy)]
pub enum Of<'a> {
    Block(&'a Said),
    Newest(Which<'a>),
}

impl<'a> From<&'a Said> for Of<'a> {
    fn from(said: &'a Said) -> Of<'a> {
        Of::Block(said)
    }
}

/// The view after the block that `of` says, from the view before (`None`: from nothing), with `more` taken in and the
/// contracts `drop` says let go. `told`: what the blocks between are believed to have written. Everything in the view is
/// proved against the header that hashes to what `said` names, whatever was believed. A contract that is not given, or not
/// truly, is left out if it may be (`left`). Or why the view could not be made; nothing is changed by trying.
///
/// Of the far side's newest block (`Of::Newest`) all is asked at once; what came of another block, and what is owed after that,
/// is asked for by the hash of the one it turned out to be. That may be too late: then the next view asks at first for what this
/// one lacked. And so that it is not, the word of that block, which has to come from who makes the blocks, is waited for at the
/// end only, where it is not here yet. Without it there is no view.
///
/// Where it is known what the blocks since the view before did to some of what is held (`knows`) what they left as it was is not
/// asked for. It is asked again once it is known of which block the view is: it may be a later one than was thought.
#[allow(clippy::too_many_arguments)]
pub fn bring_known<'a>(far: &mut Far, from: Option<&View>, of: impl Into<Of<'a>>, more: &Wanted, drop: &BTreeSet<Address>, told: Option<&Written>, wait: Duration, left: &mut Left, knows: Option<Knows>) -> Result<(View, Vec<Moved>, Cost), Miss> {
    left.out.clear();
    let of: Of = of.into();
    let (round, asked, base) = from.map_or((1, 1, 0), |v| (v.round + 1, v.asked + 1, v.number()));
    let first = knows.map(|k| k(if let Of::Block(said) = of { Some(said) } else { None })).unwrap_or_default();
    // (the block up to which what is known was asked for, once the view's own block is known)
    let mut judged: Option<u64> = if let Of::Block(said) = of { Some(said.number) } else { None };
    let mut jobs: Vec<Job> = Vec::new();
    let empty = BTreeMap::new();
    let old = from.map_or(&empty, |v| &v.pieces);
    let fresh = more.keys().filter(|a| !old.contains_key(*a)).map(|a| Arc::new(Piece::new(*a)));
    for piece in old.values().filter(|p| !drop.contains(&p.address)).cloned().chain(fresh) {
        let new: Vec<Word> = more.get(&piece.address).into_iter().flatten().filter(|s| !piece.numbers.contains_key(&keccak256(*s))).copied().collect();
        let was_held = old.contains_key(&piece.address);
        let moves = first.moves.get(&piece.address).filter(|_| was_held);
        let still = was_held && new.is_empty() && piece.code.is_some() && moves.is_some_and(|m| m.is_empty()) && !first.check.contains_key(&piece.address);
        let piece = if first.loose.contains(&piece.address) && piece.loose.is_none() { Arc::new(piece.loosened(base)) } else { piece };
        if still || piece.loose.is_some() {
            // (what is let go with this question is not proved again: it would be held anew, and nobody would let it go any more)
            let also = first.check.get(&piece.address).into_iter().flatten().filter(|s| !still && piece.follows(s));
            let ask: BTreeSet<Word> = if still { BTreeSet::new() } else { piece.lacks(moves, &BTreeMap::new()).chain(new.iter().chain(also).copied()).collect() };
            let ask = ask.into_iter().collect();
            jobs.push(Job { account: piece.account.clone(), done: still.then(|| piece.clone()), old: piece, still, had: BTreeMap::new(), new, ask, alone: false, made: HashSet::new(), open: Vec::new(), hot: Vec::new(), nodes: Nodes::default(), changes: Vec::new(), changed: Vec::new(), ill: None, tries: 0 });
            continue;
        }
        // (one that is not told of is believed not to have changed)
        let (nodes, open) = told.and_then(|t| t.get(&piece.address)).map(|w| piece.after(w)).unwrap_or_default();
        let quiet = nodes.is_empty() && open.is_empty();
        let habit = piece.habit.lock().unwrap().clone();
        let alone = moves.is_none() && told.is_some() && open.len() <= FIRST && habit.owed.is_empty() && habit.faith[quiet as usize] >= ALONE;
        let hot = piece.hot(asked);
        let mut ask: BTreeSet<Word> = open.iter().take(FIRST).chain(&new).chain(&habit.owed).copied().collect();
        match moves {
            Some(m) => ask.extend(m),
            None if !alone => ask.extend(piece.first(&hot)),
            None => {}
        }
        let made = nodes.hashes().copied().collect();
        let open = open.iter().map(|n| keccak256(n)).collect();
        jobs.push(Job { account: piece.account.clone(), old: piece, still: false, had: BTreeMap::new(), new, ask: ask.into_iter().collect(), alone, made, open, hot, nodes, done: None, changes: Vec::new(), changed: Vec::new(), ill: None, tries: 0 });
    }
    let mut cost = Cost::default();
    let until = Instant::now() + wait;
    let found: OnceCell<Said> = OnceCell::new();
    let mut known = if let Of::Block(said) = of { Some(said) } else { None };
    let mut hash = known.map(|said| said.hash);
    // (where what its maker signed says all of the header there is nothing to ask for it)
    let mut head: Option<Head> = known.and_then(Head::of);
    let mut codes: HashMap<Address, Result<Vec<u8>, Miss>> = HashMap::new();
    let mut long = Duration::ZERO;
    let said: &Said = loop {
        if let Some(h) = head.as_ref().filter(|_| !jobs.iter().any(|j| j.open())) {
            // (all of it was proved of a block for which nothing speaks yet but its own header)
            let said = match (known, of) {
                (Some(said), _) => said,
                (None, Of::Newest(which)) => match which(&[h.block.state_root], Some(h.block.number), until) {
                    (Some(said), _) if said.hash == h.block.hash => found.get_or_init(|| said),
                    (Some(_), _) => return Err(Miss::False("a header that is not the block's")),
                    (None, unheard) => return Err(if unheard { Miss::Unheard } else { Miss::NoBlock }),
                },
                (None, Of::Block(said)) => said,
            };
            if let Some(k) = knows.filter(|_| judged != Some(said.number)) {
                again_by(&mut jobs, &k(Some(said)), asked);
            }
            (known, judged) = (Some(said), Some(said.number));
            if !jobs.iter().any(|j| j.open()) {
                break said;
            }
        }
        let rest = until.saturating_duration_since(Instant::now());
        // (what was not given is asked for again only if there is time for one more round like the last)
        let again = cost.rounds > 0 && head.is_some() && jobs.iter().filter(|j| j.open()).all(|j| j.ill.is_some());
        let late = cost.rounds > 0 && rest < if again { (long * 3 / 2).max(Duration::from_millis(5)) } else { Duration::from_millis(5) };
        if late && (head.is_none() || jobs.iter().any(|j| j.open() && j.ill.is_none())) || cost.rounds == ROUNDS && head.is_none() {
            return Err(Miss::Broken(format!("not proved whole in {} rounds and {} ms", cost.rounds, wait.saturating_sub(rest).as_millis())));
        }
        if late || cost.rounds == ROUNDS {
            for j in jobs.iter_mut().filter(|j| j.open()) {
                (j.ill, j.tries) = (j.ill.take().or(Some(Miss::Broken(format!("not proved whole in {ROUNDS} rounds")))), TRIES);
            }
            left.of(&jobs)?;
            continue;
        }
        let open: Vec<usize> = (0..jobs.len()).filter(|i| jobs[*i].open()).collect();
        let asks: Vec<Ask> = open.iter().map(|i| Ask { address: jobs[*i].old.address, slots: jobs[*i].ask.clone() }).collect();
        // codes not held yet come with the first proofs
        let want: Vec<Address> = if cost.rounds == 0 { jobs.iter().filter(|j| j.old.code.is_none()).map(|j| j.old.address).collect() } else { Vec::new() };
        let slots: usize = asks.iter().map(|a| a.slots.len()).sum();
        *(if cost.rounds == 0 { &mut cost.first } else { &mut cost.further }) += slots as u32;
        cost.rounds += 1;
        left.rounds = cost.rounds;
        let t = Instant::now();
        let came = match (hash, of) {
            (None, Of::Newest(which)) => far.newest(&asks, &want, rest, which).map(|n| {
                (left.number, hash) = (Some(n.of.0), Some(n.of.1));
                known = n.said.map(|said| found.get_or_init(|| said));
                (n.head, n.got, n.codes)
            }),
            _ => far.prove(&hash.unwrap(), head.as_ref(), &asks, &want, rest).map(|(h, got, codes)| (Some(h), got.into_iter().map(Some).collect(), codes)),
        };
        let (h, got, given) = match came {
            Ok(got) => got,
            // (and if that does not come at all, the rest is there all the same)
            Err(_) if again && open.iter().all(|i| (left.may)(&jobs[*i].old.address, open.len())) => {
                open.iter().for_each(|i| jobs[*i].tries = TRIES);
                continue;
            }
            Err(m) => return Err(m.having(rest, wait)),
        };
        long = t.elapsed();
        if h.as_ref().zip(known).is_some_and(|(h, said)| said.state_root.is_some_and(|r| r != h.block.state_root) || h.block.number != said.number) {
            return Err(Miss::False("a header whose number or state root is not what the block's maker signed"));
        }
        codes.extend(want.into_iter().zip(given));
        head = h.or(head).or_else(|| known.and_then(Head::of));
        for (i, p) in open.into_iter().zip(got) {
            let j = &mut jobs[i];
            // (it was proved of another block: once more, of this one)
            let Some(p) = p else { continue };
            let p = match p {
                Ok(p) => p,
                Err(m) => {
                    j.fails(m);
                    continue;
                }
            };
            j.ill = None;
            if j.old.loose.is_some() {
                match p.words(&j.ask) {
                    Ok(is) => j.had.extend(j.ask.iter().copied().zip(is)),
                    Err(m) => {
                        j.fails(m);
                        continue;
                    }
                }
                j.account = p.account;
                j.done = Some(j.old.clone()); // (what it is after this block is made of all that was proved, at the end)
                continue;
            }
            j.account = p.account;
            j.nodes.join(p.nodes);
            let keys: Vec<Word> = j.new.iter().map(|s| keccak256(s)).collect();
            let was_held = old.contains_key(&j.old.address);
            let quiet = j.made.is_empty() && j.open.is_empty();
            if keys.is_empty() && j.account.storage_root == j.old.storage.root() {
                // nothing of its storage moved: every slot is as it was
                if was_held && told.is_some() {
                    lately(&mut j.old.habit.lock().unwrap().faith[quiet as usize], quiet);
                }
                // (its code may have come all the same: a contract made whose constructor stores nothing, an account's delegation)
                let code = j.old.code.clone().filter(|_| j.account.code_hash == j.old.account.code_hash);
                j.done = Some(if j.account == j.old.account { j.old.clone() } else { Arc::new(Piece { account: j.account.clone(), code, ..(*j.old).clone() }) });
                continue;
            }
            let mut storage = j.old.storage.clone();
            match storage.follow(j.account.storage_root, &keys, &j.nodes) {
                Ok(changes) => {
                    if was_held && keys.is_empty() {
                        // what would have been enough: the belief alone; the hot slots beside it
                        let right = told.is_some() && storage.enough(&j.old.storage, &j.made, &j.open);
                        let hot = right || storage.enough(&j.old.storage, &j.made, &[&j.open[..], &j.hot[..]].concat());
                        (cost.moved, cost.believed) = (cost.moved + 1, cost.believed + right as u32);
                        let mut h = j.old.habit.lock().unwrap();
                        lately(&mut h.short, !hot);
                        if told.is_some() {
                            lately(&mut h.faith[quiet as usize], right);
                        }
                    }
                    if changes.iter().any(|c| !c.new.is_empty() && slot_word(&c.new).is_none()) {
                        j.fails(Miss::False("a slot's value that does not read"));
                        continue;
                    }
                    let mut p = Piece { account: j.account.clone(), storage, ..(*j.old).clone() };
                    if !j.new.is_empty() {
                        Arc::make_mut(&mut p.numbers).extend(keys.iter().copied().zip(j.new.iter().copied()));
                    }
                    for c in changes.iter().filter(|c| c.old.is_some()) {
                        p.heat.insert(c.key, asked);
                    }
                    if p.account.code_hash != j.old.account.code_hash {
                        p.code = None;
                    }
                    j.changes = changes;
                    j.done = Some(Arc::new(p));
                }
                Err(Cut::Owed(_)) if std::mem::take(&mut j.alone) && !j.hot.is_empty() => j.ask = j.old.first(&j.hot).collect(),
                Err(Cut::Owed(groups)) => {
                    // all that is owed, or, of much, some of each group: their nodes may show the rest unmoved
                    let owed: usize = groups.iter().map(|g| g.len()).sum();
                    let each = if owed <= FURTHER { usize::MAX } else { (FURTHER / groups.len()).max(1) };
                    let number = |k: &Word| j.old.numbers.get(k).copied().or_else(|| j.new.iter().find(|s| keccak256(*s) == *k).copied());
                    j.ask = groups.iter().flat_map(|g| g.iter().step_by((g.len() / each.min(g.len())).max(1)).take(each)).filter_map(number).collect();
                    j.old.habit.lock().unwrap().owes(&j.ask);
                }
                Err(Cut::Bad(_)) => {
                    j.nodes = Nodes::default();
                    j.fails(Miss::False("a storage node that does not read"));
                }
            }
        }
        left.of(&jobs)?;
        if let (Some(k), Some(said)) = (knows, known.filter(|s| judged != Some(s.number))) {
            judged = Some(said.number);
            again_by(&mut jobs, &k(Some(said)), asked);
        }
    };
    let head = head.unwrap();
    for j in jobs.iter_mut().filter(|j| !j.still && j.old.loose.is_some() && j.done.is_some()) {
        cost.moved += j.take(head.block.number, asked) as u32;
    }
    for j in &mut jobs {
        let Some(p) = j.done.as_mut().filter(|p| p.code.is_none()) else { continue };
        let code = match codes.remove(&p.address) {
            _ if !p.account.has_code() => Arc::default(),
            // (it changed since, or was not asked for: it comes with the next view)
            None => continue,
            Some(c) => match c.and_then(|c| shared(p.account.code_hash, c)) {
                Ok(c) => c,
                Err(m) => {
                    (j.ill, j.tries) = (Some(m), TRIES);
                    continue;
                }
            },
        };
        Arc::make_mut(p).code = Some(code);
    }
    left.of(&jobs)?;
    left.out = jobs.iter_mut().filter_map(|j| Some((j.old.address, j.ill.take()?))).collect();
    let (mut pieces, mut moved, mut since) = (BTreeMap::new(), Vec::new(), BTreeMap::new());
    for mut j in jobs.into_iter().filter(|j| !left.out.contains_key(&j.old.address)) {
        let (p, nodes) = (j.done.unwrap(), std::mem::take(&mut j.nodes));
        if let Some(v) = from.filter(|_| j.still) {
            since.insert(p.address, v.proved(&p.address));
        }
        p.habit.lock().unwrap().owed.clear();
        if !j.changes.is_empty() || !j.changed.is_empty() || p.account != j.old.account || p.numbers.is_empty() && !old.contains_key(&p.address) {
            moved.push(Moved { address: p.address, slots: j.changes.iter().map(|c| (c.key, value(&c.new))).chain(j.changed).collect(), nodes });
        }
        pieces.insert(p.address, p);
    }
    Ok((View { head, heard: said.heard, held: shard_base::now_ns(), round, asked, since, pieces, whole: None, extra: Mutex::default() }, moved, cost))
}

/// What is known now of the blocks up to the view's own: what is held as it was and was touched after all is asked for, and so are
/// slots of one held slot by slot that were not proved at this block. Of such a one a question may be open still that was made before
/// it was known which block the view is of: that one lacks what the blocks since did, and no root would show it. So it is made anew too.
fn again_by(jobs: &mut [Job], known: &Known, asked: u64) {
    for j in jobs.iter_mut().filter(|j| j.still || j.old.loose.is_some()) {
        let moves = known.moves.get(&j.old.address);
        let ask: BTreeSet<Word> = if j.old.loose.is_some() {
            // (what is open stays asked for: slots that are new here are among it)
            let open = j.ask.iter().filter(|_| j.done.is_none()).copied();
            j.old.lacks(moves, &j.had).chain(open).collect()
        } else {
            moves.map_or_else(|| j.old.first(&j.old.hot(asked)).collect(), |m| m.iter().copied().collect())
        };
        // (nothing lacks; or its account alone was asked for, and did not come yet)
        if ask.is_empty() && (j.done.is_none() || j.old.loose.is_some() || moves.is_some()) {
            continue;
        }
        (j.done, j.still, j.ask) = (None, false, ask.into_iter().collect());
    }
}

/// A view as a call reads it.
pub struct StateOf<'a> {
    pub view: &'a View,
    pub nitro: bool,
    pub chain: u64,
    /// The hashes of blocks near the view's: (first number, hashes).
    pub hashes: &'a dyn Fn(u64) -> Option<Word>,
    /// What the blocks after the view's wrote (a forecast: [`crate::ahead`]), and the last of them.
    pub over: Option<&'a crate::ahead::Over>,
    /// Of that also what was written over values the view does not hold ([`crate::ahead::Over::sure`]).
    pub leaning: bool,
    pub number: Option<u64>,
    /// Set when the call needed what no EVM has: ArbOS's own contracts, a program of another machine.
    pub foreign: Cell<Option<&'static str>>,
}

/// Nitro's own contracts: code of the node itself, at addresses of their own (0x64 .. 0x74, 0xff).
static ARBOS: [Address; 18] = {
    let (mut all, mut i) = ([[0; 20]; 18], 0);
    while i < 18 {
        all[i][19] = if i < 17 { 0x64 + i as u8 } else { 0xff };
        i += 1;
    }
    all
};

/// Which of them an address is, by its last byte.
pub fn arbos(a: &Address) -> Option<u8> {
    (a[..19] == [0; 19] && matches!(a[19], 0x64..=0x74 | 0xff)).then_some(a[19])
}

/// What Base's nodes answer themselves: its tokens (B20: 0xb2, nine zero bytes, the kind, the rest) whether made yet or not,
/// their factory (which has no code at all), the registries, and what a transaction's sender is told of itself.
fn bases_own(a: &Address) -> bool {
    a[0] == 0xb2 && a[1..10] == [0; 9] || (a[..2] == [0xb2, 0x0f] || a[..2] == [0x84, 0x53] || a[..2] == [0x81, 0x30]) && a[2..18] == [0; 16]
}

/// ArbSys (0x64) as far as contracts ask it for the chain's own block number and id. Asked for anything else, it reads a slot
/// of its own: that is how it is seen here ([`StateOf`]) that the call needs what is not here.
///
/// It takes as much gas for that as it does there, 803: a look at ArbOS's state (800), and 3 for a word that is handed back. What
/// the code here takes less goes for nothing: 710 for a power of nought whose exponent has 14 bytes, and 1 for each `JUMPDEST`.
fn arbsys(number: u64, chain: u64) -> Vec<u8> {
    let mut c = vec![0x5f, 0x35, 0x60, 0xe0, 0x1c]; // the selector
    for (selector, to) in [([0xa3, 0xb1, 0xb3, 0x1d], 0x1c), ([0xd1, 0x27, 0xf5, 0x4a], 0x63)] {
        c.extend([0x80, 0x63]);
        c.extend(selector);
        c.extend([0x14, 0x60, to, 0x57]); // is it this one: go
    }
    c.extend([0x5f, 0x54, 0xfe]);
    for (at, left, answer) in [(0x1c, 36, number), (0x63, 14, chain)] {
        debug_assert_eq!(c.len(), at, "where the answer begins");
        c.extend(std::iter::repeat_n(0x5b, 1 + left));
        c.push(0x6d);
        c.extend([0xff; 14]);
        c.extend([0x5f, 0x0a, 0x50, 0x67]);
        c.extend(answer.to_be_bytes());
        c.extend([0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3]);
        c.push(0xfe);
    }
    c
}

impl shard_evm::State for StateOf<'_> {
    fn account(&self, a: &Address) -> Option<Acct> {
        if let (true, Some(n)) = (self.nitro, arbos(a)) {
            let code = if n == 0x64 {
                arbsys(self.number.unwrap_or(self.view.number()), self.chain)
            } else {
                self.foreign.set(Some("one of ArbOS's own contracts"));
                vec![0xfe]
            };
            return Some(Acct { nonce: 0, balance: [0; 32], code_hash: keccak256(&code), code: Some(Arc::new(code)) });
        }
        if matches!(self.chain, 8453 | 84532) && bases_own(a) {
            self.foreign.set(Some("one of Base's own contracts"));
            return Some(Acct { nonce: 1, balance: [0; 32], code_hash: keccak256(&[0xfe]), code: Some(Arc::new(vec![0xfe])) });
        }
        let x = self.view.account(a)?;
        let code = self.view.code(a);
        // (no contract's code can begin with 0xef: it is a mark, of an account's delegation or of what is run elsewhere)
        if let Some(c) = code.as_ref().filter(|c| c.first() == Some(&0xef) && !c.starts_with(&[0xef, 0x01, 0x00])) {
            self.foreign.set(Some(if c.starts_with(&[0xef, 0xf0]) { "a Stylus program (WebAssembly)" } else { "a contract that is the chain's nodes' own code" }));
        }
        let after = self.over.and_then(|o| if self.leaning { o.accounts.get(a).copied() } else { o.sure_account(a) });
        let (nonce, balance) = after.unwrap_or((x.nonce, shard_state::bal::word(&x.balance)));
        Some(Acct { nonce, balance, code_hash: x.code_hash, code })
    }

    fn slot(&self, a: &Address, k: &Word) -> Option<Word> {
        if let (true, Some(n)) = (self.nitro, arbos(a)) {
            self.foreign.set(Some(if n == 0x64 { "a method of ArbSys that only the chain's own nodes answer" } else { "one of ArbOS's own contracts" }));
            return Some([0; 32]);
        }
        self.over.and_then(|o| if self.leaning { o.slot(a, k) } else { o.sure(a, k) }).or_else(|| self.view.slot(a, k))
    }

    fn block_hash(&self, n: u64) -> Option<Word> {
        (self.hashes)(n)
    }

    fn own(&self) -> &[Address] {
        if self.nitro { &ARBOS } else { &[] }
    }
}

/// The same where nothing is known of the blocks between.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn bring<'a>(far: &mut Far, from: Option<&View>, of: impl Into<Of<'a>>, more: &Wanted, drop: &BTreeSet<Address>, told: Option<&Written>, wait: Duration, left: &mut Left) -> Result<(View, Vec<Moved>, Cost), Miss> {
    bring_known(far, from, of, more, drop, told, wait, left, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::far::testing::{serve, told, Chain, World};
    use shard_state::bal::word;

    const T: Duration = Duration::from_secs(10);

    struct Rng(u64);
    impl Rng {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }

    fn n(i: u64) -> Word {
        word(&i.to_be_bytes())
    }

    fn said(number: u64, hash: Word) -> Said {
        Said { number, hash, parent: None, state_root: None, header: None, time: 0, l1_block: 0, heard: 1, txs: Vec::new() }
    }

    /// Some contracts are not given, or not truly -- not at all, not their slots, which are asked for by themselves after the
    /// accounts came, or not their code. The view is made of the others, if it may be, and says which it is without: but not
    /// where nothing at all was given.
    #[test]
    fn a_view_is_made_of_what_was_given() {
        let mut w = World::default();
        for a in 1..=5u8 {
            w.contracts.insert([a; 20], (Account { nonce: 1, ..Account::default() }, (1..9).map(|i| (n(i), n(i))).collect(), vec![0x60, a]));
        }
        let of = |a: std::ops::RangeInclusive<u8>| a.map(|a| [a; 20]).collect::<BTreeSet<Address>>();
        for (held, failing) in [(4, 1), (4, 3), (4, 4), (1, 1)] {
            let chain = Arc::new(Mutex::new(Chain::default()));
            let mut far = Far::new(&serve(chain.clone())).unwrap();
            let h = chain.lock().unwrap().add(w.clone());
            let more: Wanted = (1..=held).map(|a| ([a; 20], (1..9).map(n).collect())).collect();
            let (v, ..) = bring(&mut far, None, &said(100, h), &more, &BTreeSet::new(), None, T, &mut Left::none()).unwrap();
            let mut later = w.clone();
            for a in 1..=failing {
                later.contracts.get_mut(&[a; 20]).unwrap().1.insert(n(5), n(77));
            }
            let h = chain.lock().unwrap().add(later);
            chain.lock().unwrap().twist = Some(|t| if t.contains("storageProof\":[{") { "\"error\":{\"code\":-32000,\"message\":\"no slots\"}".into() } else { t });
            // the first may not be left out; then all may
            for (may, made) in [(&(|a: &Address, n: usize| n == failing as usize && *a != [1; 20]) as &dyn Fn(&Address, usize) -> bool, false), (&|_: &Address, n: usize| n == failing as usize, failing < held)] {
                let mut left = Left { may, out: BTreeMap::from([([9; 20], Miss::Silent)]), ..Left::none() };
                let got = bring(&mut far, Some(&v), &said(101, h), &Wanted::new(), &BTreeSet::new(), None, T, &mut left);
                match got {
                    Ok((v, moved, _)) => assert!(made && moved.is_empty() && v.pieces.keys().copied().eq(of(failing + 1..=held)), "{failing} of {held}"),
                    Err(m) => assert!(!made && m == Miss::Refused("no slots".into()), "{failing} of {held}: {m}"),
                }
                let named = if failing < held { of(1..=failing) } else { BTreeSet::new() };
                assert!(left.out.keys().copied().eq(named) && left.out.values().all(|m| *m == Miss::Refused("no slots".into())), "{failing} of {held}");
            }
        }
        // one that is refused for once is asked for again, and the view lacks nothing
        for held in [1, 4] {
            let chain = Arc::new(Mutex::new(Chain { bad: Some(([1; 20], false)), times: 1, ..Chain::default() }));
            let mut far = Far::new(&serve(chain.clone())).unwrap();
            let h = chain.lock().unwrap().add(w.clone());
            let more: Wanted = (1..=held).map(|a| ([a; 20], (1..9).map(n).collect())).collect();
            let got = bring(&mut far, None, &said(100, h), &more, &BTreeSet::new(), None, T, &mut Left::none());
            assert_eq!(got.map(|(v, _, cost)| (v.pieces.len(), v.slots(), cost.rounds)), Ok((held as usize, 8 * held as usize, 2)));
        }
        // a new one's code is not its account's: the view is made without it
        let chain = Arc::new(Mutex::new(Chain { bad: Some(([5; 20], true)), ..Chain::default() }));
        let mut far = Far::new(&serve(chain.clone())).unwrap();
        let h = chain.lock().unwrap().add(w.clone());
        let more: Wanted = (4..=5).map(|a| ([a; 20], BTreeSet::new())).collect();
        let mut left = Left { may: &|_, _| true, ..Left::none() };
        let (v, ..) = bring(&mut far, None, &said(100, h), &more, &BTreeSet::new(), None, T, &mut left).unwrap();
        assert!(v.pieces.keys().copied().eq(of(4..=4)) && matches!(&left.out[&[5; 20]], Miss::False(_)));
        // what the door lacks comes as far as it is given, and the rest is asked for alone
        let keys = Keys { accounts: of(1..=3), ..Keys::default() };
        chain.lock().unwrap().bad = Some(([2; 20], false));
        assert!(matches!(v.fetch(&mut far, &keys, T), Err(Miss::Refused(_))));
        assert_eq!([1, 2, 3].map(|a| v.account(&[a; 20]).is_some()), [true, false, true]);
        (chain.lock().unwrap().bad, chain.lock().unwrap().asked) = (None, Vec::new());
        assert_eq!(v.fetch(&mut far, &keys, T), Ok(()));
        assert!(chain.lock().unwrap().asked.iter().all(|c| c.contains("0202020202")) && v.account(&[2; 20]).is_some());
    }

    /// The whole way against a chain that is known: a part of two contracts out of a world of forty, followed over
    /// blocks that change much of it and little of it, blocks passed over, slots taken in on the way.
    #[test]
    fn a_view_is_brought_from_block_to_block_and_is_always_the_chains() {
        let mut r = Rng(88172645463325252);
        let mut w = World::default();
        for a in 1..=40u8 {
            let many = if a == 7 { 3000 } else { 30 };
            let slots = (0..many).map(|i| (n(i), n(r.below(1 << 40) + 1))).collect();
            w.contracts.insert([a; 20], (Account { nonce: 1, balance: vec![a], ..Account::default() }, slots, vec![0x60, a, 0x50]));
        }
        let chain = Arc::new(Mutex::new(Chain::default()));
        let h = chain.lock().unwrap().add(w.clone());
        let mut far = Far::new(&serve(chain.clone())).unwrap();
        let held: BTreeSet<Word> = (0..60).chain([5000, 5001]).map(n).collect();
        let mut more: Wanted = [([7; 20], held), ([8; 20], [n(1)].into()), ([77; 20], BTreeSet::new())].into();
        let none = BTreeSet::new();
        let (mut v, moved, cost) = bring(&mut far, None, &said(100, h), &more, &none, None, T, &mut Left::none()).unwrap();
        assert_eq!((v.number(), v.slots(), v.pieces.len(), cost.rounds, cost.first), (100, 63, 3, 1, 63));
        assert_eq!(moved.iter().map(|m| m.slots.len()).collect::<Vec<_>>(), [62, 1, 0]);
        assert_eq!((v.code(&[7; 20]).as_deref(), v.code(&[77; 20]).as_deref(), v.code(&[9; 20])), (Some(&vec![0x60, 7, 0x50]), Some(&vec![]), None));
        // `calm`: since the last view nothing changed but slots that change often
        let (mut one_round, mut asked, mut views, mut calm) = (0, 0u32, 0, true);
        for block in 101..260u64 {
            // a block: a hot slot most times, a cold one now and then, others of the contract, others of the world
            let c = w.contracts.get_mut(&[7; 20]).unwrap();
            if r.below(4) > 0 {
                c.1.insert(n(3), n(block << 8));
                c.1.insert(n(4), n(r.below(1 << 30) + 1));
            }
            if r.below(10) == 0 {
                calm = false;
                c.1.insert(n(r.below(60)), n(r.below(3)));
            }
            for _ in 0..r.below(12).saturating_sub(8) {
                calm = false;
                c.1.insert(n(100 + r.below(4000)), n(block));
            }
            w.contracts.get_mut(&[20; 20]).unwrap().0.nonce = block;
            let h = chain.lock().unwrap().add(w.clone());
            if r.below(3) == 0 {
                continue; // passed over
            }
            more.clear();
            if block % 20 == 0 {
                more.insert([7; 20], [n(200 + block)].into());
            }
            let was = v.slots();
            let (next, moved, cost) = bring(&mut far, Some(&v), &said(block, h), &more, &none, None, T, &mut Left::none()).unwrap();
            assert_eq!(next.slots(), was + more.values().map(|s| s.len()).sum::<usize>());
            for (a, p) in &next.pieces {
                let truth = w.contracts.get(a);
                for (k, x) in p.slots() {
                    assert_eq!(x, truth.and_then(|t| t.1.get(&k)).copied().unwrap_or([0; 32]), "block {block}");
                    let before = v.slot(a, &k);
                    let told = moved.iter().find(|m| m.address == *a).and_then(|m| m.slots.iter().find(|s| s.0 == keccak256(&k)));
                    assert_eq!(told.map(|t| t.1), (before != Some(x)).then_some(x), "a slot told is a slot changed, or new");
                }
            }
            // the proofs of what changes often say of all the rest that it did not move: one round, whatever is held
            if calm && views > 10 {
                assert_eq!(cost.rounds, 1, "block {block}: {cost:?}");
                one_round += 1;
            }
            (asked, views, calm) = (asked + cost.first + cost.further, views + 1, true);
            v = next;
        }
        assert!(one_round > 20 && asked / views < 25, "{one_round} calm of {views} views, {asked} slots asked for");
        // let go: no more in the view, and not known
        let h = chain.lock().unwrap().blocks.last().unwrap().1;
        let (last, ..) = bring(&mut far, Some(&v), &said(259, h), &Wanted::new(), &[[8; 20]].into(), None, T, &mut Left::none()).unwrap();
        assert_eq!((last.pieces.len(), last.slot(&[8; 20], &n(1)), last.account(&[8; 20])), (2, None, None));
        // what is not held is fetched at the view's block, and is then answered of that view
        let missing = Keys { accounts: [[9; 20], [99; 20]].into(), slots: [([8; 20], [n(1), n(2), n(999)].into())].into(), ..Keys::default() };
        last.fetch(&mut far, &missing, T).unwrap();
        assert_eq!((last.slot(&[8; 20], &n(2)), last.slot(&[8; 20], &n(999)), last.slot(&[8; 20], &n(3))), (w.contracts[&[8; 20]].1.get(&n(2)).copied(), Some([0; 32]), None));
        assert_eq!((last.account(&[9; 20]).unwrap().balance, last.account(&[99; 20]), last.code(&[9; 20]).unwrap().len(), last.slot(&[99; 20], &n(4))), (vec![9], Some(Account::default()), 3, Some([0; 32])));
        // a lie leaves the view that was: nothing is made of it
        chain.lock().unwrap().twist = Some(|t| if t.contains("storageProof\":[{") { t.replacen("a0", "a1", 9) } else { t });
        let mut more = Wanted::new();
        more.insert([7; 20], [n(77)].into());
        assert!(matches!(bring(&mut far, Some(&last), &said(259, h), &more, &none, None, T, &mut Left::none()), Err(Miss::False(_) | Miss::Broken(_))));
        chain.lock().unwrap().twist = None;
        assert!(matches!(bring(&mut far, Some(&last), &Said { state_root: Some([1; 32]), ..said(259, h) }, &more, &none, None, T, &mut Left::none()), Err(Miss::False(_))));
        assert!(matches!(bring(&mut far, Some(&last), &said(258, h), &more, &none, None, T, &mut Left::none()), Err(Miss::False(_))));
        assert_eq!(bring(&mut far, Some(&last), &said(259, [5; 32]), &more, &none, None, T, &mut Left::none()).err(), Some(Miss::NoBlock));
    }

    /// A far side that proves the state after its newest block and after no other, while the next blocks come to it: between two
    /// views, in the middle of an answer, between the rounds of one view. Whatever comes of that, a view is of one block, and true;
    /// what fails is only too late, or nothing new.
    #[test]
    fn a_view_of_whichever_block_is_the_newest_is_of_one_block_and_true() {
        let (mut r, mut w) = (Rng(88172645463325252), World::default());
        for a in 6..=9u8 {
            let slots = (0..200).map(|i| (n(i), n(r.below(1 << 40) + 1))).collect();
            w.contracts.insert([a; 20], (Account { nonce: 1, balance: vec![a], ..Account::default() }, slots, vec![0x60, a]));
        }
        let chain = Arc::new(Mutex::new(Chain { newest_only: true, ..Chain::default() }));
        chain.lock().unwrap().add(w.clone());
        let mut far = Far::new(&serve(chain.clone())).unwrap();
        let (mut more, none): (Wanted, _) = ([([7; 20], (0..60).map(n).collect()), ([8; 20], [n(1)].into()), ([9; 20], BTreeSet::new())].into(), BTreeSet::new());
        let (mut worlds, mut v, mut views, mut late, mut none_new) = (vec![w.clone()], None::<View>, 0, 0, 0);
        for block in 101..400u64 {
            w.contracts.get_mut(&[7; 20]).unwrap().1.extend((0..r.below(4)).map(|_| (n(r.below(60)), n(block << 8))).collect::<Vec<_>>());
            w.contracts.get_mut(&[8; 20]).unwrap().1.insert(n(200 + r.below(9)), n(block));
            w.contracts.get_mut(&[9; 20]).unwrap().0.nonce = block;
            worlds.push(w.clone());
            chain.lock().unwrap().next.push_back((r.below(9) as usize, w.clone()));
            let above = v.as_ref().map_or(0, |v| v.number());
            let which = |roots: &[Word], _: Option<u64>, _: Instant| told(&chain, roots, above, u64::MAX);
            match bring(&mut far, v.as_ref(), Of::Newest(&which), &more, &none, None, T, &mut Left::none()) {
                Ok((next, ..)) => {
                    let truth = &worlds[next.number() as usize - 100].contracts;
                    assert!(next.number() > above && next.slots() == 61 && next.pieces.len() == 3);
                    for (a, p) in &next.pieces {
                        assert_eq!((p.account.nonce, &p.account.balance), (truth[a].0.nonce, &truth[a].0.balance), "block {}", next.number());
                        assert!(p.slots().all(|(k, x)| truth[a].1[&k] == x), "block {}", next.number());
                    }
                    (more, views, v) = (Wanted::new(), views + 1, Some(next));
                }
                Err(Miss::TooOld) => late += 1,
                Err(m) => none_new += (m == Miss::NoBlock) as u32 + 1000 * (m != Miss::NoBlock) as u32,
            }
        }
        let (asked, of_one) = far.latest;
        println!("{views} views, {late} too late, {none_new} with nothing new; of {asked} answers {of_one} were of one block");
        assert!(views > 100 && late > 5 && (5..1000).contains(&none_new) && of_one > 50 && asked - of_one > 50);
    }

    /// The word of a block comes here when the far side has the next one already, each time: what a view needs in a second round is
    /// asked for all the same while the block is the newest there, and the view is made when the word has come. Without the word
    /// there is none, nor where it is of another block with such a root.
    #[test]
    fn what_else_a_view_needs_is_asked_for_before_the_word_of_its_block_comes() {
        let mut w = World::default();
        w.contracts.insert([7; 20], (Account { nonce: 1, ..Account::default() }, (0..3000).map(|i| (n(i), n(i + 1))).collect(), vec![0x60, 7]));
        let chain = Arc::new(Mutex::new(Chain { newest_only: true, ..Chain::default() }));
        let h = chain.lock().unwrap().add(w.clone());
        let mut far = Far::new(&serve(chain.clone())).unwrap();
        let (more, none) = (Wanted::from([([7; 20], (0..60).map(n).collect())]), BTreeSet::new());
        let mut v = bring(&mut far, None, &said(100, h), &more, &none, None, T, &mut Left::none()).unwrap().0;
        let mut further = 0;
        for k in 0..20u64 {
            // (a slot that never changed before: the first proofs show that one of a few did, and not which)
            let (block, slot) = (101 + 2 * k, (7 * k) % 60);
            w.contracts.get_mut(&[7; 20]).unwrap().1.insert(n(slot), n(block << 8));
            chain.lock().unwrap().add(w.clone());
            w.contracts.get_mut(&[7; 20]).unwrap().0.nonce += 1;
            let (asks, before) = (Cell::new(0), v.number());
            // at first nobody told of it; and when somebody does, in one word or another, the next one is there
            let which = |roots: &[Word], upto: Option<u64>, _: Instant| {
                asks.set(asks.get() + 1);
                assert_eq!((upto, roots.len()), (Some(block), 1));
                if asks.get() == 1 {
                    return told(&chain, roots, before, block - 1);
                }
                chain.lock().unwrap().add(w.clone());
                let (known, unheard) = told(&chain, roots, before, block - (k % 5 == 3) as u64);
                (known.map(|b| Said { hash: if k % 5 == 4 { [1; 32] } else { b.hash }, ..b }), unheard)
            };
            let mut left = Left::none();
            let got = bring(&mut far, Some(&v), Of::Newest(&which), &Wanted::new(), &none, None, T, &mut left);
            assert_eq!((asks.get(), left.number), (2, Some(block)));
            match (k % 5, got) {
                (3, Err(Miss::Unheard)) | (4, Err(Miss::False(_))) => {}
                (0..3, Ok((next, ..))) => {
                    assert_eq!((next.number(), next.slot(&[7; 20], &n(slot))), (block, Some(n(block << 8))));
                    (v, further) = (next, further + (left.rounds > 1) as u32);
                }
                (_, got) => panic!("{block}: {:?}", got.map(|x| x.0.number())),
            }
        }
        assert!(further >= 6, "{further} of 12 views went on");
    }

    /// A far side that bears no more than the first two questions of a view, and a contract of which slots change that never did
    /// before: the view that needs a third comes to nothing, and what it had found is asked for at once by the next.
    #[test]
    fn what_a_view_that_failed_found_to_be_needed_is_asked_for_at_once_by_the_next() {
        let mut w = World::default();
        w.contracts.insert([7; 20], (Account { nonce: 1, ..Account::default() }, (0..3000).map(|i| (n(i), n(i + 1))).collect(), vec![0x60, 7]));
        let chain = Arc::new(Mutex::new(Chain::default()));
        let h = chain.lock().unwrap().add(w.clone());
        let mut far = Far::new(&serve(chain.clone())).unwrap();
        let none = BTreeSet::new();
        let more: Wanted = [([7; 20], (0..700).map(n).collect())].into();
        let mut v = bring(&mut far, None, &said(100, h), &more, &none, None, T, &mut Left::none()).unwrap().0;
        chain.lock().unwrap().still = true;
        for block in 101..103u64 {
            // (others each time: nothing says beforehand which)
            for i in 0..9 {
                w.contracts.get_mut(&[7; 20]).unwrap().1.insert(n(70 * i + block), n(block << 20 | i));
            }
            let h = chain.lock().unwrap().add(w.clone());
            (chain.lock().unwrap().bears, chain.lock().unwrap().left) = (3.0, None);
            let mut go = || bring(&mut far, Some(&v), &said(block, h), &Wanted::new(), &none, None, T, &mut Left::none());
            assert_eq!(go().err(), Some(Miss::Slower), "block {block}: a header and three proofs");
            (chain.lock().unwrap().bears, chain.lock().unwrap().left) = (3.0, None);
            let (next, moved, cost) = go().unwrap_or_else(|m| panic!("block {block}: {m}"));
            assert!(cost.rounds <= 2 && moved[0].slots.len() == 9 && next.pieces[&[7; 20]].slots().all(|(k, x)| w.contracts[&[7; 20]].1.get(&k) == Some(&x)), "block {block}: {cost:?}");
            assert!(next.pieces[&[7; 20]].habit.lock().unwrap().owed.is_empty(), "it is of use once");
            chain.lock().unwrap().bears = 0.0;
            v = next;
        }
    }

    /// What is believed of a block is taken only where the chain's root says the same: a belief that is right needs no
    /// slot's proof; a wrong one costs a round, and changes nothing of what comes out.
    #[test]
    fn a_belief_is_held_to_the_root_and_saves_the_proofs_where_it_is_right() {
        let (mut r, mut w) = (Rng(0x9e37_79b9_7f4a_7c15), World::default());
        for (a, many) in [(7u8, 2000), (8, 30)] {
            let slots = (0..many).map(|i| (n(i), n(r.below(1 << 40) + 1))).collect();
            w.contracts.insert([a; 20], (Account { nonce: 1, ..Account::default() }, slots, vec![0x60, a, 0x50]));
        }
        let chain = Arc::new(Mutex::new(Chain::default()));
        let h = chain.lock().unwrap().add(w.clone());
        let mut far = Far::new(&serve(chain.clone())).unwrap();
        let more: Wanted = [([7; 20], (0..50).map(n).collect()), ([8; 20], [n(1)].into())].into();
        let none = BTreeSet::new();
        let mut v = bring(&mut far, None, &said(100, h), &more, &none, None, T, &mut Left::none()).unwrap().0;
        for block in 101..220u64 {
            let writes: BTreeMap<Word, Word> = (0..3).map(|_| (n(r.below(50)), n(block << 8 | r.below(200)))).collect();
            let mut told: Written = [([7; 20], writes.clone())].into();
            w.contracts.get_mut(&[7; 20]).unwrap().1.extend(writes);
            // right; wrong in one value; nothing told; a slot that is not held was written too, and that was not told; or
            // was told
            let kind = if block < 140 { 4 * (block % 2) } else { r.below(5) };
            match kind {
                1 => *told.get_mut(&[7; 20]).unwrap().values_mut().next().unwrap() = n(1),
                2 => told.clear(),
                3 | 4 => drop(w.contracts.get_mut(&[7; 20]).unwrap().1.insert(n(1000 + block), n(block))),
                _ => {}
            }
            if kind == 4 {
                told.get_mut(&[7; 20]).unwrap().insert(n(1000 + block), n(block));
            }
            let h = chain.lock().unwrap().add(w.clone());
            let (next, moved, cost) = bring(&mut far, Some(&v), &said(block, h), &Wanted::new(), &none, Some(&told), T, &mut Left::none()).unwrap();
            assert!(next.pieces[&[7; 20]].slots().all(|(k, x)| w.contracts[&[7; 20]].1.get(&k) == Some(&x)), "block {block}");
            assert_eq!((next.slots(), moved.len(), cost.moved, cost.believed), (51, 1, 1, matches!(kind, 0 | 4) as u32), "block {block}, {kind}: {cost:?}");
            // once it came true often enough, nothing is asked for beside what was written and is not held
            assert!(!(120..140).contains(&block) || (cost.rounds, cost.first, cost.further) == (1, (kind == 4) as u32, 0), "block {block}: {cost:?}");
            v = next;
        }
        let habit = |v: &View, a: u8| v.pieces[&[a; 20]].habit.lock().unwrap().clone();
        assert!(habit(&v, 8).faith[0] == 0.5 && habit(&v, 8).faith[1] > 0.99, "nothing was told of it, and it did not change");
        // changed without a word for a while: the slots that change are asked for at once again
        for block in 220..260 {
            w.contracts.get_mut(&[7; 20]).unwrap().1.insert(n(3), n(block));
            let h = chain.lock().unwrap().add(w.clone());
            let alone = habit(&v, 7).faith[1] >= ALONE;
            let (next, _, cost) = bring(&mut far, Some(&v), &said(block, h), &Wanted::new(), &none, Some(&Written::new()), T, &mut Left::none()).unwrap();
            assert!(cost.believed == 0 && (cost.first == 0) == alone && (cost.rounds == 1) != alone, "{cost:?}");
            v = next;
        }
        assert!(habit(&v, 7).faith[1] < 0.1 && habit(&v, 7).short < SHORT);
        // one of which the slots held never change while others do: at first all that are held are owed each time; soon
        // one of each branch at the top is asked for at once, and then only what these showed to have moved
        w.contracts.insert([9; 20], (Account { nonce: 1, ..Account::default() }, (0..2000).map(|i| (n(i), n(i + 1))).collect(), vec![0x60, 9]));
        let h = chain.lock().unwrap().add(w.clone());
        let more: Wanted = [([9; 20], (0..40).map(n).collect())].into();
        v = bring(&mut far, Some(&v), &said(260, h), &more, &[[7; 20]].into(), None, T, &mut Left::none()).unwrap().0;
        let mut costs = Vec::new();
        for block in 261..300 {
            for _ in 0..12 {
                w.contracts.get_mut(&[9; 20]).unwrap().1.insert(n(60 + r.below(1900)), n(block << 16 | r.below(1 << 16)));
            }
            let h = chain.lock().unwrap().add(w.clone());
            let (next, moved, cost) = bring(&mut far, Some(&v), &said(block, h), &Wanted::new(), &none, None, T, &mut Left::none()).unwrap();
            assert!(moved.len() == 1 && moved[0].slots.is_empty() && next.pieces[&[9; 20]].slots().all(|(k, x)| w.contracts[&[9; 20]].1.get(&k) == Some(&x)));
            costs.push(cost);
            v = next;
        }
        assert_eq!((costs[0].first, costs[0].further), (0, 40));
        let further = costs[5..].iter().map(|c| c.further).sum::<u32>();
        assert!(costs[5..].iter().all(|c| (10..=16).contains(&c.first)) && further < 34 * 8, "{further} in 34: {:?}", habit(&v, 9));
    }

    /// It is known of some contracts what the blocks wrote, of one nothing, and one is held slot by slot, since its storage moves with
    /// every block for the sake of others. Whatever was asked for, and of whichever block, each view is as the chain is; and nobody
    /// was asked for what is known to be as it was. (That one is once the last call of a question and once the first: a block that
    /// comes in between leaves the first behind.)
    #[test]
    fn what_is_known_to_be_as_it_was_is_not_asked_for_and_each_view_is_true() {
        let of = |a: u8| [a; 20];
        for (newest_only, last_of_all) in [(false, true), (true, true), (true, false)] {
            let l = if last_of_all { 9 } else { 1 };
            let (known, open, loose) = ([5, 6, 7, l], of(8), of(l));
            let (mut r, mut w) = (Rng(88172645463325252), World::default());
            for a in [5, 6, 7, 8, l] {
                let slots = (0..200).map(|i| (n(i), n(r.below(1 << 40) + 1))).collect();
                w.contracts.insert(of(a), (Account { nonce: 1, balance: vec![a], ..Account::default() }, slots, vec![0x60, a]));
            }
            let chain = Arc::new(Mutex::new(Chain { newest_only, ..Chain::default() }));
            chain.lock().unwrap().add(w.clone());
            let mut far = Far::new(&serve(chain.clone())).unwrap();
            let mut more: Wanted = [5, 6, 7, 8, l].map(|a| (of(a), (0..60).map(n).collect())).into();
            let none = BTreeSet::new();
            let (mut worlds, mut wrote): (Vec<World>, BTreeMap<u64, Wanted>) = (vec![w.clone()], BTreeMap::new());
            let (mut v, mut asked_at) = (None::<View>, BTreeMap::<Address, u64>::new());
            let (mut views, mut late, mut slots, mut spared) = (0, 0, 0, 0);
            for block in 101..500u64 {
                let mut now = Wanted::new();
                let mut write = |w: &mut World, a: u8, k: u64| {
                    w.contracts.get_mut(&of(a)).unwrap().1.insert(n(k), n(block << 8 | k));
                    now.entry(of(a)).or_default().insert(n(k));
                };
                (0..r.below(4)).filter(|i| *i < 2).for_each(|_| write(&mut w, 6, r.below(80)));
                if r.below(6) == 0 {
                    write(&mut w, 7, r.below(60));
                }
                write(&mut w, 8, r.below(90));
                (0..3).for_each(|_| write(&mut w, l, 60 + r.below(100)));
                if r.below(5) == 0 {
                    write(&mut w, l, r.below(60));
                }
                wrote.insert(block, now);
                worlds.push(w.clone());
                if newest_only {
                    // (it comes in the middle of a question, most times)
                    chain.lock().unwrap().next.push_back((r.below(5) as usize, w.clone()));
                } else {
                    chain.lock().unwrap().add(w.clone());
                    if r.below(3) == 0 {
                        continue; // passed over
                    }
                }
                let above = v.as_ref().map_or(0, |v| v.number());
                let heard = chain.lock().unwrap().blocks.last().unwrap().0;
                let knows = |to: Option<&Said>| {
                    let to = to.map_or(heard, |s| s.number);
                    // (of the one that is held slot by slot, those that are held)
                    let all = |a: u8| (above + 1..=to).filter_map(|b| wrote[&b].get(&of(a))).flatten().filter(|s| a != l || s[31] < 60).copied().collect::<BTreeSet<Word>>();
                    let moves = if above == 0 { BTreeMap::new() } else { known.iter().map(|a| (of(*a), all(*a))).collect() };
                    let check = if block % 10 == 0 { [(of(5), vec![]), (loose, vec![n(1), n(2)])].into() } else { BTreeMap::new() };
                    Known { moves, check, loose: [loose].into(), guess: false }
                };
                let which = |roots: &[Word], _: Option<u64>, _: Instant| told(&chain, roots, above, u64::MAX);
                let last = said(heard, chain.lock().unwrap().blocks.last().unwrap().1);
                chain.lock().unwrap().asked.clear();
                let got = bring_known(&mut far, v.as_ref(), if newest_only { Of::Newest(&which) } else { Of::Block(&last) }, &more, &none, None, T, &mut Left::none(), Some(&knows));
                let asked = std::mem::take(&mut chain.lock().unwrap().asked);
                match got {
                    Ok((next, moved, cost)) => {
                        let (number, truth) = (next.number(), &worlds[next.number() as usize - 100].contracts);
                        assert!(number > above && next.pieces.len() == 5 && next.slots() == 300 && next.pieces[&loose].is_loose());
                        for (a, p) in &next.pieces {
                            for (k, x) in p.slots() {
                                assert_eq!(Some(&x), truth[a].1.get(&k), "block {block}, {}: {:?}", a[0], k[31]);
                                let before = v.as_ref().and_then(|v| v.slot(a, &k));
                                let told = moved.iter().find(|m| m.address == *a).and_then(|m| m.slots.iter().find(|s| s.0 == keccak256(&k)));
                                assert_eq!(told.map(|t| t.1), (before != Some(x)).then_some(x), "a slot told is a slot changed, or new");
                            }
                            let is_asked = asked.iter().any(|c| c.starts_with("eth_getProof") && c.contains(&crate::hex::hex(a)));
                            assert_eq!(next.since.contains_key(a), !is_asked, "block {block}, {}: {asked:?}", a[0]);
                            if is_asked {
                                asked_at.insert(*a, number);
                            }
                            assert!(next.proved(a) == asked_at[a] && next.pieces[a].code.is_some());
                        }
                        assert!(!next.since.contains_key(&open), "of this one nothing is known");
                        if block % 10 == 0 {
                            assert!(next.proved(&of(5)) == number && next.proved_of(&loose, &[n(1), n(2)]) == number);
                        }
                        // each of its slots is as it was where it was proved the last time, and nothing wrote it since
                        let eldest = next.proved_of(&loose, &(0..60).map(n).collect::<Vec<_>>());
                        let since = |k: u64| next.proved_of(&loose, &[n(k)]);
                        assert!((0..60).all(|k| since(k) >= eldest && (since(k) + 1..=number).all(|b| wrote[&b].get(&loose).is_none_or(|s| !s.contains(&n(k))))));
                        (views, slots, spared) = (views + 1, slots + cost.first + cost.further, spared + next.since.len());
                        (v, more) = (Some(next), Wanted::new());
                    }
                    Err(Miss::NoBlock | Miss::TooOld) if newest_only => late += 1,
                    Err(m) => panic!("block {block}: {m}"),
                }
            }
            println!("the loose one at {l}: {views} views, {late} too late, {spared} times one was not asked for, {slots} slots");
            assert!(views > 120 && spared > views && slots as usize / views < 80, "{views} views, {late} too late, {spared} times one was not asked for, {slots} slots");
            // a block that touched nothing: the view after it is made of the one before and its header; and what is let go is held no more
            let v = v.unwrap();
            let same = v.carried(Head { block: crate::chain::Block { number: v.number() + 1, ..v.head.block.clone() }, raw: vec![] }, 5);
            assert!(same.number() == v.number() + 1 && same.slots() == 300 && same.since.len() == 5 && same.proved(&open) == v.number() && same.asked == v.asked && same.round == v.round + 1);
            let less = same.without(&[(loose, [n(1)].into()), (open, [n(2)].into())].into());
            assert_eq!((less.slot(&loose, &n(1)), less.slot(&open, &n(2)), less.slots(), less.slot(&loose, &n(2)).is_some()), (None, None, 298, true));
            assert!(same.bare().pieces.is_empty() && same.bare().hash() == same.hash());
        }
    }

    #[test]
    fn arbsys_answers_for_the_block_and_the_chain_and_for_nothing_else() {
        struct Only(Vec<u8>);
        impl shard_evm::State for Only {
            fn account(&self, a: &Address) -> Option<Acct> {
                let code = if arbos(a).is_some() { self.0.clone() } else { Vec::new() };
                Some(Acct { nonce: 0, balance: [0; 32], code_hash: keccak256(&code), code: Some(Arc::new(code)) })
            }
            fn slot(&self, _: &Address, _: &Word) -> Option<Word> {
                None
            }
            fn block_hash(&self, _: u64) -> Option<Word> {
                None
            }
        }
        let mut to = [0; 20];
        to[19] = 0x64;
        let s = Only(arbsys(535_800_000, 42_161));
        let env = Env { chain: 42_161, gas_limit: 1 << 50, ..Env::default() };
        let run = |signature: &str| shard_evm::run(&s, &env, &shard_evm::Call { to: Some(to), data: keccak256(signature.as_bytes())[..4].to_vec(), gas: 1_000_000, ..Default::default() }).unwrap();
        let ask = |signature: &str| run(signature).out;
        assert_eq!(ask("arbBlockNumber()"), shard_evm::Out::Returned(n(535_800_000).to_vec()));
        assert_eq!(ask("arbChainID()"), shard_evm::Out::Returned(n(42_161).to_vec()));
        assert!(matches!(ask("withdrawEth(address)"), shard_evm::Out::Halted(_)));
        assert!(arbos(&to).is_some() && arbos(&[0x64; 20]).is_none());
        // for as much gas as there (beside that of any transaction, and of its four bytes)
        assert_eq!(["arbBlockNumber()", "arbChainID()"].map(|m| run(m).gas), [21_000 + 4 * 16 + 803; 2]);
        assert!(ARBOS.iter().all(|a| arbos(a).is_some()) && (0..=255).filter(|x| arbos(&core::array::from_fn(|i| if i == 19 { *x } else { 0 })).is_some()).count() == ARBOS.len());
    }
}
