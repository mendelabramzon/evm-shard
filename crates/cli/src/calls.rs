//! Questions about any account, at the door of the node that holds whole contracts (`run --calls`): `eth_call`,
//! `eth_estimateGas`, and the slots, codes, balances and counts of accounts that are not held -- all of the head.
//!
//! What is held answers at once. What a question needs beside it is asked of the sessions the blocks come by, behind what the
//! blocks need of them ([`Crew::aside`]): each account and slot with the proof that leads to it from the head's state root, each
//! code by its hash, many together. A call is run on what is here; what it lacked is fetched, all of it at once, and it is run
//! again: only a run that lacked nothing is an answer ([`shard_evm`]).
//!
//! **A question sees one block.** The chain goes on while the network is waited for, and nothing is locked then. So whatever is
//! read is read only while the head is still the question's own. Where it is not, what the question came to is thrown away, and
//! it begins again on the new head, with all it had read asked for at once.
//!
//! **What was needed is remembered**: the keys of what the answers read, for ten minutes after the last of them. At each new block
//! the accounts among them are proved again beside the blocks, and then the slots of those whose storage moved (where the storage
//! root is what it was, so is every slot). So the next question of the kind finds everything here, and waits for nobody. A block
//! that comes with its access list (from Glamsterdam on) says itself what it changed: then nothing is asked again at all.
//!
//! All this is there only where `--calls` is given. Without it the door is [`crate::rpc`]'s alone, as ever.

use crate::chain::{self, Block};
use crate::crew::{Crew, Slow, ASIDE_WAIT};
use crate::hex::unhex;
use crate::node::{refuse, returned, Node, CALL_GAS, RETURNED};
use crate::part::{env_of, Address, Word};
use crate::rpc::{self, data, quantity, word_of, Answers, Refusal, Request};
use crate::run::{Held, STOP};
use crate::sync::{account_in, Miss};
use shard_base::keccak::keccak256;
use shard_evm::{Acct, Call, Env, Keys, Out, Ran, State, TX_GAS};
use shard_net::peer::{Pending, Start};
use shard_net::{snap, Fail, Peer};
use shard_state::bal::word;
use shard_state::contract::slot_word;
use shard_state::{Account, Bal};
use shard_trie::{proof, range, Leaf, EMPTY_ROOT};
use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

/// How long after its last use something is remembered, and how much is: accounts, and slots of all of them together.
const REMEMBERED: Duration = Duration::from_secs(600);
const ACCOUNTS: usize = 200;
const SLOTS: usize = 20_000;
/// Codes kept from block to block, in bytes (those of held contracts that were called among them).
const CODES: usize = 16 << 20;
/// Slots proved again at a new block at the most, those used last first. The others are fetched when a question reads them.
const AGAIN: usize = 512;
/// What is taken in at one block at the most, remembered later or not: accounts and slots, and bytes of code.
const OF_A_BLOCK: (usize, usize) = (40_000, 64 << 20);
/// Accounts, slots and codes that one question may fetch.
const OF_A_QUESTION: usize = 3_000;
/// A call's runs at the most. Each finds what the one before could not know of: the slots that a contract's code reads, the
/// contract that a slot names. A way through a dozen contracts nobody asked about before takes some thirty; most questions that
/// go on and on are ended by their time.
const RUNS: usize = 256;
/// So many of them are asked of a session together.
const TOGETHER: usize = 128;
/// Bytes asked for with one slot: more than any slot has.
const SLOT_BYTES: u64 = 512;
/// So many heads a question may begin on; and so long it waits for one while a block is being applied.
const HEADS: u32 = 8;
const HEAD_WAIT: Duration = Duration::from_secs(4);
/// Questions answered here at once: the door has twice as many connections, so that whoever asks for what is held finds one.
const ASKING: u64 = 16;
/// How long what is remembered is asked for at a time, and how often it is looked for what is still to be proved.
const MINDS: Duration = Duration::from_secs(8);
const LOOKS: Duration = Duration::from_millis(500);
/// Blocks told and not taken in at the most: past that what is remembered is proved again.
const TOLD: usize = 64;
/// The contract that keeps the hashes of the last blocks in its slots (EIP-2935): that of block `n` at `n` modulo so many.
const HISTORY: Address = [0x00, 0x00, 0xf9, 0x08, 0x27, 0xf1, 0xc5, 0x3a, 0x10, 0xcb, 0x7a, 0x02, 0x33, 0x5b, 0x17, 0x53, 0x20, 0x00, 0x29, 0x35];
const KEPT_HASHES: u64 = 8191;

/// Where that contract keeps a block's hash.
fn hash_at(number: u64) -> Word {
    word(&(number % KEPT_HASHES).to_be_bytes())
}

/// A place among those that wait for the network, for as long as this is held.
pub(crate) struct Place<'a>(&'a AtomicU64);

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

/// Why a question did not come to its answer.
enum Stop {
    /// The head is another block than the one it was begun on.
    Moved,
    No(Refusal),
}

impl From<Refusal> for Stop {
    fn from(r: Refusal) -> Stop {
        Stop::No(r)
    }
}

fn no(code: i32, why: impl Into<String>) -> Stop {
    Stop::No(Refusal { code, why: why.into(), data: None })
}

fn late(why: impl std::fmt::Display) -> Stop {
    no(-32010, format!("not held, and not to be had with a proof at this moment: {why}"))
}

/// The head a question is asked at, and how many blocks had been told by then.
struct At {
    b: Block,
    nth: u64,
}

/// One thing that is asked of the network.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Key {
    Account(Address),
    /// Read off its account's storage root: that has to be known, or asked for with it.
    Slot(Address, Word),
    Code(Word),
}

/// What a question needs of accounts that are not held whole.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Want {
    accounts: BTreeSet<Address>,
    /// Accounts wanted with their code.
    coded: BTreeSet<Address>,
    slots: BTreeMap<Address, BTreeSet<Word>>,
    /// Codes by their hashes.
    codes: BTreeSet<Word>,
}

/// What came of what was asked for, checked.
#[derive(Debug, Default, PartialEq, Eq)]
struct Came {
    accounts: Vec<(Address, Account)>,
    slots: Vec<(Address, Word, Word)>,
    codes: Vec<(Word, Vec<u8>)>,
}

impl Came {
    fn len(&self) -> usize {
        self.accounts.len() + self.slots.len() + self.codes.len()
    }
}

#[derive(Default)]
struct Slot {
    /// As the block leaves it. None: it is to be fetched again.
    value: Option<Word>,
    /// When an answer last read it. None: only what came to nothing did.
    used: Option<Instant>,
}

/// An account that is not held whole, as far as it is known.
#[derive(Default)]
struct Known {
    account: Account,
    /// `account` is the block's. If not it is an older one's, and so are the slots.
    fresh: bool,
    /// `account` names the storage root that the slots here are of. (A list says what a block changed, but not the root.)
    rooted: bool,
    /// Its storage had moved when it was last proved: its slots are asked for along with it.
    restless: bool,
    slots: HashMap<Word, Slot>,
    used: Option<Instant>,
    /// Its code was read as well.
    coded: bool,
}

impl Known {
    /// The account proved at the block. Slots of another storage root are not known any more.
    fn proved(&mut self, a: Account) {
        let moved = if self.rooted { self.account.storage_root != a.storage_root } else { !self.fresh };
        if moved {
            let value = (a.storage_root == EMPTY_ROOT).then_some([0; 32]);
            self.slots.values_mut().for_each(|s| s.value = value);
        }
        (self.restless, self.account, self.fresh, self.rooted) = (moved && self.used.is_some(), a, true, true);
    }
}

struct Code {
    code: Arc<Vec<u8>>,
    used: Instant,
}

/// What is known beside the held contracts, all of one block.
#[derive(Default)]
struct Store {
    /// The block's hash (zeros: none yet) and number, and the hashes of those before it, the newest first, as far back as they
    /// were followed one by one.
    at: Word,
    number: u64,
    before: VecDeque<Word>,
    accounts: HashMap<Address, Known>,
    /// How many slots they have together.
    slots: usize,
    codes: HashMap<Word, Code>,
    code_bytes: usize,
    /// What somebody is asking the network for at this moment.
    under_way: HashSet<Key>,
    /// How many slots may still be proved again at this block for being remembered.
    again: usize,
}

/// A block that was applied: what it is, the block it was applied to, and (if that is all it took) the access lists that lead
/// from the one to the other.
struct Step {
    from: Word,
    b: Block,
    lists: Option<Vec<Vec<u8>>>,
}

impl Store {
    fn account(&self, a: &Address) -> Option<&Account> {
        self.accounts.get(a).filter(|x| x.fresh).map(|x| &x.account)
    }

    fn slot(&self, a: &Address, k: &Word) -> Option<Word> {
        let x = self.accounts.get(a).filter(|x| x.fresh)?;
        x.slots.get(k).and_then(|s| s.value).or((x.rooted && x.account.storage_root == EMPTY_ROOT).then_some([0; 32]))
    }

    fn code(&mut self, hash: &Word) -> Option<Arc<Vec<u8>>> {
        let c = self.codes.get_mut(hash)?;
        c.used = Instant::now();
        Some(c.code.clone())
    }

    /// The hash of a block before this one, if the way to it was followed.
    fn before(&self, number: u64) -> Option<Word> {
        self.before.get(self.number.checked_sub(number)?.checked_sub(1)? as usize).copied().filter(|h| *h != [0; 32])
    }

    /// What of this is not known here and nobody is asking for; and whether there is more, that somebody is.
    fn lacks(&self, want: &Want) -> (Vec<Key>, bool) {
        let (mut mine, mut others) = (BTreeSet::new(), false);
        let mut lack = |k: Key| {
            if self.under_way.contains(&k) {
                others = true;
            } else {
                mine.insert(k);
            }
        };
        for a in want.accounts.iter().chain(&want.coded) {
            match self.account(a) {
                None => lack(Key::Account(*a)),
                Some(x) if x.has_code() && want.coded.contains(a) && !self.codes.contains_key(&x.code_hash) => lack(Key::Code(x.code_hash)),
                Some(_) => {}
            }
        }
        for (a, slots) in &want.slots {
            let rooted = self.accounts.get(a).is_some_and(|x| x.fresh && x.rooted);
            // (a slot whose account somebody else is asking for is asked for once that is here)
            let waits = !rooted && self.under_way.contains(&Key::Account(*a));
            for k in slots.iter().filter(|k| self.slot(a, k).is_none()) {
                if !rooted {
                    lack(Key::Account(*a));
                }
                if !waits {
                    lack(Key::Slot(*a, *k));
                }
            }
        }
        want.codes.iter().filter(|h| !self.codes.contains_key(*h)).for_each(|h| lack(Key::Code(*h)));
        (mine.into_iter().collect(), others)
    }

    fn take(&mut self, c: Came) {
        for (a, x) in c.accounts {
            self.accounts.entry(a).or_default().proved(x);
        }
        for (a, k, v) in c.slots {
            if let Some(x) = self.accounts.get_mut(&a) {
                let before = x.slots.len();
                x.slots.entry(k).or_default().value = Some(v);
                self.slots += x.slots.len() - before;
            }
        }
        c.codes.into_iter().for_each(|(h, code)| self.keep(h, code));
    }

