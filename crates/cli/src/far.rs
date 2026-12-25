//! A JSON-RPC that holds the whole state, asked for pieces of it and believed in nothing: a header is taken if it
//! hashes to the block's hash, an account and its slots if their proof (`eth_getProof`) leads up to that header's
//! state root, code if it hashes to what the account names. It can withhold, be late, or be wrong, and is then asked
//! again or left for another; it cannot make a thing up.
//!
//! What it is asked in one breath goes in one body (a JSON-RPC batch) over a connection kept open.
//!
//! It is asked for the state after one block, named by its hash. But a node of the commonest kind (reth as it comes: its
//! proof window at 0) proves the state after its newest block and no other, and where blocks are 200 ms apart that one is an
//! older one before the question is there. Such a one is asked for whichever is its newest ([`Far::newest`]): the proofs
//! themselves say by the root they begin with after which block that is.

use crate::chain::{self, Block};
use crate::heads::Said;
use crate::hex::hex;
use crate::web::Kept;
use shard_base::json::Val;
use shard_base::keccak::keccak256;
use shard_base::rlp;
use shard_state::Account;
use shard_trie::part::Nodes;
use shard_trie::Part;
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::ops::Range;
use std::time::{Duration, Instant};

/// Why the far side's answer was no use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Miss {
    /// It does not have the block: not yet, or no more.
    NoBlock,
    /// It has the block and no more its state: it gives proofs of newer ones only.
    TooOld,
    /// What it proved is of a block that nobody told of here: it can be held to nothing.
    Unheard,
    /// It says to ask less often.
    Slower,
    /// It refuses the question (its own words).
    Refused(String),
    /// It said nothing in the time it had.
    Silent,
    /// It had begun to answer and was not done in the time it had; or it had little of the time left to answer in.
    Slow,
    /// No answer, or one that does not read.
    Broken(String),
    /// What it said does not check against the block.
    False(&'static str),
}

impl fmt::Display for Miss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Miss::NoBlock => write!(f, "it does not have the block"),
            Miss::TooOld => write!(f, "it has the block's state no more"),
            Miss::Unheard => write!(f, "its newest block is one that nobody told of here"),
            Miss::Slower => write!(f, "it says to ask less often (429)"),
            Miss::Refused(w) => write!(f, "refused: {w}"),
            Miss::Silent => write!(f, "{}", crate::web::SILENT),
            Miss::Slow => write!(f, "{}", crate::web::HALF),
            Miss::Broken(w) => write!(f, "{w}"),
            Miss::False(w) => write!(f, "false: {w}"),
        }
    }
}

impl Miss {
    /// As it is to be taken of a question that had only `left` of the time `all` of them had together: silence for less than
    /// half of that says nothing of the one that was asked.
    pub fn having(self, left: Duration, all: Duration) -> Miss {
        if self == Miss::Silent && left < all / 2 { Miss::Slow } else { self }
    }
}

/// A header, and the bytes its hash covers.
#[derive(Clone, Debug)]
pub struct Head {
    pub block: Block,
    pub raw: Vec<u8>,
}

impl Head {
    /// The header that came with the word of the block itself, if one did.
    pub fn of(said: &Said) -> Option<Head> {
        let raw = said.header.as_ref()?;
        Some(Head { block: chain::read(raw).filter(|b| b.hash == said.hash)?, raw: raw.to_vec() })
    }
}

/// What a contract was proved to be at a block: its account, and the nodes that prove its slots (not yet read: the
/// part they are of reads them).
pub struct Proved {
    pub account: Account,
    pub nodes: Nodes,
}

impl Proved {
    /// What the contract has in these slots (0: nothing), each led to by the nodes that came.
    pub fn words(&self, slots: &[[u8; 32]]) -> Result<Vec<[u8; 32]>, Miss> {
        let (mut p, keys) = (Part::default(), slots.iter().map(|s| keccak256(s)).collect::<Vec<_>>());
        p.follow(self.account.storage_root, &keys, &self.nodes).map_err(|_| Miss::False("a slot's proof that does not lead to it"))?;
        Ok(keys.iter().map(|k| crate::part::value(p.get(k).unwrap_or(&[]))).collect())
    }
}

/// What is asked of a contract at a block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    pub address: [u8; 20],
    pub slots: Vec<[u8; 32]>,
}

pub struct Far {
    lines: Vec<Kept>,
    /// Requests sent (bodies), calls in them, and answers of "too often".
    pub bodies: u64,
    pub calls: u64,
    pub slower: u64,
    /// Calls it takes in one body, as far as it has said, and when it said so.
    batch: usize,
    said: Instant,
    /// Slots it proves of one contract in one call, and when that was found.
    slots: usize,
    fewer: Instant,
    /// Contracts whose state was gone the last time, and how often in a row, though others' was there.
    lost: HashMap<String, u32>,
    /// Of which contracts alone the last answer said to have no such block, or its state no more, giving others at that block.
    pub but: BTreeSet<[u8; 20]>,
    /// How often it was asked for its newest block, and how often all of the answer was of one.
    pub latest: (u64, u64),
}

/// Which block has one of these roots after it, by the word of who makes the blocks: the newest of them, if one is that is wanted;
/// and whether nobody told of one of them. That word may take until then. (With the number of the far side's newest block, if it
/// said it. Nothing is held to that: it tells only how long a word may be to come.)
pub type Which<'a> = &'a dyn Fn(&[[u8; 32]], Option<u64>, Instant) -> (Option<Said>, bool);

/// What was proved of its newest block: which that is (its number, its hash), as who makes the blocks said it; or, where that word
/// is not here yet, by its header alone, which came with it. What of each contract, or why not, or nothing where that was proved
/// of another block; and the codes that were asked for.
pub struct Newest {
    pub of: (u64, [u8; 32]),
    pub said: Option<Said>,
    pub head: Option<Head>,
    pub got: Vec<Option<Result<Proved, Miss>>>,
    pub codes: Given<Vec<u8>>,
}

/// How it is with a block at a far side: it proves its state, it has not the block (yet), or not its state any more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Has {
    It,
    Not,
    NoMore,
}

/// What became of each of the things asked for: it, or why it did not come.
pub type Given<T> = Vec<Result<T, Miss>>;

/// Calls a body carries at the most, where the far side has not said fewer; what it said is held to for so long.
const BODY: usize = 100;
const SAID: Duration = Duration::from_secs(600);
/// How often what one machine behind an address had not is put to it again, where others had it.
const AGAIN: usize = 2;
/// How often in a row one contract's state must be gone, and others' be there, before the node has lost it.
const LOST: u32 = 3;
/// An answer's bytes at the most, whatever was asked.
const MAX: usize = 64 << 20;
/// A trie's node has no more bytes than this (a branch of sixteen hashes: 532), and none that a hash names has fewer; a
/// way down a trie no more nodes.
const NODE: std::ops::RangeInclusive<usize> = 32..=600;
const WAY: usize = 64;
/// Slots asked of one contract in one call (more: another call; nodes take 1,024); and so few that it is not for their number if
/// they are refused.
pub const SLOTS: usize = 400;
const FEW: usize = 50;
/// Slots that one body asks for at the most, of all contracts together: a slot's proof is up to 7 KB as text (in Uniswap's v4 manager on
/// Base), and an answer has its bound ([`MAX`]).
const A_BODY: usize = 4000;
/// Connections to one far side at the most, where it takes fewer calls a body than are asked.
const LINES: usize = 4;

fn word(b: &[u8; 32]) -> String {
    format!("\"0x{}\"", hex(b))
}

/// `{"blockHash":"0x.."}`: a block by its hash alone (EIP-1898), so that no other block at its height can answer.
fn at(hash: &[u8; 32]) -> String {
    format!("{{\"blockHash\":{}}}", word(hash))
}

/// The header a JSON-RPC block says, as the chain writes it (RLP): the fifteen fields every chain has, then those
/// forks added, in order, as far as the block has them.
pub fn header_rlp(b: &Val<'_>) -> Option<Vec<u8>> {
    let (mut items, mut buf) = (Vec::with_capacity(700), Vec::new());
    let mut put = |v: Val<'_>, number: bool| -> Option<()> {
        if number {
            let mut h = v.str()?.strip_prefix(b"0x")?.to_vec();
            if h.len() % 2 == 1 {
                h.insert(0, b'0');
            }
            let s = [&b"0x"[..], &h].concat();
            shard_base::put::unhex(&s, &mut buf).then_some(())?;
            rlp::put_bytes(&buf[buf.iter().take_while(|x| **x == 0).count()..], &mut items);
        } else {
            v.hex(&mut buf).then_some(())?;
            rlp::put_bytes(&buf, &mut items);
        }
        Some(())
    };
    const FIRST: [(&str, bool); 15] = [
        ("parentHash", false),
        ("sha3Uncles", false),
        ("miner", false),
        ("stateRoot", false),
        ("transactionsRoot", false),
        ("receiptsRoot", false),
        ("logsBloom", false),
        ("difficulty", true),
        ("number", true),
        ("gasLimit", true),
        ("gasUsed", true),
        ("timestamp", true),
        ("extraData", false),
        ("mixHash", false),
        ("nonce", false),
    ];
    for (name, number) in FIRST {
        put(b.get(name)?, number)?;
    }
    const LATER: [(&str, bool); 8] = [
        ("baseFeePerGas", true),
        ("withdrawalsRoot", false),
        ("blobGasUsed", true),
        ("excessBlobGas", true),
        ("parentBeaconBlockRoot", false),
        ("requestsHash", false),
        ("blockAccessListHash", false),
        ("slotNumber", true),
    ];
    for (name, number) in LATER {
        match b.get(name).filter(|v| !v.is_null()) {
            Some(v) => put(v, number)?,
            None => break,
        }
    }
    let mut out = Vec::with_capacity(items.len() + 4);
    rlp::put_list(&items, &mut out);
    Some(out)
}

/// The header of the block, if what was said of it hashes to `hash`.
fn header(v: &Val<'_>, hash: &[u8; 32]) -> Result<Head, Miss> {
    if v.is_null() {
        return Err(Miss::NoBlock);
    }
    let raw = header_rlp(v).ok_or(Miss::Broken("a block that does not read".into()))?;
    let block = chain::read(&raw).ok_or(Miss::Broken("a header that does not read".into()))?;
    if block.hash != *hash {
        return Err(Miss::False("a header that is not the block's"));
    }
    Ok(Head { block, raw })
}

/// The header of a block that was not asked for by its hash: one that hashes to the hash it names.
fn own_header(v: &Val<'_>) -> Result<Head, Miss> {
    let mut h = Vec::new();
    let hash: [u8; 32] = v.get("hash").filter(|x| x.hex(&mut h)).and_then(|_| h.try_into().ok()).ok_or(Miss::NoBlock)?;
    header(v, &hash)
}

/// The nodes of one way down a trie. (Some servers say an empty trie's as one byte: that is no node.)
fn nodes(list: Option<Val<'_>>, mut each: impl FnMut(Vec<u8>)) -> Result<(), Miss> {
    let cut = || Miss::Broken("a proof that does not read".into());
    for (i, n) in list.filter(|l| l.is_array()).ok_or_else(cut)?.items().enumerate() {
        if i == WAY || n.0.len() > 2 * NODE.end() + 4 {
            return Err(Miss::False("a proof longer than any"));
        }
        let mut b = Vec::new();
        n.hex(&mut b).then_some(()).ok_or_else(cut)?;
        if NODE.contains(&b.len()) {
            each(b);
        }
    }
    Ok(())
}

/// An `eth_getProof` answer to a question of so many slots, held to the state root: the account it proves, its storage's
/// nodes added to `into`.
fn proof(v: &Val<'_>, address: &[u8; 20], root: &[u8; 32], slots: usize, into: &mut Nodes) -> Result<Account, Miss> {
    let mut way = Vec::new();
    nodes(v.get("accountProof"), |n| way.push(n))?;
    for (i, s) in v.get("storageProof").filter(|l| l.is_array()).ok_or(Miss::Broken("a proof that does not read".into()))?.items().enumerate() {
        if i == slots {
            return Err(Miss::False("more proofs than were asked for"));
        }
        nodes(s.get("proof"), |n| into.add(n))?;
    }
    match shard_trie::proof::get(root, &keccak256(address), &way) {
        Ok(Some(raw)) => Account::read(&raw).ok_or(Miss::False("an account that does not read")),
        Ok(None) => Ok(Account::default()),
        Err(_) => Err(Miss::False("an account's proof that does not lead to the block's state root")),
    }
}

fn bad() -> Miss {
    Miss::Broken("a result that does not read".into())
}

/// The calls it takes to ask for all these slots, `each` in one at the most: whose each is, and which of its slots.
fn parts(asks: &[Ask], each: usize) -> Vec<(usize, Range<usize>)> {
    let of = |(i, a): (usize, &Ask)| (0..a.slots.len().div_ceil(each).max(1)).map(move |k| (i, k * each..a.slots.len().min((k + 1) * each))).collect::<Vec<_>>();
    asks.iter().enumerate().flat_map(of).collect()
}

/// One of them, at the block that `at` says.
fn part_of(asks: &[Ask], (i, some): &(usize, Range<usize>), at: &str) -> (&'static str, String) {
    ("eth_getProof", format!("\"0x{}\",[{}],{at}", hex(&asks[*i].address), asks[*i].slots[some.clone()].iter().map(word).collect::<Vec<_>>().join(",")))
}

/// Codes, as they came.
fn codes_of(came: Vec<Result<String, Miss>>) -> Given<Vec<u8>> {
    let one = |text: Result<String, Miss>| {
        let (text, mut code) = (text?, Vec::new());
        Val::parse(text.as_bytes()).filter(|(v, _)| v.hex(&mut code)).ok_or_else(bad)?;
        Ok(code)
    };
    came.into_iter().map(one).collect()
}

/// The state root that an `eth_getProof` answer leads to, true or not: the hash of the first node on the account's way.
fn root_of(v: &Val<'_>) -> Option<[u8; 32]> {
    let (mut b, first) = (Vec::new(), v.get("accountProof").filter(|l| l.is_array())?.items().next()?);
    (first.0.len() <= 2 * NODE.end() + 4 && first.hex(&mut b)).then(|| keccak256(&b))
}

/// Whether an error says of the thing `what` that it is not available. (Said of a method, it is a plain refusal.)
fn not_available(m: &str, what: &str) -> bool {
    m.contains("not available") && m.contains(what) && !m.contains("method")
}

/// Whether the far side's error says that it does not have the block (each client has its own words).
fn no_block(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    not_available(&m, "block") || ["header not found", "unknown block", "block not found", "no state found", "header for hash not found", "resource not found", "could not find block", "invalid block hash", "hash not found", "block is out of range", "ahead of current block", "not currently canonical"].iter().any(|w| m.contains(w))
}

/// Whether it says that it was asked too often ("25/second request limit reached": the words of mainnet.base.org).
fn less_often(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    // (too many in one body are another thing)
    m.contains("rate limit") || !m.contains("batch") && ["request limit reached", "too many requests"].iter().any(|w| m.contains(w))
}

/// Whether it says that the block is too far back for it: reth proves as many blocks back as it is told to (none, by
/// itself), geth and Nitro forget old states, Erigon prunes. (PublicNode calls every block an archive's that is not one of its
/// last: on Base one that was its newest until just now.)
fn too_old(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    not_available(&m, "state") || ["proof window", "missing trie node", "historical state", "block is too old", "due to pruning", "archive requests"].iter().any(|w| m.contains(w))
}

/// How many calls a body may have, where the refusal of one that had `had` is of that: the number it says ("Batch of more
/// than 3 requests are not allowed"), or half of what it had ("batch too large", "response too large").
fn batch_of(refusal: &str, had: usize) -> Option<usize> {
    let m = refusal.to_ascii_lowercase();
    let large = ["too large", "too big", "too many", "exceed", "limit", "greater than"].iter().any(|w| m.contains(w));
    let said = m.find("batch").and_then(|i| m[i..].split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).filter(|n| (1..had).contains(n)).max());
    said.or((large && (m.contains("batch") || m.contains("response"))).then_some(had / 2))
}

/// The bytes a call's answer may have: a slot's proof is some 10 KB as text, and so is an account's; a code is twice its
/// length; a block here only names its transactions.
fn room((method, params): &(&str, String)) -> usize {
    match *method {
        "eth_getProof" => (64 << 10) + params.len() * 400,
        "eth_getLogs" => 16 << 20,
        // (a slot is some 220 bytes; how many are asked for is said last)
        "debug_storageRangeAt" => (64 << 10) + params.rsplit(',').next().and_then(|n| n.trim().parse().ok()).unwrap_or(0usize).min(1 << 16) * 256,
        _ => 2 << 20,
    }
}

/// The slots that a call asks for proofs of: each is written as 68 bytes and a comma.
fn slots_in((method, params): &(&str, String)) -> usize {
    if *method == "eth_getProof" { params.len() / 69 } else { 0 }
}

/// These calls cut into bodies: none has more than `most`, nor asks for more slots than its answer has room for.
fn cut<'a, 'b>(calls: &'a [(&'b str, String)], most: usize) -> Vec<&'a [(&'b str, String)]> {
    let (mut out, mut from, mut slots) = (Vec::new(), 0, 0);
    for (i, c) in calls.iter().enumerate() {
        let more = slots_in(c);
        if i > from && (i - from == most || slots + more > A_BODY) {
            out.push(&calls[from..i]);
            (from, slots) = (i, 0);
        }
        slots += more;
    }
    out.extend((from < calls.len()).then(|| &calls[from..]));
    out
}

/// One request: its calls' answers, in their order.
fn body(line: &mut Kept, calls: &[(&str, String)], until: Instant) -> Result<Vec<Result<String, Miss>>, Miss> {
    let one = |i: usize, (m, p): &(&str, String)| format!("{{\"jsonrpc\":\"2.0\",\"id\":{i},\"method\":\"{m}\",\"params\":[{p}]}}");
    let text = match calls {
        [c] => one(0, c),
        _ => format!("[{}]", calls.iter().enumerate().map(|(i, c)| one(i, c)).collect::<Vec<_>>().join(",")),
    };
    let a = line.post(&text, until.saturating_duration_since(Instant::now()), calls.iter().map(room).sum::<usize>().min(MAX)).map_err(|e| match e {
        e if e.ends_with(crate::web::SILENT) => Miss::Silent,
        e if e.ends_with(crate::web::HALF) => Miss::Slow,
        // (whoever tells of it says whose answer it was)
        e => Miss::Broken(e.strip_prefix(&format!("{}: ", crate::web::shown(line.addr()))).map_or(e.clone(), str::to_string)),
    })?;
    if a.status == 429 {
        return Err(Miss::Slower);
    }
    let short = || crate::web::words(line.addr(), &a.body, 160);
    let (v, _) = Val::parse(a.body.as_bytes()).ok_or_else(|| Miss::Broken(format!("HTTP {}: {}", a.status, short())))?;
    let mut out: Vec<Result<String, Miss>> = calls.iter().map(|_| Err(Miss::Broken("not answered".into()))).collect();
    let mut slower = false;
    let mut take = |x: Val<'_>, only: bool| {
        let text = |v: Val<'_>| String::from_utf8_lossy(v.0).into_owned();
        let got = match (x.get("error").filter(|e| !e.is_null()), x.get("result")) {
            (Some(e), _) => {
                let message = e.get("message").map(text).unwrap_or_else(|| text(e));
                if matches!(e.get("code").map(text).as_deref(), Some("429" | "-32005" | "-32029")) || less_often(&message) {
                    slower = true;
                    Err(Miss::Slower)
                } else if too_old(&message) {
                    Err(Miss::TooOld)
                } else if no_block(&message) {
                    Err(Miss::NoBlock)
                } else {
                    Err(Miss::Refused(crate::web::words(line.addr(), message.trim_matches('"'), 200)))
                }
            }
            (None, Some(r)) => Ok(text(r)),
            (None, None) => return,
        };
        // (a body refused as a whole may be answered by one object that names no call)
        match x.get("id").and_then(|i| i.u64()).map(|i| i as usize).filter(|i| *i < out.len()) {
            Some(i) => out[i] = got,
            None if only && (got.is_err() || out.len() == 1) => out.iter_mut().for_each(|o| *o = got.clone()),
            None => {}
        }
    };
    if v.is_array() {
        v.items().for_each(|x| take(x, false));
    } else {
        take(v, true);
    }
    if slower {
        return Err(Miss::Slower);
    }
    Ok(out)
}

impl Far {
    pub fn new(addr: &str) -> Result<Far, String> {
        Ok(Far { lines: vec![Kept::new(addr)?], bodies: 0, calls: 0, slower: 0, batch: BODY, said: Instant::now(), slots: SLOTS, fewer: Instant::now(), lost: HashMap::new(), but: BTreeSet::new(), latest: (0, 0) })
    }

    pub fn addr(&self) -> &str {
        self.lines[0].addr()
    }

    pub fn received(&self) -> u64 {
        self.lines.iter().map(|l| l.received).sum()
    }

    /// The bytes of the texts that these were: as many, or more where they were packed.
    pub fn text(&self) -> u64 {
        self.lines.iter().map(|l| l.text).sum()
    }

    /// Several calls in as few bodies as it takes: their answers, in the calls' order -- each the result as written, or
    /// why there is none; all within `wait`. Calls the far side leaves out are broken, and so are those of a body that came to
    /// nothing while another was answered; one that says "too often" of any says it of all.
    pub fn ask(&mut self, calls: &[(&str, String)], wait: Duration) -> Result<Vec<Result<String, Miss>>, Miss> {
        let until = Instant::now() + wait;
        if self.batch < BODY && self.said.elapsed() > SAID {
            self.batch = BODY;
        }
        loop {
            let had = self.batch.min(calls.len());
            let got = self.bodies(calls, until);
            let few = |m: &Miss| match m {
                Miss::Refused(m) => batch_of(m, had),
                // (one that takes no batches at all says no more than "bad request")
                Miss::Broken(m) if m.starts_with("HTTP 400") || m.starts_with("HTTP 413") => Some(had / 2),
                _ => None,
            };
            let fewer = match &got {
                Ok(all) => all.iter().filter_map(|r| r.as_ref().err()).find_map(few),
                Err(m) => few(m),
            };
            match fewer.filter(|n| *n > 0 && *n < had) {
                Some(n) => (self.batch, self.said) = (n, Instant::now()),
                None => return got,
            }
        }
    }

    fn bodies(&mut self, calls: &[(&str, String)], until: Instant) -> Result<Vec<Result<String, Miss>>, Miss> {
        let bodies = cut(calls, self.batch);
        if bodies.len() <= 1 {
            return self.count(calls.len(), 1, |lines| body(&mut lines[0], calls, until));
        }
        // several: each on a connection of its own, at the same time
        let (each, all) = (bodies.len().div_ceil(LINES), until.saturating_duration_since(Instant::now()));
        self.count(calls.len(), bodies.len(), |lines| {
            std::thread::scope(|s| {
                let runs: Vec<_> = bodies
                    .chunks(each)
                    .zip(lines)
                    .map(|(some, line)| {
                        let mut put = move |c: &&[(&str, String)]| {
                            let left = until.saturating_duration_since(Instant::now());
                            body(line, c, until).map_err(|m| m.having(left, all))
                        };
                        s.spawn(move || some.iter().map(&mut put).collect::<Vec<_>>())
                    })
                    .collect();
                let broke = |some: &[&[(&str, String)]]| some.iter().map(|_| Err(Miss::Broken("a call that broke".into()))).collect();
                let all: Vec<Result<Vec<_>, Miss>> = runs.into_iter().zip(bodies.chunks(each)).flat_map(|(r, some)| r.join().unwrap_or_else(|_| broke(some))).collect();
                match all.iter().find_map(|r| r.as_ref().err().filter(|m| **m == Miss::Slower)).or(all[0].as_ref().err()) {
                    Some(m) if *m == Miss::Slower || all.iter().all(|r| r.is_err()) => Err(m.clone()),
                    _ => Ok(bodies.iter().zip(all).flat_map(|(b, r)| r.unwrap_or_else(|m| b.iter().map(|_| Err(m.clone())).collect())).collect()),
                }
            })
        })
    }