    fn keep(&mut self, hash: Word, code: Vec<u8>) {
        self.code_bytes += code.len();
        let old = self.codes.insert(hash, Code { code: Arc::new(code), used: Instant::now() });
        self.code_bytes -= old.map_or(0, |c| c.code.len());
    }

    /// What an answer read is remembered (`coded`: its accounts' codes too).
    fn used(&mut self, keys: &Keys, coded: bool, now: Instant) {
        for a in &keys.accounts {
            if let Some(x) = self.accounts.get_mut(a) {
                (x.used, x.coded) = (Some(now), x.coded || coded);
            }
        }
        let hashes: BTreeSet<Word> = keys.hashes.iter().map(|n| hash_at(*n)).collect();
        for (a, slots) in keys.slots.iter().chain((!hashes.is_empty()).then_some((&HISTORY, &hashes))) {
            let Some(x) = self.accounts.get_mut(a) else { continue };
            x.used = Some(now);
            for k in slots {
                if let Some(s) = x.slots.get_mut(k) {
                    s.used = Some(now);
                }
            }
        }
    }

    /// The next block: what is known becomes what the block left, by its lists, or is to be proved again.
    fn step(&mut self, s: Step, now: Instant) {
        let lists: Option<Vec<Bal>> = s.lists.as_ref().filter(|_| s.from == self.at).and_then(|l| l.iter().map(|r| Bal::read(r)).collect());
        match lists {
            Some(l) => l.iter().for_each(|b| self.apply(b)),
            None => {
                for x in self.accounts.values_mut() {
                    if !x.rooted {
                        x.slots.values_mut().for_each(|s| s.value = None);
                    }
                    x.fresh = false;
                }
            }
        }
        if s.b.parent == self.at && s.b.number == self.number.wrapping_add(1) {
            self.before.push_front(self.at);
            self.before.truncate(256);
        } else {
            self.before = [s.b.parent].into();
        }
        (self.at, self.number, self.again) = (s.b.hash, s.b.number, AGAIN);
        self.under_way.clear();
        self.forget(now);
    }

    fn apply(&mut self, list: &Bal) {
        let mut codes = Vec::new();
        for c in list.accounts().filter(|c| c.changed()) {
            let Some(x) = self.accounts.get_mut(&c.address).filter(|x| x.fresh) else { continue };
            if let Some(b) = c.balance() {
                x.account.balance = b.to_vec();
            }
            if let Some(n) = c.nonce() {
                x.account.nonce = n;
            }
            if let Some(code) = c.code() {
                x.account.code_hash = keccak256(code);
                if x.account.has_code() {
                    codes.push((x.account.code_hash, code.to_vec()));
                }
            }
            for (k, v) in c.writes() {
                x.rooted = false;
                if let Some(s) = x.slots.get_mut(&k) {
                    s.value = Some(word(v));
                }
            }
        }
        codes.into_iter().for_each(|(h, code)| self.keep(h, code));
    }

    /// What no answer read lately is forgotten, and of the rest what is too much: that which was used last stays.
    fn forget(&mut self, now: Instant) {
        let kept = |t: Instant| now.saturating_duration_since(t) < REMEMBERED;
        self.accounts.retain(|_, x| x.used.is_some_and(kept));
        if self.accounts.len() > ACCOUNTS {
            let mut by_use: Vec<(Option<Instant>, Address)> = self.accounts.iter().map(|(a, x)| (x.used, *a)).collect();
            by_use.sort_unstable();
            for (_, a) in &by_use[..by_use.len() - ACCOUNTS] {
                self.accounts.remove(a);
            }
        }
        for x in self.accounts.values_mut() {
            x.slots.retain(|_, s| s.used.is_some_and(kept));
        }
        self.slots = self.accounts.values().map(|x| x.slots.len()).sum();
        if self.slots > SLOTS {
            let mut by_use: Vec<(Option<Instant>, Address, Word)> = self.accounts.iter().flat_map(|(a, x)| x.slots.iter().map(|(k, s)| (s.used, *a, *k))).collect();
            by_use.sort_unstable();
            for (_, a, k) in &by_use[..self.slots - SLOTS] {
                if let Some(x) = self.accounts.get_mut(a) {
                    x.slots.remove(k);
                }
            }
            self.slots = SLOTS;
        }
        self.codes.retain(|_, c| kept(c.used));
        self.code_bytes = self.codes.values().map(|c| c.code.len()).sum();
        if self.code_bytes > CODES {
            let mut by_use: Vec<(Instant, Word, usize)> = self.codes.iter().map(|(h, c)| (c.used, *h, c.code.len())).collect();
            by_use.sort_unstable();
            for (_, h, n) in by_use {
                if self.code_bytes <= CODES {
                    break;
                }
                self.codes.remove(&h);
                self.code_bytes -= n;
            }
        }
    }

    /// What is remembered and still to be proved at this block: accounts, with the slots of those whose storage moves; and slots
    /// of the accounts that are proved, those used last first, so many in all.
    fn due(&mut self) -> Want {
        let (mut w, mut slots) = (Want::default(), Vec::new());
        for (a, x) in &self.accounts {
            if !x.fresh {
                w.accounts.insert(*a);
            }
            if x.coded {
                w.coded.insert(*a);
            }
            if x.fresh || x.restless {
                slots.extend(x.slots.iter().filter(|(_, s)| !x.fresh || s.value.is_none()).filter_map(|(k, s)| Some((s.used?, *a, *k))));
            }
        }
        slots.sort_unstable_by_key(|s| Reverse(s.0));
        slots.truncate(self.again);
        self.again -= slots.len();
        for (_, a, k) in slots {
            w.slots.entry(a).or_default().insert(k);
        }
        w
    }
}

/// What the door's questions came to, for the status.
#[derive(Default)]
struct Told {
    answered: AtomicU64,
    refused: AtomicU64,
    /// Questions begun again because the head had moved.
    again: AtomicU64,
    /// Accounts, slots and codes asked of the network (those proved again at new blocks among them), and the bytes that came.
    asked: AtomicU64,
    bytes: AtomicU64,
    /// Accounts and slots remembered when the last block came.
    accounts: AtomicU64,
    slots: AtomicU64,
}

pub struct Calls {
    chain: u64,
    held: Arc<RwLock<Held>>,
    crew: Arc<Crew<Peer>>,
    store: Mutex<Store>,
    /// Something came, or will not come: whoever waits for it looks.
    came: Condvar,
    /// The blocks applied that the store does not know of yet. (A lock of its own, held for a moment only: the blocks are not to
    /// wait for whoever is at the store.)
    steps: Mutex<Vec<Step>>,
    stepped: Condvar,
    /// How many blocks were told: what is asked for at one is of no use any more once there is another.
    blocks: AtomicU64,
    /// The header of a block that is known from the ring alone.
    header: Mutex<Option<Block>>,
    /// The runs at this moment, and how many there may be: half the processors, so that a block finds one free.
    running: Mutex<usize>,
    ran: Condvar,
    at_once: usize,
    asking: AtomicU64,
    told: Told,
}

/// One of the runs at this moment, given back at its end.
struct Turn<'a>(&'a Calls);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        *self.0.running.lock().unwrap() -= 1;
        self.0.ran.notify_one();
    }
}

/// The state as a question at `at` reads it. Once the head is another, nothing is there any more, and `moved` says so.
struct On<'a> {
    calls: &'a Calls,
    at: &'a At,
    moved: Cell<bool>,
}

impl On<'_> {
    /// Something of the held contracts.
    fn held<T>(&self, f: impl FnOnce(&Held) -> T) -> Option<T> {
        if !self.moved.get() {
            let g = self.calls.held.read().unwrap();
            if g.head.as_ref().is_some_and(|h| h.hash == self.at.b.hash) {
                return Some(f(&g));
            }
            self.moved.set(true);
        }
        None
    }

    /// Something of what was fetched. (Never both at once: whoever is at the one does not wait for the other.)
    fn store<T>(&self, f: impl FnOnce(&mut Store) -> T) -> Option<T> {
        if !self.moved.get() {
            let mut g = self.calls.store.lock().unwrap();
            if g.at == self.at.b.hash {
                return Some(f(&mut g));
            }
            self.moved.set(true);
        }
        None
    }

    /// A held contract's code: from its contract the first time, and only if it is what the account's hash is of.
    fn code(&self, a: &Address, hash: &Word) -> Option<Arc<Vec<u8>>> {
        if let Some(c) = self.store(|s| s.code(hash))? {
            return Some(c);
        }
        let code = self.held(|g| g.by_address.get(a).map(|i| g.contracts[*i].c.code.clone()))??;
        if keccak256(&code) != *hash {
            return None;
        }
        self.store(|s| {
            s.keep(*hash, code);
            s.code(hash)
        })?
    }
}

impl State for On<'_> {
    fn account(&self, a: &Address) -> Option<Acct> {
        let of = |x: &Account| Acct { nonce: x.nonce, balance: word(&x.balance), code_hash: x.code_hash, code: None };
        match self.held(|g| g.by_address.get(a).map(|i| of(&g.contracts[*i].c.account)))? {
            Some(x) => Some(Acct { code: if x.has_code() { self.code(a, &x.code_hash) } else { None }, ..x }),
            None => self.store(|s| {
                let x = of(s.account(a)?);
                Some(Acct { code: s.code(&x.code_hash), ..x })
            })?,
        }
    }

    fn slot(&self, a: &Address, k: &Word) -> Option<Word> {
        match self.held(|g| g.by_address.get(a).map(|i| g.contracts[*i].c.slot(k)))? {
            Some(v) => Some(v),
            None => self.store(|s| s.slot(a, k))?,
        }
    }

    /// (The contract that keeps them holds zero for a block it does not know: that is no block's hash.)
    fn block_hash(&self, n: u64) -> Option<Word> {
        self.store(|s| s.before(n))?.or_else(|| self.slot(&HISTORY, &hash_at(n))).filter(|h| *h != [0; 32])
    }
}

/// What `put` sends goes to a session without being waited for; its answers, once all are there.
pub(crate) fn laid(put: impl Fn(&mut Peer) -> Result<Vec<Pending>, Fail> + Send + 'static) -> Slow<Peer, Vec<Vec<u8>>> {
    let mut sent: Option<Vec<Pending>> = None;
    Box::new(move |p: &mut Peer| match &sent {
        None => match put(p) {
            Ok(s) => {
                p.lay_by(&s, Instant::now() + ASIDE_WAIT);
                sent = Some(s);
                None
            }
            Err(f) => Some(Err(f)),
        },
        Some(s) => p.laid(s).transpose(),
    })
}

/// The requests for these in the state under `root`: one an account and a slot, one for all the codes.
fn put(p: &mut Peer, root: &Word, keys: &[Key]) -> Result<Vec<Pending>, Fail> {
    let (mut sent, mut codes) = (Vec::with_capacity(keys.len()), Vec::new());
    for k in keys {
        match k {
            Key::Account(a) => {
                let h = keccak256(a);
                sent.push(p.begin_account_range(root, &h, &h, 4096)?);
            }
            Key::Slot(a, k) => {
                let h = keccak256(k);
                sent.push(p.begin_storage_range(root, &keccak256(a), &h, &h, SLOT_BYTES)?);
            }
            Key::Code(h) => codes.push(*h),
        }
    }
    if !codes.is_empty() {
        sent.push(p.begin_codes(&codes)?);
    }
    Ok(sent)
}