    /// Runs `f` on the connections `bodies` need, and counts.
    fn count<T>(&mut self, calls: usize, bodies: usize, f: impl FnOnce(&mut [Kept]) -> Result<T, Miss>) -> Result<T, Miss> {
        (self.bodies, self.calls) = (self.bodies + bodies as u64, self.calls + calls as u64);
        while self.lines.len() < bodies.min(LINES) {
            let more = Kept::new(self.lines[0].addr()).map_err(Miss::Broken)?;
            self.lines.push(more);
        }
        let got = f(&mut self.lines);
        self.slower += matches!(got, Err(Miss::Slower)) as u64;
        got
    }

    pub fn one(&mut self, method: &str, params: String, wait: Duration) -> Result<String, Miss> {
        self.ask(&[(method, params)], wait)?.pop().unwrap_or(Err(Miss::Broken("not answered".into())))
    }

    /// `calls` about one block. Behind an address may be several machines, each of which is given some of the calls: what one was
    /// asked that has not the block, or no more its state, is put again if others had it (for half of them at the least), while
    /// there is time. (arb1.arbitrum.io says null for the header of a block and proves everything at it in the same answer.)
    ///
    /// Where the state of one contract is gone and that of others is given, the next block came while they were being looked for;
    /// but if it is the same contract each time the node has lost it (its database is damaged), and that is of this contract. So it
    /// is with one that it says to have no such block for.
    fn whole(&mut self, calls: &[(&str, String)], wait: Duration) -> Result<Vec<Result<String, Miss>>, Miss> {
        self.but.clear();
        let t = Instant::now();
        let mut got = self.ask(calls, wait)?;
        let long = t.elapsed();
        let all = 0..calls.len();
        let (proof, header) = (|i: &usize| calls[*i].0 == "eth_getProof", |i: &usize| calls[*i].0 == "eth_getBlockByHash");
        // (the contract that a call is about is the first of its words)
        let whose = |i: usize| calls[i].1.get(..44).unwrap_or_default();
        let proofs = all.clone().filter(proof).count();
        for k in 0..AGAIN {
            let known = |i: &usize| self.lost.get(whose(*i)).is_some_and(|n| *n >= LOST);
            let lacks = |i: &usize| match &got[*i] {
                Ok(text) => text == "null" && header(i),
                Err(Miss::TooOld) => k == 0 && !known(i),
                Err(m) => *m == Miss::NoBlock && !known(i),
            };
            let again: Vec<usize> = all.clone().filter(lacks).collect();
            let has = all.clone().filter(|i| proof(i) && got[*i].is_ok()).count();
            let left = (t + wait).saturating_duration_since(Instant::now());
            if again.is_empty() || has == 0 || 2 * has < proofs || left < long * 3 / 2 {
                break;
            }
            let some: Vec<_> = again.iter().map(|i| calls[*i].clone()).collect();
            match self.ask(&some, left) {
                Ok(more) => again.into_iter().zip(more).for_each(|(i, r)| got[i] = r),
                Err(Miss::Slower) => return Err(Miss::Slower),
                // (it is as it was)
                Err(_) => {}
            }
        }
        let of_block = |r: &Result<String, Miss>| matches!(r, Err(Miss::TooOld | Miss::NoBlock));
        let gone: BTreeSet<&str> = all.clone().filter(|i| !header(i) && of_block(&got[*i])).map(whose).collect();
        let others: Vec<usize> = all.clone().filter(|i| !header(i) && !gone.contains(whose(*i))).collect();
        for i in others.iter().filter(|i| got[**i].is_ok()) {
            self.lost.remove(whose(*i));
        }
        if !gone.is_empty() && others.iter().any(|i| proof(i) && got[*i].is_ok()) {
            self.but = gone.iter().filter_map(|a| crate::hex::unhex(a.trim_matches('"'))).collect();
            for a in &gone {
                self.loses(a);
            }
            for i in all.filter(|i| !header(i)) {
                // (looked up, never indexed: what was counted may just have been cleared, and its name comes from outside)
                if let Some(m) = got[i].as_ref().err().filter(|_| of_block(&got[i]) && self.lost.get(whose(i)).is_some_and(|n| *n >= LOST)) {
                    got[i] = Err(Miss::Refused(m.to_string()));
                }
            }
        }
        Ok(got)
    }

    /// Once more the state of this contract was not there, and others' was: how often in a row. Said again and again it is no
    /// matter of the block: the node has lost it.
    fn loses(&mut self, whose: &str) -> u32 {
        if self.lost.len() > 1000 {
            self.lost.clear();
        }
        let n = self.lost.entry(whose.to_string()).or_default();
        *n += 1;
        *n
    }

    /// The contracts of `asks` as they are after the block `hash`, each proved, or why not. The block's header is asked for
    /// in the same breath where it is not known (`head`), and everything is held to it. So are the codes of `codes`, given
    /// back as they came: a code is held to its account's hash by whoever has the account. (That it has not the block, or not
    /// its state, or is asked too often is said of all.)
    pub fn prove(&mut self, hash: &[u8; 32], head: Option<&Head>, asks: &[Ask], codes: &[[u8; 20]], wait: Duration) -> Result<(Head, Given<Proved>, Given<Vec<u8>>), Miss> {
        let (t, batch, was) = (Instant::now(), self.batch, self.slots);
        if self.slots < SLOTS && self.fewer.elapsed() > SAID {
            self.slots = SLOTS;
        }
        let whose = parts(asks, self.slots);
        let of = |x: &(usize, Range<usize>)| part_of(asks, x, &at(hash));
        let mut calls: Vec<(&str, String)> = Vec::new();
        if head.is_none() {
            calls.push(("eth_getBlockByHash", format!("{},false", word(hash))));
        }
        calls.extend(whose.iter().map(of));
        calls.extend(codes.iter().map(|a| ("eth_getCode", format!("\"0x{}\",{}", hex(a), at(hash)))));
        if calls.is_empty() {
            return Ok((head.unwrap().clone(), Vec::new(), Vec::new()));
        }
        let mut got = self.whole(&calls, wait)?.into_iter();
        let said = if head.is_none() { got.next() } else { None };
        let mut came: Vec<(usize, Range<usize>, Result<String, Miss>)> = whose.into_iter().map(|(i, some)| (i, some, got.next().unwrap())).collect();
        let codes: Vec<_> = got.collect();
        // what is refused for many slots at once may be given for fewer
        loop {
            let (large, rest): (Vec<_>, Vec<_>) = came.into_iter().partition(|(_, some, r)| some.len() > FEW && matches!(r, Err(Miss::Refused(_))));
            came = rest;
            let left = (t + wait).saturating_duration_since(Instant::now());
            let Some(most) = large.iter().map(|x| x.1.len()).max().filter(|_| left > t.elapsed() / 2) else {
                came.extend(large);
                break;
            };
            (self.slots, self.batch, self.fewer) = (most.div_ceil(2), batch, Instant::now());
            let half = self.slots;
            let some: Vec<(usize, Range<usize>)> = large.into_iter().flat_map(|(i, r, _)| r.clone().step_by(half).map(move |a| (i, a..r.end.min(a + half)))).collect();
            let got = match self.whole(&some.iter().map(of).collect::<Vec<_>>(), left) {
                Err(Miss::Slower) => return Err(Miss::Slower),
                got => got,
            };
            let mut each = got.map_or_else(|m| vec![Err(m); some.len()], |got| got).into_iter();
            came.extend(some.into_iter().map(|(i, r)| (i, r, each.next().unwrap())));
        }
        // (it was not for their number)
        if came.iter().any(|(i, _, r)| asks[*i].slots.len() > FEW && matches!(r, Err(Miss::Refused(_)))) {
            self.slots = was;
        }
        // (what is about the far side goes before what is about one contract)
        let all = said.iter().chain(came.iter().map(|x| &x.2)).chain(&codes);
        if let Some(m) = all.filter_map(|r| r.as_ref().err()).find(|m| matches!(m, Miss::NoBlock | Miss::TooOld | Miss::Slower)) {
            return Err(m.clone());
        }
        let known = head.is_some();
        let head = match head {
            Some(h) => h.clone(),
            None => {
                let text = said.unwrap()?;
                header(&Val::parse(text.as_bytes()).ok_or_else(bad)?.0, hash)?
            }
        };
        let mut out: Given<Proved> = asks.iter().map(|_| Ok(Proved { account: Account::default(), nodes: Nodes::default() })).collect();
        for (i, slots, text) in came {
            let Ok(p) = &mut out[i] else { continue };
            let one = text.and_then(|text| match Val::parse(text.as_bytes()).ok_or_else(bad)?.0 {
                v if v.is_null() => Err(Miss::NoBlock),
                v => proof(&v, &asks[i].address, &head.block.state_root, slots.len(), &mut p.nodes),
            });
            match one {
                Ok(a) => p.account = a,
                Err(m) => out[i] = Err(m),
            }
        }
        // (nothing for each of them, and no header came: it has not the block. Nothing for one beside others is of that one)
        if known && !out.is_empty() && out.iter().all(|p| matches!(p, Err(Miss::NoBlock))) {
            return Err(Miss::NoBlock);
        }
        for p in out.iter_mut().filter(|p| matches!(p, Err(Miss::NoBlock))) {
            *p = Err(Miss::Refused("null for its proof".into()));
        }
        Ok((head, out, codes_of(codes)))
    }

    /// The same as [`Far::prove`], of whichever block is its newest. All is asked in one breath, and the header with it; but its
    /// newest block may be one for the first of these calls and the next one for the last. So each proof is taken for what it
    /// leads to, and of the blocks these are the newest is the one. What was proved of another is to be asked for again, by that
    /// block's hash: it has just come, and is the newest for a moment yet.
    ///
    /// Which blocks there are says `which`. Where it knows nothing yet of the last of these, and that is the block whose header
    /// came with them, it is gone by that header: whoever asks sees to it that the word comes, before anything is made of this.
    /// (Were it waited for now, the next block would be there by the time that the rest is asked for.)
    pub fn newest(&mut self, asks: &[Ask], codes: &[[u8; 20]], wait: Duration, which: Which) -> Result<Newest, Miss> {
        self.but.clear();
        let (until, batch) = (Instant::now() + wait, self.batch);
        if self.slots < SLOTS && self.fewer.elapsed() > SAID {
            self.slots = SLOTS;
        }
        let (whose, latest) = (parts(asks, self.slots), "\"latest\"");
        let mut calls: Vec<(&str, String)> = whose.iter().map(|x| part_of(asks, x, latest)).collect();
        calls.extend(codes.iter().map(|a| ("eth_getCode", format!("\"0x{}\",{latest}", hex(a)))));
        // (the header last: a block that comes meanwhile is the newest from then on)
        calls.push(("eth_getBlockByNumber", format!("{latest},false")));
        let mut got = self.ask(&calls, wait)?;
        let (head, codes) = (got.pop().unwrap(), got.split_off(whose.len()));
        // (one that said "less often" to some of it is not asked for that again at once)
        if got.contains(&Err(Miss::Slower)) {
            return Err(Miss::Slower);
        }
        // (what is refused for many slots at once may be given for fewer)
        if let Some(most) = whose.iter().zip(&got).filter(|((_, some), r)| some.len() > FEW && matches!(r, Err(Miss::Refused(_)))).map(|x| x.0 .1.len()).max() {
            (self.slots, self.batch, self.fewer) = (most.div_ceil(2), batch, Instant::now());
        }
        let read = |r: &Result<String, Miss>| match Val::parse(r.as_ref().map_err(Miss::clone)?.as_bytes()).ok_or_else(bad)?.0 {
            v if v.is_null() => Err(Miss::NoBlock),
            v => root_of(&v).ok_or_else(bad),
        };
        let leads: Vec<Result<[u8; 32], Miss>> = got.iter().map(read).collect();
        let mut roots: Vec<[u8; 32]> = Vec::new();
        leads.iter().flatten().for_each(|r| if !roots.contains(r) { roots.push(*r) });
        if let Some(m) = leads.iter().find_map(|r| r.as_ref().err()).filter(|_| roots.is_empty()) {
            return Err(m.clone());
        }
        self.latest = (self.latest.0 + 1, self.latest.1 + (roots.len() == 1) as u64);
        let own = head.ok().and_then(|text| own_header(&Val::parse(text.as_bytes())?.0).ok());
        let number = own.as_ref().map(|h| h.block.number);
        let (mut said, mut unheard) = which(&roots, number, Instant::now());
        let own = own.filter(|h| roots.contains(&h.block.state_root));
        let ahead = unheard && own.as_ref().is_some_and(|h| said.as_ref().is_none_or(|s| s.hash != h.block.hash));
        if ahead {
            said = None;
        } else if unheard {
            (said, unheard) = which(&roots, number, until);
        }
        let (of, root) = match (&said, &own) {
            (Some(s), _) => ((s.number, s.hash), s.state_root.ok_or(Miss::NoBlock)?),
            (None, Some(h)) if ahead => ((h.block.number, h.block.hash), h.block.state_root),
            // (none that is wanted: its newest is one that was had already, or none that anybody told of)
            _ => return Err(if unheard { Miss::Unheard } else { Miss::NoBlock }),
        };
        let mut out: Vec<Option<Result<Proved, Miss>>> = asks.iter().map(|_| Some(Ok(Proved { account: Account::default(), nodes: Nodes::default() }))).collect();
        for ((i, some), (leads, text)) in whose.into_iter().zip(leads.into_iter().zip(got)) {
            let a = &asks[i].address;
            match leads {
                Ok(r) if r == root => {
                    self.lost.remove(&format!("\"0x{}\"", hex(a)));
                    let Some(Ok(p)) = &mut out[i] else { continue };
                    let text = text.unwrap_or_default();
                    match proof(&Val::parse(text.as_bytes()).ok_or_else(bad)?.0, a, &root, some.len(), &mut p.nodes) {
                        Ok(account) => p.account = account,
                        Err(m) => out[i] = Some(Err(m)),
                    }
                }
                // (of another block; or it was too much in one call)
                Ok(_) => out[i] = None,
                Err(Miss::Refused(_)) if some.len() > FEW => out[i] = None,
                // (the next block came while it was being looked for: that may happen to the same one some times in a row, by chance.
                // But if it goes on that one is lost: see `whole`)
                Err(m @ (Miss::NoBlock | Miss::TooOld)) => out[i] = (self.loses(&format!("\"0x{}\"", hex(a))) >= 2 * LOST).then(|| Err(Miss::Refused(m.to_string()))),
                Err(m) => out[i] = out[i].take().map(|_| Err(m)),
            }
        }
        // (another block's header is of no use: this one's is asked for by its hash)
        Ok(Newest { of, said, head: own.filter(|h| h.block.hash == of.1), got: out, codes: codes_of(codes) })
    }

    /// Of which of these blocks (the oldest first) it proves the state, by the smallest question of that kind: an account that
    /// nobody has, and no slots. (How many transactions a block has is a smaller one, but many have a block some time before its
    /// state, or say the one from another machine than the other: then each look would say that it can be asked sooner, and each
    /// view that it can not.) What one says of some blocks that is neither yes nor no is no, if it proves another; but of one between
    /// two that it proves it says nothing: that call failed.
    pub fn have(&mut self, hashes: &[[u8; 32]], wait: Duration) -> Result<Vec<Has>, Miss> {
        let calls: Vec<_> = hashes.iter().map(|h| ("eth_getProof", format!("\"0x{}\",[],{}", "00".repeat(20), at(h)))).collect();
        let got = self.ask(&calls, wait)?;
        let is = |r: &Result<String, Miss>| r.as_ref().is_ok_and(|text| text != "null");
        let (first, last) = (got.iter().position(is), got.iter().rposition(is).unwrap_or(0));
        got.iter().enumerate().map(|(i, r)| match (r, first) {
            (Ok(_), _) if is(r) => Ok(Has::It),
            (Ok(_) | Err(Miss::NoBlock), _) => Ok(Has::Not),
            (Err(Miss::TooOld), _) => Ok(Has::NoMore),
            (Err(_), Some(f)) if i < f => Ok(Has::NoMore),
            (Err(_), Some(_)) => Ok(if i > last { Has::Not } else { Has::It }),
            (Err(m), None) => Err(m.clone()),
        }).collect()
    }

    /// The next question goes over a new connection, and to another address where the name has one: of several machines behind it
    /// one may be ill, and a connection that is kept leads to the same one each time.
    pub fn anew(&mut self) {
        self.lines.iter_mut().for_each(Kept::anew);
    }

    /// The block it calls its latest: a header that hashes to the hash it names -- its word alone that this is the
    /// chain's.
    pub fn latest(&mut self, wait: Duration) -> Result<Head, Miss> {
        self.named("\"latest\"".into(), wait)
    }

    /// The block it has at a height: by its word alone as well.
    pub fn at_height(&mut self, number: u64, wait: Duration) -> Result<Head, Miss> {
        let head = self.named(format!("\"0x{number:x}\""), wait)?;
        if head.block.number == number { Ok(head) } else { Err(Miss::False("a block of another height than was asked for")) }
    }

    /// A contract's slots after a block of some time ago. It is named by its number: there are those who prove it so, and say
    /// nothing at all where they are given its hash (mainnet.base.org on 2026-12-24). What comes is held to its header.
    pub fn long_ago(&mut self, head: &Head, ask: &Ask, wait: Duration) -> Result<Proved, Miss> {
        let (method, params) = part_of(std::slice::from_ref(ask), &(0, 0..ask.slots.len()), &format!("\"0x{:x}\"", head.block.number));
        let (text, mut nodes) = (self.one(method, params, wait)?, Nodes::default());
        match Val::parse(text.as_bytes()).ok_or_else(bad)?.0 {
            v if v.is_null() => Err(Miss::NoBlock),
            v => Ok(Proved { account: proof(&v, &ask.address, &head.block.state_root, ask.slots.len(), &mut nodes)?, nodes }),
        }
    }

    fn named(&mut self, which: String, wait: Duration) -> Result<Head, Miss> {
        let text = self.one("eth_getBlockByNumber", format!("{which},false"), wait)?;
        own_header(&Val::parse(text.as_bytes()).ok_or_else(bad)?.0)
    }
}

#[cfg(test)]
pub mod testing {
    //! A far side made of a trie of our own: it answers as a node does, and lies when told to.

    use super::*;
    use shard_state::contract::slot_rlp;
    use shard_trie::Trie;
    use std::collections::{BTreeMap, VecDeque};
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    #[derive(Default, Clone)]
    pub struct World {
        pub contracts: BTreeMap<[u8; 20], (Account, BTreeMap<[u8; 32], [u8; 32]>, Vec<u8>)>,
        /// The excess of blobs its headers say, if they say one; and their extra data (hex).
        pub excess: Option<u64>,
        pub extra: &'static str,
        /// The receipts of its newest block, as they travel: its header has their root, and the bloom of their logs.
        pub receipts: Vec<u8>,
    }

    impl World {
        pub fn storage(&self, a: &[u8; 20]) -> Trie {
            let mut t = Trie::new();
            for (k, v) in self.contracts.get(a).map(|c| &c.1).into_iter().flatten().filter(|(_, v)| **v != [0; 32]) {
                t.insert(&keccak256(k), &slot_rlp(&v[v.iter().take_while(|b| **b == 0).count()..]));
            }
            t
        }

        pub fn state(&self) -> Trie {
            let mut t = Trie::new();
            for (a, (acct, _, code)) in &self.contracts {
                let mut acct = acct.clone();
                acct.storage_root = self.storage(a).root();
                acct.code_hash = keccak256(code);
                t.insert(&keccak256(a), &acct.rlp());
            }
            t
        }

        fn block(&self, number: u64, parent: [u8; 32]) -> (String, [u8; 32]) {
            let z = |n: usize| format!("\"0x{}\"", "00".repeat(n));
            let (root, bloom) = if self.receipts.is_empty() { (z(32), z(256)) } else { crate::receipts::testing::sums(&self.receipts).map(|(r, b)| (word(&r), format!("\"0x{}\"", hex(&b)))).unwrap() };
            let later = self.excess.map_or("\"withdrawalsRoot\":null".to_string(), |x| format!("\"withdrawalsRoot\":{0},\"blobGasUsed\":\"0x0\",\"excessBlobGas\":\"0x{x:x}\",\"parentBeaconBlockRoot\":{0}", z(32)));
            let j = format!(
                "{{\"number\":\"0x{number:x}\",\"parentHash\":{},\"sha3Uncles\":{},\"miner\":{},\"stateRoot\":{},\"transactionsRoot\":{},\"receiptsRoot\":{root},\"logsBloom\":{bloom},\"difficulty\":\"0x1\",\"gasLimit\":\"0x4000000000000\",\"gasUsed\":\"0x5208\",\"timestamp\":\"0x{:x}\",\"extraData\":\"0x{}\",\"mixHash\":{},\"nonce\":\"0x0000000000000001\",\"baseFeePerGas\":\"0x1312d00\",{later}",
                word(&parent), z(32), z(20), word(&self.state().root()), z(32), 1_797_000_000 + number, self.extra, z(32)
            );
            let hash = keccak256(&header_rlp(&Val::parse(format!("{j}}}").as_bytes()).unwrap().0).unwrap());
            (format!("{j},\"hash\":{}}}", word(&hash)), hash)
        }
    }

    /// The chain the far side has: its blocks, the newest last, and what it does to its answers.
    #[derive(Default)]
    pub struct Chain {
        pub blocks: Vec<(u64, [u8; 32], World, String)>,
        /// Applied to every answer's text before it is sent.
        pub twist: Option<fn(String) -> String>,
        pub asked: Vec<String>,
        pub too_often: bool,
        /// Calls it takes in one body (0: any number); and those it answers with "less often" if there are more.
        pub most: usize,
        pub busy: usize,
        /// How long it says nothing before it says that; and for how long it stops in the middle of an answer.
        pub holds: Duration,
        pub halts: Duration,
        /// Calls a second it bears (0: any number), what is left of them, and when that was counted. Where time is `still` none
        /// come back: so many calls and no more, however slow the machine is that the test runs on.
        pub bears: f64,
        pub left: Option<(f64, Instant)>,
        pub still: bool,
        /// Slots it proves in one call at the most (0: any number).
        pub slots: usize,
        /// It packs its answers (gzip).
        pub packs: bool,
        /// Which of the next calls (0: the first) are answered by a machine that has not the newest block yet.
        pub blind: Vec<usize>,
        /// The status it gives a body that names something, if it does: (what, the status).
        pub no: Option<(&'static str, &'static str)>,
        /// It proves the state of its newest block and of no other.
        pub newest_only: bool,
        /// The blocks to come: each after so many calls more, be it in the middle of a body.
        pub next: VecDeque<(usize, World)>,
        /// One contract that it refuses to prove, or (true) whose code it says wrong (all that begin so, if the rest of it is
        /// nothing); and how often it refuses (0: always).
        pub bad: Option<([u8; 20], bool)>,
        pub times: u32,
        /// One contract whose state it lost.
        pub lost: Option<[u8; 20]>,
        /// Events: the block, whose, what they are found by, what they say. Of so many blocks it tells them in one question (0: of
        /// any number), and of none before this one.
        pub logs: Vec<(u64, [u8; 20], Vec<[u8; 32]>, Vec<u8>)>,
        pub span: u64,
        pub since: u64,
        /// It gives a contract's slots one after the other (`debug_storageRangeAt`), each page changed so before it is sent: the slot's
        /// key, its number, its value. (None: it does not know the method.)
        pub ranges: Option<fn(&mut Vec<Leaf>)>,
    }

    /// A slot as a page has it: its key, its number, its value.
    pub type Leaf = ([u8; 32], [u8; 32], [u8; 32]);

    impl Chain {
        pub fn add(&mut self, w: World) -> [u8; 32] {
            let (n, parent) = self.blocks.last().map_or((100, [0; 32]), |b| (b.0 + 1, b.1));
            let (json, hash) = w.block(n, parent);
            self.blocks.push((n, hash, w, json));
            hash
        }