/// What the answers to [`put`]'s requests prove, `roots` being the storage roots known before. What the node says it has not is
/// left out; nothing at all is [`Miss::NoState`], and one thing that does not check is [`Miss::Bad`].
fn read(root: &Word, keys: &[Key], roots: &HashMap<Address, Word>, answers: &[Vec<u8>]) -> Result<Came, Miss> {
    let (mut came, mut roots, mut codes) = (Came::default(), roots.clone(), HashSet::new());
    let mut each = answers.iter();
    for k in keys {
        let mut next = || each.next().ok_or(Miss::NoState);
        match k {
            Key::Account(a) => {
                let run = snap::read_account_range(next()?).ok_or(Miss::Bad("an account's answer that does not read"))?;
                match account_in(root, &keccak256(a), &run) {
                    Ok((x, _)) => {
                        let x = x.unwrap_or_default();
                        roots.insert(*a, x.storage_root);
                        came.accounts.push((*a, x));
                    }
                    Err(Miss::NoState) => {}
                    Err(m) => return Err(m),
                }
            }
            Key::Slot(a, k) => {
                let msg = next()?;
                if let Some(v) = roots.get(a).map(|r| slot_in(r, k, msg)).transpose()?.flatten() {
                    came.slots.push((*a, *k, v));
                }
            }
            Key::Code(h) => {
                codes.insert(*h);
            }
        }
    }
    if !codes.is_empty() {
        let got = each.next().and_then(|m| snap::read_strings(m, codes.len())).ok_or(Miss::Bad("codes that do not read"))?;
        for code in got.into_iter().filter(|c| !c.is_empty()) {
            let h = keccak256(&code);
            if !codes.remove(&h) {
                return Err(Miss::Bad("a code that was not asked for"));
            }
            came.codes.push((h, code));
        }
    }
    if came == Came::default() { Err(Miss::NoState) } else { Ok(came) }
}

/// A slot's value by the answer to the question for it alone, against its account's storage root. `None`: the node has it not.
fn slot_in(root: &Word, slot: &Word, msg: &[u8]) -> Result<Option<Word>, Miss> {
    if *root == EMPTY_ROOT {
        return Ok(Some([0; 32]));
    }
    let key = keccak256(slot);
    let (runs, nodes) = snap::read_storage_ranges(msg, 1).ok_or(Miss::Bad("a slot's answer that does not read"))?;
    let items = runs.into_iter().next().unwrap_or_default();
    let value = match (nodes.is_empty(), items.is_empty()) {
        (false, _) => proof::get(root, &key, &nodes).map_err(|_| Miss::Bad("a slot's proof does not hold"))?,
        (true, true) => return Ok(None),
        // (no proof: it says that this is the whole storage)
        (true, false) => {
            let leaves: Vec<Leaf> = items.iter().map(|(k, v)| Leaf { key: k, value: v }).collect();
            range::verify(root, &[0; 32], &leaves, &[]).map_err(|_| Miss::Bad("slots that are not the account's storage"))?;
            items.into_iter().find(|(k, _)| *k == key).map(|(_, v)| v)
        }
    };
    value.map_or(Ok(Some([0; 32])), |v| slot_word(&v).map(Some).ok_or(Miss::Bad("a slot's value that does not read")))
}

impl Calls {
    /// Whoever answers beside what is held, for as long as the process lives (what is remembered is minded on a thread of its own).
    pub fn new(held: Arc<RwLock<Held>>, crew: Arc<Crew<Peer>>) -> Arc<Calls> {
        let chain = held.read().unwrap().chain;
        let at_once = (std::thread::available_parallelism().map_or(1, |n| n.get()) / 2).clamp(1, 4);
        let calls = Arc::new(Calls {
            chain,
            held,
            crew,
            store: Default::default(),
            came: Condvar::new(),
            steps: Default::default(),
            stepped: Condvar::new(),
            blocks: AtomicU64::new(0),
            header: Default::default(),
            running: Mutex::new(0),
            ran: Condvar::new(),
            at_once,
            asking: AtomicU64::new(0),
            told: Told::default(),
        });
        let mind = Arc::downgrade(&calls);
        let started = std::thread::Builder::new().name("calls".into()).spawn(move || {
            while let Some(c) = mind.upgrade().filter(|_| !STOP.load(Relaxed)) {
                c.mind();
            }
        });
        if started.is_err() {
            crate::die("no thread for --calls");
        }
        calls
    }

    /// A block applied to the state of the block `from`. Told BEFORE it is the head and under the same lock, so that whoever
    /// sees it as the head finds it here. `lists`: the access lists that led from the one to the other, if nothing else did
    /// (whoever applied them held them to their headers' hashes).
    pub fn applied(&self, from: &Word, b: &Block, lists: Option<Vec<Vec<u8>>>) {
        let mut g = self.steps.lock().unwrap();
        // (nobody took them in for a long time: the way from what is known to the head is not kept)
        let lost = g.len() >= TOLD;
        if lost {
            g.clear();
        }
        g.push(Step { from: *from, b: b.clone(), lists: lists.filter(|_| !lost) });
        self.blocks.fetch_add(1, Relaxed);
    }

    /// The block is the head: what is remembered is proved again.
    pub fn wake(&self) {
        self.stepped.notify_all();
    }

    /// For the status line. (Nothing is locked for it: the blocks wait for nobody here.)
    pub fn say(&self) -> String {
        let t = &self.told;
        let all = [("answered", &t.answered), ("refused", &t.refused), ("begun_again", &t.again), ("asked", &t.asked), ("asked_bytes", &t.bytes), ("accounts", &t.accounts), ("slots", &t.slots)];
        format!("{{{}}}", all.map(|(k, n)| format!("\"{k}\":{}", n.load(Relaxed))).join(","))
    }

    /// The head as it is now. None: a block is being applied, or none was yet.
    fn now(&self) -> Option<At> {
        let g = self.held.read().unwrap();
        g.head.as_ref().map(|b| At { b: b.clone(), nth: self.blocks.load(Relaxed) })
    }

    /// Whether the chain has gone on since.
    fn gone(&self, at: &At) -> bool {
        self.blocks.load(Relaxed) != at.nth
    }

    fn on<'a>(&'a self, at: &'a At) -> On<'a> {
        On { calls: self, at, moved: Cell::new(false) }
    }

    /// The store brought to the head as it was just read. False: it is past it.
    fn bring(&self, at: &At) -> bool {
        let mut g = self.store.lock().unwrap();
        if g.at != at.b.hash {
            let (now, steps) = (Instant::now(), std::mem::take(&mut *self.steps.lock().unwrap()));
            steps.into_iter().for_each(|s| g.step(s, now));
            // (the block that the node began with was not applied by it)
            if g.at == [0; 32] {
                g.step(Step { from: [0; 32], b: at.b.clone(), lists: None }, now);
            }
            self.told.accounts.store(g.accounts.len() as u64, Relaxed);
            self.told.slots.store(g.slots as u64, Relaxed);
            // (whoever waits for something of the block before need not)
            self.came.notify_all();
        }
        g.at == at.b.hash
    }

    /// Waits for a block, and proves again what is remembered.
    fn mind(&self) {
        {
            let g = self.steps.lock().unwrap();
            if g.is_empty() {
                drop(self.stepped.wait_timeout(g, LOOKS));
            }
        }
        let Some(at) = self.now() else { return std::thread::sleep(Duration::from_millis(2)) };
        if !self.bring(&at) {
            return;
        }
        // the accounts with the slots that are likely to have moved, then the slots of those that did, then a code that changed
        let until = Instant::now() + MINDS;
        for _ in 0..3 {
            let want = self.store.lock().unwrap().due();
            if self.fetch(&at, &want, &mut 0, until).is_err() {
                return;
            }
        }
    }