        /// Its blocks as their maker says them, if that one signs the state after each.
        pub fn said(&self) -> Vec<Said> {
            let root = |json: &str| json.find("stateRoot").and_then(|i| crate::hex::unhex(&json[i + 12..i + 78]));
            let one = |(number, hash, _, json): &(u64, [u8; 32], World, String)| Said { number: *number, hash: *hash, parent: None, state_root: root(json), header: None, time: 0, l1_block: 0, heard: shard_base::now_ns(), txs: Vec::new() };
            self.blocks.iter().map(one).collect()
        }

        /// The last of them as one says it who signs all of its header.
        pub fn signed(&self) -> Said {
            let raw = header_rlp(&Val::parse(self.blocks.last().unwrap().3.as_bytes()).unwrap().0).unwrap();
            let b = crate::chain::read(&raw).unwrap();
            Said { parent: Some(b.parent), time: b.time, header: Some(Arc::new(raw)), ..self.said().pop().unwrap() }
        }

        fn answer(&self, method: &str, params: &str) -> String {
            let all = format!("[{params}]");
            let list: Vec<&str> = crate::rpc::elements(&all);
            let find = |s: &str| if s == "\"latest\"" { self.blocks.last() } else { self.blocks.iter().find(|b| s.contains(&hex(&b.1)) || s == format!("\"0x{:x}\"", b.0)) };
            let addr = |s: &str| -> [u8; 20] { crate::hex::unhex(s.trim_matches('"')).unwrap() };
            let bad = |a: &[u8; 20], lies: bool| self.bad.is_some_and(|b| b.1 == lies && (b.0 == *a || b.0[1..] == [0; 19] && b.0[0] == a[0]));
            let lines = |p: Vec<Vec<u8>>| p.iter().map(|n| format!("\"0x{}\"", hex(n))).collect::<Vec<_>>().join(",");
            match method {
                "eth_getBlockByHash" => find(list[0]).map_or("\"result\":null".into(), |b| format!("\"result\":{}", b.3)),
                "eth_getBlockByNumber" if list[0] == "\"latest\"" => format!("\"result\":{}", self.blocks.last().unwrap().3),
                "eth_getBlockByNumber" => self.blocks.iter().find(|b| list[0] == format!("\"0x{:x}\"", b.0)).map_or("\"result\":null".into(), |b| format!("\"result\":{}", b.3)),
                "eth_getCode" => match find(list[1]) {
                    None => "\"error\":{\"code\":-32000,\"message\":\"header for hash not found\"}".into(),
                    Some(_) if bad(&addr(list[0]), true) => "\"result\":\"0xff00ff\"".into(),
                    Some(b) => format!("\"result\":\"0x{}\"", hex(&b.2.contracts.get(&addr(list[0])).map(|c| c.2.clone()).unwrap_or_default())),
                },
                "eth_getProof" if bad(&addr(list[0]), false) => "\"error\":{\"code\":-32000,\"message\":\"not this one\"}".into(),
                "eth_getProof" if self.slots > 0 && crate::rpc::elements(list[1]).len() > self.slots => "\"error\":{\"code\":-32602,\"message\":\"too many keys\"}".into(),
                "eth_getProof" if self.lost == Some(addr(list[0])) => "\"error\":{\"code\":-32000,\"message\":\"missing trie node 5c1f (path )\"}".into(),
                "eth_getProof" => match find(list[2]) {
                    None => "\"error\":{\"code\":-32000,\"message\":\"header for hash not found\"}".into(),
                    Some(b) if self.newest_only && b.0 != self.blocks.last().unwrap().0 => "\"error\":{\"code\":-32000,\"message\":\"distance to target block exceeds maximum proof window\"}".into(),
                    Some(b) => {
                        let a = addr(list[0]);
                        let mut st = b.2.storage(&a);
                        let slots: Vec<String> = crate::rpc::elements(list[1])
                            .iter()
                            .map(|k| format!("{{\"key\":{k},\"value\":\"0x0\",\"proof\":[{}]}}", lines(st.prove(&keccak256(&crate::hex::unhex::<32>(k.trim_matches('"')).unwrap())))))
                            .collect();
                        format!("\"result\":{{\"accountProof\":[{}],\"storageProof\":[{}]}}", lines(b.2.state().prove(&keccak256(&a))), slots.join(","))
                    }
                },
                "eth_getLogs" if list[0].contains("fromBlock") => {
                    let of = |k: &str| crate::rpc::member(list[0], k).unwrap();
                    let n = |k: &str| u64::from_str_radix(of(k).trim_matches('"').strip_prefix("0x").unwrap(), 16).unwrap();
                    let (from, to, whose, by) = (n("fromBlock"), n("toBlock"), addr(of("address")), crate::rpc::elements(of("topics")));
                    if self.span > 0 && to - from >= self.span {
                        return "\"error\":{\"code\":-32602,\"message\":\"range exceeds the limit\"}".into();
                    }
                    if from < self.since {
                        return "\"error\":{\"code\":-32602,\"message\":\"Archive requests require a personal token\"}".into();
                    }
                    let found = |l: &&(u64, [u8; 20], Vec<[u8; 32]>, Vec<u8>)| (from..=to).contains(&l.0) && l.1 == whose && by.iter().zip(&l.2).all(|(t, is)| *t == "null" || *t == word(is));
                    let one = |l: &(u64, [u8; 20], Vec<[u8; 32]>, Vec<u8>)| format!("{{\"address\":\"0x{}\",\"blockNumber\":\"0x{:x}\",\"topics\":[{}],\"data\":\"0x{}\"}}", hex(&l.1), l.0, l.2.iter().map(word).collect::<Vec<_>>().join(","), hex(&l.3));
                    format!("\"result\":[{}]", self.logs.iter().filter(found).map(one).collect::<Vec<_>>().join(","))
                }
                "debug_storageRangeAt" if self.ranges.is_some() => {
                    // (before a block's first transaction: what the block before it left)
                    let Some(i) = self.blocks.iter().position(|b| list[0].contains(&hex(&b.1))).filter(|i| *i > 0) else {
                        return "\"error\":{\"code\":-32000,\"message\":\"block not found\"}".into();
                    };
                    if self.newest_only && i + 1 != self.blocks.len() {
                        return "\"error\":{\"code\":27,\"message\":\"Unknown state. First available state is 1\"}".into();
                    }
                    let (from, most): ([u8; 32], usize) = (crate::hex::unhex(list[3].trim_matches('"')).unwrap_or_default(), list[4].parse().unwrap());
                    let mut all: Vec<Leaf> = self.blocks[i - 1].2.contracts.get(&addr(list[2])).map(|c| &c.1).into_iter().flatten().filter(|(_, v)| **v != [0; 32]).map(|(k, v)| (keccak256(k), *k, *v)).collect();
                    all.sort();
                    all.retain(|l| l.0 >= from);
                    let next = all.get(most).map_or("null".into(), |l| word(&l.0));
                    all.truncate(most);
                    self.ranges.unwrap()(&mut all);
                    let one = |l: &Leaf| format!("{}:{{\"key\":{},\"value\":{}}}", word(&l.0), if l.1 == [0xff; 32] { "null".into() } else { word(&l.1) }, word(&l.2));
                    format!("\"result\":{{\"storage\":{{{}}},\"nextKey\":{next}}}", all.iter().map(one).collect::<Vec<_>>().join(","))
                }
                m => format!("\"error\":{{\"code\":-32601,\"message\":\"the method {m} does not exist\"}}"),
            }
        }
    }

    /// What is known of its blocks where those up to `heard` were told of, and those above `above` are wanted.
    pub fn told(chain: &Mutex<Chain>, roots: &[[u8; 32]], above: u64, heard: u64) -> (Option<Said>, bool) {
        let all = chain.lock().unwrap().said();
        let of = |r: &[u8; 32]| all.iter().rev().find(|b| b.number <= heard && b.state_root.as_ref() == Some(r));
        let known: Vec<&Said> = roots.iter().filter_map(of).collect();
        (known.iter().max_by_key(|b| b.number).filter(|b| b.number > above).map(|b| (*b).clone()), known.len() < roots.len())
    }