    /// The head, if that is what the tag names (none, `latest`, its number, its hash). While a block is being applied it is
    /// waited for a moment.
    fn head(&self, tag: Option<&str>, until: Instant) -> Result<At, Refusal> {
        let until = until.min(Instant::now() + HEAD_WAIT);
        let at = loop {
            if let Some(at) = self.now() {
                break at;
            }
            if Instant::now() >= until || STOP.load(Relaxed) {
                return refuse(-32002, "no block is held whole at this moment");
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        let t = match tag.unwrap_or("latest") {
            t if t.starts_with('{') => rpc::member(t, "blockHash").or_else(|| rpc::member(t, "blockNumber")).unwrap_or(t).trim_matches('"'),
            t => t,
        };
        let own = if t.len() == 66 { at.b.hash } else { word(&at.b.number.to_be_bytes()) };
        if matches!(t, "latest" | "null") || word_of(t) == Some(own) {
            return Ok(at);
        }
        refuse(-32003, format!("only the head (block {}) is held, not {t}", at.b.number))
    }

    /// `f` at the head, and again at the next one where the head moved meanwhile.
    fn at_head<T>(&self, tag: Option<&str>, until: Instant, f: &mut dyn FnMut(&At) -> Result<T, Stop>) -> Result<T, Refusal> {
        for _ in 0..HEADS {
            let at = self.head(tag, until)?;
            let got = if self.bring(&at) { f(&at) } else { Err(Stop::Moved) };
            match got {
                Ok(x) => return Ok(x),
                Err(Stop::No(r)) => return Err(r),
                Err(Stop::Moved) => self.told.again.fetch_add(1, Relaxed),
            };
            if Instant::now() >= until {
                break;
            }
        }
        refuse(-32010, "the head moved on each time before the question was answered: ask again")
    }

    /// What is wanted and not known at the block, fetched: a part of it at a time, and what somebody else is fetching waited for.
    /// `had` counts what came for one question. (Not what was asked for: a session may give one thing of many each time.)
    fn fetch(&self, at: &At, want: &Want, had: &mut usize, until: Instant) -> Result<(), Stop> {
        loop {
            let (keys, roots) = {
                let mut g = self.store.lock().unwrap();
                loop {
                    if g.at != at.b.hash || self.gone(at) {
                        return Err(Stop::Moved);
                    }
                    let (mut mine, others) = g.lacks(want);
                    if !mine.is_empty() {
                        if *had + mine.len() > OF_A_QUESTION {
                            return Err(no(-32005, format!("it reads more than {OF_A_QUESTION} accounts and slots that are not held: too much to fetch for one question")));
                        }
                        if g.slots + g.accounts.len() > OF_A_BLOCK.0 || g.code_bytes > OF_A_BLOCK.1 {
                            return Err(late("too much was asked for at this block: ask again at the next"));
                        }
                        // (accounts come first, so that a slot's is known before it or stands before it)
                        mine.truncate(TOGETHER);
                        g.under_way.extend(&mine);
                        let of = |k: &Key| if let Key::Slot(a, _) = k { Some(*a) } else { None };
                        let roots = mine.iter().filter_map(of).filter_map(|a| g.accounts.get(&a).filter(|x| x.fresh && x.rooted).map(|x| (a, x.account.storage_root))).collect();
                        break (mine, roots);
                    }
                    if !others {
                        return Ok(());
                    }
                    let left = until.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(late("no answer in time"));
                    }
                    g = self.came.wait_timeout(g, left.min(LOOKS)).unwrap().0;
                }
            };
            let got = self.ask(at, &keys, &roots, until);
            let mut g = self.store.lock().unwrap();
            if g.at != at.b.hash || self.gone(at) {
                return Err(Stop::Moved);
            }
            for k in &keys {
                g.under_way.remove(k);
            }
            let got = got.map(|c| {
                *had += c.len();
                g.take(c)
            });
            drop(g);
            self.came.notify_all();
            got.map_err(late)?;
        }
    }

    /// These, asked of the sessions with their proofs, and checked. Some of it comes, or it is an error.
    fn ask(&self, at: &At, keys: &[Key], roots: &HashMap<Address, Word>, until: Instant) -> Result<Came, Miss> {
        let root = at.b.state_root;
        // (where no session has it -- all may lag behind a head that is so fresh -- one thing alone is asked for until one has)
        let ask = |round: u32| -> Slow<Peer, (usize, Vec<Vec<u8>>)> {
            let n = if round == 0 { keys.len() } else { 1 };
            let some = keys[..n].to_vec();
            self.told.asked.fetch_add(n as u64, Relaxed);
            let mut question = laid(move |p| put(p, &root, &some));
            Box::new(move |p| question(p).map(|r| r.map(|a| (n, a))))
        };
        let mut accept = |(n, answers): (usize, Vec<Vec<u8>>)| {
            self.told.bytes.fetch_add(answers.iter().map(|a| a.len() as u64).sum(), Relaxed);
            read(&root, &keys[..n], roots, &answers).map(|c| (c.len() == n, c))
        };
        self.crew.aside_in_part(until, &|t| t.snap > 0, &|| !self.gone(at), &ask, &mut accept, &|c| c.0).map(|c| c.1)
    }

    /// The block with its header: asked for by its hash where the node knows the block from its ring alone.
    fn headed(&self, at: &At, until: Instant) -> Result<Block, Stop> {
        if !at.b.raw.is_empty() {
            return Ok(at.b.clone());
        }
        let mut g = self.header.lock().unwrap();
        if let Some(b) = g.as_ref().filter(|b| b.hash == at.b.hash) {
            return Ok(b.clone());
        }
        let hash = at.b.hash;
        let ask = |_: u32| laid(move |p| Ok(vec![p.begin_headers(Start::Hash(hash), 1, false)?]));
        let got = self.crew.aside(until.min(Instant::now() + MINDS), &|_| true, &|| !self.gone(at), &ask, &mut |answers| {
            let raws = answers.first().and_then(|a| shard_base::header::first_items(a, 1)).ok_or(Miss::Bad("headers that do not read"))?;
            chain::read(raws.first().ok_or(Miss::NoState)?).filter(|b| b.hash == hash).ok_or(Miss::Bad("a header that is not the one asked for"))
        });
        if self.gone(at) {
            return Err(Stop::Moved);
        }
        let b = got.map_err(|m| late(format!("the head's header: {m}")))?;
        *g = Some(b.clone());
        Ok(b)
    }

    /// What of these keys is not of the held contracts, as it is asked for (`coded`: accounts with their codes).
    fn want(&self, at: &At, keys: &Keys, coded: bool) -> Result<Want, Stop> {
        let on = self.on(at);
        let hashes: BTreeSet<Word> = on.store(|s| keys.hashes.iter().filter(|n| s.before(**n).is_none()).map(|n| hash_at(*n)).collect()).ok_or(Stop::Moved)?;
        on.held(|g| {
            let held = |a: &Address| g.by_address.get(a).map(|i| &g.contracts[*i].c.account);
            let mut w = Want::default();
            let apart = keys.accounts.iter().filter(|a| held(a).is_none());
            if coded { w.coded.extend(apart) } else { w.accounts.extend(apart) }
            for a in &keys.codes {
                match held(a) {
                    None => w.coded.insert(*a),
                    Some(x) => w.codes.insert(x.code_hash),
                };
            }
            let slots = keys.slots.iter().chain((!hashes.is_empty()).then_some((&HISTORY, &hashes)));
            slots.filter(|(a, _)| held(a).is_none()).for_each(|(a, s)| w.slots.entry(*a).or_default().extend(s));
            w
        })
        .ok_or(Stop::Moved)
    }

    /// A turn to run something: a few at a time.
    fn turn(&self, until: Instant) -> Result<Turn<'_>, Refusal> {
        let mut g = self.running.lock().unwrap();
        while *g >= self.at_once {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return refuse(-32010, "too many calls are run at this moment: ask again");
            }
            g = self.ran.wait_timeout(g, left).unwrap().0;
        }
        *g += 1;
        Ok(Turn(self))
    }

    /// Runs a call on the block: again and again while it lacks something, all it lacks fetched at once each time. `keys` is
    /// what it is known to read, from its runs here and on the heads before.
    fn run(&self, at: &At, env: &Env, call: &Call, keys: &mut Keys, asked: &mut usize, until: Instant) -> Result<Ran, Stop> {
        for _ in 0..RUNS {
            if Instant::now() >= until {
                return Err(no(-32010, "the call took all the time a request has: ask again"));
            }
            let on = self.on(at);
            let ran = {
                let _turn = self.turn(until)?;
                shard_evm::run(&on, env, call)
            };
            if on.moved.get() {
                return Err(Stop::Moved);
            }
            let ran = ran.map_err(|e| Refusal::from((-32000, e)))?;
            // (a run that ends early, for want of gas, does not know better than one that went on)
            if ran.read.len() >= keys.len() {
                *keys = ran.read.clone();
            }
            if ran.missing.is_empty() {
                if ran.unpriced {
                    return Err(no(-32005, "the call asks what a blob costs (BLOBBASEFEE): by what rule the chain prices its excess is not known here"));
                }
                if matches!(&ran.out, Out::Returned(b) | Out::Reverted(b) if b.len() > RETURNED) {
                    return Err(no(-32005, format!("the call hands back more than {RETURNED} bytes")));
                }
                on.store(|s| s.used(&ran.read, true, Instant::now()));
                return Ok(ran);
            }
            if let Some(n) = ran.missing.hashes.iter().find(|n| on.slot(&HISTORY, &hash_at(**n)) == Some([0; 32])) {
                return Err(no(-32005, format!("the call asks for the hash of block {n}, which the chain's own contract does not know")));
            }
            self.fetch(at, &self.want(at, &ran.missing, true)?, asked, until)?;
        }
        Err(no(-32010, format!("the call lacked something still after {RUNS} runs: ask again")))
    }

    /// A call with the gas it names, up to what one may use here ([`CALL_GAS`]). From Amsterdam on new state costs many times what
    /// it did, and a block has more gas for it: there a call has as much as a block, and that bound is on all else it does.
    fn call(&self, r: &Request, until: Instant) -> Result<String, Refusal> {
        let (named, mut keys) = (Node::call_of(r, self.chain, u64::MAX)?, Keys::default());
        let ran = self.at_head(r.params.get(1).map(String::as_str), until, &mut |at| {
            let (mut env, mut asked) = (self.env(at, until)?, 0);
            env.most = env.amsterdam.then_some(CALL_GAS);
            let most = if env.amsterdam { env.gas_limit.max(CALL_GAS) } else { CALL_GAS };
            let call = Call { gas: named.gas.min(most), ..named.clone() };
            self.fetch(at, &self.want(at, &keys, true)?, &mut asked, until)?;
            let ran = self.run(at, &env, &call, &mut keys, &mut asked, until)?;
            // (where it ended by the bound of this node, and not by its own, that says nothing of the call)
            if ran.out.out_of_gas() && named.gas > CALL_GAS {
                let more = if env.amsterdam { format!(", and {most} with what new state costs") } else { String::new() };
                return Err(no(-32005, format!("the call ran out of gas: here one has {CALL_GAS} at the most{more}")));
            }
            Ok(ran)
        })?;
        Ok(data(&returned(ran.out)?))
    }

    /// The least gas with which a transaction does what is asked for. It is looked for among what one may have: no more than a block
    /// has, and no more than the rules allow ([`shard_evm::TX_GAS`]), which from Amsterdam on bound all but what is for new state.
    fn estimate(&self, r: &Request, until: Instant) -> Result<String, Refusal> {
        let (call, keys) = (Node::call_of(r, self.chain, u64::MAX)?, RefCell::new(Keys::default()));
        let gas = self.at_head(r.params.get(1).map(String::as_str), until, &mut |at| {
            let (mut env, mut call, asked, moved) = (self.env(at, until)?, call.clone(), Cell::new(0), Cell::new(false));
            env.most = Some(TX_GAS);
            let most = if env.amsterdam { env.gas_limit } else { env.gas_limit.min(TX_GAS) };
            call.gas = call.gas.min(most);
            let mut n = 0;
            self.fetch(at, &self.want(at, &keys.borrow(), true)?, &mut n, until)?;
            asked.set(n);
            if call.gas_price > 0 {
                let has = self.account_at(at, &call.from, false, until)?.balance;
                Node::afford(&mut call, &has)?;
            }
            let run = |gas: u64| {
                let mut n = asked.get();
                let ran = self.run(at, &env, &Call { gas, ..call.clone() }, &mut keys.borrow_mut(), &mut n, until);
                asked.set(n);
                ran.map_err(|s| match s {
                    Stop::No(r) => r,
                    Stop::Moved => {
                        moved.set(true);
                        Refusal::from((-32010, String::new()))
                    }
                })
            };
            let on = self.on(at);
            let gas = Node::least_gas(&call, most, &run, &|to| on.account(to).is_some_and(|x| !x.has_code()));
            if moved.get() || on.moved.get() { Err(Stop::Moved) } else { Ok(gas?) }
        })?;
        Ok(quantity(gas))
    }

    /// What a call can ask for of the block.
    fn env(&self, at: &At, until: Instant) -> Result<Env, Stop> {
        let b = self.headed(at, until)?;
        Ok(env_of(&b.raw, &b, self.chain, false))
    }

    /// An account as the block leaves it: held, or proved (`coded`: with its code).
    fn account_at(&self, at: &At, a: &Address, coded: bool, until: Instant) -> Result<Acct, Stop> {
        let keys = Keys { accounts: [*a].into(), ..Keys::default() };
        self.fetch(at, &self.want(at, &keys, coded)?, &mut 0, until)?;
        let on = self.on(at);
        on.store(|s| s.used(&keys, coded, Instant::now()));
        on.account(a).ok_or(Stop::Moved)
    }

    /// An account at the head (refused if the tag is another block's), and that head: what it has and how many transactions it
    /// sent, held or proved against the head's state root. `coded`: with its code.
    pub(crate) fn account(&self, tag: Option<&str>, a: &Address, coded: bool, until: Instant) -> Result<(Block, Acct), Refusal> {
        self.at_head(tag, until, &mut |at| Ok((at.b.clone(), self.account_at(at, a, coded, until)?)))
    }

    /// The head with its header.
    pub(crate) fn header(&self, until: Instant) -> Result<Block, Refusal> {
        self.at_head(None, until, &mut |at| self.headed(at, until))
    }

    /// Whoever sends something, as the head leaves him: his account with its code, and the head with its header.
    pub(crate) fn sender(&self, a: &Address, until: Instant) -> Result<(Block, Acct), Refusal> {
        self.at_head(None, until, &mut |at| Ok((self.headed(at, until)?, self.account_at(at, a, true, until)?)))
    }

    /// The questions of state that what is held does not answer.
    fn state(&self, r: &Request, a: &Address, until: Instant) -> Result<String, Refusal> {
        let tag = |i: usize| r.params.get(i).map(String::as_str);
        let account = |coded: bool| self.account(tag(1), a, coded, until).map(|x| x.1);
        match r.method.as_str() {
            "eth_getStorageAt" => {
                let slot = tag(1).and_then(word_of).ok_or_else(|| Refusal::from((-32602, "a slot is asked for".to_string())))?;
                let keys = Keys { slots: [(*a, [slot].into())].into(), ..Keys::default() };
                self.at_head(tag(2), until, &mut |at| {
                    self.fetch(at, &self.want(at, &keys, false)?, &mut 0, until)?;
                    let on = self.on(at);
                    on.store(|s| s.used(&keys, false, Instant::now()));
                    on.slot(a, &slot).map(|v| data(&v)).ok_or(Stop::Moved)
                })
            }
            "eth_getCode" => match account(true)? {
                Acct { code: Some(c), .. } => Ok(data(&c)),
                x if x.has_code() => refuse(-32004, "this contract's code is not held at this moment"),
                _ => Ok(data(&[])),
            },
            "eth_getBalance" => Ok(rpc::balance(&account(false)?.balance)),
            _ => Ok(quantity(account(false)?.nonce)),
        }
    }

    /// The account a question of state is about, if what is held does not answer it: one that is not held, or the head named by
    /// its hash.
    fn beyond(&self, r: &Request) -> Option<Address> {
        let tag = match r.method.as_str() {
            "eth_getStorageAt" => 2,
            "eth_getCode" | "eth_getBalance" | "eth_getTransactionCount" => 1,
            _ => return None,
        };
        let a = unhex(r.params.first()?)?;
        let by_hash = r.params.get(tag).is_some_and(|t| t.len() == 66 || t.starts_with('{'));
        (by_hash || !self.held.read().unwrap().by_address.contains_key(&a)).then_some(a)
    }

    /// A place among those that wait for the network, if there is one: there are [`ASKING`], and `more` for whoever these are not
    /// to keep out.
    pub(crate) fn place(&self, more: u64) -> Result<Place<'_>, Refusal> {
        let place = Place(&self.asking);
        if self.asking.fetch_add(1, Relaxed) < ASKING + more { Ok(place) } else { refuse(-32010, "too many questions wait for the network at this moment: ask again") }
    }

    /// One question more, if there are not too many already.
    fn one(&self, f: impl FnOnce() -> Result<String, Refusal>) -> Result<String, Refusal> {
        let got = self.place(0).and_then(|_place| f());
        // (a call that reverts is an answer)
        if got.as_ref().is_err_and(|e| e.code != 3) { &self.told.refused } else { &self.told.answered }.fetch_add(1, Relaxed);
        got
    }
}

impl Answers for Calls {
    fn answer(&self, r: &Request, until: Instant) -> Result<String, Refusal> {
        match (r.method.as_str(), self.beyond(r)) {
            ("eth_call", _) => self.one(|| self.call(r, until)),
            ("eth_estimateGas", _) => self.one(|| self.estimate(r, until)),
            (_, Some(a)) => self.one(|| self.state(r, &a, until)),
            // (while a block is being applied what is held alone waits a fifth of a second for it, and is refused then; a transaction waits up to four.
            // ethers asks for this in one body with the transaction that it sends, and throws whatever is refused of the two: so this waits as long)
            ("eth_blockNumber", _) => Ok(quantity(self.head(None, until)?.b.number)),
            _ => self.held.answer(r, until),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::far::testing::World;
    use crate::hex::hex;
    use crate::madeup::{crew_of, slots_of, twice, Asked, Chain, Lie, Node as Far};
    use shard_state::bal::write;
    use std::sync::atomic::AtomicBool;

    /// Held whole; the rest is not. The pool returns its slot 1 and then the token's, which it calls for it.
    const POOL: Address = [0xa1; 20];
    const TOKEN: Address = [0xb2; 20];
    /// `sload(sload(what is asked)) + 1`.
    const READS: Address = [0xc3; 20];
    /// Reads its first slots, as many as is asked.
    const MANY: Address = [0xc4; 20];
    const HASH: Address = [0xc5; 20];
    const BLOCK: Address = [0xc6; 20];
    const BLOB: Address = [0xc7; 20];
    /// Returns, or reverts with, so many zeros.
    const LONG: Address = [0xc8; 20];
    const REVERTS: Address = [0xc9; 20];
    /// Goes from slot to slot, each naming the next, to the one that holds nothing.
    const CHAIN: Address = [0xca; 20];
    const RICH: Address = [0xd1; 20];
    const NOBODY: Address = [0xd2; 20];

    const ONE: &[u8] = &[0x60, 1, 0x54, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3];

    fn w(n: u64) -> Word {
        word(&n.to_be_bytes())
    }

    /// The state in which the pool and the token both hold `n`.
    fn world(n: u64) -> World {
        let mut world = World { excess: Some(0), ..World::default() };
        let mut put = |a: Address, nonce: u64, wei: u64, slots: &[(u64, u64)], code: &[u8]| {
            let balance = wei.to_be_bytes()[wei.leading_zeros() as usize / 8..].to_vec();
            world.contracts.insert(a, (Account { nonce, balance, ..Account::default() }, slots.iter().map(|(k, v)| (w(*k), w(*v))).collect(), code.to_vec()));
        };
        let crowd: Vec<(u64, u64)> = (100..160).map(|k| (k, k + 1)).collect();
        put(POOL, 1, 0, &[(1, n), (2, 2)], &[&[0x60, 1, 0x54, 0x5f, 0x52, 0x60, 0x20, 0x60, 0x20, 0x5f, 0x5f, 0x73][..], &TOKEN, &[0x5a, 0xfa, 0x50, 0x60, 0x40, 0x5f, 0xf3]].concat());
        put(TOKEN, 1, 5, &[&[(1, n), (2, 7)][..], &crowd].concat(), ONE);
        put(READS, 1, 0, &[&[(5, 9), (9, 41)][..], &crowd].concat(), &[0x5f, 0x35, 0x54, 0x54, 0x60, 1, 0x01, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3]);
        put(MANY, 1, 0, &crowd, &[0x5f, 0x5b, 0x80, 0x54, 0x50, 0x60, 1, 0x01, 0x80, 0x5f, 0x35, 0x11, 0x60, 1, 0x57, 0x5f, 0x5f, 0xf3]);
        put(HASH, 1, 0, &[], &[0x5f, 0x35, 0x40, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3]);
        put(BLOCK, 1, 0, &[], &[0x43, 0x5f, 0x52, 0x42, 0x60, 0x20, 0x52, 0x41, 0x60, 0x40, 0x52, 0x44, 0x60, 0x60, 0x52, 0x45, 0x60, 0x80, 0x52, 0x60, 0xa0, 0x5f, 0xf3]);
        put(BLOB, 1, 0, &[], &[0x4a, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3]);
        put(LONG, 1, 0, &[], &[0x5f, 0x35, 0x5f, 0xf3]);
        put(REVERTS, 1, 0, &[], &[0x5f, 0x35, 0x5f, 0xfd]);
        let links: Vec<(u64, u64)> = (1..=100).map(|k| (k, k + 1)).collect();
        put(CHAIN, 1, 0, &links, &[0x5f, 0x35, 0x5b, 0x54, 0x80, 0x60, 2, 0x57, 0x5f, 0x5f, 0xf3]);
        put(RICH, 9, 1_000_000_000_000_000_000, &[], &[]);
        (0..200u64).for_each(|i| put(keccak256(&i.to_be_bytes())[..20].try_into().unwrap(), i, i, &[], &[]));
        world
    }

    /// What the pool answers in that state.
    fn both(n: u64) -> Result<String, (i32, String)> {
        Ok(format!("\"0x{}{}\"", hex(&w(n)), hex(&w(n))))
    }

    /// A chain, nodes that have it, and a node that holds the pool of it.
    struct Net {
        chain: Arc<Mutex<Chain>>,
        nodes: Vec<Arc<Far>>,
        held: Arc<RwLock<Held>>,
        calls: Arc<Calls>,
        stop: &'static AtomicBool,
    }

    impl Drop for Net {
        fn drop(&mut self) {
            self.stop.store(true, Relaxed);
        }
    }

    fn net(nodes: usize, w: &World) -> Net {
        let mut chain = Chain::default();
        chain.add(w, None);
        over(chain, nodes)
    }

    fn over(chain: Chain, nodes: usize) -> Net {
        let chain = Arc::new(Mutex::new(chain));
        let nodes: Vec<_> = (0..nodes).map(|_| Far::new(&chain)).collect();
        let held = chain.lock().unwrap().held(&[POOL]);
        let (crew, stop) = crew_of(&nodes);
        Net { calls: Calls::new(held.clone(), crew), chain, nodes, held, stop }
    }

    impl Net {
        /// The next block, as `run` applies one: for a while there is no head, then what is held is the block's, all of it.
        fn next(&self, w: &World, list: Option<&[u8]>) -> Block {
            let (from, b) = {
                let mut c = self.chain.lock().unwrap();
                (c.head().hash, c.add(w, list))
            };
            self.held.write().unwrap().let_go();
            std::thread::sleep(Duration::from_millis(2));
            {
                let mut g = self.held.write().unwrap();
                self.calls.applied(&from, &b, list.map(|l| vec![l.to_vec()]));
                self.chain.lock().unwrap().apply(&mut g);
            }
            self.calls.wake();
            b
        }

        /// Until what is remembered is proved at the head.
        fn settled(&self) {
            let t = Instant::now();
            loop {
                if let Some(at) = self.calls.now() {
                    let mut g = self.calls.store.lock().unwrap();
                    let again = g.again;
                    let want = g.due();
                    g.again = again;
                    if g.at == at.b.hash && g.under_way.is_empty() && g.lacks(&want) == (vec![], false) {
                        return;
                    }
                }
                assert!(t.elapsed() < Duration::from_secs(20), "what is remembered was not proved again");
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        /// What the nodes were asked since this was last looked at.
        fn asked(&self) -> Vec<Asked> {
            self.nodes.iter().flat_map(|n| n.told()).collect()
        }

        fn nobody_was_asked(&self) {
            let asked = self.asked();
            assert!(asked.is_empty(), "{asked:?}");
        }

        fn ask(&self, method: &str, params: &str) -> Result<String, (i32, String)> {
            self.ask_for(Duration::from_secs(20), method, params)
        }

        /// What the door says: the result as written, or the error's code and words (and what a call reverted with).
        fn ask_for(&self, wait: Duration, method: &str, params: &str) -> Result<String, (i32, String)> {
            let list = format!("[{params}]");
            let params = rpc::elements(&list).iter().map(|p| p.trim_matches('"').to_string()).collect();
            let r = Request { id: "1".into(), method: method.into(), params, written: String::new() };
            self.calls.answer(&r, Instant::now() + wait).map_err(|e| (e.code, e.why + &e.data.unwrap_or_default()))
        }

        fn call(&self, to: &Address, what: &[u8]) -> Result<String, (i32, String)> {
            self.ask("eth_call", &format!("{{\"to\":{},\"data\":{}}},\"latest\"", data(to), data(what)))
        }

        /// A question about an account at the head.
        fn of(&self, method: &str, a: &Address, more: &str) -> Result<String, (i32, String)> {
            self.ask(method, &format!("{}{more},\"latest\"", data(a)))
        }

        fn root(&self) -> Word {
            self.chain.lock().unwrap().head().state_root
        }
    }

    fn set(asked: &[Asked]) -> HashSet<Asked> {
        assert!(!twice(asked), "asked twice: {asked:?}");
        asked.iter().copied().collect()
    }

    fn account(root: &Word, a: &Address) -> Asked {
        Asked::Account(*root, keccak256(a))
    }

    fn slot(root: &Word, a: &Address, k: u64) -> Asked {
        Asked::Slot(*root, keccak256(a), keccak256(&w(k)))
    }

    #[test]
    fn a_call_is_run_on_what_is_held_and_what_is_fetched_and_the_next_one_asks_nobody() {
        let n = net(2, &world(5));
        let root = n.root();
        assert_eq!(n.call(&POOL, &[]), both(5));
        // of the pool, which is held, nothing is asked; the token's slot is read against the storage root its account names
        assert_eq!(set(&n.asked()), [account(&root, &[0; 20]), account(&root, &TOKEN), Asked::Code(keccak256(ONE)), slot(&root, &TOKEN, 1)].into());
        assert_eq!(n.call(&POOL, &[]), both(5));
        n.nobody_was_asked();
        // one read that leads to another: each run finds what the one before could not know of
        assert_eq!(n.call(&READS, &w(5)), Ok(data(&w(42))));
        assert_eq!(slots_of(&n.asked()), [keccak256(&w(5)), keccak256(&w(9)), keccak256(&w(0))].into());
        // however long the way is; and the half of it that is known is not asked for again
        for from in [51, 1] {
            assert_eq!(n.call(&CHAIN, &w(from)), Ok("\"0x\"".into()));
            let asked = n.asked();
            assert!(!twice(&asked) && slots_of(&asked).len() == if from == 1 { 50 } else { 51 }, "{asked:?}");
        }
        // the accounts' own questions; one that is not there has nothing, and that is proved as well
        assert_eq!(n.of("eth_getStorageAt", &TOKEN, ",\"0x2\""), Ok(data(&w(7))));
        assert_eq!(n.of("eth_getStorageAt", &TOKEN, ",\"0x3\""), Ok(data(&w(0))));
        assert_eq!(set(&n.asked()), [slot(&root, &TOKEN, 2), slot(&root, &TOKEN, 3)].into(), "the account was proved already");
        assert_eq!(n.of("eth_getBalance", &RICH, ""), Ok("\"0xde0b6b3a7640000\"".into()));
        assert_eq!(n.of("eth_getTransactionCount", &RICH, ""), Ok("\"0x9\"".into()));
        assert_eq!(n.of("eth_getCode", &RICH, ""), Ok("\"0x\"".into()));
        assert_eq!(set(&n.asked()), [account(&root, &RICH)].into());
        assert_eq!(n.of("eth_getCode", &TOKEN, ""), Ok(data(ONE)));
        assert_eq!(n.of("eth_getBalance", &NOBODY, ""), Ok("\"0x0\"".into()));
        assert_eq!(n.of("eth_getTransactionCount", &NOBODY, ""), Ok("\"0x0\"".into()));
        assert_eq!(n.of("eth_getCode", &NOBODY, ""), Ok("\"0x\"".into()));
        assert_eq!(n.of("eth_getStorageAt", &NOBODY, ",\"0x1\""), Ok(data(&w(0))));
        assert_eq!(set(&n.asked()), [account(&root, &NOBODY)].into(), "an account without storage: no slot of it is asked for");
        // what a sender has, for who passes its transactions on
        let (b, x) = n.calls.account(None, &RICH, false, Instant::now() + Duration::from_secs(5)).unwrap();
        assert_eq!((b.state_root, x.nonce, x.balance), (root, 9, w(1_000_000_000_000_000_000)));
        assert!(n.calls.say().starts_with("{\"answered\":15,\"refused\":0,\"begun_again\":0,\"asked\":"), "{}", n.calls.say());
    }

    #[test]
    fn only_the_head_is_answered_for_and_what_is_held_as_without_calls() {
        let n = net(1, &world(5));
        let h = n.chain.lock().unwrap().head();
        let ask = |a: &Address, tag: &str| n.ask("eth_getBalance", &format!("{}{tag}", data(a)));
        let by_hash = format!(",{}", data(&h.hash));
        for tag in ["", ",\"latest\"", ",\"0x3e8\"", &by_hash, &format!(",{{\"blockHash\":{}}}", data(&h.hash)), ",{\"blockNumber\":\"0x3e8\"}"] {
            assert_eq!(ask(&TOKEN, tag), Ok("\"0x5\"".into()), "{tag}");
        }
        for tag in [",\"0x3e7\"", ",\"pending\"", ",\"earliest\"", &format!(",{}", data(&h.parent)), ",{\"blockNumber\":\"0x1\"}", ",{}"] {
            assert_eq!(ask(&TOKEN, tag).unwrap_err().0, -32003, "{tag}");
            assert_eq!(n.ask("eth_call", &format!("{{\"to\":{}}}{tag}", data(&TOKEN))).unwrap_err().0, -32003, "{tag}");
        }
        // what is held: word for word what its door says without `--calls`, and nobody is asked; the head's hash is one more way to say it
        n.asked();
        for (m, p) in [("eth_getBalance", ""), ("eth_getCode", ""), ("eth_getStorageAt", ",\"0x1\""), ("eth_getStorageAt", ""), ("eth_getBalance", ",\"0x1\""), ("eth_blockNumber", ""), ("eth_getLogs", ""), ("shard_held", "")] {
            let r = Request { id: "1".into(), method: m.into(), params: rpc::elements(&format!("[{}{p}]", data(&POOL))).iter().map(|p| p.trim_matches('"').to_string()).collect(), written: String::new() };
            let until = Instant::now() + Duration::from_secs(1);
            assert_eq!(n.calls.answer(&r, until), n.held.answer(&r, until), "{m}{p}");
        }
        assert_eq!(n.ask("eth_getStorageAt", &format!("{},\"0x1\"{by_hash}", data(&POOL))), Ok(data(&w(5))));
        assert_eq!(n.ask("eth_getCode", &format!("{}{by_hash}", data(&POOL))).unwrap().len(), 2 + 2 + 2 * 39);
        n.nobody_was_asked();
        // and without it nothing is answered that is not held
        for (m, code) in [("eth_getBalance", -32001), ("eth_call", -32601), ("eth_estimateGas", -32601)] {
            let r = Request { id: "1".into(), method: m.into(), params: vec![format!("0x{}", hex(&TOKEN))], written: String::new() };
            assert_eq!(n.held.answer(&r, Instant::now()).unwrap_err().code, code);
        }
        // no head: it is waited for as long as there is time
        let head = n.held.write().unwrap().let_go();
        assert_eq!(n.ask_for(Duration::from_millis(50), "eth_getBalance", &data(&TOKEN)).unwrap_err().0, -32002);
        assert_eq!(n.ask_for(Duration::from_millis(50), "eth_blockNumber", "").unwrap_err().0, -32002);
        // (found by a review: ethers asks for the newest block in one body with what it sends, and throws the error of either)
        std::thread::scope(|s| {
            let asked = s.spawn(|| n.ask("eth_blockNumber", ""));
            // (longer than what is held alone waits: 200 ms)
            std::thread::sleep(Duration::from_millis(300));
            assert!(!asked.is_finished());
            n.held.write().unwrap().head = head;
            assert_eq!(asked.join().unwrap(), Ok("\"0x3e8\"".into()));
        });
    }

    #[test]
    fn a_peer_that_lies_is_let_go_and_never_believed() {
        for lie in [Lie::First, Lie::Last, Lie::Other, Lie::Short, Lie::Code, Lie::Value] {
            let n = net(2, &world(5));
            *n.nodes[0].lies.lock().unwrap() = Some(lie);
            assert_eq!(n.call(&POOL, &[]), both(5), "{lie:?}");
            assert!(!n.nodes[0].told().is_empty(), "{lie:?}: it was asked first");
            // (what stands beside a true proof is not looked at: the value is read from the proof)
            assert_eq!(n.calls.crew.counts().1, (lie != Lie::Value) as u64, "{lie:?}");
            // alone: nothing is answered
            if lie != Lie::Value {
                let n = net(1, &world(5));
                *n.nodes[0].lies.lock().unwrap() = Some(lie);
                let e = n.ask_for(Duration::from_millis(400), "eth_call", &format!("{{\"to\":{}}}", data(&POOL))).unwrap_err();
                assert!(e.0 == -32010 && e.1.starts_with("not held, and not to be had with a proof at this moment"), "{lie:?}: {e:?}");
            }
        }
    }

    #[test]
    fn what_several_questions_need_at_once_is_asked_for_once() {
        let n = net(3, &world(5));
        n.nodes.iter().for_each(|x| x.away.store(60, Relaxed));
        std::thread::scope(|s| {
            for i in 0..9u64 {
                let n = &n;
                s.spawn(move || match i % 3 {
                    0 => assert_eq!(n.call(&POOL, &[]), both(5)),
                    1 => assert_eq!(n.call(&MANY, &w(150)), Ok("\"0x\"".into())),
                    _ => assert_eq!(n.of("eth_getStorageAt", &TOKEN, &format!(",\"0x{:x}\"", 1 + i / 3)), Ok(data(&w([5, 7, 0][i as usize / 3])))),
                });
            }
        });
        let asked = n.asked();
        assert!(!twice(&asked), "{asked:?}");
        assert_eq!(asked.iter().filter(|a| matches!(a, Asked::Slot(_, x, _) if *x == keccak256(&MANY))).count(), 150);
        assert_eq!(asked.len(), 150 + 3 + 3 + 2, "slots of the two, three accounts, two codes: {asked:?}");
    }

    #[test]
    fn a_question_sees_one_block_however_often_the_head_moves() {
        let n = net(3, &world(1));
        n.nodes.iter().for_each(|x| x.away.store(8, Relaxed));
        let (done, answered, late) = (AtomicBool::new(false), AtomicU64::new(0), AtomicU64::new(0));
        std::thread::scope(|s| {
            for _ in 0..3 {
                s.spawn(|| {
                    let mut last = String::new();
                    while !done.load(Relaxed) {
                        match n.call(&POOL, &[]) {
                            // the pool's own number, held, and the token's, fetched: of the same block, and never of one before
                            Ok(r) => {
                                assert_eq!(r[3..67], r[67..131]);
                                assert!(r >= last, "{r} after {last}");
                                last = r;
                                answered.fetch_add(1, Relaxed);
                            }
                            Err((-32010, _)) => _ = late.fetch_add(1, Relaxed),
                            Err(e) => panic!("{e:?}"),
                        }
                    }
                });
            }
            // every other head stays until somebody was answered at it, those between go sooner than an answer can come
            for k in 2..50 {
                let was = answered.load(Relaxed);
                n.next(&world(k), None);
                std::thread::sleep(Duration::from_millis(3));
                let t = Instant::now();
                while k % 2 == 1 && answered.load(Relaxed) == was && t.elapsed() < Duration::from_secs(20) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            done.store(true, Relaxed);
        });
        assert_eq!(n.call(&POOL, &[]), both(49));
        assert!(answered.load(Relaxed) >= 24, "{answered:?} answered, {late:?} not");
        assert!(n.calls.told.again.load(Relaxed) > 0, "none was begun again");
    }

    #[test]
    fn what_a_call_needed_is_proved_again_at_each_block_before_anybody_asks() {
        let n = net(2, &world(5));
        assert_eq!(n.call(&POOL, &[]), both(5));
        n.asked();
        let step = |w: &World| {
            n.next(w, None);
            n.settled();
            let asked = set(&n.asked());
            let root = n.root();
            assert!([account(&root, &[0; 20]), account(&root, &TOKEN)].iter().all(|a| asked.contains(a)), "{asked:?}");
            assert_eq!(asked.len() - 2, asked.contains(&slot(&root, &TOKEN, 1)) as usize, "{asked:?}");
            asked.len() == 3
        };
        // the token's money moved and its storage did not: its account is proved, and with it every slot known of it
        let mut w = world(5);
        w.contracts.get_mut(&TOKEN).unwrap().0.balance = vec![9];
        assert!(!step(&w));
        assert_eq!(n.call(&POOL, &[]), both(5));
        assert_eq!(n.of("eth_getBalance", &TOKEN, ""), Ok("\"0x9\"".into()));
        // its slot moves: proved again, and from then on along with the account, for as long as its storage goes on moving
        assert!(step(&world(6)));
        assert_eq!(n.call(&POOL, &[]), both(6));
        assert!(step(&world(7)));
        assert_eq!(n.call(&POOL, &[]), both(7));
        w = world(7);
        w.contracts.get_mut(&TOKEN).unwrap().0.balance = vec![9];
        assert!(step(&w));
        assert!(!step(&world(7)));
        assert_eq!(n.call(&POOL, &[]), both(7));
        n.nobody_was_asked();
        // another code: had by its hash before it is asked about, too
        w.contracts.get_mut(&TOKEN).unwrap().2 = vec![0x60, 2, 0x54, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3];
        n.next(&w, None);
        n.settled();
        n.asked();
        assert_eq!(n.call(&POOL, &[]), both(7));
        let more = n.asked();
        assert!(more.len() == 1 && matches!(more[0], Asked::Slot(..)), "its slot 2 alone was not known: {more:?}");
    }

    #[test]
    fn a_block_that_comes_with_its_list_says_itself_what_it_changed() {
        let n = net(2, &world(5));
        assert_eq!(n.call(&POOL, &[]), both(5));
        n.asked();
        let wrote = |a: Address, k: u64, v: u64| write::Account { address: a, writes: vec![(w(k), vec![(1, w(v).to_vec())])], ..Default::default() };
        // the pool's slot, the token's, the token's money; and an account nobody asked about
        let list = write::list(&[wrote(POOL, 1, 6), write::Account { balances: vec![(1, vec![9])], ..wrote(TOKEN, 1, 6) }, wrote(MANY, 1, 1)]);
        let mut w6 = world(6);
        w6.contracts.get_mut(&TOKEN).unwrap().0.balance = vec![9];
        n.next(&w6, Some(&list));
        n.settled();
        assert_eq!(n.call(&POOL, &[]), both(6));
        assert_eq!(n.of("eth_getBalance", &TOKEN, ""), Ok("\"0x9\"".into()));
        n.nobody_was_asked();
        // a slot nobody read before: the list does not say what the storage root is now, so the account is proved again with it
        let root = n.root();
        assert_eq!(n.of("eth_getStorageAt", &TOKEN, ",\"0x2\""), Ok(data(&w(7))));
        assert_eq!(set(&n.asked()), [account(&root, &TOKEN), slot(&root, &TOKEN, 2)].into());
        // the next one: another code, a count, a slot cleared
        let code = vec![0x60, 2, 0x54, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3];
        let list = write::list(&[wrote(POOL, 1, 0), write::Account { codes: vec![(1, code.clone())], nonces: vec![(1, vec![3])], ..wrote(TOKEN, 2, 0) }]);
        let mut w7 = w6.clone();
        w7.contracts.get_mut(&POOL).unwrap().1.remove(&w(1));
        let t = w7.contracts.get_mut(&TOKEN).unwrap();
        t.1.remove(&w(2));
        (t.0.nonce, t.2) = (3, code.clone());
        n.next(&w7, Some(&list));
        n.settled();
        assert_eq!(n.call(&POOL, &[]), both(0));
        assert_eq!((n.of("eth_getCode", &TOKEN, ""), n.of("eth_getTransactionCount", &TOKEN, "")), (Ok(data(&code)), Ok("\"0x3\"".into())));
        n.nobody_was_asked();
        // a block that was not followed by lists alone, and one whose list does not follow on what is known: all is proved again
        n.next(&world(8), None);
        n.settled();
        assert_eq!(n.call(&POOL, &[]), both(8));
        assert!(!n.asked().is_empty());
        let b = n.chain.lock().unwrap().add(&world(9), Some(&list));
        n.calls.applied(&[7; 32], &b, Some(vec![list]));
        n.chain.lock().unwrap().apply(&mut n.held.write().unwrap());
        assert_eq!(n.call(&POOL, &[]), both(9));
        assert!(!twice(&n.asked()));
    }

    #[test]
    fn a_block_hash_is_answered_where_it_is_known_and_refused_where_it_is_not() {
        // block 1000, then the one the node begins with, whose state knows the hashes of the two before it
        let (mut chain, mut state) = (Chain::default(), world(5));
        let first = chain.add(&state, None);
        state.contracts.insert(HISTORY, (Account { nonce: 1, ..Account::default() }, [(w(1000), first.hash), (w(999), first.parent)].into(), vec![0xfe]));
        chain.add(&state, None);
        let n = over(chain, 1);
        let hash = |k: u64| Ok(data(&n.chain.lock().unwrap().blocks[k as usize - 1000].b.hash));
        assert_eq!(n.call(&HASH, &w(1000)), hash(1000));
        assert!(slots_of(&n.asked()).is_empty(), "the head's header names it");
        assert_eq!(n.call(&HASH, &w(999)), Ok(data(&[9; 32])));
        assert_eq!(slots_of(&n.asked()), [keccak256(&w(999))].into(), "the chain's own contract, by its proof");
        let e = n.call(&HASH, &w(998)).unwrap_err();
        assert!(e.0 == -32005 && e.1.contains("block 998"), "{e:?}");
        // (the head's own, and one too old for the instruction, are zero to every node)
        assert_eq!((n.call(&HASH, &w(1001)), n.call(&HASH, &w(700))), (Ok(data(&w(0))), Ok(data(&w(0)))));
        // followed on from there one by one, they are known; and what was read of the contract is read again before anybody asks
        n.next(&state, None);
        n.next(&state, None);
        n.settled();
        n.asked();
        for k in [1002, 1001, 1000] {
            assert_eq!(n.call(&HASH, &w(k)), hash(k));
        }
        assert_eq!(n.call(&HASH, &w(999)), Ok(data(&[9; 32])));
        n.nobody_was_asked();
    }

    #[test]
    fn what_a_question_may_cost_is_bounded() {
        let n = net(2, &world(5));
        assert_eq!(n.call(&MANY, &w(300)), Ok("\"0x\"".into()));
        assert_eq!(slots_of(&n.asked()).len(), 300);
        let e = n.call(&MANY, &w(OF_A_QUESTION as u64 + 301)).unwrap_err();
        assert!(e.0 == -32005 && e.1.contains("3000") && n.asked().is_empty(), "{e:?}");
        assert_eq!(n.call(&LONG, &w(RETURNED as u64)).map(|r| r.len()), Ok(4 + 2 * RETURNED));
        assert_eq!(n.call(&LONG, &w(RETURNED as u64 + 1)).unwrap_err().0, -32005);
        // what it came to is said as nodes say it
        assert_eq!(n.call(&REVERTS, &w(3)), Err((3, "execution reverted\"0x000000\"".into())));
        assert_eq!(n.ask("eth_call", &format!("{{\"to\":{},\"gas\":\"0x5300\"}}", data(&POOL))).unwrap_err().0, -32000);
        // what is not read here would be an answer to another question
        for more in [",{\"0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1\":{}}", ",null,{\"number\":\"0x1\"}"] {
            assert_eq!(n.ask("eth_call", &format!("{{\"to\":{}}},\"latest\"{more}", data(&POOL))).unwrap_err().0, -32602);
        }
        assert_eq!(n.ask("eth_getStorageAt", &data(&TOKEN)).unwrap_err().0, -32602);
        assert_eq!(n.call(&BLOB, &[]), Ok(data(&w(1))));
        n.next(&World { excess: Some(5), ..world(5) }, None);
        assert_eq!(n.call(&BLOB, &[]).unwrap_err().0, -32005);
        // nodes that say nothing: a question ends when its time does, and only so many wait
        n.nodes.iter().for_each(|x| x.silent.store(true, Relaxed));
        let (t, full) = (Instant::now(), AtomicU64::new(0));
        std::thread::scope(|s| {
            for i in 0..ASKING as u8 + 4 {
                let (n, full) = (&n, &full);
                s.spawn(move || {
                    let e = n.ask_for(Duration::from_millis(1500), "eth_getBalance", &data(&[i + 1; 20])).unwrap_err();
                    assert_eq!(e.0, -32010, "{e:?}");
                    full.fetch_add(e.1.starts_with("too many") as u64, Relaxed);
                });
            }
        });
        assert!(t.elapsed() < ASIDE_WAIT && full.load(Relaxed) == 4, "{:?}, {full:?}", t.elapsed());
        assert_eq!(n.of("eth_getBalance", &POOL, ""), Ok("\"0x0\"".into()), "what is held is answered as ever");
    }

    #[test]
    fn gas_is_estimated_by_running_it() {
        let n = net(2, &world(5));
        let ask = |to: &Address, more: &str| n.ask("eth_estimateGas", &format!("{{\"from\":{},\"to\":{}{more}}}", data(&RICH), data(to))).map(|g| u64::from_str_radix(&g[3..g.len() - 1], 16).unwrap());
        assert_eq!(ask(&NOBODY, ",\"value\":\"0x1\""), Ok(21_000));
        let what = format!(",\"data\":{}", data(&w(5)));
        let gas = ask(&READS, &what).unwrap();
        let with = |gas: u64| n.ask("eth_call", &format!("{{\"to\":{},\"gas\":\"0x{gas:x}\"{what}}}", data(&READS)));
        assert!(gas > 25_000 && with(gas) == Ok(data(&w(42))) && with(gas * 98 / 100).is_err(), "{gas}: {:?}", with(gas * 98 / 100));
        // with a price, no more than the sender can pay for
        assert_eq!(ask(&READS, &format!("{what},\"gasPrice\":\"0x3b9aca00\"")), Ok(gas));
        let poor = n.ask("eth_estimateGas", &format!("{{\"from\":{},\"to\":{},\"gasPrice\":\"0x3b9aca00\",\"value\":\"0x1\"}}", data(&NOBODY), data(&RICH))).unwrap_err();
        assert!(poor.0 == -32000 && poor.1.contains("insufficient funds"), "{poor:?}");
        assert_eq!(ask(&REVERTS, "").unwrap_err().0, 3);
    }

    /// (Found by a review: code of any length was allowed, gas was looked for up to a hundred million whatever a transaction may have, a
    /// call that ended by that bound was told as one that failed, and the chain that a call names was passed over. The numbers and words
    /// are those that public nodes of mainnet, and of Hoodi after Amsterdam, answered to the same questions.)
    #[test]
    fn what_makes_a_contract_or_takes_much_gas_ends_as_on_the_chain_or_is_told_as_a_bound_of_this_node() {
        let n = net(2, &world(5));
        let ask = |how: &str, what: &str, more: &str| n.ask(how, &format!("{{\"data\":\"0x{what}\"{more}}},\"latest\""));
        let (call, least) = (|what: &str, more: &str| ask("eth_call", what, more), |what: &str, more: &str| ask("eth_estimateGas", what, more));
        let exceeds = |most: u64| Err((-32000, format!("gas required exceeds allowance ({most})")));
        // code of 24,576 zeros, and of one more; what makes it; and a contract that makes another, and returns what it is told of that
        assert_eq!(least("6160005ff3", ""), Ok("\"0x4c7b84\"".into()));
        assert_eq!(least("6160015ff3", ""), Err((-32000, "CreateContractSizeLimit".into())));
        let e = least(&"00".repeat(49_153), "").unwrap_err();
        assert!(e.0 == -32000 && e.1.contains("create initcode size limit"), "{e:?}");
        assert!(call("646160005ff35f526005601b5ff05f5260205ff3", "").is_ok_and(|a| a != data(&w(0))));
        assert_eq!(call("646160015ff35f526005601b5ff05f5260205ff3", ""), Ok(data(&w(0))));
        // 600,000 turns of 26 gas, and a million: a call may do more than a transaction
        let (some, many) = ("620927c05b600190038060045700", "620f42405b600190038060045700");
        assert_eq!((least(some, ""), least(many, "")), (Ok("\"0xf0c338\"".into()), exceeds(16_777_216)));
        assert_eq!((least(many, ",\"gas\":\"0x5f5e100\""), least(many, ",\"gas\":\"0xf4240\"")), (exceeds(16_777_216), exceeds(1_000_000)));
        assert_eq!(call(many, ""), Ok("\"0x\"".into()));
        // what goes on for ever ends by the gas it names, or by the most there is here
        let ever = "5b5f56";
        assert_eq!(call(ever, ",\"gas\":\"0x5f5e100\""), Err((-32000, "OutOfGas(Basic)".into())));
        for more in ["", ",\"gas\":\"0x5f5e101\""] {
            assert_eq!(call(ever, more), Err((-32005, "the call ran out of gas: here one has 100000000 at the most".into())));
        }
        // the chain it names
        assert_eq!(call("", ",\"chainId\":\"0x2105\""), Err((-32000, "chainId does not match node's (have=8453, want=1)".into())));
        assert_eq!((call("", ",\"chainId\":\"0x1\""), call("", ",\"chainId\":\"1\"").unwrap_err().0), (Ok("\"0x\"".into()), -32602));
        // from Amsterdam on a block has gas for new state that nothing else may have, and code may be longer (the block made up here has
        // 60 million, a third of what is said to come)
        n.next(&world(5), Some(&write::list(&[])));
        assert_eq!((least(some, ""), least(many, "")), (Ok("\"0xf323eb\"".into()), exceeds(60_000_000)));
        assert_eq!(call(many, ""), Ok("\"0x\"".into()));
        assert_eq!(call("6160015ff3", "").map(|c| c.len()), Ok(4 + 2 * 24_577));
        assert_eq!((call("620100005ff3", "").unwrap_err().0, call("620100015ff3", "")), (-32005, Err((-32000, "CreateContractSizeLimit".into()))));
        assert_eq!(call(ever, ""), Err((-32005, "the call ran out of gas: here one has 100000000 at the most, and 100000000 with what new state costs".into())));
        assert_eq!(call(ever, ",\"gas\":\"0x5f5e100\""), Err((-32000, "OutOfGas(Basic)".into())));
    }

    #[test]
    fn a_head_known_from_the_ring_alone_is_asked_for_its_header() {
        let n = net(2, &world(5));
        n.held.write().unwrap().head.as_mut().unwrap().raw = Default::default();
        *n.nodes[0].lies.lock().unwrap() = Some(Lie::Header);
        let said = [w(1000), w(n.chain.lock().unwrap().head().time), word(&[0xcb; 20]), [1000u64 as u8; 32], w(60_000_000)].concat();
        assert_eq!(n.call(&BLOCK, &[]), Ok(data(&said)));
        assert_eq!(n.calls.crew.counts().1, 1, "a header that is not of that hash");
        assert_eq!(n.asked().iter().filter(|a| **a == Asked::Header).count(), 2);
        assert_eq!(n.call(&BLOCK, &[]), Ok(data(&said)));
        n.nobody_was_asked();
    }

    /// (Found by a review: what was asked for was counted, and the same node asked for the rest again and again, until the question
    /// was refused as too large a one.)
    #[test]
    fn a_node_that_gives_a_few_things_of_many_is_not_the_one_asked_for_the_rest() {
        let little = |nodes: usize| {
            let n = net(nodes, &world(5));
            *n.nodes[0].lies.lock().unwrap() = Some(Lie::Little);
            n.nodes[0].away.store(5, Relaxed);
            n
        };
        let n = little(2);
        assert_eq!(n.call(&MANY, &w(150)), Ok("\"0x\"".into()));
        let (first, rest) = (n.nodes[0].told().len(), n.nodes[1].told().len());
        // (it was asked for as many as go together once, besides an account or two and a code)
        assert!((1..2 * TOGETHER).contains(&first) && rest < 2 * TOGETHER, "{first} and {rest}");
        assert_eq!(n.calls.crew.counts().1, 0, "an honest node may lack a part of a state");
        // alone it is asked again and again: what a question may read is counted by what comes, and it comes to its end
        let n = little(1);
        assert_eq!(n.call(&MANY, &w(150)), Ok("\"0x\"".into()));
        assert!(n.nodes[0].told().len() > OF_A_QUESTION, "it gave more of them at a time than this is about");
    }

    #[test]
    fn nodes_that_lag_behind_the_head_are_asked_little_until_one_has_it() {
        let n = net(2, &world(5));
        assert_eq!(n.call(&MANY, &w(100)), Ok("\"0x\"".into()));
        n.asked();
        n.nodes.iter().for_each(|x| x.knows.store(1000, Relaxed));
        n.next(&world(6), None);
        std::thread::sleep(Duration::from_millis(500));
        let many = n.asked().len();
        n.nodes.iter().for_each(|x| x.knows.store(u64::MAX, Relaxed));
        assert_eq!(n.call(&MANY, &w(100)), Ok("\"0x\"".into()));
        // (each was asked for the two accounts once, then for one again and again)
        assert!((4..30).contains(&many), "{many}");
        n.settled();
    }

    #[test]
    fn what_no_answer_read_for_ten_minutes_is_forgotten_and_of_the_rest_the_oldest() {
        let (mut s, t) = (Store::default(), Instant::now());
        let after = |secs: u64| t + Duration::from_secs(secs);
        let block = |k: u64| Step { from: w(k - 1), b: Block { number: k, hash: w(k), parent: w(k - 1), ..Default::default() }, lists: None };
        let who = |i: u64| -> Address { keccak256(&i.to_be_bytes())[..20].try_into().unwrap() };
        let root = Account { storage_root: [1; 32], ..Account::default() };
        let read = |s: &mut Store, i: u64, slots: std::ops::Range<u64>, used: bool| {
            let keys = Keys { accounts: [who(i)].into(), slots: [(who(i), slots.clone().map(w).collect())].into(), ..Keys::default() };
            s.take(Came { accounts: vec![(who(i), root.clone())], slots: slots.map(|k| (who(i), w(k), w(k + 1))).collect(), codes: vec![] });
            if used {
                s.used(&keys, true, after(i));
            }
        };
        s.step(block(10), t);
        // one account a second, a hundred slots each; one that no answer read
        (0..250).for_each(|i| read(&mut s, i, 0..100, true));
        read(&mut s, 999, 0..100, false);
        assert_eq!((s.accounts.len(), s.slots), (251, 25_100));
        s.step(block(11), after(250));
        assert_eq!((s.accounts.len(), s.slots), (ACCOUNTS, SLOTS));
        assert!(s.accounts.contains_key(&who(50)) && !s.accounts.contains_key(&who(49)) && !s.accounts.contains_key(&who(999)));
        // nothing is of the new block before it is proved: with the same storage root the slots are
        assert!(s.account(&who(50)).is_none() && s.slot(&who(50), &w(3)).is_none());
        s.take(Came { accounts: vec![(who(50), root.clone())], ..Came::default() });
        assert_eq!(s.slot(&who(50), &w(3)), Some(w(4)));
        s.take(Came { accounts: vec![(who(51), Account::default())], ..Came::default() });
        assert_eq!(s.slot(&who(51), &w(3)), Some(w(0)), "an account without storage");
        // too many slots: those read longest ago go
        read(&mut s, 249, 100..600, true);
        s.step(block(12), after(251));
        assert_eq!((s.accounts.len(), s.slots), (ACCOUNTS, SLOTS));
        assert_eq!((s.accounts[&who(50)].slots.len(), s.accounts[&who(54)].slots.len(), s.accounts[&who(55)].slots.len()), (0, 0, 100));
        // at a new block no more than so many are proved again, those read last first
        (0..250).for_each(|i| s.take(Came { accounts: vec![(who(i), Account { storage_root: [2; 32], ..Account::default() })], ..Came::default() }));
        let want = s.due();
        assert_eq!((want.slots.values().map(|x| x.len()).sum::<usize>(), want.slots.contains_key(&who(249)), want.slots.contains_key(&who(100))), (AGAIN, true, false));
        assert!(s.due().slots.is_empty());
        // ten minutes after its last use each goes
        s.step(block(13), after(600 + 200));
        assert_eq!(s.accounts.len(), 49);
        s.keep([5; 32], vec![0; CODES]);
        s.keep([6; 32], vec![0; 100]);
        assert_eq!(s.code_bytes, CODES + 100);
        s.step(block(14), Instant::now());
        assert_eq!((s.code_bytes, s.codes.contains_key(&[6; 32])), (100, true));
        s.step(block(15), after(2000));
        assert_eq!((s.accounts.len(), s.slots, s.codes.len(), s.code_bytes), (0, 0, 0, 0));
        assert_eq!(s.before.iter().copied().collect::<Vec<_>>(), (9..15).rev().map(w).collect::<Vec<_>>());
    }
}