    /// A gzip member as a server writes it. (Its checksum is not looked at.)
    fn gzip(text: &[u8]) -> Vec<u8> {
        let mut z = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3];
        z.extend(miniz_oxide::deflate::compress_to_vec(text, 6));
        z.extend([0; 4]);
        z.extend((text.len() as u32).to_le_bytes());
        z
    }

    /// Serves the chain at an address of its own, for as long as the process lives.
    pub fn serve(chain: Arc<Mutex<Chain>>) -> String {
        crate::madeup::many_files();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let (mut s, chain) = (s, chain.clone());
                std::thread::spawn(move || {
                    let (mut buf, mut chunk) = (Vec::new(), [0u8; 65536]);
                    loop {
                        let head = loop {
                            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break i + 4;
                            }
                            match s.read(&mut chunk) {
                                Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                                _ => return,
                            }
                        };
                        let len: usize = String::from_utf8_lossy(&buf[..head]).lines().find_map(|l| l.strip_prefix("content-length: ").map(|v| v.parse().unwrap())).unwrap();
                        while buf.len() < head + len {
                            let n = s.read(&mut chunk).unwrap();
                            buf.extend_from_slice(&chunk[..n]);
                        }
                        let body = String::from_utf8(buf[head..head + len].to_vec()).unwrap();
                        buf.drain(..head + len);
                        let mut c = chain.lock().unwrap();
                        let one = |c: &mut Chain, b: &str| {
                            let m = |k: &str| crate::rpc::member(b, k).unwrap().to_string();
                            let (id, method, params) = (m("id"), m("method"), m("params"));
                            c.asked.push(format!("{} {params}", method.trim_matches('"')));
                            if let Some((_, w)) = c.next.pop_front_if(|x| x.0 == 0) {
                                c.add(w);
                            }
                            c.next.iter_mut().take(1).for_each(|x| x.0 = x.0.saturating_sub(1));
                            let last = if c.blind.contains(&0) { c.blocks.pop() } else { None };
                            c.blind = c.blind.iter().filter(|n| **n > 0).map(|n| n - 1).collect();
                            let text = c.answer(method.trim_matches('"'), &params[1..params.len() - 1]);
                            c.blocks.extend(last);
                            if c.times > 0 && text.contains("not this one") {
                                c.times -= 1;
                                c.bad = c.bad.filter(|_| c.times > 0);
                            }
                            format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},{}}}", c.twist.map_or(text.clone(), |t| t(text)))
                        };
                        let out = if body.starts_with('[') && c.most > 0 && crate::rpc::elements(&body).len() > c.most {
                            format!("{{\"id\":0,\"jsonrpc\":\"2.0\",\"error\":{{\"code\":31,\"message\":\"Batch of more than {} requests are not allowed on free plan, to use this feature register paid account\"}}}}", c.most)
                        } else if body.starts_with('[') { format!("[{}]", crate::rpc::elements(&body).iter().map(|b| one(&mut c, b)).collect::<Vec<_>>().join(",")) } else { one(&mut c, &body) };
                        let calls = if body.starts_with('[') { crate::rpc::elements(&body).len() } else { 1 };
                        let many = c.busy > 0 && calls > c.busy;
                        let (now, bears) = (Instant::now(), c.bears);
                        let came = |at: Instant| if c.still { 0.0 } else { (now - at).as_secs_f64() * bears };
                        let left = c.left.map_or(bears, |(n, at)| (n + came(at)).min(bears)) - calls as f64;
                        c.left = Some((if left < 0.0 { left + calls as f64 } else { left }, now));
                        let status = if let Some(no) = c.no.filter(|n| body.contains(n.0)) { no.1 } else if c.too_often || many || bears > 0.0 && left < 0.0 { "429 Too Many Requests" } else { "200 OK" };
                        let out = if status.starts_with('5') { "<html>no answer from behind</html>".into() } else { out };
                        let (holds, halts, packs) = (c.holds, c.halts, c.packs);
                        drop(c);
                        if status.starts_with("429") {
                            std::thread::sleep(holds);
                        }
                        let (body, how) = if packs { (gzip(out.as_bytes()), "content-encoding: gzip\r\n") } else { (out.into_bytes(), "") };
                        let text = [format!("HTTP/1.1 {status}\r\n{how}content-length: {}\r\n\r\n", body.len()).into_bytes(), body].concat();
                        let (some, rest) = text.split_at(if halts.is_zero() { text.len() } else { text.len() / 2 });
                        for (part, wait) in [(some, halts), (rest, Duration::ZERO)] {
                            if s.write_all(part).is_err() {
                                return;
                            }
                            std::thread::sleep(wait);
                        }
                    }
                });
            }
        });
        addr
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use shard_state::bal::word as w32;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    const T: Duration = Duration::from_secs(5);

    /// A header of Ethereum's networks since Glamsterdam -- Hoodi's block 4,267,852, of 2026-12-23 -- as a node says it, with
    /// every field a fork has added: the hash of the block's access list and the beacon chain's slot the last of them.
    #[test]
    fn a_header_with_every_field_the_forks_added_hashes_to_its_block() {
        let empty = "0x56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421";
        let fields = [
            ("parentHash", "0x3ab775f6a204ff673c2127434586be97ea40eb7f8f03f40863b40d8b9f11d95c"),
            ("sha3Uncles", "0x1dcc4de8dec75d7aab85b567b6ccd41ad312451b948a7413f0a142fd40d49347"),
            ("miner", "0xe5061fe5b4d0bd260f1ff80fa919e339f1f5c330"),
            ("stateRoot", "0x22d3fc54bf5b761766dc912049ebab99af85830e1343ccce451a7919022d09ec"),
            ("transactionsRoot", empty),
            ("receiptsRoot", empty),
            ("logsBloom", &format!("0x{}", "00".repeat(256))),
            ("difficulty", "0x0"),
            ("number", "0x411f4c"),
            ("gasLimit", "0xbebc200"),
            ("gasUsed", "0x0"),
            ("timestamp", "0x6b2b1c38"),
            ("extraData", "0x"),
            ("mixHash", "0xd3a4d9d0bf4427bb880935c1a10e4d775e002118e64f8d646b52516bfab574c3"),
            ("nonce", "0x0000000000000000"),
            ("baseFeePerGas", "0x3b9dea85"),
            ("withdrawalsRoot", "0x77d1f0d88e7e1a8a9b3777c2383375b04bd7786aff9c1893c690a7b59944f28b"),
            ("blobGasUsed", "0x0"),
            ("excessBlobGas", "0xc7b5e1f"),
            ("parentBeaconBlockRoot", "0x9028b737c15d9496957e20d36c534c78a5f3f6abb32042ba194b53103c08879b"),
            ("requestsHash", "0xe3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
            ("blockAccessListHash", "0xb3dd957d63e91058b8782f09402ea0be2e0a2c22c80b4da4b0bd57098037fd23"),
            ("slotNumber", "0x46eb98"),
        ];
        let hash: [u8; 32] = crate::hex::unhex("0x885b953d907e27e01f06cd9052eb128f0385e12ebf95dc8a339e1a88add75c30").unwrap();
        let block = |n: usize| format!("{{{}}}", fields[..n].iter().map(|(k, v)| format!("\"{k}\":\"{v}\"")).collect::<Vec<_>>().join(","));
        let said = block(fields.len());
        let head = header(&Val::parse(said.as_bytes()).unwrap().0, &hash).unwrap();
        assert_eq!((head.block.number, head.block.fields, head.block.bal_hash.is_some()), (4_267_852, 23, true));
        // without the last it is another block's header
        assert_eq!(header(&Val::parse(block(fields.len() - 1).as_bytes()).unwrap().0, &hash).err(), Some(Miss::False("a header that is not the block's")));
    }

    #[test]
    fn what_one_of_several_machines_has_not_is_asked_for_again() {
        let mut w = World::default();
        for a in 1..=5u8 {
            w.contracts.insert([a; 20], (Account { nonce: a as u64, ..Account::default() }, [(w32(&[1]), w32(&[a]))].into(), vec![0x60, a]));
        }
        let mut c = Chain::default();
        c.add(w.clone());
        w.contracts.get_mut(&[1; 20]).unwrap().0.nonce = 9;
        let hash = c.add(w);
        let chain = Arc::new(Mutex::new(c));
        let mut far = Far::new(&serve(chain.clone())).unwrap();
        let asks: Vec<Ask> = (1..=3).map(|a| Ask { address: [a; 20], slots: vec![w32(&[1])] }).collect();
        // (a header, three proofs, two codes; which of them, and of what is asked after them, a machine is given without the block)
        let mut ask = |blind: &[usize], head: Option<&Head>| {
            chain.lock().unwrap().blind = blind.to_vec();
            let before = far.calls;
            let got = far.prove(&hash, head, &asks, &[[1; 20], [2; 20]], T);
            (got.map(|(h, got, codes)| (h, got.into_iter().map(|p| p.unwrap().account.nonce).collect::<Vec<_>>(), codes.into_iter().all(|c| c.is_ok()))), far.calls - before)
        };
        let head = ask(&[], None).0.unwrap().0;
        for (blind, calls) in [(&[][..], 6), (&[0], 7), (&[0, 6], 8), (&[1, 4], 8), (&[0, 3, 5], 9), (&[0, 3, 5, 7], 10)] {
            let (got, n) = ask(blind, None);
            let (h, nonces, codes) = got.unwrap();
            assert_eq!((h.block.hash, nonces, codes, n), (hash, vec![9, 2, 3], true, calls), "{blind:?}");
        }
        assert_eq!(ask(&[2], Some(&head)).0.unwrap().1, [9, 2, 3]);
        // three times is too often; and one that has it hardly anywhere has it not
        for (blind, calls) in [(&[0, 6, 7][..], 8), (&[0, 1, 2, 3], 6), (&[0, 1, 2, 3, 4, 5], 6)] {
            let (got, n) = ask(blind, None);
            assert_eq!((got.err(), n), (Some(Miss::NoBlock), calls), "{blind:?}");
        }
    }

    #[test]
    fn what_the_far_side_says_is_taken_only_proved() {
        let mut w = World::default();
        for a in 1..=40u8 {
            let slots = (0..a as u64 % 7 * 9).map(|i| (w32(&i.to_be_bytes()), w32(&[a, i as u8 + 1]))).collect();
            w.contracts.insert([a; 20], (Account { nonce: a as u64, balance: vec![a], ..Account::default() }, slots, vec![0x60, a]));
        }
        let mut c = Chain::default();
        let h1 = c.add(w.clone());
        let chain = Arc::new(Mutex::new(c));
        let mut far = Far::new(&serve(chain.clone())).unwrap();
        let asks = [Ask { address: [6; 20], slots: vec![w32(&[0]), w32(&[3]), w32(&[200])] }, Ask { address: [99; 20], slots: vec![] }, Ask { address: [9; 20], slots: vec![w32(&[1])] }];
        let (head, got, codes) = far.prove(&h1, None, &asks, &[[6; 20], [99; 20]], T).unwrap();
        let (got, codes): (Vec<Proved>, Vec<Vec<u8>>) = (got.into_iter().map(|p| p.unwrap()).collect(), codes.into_iter().map(|c| c.unwrap()).collect());
        assert_eq!(codes, [vec![0x60, 6], vec![]]);
        // (why none came, or the first that did not)
        let why = |r: Result<(Head, Given<Proved>, Given<Vec<u8>>), Miss>| r.map_or_else(Some, |(_, got, _)| got.into_iter().find_map(|p| p.err()));
        assert_eq!((head.block.number, head.block.hash, got.len(), far.bodies, far.calls), (100, h1, 3, 1, 6));
        assert_eq!((got[0].account.nonce, got[1].account.clone(), got[2].account.nonce), (6, Account::default(), 9));
        let mut p = Part::default();
        let keys: Vec<[u8; 32]> = asks[0].slots.iter().map(|s| keccak256(s)).collect();
        p.follow(got[0].account.storage_root, &keys, &got[0].nodes).unwrap();
        assert_eq!((p.get(&keys[0]), p.get(&keys[1]), p.get(&keys[2])), (Some(&slot(&[6, 1])[..]), Some(&slot(&[6, 4])[..]), Some(&[][..])));
        assert_eq!(got[0].words(&asks[0].slots), Ok(vec![w32(&[6, 1]), w32(&[6, 4]), [0; 32]]));
        assert_eq!(got[0].words(&[w32(&[1])]), Err(Miss::False("a slot's proof that does not lead to it")), "a slot that was not asked for");
        assert_eq!(keccak256(&codes[0]), got[0].account.code_hash);
        // more slots than one call takes: two calls, one answer
        let many = Ask { address: [6; 20], slots: (0..SLOTS as u64 + 5).map(|i| w32(&i.to_be_bytes())).collect() };
        let before = far.calls;
        assert_eq!(far.prove(&h1, Some(&head), &[many], &[], T).unwrap().1.len(), 1);
        assert_eq!(far.calls, before + 2);
        // a block it does not have: by the header's null, by its error's words
        assert_eq!(far.prove(&[7; 32], None, &asks, &[], T).err(), Some(Miss::NoBlock));
        assert_eq!(far.prove(&[7; 32], Some(&head), &asks, &[], T).err(), Some(Miss::NoBlock));
        assert_eq!((far.latest(T).unwrap().block.hash, far.at_height(100, T).unwrap().block.hash), (h1, h1));
        assert_eq!(far.at_height(101, T).err(), Some(Miss::NoBlock));
        assert!(matches!(far.one("debug_x", String::new(), T), Err(Miss::Refused(m)) if m.contains("does not exist")));
        // lies: another balance in the account's node, another state root in the header, another block's proof
        let twist = |f: fn(String) -> String| chain.lock().unwrap().twist = Some(f);
        twist(|t| if t.contains("accountProof") { t.replacen("f8", "f9", 1) } else { t });
        assert!(matches!(why(far.prove(&h1, None, &asks, &[], T)), Some(Miss::False(_))));
        twist(|t| t.replacen("\"gasUsed\":\"0x5208\"", "\"gasUsed\":\"0x5209\"", 1));
        assert_eq!(far.prove(&h1, None, &asks, &[], T).err(), Some(Miss::False("a header that is not the block's")));
        chain.lock().unwrap().twist = None;
        w.contracts.get_mut(&[6; 20]).unwrap().0.nonce = 7;
        let h2 = chain.lock().unwrap().add(w);
        let head2 = far.prove(&h2, None, &[], &[], T).unwrap().0;
        // (the first block's proofs under the second's root)
        let mut stale = head2.clone();
        stale.block.hash = h1;
        assert_eq!(why(far.prove(&h1, Some(&stale), &asks, &[], T)), Some(Miss::False("an account's proof that does not lead to the block's state root")));
        // one that takes three calls a body: told so once, asked so from then on
        chain.lock().unwrap().most = 3;
        let before = far.bodies;
        assert_eq!(far.prove(&h2, None, &asks, &[[6; 20], [99; 20]], T).unwrap().1.len(), 3);
        assert_eq!(far.bodies, before + 3, "one refused, then two of three calls each");
        assert_eq!((far.prove(&h2, None, &asks, &[[6; 20], [99; 20]], T).unwrap().2.len(), far.bodies), (2, before + 5));
        let of = |m| batch_of(m, 100);
        assert_eq!((of("Batch of more than 3 requests are not allowed on free plan"), of("batch too large"), of("limit 100"), of("maximum batch size is 0")), (Some(3), Some(50), None, None));
        assert_eq!((of("Batch size 100 exceeds the limit of 20"), of("response too large"), of("batch size exceeded: 100"), of("execution reverted")), (Some(20), Some(50), Some(50), None));
        assert!(no_block("requested block ahead of current block and the hash is not currently canonical") && no_block("Unknown block") && !no_block("the method is not allowed"));
        for old in ["distance to target block exceeds maximum proof window", "Archive requests require a personal token. Get one at: https://www.allnodes.com/publicnode", "missing trie node 5c1f (path ) state 0x5c1f is not available, not found", "required historical state unavailable (reexec=128)", "historical state 0x5c1f is not available"] {
            assert!(too_old(old) && !no_block(old), "{old}");
        }
        assert!(!too_old("header not found") && !too_old("unknown block") && no_block("block 0x5 is not available"));
        let none = "the method eth_getProof does not exist/is not available";
        assert!(!too_old(none) && !no_block(none), "that is no matter of the block");
        chain.lock().unwrap().too_often = true;
        assert_eq!((far.latest(T).err(), far.slower), (Some(Miss::Slower), 1));
    }

    fn slot(v: &[u8]) -> Vec<u8> {
        shard_state::contract::slot_rlp(v)
    }

    /// A far side that answers whatever it is asked with these words.
    fn says(words: String) -> Kept {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            for mut s in l.incoming().flatten() {
                let mut b = vec![0; 1 << 16];
                let _ = s.read(&mut b);
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{words}", words.len()).as_bytes());
            }
        });
        Kept::new(&addr).unwrap()
    }

    #[test]
    fn an_answer_costs_no_more_than_was_asked_for() {
        let calls: Vec<(&str, String)> = (0..3).map(|_| ("eth_getCode", "1".to_string())).collect();
        let ask = |words: &str, n: usize| body(&mut says(words.into()), &calls[..n], Instant::now() + T);
        // a result that names no call: one call's, not every call's; a refusal: every call's
        assert_eq!(ask("{\"result\":\"0x01\"}", 1), Ok(vec![Ok("\"0x01\"".into())]));
        assert_eq!(ask("{\"result\":\"0x01\"}", 3), Ok(vec![Err(Miss::Broken("not answered".into())); 3]));
        assert_eq!(ask("{\"error\":{\"code\":1,\"message\":\"no\"}}", 3), Ok(vec![Err(Miss::Refused("no".into())); 3]));
        assert!(matches!(ask(&format!("{{\"result\":\"{}\"}}", "a".repeat(3 << 20)), 1), Err(Miss::Broken(m)) if m.contains("past")));
        // proofs: no longer than a way down a trie, no node longer than a node, no more of them than slots asked for
        let proof = |ways: &[Vec<String>], slots: usize| {
            let list = |w: &Vec<String>| w.iter().map(|n| format!("\"0x{n}\"")).collect::<Vec<_>>().join(",");
            let text = format!("{{\"accountProof\":[],\"storageProof\":[{}]}}", ways.iter().map(|w| format!("{{\"proof\":[{}]}}", list(w))).collect::<Vec<_>>().join(","));
            let mut n = Nodes::default();
            let got = proof(&Val::parse(text.as_bytes()).unwrap().0, &[1; 20], &[2; 32], slots, &mut n);
            (got.err(), n.len())
        };
        let node = |tag: u8, bytes: usize| hex(&vec![tag; bytes]);
        let unled = Some(Miss::False("an account's proof that does not lead to the block's state root"));
        assert_eq!(proof(&[vec![node(1, 532), node(2, 1), node(3, 40)]], 1), (unled, 2), "a byte is no node, and no lie");
        let long = Some(Miss::False("a proof longer than any"));
        assert_eq!((proof(&[vec![node(1, 601)]], 1).0, proof(&[(0..65).map(|i| node(i, 40)).collect()], 1).0), (long.clone(), long));
        assert_eq!(proof(&[vec![], vec![]], 1).0, Some(Miss::False("more proofs than were asked for")));
    }

    #[test]
    fn which_blocks_it_has_is_a_small_question() {
        let mut c = testing::Chain::default();
        let has: Vec<[u8; 32]> = (0..3).map(|_| c.add(testing::World::default())).collect();
        let chain = Arc::new(Mutex::new(c));
        let mut far = Far::new(&format!("http://{}", testing::serve(chain.clone()))).unwrap();
        let asked = [has[0], [7; 32], has[2]];
        let wait = Duration::from_secs(5);
        assert_eq!(far.have(&asked, wait), Ok(vec![Has::It, Has::Not, Has::It]));
        chain.lock().unwrap().newest_only = true;
        assert_eq!(far.have(&asked, wait), Ok(vec![Has::NoMore, Has::Not, Has::It]), "it has the block and not its state");
        // in words that nobody knows: of a block older than one it proves that is "no more", of a younger one "not yet"; and if it
        // proves none, they are what it says
        chain.lock().unwrap().twist = Some(|t| if t.contains("error") { "\"error\":{\"code\":1,\"message\":\"hm\"}".into() } else { t });
        assert_eq!(far.have(&[[7; 32], has[0], has[2], [8; 32]], wait), Ok(vec![Has::NoMore, Has::NoMore, Has::It, Has::Not]));
        assert_eq!(far.have(&asked[..2], wait), Err(Miss::Refused("hm".into())));
        assert_eq!((far.bodies, chain.lock().unwrap().asked.iter().all(|q| q.starts_with("eth_getProof"))), (4, true));
        chain.lock().unwrap().newest_only = false;
        assert_eq!(far.have(&asked, wait), Ok(vec![Has::It; 3]), "between two that it proves one call came to nothing");
        chain.lock().unwrap().too_often = true;
        assert_eq!(far.have(&asked, wait), Err(Miss::Slower));
    }

    /// What is not given, or not truly, is told of each contract by itself: but not that it is the block, or the pace.
    #[test]
    fn an_answer_is_taken_contract_by_contract() {
        let mut w = World::default();
        w.contracts.extend((1..=8u8).map(|a| ([a; 20], (Account { nonce: 1, ..Account::default() }, BTreeMap::new(), vec![0x60, a]))));
        let chain = Arc::new(Mutex::new(Chain::default()));
        let hash = chain.lock().unwrap().add(w);
        let mut far = Far::new(&serve(chain.clone())).unwrap();
        let mut head = None;
        let mut ask = |of: std::ops::RangeInclusive<u8>, known: bool| {
            let asks: Vec<Ask> = of.map(|a| Ask { address: [a; 20], slots: Vec::new() }).collect();
            let got = far.prove(&hash, head.as_ref().filter(|_| known), &asks, &[[1; 20]], T);
            got.map(|(h, got, codes)| {
                head = Some(h);
                (got.into_iter().map(|p| p.err()).collect::<Vec<_>>(), codes)
            })
        };
        let refused = |m: &str| Some(Miss::Refused(m.into()));
        assert_eq!(ask(1..=3, false), Ok((vec![None, None, None], vec![Ok(vec![0x60, 1])])));
        chain.lock().unwrap().bad = Some(([3; 20], false));
        assert_eq!(ask(1..=4, true).unwrap().0, [None, None, refused("not this one"), None]);
        assert_eq!(ask(3..=3, true).unwrap().0, [refused("not this one")]);
        // null for one, where the block is there; and for all, where nothing says that it is
        chain.lock().unwrap().bad = None;
        chain.lock().unwrap().twist = Some(|t| if t.contains("accountProof") { "\"result\":null".into() } else { t });
        assert_eq!(ask(1..=2, false).unwrap().0, [refused("null for its proof"), refused("null for its proof")]);
        assert_eq!(ask(1..=2, true), Err(Miss::NoBlock));
        chain.lock().unwrap().twist = Some(|t| if t.contains("accountProof") { t.replacen("f8", "f9", 1) } else { t });
        assert!(ask(1..=2, true).unwrap().0.iter().all(|m| matches!(m, Some(Miss::False(_)))));
        // of several bodies one comes to nothing: that is of those in it
        chain.lock().unwrap().twist = None;
        chain.lock().unwrap().most = 3;
        assert_eq!(ask(1..=8, true).unwrap().0, vec![None; 8]);
        chain.lock().unwrap().no = Some(("0505050505", "502 Bad Gateway"));
        let got = ask(1..=8, true).unwrap().0;
        assert_eq!(got.iter().map(|m| m.is_some()).collect::<Vec<_>>(), [false, false, false, true, true, true, false, false], "{got:?}");
        chain.lock().unwrap().no = Some(("0505050505", "429 Too Many Requests"));
        assert_eq!(ask(1..=8, true), Err(Miss::Slower), "not of some");
        chain.lock().unwrap().no = Some(("eth_", "502 Bad Gateway"));
        assert!(matches!(ask(1..=8, true), Err(Miss::Broken(_))), "all of them");
        chain.lock().unwrap().no = None;
        chain.lock().unwrap().too_often = true;
        assert_eq!(ask(1..=4, true), Err(Miss::Slower));
    }

    /// One contract whose state is gone is that contract's matter; all of them, the block's.
    #[test]
    fn one_contract_that_a_node_lost_does_not_take_the_others_with_it() {
        let mut w = World::default();
        w.contracts.extend((1..=4u8).map(|a| ([a; 20], (Account { nonce: a as u64, ..Account::default() }, BTreeMap::new(), Vec::new()))));
        let mut c = Chain { lost: Some([3; 20]), ..Chain::default() };
        let hash = c.add(w);
        let mut far = Far::new(&serve(Arc::new(Mutex::new(c)))).unwrap();
        let mut ask = |of: &[u8]| {
            let asks: Vec<Ask> = of.iter().map(|a| Ask { address: [*a; 20], slots: Vec::new() }).collect();
            let got = far.prove(&hash, None, &asks, &[], T);
            (got.map(|(_, got, _)| got.into_iter().map(|p| p.map(|p| p.account.nonce)).collect::<Vec<_>>()), far.calls)
        };
        let gone = Err(Miss::Refused("it has the block's state no more".into()));
        // (for once it may be that the next block came: it is put again, and then the block is too old)
        assert_eq!([ask(&[1, 2, 3, 4]), ask(&[1, 2, 3, 4])], [(Err(Miss::TooOld), 6), (Err(Miss::TooOld), 12)]);
        assert_eq!(ask(&[1, 2, 3, 4]), (Ok(vec![Ok(1), Ok(2), gone.clone(), Ok(4)]), 18));
        assert_eq!([ask(&[1, 2]).1, ask(&[1, 3]).1], [21, 24], "known by now, and not put again");
        assert_eq!(ask(&[1, 3]), (Ok(vec![Ok(1), gone]), 27));
        assert_eq!(ask(&[3]), (Err(Miss::TooOld), 27 + 2));
    }

    /// Nor does one of which alone it says that it has no such block: that is put to it twice more, and after the third time in a
    /// row it is of this contract, whatever is refused beside it. Said of all, or of nothing else's, it is of the block however often.
    #[test]
    fn no_such_block_for_one_contract_alone_is_of_that_contract() {
        let mut w = World::default();
        w.contracts.extend((1..=4u8).map(|a| ([a; 20], (Account { nonce: a as u64, ..Account::default() }, BTreeMap::new(), Vec::new()))));
        let says: fn(String) -> String = |t| t.replace("missing trie node 5c1f (path )", "header for hash not found");
        let mut c = Chain { lost: Some([3; 20]), twist: Some(says), ..Chain::default() };
        let hash = c.add(w);
        let chain = Arc::new(Mutex::new(c));
        let mut far = Far::new(&serve(chain.clone())).unwrap();
        let mut ask = |of: &[u8]| {
            let (asks, before): (Vec<Ask>, _) = (of.iter().map(|a| Ask { address: [*a; 20], slots: Vec::new() }).collect(), far.calls);
            let got = far.prove(&hash, None, &asks, &[], T).map(|(_, got, _)| got.into_iter().map(|p| p.map(|p| p.account.nonce)).collect::<Vec<_>>());
            (got, far.but.iter().map(|a| a[0]).collect::<Vec<_>>(), far.calls - before)
        };
        assert_eq!([ask(&[1, 2, 3, 4]), ask(&[1, 2, 3, 4])], [(Err(Miss::NoBlock), vec![3], 7), (Err(Miss::NoBlock), vec![3], 7)]);
        assert_eq!([ask(&[3]), ask(&[3])], [(Err(Miss::NoBlock), vec![], 2), (Err(Miss::NoBlock), vec![], 2)]);
        let gone = Err(Miss::Refused(Miss::NoBlock.to_string()));
        assert_eq!(ask(&[1, 2, 3, 4]), (Ok(vec![Ok(1), Ok(2), gone.clone(), Ok(4)]), vec![3], 7));
        assert_eq!([ask(&[1, 3]), ask(&[1])], [(Ok(vec![Ok(1), gone.clone()]), vec![3], 3), (Ok(vec![Ok(1)]), vec![], 2)]);
        assert_eq!(ask(&[3]).0, Err(Miss::NoBlock));
        // one is refused for a reason of its own, and another is gone
        (chain.lock().unwrap().bad, chain.lock().unwrap().lost) = (Some(([4; 20], false)), Some([2; 20]));
        assert_eq!([ask(&[1, 2, 3, 4]), ask(&[1, 2, 3, 4])], [(Err(Miss::NoBlock), vec![2], 7), (Err(Miss::NoBlock), vec![2], 7)]);
        assert_eq!(ask(&[1, 2, 3, 4]), (Ok(vec![Ok(1), gone, Ok(3), Err(Miss::Refused("not this one".into()))]), vec![2], 7));
        assert_eq!(ask(&[2, 4]), (Err(Miss::NoBlock), vec![], 3), "nothing at all was given at that block");
    }

    /// How often each was lost is counted for a thousand of them, and then anew: be it in the middle of an answer.
    #[test]
    fn the_count_of_what_was_lost_may_start_anew_in_the_middle_of_an_answer() {
        let mut w = World::default();
        w.contracts.extend((1..=5u8).map(|a| ([a; 20], (Account { nonce: a as u64, ..Account::default() }, BTreeMap::new(), Vec::new()))));
        let mut c = Chain::default();
        let hash = c.add(w);
        let chain = Arc::new(Mutex::new(c));
        let mut far = Far::new(&serve(chain.clone())).unwrap();
        let asks: Vec<Ask> = (1..=5u8).map(|a| Ask { address: [a; 20], slots: Vec::new() }).collect();
        for others in 995..=1001 {
            far.lost = (0..others).map(|i| (format!("{i}"), 1)).collect();
            // (three of the five proofs by a machine that has not the block: too many for a second try)
            chain.lock().unwrap().blind = vec![1, 2, 3];
            assert_eq!(far.prove(&hash, None, &asks, &[], T).err(), Some(Miss::NoBlock), "{others}");
            assert_eq!(far.but.len(), 3);
        }
        assert!(far.prove(&hash, None, &asks, &[], T).is_ok());
    }

    /// A node that proves the state after its newest block and after no other, and gets the next one in the middle of an answer:
    /// what is proved of the newest that was heard of is taken, and the rest named that is to be asked for again.
    #[test]
    fn of_the_newest_block_each_proof_says_itself_which_it_is_of() {
        let mut w = World::default();
        for a in 1..=4u8 {
            w.contracts.insert([a; 20], (Account { nonce: a as u64, ..Account::default() }, [(w32(&[1]), w32(&[a]))].into(), vec![0x60, a]));
        }
        let mut c = Chain { newest_only: true, ..Chain::default() };
        c.add(w.clone());
        let chain = Arc::new(Mutex::new(c));
        let mut far = Far::new(&serve(chain.clone())).unwrap();
        let asks: Vec<Ask> = (1..=3).map(|a| Ask { address: [a; 20], slots: vec![w32(&[1])] }).collect();
        // (three proofs, two codes, a header. `heard`: up to which block the word of them has come; `after`: how many calls are
        // answered before the next block is there)
        let mut ask = |above: u64, heard: u64, after: Option<usize>| {
            w.contracts.get_mut(&[1; 20]).unwrap().0.nonce += 1;
            chain.lock().unwrap().next = after.map(|n| (n, w.clone())).into_iter().collect();
            // (it is told which is the newest by its header, which is asked for last)
            let newest = 100 + chain.lock().unwrap().blocks.len() as u64 - (after.is_none() as u64);
            let got = far.newest(&asks, &[[1; 20], [2; 20]], T, &|roots, upto, _| {
                assert_eq!(upto, Some(newest));
                told(&chain, roots, above, heard)
            });
            let nonces = |n: &Newest| n.got.iter().map(|p| p.as_ref().map(|p| p.as_ref().unwrap().account.nonce)).collect::<Vec<_>>();
            let of = |n: &Newest| (n.of.0, n.said.as_ref().map(|s| (s.number, s.hash)) == Some(n.of), n.head.as_ref().map(|h| (h.block.number, h.block.hash)) == Some(n.of));
            (got.map(|n| (of(&n), nonces(&n), n.codes.iter().filter(|c| c.is_ok()).count())), far.latest)
        };
        // (of which block; whether by the word of its maker; and whether with its header)
        assert_eq!(ask(99, 100, None), (Ok(((100, true, true), vec![Some(1), Some(2), Some(3)], 2)), (1, 1)));
        assert_eq!(ask(100, 101, Some(2)), (Ok(((101, true, true), vec![None, None, Some(3)], 2)), (2, 1)));
        // it is here before its block is heard: it is gone by its header. That one may be the next one's: then nothing but the word
        // of one of these helps, or there is none that is wanted
        assert_eq!(ask(101, 101, Some(1)), (Ok(((102, false, true), vec![None, Some(2), Some(3)], 2)), (3, 1)));
        assert_eq!(ask(101, 103, Some(4)), (Ok(((102, true, false), vec![Some(4), Some(2), Some(3)], 2)), (4, 2)));
        assert_eq!(ask(102, 102, None), (Ok(((103, false, true), vec![Some(5), Some(2), Some(3)], 2)), (5, 3)));
        assert_eq!(ask(102, 102, Some(4)), (Err(Miss::Unheard), (6, 4)));
        assert_eq!(ask(104, 104, None), (Err(Miss::NoBlock), (7, 5)));
        // what came of another block is given of this one, by its hash
        let [before, hash] = [103, 104].map(|n| chain.lock().unwrap().blocks[n - 100].1);
        let (_, got, _) = far.prove(&hash, None, &asks[..2], &[], T).unwrap();
        assert_eq!(got.into_iter().map(|p| p.unwrap().account.nonce).collect::<Vec<_>>(), [7, 2]);
        assert_eq!(far.prove(&before, None, &asks, &[], T).err(), Some(Miss::TooOld));
        // one contract of which the state is gone each time is lost; and where it is so of all, that is said of the node
        chain.lock().unwrap().lost = Some([2; 20]);
        let mut lost = |asks: &[Ask]| far.newest(asks, &[], T, &|roots, _, _| told(&chain, roots, 0, u64::MAX)).map(|n| n.got.into_iter().map(|p| p.map(|p| p.map(|p| p.account.nonce))).collect::<Vec<_>>());
        for _ in 1..2 * LOST {
            assert_eq!(lost(&asks).unwrap(), [Some(Ok(7)), None, Some(Ok(3))]);
        }
        assert!(matches!(&lost(&asks).unwrap()[..], [Some(Ok(7)), Some(Err(Miss::Refused(_))), Some(Ok(3))]));
        assert_eq!(lost(&asks[1..2]).err(), Some(Miss::TooOld));
        // one that says "less often" to a part of it has said it to all
        chain.lock().unwrap().twist = Some(|text| text.replace("missing trie node 5c1f (path )", "rate limit exceeded"));
        assert_eq!(lost(&asks).err(), Some(Miss::Slower));
    }

    /// Many slots of one contract are asked for in as few calls as it takes, and in as few as it took the last time.
    #[test]
    fn slots_that_are_too_many_for_one_call_come_in_more() {
        let mut w = World::default();
        let slots = (0..300u64).map(|i| (w32(&i.to_be_bytes()), w32(&[7]))).collect();
        w.contracts.insert([1; 20], (Account { nonce: 1, ..Account::default() }, slots, Vec::new()));
        w.contracts.insert([2; 20], (Account { nonce: 2, ..Account::default() }, BTreeMap::new(), Vec::new()));
        let mut c = Chain { slots: 120, ..Chain::default() };
        let hash = c.add(w);
        let chain = Arc::new(Mutex::new(c));
        let mut far = Far::new(&serve(chain.clone())).unwrap();
        let asks = [Ask { address: [1; 20], slots: (0..380u64).map(|i| w32(&i.to_be_bytes())).collect() }, Ask { address: [2; 20], slots: vec![w32(&[1])] }];
        let mut ask = || {
            let before = far.calls;
            let got = far.prove(&hash, None, &asks, &[], T).unwrap().1;
            let all = got.into_iter().enumerate().map(|(i, p)| p.map(|p| {
                let (mut part, keys) = (Part::default(), asks[i].slots.iter().map(|s| keccak256(s)).collect::<Vec<_>>());
                part.follow(p.account.storage_root, &keys, &p.nodes).unwrap();
                (p.account.nonce, keys.iter().filter(|k| part.get(*k).is_some_and(|v| !v.is_empty())).count())
            }));
            (all.collect::<Vec<_>>(), far.calls - before, far.slots)
        };
        // (380 are too many, and so are twice 190; four times 95 are not)
        assert_eq!(ask(), (vec![Ok((1, 300)), Ok((2, 0))], 3 + 2 + 4, 95));
        assert_eq!(ask(), (vec![Ok((1, 300)), Ok((2, 0))], 1 + 4 + 1, 95));
        // one that proves hardly any: then it is not for their number
        chain.lock().unwrap().slots = 20;
        let refused = Err(Miss::Refused("too many keys".into()));
        assert_eq!(ask(), (vec![refused, Ok((2, 0))], 6 + 8, 95));
        chain.lock().unwrap().slots = 0;
        assert_eq!(ask().1, 6);
        far.fewer = Instant::now().checked_sub(SAID * 2).unwrap();
        assert_eq!(far.prove(&hash, None, &asks, &[], T).unwrap().1.len() as u64 + far.calls, 2 + 9 + 6 + 14 + 6 + 3, "after a while as many as at first");
    }

    /// (Found by a review: where a block was missed all that is held was asked for in one body, and what came of it was more than is taken, each time
    /// again: there was no view any more.)
    #[test]
    fn a_body_asks_for_no_more_slots_than_its_answer_has_room_for() {
        let of = |n: usize| ("eth_getProof", format!("\"0x{}\",[{}],{}", "06".repeat(20), vec![word(&[7; 32]); n].join(","), at(&[9; 32])));
        let bodies = |n: usize, calls: usize| cut(&vec![of(n); calls], BODY).iter().map(|b| b.len()).collect::<Vec<_>>();
        assert_eq!([bodies(0, 250), bodies(400, 9), bodies(400, 12), bodies(50, 250), bodies(5000, 2), bodies(1, 0)], [vec![100, 100, 50], vec![9], vec![9, 3], vec![78, 78, 78, 16], vec![1, 1], vec![]]);
        assert_eq!(cut(&vec![("eth_getCode", "0".repeat(1 << 20)); 3], 2).len(), 2, "what is no slot does not count");
        let (chain, mut w) = (Arc::new(Mutex::new(Chain::default())), World::default());
        w.contracts.insert([6; 20], (Account { nonce: 1, ..Account::default() }, (0..100u64).map(|i| (w32(&i.to_be_bytes()), w32(&[7]))).collect(), vec![1]));
        let hash = chain.lock().unwrap().add(w);
        let mut far = Far::new(&serve(chain)).unwrap();
        let ask = Ask { address: [6; 20], slots: (0..5000u64).map(|i| w32(&i.to_be_bytes())).collect() };
        let got = far.prove(&hash, None, &[ask.clone()], &[], T).unwrap().1;
        let words = got[0].as_ref().unwrap().words(&ask.slots).unwrap();
        assert_eq!((words.iter().filter(|x| **x == w32(&[7])).count(), far.bodies, far.calls), (100, 2, 14));
    }

    #[test]
    fn many_calls_go_in_bodies_of_a_hundred() {
        let mut c = Chain::default();
        let mut w = World::default();
        w.contracts.insert([1; 20], (Account::default(), Default::default(), vec![]));
        let h = c.add(w);
        let mut far = Far::new(&serve(Arc::new(Mutex::new(c)))).unwrap();
        let asks: Vec<Ask> = (0..250u8).map(|i| Ask { address: [i; 20], slots: vec![] }).collect();
        assert_eq!((far.prove(&h, None, &asks, &[], T).unwrap().1.len(), far.bodies, far.calls), (250, 3, 251));
    }
}
